use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn is_autostart_enabled(value_name: &str) -> bool {
    get_autostart_command(value_name).is_some()
}

pub fn get_autostart_command(value_name: &str) -> Option<String> {
    let subkey = to_wide(RUN_SUBKEY);
    let name = to_wide(value_name);
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut ty = REG_VALUE_TYPE(0);
        let mut byte_len = 0u32;
        let query_ok = RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut byte_len),
        )
        .is_ok();
        if !query_ok || ty != REG_SZ || byte_len < 2 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let read_ok = RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !read_ok {
            return None;
        }
        let mut u16_len = (byte_len as usize / 2).min(buf.len());
        while u16_len > 0 && buf[u16_len - 1] == 0 {
            u16_len -= 1;
        }
        Some(String::from_utf16_lossy(&buf[..u16_len]))
    }
}

pub fn set_autostart(
    value_name: &str,
    exe_path: &Path,
    args: &str,
    enabled: bool,
) -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let name = to_wide(value_name);
    let mut hkey = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            None,
            Default::default(),
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| format!("RegCreateKeyExW: {e}"))?;

        let res = if enabled {
            let cmd = if args.is_empty() {
                format!("\"{}\"", exe_path.display())
            } else {
                format!("\"{}\" {}", exe_path.display(), args)
            };
            let wide = to_wide(&cmd);
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("RegSetValueExW: {e}"))
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            Ok(())
        };
        let _ = RegCloseKey(hkey);
        res
    }
}
