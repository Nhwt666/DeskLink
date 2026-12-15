#![windows_subsystem = "windows"]

mod client;
mod decoder;
mod renderer;
mod window;

use crate::client::ViewerState;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};
use windows::core::PCWSTR;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let args: Vec<String> = std::env::args().collect();
    let is_autostart = args.iter().any(|a| a == "--autostart");
    let force_windowed = args.iter().any(|a| a == "--windowed");

    let mut cli_ip = None;
    let mut cli_pin = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--ip" && i + 1 < args.len() {
            cli_ip = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--pin" && i + 1 < args.len() {
            cli_pin = Some(args[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }

    // Enforce single instance unless running an explicit windowed test
    if !force_windowed {
        let mutex_name = to_wide("Local\\DeskLinkViewerV2");
        unsafe {
            let _mutex = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr()));
            if GetLastError() == ERROR_ALREADY_EXISTS {
                if !is_autostart {
                    let cls = to_wide(window::VIEWER_WINDOW_CLASS);
                    if let Ok(existing) = FindWindowW(PCWSTR(cls.as_ptr()), None) {
                        let _ = PostMessageW(existing, window::WM_UI_ACTIVATE, WPARAM(0), LPARAM(0));
                    }
                }
                return;
            }
        }
    }

    let state = ViewerState::load(cli_ip, cli_pin, force_windowed);
    let _ = window::run_viewer_ui(state, is_autostart);
}
