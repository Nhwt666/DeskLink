use crate::capture::{CaptureError, CaptureStep, DesktopCapturer, attach_thread_to_input_desktop};
use crate::display::{
    configure_secondary_display, ensure_extend_topology, find_secondary_display,
};
use crate::encoder::{H264_PROFILE_HIGH, H264Encoder};
use crate::network::HostState;
use crate::vdd::VddSession;
use desklink_common::cursor::default_arrow_cursor;
use desklink_common::now_us;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, POINT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// Transport-agnostic sink shared by Native TCP/UDP Viewer and Embedded WebRTC Web Viewer.
pub trait StreamSink: Send + Sync + 'static {
    fn on_display_ready(&self, width: u32, height: u32, hz: u32, bitrate_kbps: u32) -> bool;
    fn send_video_frame(&self, timestamp_us: u64, keyframe: bool, annexb: Vec<u8>) -> bool;
    fn send_cursor_shape(&self, w: u32, h: u32, hot_x: i32, hot_y: i32, rgba: Vec<u8>) -> bool;
    fn send_cursor_pos(&self, seq: u32, x: i16, y: i16, visible: bool);
    fn on_idle_tick(&self) -> bool {
        true
    }
    fn is_closed(&self) -> bool;
    fn close(&self);
}

struct SendTexRing([ID3D11Texture2D; 3]);
unsafe impl Send for SendTexRing {}

struct SendEncoder(H264Encoder);
unsafe impl Send for SendEncoder {}

struct FrameMailbox {
    slot: usize,
    dirty: bool,
    closed: bool,
}

struct DisplayBoundsAtomic {
    x: AtomicI32,
    y: AtomicI32,
    w: AtomicU32,
    h: AtomicU32,
}

impl DisplayBoundsAtomic {
    fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self {
            x: AtomicI32::new(x),
            y: AtomicI32::new(y),
            w: AtomicU32::new(w),
            h: AtomicU32::new(h),
        }
    }
    fn update(&self, x: i32, y: i32, w: u32, h: u32) {
        self.x.store(x, Ordering::Relaxed);
        self.y.store(y, Ordering::Relaxed);
        self.w.store(w, Ordering::Relaxed);
        self.h.store(h, Ordering::Relaxed);
    }
}

/// Optional live display resize, negotiated H.264 profile & adaptive bitrate target from a client.
pub struct DynamicResize {
    pub pending: AtomicBool,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub hz: AtomicU32,
    pub target_bitrate_bps: AtomicU32,
    pub h264_profile: AtomicU32,
}

impl DynamicResize {
    pub fn new(w: u32, h: u32, hz: u32) -> Self {
        Self {
            pending: AtomicBool::new(false),
            width: AtomicU32::new(w),
            height: AtomicU32::new(h),
            hz: AtomicU32::new(hz),
            target_bitrate_bps: AtomicU32::new(0),
            h264_profile: AtomicU32::new(H264_PROFILE_HIGH),
        }
    }
    pub fn request(&self, w: u32, h: u32, hz: u32) {
        self.width.store(w.clamp(800, 3840), Ordering::Relaxed);
        self.height.store(h.clamp(600, 2160), Ordering::Relaxed);
        self.hz.store(hz.clamp(30, 240), Ordering::Relaxed);
        self.pending.store(true, Ordering::Release);
    }
    pub fn set_target_bitrate_bps(&self, bps: u32) {
        self.target_bitrate_bps.store(bps, Ordering::Relaxed);
    }
    pub fn set_h264_profile(&self, profile: u32) {
        self.h264_profile.store(profile, Ordering::Relaxed);
    }
}

/// High-resolution 4ms sleep (true ~250Hz even on idle Windows where default timer tick is 15.6ms).
struct HighResSleeper(Option<HANDLE>);

impl HighResSleeper {
    fn new() -> Self {
        let h = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                0x1F0003, // TIMER_ALL_ACCESS
            )
            .ok()
        };
        Self(h)
    }

    fn sleep(&self, dur: Duration) {
        if dur.is_zero() {
            return;
        }
        if let Some(h) = self.0 {
            let ticks_100ns = (dur.as_nanos() / 100).clamp(1_000, 10_000_000) as i64;
            let due_time: i64 = -ticks_100ns;
            unsafe {
                if SetWaitableTimer(h, &due_time, 0, None, None, false).is_ok() {
                    let fallback_ms = dur.as_millis().clamp(1, 200) as u32 + 10;
                    let _ = WaitForSingleObject(h, fallback_ms);
                    return;
                }
            }
        }
        thread::sleep(dur);
    }

    fn sleep_4ms(&self) {
        self.sleep(Duration::from_millis(4));
    }
}

impl Drop for HighResSleeper {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe { let _ = CloseHandle(h); }
        }
    }
}

/// Runs a complete virtual-display streaming session for any `StreamSink` (Native or WebRTC).
/// Guarantees clean virtual-monitor removal on exit.
pub fn run_streaming_pipeline<S: StreamSink>(
    state: Arc<HostState>,
    sink: Arc<S>,
    client_name: String,
    resize: Arc<DynamicResize>,
    force_keyframe: Arc<AtomicBool>,
    emit_tail_frame: bool,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    attach_thread_to_input_desktop();

    // Only one active virtual-display streaming session at a time
    let _session_lock = match state.session_lock.try_lock() {
        Ok(g) => g,
        Err(_) => {
            state.disconnect_now.store(true, Ordering::Relaxed);
            state.session_lock.lock().unwrap()
        }
    };

    state.disconnect_now.store(false, Ordering::Relaxed);
    state.reconfigure_now.store(false, Ordering::Relaxed);
    state.connected.store(true, Ordering::Relaxed);
    state.set_status(format!("Starting virtual display for {client_name}..."));

    let _vdd_guard: Option<VddSession> = if find_secondary_display().is_none() {
        match VddSession::attach() {
            Ok(v) => Some(v),
            Err(e) => {
                state.set_status(format!("Virtual display error: {e}"));
                state.connected.store(false, Ordering::Relaxed);
                sink.close();
                return;
            }
        }
    } else {
        None
    };

    let mut disp_opt = None;
    for attempt in 0..35 {
        if attempt == 2 || attempt == 8 {
            ensure_extend_topology();
        }
        if let Some(d) = find_secondary_display() {
            disp_opt = Some(d);
            break;
        }
        if state.shutdown.load(Ordering::Relaxed)
            || state.disconnect_now.load(Ordering::Relaxed)
            || sink.is_closed()
        {
            state.connected.store(false, Ordering::Relaxed);
            sink.close();
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let Some(initial_disp) = disp_opt else {
        state.set_status("Secondary display did not appear after attach".to_string());
        state.connected.store(false, Ordering::Relaxed);
        sink.close();
        return;
    };

    let eff_max_hz = |req_hz: u32, cap: u32| -> u32 {
        if cap == 0 { req_hz.min(120) } else { req_hz.min(cap) }
    };

    let side = *state.side.lock().unwrap();
    let max_hz = eff_max_hz(
        resize.hz.load(Ordering::Relaxed),
        state.fps_cap.load(Ordering::Relaxed),
    );
    let mut active_disp = match configure_secondary_display(
        &initial_disp,
        resize.width.load(Ordering::Relaxed),
        resize.height.load(Ordering::Relaxed),
        max_hz,
        side,
    ) {
        Ok(d) => d,
        Err(_) => initial_disp,
    };
    thread::sleep(Duration::from_millis(150));

    let session_stop = Arc::new(AtomicBool::new(false));
    let disp_bounds = Arc::new(DisplayBoundsAtomic::new(
        active_disp.x,
        active_disp.y,
        active_disp.width,
        active_disp.height,
    ));

    // Dedicated TRUE 250Hz read-only GetCursorPos thread (ZERO hooks, ZERO Vanguard impact)
    let cur_stop = session_stop.clone();
    let cur_bounds = disp_bounds.clone();
    let cur_sink = sink.clone();
    let cur_join = thread::Builder::new()
        .name("host-cursor-250hz".into())
        .spawn(move || {
            attach_thread_to_input_desktop();
            let sleeper = HighResSleeper::new();
            let mut seq = 0u32;
            let mut last_sent: Option<(i16, i16, bool)> = None;
            let mut fail_streak = 0u32;

            while !cur_stop.load(Ordering::Relaxed) && !cur_sink.is_closed() {
                let mut pt = POINT::default();
                let ok = unsafe { GetCursorPos(&mut pt).is_ok() };
                if ok {
                    fail_streak = 0;
                    let dx = cur_bounds.x.load(Ordering::Relaxed);
                    let dy = cur_bounds.y.load(Ordering::Relaxed);
                    let dw = cur_bounds.w.load(Ordering::Relaxed) as i32;
                    let dh = cur_bounds.h.load(Ordering::Relaxed) as i32;
                    let inside = pt.x >= dx && pt.x < dx + dw && pt.y >= dy && pt.y < dy + dh;
                    let rx = (pt.x - dx).clamp(0, dw.max(1) - 1) as i16;
                    let ry = (pt.y - dy).clamp(0, dh.max(1) - 1) as i16;
                    let cur = (rx, ry, inside);
                    if last_sent != Some(cur) {
                        last_sent = Some(cur);
                        seq = seq.wrapping_add(1);
                        cur_sink.send_cursor_pos(seq, rx, ry, inside);
                    }
                } else {
                    fail_streak = fail_streak.saturating_add(1);
                    // Re-attach to active desktop after UAC / lock screen transitions (throttled ~4Hz)
                    if fail_streak % 64 == 1 {
                        attach_thread_to_input_desktop();
                    }
                }
                sleeper.sleep_4ms();
            }
        });

    let mut sent_default_cursor = false;

    'outer: while !state.shutdown.load(Ordering::Relaxed)
        && !state.disconnect_now.load(Ordering::Relaxed)
        && !session_stop.load(Ordering::Relaxed)
        && !sink.is_closed()
    {
        if state.reconfigure_now.swap(false, Ordering::Relaxed)
            || resize.pending.swap(false, Ordering::AcqRel)
        {
            let new_side = *state.side.lock().unwrap();
            let new_max = eff_max_hz(
                resize.hz.load(Ordering::Relaxed),
                state.fps_cap.load(Ordering::Relaxed),
            );
            if let Ok(updated) = configure_secondary_display(
                &active_disp,
                resize.width.load(Ordering::Relaxed),
                resize.height.load(Ordering::Relaxed),
                new_max,
                new_side,
            ) {
                active_disp = updated;
                disp_bounds.update(active_disp.x, active_disp.y, active_disp.width, active_disp.height);
                thread::sleep(Duration::from_millis(120));
            }
        }

        let mut cap = match DesktopCapturer::new(&active_disp.device_name) {
            Ok(c) => c,
            Err(_) => {
                if let Some(d) = find_secondary_display() {
                    active_disp = d;
                    disp_bounds.update(active_disp.x, active_disp.y, active_disp.width, active_disp.height);
                }
                thread::sleep(Duration::from_millis(200));
                continue;
            }
        };

        let mbps = state.bitrate_mbps.load(Ordering::Relaxed);
        let max_bitrate_bps = (mbps * 1_000_000).clamp(4_000_000, 35_000_000);
        let req_init_bps = resize.target_bitrate_bps.load(Ordering::Relaxed);
        let init_bitrate_bps = if req_init_bps > 0 {
            req_init_bps.clamp(4_000_000, 35_000_000)
        } else {
            max_bitrate_bps
        };
        let enc_profile = resize.h264_profile.load(Ordering::Relaxed);
        let enc = match H264Encoder::new_with_profile(
            &cap.device,
            &cap.context,
            cap.width,
            cap.height,
            active_disp.hz,
            init_bitrate_bps,
            enc_profile,
        ) {
            Ok(e) => e,
            Err(e) => {
                state.set_status(format!("H.264 encoder error: {e}"));
                thread::sleep(Duration::from_millis(400));
                continue;
            }
        };

        let ring_clones = SendTexRing(cap.nv12_ring_clones());

        if !sink.on_display_ready(cap.width, cap.height, active_disp.hz, mbps * 1000) {
            break 'outer;
        }
        if !sent_default_cursor {
            let (cw, ch, hx, hy, rgba) = default_arrow_cursor();
            let _ = sink.send_cursor_shape(cw, ch, hx, hy, rgba);
            sent_default_cursor = true;
        }

        state.set_status(format!(
            "Streaming to {client_name}: {}×{} @ {}Hz ({})",
            cap.width, cap.height, active_disp.hz, enc.backend_name
        ));
        force_keyframe.store(true, Ordering::Relaxed);

        // Triple-buffered zero-copy slot ownership: capture=0, mailbox=1, encoder=2
        let mut cap_slot = 0usize;
        let mailbox = Arc::new((
            Mutex::new(FrameMailbox {
                slot: 1,
                dirty: false,
                closed: false,
            }),
            Condvar::new(),
        ));

        let enc_box = SendEncoder(enc);
        let enc_mb = mailbox.clone();
        let enc_sink = sink.clone();
        let enc_stop = session_stop.clone();
        let enc_kf = force_keyframe.clone();
        let enc_resize = resize.clone();
        let enc_hz = active_disp.hz.max(30);

        let enc_join = thread::Builder::new()
            .name("host-encode-tx".into())
            .spawn(move || {
                let enc_box = enc_box;
                let ring = ring_clones;
                unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
                let mut encoder = enc_box.0;
                let enc_sleeper = HighResSleeper::new();
                // 93% frame-period guard (~15.5ms @ 60Hz): prevents 300Hz primary-monitor DWM from
                // pushing 73fps into a 60Hz encoder/browser while never beating against 60Hz VSync.
                let min_frame_gap = Duration::from_micros((1_000_000u64 / enc_hz as u64) * 93 / 100);
                // Progressive static-screen sharpening after motion stops (stops early once P-frame < 4 KB)
                const TAIL_DELAYS_MS: [u64; 4] = [40, 70, 110, 160];
                const TAIL_CONVERGED_BYTES: usize = 4_096;
                let mut enc_slot = 2usize;
                let mut has_any_frame = false;
                let mut tail_stage = TAIL_DELAYS_MS.len();
                let mut cur_bitrate_bps = init_bitrate_bps;
                let mut last_br_update = Instant::now();
                let start = Instant::now();
                let mut last_send = Instant::now();
                let mut last_encode = Instant::now() - min_frame_gap;

                loop {
                    if enc_stop.load(Ordering::Relaxed) || enc_sink.is_closed() {
                        break;
                    }
                    if has_any_frame && !enc_kf.load(Ordering::Relaxed) {
                        let rem = min_frame_gap.saturating_sub(last_encode.elapsed());
                        if !rem.is_zero() {
                            enc_sleeper.sleep(rem);
                        }
                    }
                    let got_frame = {
                        let (lock, cv) = &*enc_mb;
                        let mut g = lock.lock().unwrap();
                        if !g.dirty && !g.closed {
                            let (g2, _) = cv.wait_timeout(g, Duration::from_millis(35)).unwrap();
                            g = g2;
                        }
                        if g.closed {
                            break;
                        }
                        if g.dirty {
                            std::mem::swap(&mut g.slot, &mut enc_slot);
                            g.dirty = false;
                            true
                        } else {
                            false
                        }
                    };

                    if got_frame {
                        has_any_frame = true;
                        tail_stage = if emit_tail_frame { 0 } else { TAIL_DELAYS_MS.len() };
                    }

                    // Live congestion & Web HUD quality bitrate adaptation (debounced >= 500ms, >= 10% delta)
                    let want_bps = enc_resize.target_bitrate_bps.load(Ordering::Relaxed);
                    if want_bps > 0 && last_br_update.elapsed() >= Duration::from_millis(500) {
                        let clamped = want_bps.clamp(4_000_000, 35_000_000);
                        let diff = clamped.abs_diff(cur_bitrate_bps);
                        if diff >= cur_bitrate_bps / 10 {
                            encoder.set_bitrate(clamped);
                            cur_bitrate_bps = clamped;
                            last_br_update = Instant::now();
                        }
                    }

                    let kf = if got_frame || has_any_frame {
                        enc_kf.swap(false, Ordering::Relaxed)
                    } else {
                        false
                    };
                    let send_tail = !got_frame
                        && has_any_frame
                        && tail_stage < TAIL_DELAYS_MS.len()
                        && last_send.elapsed() >= Duration::from_millis(TAIL_DELAYS_MS[tail_stage]);
                    if send_tail {
                        tail_stage += 1;
                    }

                    if !got_frame && !send_tail && !kf {
                        if !enc_sink.on_idle_tick() {
                            enc_stop.store(true, Ordering::Relaxed);
                            break;
                        }
                        continue;
                    }

                    let pts_100ns = (start.elapsed().as_nanos() / 100) as i64;
                    let dur_100ns = (10_000_000 / enc_hz) as i64;
                    let dur_us = (1_000_000 / enc_hz) as u64;
                    let base_ts_us = now_us();
                    last_encode = Instant::now();
                    match encoder.encode(&ring.0[enc_slot], pts_100ns, dur_100ns, kf) {
                        Ok(mut frames) => {
                            if frames.is_empty() && kf {
                                if let Ok(extra) = encoder.encode(
                                    &ring.0[enc_slot],
                                    pts_100ns + dur_100ns,
                                    dur_100ns,
                                    false,
                                ) {
                                    frames.extend(extra);
                                }
                            }
                            let mut tail_bytes = 0usize;
                            let mut saw_kf = false;
                            for (fi, f) in frames.into_iter().enumerate() {
                                tail_bytes += f.data.len();
                                saw_kf |= f.keyframe;
                                let ts = base_ts_us.saturating_add(fi as u64 * dur_us);
                                if !enc_sink.send_video_frame(ts, f.keyframe, f.data) {
                                    enc_stop.store(true, Ordering::Relaxed);
                                    return;
                                }
                                last_send = Instant::now();
                            }
                            if send_tail && !saw_kf && tail_bytes < TAIL_CONVERGED_BYTES {
                                // Static screen converged to crisp text — stop extra tail frames early
                                tail_stage = TAIL_DELAYS_MS.len();
                            }
                        }
                        Err(_) => break,
                    }
                }
            });

        while !state.shutdown.load(Ordering::Relaxed)
            && !state.disconnect_now.load(Ordering::Relaxed)
            && !state.reconfigure_now.load(Ordering::Relaxed)
            && !resize.pending.load(Ordering::Acquire)
            && !session_stop.load(Ordering::Relaxed)
            && !sink.is_closed()
        {
            match cap.acquire_step_into(50, cap_slot) {
                Ok(CaptureStep::Idle) => {}
                Ok(CaptureStep::CursorOnly { shape }) => {
                    if let Some(sh) = shape {
                        if !sink.send_cursor_shape(sh.width, sh.height, sh.hot_x, sh.hot_y, sh.rgba) {
                            session_stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                Ok(CaptureStep::Frame { shape, .. }) => {
                    if let Some(sh) = shape {
                        if !sink.send_cursor_shape(sh.width, sh.height, sh.hot_x, sh.hot_y, sh.rgba) {
                            session_stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                    let (lock, cv) = &*mailbox;
                    let mut g = lock.lock().unwrap();
                    std::mem::swap(&mut g.slot, &mut cap_slot);
                    g.dirty = true;
                    cv.notify_one();
                }
                Err(CaptureError::AccessLost) => {
                    thread::sleep(Duration::from_millis(120));
                    break;
                }
                Err(CaptureError::Fatal(msg)) => {
                    state.set_status(format!("Restarting capture: {msg}"));
                    thread::sleep(Duration::from_millis(250));
                    break;
                }
            }
        }

        {
            let (lock, cv) = &*mailbox;
            lock.lock().unwrap().closed = true;
            cv.notify_one();
        }
        if let Ok(j) = enc_join {
            let _ = j.join();
        }
        drop(cap);
    }

    session_stop.store(true, Ordering::Relaxed);
    sink.close();
    if let Ok(j) = cur_join {
        let _ = j.join();
    }
    let had_vdd = _vdd_guard.is_some();
    drop(_vdd_guard);
    if had_vdd {
        // Wait for Windows to finish detaching our virtual monitor before releasing session_lock,
        // so an immediate reconnect never mistakes the dying VDD for a permanent physical display.
        for _ in 0..24 {
            if find_secondary_display().is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    state.connected.store(false, Ordering::Relaxed);
    state.set_status("Waiting for connection (Native or Web)...".to_string());
}
