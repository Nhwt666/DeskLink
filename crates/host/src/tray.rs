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
use desklink_common::ui_theme::{
    ACCENT, ACCENT_HOVER, ACCENT_LINK, ACCENT_PRESS, BG_BASE, BG_BTN, BG_BTN_HOVER, BG_BTN_PRESS,
    BG_CARD, BORDER_SUBTLE, ButtonColors, DANGER_BG, DANGER_HOVER, DANGER_TEXT, INFO_BG,
    INFO_BORDER, INFO_TEXT, OK_BG, OK_BORDER, OK_DOT, OK_TEXT, TEXT_MUTED, TEXT_PRIMARY,
    TEXT_SECONDARY, TEXT_WHITE, WARN_BG, WARN_BORDER, WARN_TEXT, apply_dark_window_chrome,
    create_desklink_icon, create_font, draw_modern_button, fill_round_rect, rgb, scale_px as sc,
    set_window_icon, to_wide,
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
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, HDC, HFONT,
    InvalidateRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, SRCCOPY, SelectObject, SetBkMode,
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
const ID_BITRATE_6: usize = 1030;
const ID_BITRATE_10: usize = 1031;
const ID_BITRATE_18: usize = 1032;
const ID_AUTOSTART: usize = 1040;
const ID_DISCONNECT: usize = 1050;
const ID_EXIT: usize = 1099;

const PANEL_CLIENT_W: i32 = 660;
const PANEL_CLIENT_H: i32 = 368;
const NET_WARN_BOX_W: i32 = 392;
const NET_WARN_BOX_H: i32 = 36;
const PUBLIC_NET_WARN: &str =
    "⚠ Network is Public — switch to Private\nin Windows Settings to allow LAN connections";

#[derive(Clone)]
struct UiSnapshot {
    status: String,
    connected: bool,
    driver_ready: bool,
    driver_text: String,
    web_url: String,
    pin: String,
    paired_count: usize,
    is_public_net: bool,
    autostart: bool,
    qr: Option<QrMatrix>,
}

struct PanelFonts {
    title: Option<HFONT>,
    badge: Option<HFONT>,
    micro: Option<HFONT>,
    url: Option<HFONT>,
    pin: Option<HFONT>,
    body: Option<HFONT>,
    body_semi: Option<HFONT>,
    small: Option<HFONT>,
}

impl PanelFonts {
    unsafe fn new(dpi: u32) -> Self {
        Self {
            title: create_font("Segoe UI", 19, 700, dpi),
            badge: create_font("Segoe UI", 11, 600, dpi),
            micro: create_font("Segoe UI", 10, 600, dpi),
            url: create_font("Segoe UI", 15, 600, dpi),
            pin: create_font("Consolas", 21, 700, dpi),
            body: create_font("Segoe UI", 12, 400, dpi),
            body_semi: create_font("Segoe UI", 12, 600, dpi),
            small: create_font("Segoe UI", 11, 400, dpi),
        }
    }

    unsafe fn destroy(&self) {
        for f in [
            self.title,
            self.badge,
            self.micro,
            self.url,
            self.pin,
            self.body,
            self.body_semi,
            self.small,
        ]
        .into_iter()
        .flatten()
        {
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
        (ID_COPY_URL, mk_rect(356, 68, 84, 24, dpi)),
        (ID_COPY_URL, mk_rect(34, 88, 320, 26, dpi)),
        (ID_AUTOSTART, mk_rect(20, 284, 340, 24, dpi)),
        (ID_INSTALL_DRIVER, mk_rect(20, 318, 158, 36, dpi)),
        (ID_NEW_PIN, mk_rect(188, 318, 126, 36, dpi)),
        (ID_HIDE_TRAY, mk_rect(324, 318, 128, 36, dpi)),
    ]
}

fn hit_test(dpi: u32, x: i32, y: i32) -> usize {
    for (id, rc) in hit_targets(dpi) {
        if pt_in_rect(rc, x, y) {
            return id;
        }
    }
    if pt_in_rect(mk_rect(558, 318, 82, 36, dpi), x, y) {
        return ID_EXIT;
    }
    0
}

fn spaced_pin(pin: &str) -> String {
    let mut out = String::with_capacity(pin.len() * 2);
    for (i, ch) in pin.chars().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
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

    // 1. Base background
    let bg_br = CreateSolidBrush(BG_BASE);
    FillRect(hdc, &client, bg_br);
    let _ = DeleteObject(bg_br);

    // 2. Top Header: Brand + version badge + live Status Pill
    draw_text(
        hdc,
        "DeskLink",
        mk_rect(20, 15, 90, 28, dpi),
        ui.fonts.title,
        TEXT_PRIMARY,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    fill_round_rect(hdc, mk_rect(104, 20, 30, 20, dpi), sc(10, dpi), BG_BTN, BORDER_SUBTLE);
    draw_text(
        hdc,
        "v2",
        mk_rect(104, 20, 30, 20, dpi),
        ui.fonts.badge,
        TEXT_SECONDARY,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    let (pill_bg, pill_border, pill_dot, pill_fg) = if snap.connected {
        (OK_BG, OK_BORDER, OK_DOT, OK_TEXT)
    } else if snap.driver_ready {
        (INFO_BG, INFO_BORDER, ACCENT_LINK, INFO_TEXT)
    } else {
        (WARN_BG, WARN_BORDER, WARN_TEXT, WARN_TEXT)
    };
    let pill_rc = mk_rect(152, 16, 488, 28, dpi);
    fill_round_rect(hdc, pill_rc, sc(14, dpi), pill_bg, pill_border);
    draw_dot(hdc, sc(166, dpi), sc(30, dpi), sc(4, dpi).max(3), pill_dot);
    draw_text(
        hdc,
        &snap.status,
        mk_rect(178, 16, 452, 28, dpi),
        ui.fonts.body_semi,
        pill_fg,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    // 3. Left Card 1 — Web URL + Copy Pill + Hero 6-Digit PIN
    fill_round_rect(hdc, mk_rect(20, 58, 432, 118, dpi), sc(12, dpi), BG_CARD, BORDER_SUBTLE);
    draw_text(
        hdc,
        "WEB VIEWER · NO APP REQUIRED",
        mk_rect(34, 70, 310, 16, dpi),
        ui.fonts.micro,
        TEXT_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    let copy_rc = mk_rect(356, 68, 84, 24, dpi);
    let (cp_bg, cp_bd, cp_fg, cp_lbl) = if copied {
        (OK_BG, OK_BORDER, OK_TEXT, "✓ Copied")
    } else if pressed == ID_COPY_URL {
        (BG_BTN_PRESS, ACCENT, TEXT_PRIMARY, "Copy")
    } else if hovered == ID_COPY_URL {
        (BG_BTN_HOVER, ACCENT, TEXT_PRIMARY, "Copy")
    } else {
        (BG_BTN, BORDER_SUBTLE, TEXT_SECONDARY, "Copy")
    };
    draw_modern_button(
        hdc,
        copy_rc,
        cp_lbl,
        ui.fonts.badge,
        sc(6, dpi),
        ButtonColors { fill: cp_bg, border: cp_bd, fg: cp_fg },
    );

    draw_text(
        hdc,
        &snap.web_url,
        mk_rect(34, 88, 316, 26, dpi),
        ui.fonts.url,
        if hovered == ID_COPY_URL { TEXT_PRIMARY } else { ACCENT_LINK },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    // Subtle divider inside Card 1
    let div_pen = CreatePen(PS_SOLID, 1, BORDER_SUBTLE);
    let old_p = SelectObject(hdc, div_pen);
    let _ = MoveToEx(hdc, sc(34, dpi), sc(121, dpi), None);
    let _ = LineTo(hdc, sc(438, dpi), sc(121, dpi));
    SelectObject(hdc, old_p);
    let _ = DeleteObject(div_pen);

    draw_text(
        hdc,
        "PAIRING PIN",
        mk_rect(34, 128, 160, 14, dpi),
        ui.fonts.micro,
        TEXT_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_text(
        hdc,
        &spaced_pin(&snap.pin),
        mk_rect(34, 142, 180, 28, dpi),
        ui.fonts.pin,
        TEXT_PRIMARY,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    let paired_meta = if snap.paired_count > 0 {
        format!(
            "{} paired device{}",
            snap.paired_count,
            if snap.paired_count == 1 { "" } else { "s" }
        )
    } else {
        "Enter in Web or Viewer".to_string()
    };
    draw_text(
        hdc,
        &paired_meta,
        mk_rect(218, 144, 220, 24, dpi),
        ui.fonts.small,
        TEXT_SECONDARY,
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    // 4. Left Card 2 — Virtual Driver + Network Profile Banner
    fill_round_rect(hdc, mk_rect(20, 186, 432, 88, dpi), sc(12, dpi), BG_CARD, BORDER_SUBTLE);
    let drv_dot = if snap.driver_ready { OK_DOT } else { WARN_TEXT };
    draw_dot(hdc, sc(38, dpi), sc(207, dpi), sc(4, dpi).max(3), drv_dot);
    draw_text(
        hdc,
        "Virtual Display:",
        mk_rect(50, 196, 92, 22, dpi),
        ui.fonts.body,
        TEXT_SECONDARY,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_text(
        hdc,
        &snap.driver_text,
        mk_rect(142, 196, 298, 22, dpi),
        ui.fonts.body_semi,
        TEXT_PRIMARY,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    let net_box = mk_rect(32, 224, 408, 40, dpi);
    if snap.is_public_net {
        fill_round_rect(hdc, net_box, sc(8, dpi), WARN_BG, WARN_BORDER);
        draw_text(
            hdc,
            PUBLIC_NET_WARN,
            mk_rect(40, 226, NET_WARN_BOX_W, NET_WARN_BOX_H, dpi),
            ui.fonts.small,
            WARN_TEXT,
            DT_LEFT | DT_WORDBREAK,
        );
    } else {
        fill_round_rect(hdc, net_box, sc(8, dpi), OK_BG, OK_BORDER);
        draw_dot(hdc, sc(46, dpi), sc(244, dpi), sc(4, dpi).max(3), OK_DOT);
        draw_text(
            hdc,
            "Windows Network: Private · Ready for LAN",
            mk_rect(58, 224, 372, 40, dpi),
            ui.fonts.body_semi,
            OK_TEXT,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }

    // 5. Right Card — Crisp White QR Plate + Caption
    fill_round_rect(hdc, mk_rect(466, 58, 174, 216, dpi), sc(12, dpi), BG_CARD, BORDER_SUBTLE);
    if let Some(ref qr) = snap.qr {
        let cell = sc(4, dpi).max(2);
        let pad = cell * 4; // Full 4-module ISO/IEC 18004 quiet zone
        let total = (qr.size as i32) * cell + pad * 2;
        let card_l = sc(466, dpi);
        let card_w = sc(174, dpi);
        let ox = card_l + (card_w - total) / 2;
        let oy = sc(71, dpi);
        let plate_rc = RECT {
            left: ox,
            top: oy,
            right: ox + total,
            bottom: oy + total,
        };
        fill_round_rect(hdc, plate_rc, sc(10, dpi), TEXT_WHITE, TEXT_WHITE);
        let black = CreateSolidBrush(rgb(13, 17, 23));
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
        let _ = DeleteObject(black);
    }
    draw_text(
        hdc,
        "Scan QR for Web",
        mk_rect(472, 228, 162, 20, dpi),
        ui.fonts.body_semi,
        TEXT_PRIMARY,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    draw_text(
        hdc,
        "Chrome · Edge · Firefox",
        mk_rect(472, 248, 162, 18, dpi),
        ui.fonts.small,
        TEXT_MUTED,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    // 6. Modern Pill Toggle Switch for Opt-in Autostart
    let track_rc = mk_rect(20, 286, 36, 20, dpi);
    let track_bg = if snap.autostart {
        if hovered == ID_AUTOSTART { ACCENT_HOVER } else { ACCENT }
    } else if hovered == ID_AUTOSTART {
        rgb(64, 80, 108)
    } else {
        rgb(51, 65, 85)
    };
    fill_round_rect(hdc, track_rc, sc(20, dpi), track_bg, track_bg);
    let knob_r = sc(7, dpi).max(4);
    let knob_cx = if snap.autostart { sc(46, dpi) } else { sc(30, dpi) };
    let knob_cy = sc(296, dpi);
    draw_dot(hdc, knob_cx, knob_cy, knob_r, TEXT_WHITE);
    draw_text(
        hdc,
        "Start minimized with Windows (optional)",
        mk_rect(66, 284, 380, 24, dpi),
        ui.fonts.body,
        if hovered == ID_AUTOSTART { TEXT_PRIMARY } else { TEXT_SECONDARY },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    // 7. Sleek Action Buttons Row
    let (p_bg, p_bd) = if pressed == ID_INSTALL_DRIVER {
        (ACCENT_PRESS, ACCENT_PRESS)
    } else if hovered == ID_INSTALL_DRIVER {
        (ACCENT_HOVER, ACCENT_HOVER)
    } else {
        (ACCENT, ACCENT)
    };
    draw_modern_button(
        hdc,
        mk_rect(20, 318, 158, 36, dpi),
        "Firewall & Driver",
        ui.fonts.body_semi,
        sc(8, dpi),
        ButtonColors { fill: p_bg, border: p_bd, fg: TEXT_WHITE },
    );

    let sec_style = |id: usize| -> (COLORREF, COLORREF) {
        if pressed == id {
            (BG_BTN_PRESS, ACCENT)
        } else if hovered == id {
            (BG_BTN_HOVER, rgb(66, 86, 122))
        } else {
            (BG_BTN, BORDER_SUBTLE)
        }
    };
    let (b1_bg, b1_bd) = sec_style(ID_NEW_PIN);
    draw_modern_button(
        hdc,
        mk_rect(188, 318, 126, 36, dpi),
        "New PIN",
        ui.fonts.body_semi,
        sc(8, dpi),
        ButtonColors { fill: b1_bg, border: b1_bd, fg: TEXT_PRIMARY },
    );

    let (b2_bg, b2_bd) = sec_style(ID_HIDE_TRAY);
    draw_modern_button(
        hdc,
        mk_rect(324, 318, 128, 36, dpi),
        "Minimize",
        ui.fonts.body_semi,
        sc(8, dpi),
        ButtonColors { fill: b2_bg, border: b2_bd, fg: TEXT_PRIMARY },
    );

    let (ex_bg, ex_bd, ex_fg) = if pressed == ID_EXIT {
        (DANGER_HOVER, DANGER_HOVER, TEXT_WHITE)
    } else if hovered == ID_EXIT {
        (DANGER_BG, DANGER_HOVER, DANGER_TEXT)
    } else {
        (BG_CARD, BORDER_SUBTLE, TEXT_SECONDARY)
    };
    draw_modern_button(
        hdc,
        mk_rect(558, 318, 82, 36, dpi),
        "Quit",
        ui.fonts.body_semi,
        sc(8, dpi),
        ButtonColors { fill: ex_bg, border: ex_bd, fg: ex_fg },
    );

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

    let (driver_ready, driver_text) = match detect_vdd_backend() {
        VddBackendKind::ParsecVdd => (true, "Parsec VDD (WHQL · Ready)".to_string()),
        VddBackendKind::MttVdd => (true, "MTT Virtual-Display-Driver (FOSS)".to_string()),
        VddBackendKind::None if find_secondary_display().is_some() => {
            (true, "Existing Display / HDMI Dummy Plug".to_string())
        }
        VddBackendKind::None => (false, "Not installed (MTT VDD / Parsec VDD)".to_string()),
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
        s.paired_count = paired_count;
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

    match launch_elevated_setup_and_wait(hwnd, &exe_path) {
        Ok(()) => {
            if let Some(state) = GLOBAL_STATE.get() {
                if is_vdd_available() || find_secondary_display().is_some() {
                    state.set_status("Waiting for connection (Native or Web)...");
                } else {
                    state.set_status("Firewall ready — install Virtual-Display-Driver or Parsec VDD");
                }
            }
            refresh_ui(hwnd);
            let public_warn = if is_active_network_public() {
                "\n\n⚠ WARNING: Your active Windows network profile is PUBLIC!\nWindows Firewall only allows LAN connections on PRIVATE networks.\nGo to Settings → Network & internet → Ethernet/Wi-Fi → select Private network."
            } else {
                ""
            };
            let base = if is_vdd_available() {
                "Private LAN Firewall rules (Native + Web Viewer) and virtual display driver presets are configured!"
            } else {
                "Private LAN Firewall rules opened (ports 48720–48724).\n\nNo virtual display driver detected — install the open-source driver at:\nhttps://github.com/VirtualDrivers/Virtual-Display-Driver\nor connect an HDMI dummy plug."
            };
            let msg = format!("{base}{public_warn}");
            let body = to_wide(&msg);
            let title = to_wide("DeskLink Host — PC Setup");
            MessageBoxW(hwnd, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION);
        }
        Err(e) => {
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
        ID_BITRATE_6,
        "Quality: Wi-Fi Light (6 Mbps)",
        MF_STRING | if mbps == 6 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_BITRATE_10,
        "Quality: Balanced (10 Mbps)",
        MF_STRING | if mbps == 10 { MF_CHECKED } else { Default::default() },
    );
    add_item(
        ID_BITRATE_18,
        "Quality: High Clarity (18 Mbps)",
        MF_STRING | if mbps == 18 { MF_CHECKED } else { Default::default() },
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
                    "No virtual display driver found on this PC.\n\nClick Yes to open Private LAN Firewall ports and configure local driver presets (or view instructions to install Virtual-Display-Driver).",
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
            hbrBackground: CreateSolidBrush(BG_BASE),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(to_wide("DeskLink Host — Native & Web Display").as_ptr()),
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

        apply_dark_window_chrome(hwnd, false);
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
                paired_count: 0,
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
    use windows::Win32::Graphics::Gdi::DT_CALCRECT;

    #[test]
    fn public_network_warning_fits_without_clipping_at_96_125_150_dpi() {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            assert!(!hdc.is_invalid(), "CreateCompatibleDC failed");
            for dpi in [96u32, 120, 144, 168, 192] {
                let font = create_font("Segoe UI", 11, 400, dpi)
                    .expect("CreateFontW(Segoe UI) failed");
                let old = SelectObject(hdc, font);
                let box_w = sc(NET_WARN_BOX_W, dpi);
                let box_h = sc(NET_WARN_BOX_H, dpi);

                let mut rc = RECT { left: 0, top: 0, right: box_w, bottom: 0 };
                let mut wide = to_wide(PUBLIC_NET_WARN);
                let len = wide.len() - 1;
                let h = DrawTextW(hdc, &mut wide[..len], &mut rc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
                assert!(h > 0 && h <= box_h, "dpi={dpi}: measured height {h} exceeds box {box_h}");

                for line in PUBLIC_NET_WARN.lines() {
                    let mut lrc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                    let mut lw = to_wide(line);
                    let llen = lw.len() - 1;
                    DrawTextW(hdc, &mut lw[..llen], &mut lrc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
                    let line_w = lrc.right - lrc.left;
                    assert!(
                        line_w < box_w - sc(16, dpi),
                        "dpi={dpi}: line '{line}' width {line_w} too tight for box {box_w}"
                    );
                }
                SelectObject(hdc, old);
                let _ = DeleteObject(font);
            }
            let _ = DeleteDC(hdc);
        }
    }

    #[test]
    fn hit_test_matches_action_buttons_and_spaced_pin() {
        assert_eq!(spaced_pin("409210"), "4 0 9 2 1 0");
        assert_eq!(hit_test(96, 80, 335), ID_INSTALL_DRIVER);
        assert_eq!(hit_test(96, 240, 335), ID_NEW_PIN);
        assert_eq!(hit_test(96, 380, 335), ID_HIDE_TRAY);
        assert_eq!(hit_test(96, 600, 335), ID_EXIT);
        assert_eq!(hit_test(96, 390, 78), ID_COPY_URL);
        assert_eq!(hit_test(96, 40, 295), ID_AUTOSTART);
        assert_eq!(hit_test(96, 5, 5), 0);
    }
}
