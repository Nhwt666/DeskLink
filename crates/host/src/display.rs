use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Devices::Display::{
    SDC_APPLY, SDC_TOPOLOGY_EXTEND, SetDisplayConfig,
};
use windows::Win32::Graphics::Gdi::{
    CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
    DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT,
    DM_PELSWIDTH, DM_POSITION, DISP_CHANGE_SUCCESSFUL, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW,
    EnumDisplaySettingsExW,
};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorSide {
    Auto,
    Left,
    Right,
}

impl MonitorSide {
    pub fn from_str(s: &str) -> Self {
        match s {
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Auto,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DisplayInfo {
    pub device_name: String,
    pub device_string: String,
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub x: i32,
    pub y: i32,
    pub is_parsec: bool,
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Pure mode-selection logic: picks the closest supported `(w, h, hz)` respecting `max_hz`.
pub fn pick_best_mode(
    modes: &[(u32, u32, u32)],
    req_w: u32,
    req_h: u32,
    max_hz: u32,
) -> Option<(u32, u32, u32)> {
    if modes.is_empty() {
        return None;
    }
    let cap = if max_hz == 0 { 120 } else { max_hz };

    // 1. Exact or ±4px HiDPI-rounded resolution (e.g. 2560x1600 @ 150% DPI -> 2561x1601),
    //    preferring closest pixel match then highest hz <= cap
    let near_capped = modes
        .iter()
        .copied()
        .filter(|&(w, h, hz)| {
            w.abs_diff(req_w) <= 4 && h.abs_diff(req_h) <= 4 && hz <= cap && hz >= 30
        })
        .min_by_key(|&(w, h, hz)| (w.abs_diff(req_w) + h.abs_diff(req_h), std::cmp::Reverse(hz)));
    if near_capped.is_some() {
        return near_capped;
    }

    // 2. Exact or ±4px resolution, lowest hz above cap (e.g. driver only offers 144Hz when cap is 60)
    let near_any = modes
        .iter()
        .copied()
        .filter(|&(w, h, _)| w.abs_diff(req_w) <= 4 && h.abs_diff(req_h) <= 4)
        .min_by_key(|&(w, h, hz)| (w.abs_diff(req_w) + h.abs_diff(req_h), hz.abs_diff(cap)));
    if near_any.is_some() {
        return near_any;
    }

    // 3. Fallback to 1920x1080 with highest hz <= cap
    let fhd = modes
        .iter()
        .copied()
        .filter(|&(w, h, hz)| w == 1920 && h == 1080 && hz <= cap && hz >= 30)
        .max_by_key(|&(_, _, hz)| hz);
    if fhd.is_some() {
        return fhd;
    }

    // 4. Closest total pixel count, preferring >= 60Hz and <= cap
    let target_area = (req_w as i64) * (req_h as i64);
    modes
        .iter()
        .copied()
        .min_by_key(|&(w, h, hz)| {
            let area_diff = ((w as i64) * (h as i64) - target_area).unsigned_abs();
            let hz_penalty = if hz <= cap && hz >= 60 { 0u64 } else { 1_000_000 };
            (hz_penalty, area_diff, hz.abs_diff(cap) as u64)
        })
}

pub fn get_primary_bounds() -> (i32, i32, u32, u32) {
    unsafe {
        let mut idx = 0u32;
        loop {
            let mut dev = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(None, idx, &mut dev, 0).as_bool() {
                break;
            }
            idx += 1;
            if (dev.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) != 0 {
                let mut dm = DEVMODEW {
                    dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                    ..Default::default()
                };
                if EnumDisplaySettingsExW(
                    PCWSTR(dev.DeviceName.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut dm,
                    Default::default(),
                )
                .as_bool()
                {
                    let pos = dm.Anonymous1.Anonymous2.dmPosition;
                    return (pos.x, pos.y, dm.dmPelsWidth, dm.dmPelsHeight);
                }
            }
        }
    }
    (0, 0, 1920, 1080)
}

/// Finds an active non-primary display (preferring Parsec Virtual Display Adapter).
/// Hard-guards against EVER returning the primary gaming monitor.
pub fn find_secondary_display() -> Option<DisplayInfo> {
    let mut candidates = Vec::new();
    unsafe {
        let mut idx = 0u32;
        loop {
            let mut dev = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(None, idx, &mut dev, 0).as_bool() {
                break;
            }
            idx += 1;

            let attached = (dev.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP) != 0;
            let primary = (dev.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE) != 0;
            if !attached || primary {
                continue;
            }

            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if !EnumDisplaySettingsExW(
                PCWSTR(dev.DeviceName.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
                Default::default(),
            )
            .as_bool()
            {
                continue;
            }
            if dm.dmPelsWidth == 0 || dm.dmPelsHeight == 0 {
                continue;
            }

            let device_name = wide_to_string(&dev.DeviceName);
            let device_string = wide_to_string(&dev.DeviceString);
            let ds_lower = device_string.to_ascii_lowercase();
            let is_parsec = ds_lower.contains("parsec")
                || ds_lower.contains("mtt")
                || ds_lower.contains("virtual display");
            let pos = dm.Anonymous1.Anonymous2.dmPosition;

            candidates.push(DisplayInfo {
                device_name,
                device_string,
                width: dm.dmPelsWidth,
                height: dm.dmPelsHeight,
                hz: dm.dmDisplayFrequency.max(30),
                x: pos.x,
                y: pos.y,
                is_parsec,
            });
        }
    }

    // Prefer Parsec VDD output if multiple non-primary displays exist
    candidates.sort_by_key(|d| !d.is_parsec);
    candidates.into_iter().next()
}

/// Switches Windows display topology to Extend only when no active non-primary display is attached yet.
pub fn ensure_extend_topology() {
    if find_secondary_display().is_some() {
        return;
    }
    unsafe {
        let _ = SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTEND | SDC_APPLY);
    }
}

pub fn enumerate_modes(device_name: &str) -> Vec<(u32, u32, u32)> {
    let wide = to_wide(device_name);
    let mut modes = Vec::new();
    unsafe {
        let mut idx = 0u32;
        loop {
            let mut dm = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if !EnumDisplaySettingsExW(
                PCWSTR(wide.as_ptr()),
                windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(idx),
                &mut dm,
                Default::default(),
            )
            .as_bool()
            {
                break;
            }
            idx += 1;
            if dm.dmBitsPerPel >= 32 && dm.dmPelsWidth >= 800 && dm.dmPelsHeight >= 600 {
                let entry = (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency);
                if !modes.contains(&entry) {
                    modes.push(entry);
                }
            }
        }
    }
    modes
}

/// Applies the closest matching resolution, refresh rate, and optional Left/Right position
/// to the given non-primary display.
pub fn configure_secondary_display(
    info: &DisplayInfo,
    req_w: u32,
    req_h: u32,
    max_hz: u32,
    side: MonitorSide,
) -> Result<DisplayInfo, String> {
    let modes = enumerate_modes(&info.device_name);
    let (target_w, target_h, target_hz) =
        pick_best_mode(&modes, req_w, req_h, max_hz).unwrap_or((info.width, info.height, info.hz));

    let wide = to_wide(&info.device_name);
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    unsafe {
        if !EnumDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut dm,
            Default::default(),
        )
        .as_bool()
        {
            return Err("EnumDisplaySettingsExW failed".into());
        }

        let need_mode_change = dm.dmPelsWidth != target_w
            || dm.dmPelsHeight != target_h
            || dm.dmDisplayFrequency != target_hz;
        let (px, py, pw, _ph) = get_primary_bounds();
        let mut fields = Default::default();
        let mut any_change = false;

        if need_mode_change {
            dm.dmPelsWidth = target_w;
            dm.dmPelsHeight = target_h;
            dm.dmDisplayFrequency = target_hz;
            fields |= DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
            any_change = true;
        }

        let desired_pos = match side {
            MonitorSide::Left => Some((px - target_w as i32, py)),
            MonitorSide::Right => Some((px + pw as i32, py)),
            MonitorSide::Auto => {
                // If overlapping primary origin, push right; if left of primary and width changed, stay flush
                let cur = dm.Anonymous1.Anonymous2.dmPosition;
                if cur.x == px && cur.y == py {
                    Some((px + pw as i32, py))
                } else if cur.x < px && need_mode_change {
                    Some((px - target_w as i32, cur.y))
                } else {
                    None
                }
            }
        };

        if let Some((nx, ny)) = desired_pos {
            let cur = dm.Anonymous1.Anonymous2.dmPosition;
            if cur.x != nx || cur.y != ny {
                dm.Anonymous1.Anonymous2.dmPosition.x = nx;
                dm.Anonymous1.Anonymous2.dmPosition.y = ny;
                fields |= DM_POSITION;
                any_change = true;
            }
        }

        if any_change {
            dm.dmFields = fields;
            let ret = ChangeDisplaySettingsExW(
                PCWSTR(wide.as_ptr()),
                Some(&dm),
                None,
                CDS_UPDATEREGISTRY,
                None,
            );
            if ret != DISP_CHANGE_SUCCESSFUL {
                // Retry without position change if Windows rejected positioning
                if need_mode_change {
                    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
                    let _ = ChangeDisplaySettingsExW(
                        PCWSTR(wide.as_ptr()),
                        Some(&dm),
                        None,
                        CDS_UPDATEREGISTRY,
                        None,
                    );
                }
            }
        }
    }

    // Re-read verified active display state
    find_secondary_display().ok_or_else(|| "Secondary display disconnected after mode change".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_exact_res_and_respects_fps_cap() {
        let modes = vec![
            (1920, 1080, 60),
            (1920, 1080, 120),
            (1920, 1080, 144),
            (1920, 1200, 60),
            (2560, 1440, 60),
            (2560, 1600, 60),
        ];
        assert_eq!(pick_best_mode(&modes, 1920, 1080, 120), Some((1920, 1080, 120)));
        assert_eq!(pick_best_mode(&modes, 1920, 1080, 60), Some((1920, 1080, 60)));
        assert_eq!(pick_best_mode(&modes, 1920, 1080, 144), Some((1920, 1080, 144)));
        // HiDPI 150%/175% rounding (±1px) must NOT silently downgrade native QHD/16:10 to 1080p
        assert_eq!(pick_best_mode(&modes, 2561, 1601, 60), Some((2560, 1600, 60)));
        assert_eq!(pick_best_mode(&modes, 2561, 1441, 60), Some((2560, 1440, 60)));
        assert_eq!(pick_best_mode(&modes, 1920, 1201, 60), Some((1920, 1200, 60)));
        // Non-present resolution falls back to 1080p within cap
        assert_eq!(pick_best_mode(&modes, 1366, 768, 60), Some((1920, 1080, 60)));
        // Empty list returns None; cap==0 defaults to 120Hz; exact res above cap picks closest Hz
        assert_eq!(pick_best_mode(&[], 1920, 1080, 60), None);
        assert_eq!(pick_best_mode(&modes, 1920, 1080, 0), Some((1920, 1080, 120)));
        assert_eq!(pick_best_mode(&[(2560, 1440, 144)], 2560, 1440, 60), Some((2560, 1440, 144)));
    }
}
