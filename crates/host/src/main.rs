#![windows_subsystem = "windows"]

mod capture;
mod display;
mod encoder;
mod network;
mod pipeline;
mod qr;
mod setup;
mod tray;
mod vdd;
mod web_server;
mod webrtc_sink;

use crate::capture::{CaptureStep, DesktopCapturer};
use crate::display::{
    MonitorSide, configure_secondary_display, ensure_extend_topology, find_secondary_display,
};
use crate::encoder::{H264Encoder, extract_sps_profile_level_id};
use crate::network::{HostState, spawn_host_servers};
use crate::vdd::{VddSession, is_vdd_available};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
use windows::core::PCWSTR;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn run_self_test() -> i32 {
    capture::attach_thread_to_input_desktop();
    let mut log = String::new();
    let mut emit = |line: String| {
        log.push_str(&line);
        log.push('\n');
    };

    emit("=== DeskLink v2 Host Hardware Self-Test ===".into());
    emit(format!("VDD available: {}", is_vdd_available()));

    let vdd_guard = if find_secondary_display().is_none() {
        match VddSession::attach() {
            Ok(v) => {
                emit(format!("VDD attached (index={})", v.display_index()));
                Some(v)
            }
            Err(e) => {
                emit(format!("FAIL: VDD attach failed: {e}"));
                let _ = std::fs::write("self-test-host.log", &log);
                return 1;
            }
        }
    } else {
        emit("Secondary display already attached".into());
        None
    };

    let mut disp_opt = None;
    for i in 0..35 {
        if i == 2 || i == 8 {
            ensure_extend_topology();
        }
        if let Some(d) = find_secondary_display() {
            disp_opt = Some(d);
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    let Some(disp) = disp_opt else {
        emit("FAIL: Secondary display did not appear".into());
        let _ = std::fs::write("self-test-host.log", &log);
        return 2;
    };
    emit(format!(
        "Detected secondary display: {} ({}) {}x{}@{}Hz pos=({},{})",
        disp.device_name, disp.device_string, disp.width, disp.height, disp.hz, disp.x, disp.y
    ));

    let disp =
        configure_secondary_display(&disp, 1920, 1080, 120, MonitorSide::Auto).unwrap_or(disp);
    emit(format!("Configured mode: {}x{}@{}Hz", disp.width, disp.height, disp.hz));
    thread::sleep(Duration::from_millis(200));

    let mut cap_opt = None;
    let mut last_cap_err = String::new();
    for _ in 0..15 {
        match DesktopCapturer::new(&disp.device_name) {
            Ok(c) => {
                cap_opt = Some(c);
                break;
            }
            Err(e) => {
                last_cap_err = e;
                thread::sleep(Duration::from_millis(150));
            }
        }
    }
    let Some(mut cap) = cap_opt else {
        emit(format!("FAIL: DesktopCapturer: {last_cap_err}"));
        let _ = std::fs::write("self-test-host.log", &log);
        return 3;
    };
    emit(format!("DXGI Duplication OK ({}x{})", cap.width, cap.height));

    let mut enc =
        match H264Encoder::new(&cap.device, &cap.context, cap.width, cap.height, disp.hz, 10_000_000)
        {
            Ok(e) => e,
            Err(e) => {
                emit(format!("FAIL: H264Encoder: {e}"));
                let _ = std::fs::write("self-test-host.log", &log);
                return 4;
            }
        };
    emit(format!("Encoder OK: {}", enc.backend_name));

    let t0 = Instant::now();
    let mut encoded_packets = 0usize;
    let mut total_bytes = 0usize;
    let mut got_keyframe = false;
    let mut plid = None;
    let mut last_nv12 = None;

    for i in 0..20 {
        let nv12_opt = match cap.acquire_step(150) {
            Ok(CaptureStep::Frame { nv12, .. }) => {
                last_nv12 = Some(nv12.clone());
                Some(nv12)
            }
            Ok(CaptureStep::Idle | CaptureStep::CursorOnly { .. }) => last_nv12.clone(),
            Err(e) => {
                emit(format!("Capture warning on step {i}: {e:?}"));
                last_nv12.clone()
            }
        };
        if let Some(nv12) = nv12_opt {
            match enc.encode(&nv12, (i * 166_666) as i64, 166_666, i == 0) {
                Ok(frames) => {
                    for f in frames {
                        encoded_packets += 1;
                        total_bytes += f.data.len();
                        if f.keyframe {
                            got_keyframe = true;
                        }
                        if plid.is_none() {
                            plid = extract_sps_profile_level_id(&f.data);
                        }
                    }
                    if encoded_packets >= 1 && got_keyframe {
                        break;
                    }
                }
                Err(e) => {
                    emit(format!("FAIL: encode frame {i}: {e}"));
                    let _ = std::fs::write("self-test-host.log", &log);
                    return 5;
                }
            }
        }
    }

    emit(format!(
        "Encoded {encoded_packets} H.264 packet(s), {total_bytes} bytes, keyframe={got_keyframe}, sps={plid:02x?}, elapsed={}ms",
        t0.elapsed().as_millis()
    ));

    drop(enc);
    drop(cap);
    drop(vdd_guard);
    thread::sleep(Duration::from_millis(800));
    let still_present = find_secondary_display().is_some();
    emit(format!("Secondary display cleaned up: {}", !still_present));

    let _ = std::fs::write("self-test-host.log", &log);
    if encoded_packets > 0 && got_keyframe { 0 } else { 6 }
}

/// Opts DeskLink-Host out of Windows 11 background timer-resolution throttling and EcoQoS
/// so 60-120fps frame pacing and 250Hz cursor timers stay accurate when minimized to tray.
fn disable_background_timer_throttling() {
    unsafe {
        let proc = GetCurrentProcess();
        for flag in [
            PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        ] {
            let state = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: flag,
                StateMask: 0,
            };
            let _ = SetProcessInformation(
                proc,
                ProcessPowerThrottling,
                (&raw const state).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
        }
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    disable_background_timer_throttling();

    let args: Vec<String> = std::env::args().collect();

    if let Some(pos) = args.iter().position(|a| a == "--install-driver") {
        let target_exe = args
            .get(pos + 1)
            .cloned()
            .or_else(|| std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let autostart_exe = args.get(pos + 2).map(String::as_str);
        let code = match setup::run_elevated_driver_setup(&target_exe, autostart_exe) {
            Ok(()) => 0,
            Err(e) => {
                let _ = std::fs::write(setup::setup_error_log_path(), e);
                1
            }
        };
        std::process::exit(code);
    }

    if args.iter().any(|a| a == "--self-test") {
        std::process::exit(run_self_test());
    }

    let is_autostart = args.iter().any(|a| a == "--autostart");
    setup::sync_autostart_binary_if_enabled();

    let mutex_name = to_wide("Local\\DeskLinkHostV2");
    unsafe {
        let _mutex = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr()));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if !is_autostart {
                let cls = to_wide(tray::HOST_WINDOW_CLASS);
                if let Ok(existing) = FindWindowW(PCWSTR(cls.as_ptr()), None) {
                    let _ = PostMessageW(existing, tray::WM_SHOW_PANEL, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
    }

    let state = HostState::load();
    spawn_host_servers(state.clone());
    web_server::spawn_web_server(state.clone());
    tray::run_tray_loop(state.clone(), !is_autostart);

    // Give active streaming pipeline up to 2s to send Disconnect and cleanly detach VDD before process exit
    state.shutdown.store(true, std::sync::atomic::Ordering::Relaxed);
    state.disconnect_now.store(true, std::sync::atomic::Ordering::Relaxed);
    let wait_start = Instant::now();
    while state.connected.load(std::sync::atomic::Ordering::Relaxed)
        && wait_start.elapsed() < Duration::from_secs(2)
    {
        thread::sleep(Duration::from_millis(40));
    }
}
