use crate::capture::{CaptureError, CaptureStep, DesktopCapturer, attach_thread_to_input_desktop};
use crate::display::{
    configure_secondary_display, ensure_extend_topology, find_secondary_display,
};
use crate::encoder::H264Encoder;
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
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    ID3D11Device, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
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

struct SendTex(ID3D11Texture2D);
unsafe impl Send for SendTex {}

struct SendEncoder(H264Encoder);
unsafe impl Send for SendEncoder {}

struct FrameMailbox {
    pending: SendTex,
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

/// Optional live display resize request from a client (e.g. Web window resize / tablet rotation).
pub struct DynamicResize {
    pub pending: AtomicBool,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub hz: AtomicU32,
}

impl DynamicResize {
    pub fn new(w: u32, h: u32, hz: u32) -> Self {
        Self {
            pending: AtomicBool::new(false),
            width: AtomicU32::new(w),
            height: AtomicU32::new(h),
            hz: AtomicU32::new(hz),
        }
    }
    pub fn request(&self, w: u32, h: u32, hz: u32) {
        self.width.store(w.clamp(800, 3840), Ordering::Relaxed);
        self.height.store(h.clamp(600, 2160), Ordering::Relaxed);
        self.hz.store(hz.clamp(30, 240), Ordering::Relaxed);
        self.pending.store(true, Ordering::Release);
    }
}

fn create_nv12_tex(device: &ID3D11Device, width: u32, height: u32) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D(mailbox NV12): {e}"))?;
    }
    Ok(tex.unwrap())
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

    fn sleep_4ms(&self) {
        if let Some(h) = self.0 {
            let due_time: i64 = -40_000; // relative 4ms in 100ns units
            unsafe {
                if SetWaitableTimer(h, &due_time, 0, None, None, false).is_ok() {
                    let _ = WaitForSingleObject(h, 20);
                    return;
                }
            }
        }
        thread::sleep(Duration::from_millis(4));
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
        let enc = match H264Encoder::new(
            &cap.device,
            &cap.context,
            cap.width,
            cap.height,
            active_disp.hz,
            mbps * 1_000_000,
        ) {
            Ok(e) => e,
            Err(e) => {
                state.set_status(format!("H.264 encoder error: {e}"));
                thread::sleep(Duration::from_millis(400));
                continue;
            }
        };

        let (Ok(tex_a), Ok(tex_b)) = (
            create_nv12_tex(&cap.device, cap.width, cap.height),
            create_nv12_tex(&cap.device, cap.width, cap.height),
        ) else {
            thread::sleep(Duration::from_millis(300));
            continue;
        };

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

        let mailbox = Arc::new((
            Mutex::new(FrameMailbox {
                pending: SendTex(tex_a),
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
        let enc_hz = active_disp.hz.max(30);
        let enc_local_tex = SendTex(tex_b);

        let enc_join = thread::Builder::new()
            .name("host-encode-tx".into())
            .spawn(move || {
                let enc_box = enc_box;
                let enc_local_tex = enc_local_tex;
                unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
                let mut encoder = enc_box.0;
                let mut local_tex = enc_local_tex.0;
                let mut has_any_frame = false;
                let mut tail_pending = false;
                let start = Instant::now();
                let mut last_send = Instant::now();

                loop {
                    if enc_stop.load(Ordering::Relaxed) || enc_sink.is_closed() {
                        break;
                    }
                    let got_frame = {
                        let (lock, cv) = &*enc_mb;
                        let mut g = lock.lock().unwrap();
                        if !g.dirty && !g.closed {
                            let (g2, _) = cv.wait_timeout(g, Duration::from_millis(60)).unwrap();
                            g = g2;
                        }
                        if g.closed {
                            break;
                        }
                        if g.dirty {
                            std::mem::swap(&mut g.pending.0, &mut local_tex);
                            g.dirty = false;
                            true
                        } else {
                            false
                        }
                    };

                    if got_frame {
                        has_any_frame = true;
                        tail_pending = emit_tail_frame;
                    }

                    let kf = if got_frame || has_any_frame {
                        enc_kf.swap(false, Ordering::Relaxed)
                    } else {
                        false
                    };
                    // For WebRTC, emit 1 clean refresh frame ~60ms after motion stops to prevent static-screen stalls
                    let send_tail = !got_frame && tail_pending && has_any_frame && last_send.elapsed() >= Duration::from_millis(60);
                    if send_tail {
                        tail_pending = false;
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
                    match encoder.encode(&local_tex, pts_100ns, dur_100ns, kf) {
                        Ok(mut frames) => {
                            if frames.is_empty() && kf {
                                if let Ok(extra) =
                                    encoder.encode(&local_tex, pts_100ns + dur_100ns, dur_100ns, false)
                                {
                                    frames.extend(extra);
                                }
                            }
                            for f in frames {
                                if !enc_sink.send_video_frame(now_us(), f.keyframe, f.data) {
                                    enc_stop.store(true, Ordering::Relaxed);
                                    return;
                                }
                                last_send = Instant::now();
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
            match cap.acquire_step(50) {
                Ok(CaptureStep::Idle) => {}
                Ok(CaptureStep::CursorOnly { shape }) => {
                    if let Some(sh) = shape {
                        if !sink.send_cursor_shape(sh.width, sh.height, sh.hot_x, sh.hot_y, sh.rgba) {
                            session_stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                Ok(CaptureStep::Frame { nv12, shape }) => {
                    if let Some(sh) = shape {
                        if !sink.send_cursor_shape(sh.width, sh.height, sh.hot_x, sh.hot_y, sh.rgba) {
                            session_stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                    let (lock, cv) = &*mailbox;
                    let mut g = lock.lock().unwrap();
                    unsafe {
                        cap.context.CopyResource(&g.pending.0, &nv12);
                        cap.context.Flush();
                    }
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
