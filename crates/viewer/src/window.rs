use crate::client::{SendRenderer, UiEvent, ViewerState};
use crate::renderer::D3D11Renderer;
use desklink_common::autostart::{is_autostart_enabled, set_autostart};
use desklink_common::data_dir;
use desklink_common::ui_theme::{
    ACCENT, ACCENT_PRESS, BG_BASE, BG_BTN, BG_BTN_PRESS, BG_CARD, BG_INPUT, BORDER_SUBTLE,
    ButtonColors, DANGER_BG, DANGER_HOVER, TEXT_PRIMARY, TEXT_SECONDARY, TEXT_WHITE,
    apply_dark_window_chrome, create_desklink_icon, draw_modern_button, set_window_icon,
};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DEFAULT_GUI_FONT, DeleteObject, FillRect, GetMonitorInfoW,
    GetStockObject, HBRUSH, HDC, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GWL_STYLE, GetClientRect, GetCursorPos, GetMessageW,
    GetWindowTextW, HICON, HMENU, HWND_TOP, HWND_TOPMOST, IDI_APPLICATION, IsDialogMessageW,
    KillTimer, LoadIconW, LWA_ALPHA, MB_ICONWARNING, MB_OK, MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW,
    SetCursor, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFONT, WM_SIZE,
    WM_TIMER, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

pub const VIEWER_WINDOW_CLASS: &str = "DeskLinkViewerV2Window";
pub const WM_UI_ACTIVATE: u32 = WM_APP + 10;

const AUTOSTART_NAME: &str = "DeskLinkViewerV2";
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_OWNERDRAW: u32 = 0x000B;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const ODS_SELECTED: u32 = 0x0001;

const WM_TRAY: u32 = WM_APP + 1;
const WM_UI_STATUS: u32 = WM_APP + 2;
const WM_UI_READY: u32 = WM_APP + 3;
const WM_UI_LOST: u32 = WM_APP + 4;
const WM_UI_PAIR: u32 = WM_APP + 5;

const HOTKEY_TOGGLE_FS: i32 = 1;
const HOTKEY_DISCONNECT: i32 = 2;
const TIMER_HUD_HIDE: usize = 1;

const ID_TRAY_RECONNECT: usize = 2001;
const ID_TRAY_PAIR: usize = 2002;
const ID_TRAY_TOGGLE_FS: usize = 2003;
const ID_TRAY_DISCONNECT: usize = 2004;
const ID_TRAY_AUTOSTART: usize = 2005;
const ID_TRAY_UNPAIR: usize = 2006;
const ID_TRAY_EXIT: usize = 2099;

const ID_HUD_WINDOW: usize = 3001;
const ID_HUD_DISCONNECT: usize = 3002;

const ID_PAIR_IP: usize = 4001;
const ID_PAIR_PIN: usize = 4002;
const ID_PAIR_OK: usize = 4003;
const ID_PAIR_AUTOSTART: usize = 4004;

struct UiHandles {
    video_hwnd: HWND,
    hud_hwnd: HWND,
    hud_label: HWND,
    hud_btn_win: HWND,
    hud_btn_disc: HWND,
    hud_dpi: AtomicU32,
    hud_font: Mutex<Option<HFONT>>,
    pair_hwnd: Mutex<Option<HWND>>,
    pair_ip_edit: Mutex<Option<HWND>>,
    pair_pin_edit: Mutex<Option<HWND>>,
    pair_font: Mutex<Option<HFONT>>,
    custom_icon: Option<HICON>,
    br_base: HBRUSH,
    br_card: HBRUSH,
    br_input: HBRUSH,
    is_fullscreen: AtomicBool,
    hud_visible: AtomicBool,
}
unsafe impl Send for UiHandles {}
unsafe impl Sync for UiHandles {}

fn sc(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

unsafe fn make_ui_font(dpi: u32) -> (Option<HFONT>, WPARAM) {
    let f = CreateFontW(
        -sc(13, dpi),
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        PCWSTR(to_wide("Segoe UI").as_ptr()),
    );
    if !f.is_invalid() {
        (Some(f), WPARAM(f.0 as usize))
    } else {
        (None, WPARAM(GetStockObject(DEFAULT_GUI_FONT).0 as usize))
    }
}

static VIEWER_STATE: OnceLock<Arc<ViewerState>> = OnceLock::new();
static UI_HANDLES: OnceLock<UiHandles> = OnceLock::new();

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Copies the single standalone `DeskLink-Viewer.exe` to `%LOCALAPPDATA%\DeskLink\` and enables autostart.
fn install_viewer_copy_and_autostart(enabled: bool) {
    let Ok(cur) = std::env::current_exe() else { return };
    let target = if enabled {
        if let Ok(dir) = data_dir() {
            let dst = dir.join("DeskLink-Viewer.exe");
            let same = cur
                .canonicalize()
                .ok()
                .zip(dst.canonicalize().ok())
                .map(|(a, b)| a == b)
                .unwrap_or(false);
            if !same {
                let _ = std::fs::copy(&cur, &dst);
            }
            if dst.exists() { dst } else { cur }
        } else {
            cur
        }
    } else {
        cur
    };
    let _ = set_autostart(AUTOSTART_NAME, &target, "--autostart", enabled);
}

fn fill_tip(nid: &mut NOTIFYICONDATAW, text: &str) {
    let w: Vec<u16> = OsStr::new(text).encode_wide().collect();
    nid.szTip.fill(0);
    let n = w.len().min(nid.szTip.len() - 1);
    nid.szTip[..n].copy_from_slice(&w[..n]);
}

unsafe fn set_display_mode(video_hwnd: HWND, fullscreen: bool) {
    let Some(ui) = UI_HANDLES.get() else { return };
    ui.is_fullscreen.store(fullscreen, Ordering::Relaxed);

    if fullscreen {
        let mon = MonitorFromWindow(video_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let r = mi.rcMonitor;
        SetWindowLongPtrW(video_hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
        let _ = SetWindowPos(
            video_hwnd,
            HWND_TOP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
    } else {
        let mon_rc = monitor_rect_for_window(video_hwnd);
        let (wx, wy, ww, wh) = calc_windowed_rect(mon_rc);
        SetWindowLongPtrW(
            video_hwnd,
            GWL_STYLE,
            (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize,
        );
        let _ = SetWindowPos(
            video_hwnd,
            HWND_TOP,
            wx,
            wy,
            ww,
            wh,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
        show_hud(false);
    }
}

unsafe fn update_hud_and_tray(hwnd: HWND) {
    let (Some(state), Some(ui)) = (VIEWER_STATE.get(), UI_HANDLES.get()) else {
        return;
    };
    let status = state.status.lock().unwrap().clone();
    let tip = format!("DeskLink Viewer — {status}");
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    fill_tip(&mut nid, &tip);
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);

    let st = state.stats.lock().unwrap().clone();
    // Auto-fill discovered LAN IP into open pairing dialog if user hasn't typed a full IP yet
    if let (Some(ip_hwnd), Some((disc_ip, _))) = (
        *ui.pair_ip_edit.lock().unwrap(),
        state.discovered_host.lock().unwrap().as_ref(),
    ) {
        let cur = read_hwnd_text(ip_hwnd);
        if cur.is_empty() || cur == "192.168.1." {
            let _ = SetWindowTextW(ip_hwnd, PCWSTR(to_wide(disc_ip).as_ptr()));
        }
    }
    let hw_tag = if st.hw_decode { "HW" } else { "SW" };
    let hud_text = format!(
        "  {}×{} · {} fps · {} ms · {}  ",
        st.width, st.height, st.fps, st.rtt_ms, hw_tag
    );
    let _ = SetWindowTextW(ui.hud_label, PCWSTR(to_wide(&hud_text).as_ptr()));
    let win_title = format!(
        "DeskLink · Màn hình phụ ({}×{} · {} fps · {} ms)",
        st.width, st.height, st.fps, st.rtt_ms
    );
    let _ = SetWindowTextW(ui.video_hwnd, PCWSTR(to_wide(&win_title).as_ptr()));
}

fn monitor_rect_for_window(hwnd: HWND) -> RECT {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            return mi.rcMonitor;
        }
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        rc
    }
}

/// Computes virtual-screen `(x, y, w, h)` for windowed mode on `mon_rc` without jumping back to primary.
fn calc_windowed_rect(mon_rc: RECT) -> (i32, i32, i32, i32) {
    let mon_w = (mon_rc.right - mon_rc.left).max(640);
    let mon_h = (mon_rc.bottom - mon_rc.top).max(360);
    let w = 1280.min(mon_w);
    let h = 720.min(mon_h);
    let x = mon_rc.left + ((mon_w - w) / 2).clamp(0, 100);
    let y = mon_rc.top + ((mon_h - h) / 2).clamp(0, 80);
    (x, y, w, h)
}

/// Computes virtual-screen `(x, y, w, h)` for the top-center fullscreen HUD on `mon_rc`.
fn calc_hud_rect(mon_rc: RECT, dpi: u32) -> (i32, i32, i32, i32) {
    let hud_w = sc(460, dpi);
    let hud_h = sc(34, dpi);
    let mon_w = mon_rc.right - mon_rc.left;
    let x = mon_rc.left + ((mon_w - hud_w) / 2).max(0);
    let y = mon_rc.top + sc(6, dpi);
    (x, y, hud_w, hud_h)
}

/// Returns `true` when the cursor (in virtual-screen coordinates) has left the fullscreen HUD top zone.
fn should_auto_hide_hud(pt: POINT, mon_rc: RECT, dpi: u32) -> bool {
    let hud_bottom = mon_rc.top + sc(46, dpi);
    pt.x < mon_rc.left || pt.x >= mon_rc.right || pt.y < mon_rc.top || pt.y > hud_bottom
}

unsafe fn sync_hud_dpi(ui: &UiHandles, target_dpi: u32) {
    let prev = ui.hud_dpi.swap(target_dpi, Ordering::AcqRel);
    if prev == target_dpi {
        return;
    }
    let (new_font_opt, font_wp) = make_ui_font(target_dpi);
    let repos = |child: HWND, x: i32, y: i32, w: i32, h: i32| {
        if !child.is_invalid() {
            let _ = SetWindowPos(
                child,
                None,
                sc(x, target_dpi),
                sc(y, target_dpi),
                sc(w, target_dpi),
                sc(h, target_dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            SendMessageW(child, WM_SETFONT, font_wp, LPARAM(1));
        }
    };
    repos(ui.hud_label, 8, 8, 260, 20);
    repos(ui.hud_btn_win, 276, 4, 82, 24);
    repos(ui.hud_btn_disc, 366, 4, 82, 24);

    let mut fg = ui.hud_font.lock().unwrap();
    if let Some(old_f) = fg.take() {
        if !old_f.is_invalid() {
            let _ = DeleteObject(old_f);
        }
    }
    *fg = new_font_opt;
}

unsafe fn show_hud(show: bool) {
    let Some(ui) = UI_HANDLES.get() else { return };
    if show && ui.is_fullscreen.load(Ordering::Relaxed) {
        let dpi = GetDpiForWindow(ui.video_hwnd).max(96);
        sync_hud_dpi(ui, dpi);
        let mon_rc = monitor_rect_for_window(ui.video_hwnd);
        let (x, y, hud_w, hud_h) = calc_hud_rect(mon_rc, dpi);
        let _ = SetWindowPos(
            ui.hud_hwnd,
            HWND_TOPMOST,
            x,
            y,
            hud_w,
            hud_h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        ui.hud_visible.store(true, Ordering::Relaxed);
        let _ = SetTimer(ui.video_hwnd, TIMER_HUD_HIDE, 2600, None);
    } else {
        let _ = KillTimer(ui.video_hwnd, TIMER_HUD_HIDE);
        let _ = ShowWindow(ui.hud_hwnd, SW_HIDE);
        ui.hud_visible.store(false, Ordering::Relaxed);
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let (Some(state), Some(ui)) = (VIEWER_STATE.get(), UI_HANDLES.get()) else {
        return;
    };
    let Ok(menu) = CreatePopupMenu() else { return };
    let status = state.status.lock().unwrap().clone();
    let connected = state.connected.load(Ordering::Relaxed);
    let autostart = is_autostart_enabled(AUTOSTART_NAME);
    let is_fs = ui.is_fullscreen.load(Ordering::Relaxed);

    let add = |id: usize, label: &str, flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS| {
        let w = to_wide(label);
        let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
    };

    add(0, &format!("DeskLink Viewer • {status}"), MF_STRING | MF_GRAYED);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    add(
        ID_TRAY_RECONNECT,
        "Kết nối tới PC ngay",
        MF_STRING | if connected { MF_GRAYED } else { Default::default() },
    );
    add(
        ID_TRAY_TOGGLE_FS,
        if is_fs { "Chuyển sang Cửa sổ (Ctrl+Alt+F)" } else { "Toàn màn hình (Ctrl+Alt+F)" },
        MF_STRING | if connected { Default::default() } else { MF_GRAYED },
    );
    add(
        ID_TRAY_DISCONNECT,
        "Ngắt kết nối (Ctrl+Alt+Q)",
        MF_STRING | if connected { Default::default() } else { MF_GRAYED },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    add(ID_TRAY_PAIR, "Ghép đôi PC mới (nhập PIN)...", MF_STRING);
    add(ID_TRAY_UNPAIR, "Xóa khóa ghép đôi đã lưu", MF_STRING);
    add(
        ID_TRAY_AUTOSTART,
        "Tự chạy cùng Windows",
        MF_STRING | if autostart { MF_CHECKED } else { Default::default() },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    add(ID_TRAY_EXIT, "Thoát DeskLink Viewer", MF_STRING);

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, None);
    let _ = DestroyMenu(menu);
}

unsafe fn open_pairing_dialog() {
    let (Some(state), Some(ui)) = (VIEWER_STATE.get(), UI_HANDLES.get()) else {
        return;
    };
    if let Some(existing) = *ui.pair_hwnd.lock().unwrap() {
        let _ = ShowWindow(existing, SW_SHOW);
        let _ = SetForegroundWindow(existing);
        return;
    }

    let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let dlg_class = to_wide("DeskLinkPairDlgClass");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(pair_dlg_proc),
        hInstance: hinst,
        hbrBackground: ui.br_base,
        lpszClassName: PCWSTR(dlg_class.as_ptr()),
        ..Default::default()
    };
    RegisterClassW(&wc);

    let style = WS_CAPTION | WS_SYSMENU | WS_VISIBLE;
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST,
        PCWSTR(dlg_class.as_ptr()),
        PCWSTR(to_wide("DeskLink — Ghép đôi PC (chỉ 1 lần)").as_ptr()),
        style,
        320,
        240,
        385,
        248,
        None,
        None,
        hinst,
        None,
    );
    let Ok(hwnd) = hwnd else { return };
    apply_dark_window_chrome(hwnd, false);
    if let Some(ic) = ui.custom_icon {
        set_window_icon(hwnd, ic);
    }

    let dpi = GetDpiForWindow(hwnd).max(96);
    let mut dlg_rc = RECT { left: 0, top: 0, right: sc(372, dpi), bottom: sc(218, dpi) };
    let _ = AdjustWindowRectExForDpi(&mut dlg_rc, style, false, WS_EX_TOPMOST, dpi);
    let _ = SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        0,
        0,
        dlg_rc.right - dlg_rc.left,
        dlg_rc.bottom - dlg_rc.top,
        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
    );

    let (pair_font_opt, font_wparam) = make_ui_font(dpi);
    let set_font = |c: HWND| {
        SendMessageW(c, WM_SETFONT, font_wparam, LPARAM(1));
    };

    let default_ip = state
        .discovered_host
        .lock()
        .unwrap()
        .as_ref()
        .map(|(ip, _)| ip.clone())
        .or_else(|| state.last_host_ip.lock().unwrap().clone())
        .unwrap_or_else(|| "192.168.1.".into());

    let mk_static = |text: &str, x: i32, y: i32, w: i32, h: i32| {
        if let Ok(c) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(to_wide("STATIC").as_ptr()),
            PCWSTR(to_wide(text).as_ptr()),
            WS_CHILD | WS_VISIBLE,
            sc(x, dpi),
            sc(y, dpi),
            sc(w, dpi),
            sc(h, dpi),
            hwnd,
            None,
            hinst,
            None,
        ) {
            set_font(c);
        }
    };

    mk_static("IP của PC (tự tìm trong mạng LAN):", 18, 16, 336, 20);
    let ip_edit = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(to_wide("EDIT").as_ptr()),
        PCWSTR(to_wide(&default_ip).as_ptr()),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
        sc(18, dpi),
        sc(38, dpi),
        sc(336, dpi),
        sc(26, dpi),
        hwnd,
        HMENU(ID_PAIR_IP as _),
        hinst,
        None,
    )
    .ok();
    if let Some(c) = ip_edit {
        set_font(c);
    }

    mk_static("Mã PIN 6 chữ số hiển thị trên PC Host:", 18, 76, 336, 20);
    let pin_edit = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(to_wide("EDIT").as_ptr()),
        PCWSTR(to_wide("").as_ptr()),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP,
        sc(18, dpi),
        sc(98, dpi),
        sc(336, dpi),
        sc(26, dpi),
        hwnd,
        HMENU(ID_PAIR_PIN as _),
        hinst,
        None,
    )
    .ok();
    if let Some(c) = pin_edit {
        set_font(c);
    }

    if let Ok(chk) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(to_wide("BUTTON").as_ptr()),
        PCWSTR(to_wide("Tự chạy cùng Windows && tự nối khi mở Laptop").as_ptr()),
        WINDOW_STYLE((WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_AUTOCHECKBOX),
        sc(18, dpi),
        sc(134, dpi),
        sc(336, dpi),
        sc(24, dpi),
        hwnd,
        HMENU(ID_PAIR_AUTOSTART as _),
        hinst,
        None,
    ) {
        set_font(chk);
        let checked = usize::from(is_autostart_enabled(AUTOSTART_NAME));
        SendMessageW(chk, BM_SETCHECK, WPARAM(checked), LPARAM(0));
    }

    if let Ok(btn) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(to_wide("BUTTON").as_ptr()),
        PCWSTR(to_wide("Ghép đôi & Kết nối").as_ptr()),
        WINDOW_STYLE((WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_OWNERDRAW),
        sc(194, dpi),
        sc(168, dpi),
        sc(160, dpi),
        sc(34, dpi),
        hwnd,
        HMENU(ID_PAIR_OK as _),
        hinst,
        None,
    ) {
        set_font(btn);
    }

    *ui.pair_hwnd.lock().unwrap() = Some(hwnd);
    *ui.pair_ip_edit.lock().unwrap() = ip_edit;
    *ui.pair_pin_edit.lock().unwrap() = pin_edit;
    if let Some(old_f) = ui.pair_font.lock().unwrap().replace(pair_font_opt.unwrap_or_default()) {
        if !old_f.is_invalid() {
            let _ = DeleteObject(old_f);
        }
    }
    if pair_font_opt.is_none() {
        *ui.pair_font.lock().unwrap() = None;
    }
}

unsafe fn read_hwnd_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf) as usize;
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

unsafe extern "system" fn pair_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            if let Some(ui) = UI_HANDLES.get() {
                let hdc = HDC(wparam.0 as *mut _);
                SetTextColor(hdc, TEXT_SECONDARY);
                SetBkColor(hdc, BG_BASE);
                return LRESULT(ui.br_base.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT => {
            if let Some(ui) = UI_HANDLES.get() {
                let hdc = HDC(wparam.0 as *mut _);
                SetTextColor(hdc, TEXT_PRIMARY);
                SetBkColor(hdc, BG_INPUT);
                return LRESULT(ui.br_input.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            if dis.CtlID as usize == ID_PAIR_OK {
                if let Some(ui) = UI_HANDLES.get() {
                    let dpi = GetDpiForWindow(hwnd).max(96);
                    FillRect(dis.hDC, &dis.rcItem, ui.br_base);
                    let pressed = (dis.itemState.0 & ODS_SELECTED) != 0;
                    let fill = if pressed { ACCENT_PRESS } else { ACCENT };
                    let font = *ui.pair_font.lock().unwrap();
                    draw_modern_button(
                        dis.hDC,
                        dis.rcItem,
                        "Ghép đôi & Kết nối",
                        font,
                        sc(8, dpi),
                        ButtonColors { fill, border: fill, fg: TEXT_WHITE },
                    );
                    return LRESULT(1);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            if cmd == ID_PAIR_AUTOSTART && lparam.0 != 0 {
                let checked = SendMessageW(HWND(lparam.0 as *mut _), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0;
                install_viewer_copy_and_autostart(checked);
            } else if cmd == ID_PAIR_OK || cmd == 1 {
                if let (Some(state), Some(ui)) = (VIEWER_STATE.get(), UI_HANDLES.get()) {
                    let ip = ui
                        .pair_ip_edit
                        .lock()
                        .unwrap()
                        .map(|h| read_hwnd_text(h))
                        .unwrap_or_default();
                    let pin = ui
                        .pair_pin_edit
                        .lock()
                        .unwrap()
                        .map(|h| read_hwnd_text(h))
                        .unwrap_or_default();
                    if ip.is_empty() || pin.len() < 6 {
                        let body = to_wide("Vui lòng nhập đúng IP của PC và mã PIN 6 chữ số.");
                        let title = to_wide("DeskLink — Thiếu thông tin");
                        MessageBoxW(hwnd, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONWARNING);
                    } else {
                        state.submit_pairing(ip, pin);
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(ui) = UI_HANDLES.get() {
                *ui.pair_hwnd.lock().unwrap() = None;
                *ui.pair_ip_edit.lock().unwrap() = None;
                *ui.pair_pin_edit.lock().unwrap() = None;
                if let Some(f) = ui.pair_font.lock().unwrap().take() {
                    if !f.is_invalid() {
                        let _ = DeleteObject(f);
                    }
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC => {
            if let Some(ui) = UI_HANDLES.get() {
                let hdc = HDC(wparam.0 as *mut _);
                SetTextColor(hdc, TEXT_PRIMARY);
                SetBkMode(hdc, TRANSPARENT);
                return LRESULT(ui.br_card.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
            if let Some(ui) = UI_HANDLES.get() {
                let dpi = ui.hud_dpi.load(Ordering::Relaxed).max(96);
                FillRect(dis.hDC, &dis.rcItem, ui.br_card);
                let pressed = (dis.itemState.0 & ODS_SELECTED) != 0;
                let font = *ui.hud_font.lock().unwrap();
                let (label, fill, border) = if dis.CtlID as usize == ID_HUD_DISCONNECT {
                    ("Ngắt", if pressed { DANGER_HOVER } else { DANGER_BG }, DANGER_HOVER)
                } else {
                    ("Cửa sổ", if pressed { BG_BTN_PRESS } else { BG_BTN }, BORDER_SUBTLE)
                };
                draw_modern_button(
                    dis.hDC,
                    dis.rcItem,
                    label,
                    font,
                    sc(6, dpi),
                    ButtonColors { fill, border, fg: TEXT_WHITE },
                );
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            if let (Some(state), Some(ui)) = (VIEWER_STATE.get(), UI_HANDLES.get()) {
                match id {
                    ID_HUD_WINDOW => {
                        let next = !ui.is_fullscreen.load(Ordering::Relaxed);
                        set_display_mode(ui.video_hwnd, next);
                    }
                    ID_HUD_DISCONNECT => {
                        state.paused_by_user.store(true, Ordering::Relaxed);
                        state.disconnect_now.store(true, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn video_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP {
                show_tray_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_UI_STATUS => {
            update_hud_and_tray(hwnd);
            LRESULT(0)
        }
        WM_UI_READY => {
            if let Some(state) = VIEWER_STATE.get() {
                let want_fs = !state.force_windowed.load(Ordering::Relaxed);
                set_display_mode(hwnd, want_fs);
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                // Keep laptop display awake while acting as an extended monitor
                let _ = SetThreadExecutionState(
                    ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
                );
                let _ = RegisterHotKey(
                    hwnd,
                    HOTKEY_TOGGLE_FS,
                    HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
                    b'F' as u32,
                );
                let _ = RegisterHotKey(
                    hwnd,
                    HOTKEY_DISCONNECT,
                    HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
                    b'Q' as u32,
                );
                update_hud_and_tray(hwnd);
            }
            LRESULT(0)
        }
        WM_UI_LOST => {
            show_hud(false);
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = UnregisterHotKey(hwnd, HOTKEY_TOGGLE_FS);
            let _ = UnregisterHotKey(hwnd, HOTKEY_DISCONNECT);
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
            update_hud_and_tray(hwnd);
            LRESULT(0)
        }
        WM_UI_PAIR => {
            if let Some(state) = VIEWER_STATE.get() {
                if let Some(err) = state.last_pair_error.lock().unwrap().take() {
                    let body = to_wide(&err);
                    let title = to_wide("DeskLink — Ghép đôi chưa thành công");
                    MessageBoxW(hwnd, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONWARNING);
                }
            }
            open_pairing_dialog();
            LRESULT(0)
        }
        WM_UI_ACTIVATE => {
            if let Some(state) = VIEWER_STATE.get() {
                if state.connected.load(Ordering::Relaxed) {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                } else {
                    state.paused_by_user.store(false, Ordering::Relaxed);
                    if state.paired_key.lock().unwrap().is_none() {
                        open_pairing_dialog();
                    }
                }
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                if let Some(state) = VIEWER_STATE.get() {
                    let mut g = state.renderer.lock().unwrap();
                    if let Some(ref mut sr) = *g {
                        let _ = sr.0.resize(w, h);
                    }
                    if state.connected.load(Ordering::Relaxed) {
                        state.request_keyframe.store(true, Ordering::Relaxed);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // Hide the laptop's local cursor inside borderless monitor mode (except when top HUD is open)
            if let Some(ui) = UI_HANDLES.get() {
                if ui.is_fullscreen.load(Ordering::Relaxed)
                    && !ui.hud_visible.load(Ordering::Relaxed)
                {
                    SetCursor(None);
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16;
            if let Some(ui) = UI_HANDLES.get() {
                if ui.is_fullscreen.load(Ordering::Relaxed) {
                    let dpi = GetDpiForWindow(hwnd).max(96);
                    if i32::from(y) <= sc(10, dpi) {
                        if !ui.hud_visible.load(Ordering::Relaxed)
                            || ui.hud_dpi.load(Ordering::Relaxed) != dpi
                        {
                            show_hud(true);
                        } else {
                            let _ = SetTimer(ui.video_hwnd, TIMER_HUD_HIDE, 2600, None);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_HUD_HIDE {
                if let Some(ui) = UI_HANDLES.get() {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let mon_rc = monitor_rect_for_window(ui.video_hwnd);
                    let dpi = GetDpiForWindow(ui.video_hwnd).max(96);
                    if should_auto_hide_hud(pt, mon_rc, dpi) {
                        show_hud(false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(ui) = UI_HANDLES.get() {
                let next = !ui.is_fullscreen.load(Ordering::Relaxed);
                set_display_mode(hwnd, next);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let hk = wparam.0 as i32;
            if let (Some(state), Some(ui)) = (VIEWER_STATE.get(), UI_HANDLES.get()) {
                if hk == HOTKEY_TOGGLE_FS {
                    let next = !ui.is_fullscreen.load(Ordering::Relaxed);
                    set_display_mode(hwnd, next);
                } else if hk == HOTKEY_DISCONNECT {
                    state.paused_by_user.store(true, Ordering::Relaxed);
                    state.disconnect_now.store(true, Ordering::Relaxed);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            if let (Some(state), Some(ui)) = (VIEWER_STATE.get(), UI_HANDLES.get()) {
                match id {
                    ID_TRAY_RECONNECT => {
                        state.paused_by_user.store(false, Ordering::Relaxed);
                    }
                    ID_TRAY_TOGGLE_FS => {
                        let next = !ui.is_fullscreen.load(Ordering::Relaxed);
                        set_display_mode(hwnd, next);
                    }
                    ID_TRAY_DISCONNECT => {
                        state.paused_by_user.store(true, Ordering::Relaxed);
                        state.disconnect_now.store(true, Ordering::Relaxed);
                    }
                    ID_TRAY_PAIR => open_pairing_dialog(),
                    ID_TRAY_UNPAIR => {
                        state.unpair();
                        open_pairing_dialog();
                    }
                    ID_TRAY_AUTOSTART => {
                        let next = !is_autostart_enabled(AUTOSTART_NAME);
                        install_viewer_copy_and_autostart(next);
                    }
                    ID_TRAY_EXIT => {
                        state.shutdown.store(true, Ordering::Relaxed);
                        state.disconnect_now.store(true, Ordering::Relaxed);
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Closing the window cleanly disconnects and returns to tray
            if let Some(state) = VIEWER_STATE.get() {
                state.paused_by_user.store(true, Ordering::Relaxed);
                state.disconnect_now.store(true, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(ui) = UI_HANDLES.get() {
                if let Some(f) = ui.hud_font.lock().unwrap().take() {
                    if !f.is_invalid() {
                        let _ = DeleteObject(f);
                    }
                }
                let _ = DeleteObject(ui.br_base);
                let _ = DeleteObject(ui.br_card);
                let _ = DeleteObject(ui.br_input);
                if let Some(ic) = ui.custom_icon {
                    let _ = DestroyIcon(ic);
                }
            }
            let _ = UnregisterHotKey(hwnd, HOTKEY_TOGGLE_FS);
            let _ = UnregisterHotKey(hwnd, HOTKEY_DISCONNECT);
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_viewer_ui(state: Arc<ViewerState>, is_autostart: bool) -> Result<(), String> {
    let _ = VIEWER_STATE.set(state.clone());

    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let custom_icon = create_desklink_icon();
        let icon = custom_icon.unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
        let br_base = CreateSolidBrush(BG_BASE);
        let br_card = CreateSolidBrush(BG_CARD);
        let br_input = CreateSolidBrush(BG_INPUT);

        // Main D3D11 video window (starts hidden until stream connects)
        let cls = to_wide(VIEWER_WINDOW_CLASS);
        let wc = WNDCLASSW {
            style: windows::Win32::UI::WindowsAndMessaging::CS_DBLCLKS,
            lpfnWndProc: Some(video_wnd_proc),
            hInstance: hinst,
            hIcon: icon,
            hbrBackground: CreateSolidBrush(COLORREF(0x00000000)),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let video_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(to_wide("DeskLink · Màn hình phụ").as_ptr()),
            WS_OVERLAPPEDWINDOW,
            100,
            80,
            1280,
            720,
            None,
            None,
            hinst,
            None,
        )
        .map_err(|e| format!("CreateWindowExW(video): {e}"))?;
        apply_dark_window_chrome(video_hwnd, false);
        set_window_icon(video_hwnd, icon);

        // Initialize D3D11 swapchain + GPU cursor renderer immediately
        let mut rc = RECT::default();
        let _ = GetClientRect(video_hwnd, &mut rc);
        let init_w = (rc.right - rc.left).max(640) as u32;
        let init_h = (rc.bottom - rc.top).max(360) as u32;
        let renderer = D3D11Renderer::new(video_hwnd, init_w, init_h)?;
        *state.renderer.lock().unwrap() = Some(SendRenderer(renderer));

        // Translucent top-edge HUD bar (hidden until laptop touchpad touches top edge)
        let hud_cls = to_wide("DeskLinkHudBarClass");
        let hwc = WNDCLASSW {
            lpfnWndProc: Some(hud_wnd_proc),
            hInstance: hinst,
            hbrBackground: br_card,
            lpszClassName: PCWSTR(hud_cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&hwc);

        let hud_dpi = GetDpiForWindow(video_hwnd).max(96);
        let (hud_font_opt, hud_font_wp) = make_ui_font(hud_dpi);

        let hud_hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PCWSTR(hud_cls.as_ptr()),
            PCWSTR(to_wide("").as_ptr()),
            WS_POPUP | WS_BORDER,
            0,
            0,
            sc(460, hud_dpi),
            sc(34, hud_dpi),
            video_hwnd,
            None,
            hinst,
            None,
        )
        .map_err(|e| format!("CreateWindowExW(hud): {e}"))?;
        apply_dark_window_chrome(hud_hwnd, true);
        let _ = SetLayeredWindowAttributes(hud_hwnd, COLORREF(0), 236, LWA_ALPHA);

        let hud_label = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(to_wide("STATIC").as_ptr()),
            PCWSTR(to_wide("  DeskLink · Đang kết nối...  ").as_ptr()),
            WS_CHILD | WS_VISIBLE,
            sc(8, hud_dpi),
            sc(8, hud_dpi),
            sc(260, hud_dpi),
            sc(20, hud_dpi),
            hud_hwnd,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();
        SendMessageW(hud_label, WM_SETFONT, hud_font_wp, LPARAM(1));

        let hud_btn_win = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(to_wide("BUTTON").as_ptr()),
            PCWSTR(to_wide("Cửa sổ").as_ptr()),
            WINDOW_STYLE((WS_CHILD | WS_VISIBLE).0 | BS_OWNERDRAW),
            sc(276, hud_dpi),
            sc(4, hud_dpi),
            sc(82, hud_dpi),
            sc(24, hud_dpi),
            hud_hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_HUD_WINDOW as _),
            hinst,
            None,
        )
        .unwrap_or_default();
        if !hud_btn_win.is_invalid() {
            SendMessageW(hud_btn_win, WM_SETFONT, hud_font_wp, LPARAM(1));
        }
        let hud_btn_disc = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(to_wide("BUTTON").as_ptr()),
            PCWSTR(to_wide("Ngắt").as_ptr()),
            WINDOW_STYLE((WS_CHILD | WS_VISIBLE).0 | BS_OWNERDRAW),
            sc(366, hud_dpi),
            sc(4, hud_dpi),
            sc(82, hud_dpi),
            sc(24, hud_dpi),
            hud_hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(ID_HUD_DISCONNECT as _),
            hinst,
            None,
        )
        .unwrap_or_default();
        if !hud_btn_disc.is_invalid() {
            SendMessageW(hud_btn_disc, WM_SETFONT, hud_font_wp, LPARAM(1));
        }

        let _ = UI_HANDLES.set(UiHandles {
            video_hwnd,
            hud_hwnd,
            hud_label,
            hud_btn_win,
            hud_btn_disc,
            hud_dpi: AtomicU32::new(hud_dpi),
            hud_font: Mutex::new(hud_font_opt),
            pair_hwnd: Mutex::new(None),
            pair_ip_edit: Mutex::new(None),
            pair_pin_edit: Mutex::new(None),
            pair_font: Mutex::new(None),
            custom_icon,
            br_base,
            br_card,
            br_input,
            is_fullscreen: AtomicBool::new(false),
            hud_visible: AtomicBool::new(false),
        });

        // Tray icon
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: video_hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        fill_tip(&mut nid, "DeskLink Viewer — Đang tìm PC...");
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        // Wire UI events from background network thread safely to UI thread
        let hwnd_raw = video_hwnd.0 as isize;
        state.set_ui_callback(move |ev| {
            let msg = match ev {
                UiEvent::StatusChanged => WM_UI_STATUS,
                UiEvent::StreamReady => WM_UI_READY,
                UiEvent::StreamLost => WM_UI_LOST,
                UiEvent::NeedPairing => WM_UI_PAIR,
            };
            let _ = PostMessageW(HWND(hwnd_raw as *mut _), msg, WPARAM(0), LPARAM(0));
        });

        // Start network discovery & auto-reconnect loop
        crate::client::spawn_client_worker(state.clone());

        // Opt-in autostart only (never silently copies or modifies Registry on first run)
        if !is_autostart
            && !state.force_windowed.load(Ordering::Relaxed)
            && state.paired_key.lock().unwrap().is_none()
            && state.pending_pin.lock().unwrap().is_none()
        {
            open_pairing_dialog();
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let handled_by_dlg = UI_HANDLES
                .get()
                .and_then(|u| *u.pair_hwnd.lock().unwrap())
                .map(|dlg| IsDialogMessageW(dlg, &msg).as_bool())
                .unwrap_or(false);
            if !handled_by_dlg {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_positioning_and_autohide_work_on_non_origin_monitors_and_hidpi() {
        // Left monitor (-1920, 0) at 96 DPI
        let left_mon = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        let (x, y, w, h) = calc_hud_rect(left_mon, 96);
        assert_eq!((x, y, w, h), (-1190, 6, 460, 34));
        assert!(!should_auto_hide_hud(POINT { x: -1000, y: 20 }, left_mon, 96));
        assert!(should_auto_hide_hud(POINT { x: -1000, y: 47 }, left_mon, 96));
        assert!(should_auto_hide_hud(POINT { x: 100, y: 20 }, left_mon, 96));

        // Right monitor (1920, 0) at 150% DPI (144)
        let right_mon = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        let (x, y, w, h) = calc_hud_rect(right_mon, 144);
        assert_eq!((x, y, w, h), (2535, 9, 690, 51));
        assert!(!should_auto_hide_hud(POINT { x: 2600, y: 60 }, right_mon, 144));
        assert!(should_auto_hide_hud(POINT { x: 2600, y: 70 }, right_mon, 144));

        // Monitor above primary (0, -1080) at 96 DPI
        let top_mon = RECT { left: 0, top: -1080, right: 1920, bottom: 0 };
        let (x, y, _, _) = calc_hud_rect(top_mon, 96);
        assert_eq!((x, y), (730, -1074));
        assert!(!should_auto_hide_hud(POINT { x: 800, y: -1050 }, top_mon, 96));
        assert!(should_auto_hide_hud(POINT { x: 800, y: -1030 }, top_mon, 96));

        // Monitor below primary (0, 1080) at 125% DPI (120)
        let bot_mon = RECT { left: 0, top: 1080, right: 1920, bottom: 2160 };
        let (_, y, _, _) = calc_hud_rect(bot_mon, 120);
        assert_eq!(y, 1080 + sc(6, 120));
        assert!(!should_auto_hide_hud(POINT { x: 800, y: 1120 }, bot_mon, 120));
        assert!(should_auto_hide_hud(POINT { x: 800, y: 1150 }, bot_mon, 120));

        // Narrow monitor smaller than HUD width does not go past monitor left edge
        let narrow = RECT { left: 100, top: 200, right: 400, bottom: 600 };
        let (x, y, _, _) = calc_hud_rect(narrow, 96);
        assert_eq!((x, y), (100, 206));

        // Exiting fullscreen on a non-origin monitor stays on that monitor
        assert_eq!(calc_windowed_rect(left_mon), (-1820, 80, 1280, 720));
        assert_eq!(calc_windowed_rect(right_mon), (2020, 80, 1280, 720));
        assert_eq!(calc_windowed_rect(top_mon), (100, -1000, 1280, 720));
    }
}
