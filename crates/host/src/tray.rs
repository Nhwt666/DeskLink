use crate::display::{MonitorSide, find_secondary_display};
use crate::network::HostState;
use crate::qr::{QrMatrix, encode_qr_v3_l};
use crate::setup::{
    HOST_AUTOSTART_NAME, detect_lan_ip, is_active_network_public, launch_elevated_setup_and_wait,
    set_user_autostart,
};
use crate::vdd::{VddBackendKind, detect_vdd_backend, is_vdd_available};
use crate::web_server::WEB_HTTP_PORT;
use desklink_common::autostart::is_autostart_enabled;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex, OnceLock, atomic::Ordering};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DEFAULT_GUI_FONT, DeleteObject, EndPaint, FillRect,
    GetStockObject, HFONT, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, HMENU, IDI_APPLICATION, IDYES, LoadIconW,
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MF_CHECKED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
    SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetForegroundWindow,
    SetWindowPos, SetWindowTextW, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_LBUTTONUP, WM_PAINT, WM_RBUTTONUP, WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_CHILD,
    WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

pub const HOST_WINDOW_CLASS: &str = "DeskLinkHostV2PanelClass";
pub const WM_SHOW_PANEL: u32 = WM_APP + 10;

const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH_UI: u32 = WM_APP + 2;
const WM_FIRST_RUN_DRIVER: u32 = WM_APP + 3;

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const SS_NOPREFIX: u32 = 0x0080;
const SS_ENDELLIPSIS: u32 = 0x4000;

const ID_SHOW_PANEL: usize = 1000;
const ID_NEW_PIN: usize = 1002;
const ID_INSTALL_DRIVER: usize = 1003;
const ID_HIDE_TRAY: usize = 1004;
const ID_SIDE_AUTO: usize = 1010;
const ID_SIDE_LEFT: usize = 1011;
const ID_SIDE_RIGHT: usize = 1012;
const ID_FPS_AUTO: usize = 1020;
const ID_FPS_60: usize = 1021;
const ID_FPS_120: usize = 1022;
const ID_BITRATE_6: usize = 1030;
const ID_BITRATE_10: usize = 1031;
const ID_BITRATE_18: usize = 1032;
const ID_AUTOSTART: usize = 1040;
const ID_DISCONNECT: usize = 1050;
const ID_EXIT: usize = 1099;

const PUBLIC_NET_WARN: &str =
    "⚠ Mạng đang là Public — đổi sang Private\ntrong Windows Settings để LAN nối được!";
const LBL_NET_W: i32 = 418;
const LBL_NET_H: i32 = 42;
const PANEL_CLIENT_H: i32 = 260;

struct PanelControls {
    lbl_status: HWND,
    lbl_driver: HWND,
    lbl_web: HWND,
    lbl_pin: HWND,
    lbl_net: HWND,
    chk_autostart: HWND,
    dpi: u32,
    ui_font: Option<HFONT>,
    qr: Mutex<Option<QrMatrix>>,
}
unsafe impl Send for PanelControls {}
unsafe impl Sync for PanelControls {}

fn sc(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

static GLOBAL_STATE: OnceLock<Arc<HostState>> = OnceLock::new();
static PANEL_CTRLS: OnceLock<PanelControls> = OnceLock::new();

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn fill_tip(nid: &mut NOTIFYICONDATAW, text: &str) {
    let w: Vec<u16> = OsStr::new(text).encode_wide().collect();
    nid.szTip.fill(0);
    let n = w.len().min(nid.szTip.len() - 1);
    nid.szTip[..n].copy_from_slice(&w[..n]);
}

unsafe fn refresh_ui(hwnd: HWND) {
    let Some(state) = GLOBAL_STATE.get() else { return };
    let status = state.status.lock().unwrap().clone();
    let pin = state.pin.lock().unwrap().clone();
    let paired_count = state.paired_keys.lock().unwrap().len();
    let lan_ip = detect_lan_ip();
    let web_url = format!("http://{lan_ip}:{WEB_HTTP_PORT}");

    let tip = format!("DeskLink Host — {status}");
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    fill_tip(&mut nid, &tip);
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);

    if let Some(c) = PANEL_CTRLS.get() {
        let _ = SetWindowTextW(
            c.lbl_status,
            PCWSTR(to_wide(&format!("Trạng thái:  {status}")).as_ptr()),
        );
        let drv_text = match detect_vdd_backend() {
            VddBackendKind::ParsecVdd => "Driver màn phụ:  Parsec VDD (WHQL · Sẵn sàng)",
            VddBackendKind::MttVdd => "Driver màn phụ:  MTT Virtual-Display-Driver (FOSS · Sẵn sàng)",
            VddBackendKind::None if find_secondary_display().is_some() => {
                "Driver màn phụ:  Đang dùng màn phụ có sẵn / Dummy Plug"
            }
            VddBackendKind::None => "Driver màn phụ:  Chưa cài (cài MTT VDD / Parsec VDD)",
        };
        let _ = SetWindowTextW(c.lbl_driver, PCWSTR(to_wide(drv_text).as_ptr()));
        let _ = SetWindowTextW(
            c.lbl_web,
            PCWSTR(to_wide(&format!("Mở Web (không cần cài app):  {web_url}")).as_ptr()),
        );
        let pin_note = if paired_count > 0 {
            format!("Mã PIN ghép đôi:  {pin}   ({paired_count} thiết bị đã lưu)")
        } else {
            format!("Mã PIN ghép đôi:  {pin}   (Nhập trên Web hoặc Viewer)")
        };
        let _ = SetWindowTextW(c.lbl_pin, PCWSTR(to_wide(&pin_note).as_ptr()));
        let net_note = if is_active_network_public() {
            PUBLIC_NET_WARN
        } else {
            "Mạng Windows:  Private / Sẵn sàng cho kết nối LAN"
        };
        let _ = SetWindowTextW(c.lbl_net, PCWSTR(to_wide(net_note).as_ptr()));
        let checked = usize::from(is_autostart_enabled(HOST_AUTOSTART_NAME));
        SendMessageW(c.chk_autostart, BM_SETCHECK, WPARAM(checked), LPARAM(0));

        *c.qr.lock().unwrap() = encode_qr_v3_l(&web_url);
        let _ = InvalidateRect(hwnd, None, true);
    }
}

unsafe fn run_driver_install_flow(hwnd: HWND) {
    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };

    match launch_elevated_setup_and_wait(hwnd, &exe_path) {
        Ok(()) => {
            if let Some(state) = GLOBAL_STATE.get() {
                if is_vdd_available() || find_secondary_display().is_some() {
                    state.set_status("Đang chờ kết nối (Native hoặc Web)...");
                } else {
                    state.set_status("Đã mở Firewall LAN — hãy cài Virtual-Display-Driver hoặc Parsec VDD");
                }
            }
            refresh_ui(hwnd);
            let public_warn = if is_active_network_public() {
                "\n\n⚠ CẢNH BÁO: Mạng Ethernet/Wi-Fi trên PC này đang ở chế độ PUBLIC!\nWindows Firewall chỉ cho phép LAN trên mạng PRIVATE — hãy mở:\nSettings → Network & internet → Ethernet/Wi-Fi → chọn Private network."
            } else {
                ""
            };
            let base = if is_vdd_available() {
                "Đã mở Firewall LAN (Native + Web Viewer) và cấu hình driver màn hình ảo thành công!"
            } else {
                "Đã mở Firewall LAN (cổng 48720–48724).\n\nPC chưa có driver màn hình ảo — bạn có thể cài bản open-source tại:\nhttps://github.com/VirtualDrivers/Virtual-Display-Driver\nhoặc cắm HDMI dummy plug."
            };
            let msg = format!("{base}{public_warn}");
            let body = to_wide(&msg);
            let title = to_wide("DeskLink Host — Thiết lập PC");
            MessageBoxW(hwnd, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION);
        }
        Err(e) => {
            let body = to_wide(&format!("Chưa hoàn tất thiết lập:\n{e}"));
            let title = to_wide("DeskLink Host — Lỗi thiết lập");
            MessageBoxW(hwnd, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR);
        }
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Some(state) = GLOBAL_STATE.get() else { return };
    let Ok(menu) = CreatePopupMenu() else { return };

    let status = state.status.lock().unwrap().clone();
    let pin = state.pin.lock().unwrap().clone();
    let side = *state.side.lock().unwrap();
    let fps = state.fps_cap.load(Ordering::Relaxed);
    let mbps = state.bitrate_mbps.load(Ordering::Relaxed);
    let connected = state.connected.load(Ordering::Relaxed);
    let autostart = is_autostart_enabled(HOST_AUTOSTART_NAME);

    let add_item =
        |id: usize, label: &str, flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS| {
            let w = to_wide(label);
            let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
        };

    add_item(0, &format!("DeskLink Host • {status}"), MF_STRING | MF_GRAYED);
    add_item(ID_SHOW_PANEL, &format!("Mở bảng điều khiển / QR (PIN: {pin})"), MF_STRING);
    add_item(ID_NEW_PIN, "Đổi mã PIN mới && xóa thiết bị đã ghép", MF_STRING);
    add_item(ID_INSTALL_DRIVER, "Mở Firewall && Kiểm tra Driver PC...", MF_STRING);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_SIDE_AUTO,
        "Vị trí màn phụ: Tự động (theo Windows)",
        MF_STRING | if side == MonitorSide::Auto { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_SIDE_LEFT,
        "Vị trí màn phụ: Bên Trái PC",
        MF_STRING | if side == MonitorSide::Left { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_SIDE_RIGHT,
        "Vị trí màn phụ: Bên Phải PC",
        MF_STRING | if side == MonitorSide::Right { MF_CHECKED } else { Default::default() },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_FPS_AUTO,
        "Tần số tối đa: Tự động (≤120 Hz)",
        MF_STRING | if fps == 0 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_FPS_60,
        "Tần số tối đa: 60 Hz",
        MF_STRING | if fps == 60 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_FPS_120,
        "Tần số tối đa: 120 Hz",
        MF_STRING | if fps == 120 { MF_CHECKED } else { Default::default() },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_BITRATE_6,
        "Chất lượng: Siêu nhẹ Wi-Fi (6 Mbps)",
        MF_STRING | if mbps == 6 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_BITRATE_10,
        "Chất lượng: Cân bằng mượt (10 Mbps)",
        MF_STRING | if mbps == 10 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_BITRATE_18,
        "Chất lượng: Sắc nét cao (18 Mbps)",
        MF_STRING | if mbps == 18 { MF_CHECKED } else { Default::default() },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_AUTOSTART,
        "Tự chạy cùng Windows",
        MF_STRING | if autostart { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_DISCONNECT,
        "Ngắt kết nối hiện tại",
        MF_STRING | if connected { Default::default() } else { MF_GRAYED },
    );
    add_item(ID_EXIT, "Thoát DeskLink Host", MF_STRING);

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, None);
    let _ = DestroyMenu(menu);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(c) = PANEL_CTRLS.get() {
                if let Some(ref qr) = *c.qr.lock().unwrap() {
                    let dpi = c.dpi;
                    let ox = sc(448, dpi);
                    let oy = sc(16, dpi);
                    let cell = sc(4, dpi).max(2);
                    let pad = cell * 4; // Full 4-module ISO/IEC 18004 quiet zone at every DPI
                    let total = (qr.size as i32) * cell + pad * 2;
                    let white = CreateSolidBrush(COLORREF(0x00FFFFFF));
                    let black = CreateSolidBrush(COLORREF(0x00111111));
                    let bg = RECT { left: ox, top: oy, right: ox + total, bottom: oy + total };
                    FillRect(hdc, &bg, white);
                    for y in 0..qr.size {
                        for x in 0..qr.size {
                            if qr.get(x, y) {
                                let r = RECT {
                                    left: ox + pad + (x as i32) * cell,
                                    top: oy + pad + (y as i32) * cell,
                                    right: ox + pad + (x as i32 + 1) * cell,
                                    bottom: oy + pad + (y as i32 + 1) * cell,
                                };
                                FillRect(hdc, &r, black);
                            }
                        }
                    }
                    let _ = DeleteObject(white);
                    let _ = DeleteObject(black);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP {
                show_context_menu(hwnd);
            } else if ev == WM_LBUTTONUP {
                refresh_ui(hwnd);
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_SHOW_PANEL => {
            refresh_ui(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            LRESULT(0)
        }
        WM_REFRESH_UI => {
            refresh_ui(hwnd);
            LRESULT(0)
        }
        WM_FIRST_RUN_DRIVER => {
            if !is_vdd_available() && find_secondary_display().is_none() {
                let body = to_wide(
                    "PC chưa có driver tạo màn hình phụ.\n\nBấm Yes để mở Firewall mạng LAN và tự cài driver (nếu sẵn trên máy) hoặc xem hướng dẫn tải Virtual-Display-Driver open-source.",
                );
                let title = to_wide("DeskLink Host — Thiết lập lần đầu");
                if MessageBoxW(
                    hwnd,
                    PCWSTR(body.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_YESNO | MB_ICONQUESTION,
                ) == IDYES
                {
                    run_driver_install_flow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            if let Some(state) = GLOBAL_STATE.get() {
                match id {
                    ID_SHOW_PANEL => {
                        refresh_ui(hwnd);
                        let _ = ShowWindow(hwnd, SW_SHOW);
                        let _ = SetForegroundWindow(hwnd);
                    }
                    ID_HIDE_TRAY => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    ID_INSTALL_DRIVER => {
                        run_driver_install_flow(hwnd);
                    }
                    ID_NEW_PIN => {
                        let pin = state.regenerate_pin_and_unpair();
                        refresh_ui(hwnd);
                        let body = to_wide(&format!(
                            "Đã xóa toàn bộ khóa ghép đôi cũ.\nMã PIN mới của PC:\n\n    {pin}"
                        ));
                        let title = to_wide("DeskLink Host — Mã PIN mới");
                        MessageBoxW(
                            hwnd,
                            PCWSTR(body.as_ptr()),
                            PCWSTR(title.as_ptr()),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                    ID_SIDE_AUTO => {
                        *state.side.lock().unwrap() = MonitorSide::Auto;
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_SIDE_LEFT => {
                        *state.side.lock().unwrap() = MonitorSide::Left;
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_SIDE_RIGHT => {
                        *state.side.lock().unwrap() = MonitorSide::Right;
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_FPS_AUTO => {
                        state.fps_cap.store(0, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_FPS_60 => {
                        state.fps_cap.store(60, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_FPS_120 => {
                        state.fps_cap.store(120, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_BITRATE_6 => {
                        state.bitrate_mbps.store(6, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_BITRATE_10 => {
                        state.bitrate_mbps.store(10, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_BITRATE_18 => {
                        state.bitrate_mbps.store(18, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_AUTOSTART => {
                        let next = if lparam.0 != 0 {
                            let h = HWND(lparam.0 as *mut _);
                            SendMessageW(h, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0
                        } else {
                            !is_autostart_enabled(HOST_AUTOSTART_NAME)
                        };
                        let _ = set_user_autostart(next);
                        refresh_ui(hwnd);
                    }
                    ID_DISCONNECT => {
                        state.disconnect_now.store(true, Ordering::Relaxed);
                    }
                    ID_EXIT => {
                        state.shutdown.store(true, Ordering::Relaxed);
                        state.disconnect_now.store(true, Ordering::Relaxed);
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(c) = PANEL_CTRLS.get() {
                if let Some(f) = c.ui_font {
                    let _ = DeleteObject(f);
                }
            }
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

pub fn run_tray_loop(state: Arc<HostState>, show_panel_on_start: bool) {
    let _ = GLOBAL_STATE.set(state.clone());

    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class_name = to_wide(HOST_WINDOW_CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hbrBackground: CreateSolidBrush(COLORREF(0x00F5F5F5)),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(to_wide("DeskLink Host — PC (Native & Web Display)").as_ptr()),
            style,
            240,
            190,
            630,
            296,
            None,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW for host panel failed");

        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut client_rc = RECT {
            left: 0,
            top: 0,
            right: sc(614, dpi),
            bottom: sc(PANEL_CLIENT_H, dpi),
        };
        let _ = AdjustWindowRectExForDpi(&mut client_rc, style, false, WINDOW_EX_STYLE(0), dpi);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            client_rc.right - client_rc.left,
            client_rc.bottom - client_rc.top,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );

        let created_font = CreateFontW(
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
        let (ui_font_opt, font_wparam) = if !created_font.is_invalid() {
            (Some(created_font), WPARAM(created_font.0 as usize))
        } else {
            (None, WPARAM(GetStockObject(DEFAULT_GUI_FONT).0 as usize))
        };
        let set_font = |child: HWND| {
            SendMessageW(child, WM_SETFONT, font_wparam, LPARAM(1));
        };

        let mk_label = |text: &str, x: i32, y: i32, w: i32, h: i32, extra: u32| -> HWND {
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(to_wide("STATIC").as_ptr()),
                PCWSTR(to_wide(text).as_ptr()),
                WINDOW_STYLE((WS_CHILD | WS_VISIBLE).0 | SS_NOPREFIX | extra),
                sc(x, dpi),
                sc(y, dpi),
                sc(w, dpi),
                sc(h, dpi),
                hwnd,
                None,
                hinst,
                None,
            )
            .unwrap_or_default();
            set_font(c);
            c
        };

        let mk_btn = |text: &str, id: usize, x: i32, y: i32, w: i32, h: i32, extra: u32| -> HWND {
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(to_wide("BUTTON").as_ptr()),
                PCWSTR(to_wide(text).as_ptr()),
                WINDOW_STYLE((WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | extra),
                sc(x, dpi),
                sc(y, dpi),
                sc(w, dpi),
                sc(h, dpi),
                hwnd,
                HMENU(id as _),
                hinst,
                None,
            )
            .unwrap_or_default();
            set_font(c);
            c
        };

        let lbl_status = mk_label("Trạng thái: ...", 18, 16, 418, 22, SS_ENDELLIPSIS);
        let lbl_driver = mk_label("Driver màn phụ: ...", 18, 44, 418, 22, SS_ENDELLIPSIS);
        let lbl_web = mk_label("Mở Web (không cần cài app): ...", 18, 72, 418, 22, SS_ENDELLIPSIS);
        let lbl_pin = mk_label("Mã PIN ghép đôi: ...", 18, 100, 418, 22, SS_ENDELLIPSIS);
        let lbl_net = mk_label("Mạng Windows: ...", 18, 128, LBL_NET_W, LBL_NET_H, 0);
        let _lbl_qr = mk_label("Quét QR mở Web Viewer", 448, 172, 154, 20, 0);

        let chk_autostart = mk_btn(
            "Tự chạy ngầm cùng Windows lúc khởi động (tùy chọn)",
            ID_AUTOSTART,
            18,
            176,
            410,
            24,
            BS_AUTOCHECKBOX,
        );
        let _ = mk_btn("Firewall && Driver", ID_INSTALL_DRIVER, 18, 210, 128, 32, 0);
        let _ = mk_btn("Đổi mã PIN", ID_NEW_PIN, 156, 210, 122, 32, 0);
        let _ = mk_btn("Ẩn xuống khay", ID_HIDE_TRAY, 288, 210, 128, 32, 0);

        let _ = PANEL_CTRLS.set(PanelControls {
            lbl_status,
            lbl_driver,
            lbl_web,
            lbl_pin,
            lbl_net,
            chk_autostart,
            dpi,
            ui_font: ui_font_opt,
            qr: Mutex::new(None),
        });

        let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        let initial_tip = format!("DeskLink Host — {}", state.status.lock().unwrap());
        fill_tip(&mut nid, &initial_tip);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        refresh_ui(hwnd);

        let hwnd_raw = hwnd.0 as isize;
        state.set_on_change(move || {
            let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_REFRESH_UI, WPARAM(0), LPARAM(0));
        });

        if show_panel_on_start {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if !is_vdd_available() && find_secondary_display().is_none() {
                let _ = PostMessageW(hwnd, WM_FIRST_RUN_DRIVER, WPARAM(0), LPARAM(0));
            }
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DT_CALCRECT, DT_WORDBREAK, DeleteDC, DrawTextW, SelectObject,
    };

    #[test]
    fn public_network_warning_fits_without_clipping_at_96_125_150_dpi() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            assert!(!hdc.is_invalid());
            let mut text: Vec<u16> = OsStr::new(PUBLIC_NET_WARN).encode_wide().collect();
            for dpi in [96u32, 120, 144, 168, 192] {
                let font = CreateFontW(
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
                assert!(!font.is_invalid());
                let old = SelectObject(hdc, font);
                let box_w = sc(LBL_NET_W, dpi);
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: box_w,
                    bottom: 0,
                };
                let measured_h = DrawTextW(hdc, &mut text, &mut rc, DT_CALCRECT | DT_WORDBREAK);
                // Each explicit line must also fit well inside box_w without wrapping mid-word
                for line in PUBLIC_NET_WARN.lines() {
                    let mut lbuf: Vec<u16> = OsStr::new(line).encode_wide().collect();
                    let mut lrc = RECT::default();
                    let _ = DrawTextW(hdc, &mut lbuf, &mut lrc, DT_CALCRECT);
                    assert!(
                        lrc.right < box_w - sc(20, dpi),
                        "Line '{line}' is too close to edge at {dpi} DPI: {}px vs box {box_w}px",
                        lrc.right
                    );
                }
                SelectObject(hdc, old);
                let _ = DeleteObject(font);

                let box_h = sc(LBL_NET_H, dpi);
                assert!(
                    measured_h > 0 && measured_h <= box_h,
                    "Public network warning clips at {dpi} DPI: measured {measured_h}px > box {box_h}px"
                );
                assert!(sc(128 + LBL_NET_H, dpi) < sc(176, dpi), "lbl_net overlaps autostart checkbox");
                assert!(sc(210 + 32, dpi) < sc(PANEL_CLIENT_H, dpi), "buttons exceed client area");
            }
            let _ = DeleteDC(hdc);
        }
    }
}
