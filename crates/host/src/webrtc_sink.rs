use crate::network::HostState;
use crate::pipeline::{DynamicResize, StreamSink, run_streaming_pipeline};
use crate::setup::{
    detect_lan_ipv4, is_active_network_private, is_virtual_adapter_name, list_local_ipv4_adapters,
    pick_best_lan_ip,
};
use desklink_common::crypto::{ct_eq, derive_web_auth_proof, hex_decode_32, hex_encode, random_bytes};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, Sender, SyncSender},
};
use std::thread;
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Networking::WinSock::{
    FD_READ, SO_RCVBUF, SO_SNDBUF, SOCKET, SOL_SOCKET, WSACloseEvent, WSACreateEvent,
    WSAEVENT, WSAEventSelect, WSAResetEvent, setsockopt,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    WaitForMultipleObjects,
};

pub const WEBRTC_UDP_PORT: u16 = 48724;
const MAX_CONCURRENT_WEBRTC_SESSIONS: usize = 4;
const WEBRTC_VIDEO_QUEUE_DEPTH: usize = 4;
const WEBRTC_SEND_BUFFER_PACKETS: usize = 2048;
const UDP_SOCKET_BUF_BYTES: i32 = 2 * 1024 * 1024;
const PLI_COOLDOWN: Duration = Duration::from_millis(200);
// Wi-Fi-friendly 1ms micro-pacer (~48 Mbps smooth ceiling, ~5 packets/ms):
// prevents home Wi-Fi router TX queue overflow / 46ms bufferbloat while finishing a 6Mbps P-frame in ~1-2ms.
const PACE_BURST_BYTES: usize = 6_000;
const PACE_INTERVAL: Duration = Duration::from_millis(1);
const PACE_MAX_QUEUE_PKTS: usize = 256;
const WEB_START_BITRATE_CAP_BPS: u32 = 8_000_000;
const WEB_MIN_BITRATE_BPS: u32 = 4_000_000;

pub struct WebOfferResponse {
    pub answer_sdp: String,
    pub host_nonce_hex: String,
}

enum WebCtl {
    ControlJson(String),
    CursorShapeBin(Vec<u8>),
    Close,
}

struct WebVideoFrame {
    timestamp_us: u64,
    keyframe: bool,
    data: Vec<u8>,
}

struct OfferRequest {
    state: Arc<HostState>,
    offer_sdp: String,
    req_w: u32,
    req_h: u32,
    req_hz: u32,
    reply_tx: SyncSender<Result<WebOfferResponse, String>>,
}

struct WakeSignal {
    sock: Option<UdpSocket>,
    target: SocketAddr,
    pending: Arc<AtomicBool>,
}

impl WakeSignal {
    fn try_clone(&self) -> Self {
        Self {
            sock: self.sock.as_ref().and_then(|s| s.try_clone().ok()),
            target: self.target,
            pending: self.pending.clone(),
        }
    }

    fn trigger(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            if let Some(ref s) = self.sock {
                let _ = s.send_to(&[0u8], self.target);
            }
        }
    }
}

struct MuxHandle {
    offer_tx: Sender<OfferRequest>,
    wake: WakeSignal,
}

static WEBRTC_MUX: Mutex<Option<MuxHandle>> = Mutex::new(None);

fn pack_cursor_u64(seq: u32, x: i16, y: i16, visible: bool) -> u64 {
    (x as u16 as u64)
        | ((y as u16 as u64) << 16)
        | ((u64::from(visible)) << 32)
        | (((seq & 0x7FFF_FFFF) as u64) << 33)
}

fn unpack_cursor_u64(v: u64) -> (u32, i16, i16, bool) {
    let x = (v & 0xFFFF) as u16 as i16;
    let y = ((v >> 16) & 0xFFFF) as u16 as i16;
    let visible = ((v >> 32) & 1) != 0;
    let seq = (v >> 33) as u32;
    (seq, x, y, visible)
}

/// Extracts `sha-256 XX:XX:...` DTLS certificate fingerprint from an SDP offer or answer.
pub fn extract_sdp_fingerprint(sdp: &str) -> Option<String> {
    for line in sdp.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("a=fingerprint:") {
            let mut parts = rest.split_whitespace();
            let alg = parts.next()?;
            let fp = parts.next()?;
            if alg.eq_ignore_ascii_case("sha-256") && !fp.is_empty() {
                return Some(fp.to_ascii_uppercase());
            }
        }
    }
    None
}

/// Zero-dependency top-level JSON object field scanner (properly skips string values so keys
/// embedded inside SDP or client name strings never collide with real JSON keys).
fn find_json_value<'a>(json: &'a str, target_key: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    i += 1;

    let mut expect_comma = false;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'}' {
            return None;
        }
        if expect_comma {
            if bytes[i] != b',' {
                return None;
            }
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        if i >= bytes.len() || bytes[i] != b'"' {
            return None;
        }
        let (key, next_i) = parse_json_string_at(json, i)?;
        i = next_i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b':' {
            return None;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if key == target_key {
            return Some(&json[i..]);
        }
        i = skip_json_value(json, i)?;
        expect_comma = true;
    }
    None
}

fn read_hex4(chars: &mut std::str::CharIndices<'_>) -> Option<u16> {
    let mut val = 0u16;
    for _ in 0..4 {
        let (_, hc) = chars.next()?;
        let d = hc.to_digit(16)? as u16;
        val = (val << 4) | d;
    }
    Some(val)
}

fn parse_json_string_at(s: &str, start: usize) -> Option<(String, usize)> {
    let rest = s.get(start..)?.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((idx, c)) = chars.next() {
        match c {
            '"' => return Some((out, start + 1 + idx + 1)),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000C}'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'u' => {
                    let code = read_hex4(&mut chars)?;
                    if (0xD800..=0xDBFF).contains(&code) {
                        // Decode UTF-16 surrogate pair
                        if chars.next()?.1 == '\\' && chars.next()?.1 == 'u' {
                            let low = read_hex4(&mut chars)?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000
                                    + ((((code as u32) - 0xD800) << 10) | ((low as u32) - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            } else {
                                return None;
                            }
                        } else {
                            return None;
                        }
                    } else if (0xDC00..=0xDFFF).contains(&code) {
                        return None;
                    } else if let Some(ch) = char::from_u32(code as u32) {
                        out.push(ch);
                    }
                }
                _ => return None,
            },
            _ => out.push(c),
        }
    }
    None
}

fn skip_json_value(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    match bytes[start] {
        b'"' => parse_json_string_at(s, start).map(|(_, end)| end),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut in_str = false;
            let mut esc = false;
            for (rel, &b) in bytes[start..].iter().enumerate() {
                if in_str {
                    if esc {
                        esc = false;
                    } else if b == b'\\' {
                        esc = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                return Some(start + rel + 1);
                            }
                        }
                        _ => {}
                    }
                }
            }
            None
        }
        _ => {
            let mut i = start;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                i += 1;
            }
            if i == start {
                None
            } else {
                Some(i)
            }
        }
    }
}

pub(crate) fn json_str_field(json: &str, key: &str) -> Option<String> {
    let val = find_json_value(json, key)?;
    parse_json_string_at(val, 0).map(|(s, _)| s)
}

pub(crate) fn json_u64_field(json: &str, key: &str) -> Option<u64> {
    let val = find_json_value(json, key)?;
    let bytes = val.as_bytes();
    let mut end = 0;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    if end < bytes.len()
        && !matches!(bytes[end], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
    {
        return None;
    }
    val[..end].parse::<u64>().ok()
}

pub(crate) fn json_u32_field(json: &str, key: &str) -> Option<u32> {
    json_u64_field(json, key).and_then(|v| u32::try_from(v).ok())
}

/// Selects the best H.264 payload type for `str0m`'s STAP-A/FU-A packetizer (`packetization-mode=1`,
/// preferring Constrained Baseline `42e0..` or Baseline `4200..`).
fn select_h264_pt<'a>(mut params: impl Iterator<Item = &'a PayloadParams>) -> Option<Pt> {
    let mut best: Option<(u8, Pt)> = None;
    for p in &mut params {
        if p.spec().codec != Codec::H264 {
            continue;
        }
        let pm1 = p.spec().format.packetization_mode == Some(1);
        let plid = p.spec().format.profile_level_id.unwrap_or(0) & 0xFFFF00;
        let score = match (pm1, plid) {
            (true, 0x42e000) => 5,
            (true, 0x420000) => 4,
            (true, _) => 3,
            (false, 0x42e000) => 2,
            (false, _) => 1,
        };
        if best.map(|(bs, _)| score > bs).unwrap_or(true) {
            best = Some((score, p.pt()));
        }
    }
    best.map(|(_, pt)| pt)
}

fn filter_local_candidate_ips(best: Option<Ipv4Addr>, adapters: &[(String, Ipv4Addr)]) -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    if let Some(b) = best {
        ips.push(b);
    }
    for (name, ip) in adapters {
        if !ips.contains(ip)
            && !is_virtual_adapter_name(name)
            && pick_best_lan_ip(&[(name.clone(), *ip)]).is_some()
            && ips.len() < 4
        {
            ips.push(*ip);
        }
    }
    if !ips.contains(&Ipv4Addr::LOCALHOST) {
        ips.push(Ipv4Addr::LOCALHOST);
    }
    ips
}

fn collect_local_candidate_ips() -> Vec<Ipv4Addr> {
    filter_local_candidate_ips(detect_lan_ipv4(), &list_local_ipv4_adapters())
}

fn match_local_dest(source: SocketAddr, candidates: &[Ipv4Addr], port: u16) -> SocketAddr {
    if let IpAddr::V4(src_v4) = source.ip() {
        if src_v4.is_loopback() {
            return SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        }
        let so = src_v4.octets();
        // Match /24 subnet first, then /16, otherwise primary candidate
        if let Some(&ip) = candidates.iter().find(|c| {
            let co = c.octets();
            co[0] == so[0] && co[1] == so[1] && co[2] == so[2]
        }) {
            return SocketAddr::new(IpAddr::V4(ip), port);
        }
        if let Some(&ip) = candidates.iter().find(|c| {
            let co = c.octets();
            co[0] == so[0] && co[1] == so[1]
        }) {
            return SocketAddr::new(IpAddr::V4(ip), port);
        }
    }
    let primary = candidates.first().copied().unwrap_or(Ipv4Addr::LOCALHOST);
    SocketAddr::new(IpAddr::V4(primary), port)
}

struct WebRtcSink {
    ctl_tx: Mutex<Sender<WebCtl>>,
    video_tx: Mutex<SyncSender<WebVideoFrame>>,
    force_keyframe: Arc<AtomicBool>,
    wake: WakeSignal,
    latest_cursor: AtomicU64,
    cursor_dirty: AtomicBool,
    closed: AtomicBool,
}

impl WebRtcSink {
    fn wake(&self) {
        self.wake.trigger();
    }
}

impl StreamSink for WebRtcSink {
    fn on_display_ready(&self, width: u32, height: u32, hz: u32, bitrate_kbps: u32) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        let msg = format!(
            "{{\"t\":\"ready\",\"w\":{width},\"h\":{height},\"hz\":{hz},\"kbps\":{bitrate_kbps}}}"
        );
        let ok = self.ctl_tx.lock().unwrap().send(WebCtl::ControlJson(msg)).is_ok();
        if ok {
            self.wake();
        }
        ok
    }

    fn send_video_frame(&self, timestamp_us: u64, keyframe: bool, annexb: Vec<u8>) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        match self.video_tx.lock().unwrap().try_send(WebVideoFrame {
            timestamp_us,
            keyframe,
            data: annexb,
        }) {
            Ok(()) => {
                self.wake();
                true
            }
            Err(mpsc::TrySendError::Full(_)) => {
                // Request an IDR recovery frame so dropping a frame never corrupts P-frame references
                self.force_keyframe.store(true, Ordering::Relaxed);
                self.wake();
                true
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.closed.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    fn send_cursor_shape(&self, w: u32, h: u32, hot_x: i32, hot_y: i32, rgba: Vec<u8>) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        // Binary cursor shape frame on reliable control channel:
        // [1B tag=0x02][4B w][4B h][4B hot_x][4B hot_y][RGBA bytes]
        let mut buf = Vec::with_capacity(17 + rgba.len());
        buf.push(0x02u8);
        buf.extend_from_slice(&w.to_le_bytes());
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&hot_x.to_le_bytes());
        buf.extend_from_slice(&hot_y.to_le_bytes());
        buf.extend_from_slice(&rgba);
        let ok = self
            .ctl_tx
            .lock()
            .unwrap()
            .send(WebCtl::CursorShapeBin(buf))
            .is_ok();
        if ok {
            self.wake();
        }
        ok
    }

    fn send_cursor_pos(&self, seq: u32, x: i16, y: i16, visible: bool) {
        self.latest_cursor
            .store(pack_cursor_u64(seq, x, y, visible), Ordering::Release);
        self.cursor_dirty.store(true, Ordering::Release);
        self.wake();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.ctl_tx.lock().unwrap().send(WebCtl::Close);
            self.wake();
        }
    }
}

struct WebRtcSession {
    state: Arc<HostState>,
    rtc: Rtc,
    sink: Arc<WebRtcSink>,
    ctl_rx: Receiver<WebCtl>,
    video_rx: Receiver<WebVideoFrame>,
    force_keyframe: Arc<AtomicBool>,
    resize: Arc<DynamicResize>,
    host_nonce_hex: String,
    host_fp: String,
    client_fp: String,
    video_mid: Option<Mid>,
    control_cid: Option<ChannelId>,
    cursor_cid: Option<ChannelId>,
    authenticated: bool,
    auth_failed: bool,
    reject_at: Option<(Instant, ChannelId, &'static str)>,
    close_at: Option<Instant>,
    created_at: Instant,
    last_activity: Instant,
    next_timeout: Option<Instant>,
    rtp_base_us: Option<u64>,
    last_rtp_ticks: Option<u64>,
    last_keyframe_req: Option<Instant>,
    paced_tx: VecDeque<(SocketAddr, Vec<u8>)>,
    pace_next: Option<Instant>,
    pace_window_start: Instant,
    pace_window_bytes: usize,
    cur_target_bps: u32,
    baseline_rtt_ms: Option<u32>,
    prev_nacks: u64,
    prev_plis: u64,
    prev_packets: u64,
    dead: bool,
    peer_gone: bool,
    #[cfg(test)]
    timeout_ticks: u64,
}

impl WebRtcSession {
    fn send_or_pace(&mut self, udp_sock: &UdpSocket, dst: SocketAddr, data: &[u8]) {
        if !is_srtp_media_packet(data) {
            let _ = udp_sock.send_to(data, dst);
            return;
        }
        let now = Instant::now();
        if now.saturating_duration_since(self.pace_window_start) >= PACE_INTERVAL {
            self.pace_window_start = now;
            self.pace_window_bytes = 0;
        }
        if self.paced_tx.is_empty()
            && (self.pace_window_bytes == 0 || self.pace_window_bytes + data.len() <= PACE_BURST_BYTES)
        {
            let _ = udp_sock.send_to(data, dst);
            self.pace_window_bytes += data.len();
            return;
        }
        if self.paced_tx.len() >= PACE_MAX_QUEUE_PKTS {
            self.paced_tx.pop_front();
        }
        self.paced_tx.push_back((dst, data.to_vec()));
        if self.pace_next.is_none() {
            self.pace_next = Some(self.pace_window_start + PACE_INTERVAL);
        }
    }

    fn flush_paced_tx(&mut self, udp_sock: &UdpSocket, now: Instant) {
        if self.paced_tx.is_empty() {
            self.pace_next = None;
            return;
        }
        if now.saturating_duration_since(self.pace_window_start) < PACE_INTERVAL {
            self.pace_next = Some(self.pace_window_start + PACE_INTERVAL);
            return;
        }
        self.pace_window_start = now;
        self.pace_window_bytes = 0;
        while let Some((dst, pkt)) = self.paced_tx.front() {
            if self.pace_window_bytes > 0 && self.pace_window_bytes + pkt.len() > PACE_BURST_BYTES {
                break;
            }
            let _ = udp_sock.send_to(pkt, *dst);
            self.pace_window_bytes += pkt.len();
            self.paced_tx.pop_front();
        }
        self.pace_next = if self.paced_tx.is_empty() {
            None
        } else {
            Some(self.pace_window_start + PACE_INTERVAL)
        };
    }

    fn teardown(&mut self, udp_sock: &UdpSocket) {
        // Notify active Web clients immediately on Host-initiated disconnect/exit instead of
        // waiting ~5-15s for browser ICE consent timeout.
        if !self.peer_gone
            && self.authenticated
            && self.next_timeout.is_some()
            && self.rtc.is_alive()
        {
            if let Some(cid) = self.control_cid {
                if let Some(mut ch) = self.rtc.channel(cid) {
                    if ch.write(false, b"{\"t\":\"bye\"}").is_ok() {
                        for _ in 0..16 {
                            match self.rtc.poll_output() {
                                Ok(Output::Transmit(tx)) => {
                                    let _ = udp_sock.send_to(&tx.contents, tx.destination);
                                }
                                Ok(Output::Event(_)) => {}
                                Ok(Output::Timeout(_)) | Err(_) => break,
                            }
                        }
                    }
                }
            }
        }
        self.sink.close();
        self.rtc.disconnect();
    }
}

fn tune_udp_buffers(sock: &UdpSocket, bytes: i32) {
    let raw = SOCKET(sock.as_raw_socket() as usize);
    let val = bytes.to_ne_bytes();
    unsafe {
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(&val));
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(&val));
    }
}

/// Event-driven Win32 waiter pairing `WSAEventSelect(FD_READ)` with a high-resolution waitable
/// timer (~0.5 ms pacer accuracy without global `timeBeginPeriod(1)` and 0% idle CPU).
struct MuxWaiter {
    sock_evt: Option<WSAEVENT>,
    timer: Option<HANDLE>,
}

impl MuxWaiter {
    fn new(sock: &UdpSocket) -> Self {
        let raw = SOCKET(sock.as_raw_socket() as usize);
        let sock_evt = unsafe {
            WSACreateEvent().ok().and_then(|evt| {
                if WSAEventSelect(raw, evt, FD_READ as i32) == 0 {
                    Some(evt)
                } else {
                    let _ = WSACloseEvent(evt);
                    None
                }
            })
        };
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                0x1F0003, // TIMER_ALL_ACCESS
            )
            .ok()
        };
        Self { sock_evt, timer }
    }

    /// Must be called BEFORE draining `udp_sock` so packets arriving after the drain re-arm it.
    fn reset_sock_event(&self) {
        if let Some(evt) = self.sock_evt {
            unsafe {
                let _ = WSAResetEvent(HANDLE(evt.0 as _));
            }
        }
    }

    fn wait(&self, dur: Duration) {
        if let (Some(evt), Some(tmr)) = (self.sock_evt, self.timer) {
            let ticks_100ns = (dur.as_nanos() / 100).clamp(1_000, 2_500_000) as i64;
            let due = -ticks_100ns;
            let handles = [HANDLE(evt.0 as _), tmr];
            unsafe {
                if SetWaitableTimer(tmr, &due, 0, None, None, false).is_ok() {
                    let fallback_ms = dur.as_millis().clamp(1, 300) as u32 + 5;
                    let _ = WaitForMultipleObjects(&handles, false, fallback_ms);
                    return;
                }
            }
        }
        thread::sleep(dur.min(Duration::from_millis(20)));
    }
}

impl Drop for MuxWaiter {
    fn drop(&mut self) {
        unsafe {
            if let Some(evt) = self.sock_evt.take() {
                let _ = WSACloseEvent(evt);
            }
            if let Some(tmr) = self.timer.take() {
                let _ = CloseHandle(tmr);
            }
        }
    }
}

fn is_srtp_media_packet(buf: &[u8]) -> bool {
    // RFC 5764 + RFC 5761: STUN (0..3), DTLS/SCTP (20..63), and RTCP (b1 192..223) bypass pacing
    buf.len() >= 12 && (buf[0] >> 6) == 2 && !(192..=223).contains(&buf[1])
}

#[derive(Clone, Copy)]
struct CongestionSample {
    loss: f32,
    nack_ratio: f32,
    dplis: u64,
    rtt_ms: u32,
    baseline_rtt_ms: u32,
    dpkts: u64,
}

fn adapt_bitrate(cur_bps: u32, max_bps: u32, c: CongestionSample) -> u32 {
    let floor = WEB_MIN_BITRATE_BPS.min(max_bps);
    // str0m keeps MediaEgressStats.rtt sticky between RRs; ignore stale RTT/loss on idle screens
    // unless repeated PLIs explicitly demand recovery.
    if c.dpkts < 15 && c.dplis < 2 {
        return cur_bps.clamp(floor, max_bps);
    }
    let rtt_excess = c.rtt_ms.saturating_sub(c.baseline_rtt_ms);
    if c.loss > 0.03
        || c.nack_ratio > 0.04
        || c.dplis >= 2
        || (rtt_excess > 40 && c.rtt_ms > 60)
    {
        ((cur_bps as u64 * 75) / 100).max(floor as u64) as u32
    } else if c.loss > 0.015
        || c.nack_ratio > 0.02
        || (rtt_excess > 25 && c.rtt_ms > 45)
    {
        ((cur_bps as u64 * 88) / 100).max(floor as u64) as u32
    } else if c.dpkts >= 25
        && c.loss <= 0.005
        && c.nack_ratio <= 0.008
        && c.dplis == 0
        && rtt_excess <= 15
    {
        let step = (cur_bps / 8).max(600_000);
        cur_bps.saturating_add(step).clamp(floor, max_bps)
    } else {
        cur_bps.clamp(floor, max_bps)
    }
}

fn should_request_keyframe(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|prev| now.saturating_duration_since(prev) < PLI_COOLDOWN) {
        return false;
    }
    *last = Some(now);
    true
}

fn compute_monotonic_rtp_ticks(
    base_us: &mut Option<u64>,
    last_ticks: &mut Option<u64>,
    timestamp_us: u64,
) -> u64 {
    let base = *base_us.get_or_insert(timestamp_us);
    let raw = timestamp_us.saturating_sub(base).saturating_mul(90) / 1000;
    let ticks = match *last_ticks {
        Some(prev) if raw <= prev => prev.saturating_add(90), // >= 1 ms monotonic step
        _ => raw,
    };
    *last_ticks = Some(ticks);
    ticks
}

fn ensure_mux() -> Result<(Sender<OfferRequest>, WakeSignal), String> {
    let mut guard = WEBRTC_MUX.lock().unwrap();
    if let Some(ref h) = *guard {
        return Ok((h.offer_tx.clone(), h.wake.try_clone()));
    }

    let udp_sock = UdpSocket::bind(("0.0.0.0", WEBRTC_UDP_PORT))
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
        .map_err(|e| format!("bind WebRTC UDP: {e}"))?;
    tune_udp_buffers(&udp_sock, UDP_SOCKET_BUF_BYTES);
    let _ = udp_sock.set_nonblocking(true);
    let local_port = udp_sock.local_addr().map_err(|e| e.to_string())?.port();

    let wake_sock = UdpSocket::bind("127.0.0.1:0").ok();
    let wake_addr = wake_sock.as_ref().and_then(|s| s.local_addr().ok());
    let wake = WakeSignal {
        sock: wake_sock,
        target: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), local_port),
        pending: Arc::new(AtomicBool::new(false)),
    };

    let (offer_tx, offer_rx) = mpsc::channel::<OfferRequest>();
    let mux_wake = wake.try_clone();

    thread::Builder::new()
        .name("host-webrtc-mux".into())
        .spawn(move || {
            run_webrtc_mux(udp_sock, local_port, wake_addr, mux_wake, offer_rx);
        })
        .map_err(|e| format!("spawn webrtc mux: {e}"))?;

    let ret_wake = wake.try_clone();
    *guard = Some(MuxHandle {
        offer_tx: offer_tx.clone(),
        wake,
    });
    Ok((offer_tx, ret_wake))
}

/// Accepts a browser WebRTC SDP Offer on the shared firewall-allowed UDP port (`48724`).
/// Virtual display & video capture are NOT started until the browser authenticates the 6-digit PIN
/// inside the DTLS-encrypted `control` DataChannel (binding both DTLS fingerprints).
pub fn accept_web_offer(
    state: Arc<HostState>,
    offer_sdp: &str,
    req_w: u32,
    req_h: u32,
    req_hz: u32,
) -> Result<WebOfferResponse, String> {
    let (offer_tx, wake) = ensure_mux()?;
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    offer_tx
        .send(OfferRequest {
            state,
            offer_sdp: offer_sdp.to_string(),
            req_w,
            req_h,
            req_hz,
            reply_tx,
        })
        .map_err(|_| "WebRTC mux unavailable".to_string())?;
    wake.trigger();
    reply_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "WebRTC offer timed out".to_string())?
}

fn create_session_on_mux(
    req: OfferRequest,
    udp_sock: &UdpSocket,
    local_port: u16,
    candidate_ips: &[Ipv4Addr],
    wake: &WakeSignal,
    sessions: &mut Vec<WebRtcSession>,
) -> Result<WebOfferResponse, String> {
    let client_fp = extract_sdp_fingerprint(&req.offer_sdp)
        .ok_or_else(|| "SDP offer missing a=fingerprint:sha-256".to_string())?;

    if sessions.len() >= MAX_CONCURRENT_WEBRTC_SESSIONS {
        // Evict the oldest unauthenticated session so stale tabs or scanners never lock out real users
        if let Some(pos) = sessions.iter().position(|s| !s.authenticated) {
            let mut old = sessions.remove(pos);
            old.teardown(udp_sock);
        } else {
            return Err("Too many active Web sessions — try again in a few seconds".into());
        }
    }

    let now = Instant::now();
    let max_bps = req.state.bitrate_mbps.load(Ordering::Relaxed).clamp(4, 30) * 1_000_000;
    // Start WebRTC gently at <= 6 Mbps so home Wi-Fi never bufferbloats on second 1,
    // then ramp cleanly up to max_bps when RTT/NACKs/loss stay clean.
    let init_bps = max_bps.min(WEB_START_BITRATE_CAP_BPS);
    let mut rtc = Rtc::builder()
        .set_ice_lite(true)
        .clear_codecs()
        .enable_h264(true)
        .set_send_buffer_video(WEBRTC_SEND_BUFFER_PACKETS)
        .set_stats_interval(Some(Duration::from_secs(1)))
        .build(now);

    for &ip in candidate_ips {
        let addr = SocketAddr::new(IpAddr::V4(ip), local_port);
        if let Ok(c) = Candidate::host(addr, "udp") {
            rtc.add_local_candidate(c);
        }
    }

    let offer = SdpOffer::from_sdp_string(&req.offer_sdp)
        .map_err(|e| format!("Invalid SDP offer: {e}"))?;
    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|e| format!("accept_offer: {e}"))?;
    let answer_sdp = answer.to_sdp_string();
    let host_fp = extract_sdp_fingerprint(&answer_sdp)
        .ok_or_else(|| "SDP answer missing fingerprint".to_string())?;

    let host_nonce_hex = hex_encode(&random_bytes::<16>());
    let (ctl_tx, ctl_rx) = mpsc::channel::<WebCtl>();
    let (video_tx, video_rx) = mpsc::sync_channel::<WebVideoFrame>(WEBRTC_VIDEO_QUEUE_DEPTH);
    let force_keyframe = Arc::new(AtomicBool::new(true));
    let sink = Arc::new(WebRtcSink {
        ctl_tx: Mutex::new(ctl_tx),
        video_tx: Mutex::new(video_tx),
        force_keyframe: force_keyframe.clone(),
        wake: wake.try_clone(),
        latest_cursor: AtomicU64::new(0),
        cursor_dirty: AtomicBool::new(false),
        closed: AtomicBool::new(false),
    });
    let resize = Arc::new(DynamicResize::new(
        req.req_w.clamp(800, 3840),
        req.req_h.clamp(600, 2160),
        req.req_hz.clamp(30, 120),
    ));
    resize.set_target_bitrate_bps(init_bps);

    sessions.push(WebRtcSession {
        state: req.state,
        rtc,
        sink,
        ctl_rx,
        video_rx,
        force_keyframe,
        resize,
        host_nonce_hex: host_nonce_hex.clone(),
        host_fp,
        client_fp,
        video_mid: None,
        control_cid: None,
        cursor_cid: None,
        authenticated: false,
        auth_failed: false,
        reject_at: None,
        close_at: None,
        created_at: now,
        last_activity: now,
        next_timeout: None,
        rtp_base_us: None,
        last_rtp_ticks: None,
        last_keyframe_req: None,
        paced_tx: VecDeque::new(),
        pace_next: None,
        pace_window_start: now,
        pace_window_bytes: 0,
        cur_target_bps: init_bps,
        baseline_rtt_ms: None,
        prev_nacks: 0,
        prev_plis: 0,
        prev_packets: 0,
        dead: false,
        peer_gone: false,
        #[cfg(test)]
        timeout_ticks: 0,
    });

    Ok(WebOfferResponse {
        answer_sdp,
        host_nonce_hex,
    })
}

/// Drains `s.rtc.poll_output()` completely until `Output::Timeout` (upholding `str0m`'s
/// single-mutation invariant) and flushes any control-channel replies produced by events.
/// Returns `true` if this session just passed DTLS-bound PIN authentication.
struct WebAuthCtx<'a> {
    host_nonce: &'a str,
    client_nonce: &'a str,
    host_fp: &'a str,
    client_fp: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
enum WebAuthOutcome {
    Ok { new_token: Option<[u8; 32]> },
    Err(&'static str),
}

fn verify_web_auth(
    mode: Option<&str>,
    proof_hex: &str,
    pin: &str,
    paired_keys: &[[u8; 32]],
    is_private_net: bool,
    ctx: &WebAuthCtx<'_>,
) -> WebAuthOutcome {
    let Some(got) = hex_decode_32(proof_hex) else {
        return WebAuthOutcome::Err(r#"{"t":"auth_err","msg":"Invalid 6-digit PIN"}"#);
    };

    if mode == Some("token") {
        if !is_private_net {
            return WebAuthOutcome::Err(
                r#"{"t":"auth_err","msg":"Host network is Public — enter 6-digit PIN"}"#,
            );
        }
        let mut matched = false;
        for key in paired_keys {
            let key_hex = hex_encode(key);
            let expected = derive_web_auth_proof(
                &key_hex,
                ctx.host_nonce,
                ctx.client_nonce,
                ctx.host_fp,
                ctx.client_fp,
            );
            if ct_eq(&expected, &got) {
                matched = true;
            }
        }
        return if matched {
            WebAuthOutcome::Ok { new_token: None }
        } else {
            WebAuthOutcome::Err(
                r#"{"t":"auth_err","clear_token":true,"msg":"Pairing revoked — enter 6-digit PIN"}"#,
            )
        };
    }

    let expected =
        derive_web_auth_proof(pin, ctx.host_nonce, ctx.client_nonce, ctx.host_fp, ctx.client_fp);
    if ct_eq(&expected, &got) {
        let new_token = if is_private_net { Some(random_bytes::<32>()) } else { None };
        WebAuthOutcome::Ok { new_token }
    } else {
        WebAuthOutcome::Err(r#"{"t":"auth_err","msg":"Invalid 6-digit PIN"}"#)
    }
}

fn drain_session_outputs(s: &mut WebRtcSession, udp_sock: &UdpSocket) -> bool {
    let mut just_authed = false;
    let mut pending_replies: VecDeque<(ChannelId, Vec<u8>)> = VecDeque::new();

    loop {
        if s.dead {
            return just_authed;
        }
        loop {
            match s.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    s.next_timeout = Some(t);
                    break;
                }
                Ok(Output::Transmit(tx)) => {
                    s.send_or_pace(udp_sock, tx.destination, &tx.contents);
                }
                Ok(Output::Event(ev)) => match ev {
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        s.dead = true;
                        s.peer_gone = true;
                        return just_authed;
                    }
                    Event::MediaAdded(m) => {
                        if m.kind == MediaKind::Video {
                            s.video_mid = Some(m.mid);
                        }
                    }
                    Event::KeyframeRequest(_) => {
                        let req_now = Instant::now();
                        let repeat_pli = s
                            .last_keyframe_req
                            .is_some_and(|prev| req_now.saturating_duration_since(prev) < Duration::from_secs(2));
                        if should_request_keyframe(&mut s.last_keyframe_req, req_now) {
                            s.force_keyframe.store(true, Ordering::Relaxed);
                            // Ignore initial handshake PLIs during the first 3s; back off on real mid-stream repeats
                            if repeat_pli && s.created_at.elapsed() >= Duration::from_secs(3) {
                                let max_bps =
                                    s.state.bitrate_mbps.load(Ordering::Relaxed).clamp(4, 30) * 1_000_000;
                                let floor = WEB_MIN_BITRATE_BPS.min(max_bps);
                                let reduced = ((s.cur_target_bps as u64 * 82) / 100).max(floor as u64) as u32;
                                if reduced < s.cur_target_bps {
                                    s.cur_target_bps = reduced;
                                    s.resize.set_target_bitrate_bps(reduced);
                                }
                            }
                        }
                    }
                    Event::MediaEgressStats(st) => {
                        let dnacks = st.nacks.saturating_sub(s.prev_nacks);
                        let dplis = st.plis.saturating_sub(s.prev_plis);
                        let dpkts = st.packets.saturating_sub(s.prev_packets);
                        s.prev_nacks = st.nacks;
                        s.prev_plis = st.plis;
                        s.prev_packets = st.packets;

                        let max_bps =
                            s.state.bitrate_mbps.load(Ordering::Relaxed).clamp(4, 30) * 1_000_000;
                        let loss = st.loss.unwrap_or(0.0);
                        let rtt_ms = st.rtt.map(|d| d.as_millis().min(u32::MAX as u128) as u32).unwrap_or(0);
                        if dpkts >= 15 && loss <= 0.005 && dnacks == 0 && dplis == 0 && rtt_ms > 0 {
                            s.baseline_rtt_ms = Some(match s.baseline_rtt_ms {
                                None => rtt_ms,
                                Some(prev) if rtt_ms < prev => rtt_ms,
                                Some(prev) if rtt_ms <= prev.saturating_add(15) => prev.saturating_add(1).min(rtt_ms),
                                Some(prev) => prev,
                            });
                        }
                        let sample = CongestionSample {
                            loss,
                            nack_ratio: if dpkts > 0 { dnacks as f32 / dpkts as f32 } else { 0.0 },
                            dplis,
                            rtt_ms,
                            baseline_rtt_ms: s.baseline_rtt_ms.unwrap_or(rtt_ms),
                            dpkts,
                        };
                        let next = adapt_bitrate(s.cur_target_bps, max_bps, sample);
                        if next != s.cur_target_bps {
                            s.cur_target_bps = next;
                            s.resize.set_target_bitrate_bps(next);
                        }
                    }
                    Event::ChannelOpen(cid, label) => {
                        s.last_activity = Instant::now();
                        if label == "control" {
                            s.control_cid = Some(cid);
                        } else if label == "cursor" {
                            s.cursor_cid = Some(cid);
                        }
                    }
                    Event::ChannelClose(cid) => {
                        if Some(cid) == s.control_cid {
                            s.dead = true;
                            s.peer_gone = true;
                            return just_authed;
                        }
                    }
                    Event::ChannelData(cd) => {
                        s.last_activity = Instant::now();
                        if Some(cd.id) == s.control_cid && !cd.binary {
                            let text = String::from_utf8_lossy(&cd.data);
                            match json_str_field(&text, "t").as_deref() {
                                Some("auth") if !s.authenticated && !s.auth_failed => {
                                    let mode = json_str_field(&text, "mode");
                                    let cn = json_str_field(&text, "cn").unwrap_or_default();
                                    let proof_hex =
                                        json_str_field(&text, "proof").unwrap_or_default();
                                    let pin = s.state.pin.lock().unwrap().clone();
                                    let paired_keys = s.state.paired_keys.lock().unwrap().clone();
                                    let is_private_net = is_active_network_private();
                                    let ctx = WebAuthCtx {
                                        host_nonce: &s.host_nonce_hex,
                                        client_nonce: &cn,
                                        host_fp: &s.host_fp,
                                        client_fp: &s.client_fp,
                                    };
                                    match verify_web_auth(
                                        mode.as_deref(),
                                        &proof_hex,
                                        &pin,
                                        &paired_keys,
                                        is_private_net,
                                        &ctx,
                                    ) {
                                        WebAuthOutcome::Ok { new_token } => {
                                            s.authenticated = true;
                                            just_authed = true;
                                            if let (Some(w), Some(h)) = (
                                                json_u32_field(&text, "w"),
                                                json_u32_field(&text, "h"),
                                            ) {
                                                let hz = json_u32_field(&text, "hz").unwrap_or(60);
                                                s.resize.request(w, h, hz);
                                                s.resize.pending.store(false, Ordering::Relaxed);
                                            }
                                            let reply = if let Some(tok) = new_token {
                                                s.state.add_paired_key(tok);
                                                format!(
                                                    "{{\"t\":\"auth_ok\",\"token\":\"{}\"}}",
                                                    hex_encode(&tok)
                                                )
                                                .into_bytes()
                                            } else {
                                                b"{\"t\":\"auth_ok\"}".to_vec()
                                            };
                                            pending_replies.push_back((cd.id, reply));
                                            // ONLY start VDD + Capture + NVENC after DTLS-bound verification passes!
                                            let st = s.state.clone();
                                            let sk = s.sink.clone();
                                            let rs = s.resize.clone();
                                            let kf = s.force_keyframe.clone();
                                            let client_label = json_str_field(&text, "name")
                                                .unwrap_or_else(|| "Web Browser".into());
                                            let _ = thread::Builder::new()
                                                .name("host-web-pipeline".into())
                                                .spawn(move || {
                                                    run_streaming_pipeline(
                                                        st, sk, client_label, rs, kf, true,
                                                    );
                                                });
                                        }
                                        WebAuthOutcome::Err(err_json) => {
                                            s.auth_failed = true;
                                            s.reject_at = Some((
                                                Instant::now() + Duration::from_secs(1),
                                                cd.id,
                                                err_json,
                                            ));
                                        }
                                    }
                                }
                                Some("ping") => {
                                    if let Some(ts) = json_u64_field(&text, "ts") {
                                        pending_replies.push_back((
                                            cd.id,
                                            format!("{{\"t\":\"pong\",\"ts\":{ts}}}").into_bytes(),
                                        ));
                                    }
                                }
                                Some("resize") if s.authenticated => {
                                    if let (Some(w), Some(h)) = (
                                        json_u32_field(&text, "w"),
                                        json_u32_field(&text, "h"),
                                    ) {
                                        let hz = json_u32_field(&text, "hz").unwrap_or(60);
                                        s.resize.request(w, h, hz);
                                    }
                                }
                                Some("keyframe") if s.authenticated => {
                                    s.force_keyframe.store(true, Ordering::Relaxed);
                                }
                                Some("bye") => {
                                    s.dead = true;
                                    s.peer_gone = true;
                                    return just_authed;
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                },
                Err(_) => {
                    s.dead = true;
                    s.peer_gone = true;
                    return just_authed;
                }
            }
        }

        if let Some((cid, payload)) = pending_replies.pop_front() {
            if let Some(mut ch) = s.rtc.channel(cid) {
                let _ = ch.write(false, &payload);
            }
        } else {
            break;
        }
    }
    just_authed
}

fn retire_other_authed_sessions(sessions: &mut [WebRtcSession], winner: usize) {
    for (idx, s) in sessions.iter_mut().enumerate() {
        if idx != winner && s.authenticated {
            s.dead = true;
        }
    }
}

fn dispatch_udp_packet(
    sessions: &mut [WebRtcSession],
    data: &[u8],
    source: SocketAddr,
    candidate_ips: &[Ipv4Addr],
    local_port: u16,
    udp_sock: &UdpSocket,
) -> (bool, Option<usize>) {
    let dest = match_local_dest(source, candidate_ips, local_port);
    let Ok(recv) = Receive::new(Protocol::Udp, source, dest, data) else {
        return (false, None);
    };
    let input = Input::Receive(Instant::now(), recv);
    for (idx, s) in sessions.iter_mut().enumerate() {
        if !s.dead && s.rtc.accepts(&input) {
            if s.rtc.handle_input(input).is_err() {
                s.dead = true;
                s.peer_gone = true;
                return (true, None);
            }
            let authed = if drain_session_outputs(s, udp_sock) {
                Some(idx)
            } else {
                None
            };
            return (true, authed);
        }
    }
    (false, None)
}

/// Runs one iteration of session timer/output servicing, non-blocking UDP draining, and media/cursor
/// transmission. Returns `true` if any network or media work occurred (caller should loop immediately
/// without blocking on `udp_sock`).
fn step_mux_active(
    sessions: &mut Vec<WebRtcSession>,
    udp_sock: &UdpSocket,
    udp_buf: &mut [u8],
    candidate_ips: &[Ipv4Addr],
    local_port: u16,
    wake_addr: Option<SocketAddr>,
) -> bool {
    let now = Instant::now();
    let mut newly_authed_idx: Option<usize> = None;

    // 2. Check liveness, reject timers, initial poll, and ALWAYS drive expired str0m timeouts
    //    even under continuous video/cursor/wake traffic so ICE/DTLS/SCTP/RTCP timers never starve.
    for (idx, s) in sessions.iter_mut().enumerate() {
        if s.state.shutdown.load(Ordering::Relaxed)
            || s.sink.is_closed()
            || !s.rtc.is_alive()
            || (!s.authenticated && s.created_at.elapsed() > Duration::from_secs(20))
            || (s.authenticated && s.last_activity.elapsed() > Duration::from_secs(15))
            || s.close_at.is_some_and(|t| now >= t)
        {
            s.dead = true;
            continue;
        }

        if s.next_timeout.is_none() && drain_session_outputs(s, udp_sock) {
            newly_authed_idx = Some(idx);
        }

        if !s.dead {
            s.flush_paced_tx(udp_sock, now);
        }

        // Deliver delayed auth error non-blockingly so other sessions never stutter
        if !s.dead {
            if let Some((t, cid, err_json)) = s.reject_at {
                if now >= t {
                    s.reject_at = None;
                    if let Some(mut ch) = s.rtc.channel(cid) {
                        let _ = ch.write(false, err_json.as_bytes());
                    }
                    // Give SCTP 200ms to deliver/retransmit auth_err over Wi-Fi before closing
                    s.close_at = Some(now + Duration::from_millis(200));
                    if drain_session_outputs(s, udp_sock) {
                        newly_authed_idx = Some(idx);
                    }
                }
            }
        }

        if !s.dead && s.next_timeout.is_some_and(|t| now >= t) {
            if s.rtc.handle_input(Input::Timeout(now)).is_err() {
                s.dead = true;
                s.peer_gone = true;
            } else {
                #[cfg(test)]
                {
                    s.timeout_ticks += 1;
                }
                if drain_session_outputs(s, udp_sock) {
                    newly_authed_idx = Some(idx);
                }
            }
        }
    }

    if let Some(winner) = newly_authed_idx {
        retire_other_authed_sessions(sessions, winner);
    }

    // Remove dead sessions cleanly without blocking UDP 48724 on VDD teardown
    let mut i = 0;
    while i < sessions.len() {
        if sessions[i].dead {
            let mut dead = sessions.remove(i);
            dead.teardown(udp_sock);
        } else {
            i += 1;
        }
    }

    // 3. Non-blocking drain of arrived UDP packets across all active sessions
    //    (skip loopback wake bytes independently so they never crowd out RTCP NACK/TWCC feedback)
    let mut drained_net = false;
    let mut net_pkts = 0usize;
    let mut wake_skips = 0usize;
    while net_pkts < 64 && wake_skips < 256 {
        match udp_sock.recv_from(udp_buf) {
            Ok((n, source)) => {
                if n == 1 && Some(source) == wake_addr {
                    wake_skips += 1;
                    continue;
                }
                let (matched, authed) = dispatch_udp_packet(
                    sessions,
                    &udp_buf[..n],
                    source,
                    candidate_ips,
                    local_port,
                    udp_sock,
                );
                if let Some(winner) = authed {
                    retire_other_authed_sessions(sessions, winner);
                }
                if matched {
                    drained_net = true;
                }
                net_pkts += 1;
            }
            Err(_) => break,
        }
    }

    // 4. Push cursor, reliable control/cursor-shape, and queued video frames (1 video write per cycle)
    let mut did_work = false;
    let mut newly_authed_step4: Option<usize> = None;
    for (idx, s) in sessions.iter_mut().enumerate() {
        if s.dead {
            continue;
        }
        if s.authenticated && s.sink.cursor_dirty.swap(false, Ordering::AcqRel) {
            if let Some(cid) = s.cursor_cid {
                if let Some(mut ch) = s.rtc.channel(cid) {
                    let (seq, x, y, vis) =
                        unpack_cursor_u64(s.sink.latest_cursor.load(Ordering::Acquire));
                    let mut pkt = [0u8; 9];
                    pkt[0..4].copy_from_slice(&seq.to_le_bytes());
                    pkt[4..6].copy_from_slice(&x.to_le_bytes());
                    pkt[6..8].copy_from_slice(&y.to_le_bytes());
                    pkt[8] = u8::from(vis);
                    let _ = ch.write(true, &pkt);
                    if drain_session_outputs(s, udp_sock) {
                        newly_authed_step4 = Some(idx);
                    }
                    did_work = true;
                }
            }
        }

        if s.dead {
            continue;
        }
        if let Ok(ctl) = s.ctl_rx.try_recv() {
            match ctl {
                WebCtl::Close => s.dead = true,
                WebCtl::ControlJson(msg) => {
                    if let Some(cid) = s.control_cid {
                        if let Some(mut ch) = s.rtc.channel(cid) {
                            let _ = ch.write(false, msg.as_bytes());
                            if drain_session_outputs(s, udp_sock) {
                                newly_authed_step4 = Some(idx);
                            }
                        }
                    }
                }
                WebCtl::CursorShapeBin(bin) => {
                    if let Some(cid) = s.control_cid {
                        if let Some(mut ch) = s.rtc.channel(cid) {
                            let _ = ch.write(true, &bin);
                            if drain_session_outputs(s, udp_sock) {
                                newly_authed_step4 = Some(idx);
                            }
                        }
                    }
                }
            }
            did_work = true;
            continue;
        }

        if !s.dead && s.authenticated {
            if let Ok(vf) = s.video_rx.try_recv() {
                if vf.keyframe && !s.paced_tx.is_empty() {
                    // Drop stale unsent packets from pre-IDR frames so recovery reaches viewer immediately
                    s.paced_tx.clear();
                    s.pace_next = None;
                }
                if let Some(mid) = s.video_mid {
                    if let Some(writer) = s.rtc.writer(mid) {
                        if let Some(pt) = select_h264_pt(writer.payload_params()) {
                            let ticks_90k = compute_monotonic_rtp_ticks(
                                &mut s.rtp_base_us,
                                &mut s.last_rtp_ticks,
                                vf.timestamp_us,
                            );
                            let mt = MediaTime::new(ticks_90k, Frequency::NINETY_KHZ);
                            let write_now = Instant::now();
                            if writer.write(pt, write_now, mt, vf.data).is_err() {
                                s.force_keyframe.store(true, Ordering::Relaxed);
                            }
                            if drain_session_outputs(s, udp_sock) {
                                newly_authed_step4 = Some(idx);
                            }
                            // Immediately payload & enter pacer on the same cycle (avoids extra mux turn)
                            let flush_now = Instant::now();
                            if !s.dead && s.next_timeout.is_some_and(|t| flush_now >= t) {
                                if s.rtc.handle_input(Input::Timeout(flush_now)).is_err() {
                                    s.dead = true;
                                    s.peer_gone = true;
                                } else {
                                    #[cfg(test)]
                                    {
                                        s.timeout_ticks += 1;
                                    }
                                    if drain_session_outputs(s, udp_sock) {
                                        newly_authed_step4 = Some(idx);
                                    }
                                }
                            }
                        }
                    }
                }
                did_work = true;
            }
        }
    }
    if let Some(winner) = newly_authed_step4 {
        retire_other_authed_sessions(sessions, winner);
    }

    drained_net || did_work || wake_skips > 0
}

fn run_webrtc_mux(
    udp_sock: UdpSocket,
    local_port: u16,
    wake_addr: Option<SocketAddr>,
    wake: WakeSignal,
    offer_rx: Receiver<OfferRequest>,
) {
    let mut sessions: Vec<WebRtcSession> = Vec::with_capacity(MAX_CONCURRENT_WEBRTC_SESSIONS);
    let mut candidate_ips = collect_local_candidate_ips();
    let mut udp_buf = vec![0u8; 2048];
    let waiter = MuxWaiter::new(&udp_sock);

    loop {
        // Clear both coalescing flag & Winsock FD_READ event BEFORE draining queues/socket
        // so any packet or producer write after this point re-arms the waiter with zero race.
        wake.pending.store(false, Ordering::SeqCst);
        waiter.reset_sock_event();

        // 1. Accept any newly posted SDP offers immediately
        while let Ok(req) = offer_rx.try_recv() {
            candidate_ips = collect_local_candidate_ips();
            let reply = req.reply_tx.clone();
            let res = create_session_on_mux(
                req,
                &udp_sock,
                local_port,
                &candidate_ips,
                &wake,
                &mut sessions,
            );
            let _ = reply.send(res);
        }

        if step_mux_active(
            &mut sessions,
            &udp_sock,
            &mut udp_buf,
            &candidate_ips,
            local_port,
            wake_addr,
        ) {
            continue;
        }

        // 5. High-res event-driven wait until UDP packet, loopback wake, or earliest pacer/RTCP deadline
        let now = Instant::now();
        let wait = if sessions.is_empty() {
            Duration::from_millis(250)
        } else {
            let mut earliest = now + Duration::from_millis(20);
            for s in &sessions {
                if let Some(t) = s.next_timeout {
                    if t < earliest {
                        earliest = t;
                    }
                }
                if let Some(t) = s.pace_next {
                    if t < earliest {
                        earliest = t;
                    }
                }
                if let Some((t, _, _)) = s.reject_at {
                    if t < earliest {
                        earliest = t;
                    }
                }
                if let Some(t) = s.close_at {
                    if t < earliest {
                        earliest = t;
                    }
                }
            }
            if earliest <= now {
                continue;
            }
            earliest
                .saturating_duration_since(now)
                .clamp(Duration::from_micros(250), Duration::from_millis(20))
        };
        waiter.wait(wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_dtls_fingerprint_and_matches_web_auth_vector() {
        let sdp = "v=0\r\na=fingerprint:sha-256 AA:BB:CC:DD\r\n";
        assert_eq!(extract_sdp_fingerprint(sdp), Some("AA:BB:CC:DD".into()));

        let proof = derive_web_auth_proof("123456", "0011", "2233", "AA:BB", "CC:DD");
        let hex = hex_encode(&proof);
        assert_eq!(hex.len(), 64);
        assert_eq!(hex_decode_32(&hex), Some(proof));
    }

    #[test]
    fn json_parser_handles_escapes_surrogates_and_rejects_malformed() {
        let payload = r#"{"sdp":"v=0\r\na=desc:\"w\":999\r\n","w":1920,"h":1080,"hz":60,"ts":5000000000,"name":"PC \uD83D\uDE00 \"t\":\"fake\""}"#;
        assert_eq!(json_u32_field(payload, "w"), Some(1920));
        assert_eq!(json_u32_field(payload, "h"), Some(1080));
        assert_eq!(json_u32_field(payload, "hz"), Some(60));
        assert_eq!(json_u64_field(payload, "ts"), Some(5_000_000_000));
        assert_eq!(json_str_field(payload, "t"), None);
        assert_eq!(
            json_str_field(payload, "name").as_deref(),
            Some("PC \u{1F600} \"t\":\"fake\"")
        );
        assert!(json_str_field(payload, "sdp").unwrap().contains("\r\n"));

        // Malformed inputs must be rejected
        assert_eq!(json_str_field(r#"{"a":,"sdp":"v=0"}"#, "sdp"), None);
        assert_eq!(json_u32_field(r#"{"w":1920abc}"#, "w"), None);
        assert_eq!(json_u32_field(r#"{"w":-10}"#, "w"), None);
        assert_eq!(json_str_field(r#"{"x":"\uZZZZ"}"#, "x"), None);
    }

    #[test]
    fn cursor_pack_unpack_preserves_negative_and_boundary_coords() {
        for &(seq, x, y, vis) in &[
            (1u32, 0i16, 0i16, true),
            (42, 3839, 2159, true),
            (0x7FFF_FFFF, -100, -200, false),
        ] {
            let p = pack_cursor_u64(seq, x, y, vis);
            assert_eq!(unpack_cursor_u64(p), (seq, x, y, vis));
        }
    }

    #[test]
    fn candidate_filter_excludes_vpn_and_virtual_adapters() {
        let adapters = vec![
            ("Ethernet".into(), Ipv4Addr::new(192, 168, 1, 238)),
            ("Radmin VPN".into(), Ipv4Addr::new(26, 31, 234, 234)),
            ("Tailscale".into(), Ipv4Addr::new(100, 64, 0, 1)),
            ("vEthernet (WSL)".into(), Ipv4Addr::new(172, 21, 16, 1)),
            ("Wi-Fi".into(), Ipv4Addr::new(192, 168, 137, 1)),
        ];
        let cands = filter_local_candidate_ips(Some(Ipv4Addr::new(192, 168, 1, 238)), &adapters);
        assert_eq!(
            cands,
            vec![
                Ipv4Addr::new(192, 168, 1, 238),
                Ipv4Addr::new(192, 168, 137, 1),
                Ipv4Addr::LOCALHOST,
            ]
        );
    }

    #[test]
    fn matches_local_dest_by_subnet_and_loopback() {
        let cands = vec![
            Ipv4Addr::new(192, 168, 1, 238),
            Ipv4Addr::new(192, 168, 137, 1),
            Ipv4Addr::LOCALHOST,
        ];
        assert_eq!(
            match_local_dest(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 50000), &cands, 48724),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 48724)
        );
        assert_eq!(
            match_local_dest(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 137, 42)), 50000), &cands, 48724),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 137, 1)), 48724)
        );
        assert_eq!(
            match_local_dest(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55)), 50000), &cands, 48724),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 238)), 48724)
        );
    }

    #[test]
    fn shared_mux_evicts_unauth_offers_and_keeps_single_udp_port() {
        let state = HostState::load();
        // Build a valid WebRTC SDP Offer via str0m itself
        let mut client = Rtc::builder().clear_codecs().enable_h264(true).build(Instant::now());
        let mut api = client.sdp_api();
        api.add_media(MediaKind::Video, str0m::media::Direction::RecvOnly, None, None, None);
        api.add_channel("control".into());
        let (offer, _) = api.apply().unwrap();
        let offer_sdp = offer.to_sdp_string();

        let mut ports = Vec::new();
        // 6 sequential unauthenticated offers (> MAX_CONCURRENT_WEBRTC_SESSIONS = 4) must ALL succeed on the same UDP port
        for _ in 0..6 {
            let resp = accept_web_offer(state.clone(), &offer_sdp, 1920, 1080, 60)
                .expect("mux must evict oldest unauth session instead of locking out");
            let cand_line = resp
                .answer_sdp
                .lines()
                .find(|l| l.starts_with("a=candidate:"))
                .expect("host candidate line");
            let port: u16 = cand_line.split_whitespace().nth(5).unwrap().parse().unwrap();
            ports.push(port);
        }
        assert!(ports.iter().all(|&p| p == ports[0]), "all offers must share one UDP port: {ports:?}");
    }

    #[test]
    fn video_queue_caps_backlog_and_requests_keyframe_on_overflow() {
        let (ctl_tx, _ctl_rx) = mpsc::channel();
        let (video_tx, video_rx) = mpsc::sync_channel(WEBRTC_VIDEO_QUEUE_DEPTH);
        let force_kf = Arc::new(AtomicBool::new(false));
        let sink = WebRtcSink {
            ctl_tx: Mutex::new(ctl_tx),
            video_tx: Mutex::new(video_tx),
            force_keyframe: force_kf.clone(),
            wake: WakeSignal {
                sock: None,
                target: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9),
                pending: Arc::new(AtomicBool::new(false)),
            },
            latest_cursor: AtomicU64::new(0),
            cursor_dirty: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        };
        const { assert!(WEBRTC_VIDEO_QUEUE_DEPTH <= 4) };
        for i in 0..WEBRTC_VIDEO_QUEUE_DEPTH {
            assert!(sink.send_video_frame(i as u64 * 16_666, i == 0, vec![0, 0, 0, 1, 0x65]));
        }
        assert!(!force_kf.load(Ordering::Relaxed));
        // Overflow frame must drop non-blockingly and request an IDR recovery frame
        assert!(sink.send_video_frame(999_999, false, vec![0, 0, 0, 1, 0x41]));
        assert!(force_kf.load(Ordering::Relaxed));
        let mut drained = 0;
        while video_rx.try_recv().is_ok() {
            drained += 1;
        }
        assert_eq!(drained, WEBRTC_VIDEO_QUEUE_DEPTH);
    }

    #[test]
    fn continuous_video_and_cursor_traffic_does_not_starve_str0m_timeouts() {
        // Real two-peer str0m session over loopback UDP driven by step_mux_active under continuous
        // 125fps video + 250Hz cursor + wake-packet load where step 5 recv_from NEVER times out.
        let host_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let _ = host_sock.set_nonblocking(true);
        let host_port = host_sock.local_addr().unwrap().port();
        let wake_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let wake_addr = Some(wake_sock.local_addr().unwrap());
        let wake_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host_port);

        let cli_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let cli_addr = cli_sock.local_addr().unwrap();
        let _ = cli_sock.set_nonblocking(true);

        let mut client = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .build(Instant::now());
        client.add_local_candidate(Candidate::host(cli_addr, "udp").unwrap());
        let mut api = client.sdp_api();
        api.add_media(MediaKind::Video, str0m::media::Direction::RecvOnly, None, None, None);
        let cli_ctl_cid = api.add_channel("control".into());
        let cli_cur_cid = api.add_channel("cursor".into());
        let (offer, pending) = api.apply().unwrap();

        let state = HostState::load();
        let (reply_tx, _reply_rx) = mpsc::sync_channel(1);
        let mut sessions = Vec::new();
        let cands = vec![Ipv4Addr::LOCALHOST];
        let wake_pending = Arc::new(AtomicBool::new(false));
        let wake = WakeSignal {
            sock: Some(wake_sock.try_clone().unwrap()),
            target: wake_target,
            pending: wake_pending.clone(),
        };
        let resp = create_session_on_mux(
            OfferRequest {
                state,
                offer_sdp: offer.to_sdp_string(),
                req_w: 1920,
                req_h: 1080,
                req_hz: 60,
                reply_tx,
            },
            &host_sock,
            host_port,
            &cands,
            &wake,
            &mut sessions,
        )
        .unwrap();

        let answer = str0m::change::SdpAnswer::from_sdp_string(&resp.answer_sdp).unwrap();
        client.sdp_api().accept_answer(pending, answer).unwrap();

        let mut host_buf = [0u8; 2048];
        let mut cli_buf = [0u8; 2048];
        let mut cli_ctl_open = false;
        let mut cli_cur_open = false;
        let mut cli_next_to = Instant::now();
        let mut pongs_received = 0u32;
        let mut cursor_pkts_received = 0u32;
        let mut media_pkts_received = 0u32;
        let mut bye_received = false;

        let poll_client = |client: &mut Rtc,
                           cli_sock: &UdpSocket,
                           cli_ctl_open: &mut bool,
                           cli_cur_open: &mut bool,
                           pongs: &mut u32,
                           cursors: &mut u32,
                           media: &mut u32,
                           got_bye: &mut bool|
         -> Instant {
            loop {
                match client.poll_output().unwrap() {
                    Output::Timeout(t) => return t,
                    Output::Transmit(tx) => {
                        let _ = cli_sock.send_to(&tx.contents, tx.destination);
                    }
                    Output::Event(ev) => match ev {
                        Event::ChannelOpen(cid, _) if cid == cli_ctl_cid => *cli_ctl_open = true,
                        Event::ChannelOpen(cid, _) if cid == cli_cur_cid => *cli_cur_open = true,
                        Event::ChannelData(cd) if cd.id == cli_ctl_cid && !cd.binary => {
                            let s = String::from_utf8_lossy(&cd.data);
                            match json_str_field(&s, "t").as_deref() {
                                Some("pong") => *pongs += 1,
                                Some("bye") => *got_bye = true,
                                _ => {}
                            }
                        }
                        Event::ChannelData(cd) if cd.id == cli_cur_cid && cd.binary => {
                            if cd.data.len() == 9 {
                                *cursors += 1;
                            }
                        }
                        Event::MediaData(_) => *media += 1,
                        _ => {}
                    },
                }
            }
        };

        // Phase 1: Establish ICE + DTLS + SCTP channels
        let hs_start = Instant::now();
        while (!cli_ctl_open || !cli_cur_open || sessions[0].video_mid.is_none())
            && hs_start.elapsed() < Duration::from_secs(5)
        {
            cli_next_to = poll_client(
                &mut client,
                &cli_sock,
                &mut cli_ctl_open,
                &mut cli_cur_open,
                &mut pongs_received,
                &mut cursor_pkts_received,
                &mut media_pkts_received,
                &mut bye_received,
            );
            while let Ok((n, src)) = cli_sock.recv_from(&mut cli_buf) {
                if let Ok(r) = Receive::new(Protocol::Udp, src, cli_addr, &cli_buf[..n]) {
                    let _ = client.handle_input(Input::Receive(Instant::now(), r));
                    cli_next_to = poll_client(
                        &mut client,
                        &cli_sock,
                        &mut cli_ctl_open,
                        &mut cli_cur_open,
                        &mut pongs_received,
                        &mut cursor_pkts_received,
                        &mut media_pkts_received,
                        &mut bye_received,
                    );
                }
            }
            let now = Instant::now();
            if now >= cli_next_to {
                let _ = client.handle_input(Input::Timeout(now));
            }
            wake_pending.store(false, Ordering::SeqCst);
            step_mux_active(
                &mut sessions,
                &host_sock,
                &mut host_buf,
                &cands,
                host_port,
                wake_addr,
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert!(cli_ctl_open && cli_cur_open, "control & cursor channels must open");
        assert!(sessions[0].video_mid.is_some(), "video mid must be negotiated");

        // Mark session authenticated directly (bypassing real VDD pipeline in unit test)
        sessions[0].authenticated = true;
        let sink = sessions[0].sink.clone();
        let ticks_before_flood = sessions[0].timeout_ticks;

        // Phase 2: Continuous 125fps video + 250Hz cursor + wake flood for 600ms (step 5 NEVER runs)
        let flood_start = Instant::now();
        let mut last_cur = Instant::now();
        let mut last_vid = Instant::now();
        let mut last_ping = Instant::now() - Duration::from_millis(200);
        let mut seq = 1u32;
        let mut frame_idx = 0u64;
        // Minimal Annex-B SPS + PPS + IDR-like NAL payload for H.264 RTP packetization
        let fake_nal: Vec<u8> = vec![
            0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0x8d, 0x68, 0x05, 0x00, 0x5b, 0xa1,
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80,
            0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0, 0x00, 0x00, 0x01,
        ];

        while flood_start.elapsed() < Duration::from_millis(600) {
            if last_cur.elapsed() >= Duration::from_millis(4) {
                last_cur = Instant::now();
                sink.send_cursor_pos(seq, (seq % 1920) as i16, (seq % 1080) as i16, true);
                seq += 1;
            }
            if last_vid.elapsed() >= Duration::from_millis(8) {
                last_vid = Instant::now();
                sink.send_video_frame(frame_idx * 8_000, frame_idx == 0, fake_nal.clone());
                frame_idx += 1;
            }
            if last_ping.elapsed() >= Duration::from_millis(120) {
                last_ping = Instant::now();
                if let Some(mut ch) = client.channel(cli_ctl_cid) {
                    let msg = format!("{{\"t\":\"ping\",\"ts\":{}}}", flood_start.elapsed().as_millis());
                    let _ = ch.write(false, msg.as_bytes());
                }
                cli_next_to = poll_client(
                    &mut client,
                    &cli_sock,
                    &mut cli_ctl_open,
                    &mut cli_cur_open,
                    &mut pongs_received,
                    &mut cursor_pkts_received,
                    &mut media_pkts_received,
                    &mut bye_received,
                );
            }

            // Drive host mux ONLY via step_mux_active (never blocking in step 5!)
            wake_pending.store(false, Ordering::SeqCst);
            step_mux_active(
                &mut sessions,
                &host_sock,
                &mut host_buf,
                &cands,
                host_port,
                wake_addr,
            );

            while let Ok((n, src)) = cli_sock.recv_from(&mut cli_buf) {
                if let Ok(r) = Receive::new(Protocol::Udp, src, cli_addr, &cli_buf[..n]) {
                    let _ = client.handle_input(Input::Receive(Instant::now(), r));
                    cli_next_to = poll_client(
                        &mut client,
                        &cli_sock,
                        &mut cli_ctl_open,
                        &mut cli_cur_open,
                        &mut pongs_received,
                        &mut cursor_pkts_received,
                        &mut media_pkts_received,
                        &mut bye_received,
                    );
                }
            }
            let now = Instant::now();
            if now >= cli_next_to {
                let _ = client.handle_input(Input::Timeout(now));
                cli_next_to = poll_client(
                    &mut client,
                    &cli_sock,
                    &mut cli_ctl_open,
                    &mut cli_cur_open,
                    &mut pongs_received,
                    &mut cursor_pkts_received,
                    &mut media_pkts_received,
                    &mut bye_received,
                );
            }
            thread::sleep(Duration::from_millis(1));
        }

        let ticks_during_flood = sessions[0].timeout_ticks - ticks_before_flood;
        assert!(
            ticks_during_flood >= 3,
            "str0m Input::Timeout must keep ticking repeatedly under continuous video+cursor flood (got {ticks_during_flood})"
        );
        assert!(
            pongs_received >= 3,
            "control ping/pong must stay responsive during flood (got {pongs_received})"
        );
        assert!(
            cursor_pkts_received >= 20,
            "cursor updates must stream cleanly during flood (got {cursor_pkts_received})"
        );
        assert!(
            media_pkts_received >= 10,
            "video media must stream cleanly during flood (got {media_pkts_received})"
        );

        // Phase 3: Host-initiated close must immediately flush {"t":"bye"} to the client
        sink.close();
        step_mux_active(
            &mut sessions,
            &host_sock,
            &mut host_buf,
            &cands,
            host_port,
            wake_addr,
        );
        assert!(sessions.is_empty(), "dead session must be removed on close");
        for _ in 0..20 {
            while let Ok((n, src)) = cli_sock.recv_from(&mut cli_buf) {
                if let Ok(r) = Receive::new(Protocol::Udp, src, cli_addr, &cli_buf[..n]) {
                    let _ = client.handle_input(Input::Receive(Instant::now(), r));
                    let _ = poll_client(
                        &mut client,
                        &cli_sock,
                        &mut cli_ctl_open,
                        &mut cli_cur_open,
                        &mut pongs_received,
                        &mut cursor_pkts_received,
                        &mut media_pkts_received,
                        &mut bye_received,
                    );
                }
            }
            if bye_received {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(bye_received, "Host-initiated teardown must deliver bye immediately to peer");
    }

    #[test]
    fn web_auth_supports_private_lan_token_and_rejects_on_public_or_rekey() {
        let ctx = WebAuthCtx {
            host_nonce: "01020304",
            client_nonce: "aabbccdd",
            host_fp: "AA:BB",
            client_fp: "CC:DD",
        };
        let pin = "680626";
        let pin_proof = hex_encode(&derive_web_auth_proof(
            pin,
            ctx.host_nonce,
            ctx.client_nonce,
            ctx.host_fp,
            ctx.client_fp,
        ));

        // 1. Valid PIN on Public network succeeds, but MUST NOT issue a remembered token
        assert_eq!(
            verify_web_auth(None, &pin_proof, pin, &[], false, &ctx),
            WebAuthOutcome::Ok { new_token: None }
        );

        // 2. Valid PIN on Private LAN succeeds and issues a 32-byte pairing token
        let issued = match verify_web_auth(None, &pin_proof, pin, &[], true, &ctx) {
            WebAuthOutcome::Ok { new_token: Some(t) } => t,
            other => panic!("expected issued token on Private LAN, got {other:?}"),
        };

        // 3. Returning browser proves issued token (even after Host PIN changes!)
        let tok_proof = hex_encode(&derive_web_auth_proof(
            &hex_encode(&issued),
            ctx.host_nonce,
            ctx.client_nonce,
            ctx.host_fp,
            ctx.client_fp,
        ));
        assert_eq!(
            verify_web_auth(Some("token"), &tok_proof, "999999", &[issued], true, &ctx),
            WebAuthOutcome::Ok { new_token: None }
        );

        // 4. Same token MUST be rejected if Host switches to a Public network (without clearing token)
        match verify_web_auth(Some("token"), &tok_proof, "999999", &[issued], false, &ctx) {
            WebAuthOutcome::Err(msg) => {
                assert!(msg.contains("Public"), "{msg}");
                assert!(!msg.contains("clear_token"), "{msg}");
            }
            other => panic!("expected Public rejection, got {other:?}"),
        }

        // 5. After Host clicks rekey (paired_keys cleared), token MUST be rejected with clear_token
        match verify_web_auth(Some("token"), &tok_proof, "999999", &[], true, &ctx) {
            WebAuthOutcome::Err(msg) => assert!(msg.contains("\"clear_token\":true"), "{msg}"),
            other => panic!("expected revoked token rejection, got {other:?}"),
        }
    }

    #[test]
    fn pli_cooldown_coalesces_storm_and_monotonic_rtp_ticks() {
        let t0 = Instant::now();
        let mut last_kf = None;
        assert!(should_request_keyframe(&mut last_kf, t0));
        assert!(!should_request_keyframe(&mut last_kf, t0 + Duration::from_millis(50)));
        assert!(!should_request_keyframe(&mut last_kf, t0 + Duration::from_millis(199)));
        assert!(should_request_keyframe(&mut last_kf, t0 + Duration::from_millis(200)));
        assert!(!should_request_keyframe(&mut last_kf, t0 + Duration::from_millis(300)));

        let mut base_us = None;
        let mut last_ticks = None;
        let t_a = compute_monotonic_rtp_ticks(&mut base_us, &mut last_ticks, 1_000_000);
        let t_b = compute_monotonic_rtp_ticks(&mut base_us, &mut last_ticks, 1_016_667);
        let t_dup = compute_monotonic_rtp_ticks(&mut base_us, &mut last_ticks, 1_016_667);
        let t_back = compute_monotonic_rtp_ticks(&mut base_us, &mut last_ticks, 900_000);
        assert_eq!(t_a, 0);
        assert_eq!(t_b, 1500);
        assert!(t_dup > t_b, "duplicate capture_us must still advance monotonically");
        assert!(t_back > t_dup, "backward capture_us must never regress RTP timestamp");

        // Micro-pacer classifier: STUN, DTLS/SCTP, and RTCP bypass pacing; SRTP video is paced
        assert!(!is_srtp_media_packet(&[0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])); // STUN
        assert!(!is_srtp_media_packet(&[0x16, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])); // DTLS
        assert!(!is_srtp_media_packet(&[0x80, 200, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])); // RTCP SR
        assert!(!is_srtp_media_packet(&[0x80, 205, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])); // RTCP NACK
        assert!(is_srtp_media_packet(&[0x80, 96, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])); // SRTP H.264

        // Multi-signal AIMD: clean Wi-Fi (23ms baseline, 0 loss) ramps UP to 10Mbps;
        // stale RTT during idle static screens never cuts bitrate; real queuing delay & NACK storms cut to 4Mbps floor.
        let clean_wifi = CongestionSample { loss: 0.0, nack_ratio: 0.0, dplis: 0, rtt_ms: 23, baseline_rtt_ms: 22, dpkts: 400 };
        let rtt_bloat = CongestionSample { loss: 0.0, nack_ratio: 0.0, dplis: 0, rtt_ms: 70, baseline_rtt_ms: 22, dpkts: 400 };
        let mild_bloat = CongestionSample { loss: 0.0, nack_ratio: 0.0, dplis: 0, rtt_ms: 52, baseline_rtt_ms: 22, dpkts: 400 };
        let nack_storm = CongestionSample { loss: 0.0, nack_ratio: 0.05, dplis: 0, rtt_ms: 12, baseline_rtt_ms: 10, dpkts: 400 };
        let idle_stale_rtt = CongestionSample { loss: 0.0, nack_ratio: 0.0, dplis: 0, rtt_ms: 80, baseline_rtt_ms: 20, dpkts: 5 };
        assert_eq!(adapt_bitrate(8_000_000, 10_000_000, clean_wifi), 9_000_000);
        assert_eq!(adapt_bitrate(9_000_000, 10_000_000, clean_wifi), 10_000_000);
        assert_eq!(adapt_bitrate(8_000_000, 10_000_000, rtt_bloat), 6_000_000);
        assert_eq!(adapt_bitrate(8_000_000, 10_000_000, mild_bloat), 7_040_000);
        assert_eq!(adapt_bitrate(8_000_000, 10_000_000, nack_storm), 6_000_000);
        assert_eq!(adapt_bitrate(8_000_000, 10_000_000, idle_stale_rtt), 8_000_000);
        assert_eq!(adapt_bitrate(4_400_000, 10_000_000, rtt_bloat), 4_000_000);
    }
}
