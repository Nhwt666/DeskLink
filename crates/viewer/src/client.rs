use crate::decoder::H264Decoder;
use crate::renderer::D3D11Renderer;
use desklink_common::crypto::{
    ct_eq, delete_dpapi_key, derive_pin_key, derive_session_keys, load_dpapi_key, random_bytes,
    save_dpapi_key,
};
use desklink_common::protocol::{
    CURSOR_UDP_PORT, CursorPacket, DISCOVERY_PORT, EncryptedReceiver, EncryptedSender, Message,
    STREAM_PORT, decode_discover_offer, encode_cursor_hello, encode_discover_probe,
    read_plain_msg, write_plain_msg,
};
use desklink_common::{hostname, load_kv_config, now_us, save_kv_config};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};

const VIEWER_KEY_FILE: &str = "viewer_paired.key";
const VIEWER_CFG_FILE: &str = "viewer.cfg";

pub struct SendRenderer(pub D3D11Renderer);
unsafe impl Send for SendRenderer {}

#[derive(Clone, Debug, Default)]
pub struct StreamStats {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub fps: u32,
    pub rtt_ms: u32,
    pub hw_decode: bool,
    pub host_name: String,
    pub host_ip: String,
}

#[derive(Clone, Debug)]
pub enum UiEvent {
    StatusChanged,
    StreamReady,
    StreamLost,
    NeedPairing,
}

pub struct ViewerState {
    pub paired_key: Mutex<Option<[u8; 32]>>,
    pub last_host_ip: Mutex<Option<String>>,
    pub discovered_host: Mutex<Option<(String, String)>>, // (ip, hostname)
    pub pending_pin: Mutex<Option<(String, String)>>,     // (ip, pin)
    pub last_pair_error: Mutex<Option<String>>,
    pub status: Mutex<String>,
    pub stats: Mutex<StreamStats>,
    pub connected: AtomicBool,
    pub paused_by_user: AtomicBool,
    pub disconnect_now: AtomicBool,
    pub request_keyframe: AtomicBool,
    pub shutdown: AtomicBool,
    pub force_windowed: AtomicBool,
    pub decoded_frames_total: AtomicU64,
    pub renderer: Mutex<Option<SendRenderer>>,
    on_ui_event: Mutex<Option<UiCallback>>,
}

type UiCallback = Box<dyn Fn(UiEvent) + Send>;

impl ViewerState {
    pub fn load(cli_ip: Option<String>, cli_pin: Option<String>, force_windowed: bool) -> Arc<Self> {
        let cfg = load_kv_config(VIEWER_CFG_FILE);
        let saved_ip = cli_ip.clone().or_else(|| cfg.get("last_ip").cloned());
        let paired_key = load_dpapi_key(VIEWER_KEY_FILE);
        let pending_pin = match (cli_ip, cli_pin) {
            (Some(ip), Some(pin)) => Some((ip, pin)),
            _ => None,
        };

        Arc::new(Self {
            paired_key: Mutex::new(paired_key),
            last_host_ip: Mutex::new(saved_ip),
            discovered_host: Mutex::new(None),
            pending_pin: Mutex::new(pending_pin),
            last_pair_error: Mutex::new(None),
            status: Mutex::new("Đang tìm PC trong mạng LAN...".into()),
            stats: Mutex::new(StreamStats::default()),
            connected: AtomicBool::new(false),
            paused_by_user: AtomicBool::new(false),
            disconnect_now: AtomicBool::new(false),
            request_keyframe: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            force_windowed: AtomicBool::new(force_windowed),
            decoded_frames_total: AtomicU64::new(0),
            renderer: Mutex::new(None),
            on_ui_event: Mutex::new(None),
        })
    }

    pub fn set_ui_callback<F: Fn(UiEvent) + Send + 'static>(&self, cb: F) {
        *self.on_ui_event.lock().unwrap() = Some(Box::new(cb));
    }

    pub fn emit(&self, ev: UiEvent) {
        if let Some(cb) = self.on_ui_event.lock().unwrap().as_ref() {
            cb(ev);
        }
    }

    pub fn set_status(&self, text: impl Into<String>) {
        *self.status.lock().unwrap() = text.into();
        self.emit(UiEvent::StatusChanged);
    }

    pub fn save_last_ip(&self, ip: &str) {
        *self.last_host_ip.lock().unwrap() = Some(ip.to_string());
        let mut map = HashMap::new();
        map.insert("last_ip".into(), ip.to_string());
        let _ = save_kv_config(VIEWER_CFG_FILE, &map);
    }

    pub fn submit_pairing(&self, ip: String, pin: String) {
        self.paused_by_user.store(false, Ordering::Relaxed);
        *self.pending_pin.lock().unwrap() = Some((ip, pin));
    }

    pub fn unpair(&self) {
        *self.paired_key.lock().unwrap() = None;
        delete_dpapi_key(VIEWER_KEY_FILE);
        self.disconnect_now.store(true, Ordering::Relaxed);
    }
}

pub fn get_laptop_native_mode() -> (u32, u32, u32) {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
            && dm.dmPelsWidth >= 800
            && dm.dmPelsHeight >= 600
        {
            return (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency.max(60));
        }
    }
    (1920, 1080, 60)
}

pub fn spawn_client_worker(state: Arc<ViewerState>) {
    let _ = thread::Builder::new()
        .name("viewer-net".into())
        .spawn(move || run_client_loop(state));
}

fn discover_lan_host(timeout: Duration) -> Option<(String, String)> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(timeout));
    let probe = encode_discover_probe();
    let _ = sock.send_to(&probe, ("255.255.255.255", DISCOVERY_PORT));

    let mut buf = [0u8; 512];
    if let Ok((n, src)) = sock.recv_from(&mut buf) {
        if let Some(offer) = decode_discover_offer(&buf[..n]) {
            return Some((src.ip().to_string(), offer.host_name));
        }
    }
    None
}

fn run_client_loop(state: Arc<ViewerState>) {
    while !state.shutdown.load(Ordering::Relaxed) {
        if state.paused_by_user.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(250));
            continue;
        }

        // 1. Check if user submitted an explicit IP + 6-digit PIN
        let pin_req = state.pending_pin.lock().unwrap().take();
        if let Some((ip, pin)) = pin_req {
            state.set_status(format!("Đang ghép đôi với {ip}..."));
            if let Err(err) = connect_and_stream(&state, &ip, Some(&pin)) {
                state.set_status(format!("Ghép đôi thất bại: {err}"));
                *state.last_pair_error.lock().unwrap() = Some(err);
                state.emit(UiEvent::NeedPairing);
            }
            thread::sleep(Duration::from_millis(600));
            continue;
        }

        // 2. Discover Host on LAN (auto-finds PC even when DHCP IP changes)
        if let Some((ip, host_name)) = discover_lan_host(Duration::from_millis(900)) {
            *state.discovered_host.lock().unwrap() = Some((ip.clone(), host_name.clone()));
            if state.paired_key.lock().unwrap().is_some() {
                state.set_status(format!("Đang kết nối tới {host_name} ({ip})..."));
                if let Err(err) = connect_and_stream(&state, &ip, None) {
                    if !state.paused_by_user.load(Ordering::Relaxed) {
                        state.set_status(format!("Mất kết nối ({err}) — đang thử lại..."));
                    }
                }
                thread::sleep(Duration::from_millis(900));
                continue;
            } else {
                state.set_status(format!("Tìm thấy {host_name} ({ip}) — cần nhập PIN 6 số"));
                thread::sleep(Duration::from_millis(1200));
                continue;
            }
        }

        // 3. Fallback to cached last PC IP if broadcast was blocked/missed
        let fallback_ip = state.last_host_ip.lock().unwrap().clone();
        if let (Some(ip), true) = (fallback_ip, state.paired_key.lock().unwrap().is_some()) {
            state.set_status(format!("Đang thử kết nối lại {ip}..."));
            let _ = connect_and_stream(&state, &ip, None);
        }

        thread::sleep(Duration::from_millis(1200));
    }
}

fn connect_and_stream(state: &Arc<ViewerState>, host_ip: &str, pin_opt: Option<&str>) -> Result<(), String> {
    let addr: SocketAddr = format!("{host_ip}:{STREAM_PORT}")
        .parse()
        .map_err(|_| format!("Địa chỉ IP không hợp lệ: {host_ip}"))?;

    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|e| format!("Không kết nối được {host_ip}: {e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    // Step 1: Send Hello with native laptop display specs
    let (nat_w, nat_h, nat_hz) = get_laptop_native_mode();
    write_plain_msg(
        &mut stream,
        &Message::Hello {
            width: nat_w,
            height: nat_h,
            hz: nat_hz,
            scale_pct: 100,
            hostname: hostname(),
        },
    )?;

    // Step 2: Receive AuthChallenge
    let (host_nonce, host_name) = match read_plain_msg(&mut stream)? {
        Message::AuthChallenge { host_nonce, host_name, .. } => (host_nonce, host_name),
        _ => return Err("Giao thức phản hồi không hợp lệ".into()),
    };

    // Bind UDP socket for ultra-low-latency hardware cursor positions
    let cursor_sock = UdpSocket::bind(("0.0.0.0", CURSOR_UDP_PORT))
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        .map_err(|e| format!("UDP cursor bind: {e}"))?;
    let cursor_port = cursor_sock.local_addr().map(|a| a.port()).unwrap_or(0);

    // Step 3: Send AuthResponse (PIN or stored paired key)
    let viewer_nonce = random_bytes::<32>();
    let (mode, base_key) = if let Some(pin) = pin_opt {
        (1u8, derive_pin_key(pin, &host_nonce, &viewer_nonce))
    } else {
        let k = state
            .paired_key
            .lock()
            .unwrap()
            .ok_or_else(|| "Chưa ghép đôi với PC".to_string())?;
        (0u8, k)
    };

    let keys = derive_session_keys(&base_key, &host_nonce, &viewer_nonce);
    write_plain_msg(
        &mut stream,
        &Message::AuthResponse {
            mode,
            viewer_nonce,
            viewer_proof: keys.viewer_proof,
            cursor_udp_port: cursor_port,
        },
    )?;

    // Step 4: Verify AuthResult (mutual authentication!)
    let session_id = match read_plain_msg(&mut stream)? {
        Message::AuthResult { ok: true, session_id, host_proof, .. } => {
            if !ct_eq(&host_proof, &keys.host_proof) {
                return Err("Xác thực PC thất bại (host proof không khớp)".into());
            }
            session_id
        }
        Message::AuthResult { ok: false, error, .. } => {
            if mode == 0 {
                // Paired key rejected (Host regenerated PIN) -> prompt user to re-pair
                *state.last_pair_error.lock().unwrap() = Some(error.clone());
                state.emit(UiEvent::NeedPairing);
            }
            return Err(error);
        }
        _ => return Err("Phản hồi xác thực không hợp lệ".into()),
    };

    if mode == 1 {
        *state.paired_key.lock().unwrap() = Some(keys.paired_key);
        let _ = save_dpapi_key(VIEWER_KEY_FILE, &keys.paired_key);
    }
    state.save_last_ip(host_ip);

    state.disconnect_now.store(false, Ordering::Relaxed);
    state.connected.store(true, Ordering::Relaxed);
    {
        let mut st = state.stats.lock().unwrap();
        st.host_name = host_name.clone();
        st.host_ip = host_ip.to_string();
    }
    state.set_status(format!("Đã kết nối {host_name} — đang khởi tạo màn phụ..."));

    // Setup encrypted channels & heartbeat/cursor threads
    let tx_stream = stream.try_clone().map_err(|e| format!("clone tcp: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(12)));

    let tx_sender = Arc::new(Mutex::new((tx_stream, EncryptedSender::new(&keys.viewer_to_host))));
    let mut rx_dec = EncryptedReceiver::new(&keys.host_to_viewer);
    let session_stop = Arc::new(AtomicBool::new(false));
    let rtt_ms_atomic = Arc::new(AtomicU32::new(0));

    // Heartbeat thread (Ping every 3s -> detects dead PC quickly & measures RTT)
    let hb_stop = session_stop.clone();
    let hb_tx = tx_sender.clone();
    let hb_state = state.clone();
    let hb_join = thread::Builder::new()
        .name("viewer-hb".into())
        .spawn(move || {
            let mut last = Instant::now();
            while !hb_stop.load(Ordering::Relaxed)
                && !hb_state.shutdown.load(Ordering::Relaxed)
                && !hb_state.disconnect_now.load(Ordering::Relaxed)
            {
                if hb_state.request_keyframe.swap(false, Ordering::Relaxed) {
                    let mut g = hb_tx.lock().unwrap();
                    let (ref mut s, ref mut enc) = *g;
                    if enc.send(s, &Message::RequestKeyframe).is_err() {
                        hb_stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                if last.elapsed() >= Duration::from_secs(3) {
                    last = Instant::now();
                    let mut g = hb_tx.lock().unwrap();
                    let (ref mut s, ref mut enc) = *g;
                    if enc.send(s, &Message::Ping { ts_us: now_us() }).is_err() {
                        hb_stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(100));
            }
            // Immediately interrupt blocking recv() when user disconnects or exits
            if hb_state.shutdown.load(Ordering::Relaxed)
                || hb_state.disconnect_now.load(Ordering::Relaxed)
            {
                let mut g = hb_tx.lock().unwrap();
                let (ref mut s, ref mut enc) = *g;
                let _ = enc.send(s, &Message::Disconnect);
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        });

    // Lock-free atomic cursor state: drains ALL UDP packets in <2us without ever blocking on Present!
    fn pack_cursor(x: i16, y: i16, visible: bool) -> u64 {
        (x as u16 as u64) | ((y as u16 as u64) << 16) | ((u64::from(visible)) << 32) | (1u64 << 33)
    }
    fn unpack_cursor(v: u64) -> Option<(i32, i32, bool)> {
        if (v & (1u64 << 33)) == 0 {
            return None;
        }
        let x = (v & 0xFFFF) as u16 as i16 as i32;
        let y = ((v >> 16) & 0xFFFF) as u16 as i16 as i32;
        let visible = ((v >> 32) & 1) != 0;
        Some((x, y, visible))
    }

    let latest_cursor = Arc::new(AtomicU64::new(0));
    let cursor_dirty = Arc::new(AtomicBool::new(false));
    let cursor_wake = Arc::new((Mutex::new(false), Condvar::new()));

    // 1. Lock-free UDP Cursor Receiver + Firewall Hole-Puncher (NEVER locks renderer or blocks on VSync!)
    let cur_stop = session_stop.clone();
    let cur_state = state.clone();
    let cur_key = keys.cursor_key;
    let cur_latest = latest_cursor.clone();
    let cur_dirty = cursor_dirty.clone();
    let cur_wake = cursor_wake.clone();
    let host_cursor_addr = SocketAddr::new(addr.ip(), CURSOR_UDP_PORT);
    let cur_join = thread::Builder::new()
        .name("viewer-cursor-udp".into())
        .spawn(move || {
            let hello = encode_cursor_hello(session_id);
            let _ = cursor_sock.send_to(&hello, host_cursor_addr);
            let mut last_hello = Instant::now();
            let _ = cursor_sock.set_read_timeout(Some(Duration::from_millis(50)));

            let mut buf = [0u8; 64];
            let mut last_seq = 0u32;

            while !cur_stop.load(Ordering::Relaxed) && !cur_state.shutdown.load(Ordering::Relaxed) {
                if last_hello.elapsed() >= Duration::from_secs(2) {
                    let _ = cursor_sock.send_to(&hello, host_cursor_addr);
                    last_hello = Instant::now();
                }

                // Wait for first packet (50ms timeout)
                let Ok((n, _)) = cursor_sock.recv_from(&mut buf) else {
                    continue;
                };
                let mut newest: Option<CursorPacket> = None;
                if let Some(pkt) = CursorPacket::decode(&buf[..n], &cur_key, session_id) {
                    if last_seq == 0 || pkt.seq.wrapping_sub(last_seq) <= 0x8000_0000 {
                        last_seq = pkt.seq;
                        newest = Some(pkt);
                    }
                }

                // Drain ALL remaining queued packets non-blocking so we ALWAYS jump to the latest mouse pos!
                let _ = cursor_sock.set_nonblocking(true);
                while let Ok((n2, _)) = cursor_sock.recv_from(&mut buf) {
                    if let Some(pkt) = CursorPacket::decode(&buf[..n2], &cur_key, session_id) {
                        if last_seq == 0 || pkt.seq.wrapping_sub(last_seq) <= 0x8000_0000 {
                            last_seq = pkt.seq;
                            newest = Some(pkt);
                        }
                    }
                }
                let _ = cursor_sock.set_nonblocking(false);

                if let Some(pkt) = newest {
                    cur_latest.store(pack_cursor(pkt.x, pkt.y, pkt.visible), Ordering::Release);
                    cur_dirty.store(true, Ordering::Release);
                    let (lock, cv) = &*cur_wake;
                    *lock.lock().unwrap() = true;
                    cv.notify_one();
                }
            }
        });

    // 2. Non-contending Cursor Present Worker (only presents when video thread isn't already presenting!)
    let pres_stop = session_stop.clone();
    let pres_state = state.clone();
    let pres_latest = latest_cursor.clone();
    let pres_dirty = cursor_dirty.clone();
    let pres_wake = cursor_wake.clone();
    let pres_join = thread::Builder::new()
        .name("viewer-cursor-present".into())
        .spawn(move || {
            while !pres_stop.load(Ordering::Relaxed) && !pres_state.shutdown.load(Ordering::Relaxed)
            {
                {
                    let (lock, cv) = &*pres_wake;
                    let mut g = lock.lock().unwrap();
                    if !*g && !pres_dirty.load(Ordering::Acquire) {
                        let (g2, _) = cv.wait_timeout(g, Duration::from_millis(50)).unwrap();
                        g = g2;
                    }
                    *g = false;
                }
                if !pres_dirty.swap(false, Ordering::AcqRel) {
                    continue;
                }
                // Use try_lock so cursor-only redraws NEVER stall video frame decoding/rendering
                if let Ok(mut guard) = pres_state.renderer.try_lock() {
                    if let Some(ref mut sr) = *guard {
                        if let Some((x, y, vis)) = unpack_cursor(pres_latest.load(Ordering::Acquire))
                        {
                            sr.0.cursor.x = x;
                            sr.0.cursor.y = y;
                            sr.0.cursor.visible = vis;
                        }
                        let _ = sr.0.present_cached();
                    }
                }
            }
        });

    // Main Encrypted Receive + Hardware H.264 Decode + D3D11 Present loop
    let mut decoder: Option<H264Decoder> = None;
    let mut stream_w = 1920u32;
    let mut stream_h = 1080u32;
    let mut fps_counter = 0u32;
    let mut fps_window = Instant::now();
    let mut shown_fullscreen = false;

    while !state.shutdown.load(Ordering::Relaxed)
        && !state.disconnect_now.load(Ordering::Relaxed)
        && !session_stop.load(Ordering::Relaxed)
    {
        match rx_dec.recv(&mut stream) {
            Ok(Message::DisplayReady { width, height, hz, .. }) => {
                stream_w = width;
                stream_h = height;
                // Wait briefly for renderer to exist (created once window exists)
                let dev_pair = {
                    let g = state.renderer.lock().unwrap();
                    g.as_ref().map(|r| (r.0.device.clone(), r.0.context.clone()))
                };
                if let Some((dev, ctx)) = dev_pair {
                    match H264Decoder::new(&dev, &ctx, width, height, hz) {
                        Ok(dec) => {
                            let hw = dec.is_hardware;
                            decoder = Some(dec);
                            let mut st = state.stats.lock().unwrap();
                            st.width = width;
                            st.height = height;
                            st.hz = hz;
                            st.hw_decode = hw;
                        }
                        Err(e) => {
                            state.set_status(format!("Lỗi bộ giải mã H.264: {e}"));
                            break;
                        }
                    }
                }
                if !shown_fullscreen {
                    shown_fullscreen = true;
                    state.emit(UiEvent::StreamReady);
                }
                state.set_status(format!("{host_name} • {width}×{height} @ {hz}Hz"));
            }
            Ok(Message::VideoFrame { timestamp_us, data, .. }) => {
                if let Some(dec) = decoder.as_mut() {
                    match dec.decode(&data, timestamp_us) {
                        Ok(Some(frame)) => {
                            let mut g = state.renderer.lock().unwrap();
                            if let Some(ref mut sr) = *g {
                                // Pull freshest atomic cursor position right before video present
                                if let Some((x, y, vis)) =
                                    unpack_cursor(latest_cursor.load(Ordering::Acquire))
                                {
                                    sr.0.cursor.x = x;
                                    sr.0.cursor.y = y;
                                    sr.0.cursor.visible = vis;
                                    cursor_dirty.store(false, Ordering::Release);
                                }
                                let _ = sr.0.render_video_frame(&frame, stream_w, stream_h);
                            }
                            fps_counter += 1;
                            state.decoded_frames_total.fetch_add(1, Ordering::Relaxed);
                            if fps_window.elapsed() >= Duration::from_secs(1) {
                                let mut st = state.stats.lock().unwrap();
                                st.fps = fps_counter;
                                st.rtt_ms = rtt_ms_atomic.load(Ordering::Relaxed);
                                st.hw_decode = dec.is_hardware;
                                fps_counter = 0;
                                fps_window = Instant::now();
                                state.emit(UiEvent::StatusChanged);
                            }
                        }
                        Ok(None) => {}
                        Err(_) => {
                            // Request clean IDR keyframe on decode error
                            let mut g = tx_sender.lock().unwrap();
                            let (ref mut s, ref mut enc) = *g;
                            let _ = enc.send(s, &Message::RequestKeyframe);
                        }
                    }
                }
            }
            Ok(Message::CursorShape { width, height, hot_x, hot_y, rgba }) => {
                let mut g = state.renderer.lock().unwrap();
                if let Some(ref mut sr) = *g {
                    sr.0.update_cursor_shape(width, height, hot_x, hot_y, &rgba);
                    let _ = sr.0.present_cached();
                }
            }
            Ok(Message::Ping { ts_us }) => {
                let mut g = tx_sender.lock().unwrap();
                let (ref mut s, ref mut enc) = *g;
                let _ = enc.send(s, &Message::Pong { ts_us });
            }
            Ok(Message::Pong { ts_us }) => {
                let rtt = now_us().saturating_sub(ts_us) / 1000;
                rtt_ms_atomic.store(rtt as u32, Ordering::Relaxed);
            }
            Ok(Message::Disconnect) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }

    session_stop.store(true, Ordering::Relaxed);
    {
        let (lock, cv) = &*cursor_wake;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    {
        let mut g = tx_sender.lock().unwrap();
        let (ref mut s, ref mut enc) = *g;
        let _ = enc.send(s, &Message::Disconnect);
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    let _ = stream.shutdown(std::net::Shutdown::Both);
    if let Ok(j) = hb_join {
        let _ = j.join();
    }
    if let Ok(j) = cur_join {
        let _ = j.join();
    }
    if let Ok(j) = pres_join {
        let _ = j.join();
    }

    state.connected.store(false, Ordering::Relaxed);
    state.emit(UiEvent::StreamLost);
    Ok(())
}
