use crate::display::{MonitorSide, find_secondary_display};
use crate::network::HostState;
use crate::qr::{QrMatrix, encode_qr_v3_l};
use crate::setup::{
    HOST_AUTOSTART_NAME, detect_lan_ip, is_active_network_public, launch_elevated_setup_and_wait,
    set_user_autostart,
};
use crate::vdd::{VddBackendKind, detect_vdd_backend, is_vdd_available};
use crate::web_server::WEB_HTTP_PORT;
use crate::webrtc_sink::WEBRTC_UDP_PORT;
use desklink_common::autostart::is_autostart_enabled;
use desklink_common::ui_theme::{
    ButtonColors, DANGER_BG, DANGER_HOVER, DANGER_TEXT, TEXT_WHITE, WARN_TEXT,
    apply_dark_window_chrome_colors, create_desklink_icon, create_font, draw_modern_button,
    fill_round_rect, rgb, scale_px as sc, set_window_icon, to_wide,
};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use windows::Win32::Foundation::{COLORREF, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, HDC, HFONT, InvalidateRect, LineTo,
    MoveToEx, PAINTSTRUCT, PS_SOLID, SRCCOPY, SelectObject, SetBkMode, SetTextCharacterExtra,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, HICON, IDC_ARROW,
    IDC_HAND, IDI_APPLICATION, IDYES, KillTimer, LoadCursorW, LoadIconW, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowPos, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
    WNDCLASSW, WS_CAPTION, WS_MINIMIZEBOX, WS_SYSMENU,
};
use windows::core::PCWSTR;

pub const HOST_WINDOW_CLASS: &str = "DeskLinkHostV2PanelClass";
pub const WM_SHOW_PANEL: u32 = WM_APP + 10;

const WM_TRAY: u32 = WM_APP + 1;
const WM_REFRESH_UI: u32 = WM_APP + 2;
const WM_FIRST_RUN_DRIVER: u32 = WM_APP + 3;
const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_COPY_FLASH: usize = 7;
const CF_UNICODETEXT: u32 = 13;

const ID_SHOW_PANEL: usize = 1000;
const ID_NEW_PIN: usize = 1002;
const ID_INSTALL_DRIVER: usize = 1003;
const ID_HIDE_TRAY: usize = 1004;
const ID_COPY_URL: usize = 1005;
const ID_SIDE_AUTO: usize = 1010;
const ID_SIDE_LEFT: usize = 1011;
const ID_SIDE_RIGHT: usize = 1012;
const ID_FPS_AUTO: usize = 1020;
const ID_FPS_60: usize = 1021;
const ID_FPS_120: usize = 1022;
const ID_BITRATE_10: usize = 1030;
const ID_BITRATE_20: usize = 1031;
const ID_BITRATE_30: usize = 1032;
const ID_AUTOSTART: usize = 1040;
const ID_DISCONNECT: usize = 1050;
const ID_EXIT: usize = 1099;

const PANEL_CLIENT_W: i32 = 564;
const PANEL_CLIENT_H: i32 = 236;
const FOOTER_Y: i32 = 186;
const LEFT_X: i32 = 20;
const LEFT_TEXT_W: i32 = 360;
const PUBLIC_NET_WARN: &str = "Public network — click setup to fix";

// Concept F · Terminal Mono palette
const TERM_BG: COLORREF = rgb(6, 8, 11);             // #06080B
const TERM_FOOTER: COLORREF = rgb(10, 14, 20);       // #0A0E14
const TERM_BORDER: COLORREF = rgb(23, 32, 46);       // #17202E
const TERM_MUTED: COLORREF = rgb(100, 116, 139);     // #64748B
const TERM_SUB: COLORREF = rgb(148, 163, 184);       // #94A3B8
const TERM_TEXT: COLORREF = rgb(226, 232, 240);      // #E2E8F0
const TERM_GREEN: COLORREF = rgb(34, 197, 94);       // #22C55E
const TERM_COPIED: COLORREF = rgb(74, 222, 128);     // #4ADE80
const TERM_CYAN: COLORREF = rgb(56, 189, 248);       // #38BDF8
const TERM_CYAN_HOVER: COLORREF = rgb(125, 211, 252); // #7DD3FC
const TERM_TOGGLE_ON: COLORREF = rgb(16, 185, 129);  // #10B981
const TERM_TOGGLE_ON_H: COLORREF = rgb(5, 150, 105); // #059669
const TERM_TOGGLE_OFF: COLORREF = rgb(51, 65, 85);   // #334155
const TERM_TOGGLE_OFF_H: COLORREF = rgb(71, 85, 105); // #475569
const TERM_SETUP_BG: COLORREF = rgb(6, 78, 59);      // #064E3B
const TERM_SETUP_HOVER: COLORREF = rgb(6, 95, 70);   // #065F46
const TERM_SETUP_PRESS: COLORREF = rgb(2, 44, 34);   // #022C22
const TERM_SETUP_BD: COLORREF = rgb(16, 185, 129);   // #10B981
const TERM_SETUP_FG: COLORREF = rgb(110, 231, 183);  // #6EE7B7
const TERM_BTN_BG: COLORREF = rgb(17, 24, 39);       // #111827
const TERM_BTN_HOVER: COLORREF = rgb(30, 41, 59);    // #1E293B
const TERM_BTN_PRESS: COLORREF = rgb(15, 23, 42);    // #0F172A
const TERM_BTN_BD: COLORREF = rgb(51, 65, 85);       // #334155
const TERM_BTN_FG: COLORREF = rgb(203, 213, 225);    // #CBD5E1

#[derive(Clone)]
struct UiSnapshot {
    status: String,
    connected: bool,
    driver_ready: bool,
    driver_text: String,
    web_url: String,
    pin: String,
    is_public_net: bool,
    autostart: bool,
    qr: Option<QrMatrix>,
}

struct PanelFonts {
    mono: Option<HFONT>,
    pin: Option<HFONT>,
}

impl PanelFonts {
    unsafe fn new(dpi: u32) -> Self {
        Self {
            mono: create_font("Consolas", 13, 400, dpi),
            pin: create_font("Consolas", 26, 700, dpi),
        }
    }

    unsafe fn destroy(&self) {
        for f in [self.mono, self.pin].into_iter().flatten() {
            let _ = DeleteObject(f);
        }
    }
}

struct PanelUi {
    dpi: u32,
    fonts: PanelFonts,
    custom_icon: Option<HICON>,
    snap: Mutex<UiSnapshot>,
    hovered: AtomicUsize,
    pressed: AtomicUsize,
    copied_flash: AtomicBool,
    tracking_leave: AtomicBool,
}
unsafe impl Send for PanelUi {}
unsafe impl Sync for PanelUi {}

static GLOBAL_STATE: OnceLock<Arc<HostState>> = OnceLock::new();
static PANEL_UI: OnceLock<PanelUi> = OnceLock::new();

fn mk_rect(x: i32, y: i32, w: i32, h: i32, dpi: u32) -> RECT {
    RECT {
        left: sc(x, dpi),
        top: sc(y, dpi),
        right: sc(x + w, dpi),
        bottom: sc(y + h, dpi),
    }
}

fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

fn hit_targets(dpi: u32) -> [(usize, RECT); 6] {
    [
        (ID_COPY_URL, mk_rect(LEFT_X, 96, LEFT_TEXT_W, 26, dpi)),
        (ID_AUTOSTART, mk_rect(18, 194, 134, 34, dpi)),
        (ID_INSTALL_DRIVER, mk_rect(286, 197, 64, 28, dpi)),
        (ID_NEW_PIN, mk_rect(358, 197, 62, 28, dpi)),
        (ID_HIDE_TRAY, mk_rect(428, 197, 54, 28, dpi)),
        (ID_EXIT, mk_rect(490, 197, 54, 28, dpi)),
    ]
}

fn hit_test(dpi: u32, x: i32, y: i32) -> usize {
    for (id, rc) in hit_targets(dpi) {
        if pt_in_rect(rc, x, y) {
            return id;
        }
    }
    0
}

fn dashed_pin(pin: &str) -> String {
    if pin.len() == 6 && pin.is_ascii() {
        format!("{}-{}", &pin[..3], &pin[3..])
    } else {
        pin.to_string()
    }
}

fn format_terminal_status(
    connected: bool,
    is_public_net: bool,
    driver_ready: bool,
    raw_status: &str,
) -> (&'static str, COLORREF, String) {
    if connected {
        let msg = if let Some(rest) = raw_status.strip_prefix("Streaming to ") {
            if let Some((_, details)) = rest.split_once(": ") {
                let compact = details.split(" (").next().unwrap_or(details);
                format!("Live · {compact}")
            } else {
                raw_status.to_string()
            }
        } else {
            raw_status.to_string()
        };
        ("[OK]", TERM_GREEN, msg)
    } else if is_public_net {
        ("[WARN]", WARN_TEXT, PUBLIC_NET_WARN.to_string())
    } else if !driver_ready {
        ("[WARN]", WARN_TEXT, "No virtual display — click setup".to_string())
    } else if raw_status.starts_with("Waiting for connection") {
        ("[OK]", TERM_CYAN, "Ready for connection".to_string())
    } else {
        ("[WARN]", WARN_TEXT, raw_status.to_string())
    }
}

fn fill_tip(nid: &mut NOTIFYICONDATAW, text: &str) {
    let w: Vec<u16> = OsStr::new(text).encode_wide().collect();
    nid.szTip.fill(0);
    let n = w.len().min(nid.szTip.len() - 1);
    nid.szTip[..n].copy_from_slice(&w[..n]);
}

unsafe fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let wide = to_wide(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    if OpenClipboard(hwnd).is_err() {
        return false;
    }
    let _ = EmptyClipboard();
    let ok = if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
        let ptr = GlobalLock(hmem);
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, byte_len);
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_ok()
        } else {
            false
        }
    } else {
        false
    };
    let _ = CloseClipboard();
    ok
}

unsafe fn draw_text(
    hdc: HDC,
    text: &str,
    mut rc: RECT,
    font: Option<HFONT>,
    color: COLORREF,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let old_f = font.map(|f| SelectObject(hdc, f));
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, color);
    let mut wide = to_wide(text);
    let len = wide.len().saturating_sub(1);
    DrawTextW(hdc, &mut wide[..len], &mut rc, flags | DT_NOPREFIX);
    if let Some(of) = old_f {
        SelectObject(hdc, of);
    }
}

unsafe fn draw_dot(hdc: HDC, cx: i32, cy: i32, r: i32, color: COLORREF) {
    let br = CreateSolidBrush(color);
    let pen = CreatePen(PS_SOLID, 1, color);
    let ob = SelectObject(hdc, br);
    let op = SelectObject(hdc, pen);
    let _ = Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    let _ = DeleteObject(br);
    let _ = DeleteObject(pen);
}

unsafe fn draw_tag_line(
    hdc: HDC,
    rc: RECT,
    dpi: u32,
    font: Option<HFONT>,
    tag: (&str, COLORREF),
    msg: (&str, COLORREF),
) {
    let old_f = font.map(|f| SelectObject(hdc, f));
    let mut tag_rc = RECT::default();
    let mut tw = to_wide(tag.0);
    let tlen = tw.len().saturating_sub(1);
    DrawTextW(hdc, &mut tw[..tlen], &mut tag_rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    let tag_w = tag_rc.right - tag_rc.left;
    if let Some(of) = old_f {
        SelectObject(hdc, of);
    }

    draw_text(
        hdc,
        tag.0,
        RECT { left: rc.left, top: rc.top, right: rc.left + tag_w + 2, bottom: rc.bottom },
        font,
        tag.1,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_text(
        hdc,
        msg.0,
        RECT { left: rc.left + tag_w + sc(8, dpi), top: rc.top, right: rc.right, bottom: rc.bottom },
        font,
        msg.1,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
}

unsafe fn draw_hline(hdc: HDC, x0: i32, x1: i32, y: i32, color: COLORREF) {
    let pen = CreatePen(PS_SOLID, 1, color);
    let old_p = SelectObject(hdc, pen);
    let _ = MoveToEx(hdc, x0, y, None);
    let _ = LineTo(hdc, x1, y);
    SelectObject(hdc, old_p);
    let _ = DeleteObject(pen);
}

unsafe fn paint_panel(hwnd: HWND, ui: &PanelUi) {
    let mut ps = PAINTSTRUCT::default();
    let screen_dc = BeginPaint(hwnd, &mut ps);
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let cw = (client.right - client.left).max(1);
    let ch = (client.bottom - client.top).max(1);

    // Double-buffered offscreen paint for zero flicker
    let hdc = CreateCompatibleDC(screen_dc);
    let bmp = CreateCompatibleBitmap(screen_dc, cw, ch);
    let old_bmp = SelectObject(hdc, bmp);

    let dpi = ui.dpi;
    let snap = ui.snap.lock().unwrap().clone();
    let hovered = ui.hovered.load(Ordering::Relaxed);
    let pressed = ui.pressed.load(Ordering::Relaxed);
    let copied = ui.copied_flash.load(Ordering::Relaxed);

    // 1. Pitch-black terminal canvas + hairline divider under titlebar
    let bg_br = CreateSolidBrush(TERM_BG);
    FillRect(hdc, &client, bg_br);
    let _ = DeleteObject(bg_br);
    draw_hline(hdc, 0, cw, 0, TERM_BORDER);

    // 2. Left terminal lines (command, status, VDD, clickable URL, hero dashed PIN)
    let cmd_line = format!("$ desklink --listen :{WEB_HTTP_PORT} --webrtc :{WEBRTC_UDP_PORT}");
    draw_text(
        hdc,
        &cmd_line,
        mk_rect(LEFT_X, 20, LEFT_TEXT_W, 20, dpi),
        ui.fonts.mono,
        TERM_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    let (st_tag, st_col, st_msg) = format_terminal_status(
        snap.connected,
        snap.is_public_net,
        snap.driver_ready,
        &snap.status,
    );
    draw_tag_line(
        hdc,
        mk_rect(LEFT_X, 44, LEFT_TEXT_W, 20, dpi),
        dpi,
        ui.fonts.mono,
        (st_tag, st_col),
        (&st_msg, TERM_TEXT),
    );

    draw_tag_line(
        hdc,
        mk_rect(LEFT_X, 68, LEFT_TEXT_W, 20, dpi),
        dpi,
        ui.fonts.mono,
        ("[VDD]", if snap.driver_ready { TERM_GREEN } else { WARN_TEXT }),
        (&snap.driver_text, TERM_SUB),
    );

    draw_text(
        hdc,
        "URL",
        mk_rect(LEFT_X, 99, 32, 22, dpi),
        ui.fonts.mono,
        TERM_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    let (url_txt, url_col) = if copied {
        ("copied!", TERM_COPIED)
    } else if hovered == ID_COPY_URL || pressed == ID_COPY_URL {
        (snap.web_url.as_str(), TERM_CYAN_HOVER)
    } else {
        (snap.web_url.as_str(), TERM_CYAN)
    };
    draw_text(
        hdc,
        url_txt,
        mk_rect(LEFT_X + 36, 99, LEFT_TEXT_W - 36, 22, dpi),
        ui.fonts.mono,
        url_col,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    draw_text(
        hdc,
        "PIN",
        mk_rect(LEFT_X, 138, 32, 22, dpi),
        ui.fonts.mono,
        TERM_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    let prev_extra = SetTextCharacterExtra(hdc, sc(4, dpi));
    draw_text(
        hdc,
        &dashed_pin(&snap.pin),
        mk_rect(LEFT_X + 36, 131, LEFT_TEXT_W - 36, 36, dpi),
        ui.fonts.pin,
        TEXT_WHITE,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    SetTextCharacterExtra(hdc, prev_extra);

    // 3. Right QR plate (crisp white plate + 4-module quiet zone, flush right-aligned)
    if let Some(ref qr) = snap.qr {
        let cell = sc(4, dpi).max(2);
        let pad = cell * 4; // Full 4-module ISO/IEC 18004 quiet zone
        let total = (qr.size as i32) * cell + pad * 2;
        let ox = sc(PANEL_CLIENT_W - LEFT_X, dpi) - total;
        let oy = (sc(FOOTER_Y, dpi) - total) / 2;
        let plate_rc = RECT {
            left: ox,
            top: oy,
            right: ox + total,
            bottom: oy + total,
        };
        fill_round_rect(hdc, plate_rc, sc(12, dpi), TEXT_WHITE, TEXT_WHITE);
        let dark = CreateSolidBrush(TERM_BG);
        for y in 0..qr.size {
            for x in 0..qr.size {
                if qr.get(x, y) {
                    let r = RECT {
                        left: ox + pad + (x as i32) * cell,
                        top: oy + pad + (y as i32) * cell,
                        right: ox + pad + (x as i32 + 1) * cell,
                        bottom: oy + pad + (y as i32 + 1) * cell,
                    };
                    FillRect(hdc, &r, dark);
                }
            }
        }
        let _ = DeleteObject(dark);
    }

    // 4. Footer command strip (#0A0E14 + 1px #17202E top border)
    let footer_top = sc(FOOTER_Y, dpi);
    let footer_rc = RECT { left: 0, top: footer_top, right: cw, bottom: ch };
    let foot_br = CreateSolidBrush(TERM_FOOTER);
    FillRect(hdc, &footer_rc, foot_br);
    let _ = DeleteObject(foot_br);
    draw_hline(hdc, 0, cw, footer_top, TERM_BORDER);

    // Left: autostart toggle pill
    let track_rc = mk_rect(LEFT_X, 202, 32, 18, dpi);
    let track_bg = if snap.autostart {
        if hovered == ID_AUTOSTART { TERM_TOGGLE_ON_H } else { TERM_TOGGLE_ON }
    } else if hovered == ID_AUTOSTART {
        TERM_TOGGLE_OFF_H
    } else {
        TERM_TOGGLE_OFF
    };
    fill_round_rect(hdc, track_rc, sc(18, dpi), track_bg, track_bg);
    let knob_r = sc(6, dpi).max(4);
    let knob_cx = if snap.autostart { sc(LEFT_X + 23, dpi) } else { sc(LEFT_X + 9, dpi) };
    draw_dot(hdc, knob_cx, sc(211, dpi), knob_r, TEXT_WHITE);
    draw_text(
        hdc,
        "autostart",
        mk_rect(LEFT_X + 40, 199, 92, 24, dpi),
        ui.fonts.mono,
        if hovered == ID_AUTOSTART { TERM_TEXT } else { TERM_SUB },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    // Right: flat terminal buttons (setup / rekey / tray / exit)
    let btn_r = sc(8, dpi);
    let (s_bg, s_bd, s_fg) = if pressed == ID_INSTALL_DRIVER {
        (TERM_SETUP_PRESS, TERM_SETUP_BD, TEXT_WHITE)
    } else if hovered == ID_INSTALL_DRIVER {
        (TERM_SETUP_HOVER, rgb(52, 211, 153), rgb(167, 243, 208))
    } else {
        (TERM_SETUP_BG, TERM_SETUP_BD, TERM_SETUP_FG)
    };
    draw_modern_button(
        hdc,
        mk_rect(286, 197, 64, 28, dpi),
        "setup",
        ui.fonts.mono,
        btn_r,
        ButtonColors { fill: s_bg, border: s_bd, fg: s_fg },
    );

    let sec_colors = |id: usize| -> ButtonColors {
        if pressed == id {
            ButtonColors { fill: TERM_BTN_PRESS, border: TERM_MUTED, fg: TEXT_WHITE }
        } else if hovered == id {
            ButtonColors { fill: TERM_BTN_HOVER, border: rgb(71, 85, 105), fg: TEXT_WHITE }
        } else {
            ButtonColors { fill: TERM_BTN_BG, border: TERM_BTN_BD, fg: TERM_BTN_FG }
        }
    };
    draw_modern_button(hdc, mk_rect(358, 197, 62, 28, dpi), "rekey", ui.fonts.mono, btn_r, sec_colors(ID_NEW_PIN));
    draw_modern_button(hdc, mk_rect(428, 197, 54, 28, dpi), "tray", ui.fonts.mono, btn_r, sec_colors(ID_HIDE_TRAY));

    let ex_colors = if pressed == ID_EXIT {
        ButtonColors { fill: DANGER_HOVER, border: DANGER_HOVER, fg: TEXT_WHITE }
    } else if hovered == ID_EXIT {
        ButtonColors { fill: DANGER_BG, border: DANGER_HOVER, fg: DANGER_TEXT }
    } else {
        ButtonColors { fill: TERM_FOOTER, border: TERM_BTN_BD, fg: TERM_SUB }
    };
    draw_modern_button(hdc, mk_rect(490, 197, 54, 28, dpi), "exit", ui.fonts.mono, btn_r, ex_colors);

    let _ = BitBlt(screen_dc, 0, 0, cw, ch, hdc, 0, 0, SRCCOPY);
    SelectObject(hdc, old_bmp);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(hdc);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn refresh_ui(hwnd: HWND) {
    let Some(state) = GLOBAL_STATE.get() else { return };
    let status = state.status.lock().unwrap().clone();
    let connected = state.connected.load(Ordering::Relaxed);
    let pin = state.pin.lock().unwrap().clone();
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

    let (driver_ready, driver_text) = match detect_vdd_backend() {
        VddBackendKind::ParsecVdd => (true, "parsec_vdd · hw_zero_copy".to_string()),
        VddBackendKind::MttVdd => (true, "mtt_vdd_foss · hw_zero_copy".to_string()),
        VddBackendKind::None if find_secondary_display().is_some() => {
            (true, "existing_display · hw_zero_copy".to_string())
        }
        VddBackendKind::None => (false, "missing · click setup".to_string()),
    };

    if let Some(ui) = PANEL_UI.get() {
        let mut s = ui.snap.lock().unwrap();
        s.status = status;
        s.connected = connected;
        s.driver_ready = driver_ready;
        s.driver_text = driver_text;
        s.qr = encode_qr_v3_l(&web_url);
        s.web_url = web_url;
        s.pin = pin;
        s.is_public_net = is_active_network_public();
        s.autostart = is_autostart_enabled(HOST_AUTOSTART_NAME);
        drop(s);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

unsafe fn run_driver_install_flow(hwnd: HWND) {
    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };

    if let Some(state) = GLOBAL_STATE.get() {
        state.set_status("Running automatic setup...");
    }
    refresh_ui(hwnd);

    match launch_elevated_setup_and_wait(hwnd, &exe_path) {
        Ok(()) => {
            let vdd_ok = is_vdd_available() || find_secondary_display().is_some();
            if let Some(state) = GLOBAL_STATE.get() {
                if vdd_ok {
                    state.set_status("Waiting for connection (Native or Web)...");
                } else {
                    state.set_status("Firewall ready — connect internet & click setup for driver");
                }
            }
            refresh_ui(hwnd);
            let still_public = is_active_network_public();
            let net_line = if still_public {
                "• Network profile: Still Public (blocked by Windows policy — switch to Private in Settings → Network & internet)"
            } else {
                "• Network profile: Private LAN (auto-configured)"
            };
            let vdd_line = if vdd_ok {
                "• Virtual display driver: Ready (high-Hz presets configured)"
            } else {
                "• Virtual display driver: Not installed (check internet and click setup again, or install Parsec VDD / Virtual-Display-Driver manually)"
            };
            let header = if vdd_ok && !still_public {
                "DeskLink PC Setup complete! Ready to connect."
            } else {
                "DeskLink PC Setup finished with notes:"
            };
            let msg = format!(
                "{header}\n\n{net_line}\n• Windows Firewall: Private LAN rules configured (ports 48720–48724)\n{vdd_line}"
            );
            let body = to_wide(&msg);
            let title = to_wide("DeskLink Host — PC Setup");
            MessageBoxW(hwnd, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION);
        }
        Err(e) => {
            if let Some(state) = GLOBAL_STATE.get() {
                state.set_status("Waiting for connection (Native or Web)...");
            }
            refresh_ui(hwnd);
            let body = to_wide(&format!("Setup did not complete:\n{e}"));
            let title = to_wide("DeskLink Host — Setup Error");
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
    add_item(ID_SHOW_PANEL, &format!("Open Panel / QR (PIN: {pin})"), MF_STRING);
    add_item(ID_NEW_PIN, "Generate New PIN && Unpair All", MF_STRING);
    add_item(ID_INSTALL_DRIVER, "Firewall && Driver Setup...", MF_STRING);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_SIDE_AUTO,
        "Display Side: Auto (Windows)",
        MF_STRING | if side == MonitorSide::Auto { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_SIDE_LEFT,
        "Display Side: Left of Primary",
        MF_STRING | if side == MonitorSide::Left { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_SIDE_RIGHT,
        "Display Side: Right of Primary",
        MF_STRING | if side == MonitorSide::Right { MF_CHECKED } else { Default::default() },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_FPS_AUTO,
        "Max Refresh Rate: Auto (≤120 Hz)",
        MF_STRING | if fps == 0 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_FPS_60,
        "Max Refresh Rate: 60 Hz",
        MF_STRING | if fps == 60 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_FPS_120,
        "Max Refresh Rate: 120 Hz",
        MF_STRING | if fps == 120 { MF_CHECKED } else { Default::default() },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_BITRATE_10,
        "Quality: Wi-Fi Light (10 Mbps)",
        MF_STRING | if mbps == 10 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_BITRATE_20,
        "Quality: Sharp LAN (20 Mbps)",
        MF_STRING | if mbps == 20 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_BITRATE_30,
        "Quality: Ultra Clarity (30 Mbps)",
        MF_STRING | if mbps == 30 { MF_CHECKED } else { Default::default() },
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);

    add_item(
        ID_AUTOSTART,
        "Start with Windows",
        MF_STRING | if autostart { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_DISCONNECT,
        "Disconnect Current Session",
        MF_STRING | if connected { Default::default() } else { MF_GRAYED },
    );
    add_item(ID_EXIT, "Quit DeskLink Host", MF_STRING);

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
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if let Some(ui) = PANEL_UI.get() {
                paint_panel(hwnd, ui);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(ui) = PANEL_UI.get() {
                if !ui.tracking_leave.swap(true, Ordering::Relaxed) {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let id = hit_test(ui.dpi, x, y);
                if ui.hovered.swap(id, Ordering::Relaxed) != id {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(ui) = PANEL_UI.get() {
                ui.tracking_leave.store(false, Ordering::Relaxed);
                let prev_h = ui.hovered.swap(0, Ordering::Relaxed);
                let prev_p = ui.pressed.swap(0, Ordering::Relaxed);
                if prev_h != 0 || prev_p != 0 {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) == 1 {
                if let Some(ui) = PANEL_UI.get() {
                    let cursor_id = if ui.hovered.load(Ordering::Relaxed) != 0 {
                        IDC_HAND
                    } else {
                        IDC_ARROW
                    };
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            if let Some(ui) = PANEL_UI.get() {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let id = hit_test(ui.dpi, x, y);
                if id != 0 {
                    ui.pressed.store(id, Ordering::Relaxed);
                    SetCapture(hwnd);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(ui) = PANEL_UI.get() {
                let was_pressed = ui.pressed.swap(0, Ordering::Relaxed);
                let _ = ReleaseCapture();
                if was_pressed != 0 {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let now_over = hit_test(ui.dpi, x, y);
                    let _ = InvalidateRect(hwnd, None, false);
                    if now_over == was_pressed {
                        let _ = PostMessageW(hwnd, WM_COMMAND, WPARAM(was_pressed), LPARAM(0));
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_COPY_FLASH {
                let _ = KillTimer(hwnd, TIMER_COPY_FLASH);
                if let Some(ui) = PANEL_UI.get() {
                    ui.copied_flash.store(false, Ordering::Relaxed);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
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
                    "No virtual display driver found on this PC.\n\nClick Yes to run automatic setup (installs Parsec VDD v0.45, switches active LAN to Private, and configures Firewall ports 48720–48724).",
                );
                let title = to_wide("DeskLink Host — First-Time Setup");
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
                    ID_COPY_URL => {
                        if let Some(ui) = PANEL_UI.get() {
                            let url = ui.snap.lock().unwrap().web_url.clone();
                            if copy_text_to_clipboard(hwnd, &url) {
                                ui.copied_flash.store(true, Ordering::Relaxed);
                                let _ = SetTimer(hwnd, TIMER_COPY_FLASH, 1600, None);
                                let _ = InvalidateRect(hwnd, None, false);
                            }
                        }
                    }
                    ID_INSTALL_DRIVER => {
                        run_driver_install_flow(hwnd);
                    }
                    ID_NEW_PIN => {
                        let pin = state.regenerate_pin_and_unpair();
                        refresh_ui(hwnd);
                        let body = to_wide(&format!(
                            "All previously paired keys have been cleared.\nNew PC pairing PIN:\n\n    {pin}"
                        ));
                        let title = to_wide("DeskLink Host — New PIN");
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
                    ID_BITRATE_10 => {
                        state.bitrate_mbps.store(10, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_BITRATE_20 => {
                        state.bitrate_mbps.store(20, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_BITRATE_30 => {
                        state.bitrate_mbps.store(30, Ordering::Relaxed);
                        state.save_config();
                        state.reconfigure_now.store(true, Ordering::Relaxed);
                    }
                    ID_AUTOSTART => {
                        let next = !is_autostart_enabled(HOST_AUTOSTART_NAME);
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
            let _ = KillTimer(hwnd, TIMER_COPY_FLASH);
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if let Some(ui) = PANEL_UI.get() {
                ui.fonts.destroy();
                if let Some(ic) = ui.custom_icon {
                    let _ = DestroyIcon(ic);
                }
            }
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
        let custom_icon = create_desklink_icon();
        let icon = custom_icon.unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: CreateSolidBrush(TERM_BG),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(to_wide("desklink-host.exe").as_ptr()),
            style,
            240,
            160,
            PANEL_CLIENT_W + 16,
            PANEL_CLIENT_H + 40,
            None,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW for host panel failed");

        apply_dark_window_chrome_colors(hwnd, TERM_BG, TERM_MUTED, TERM_BORDER, false);
        set_window_icon(hwnd, icon);

        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut client_rc = RECT {
            left: 0,
            top: 0,
            right: sc(PANEL_CLIENT_W, dpi),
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

        let fonts = PanelFonts::new(dpi);
        let _ = PANEL_UI.set(PanelUi {
            dpi,
            fonts,
            custom_icon,
            snap: Mutex::new(UiSnapshot {
                status: String::new(),
                connected: false,
                driver_ready: false,
                driver_text: String::new(),
                web_url: String::new(),
                pin: String::new(),
                is_public_net: false,
                autostart: false,
                qr: None,
            }),
            hovered: AtomicUsize::new(0),
            pressed: AtomicUsize::new(0),
            copied_flash: AtomicBool::new(false),
            tracking_leave: AtomicBool::new(false),
        });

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

    #[test]
    fn terminal_lines_fit_without_clipping_at_96_to_192_dpi() {
        let lines = [
            format!("$ desklink --listen :{WEB_HTTP_PORT} --webrtc :{WEBRTC_UDP_PORT}"),
            format!("[WARN] {PUBLIC_NET_WARN}"),
            "[VDD] parsec_vdd · hw_zero_copy".to_string(),
            "URL http://255.255.255.255:48723".to_string(),
        ];
        unsafe {
            let hdc = CreateCompatibleDC(None);
            assert!(!hdc.is_invalid(), "CreateCompatibleDC failed");
            for dpi in [96u32, 120, 144, 168, 192] {
                let font = create_font("Consolas", 13, 400, dpi)
                    .expect("CreateFontW(Consolas) failed");
                let old = SelectObject(hdc, font);
                let col_w = sc(LEFT_TEXT_W, dpi);
                let line_h = sc(20, dpi);

                for line in &lines {
                    let mut rc = RECT::default();
                    let mut wide = to_wide(line);
                    let len = wide.len() - 1;
                    let h = DrawTextW(
                        hdc,
                        &mut wide[..len],
                        &mut rc,
                        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    let w = rc.right - rc.left;
                    assert!(h > 0 && h <= line_h, "dpi={dpi}: height {h} exceeds {line_h} for '{line}'");
                    assert!(
                        w <= col_w - sc(8, dpi),
                        "dpi={dpi}: width {w} exceeds column {col_w} for '{line}'"
                    );
                }
                SelectObject(hdc, old);
                let _ = DeleteObject(font);
            }
            let _ = DeleteDC(hdc);
        }
    }

    #[test]
    fn hit_test_matches_terminal_actions_and_formatters() {
        assert_eq!(dashed_pin("680626"), "680-626");
        assert_eq!(dashed_pin("1234"), "1234");
        assert_eq!(
            format_terminal_status(
                true,
                false,
                true,
                "Streaming to Web Viewer: 1920×1080 @ 120Hz (NVENC)"
            )
            .2,
            "Live · 1920×1080 @ 120Hz"
        );
        assert_eq!(format_terminal_status(false, true, true, "Waiting...").0, "[WARN]");
        assert_eq!(
            format_terminal_status(false, false, true, "Waiting for connection (Native or Web)...")
                .2,
            "Ready for connection"
        );
        assert_eq!(hit_test(96, 120, 108), ID_COPY_URL);
        assert_eq!(hit_test(96, 60, 211), ID_AUTOSTART);
        assert_eq!(hit_test(96, 310, 210), ID_INSTALL_DRIVER);
        assert_eq!(hit_test(96, 390, 210), ID_NEW_PIN);
        assert_eq!(hit_test(96, 455, 210), ID_HIDE_TRAY);
        assert_eq!(hit_test(96, 515, 210), ID_EXIT);
        assert_eq!(hit_test(96, 5, 5), 0);
    }
}
