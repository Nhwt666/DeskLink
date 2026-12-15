//! Shared modern 2027 Dark Fluent Win32 theme helpers (zero external UI crates).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, CreateFontW, CreatePen,
    CreateSolidBrush, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, HDC, HFONT, PS_SOLID, RoundRect, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, HICON, ICONINFO, ICON_BIG, ICON_SMALL, SendMessageW, WM_SETICON,
};
use windows::core::PCWSTR;

pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

#[derive(Clone, Copy)]
pub struct ButtonColors {
    pub fill: COLORREF,
    pub border: COLORREF,
    pub fg: COLORREF,
}

// Unified DeskLink 2027 Dark Obsidian + Electric Blue palette
pub const BG_BASE: COLORREF = rgb(13, 17, 23);         // #0D1117
pub const BG_CARD: COLORREF = rgb(22, 27, 38);         // #161B26
pub const BG_INPUT: COLORREF = rgb(16, 21, 30);        // #10151E
pub const BG_BTN: COLORREF = rgb(30, 39, 56);          // #1E2738
pub const BG_BTN_HOVER: COLORREF = rgb(41, 53, 76);    // #29354C
pub const BG_BTN_PRESS: COLORREF = rgb(22, 29, 43);    // #161D2B

pub const BORDER_SUBTLE: COLORREF = rgb(37, 48, 69);   // #253045

pub const ACCENT: COLORREF = rgb(59, 130, 246);        // #3B82F6
pub const ACCENT_HOVER: COLORREF = rgb(37, 99, 235);   // #2563EB
pub const ACCENT_PRESS: COLORREF = rgb(29, 78, 216);   // #1D4ED8
pub const ACCENT_LINK: COLORREF = rgb(96, 165, 250);   // #60A5FA

pub const TEXT_PRIMARY: COLORREF = rgb(241, 245, 249); // #F1F5F9
pub const TEXT_SECONDARY: COLORREF = rgb(148, 163, 184); // #94A3B8
pub const TEXT_MUTED: COLORREF = rgb(100, 116, 139);   // #64748B
pub const TEXT_WHITE: COLORREF = rgb(255, 255, 255);

pub const OK_DOT: COLORREF = rgb(34, 197, 94);         // #22C55E
pub const OK_BG: COLORREF = rgb(16, 40, 29);           // #10281D
pub const OK_BORDER: COLORREF = rgb(26, 77, 53);       // #1A4D35
pub const OK_TEXT: COLORREF = rgb(134, 239, 172);      // #86EFAC

pub const INFO_BG: COLORREF = rgb(19, 34, 56);         // #132238
pub const INFO_BORDER: COLORREF = rgb(34, 62, 102);    // #223E66
pub const INFO_TEXT: COLORREF = rgb(125, 211, 252);    // #7DD3FC

pub const WARN_BG: COLORREF = rgb(43, 29, 12);         // #2B1D0C
pub const WARN_BORDER: COLORREF = rgb(102, 67, 20);    // #664314
pub const WARN_TEXT: COLORREF = rgb(251, 191, 36);     // #FBBF24

pub const DANGER_BG: COLORREF = rgb(127, 29, 29);      // #7F1D1D
pub const DANGER_HOVER: COLORREF = rgb(153, 27, 27);   // #991B1B
pub const DANGER_TEXT: COLORREF = rgb(254, 202, 202);  // #FECACA

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn scale_px(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

/// Applies Windows 11 dark titlebar with custom caption, text, and border colors.
///
/// # Safety
/// `hwnd` must be a valid Win32 window handle belonging to the current process.
pub unsafe fn apply_dark_window_chrome_colors(
    hwnd: HWND,
    caption: COLORREF,
    text: COLORREF,
    border: COLORREF,
    rounded_popup: bool,
) {
    let dark: i32 = 1;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark as *const i32 as *const _,
        std::mem::size_of::<i32>() as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_COLOR,
        &caption as *const COLORREF as *const _,
        std::mem::size_of::<COLORREF>() as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_TEXT_COLOR,
        &text as *const COLORREF as *const _,
        std::mem::size_of::<COLORREF>() as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border as *const COLORREF as *const _,
        std::mem::size_of::<COLORREF>() as u32,
    );
    if rounded_popup {
        let pref = DWMWCP_ROUND.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Applies Windows 11 dark titlebar, obsidian caption color, subtle border, and rounded corners.
///
/// # Safety
/// `hwnd` must be a valid Win32 window handle belonging to the current process.
pub unsafe fn apply_dark_window_chrome(hwnd: HWND, rounded_popup: bool) {
    apply_dark_window_chrome_colors(hwnd, BG_BASE, TEXT_PRIMARY, BORDER_SUBTLE, rounded_popup);
}

/// Creates a ClearType-antialiased GDI font scaled for `dpi`. Caller owns the returned `HFONT`.
pub fn create_font(face: &str, px_96: i32, weight: i32, dpi: u32) -> Option<HFONT> {
    let w = to_wide(face);
    let f = unsafe {
        CreateFontW(
            -scale_px(px_96, dpi),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            5, // CLEARTYPE_QUALITY
            0,
            PCWSTR(w.as_ptr()),
        )
    };
    if f.is_invalid() { None } else { Some(f) }
}

/// Draws a filled rounded rectangle with a crisp 1px border.
///
/// # Safety
/// `hdc` must be a valid Win32 device context handle.
pub unsafe fn fill_round_rect(
    hdc: HDC,
    rc: RECT,
    radius: i32,
    fill: COLORREF,
    border: COLORREF,
) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    let _ = DeleteObject(brush);
    let _ = DeleteObject(pen);
}

/// Draws a sleek rounded flat button (for custom-painted Host buttons & owner-drawn Viewer buttons).
///
/// # Safety
/// `hdc` and any `Some(HFONT)` in `font` must be valid GDI handles.
pub unsafe fn draw_modern_button(
    hdc: HDC,
    rc: RECT,
    label: &str,
    font: Option<HFONT>,
    radius: i32,
    colors: ButtonColors,
) {
    fill_round_rect(hdc, rc, radius, colors.fill, colors.border);
    let old_f = font.map(|f| SelectObject(hdc, f));
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, colors.fg);
    let mut text_rc = rc;
    let mut wide = to_wide(label);
    let len = wide.len().saturating_sub(1);
    DrawTextW(
        hdc,
        &mut wide[..len],
        &mut text_rc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    if let Some(of) = old_f {
        SelectObject(hdc, of);
    }
}

/// Generates a crisp 32×32 DeskLink dual-monitor badge `HICON` in memory (no `.ico` file required).
/// Caller owns the returned `HICON` and should free it with `DestroyIcon`.
pub fn create_desklink_icon() -> Option<HICON> {
    const S: i32 = 32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: S,
            biHeight: -S, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(color_bmp) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            return None;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(color_bmp);
            return None;
        }

        let pixels = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (S * S * 4) as usize);
        let rad = 7.0f32;
        let half = 15.5f32;

        for y in 0..S {
            for x in 0..S {
                let fx = x as f32;
                let fy = y as f32;
                let dx = (fx - half).abs() - (14.5 - rad);
                let dy = (fy - half).abs() - (14.5 - rad);
                let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad;
                let cov = (0.5 - dist).clamp(0.0, 1.0);

                let idx = ((y * S + x) * 4) as usize;
                if cov <= 0.0 {
                    pixels[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                    continue;
                }

                // Sleek diagonal indigo -> cyan gradient background
                let t = ((fx + fy) / 62.0).clamp(0.0, 1.0);
                let mut r = 37.0 + t * (14.0 - 37.0);
                let mut g = 99.0 + t * (165.0 - 99.0);
                let mut b = 235.0 + t * (233.0 - 235.0);

                // Primary monitor frame (left-top) + linked secondary monitor (right-bottom)
                let in_m1_border = (6..=19).contains(&x)
                    && (7..=17).contains(&y)
                    && !((8..=17).contains(&x) && (9..=15).contains(&y));
                let in_m1_stand = (11..=14).contains(&x) && (18..=19).contains(&y);
                let in_m2_fill = (14..=25).contains(&x) && (14..=23).contains(&y);
                let in_m2_inner = (16..=23).contains(&x) && (16..=21).contains(&y);

                if in_m2_fill {
                    if in_m2_inner {
                        r = 22.0;
                        g = 40.0;
                        b = 76.0;
                    } else {
                        r = 248.0;
                        g = 250.0;
                        b = 252.0;
                    }
                } else if in_m1_border || in_m1_stand {
                    r = 226.0;
                    g = 240.0;
                    b = 255.0;
                }

                let a = (cov * 255.0).round() as u8;
                pixels[idx] = b.round() as u8;
                pixels[idx + 1] = g.round() as u8;
                pixels[idx + 2] = r.round() as u8;
                pixels[idx + 3] = a;
            }
        }

        let mask_bmp = CreateBitmap(S, S, 1, 1, None);
        let ii = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&ii).ok();
        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
        icon
    }
}

/// Attaches a custom icon to a window's titlebar and taskbar slot.
///
/// # Safety
/// `hwnd` and `icon` must be valid Win32 handles.
pub unsafe fn set_window_icon(hwnd: HWND, icon: HICON) {
    let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon.0 as isize));
    let _ = SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(icon.0 as isize));
}
