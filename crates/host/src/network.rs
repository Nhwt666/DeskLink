use crate::display::{MonitorSide, find_secondary_display};
use crate::pipeline::{DynamicResize, StreamSink, run_streaming_pipeline};
use crate::vdd::is_vdd_available;
use desklink_common::crypto::{
    ct_eq, delete_dpapi_key, derive_pin_key, derive_session_keys, generate_pin,
    load_dpapi_key_list, random_bytes, save_dpapi_key_list,
};
use desklink_common::protocol::{
    CURSOR_UDP_PORT, CursorPacket, DISCOVERY_PORT, DiscoveryOffer, EncryptedReceiver,
    EncryptedSender, Message, STREAM_PORT, decode_cursor_hello, encode_discover_offer,
    is_discover_probe, read_plain_msg, write_plain_msg,
};
use desklink_common::{hostname, load_kv_config, now_us, save_kv_config};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

const HOST_KEY_LEGACY: &str = "host_paired.key";
const HOST_KEY_LIST: &str = "host_paired_keys.bin";
const HOST_CFG_FILE: &str = "host.cfg";
const MAX_PAIRED_DEVICES: usize = 8;

pub struct HostState {
    pub pin: Mutex<String>,
    pub paired_keys: Mutex<Vec<[u8; 32]>>,
    pub side: Mutex<MonitorSide>,
    pub fps_cap: AtomicU32,
    pub bitrate_mbps: AtomicU32,
    pub status: Mutex<String>,
    pub connected: AtomicBool,
    pub shutdown: AtomicBool,
    pub disconnect_now: AtomicBool,
    pub reconfigure_now: AtomicBool,
    pub session_lock: Mutex<()>,
    on_change: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl HostState {
    pub fn load() -> Arc<Self> {
        let cfg = load_kv_config(HOST_CFG_FILE);
        let side = cfg
            .get("side")
            .map(|s| MonitorSide::from_str(s))
            .unwrap_or(MonitorSide::Auto);
        let fps_cap = cfg
            .get("fps_cap")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(120);
        let bitrate_mbps = cfg
            .get("bitrate_mbps")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(20)
            .clamp(4, 35);
        let paired_keys = load_dpapi_key_list(HOST_KEY_LIST, HOST_KEY_LEGACY);
        let pin = generate_pin();
        let initial_status = if is_vdd_available() || find_secondary_display().is_some() {
            "Waiting for connection (Native or Web)...".to_string()
        } else {
            "No virtual display driver (click Firewall & Driver)".to_string()
        };

        Arc::new(Self {
            pin: Mutex::new(pin),
            paired_keys: Mutex::new(paired_keys),
            side: Mutex::new(side),
            fps_cap: AtomicU32::new(fps_cap),
            bitrate_mbps: AtomicU32::new(bitrate_mbps),
            status: Mutex::new(initial_status),
            connected: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            disconnect_now: AtomicBool::new(false),
            reconfigure_now: AtomicBool::new(false),
            session_lock: Mutex::new(()),
            on_change: Mutex::new(None),
        })
    }

    pub fn set_on_change<F: Fn() + Send + 'static>(&self, f: F) {
        *self.on_change.lock().unwrap() = Some(Box::new(f));
    }

    fn notify_ui(&self) {
        if let Some(cb) = self.on_change.lock().unwrap().as_ref() {
            cb();
        }
    }

    pub fn set_status(&self, text: impl Into<String>) {
        *self.status.lock().unwrap() = text.into();
        self.notify_ui();
    }

    pub fn save_config(&self) {
        let mut map = HashMap::new();
        map.insert("side".into(), self.side.lock().unwrap().as_str().into());
        map.insert("fps_cap".into(), self.fps_cap.load(Ordering::Relaxed).to_string());
        map.insert(
            "bitrate_mbps".into(),
            self.bitrate_mbps.load(Ordering::Relaxed).to_string(),
        );
        let _ = save_kv_config(HOST_CFG_FILE, &map);
    }

    pub fn has_paired_devices(&self) -> bool {
        !self.paired_keys.lock().unwrap().is_empty()
    }

    pub fn add_paired_key(&self, key: [u8; 32]) {
        let mut list = self.paired_keys.lock().unwrap();
        if !list.contains(&key) {
            list.push(key);
            if list.len() > MAX_PAIRED_DEVICES {
                list.remove(0);
            }
            let _ = save_dpapi_key_list(HOST_KEY_LIST, &list);
        }
    }

    pub fn regenerate_pin_and_unpair(&self) -> String {
        let new_pin = generate_pin();
        *self.pin.lock().unwrap() = new_pin.clone();
        self.paired_keys.lock().unwrap().clear();
        delete_dpapi_key(HOST_KEY_LIST);
        delete_dpapi_key(HOST_KEY_LEGACY);
        self.disconnect_now.store(true, Ordering::Relaxed);
        self.notify_ui();
        new_pin
    }
}

pub fn spawn_host_servers(state: Arc<HostState>) {
    let disc_state = state.clone();
    let _ = thread::Builder::new()
        .name("host-discovery".into())
        .spawn(move || run_discovery_loop(disc_state));

    let tcp_state = state.clone();
    let _ = thread::Builder::new()
        .name("host-tcp".into())
        .spawn(move || run_tcp_server(tcp_state));
}

fn run_discovery_loop(state: Arc<HostState>) {
    let Ok(sock) = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)) else {
        return;
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
    let mut buf = [0u8; 256];
    let my_name = hostname();

    while !state.shutdown.load(Ordering::Relaxed) {
        let Ok((n, src)) = sock.recv_from(&mut buf) else {
            continue;
        };
        if !is_discover_probe(&buf[..n]) {
            continue;
        }
        let offer = encode_discover_offer(&DiscoveryOffer {
            stream_port: STREAM_PORT,
            paired: state.has_paired_devices(),
            host_name: my_name.clone(),
        });
        let _ = sock.send_to(&offer, src);
    }
}

fn run_tcp_server(state: Arc<HostState>) {
    let listener = match TcpListener::bind(("0.0.0.0", STREAM_PORT)) {
        Ok(l) => l,
        Err(e) => {
            state.set_status(format!("Failed to bind port {STREAM_PORT}: {e}"));
            return;
        }
    };
    let _ = listener.set_nonblocking(true);

    while !state.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let _ = stream.set_nonblocking(false);
                // Spawn handshake/session on its own thread so port scans or stalled clients never block accept()
                let st = state.clone();
                let _ = thread::Builder::new()
                    .name("host-native-client".into())
                    .spawn(move || handle_native_client(st, stream, peer));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

struct NativeTcpSink {
    tx: Mutex<(TcpStream, EncryptedSender)>,
    cursor_sock: Mutex<Option<UdpSocket>>,
    cursor_target: Mutex<SocketAddr>,
    cursor_key: [u8; 32],
    session_id: u32,
    closed: AtomicBool,
    last_ping: Mutex<Instant>,
}

impl NativeTcpSink {
    fn ensure_cursor_sock(&self) {
        let mut g = self.cursor_sock.lock().unwrap();
        if g.is_some() {
            return;
        }
        let sock = UdpSocket::bind(("0.0.0.0", CURSOR_UDP_PORT))
            .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
            .ok();
        if let Some(ref s) = sock {
            let _ = s.set_nonblocking(true);
        }
        *g = sock;
    }

    fn send_msg(&self, msg: &Message) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        let mut g = self.tx.lock().unwrap();
        let (ref mut s, ref mut enc) = *g;
        if enc.send(s, msg).is_err() {
            self.closed.store(true, Ordering::Relaxed);
            return false;
        }
        *self.last_ping.lock().unwrap() = Instant::now();
        true
    }
}

impl StreamSink for NativeTcpSink {
    fn on_display_ready(&self, width: u32, height: u32, hz: u32, bitrate_kbps: u32) -> bool {
        // Bind UDP 48722 inside session_lock so any previous session has already released it
        self.ensure_cursor_sock();
        self.send_msg(&Message::DisplayReady { width, height, hz, bitrate_kbps })
    }

    fn send_video_frame(&self, timestamp_us: u64, keyframe: bool, annexb: Vec<u8>) -> bool {
        self.send_msg(&Message::VideoFrame {
            timestamp_us,
            keyframe,
            data: annexb,
        })
    }

    fn send_cursor_shape(&self, w: u32, h: u32, hot_x: i32, hot_y: i32, rgba: Vec<u8>) -> bool {
        self.send_msg(&Message::CursorShape {
            width: w,
            height: h,
            hot_x,
            hot_y,
            rgba,
        })
    }

    fn send_cursor_pos(&self, seq: u32, x: i16, y: i16, visible: bool) {
        self.ensure_cursor_sock();
        let g = self.cursor_sock.lock().unwrap();
        let Some(sock) = g.as_ref() else { return };
        // Drain any Viewer UDP hole-punch packet so stateful firewalls allow return traffic
        let mut hbuf = [0u8; 32];
        while let Ok((n, src)) = sock.recv_from(&mut hbuf) {
            if decode_cursor_hello(&hbuf[..n]) == Some(self.session_id) {
                *self.cursor_target.lock().unwrap() = src;
            }
        }
        let target = *self.cursor_target.lock().unwrap();
        let pkt = CursorPacket {
            session_id: self.session_id,
            seq,
            x,
            y,
            visible,
        };
        let _ = sock.send_to(&pkt.encode(&self.cursor_key), target);
    }

    fn on_idle_tick(&self) -> bool {
        let need_ping = self.last_ping.lock().unwrap().elapsed() >= Duration::from_secs(3);
        if need_ping {
            return self.send_msg(&Message::Ping { ts_us: now_us() });
        }
        !self.closed.load(Ordering::Relaxed)
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            *self.cursor_sock.lock().unwrap() = None;
            let mut g = self.tx.lock().unwrap();
            let (ref mut s, ref mut enc) = *g;
            let _ = enc.send(s, &Message::Disconnect);
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn handle_native_client(state: Arc<HostState>, mut stream: TcpStream, peer: SocketAddr) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let (req_w, req_h, req_hz, client_name) = match read_plain_msg(&mut stream) {
        Ok(Message::Hello { width, height, hz, hostname, .. }) => {
            (width.clamp(800, 3840), height.clamp(600, 2160), hz.clamp(30, 240), hostname)
        }
        _ => return,
    };

    let host_nonce = random_bytes::<32>();
    if write_plain_msg(
        &mut stream,
        &Message::AuthChallenge {
            host_nonce,
            has_paired_key: state.has_paired_devices(),
            host_name: hostname(),
        },
    )
    .is_err()
    {
        return;
    }

    let (mode, viewer_nonce, viewer_proof, cursor_udp_port) = match read_plain_msg(&mut stream) {
        Ok(Message::AuthResponse {
            mode,
            viewer_nonce,
            viewer_proof,
            cursor_udp_port,
        }) => (mode, viewer_nonce, viewer_proof, cursor_udp_port),
        _ => return,
    };

    let matched_keys = match mode {
        0 => {
            let saved = state.paired_keys.lock().unwrap().clone();
            saved
                .into_iter()
                .map(|k| derive_session_keys(&k, &host_nonce, &viewer_nonce))
                .find(|sk| ct_eq(&sk.viewer_proof, &viewer_proof))
        }
        1 => {
            let pin = state.pin.lock().unwrap().clone();
            let k = derive_pin_key(&pin, &host_nonce, &viewer_nonce);
            let sk = derive_session_keys(&k, &host_nonce, &viewer_nonce);
            if ct_eq(&sk.viewer_proof, &viewer_proof) {
                Some(sk)
            } else {
                None
            }
        }
        _ => None,
    };

    let Some(keys) = matched_keys else {
        thread::sleep(Duration::from_secs(1));
        let _ = write_plain_msg(
            &mut stream,
            &Message::AuthResult {
                ok: false,
                session_id: 0,
                host_proof: [0u8; 32],
                error: if mode == 1 {
                    "Invalid 6-digit PIN".into()
                } else {
                    "Paired key mismatch — please re-pair with PIN".into()
                },
            },
        );
        return;
    };

    if mode == 1 {
        state.add_paired_key(keys.paired_key);
    }

    let session_id = u32::from_le_bytes(random_bytes::<4>());
    if write_plain_msg(
        &mut stream,
        &Message::AuthResult {
            ok: true,
            session_id,
            host_proof: keys.host_proof,
            error: String::new(),
        },
    )
    .is_err()
    {
        return;
    }

    let Ok(rx_stream) = stream.try_clone() else { return };
    let _ = rx_stream.set_read_timeout(Some(Duration::from_secs(12)));

    let cursor_target = SocketAddr::new(
        peer.ip(),
        if cursor_udp_port == 0 { CURSOR_UDP_PORT } else { cursor_udp_port },
    );

    let sink = Arc::new(NativeTcpSink {
        tx: Mutex::new((stream, EncryptedSender::new(&keys.host_to_viewer))),
        cursor_sock: Mutex::new(None),
        cursor_target: Mutex::new(cursor_target),
        cursor_key: keys.cursor_key,
        session_id,
        closed: AtomicBool::new(false),
        last_ping: Mutex::new(Instant::now()),
    });

    let resize = Arc::new(DynamicResize::new(req_w, req_h, req_hz));
    let force_keyframe = Arc::new(AtomicBool::new(true));

    let ctl_sink = sink.clone();
    let ctl_kf = force_keyframe.clone();
    let ctl_resize = resize.clone();
    let ctl_key = keys.viewer_to_host;
    let ctl_join = thread::Builder::new()
        .name("host-ctl-rx".into())
        .spawn(move || {
            let mut rx = rx_stream;
            let mut dec = EncryptedReceiver::new(&ctl_key);
            while !ctl_sink.is_closed() {
                match dec.recv(&mut rx) {
                    Ok(Message::Ping { ts_us }) => {
                        if !ctl_sink.send_msg(&Message::Pong { ts_us }) {
                            break;
                        }
                    }
                    Ok(Message::Pong { .. }) => {}
                    Ok(Message::RequestKeyframe) => {
                        ctl_kf.store(true, Ordering::Relaxed);
                    }
                    Ok(Message::DisplayConfig { width, height, hz }) => {
                        ctl_resize.request(width, height, hz);
                    }
                    Ok(Message::Disconnect) | Err(_) => {
                        ctl_sink.close();
                        break;
                    }
                    Ok(_) => {}
                }
            }
        });

    run_streaming_pipeline(state, sink.clone(), client_name, resize, force_keyframe, false);
    sink.close();
    if let Ok(j) = ctl_join {
        let _ = j.join();
    }
}
