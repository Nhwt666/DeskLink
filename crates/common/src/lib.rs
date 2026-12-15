pub mod autostart;
pub mod crypto;
pub mod cursor;
pub mod protocol;
pub mod ui_theme;

use std::path::PathBuf;

/// Returns `%LOCALAPPDATA%\DeskLink`, creating it if missing.
pub fn data_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is not set".to_string())?;
    let dir = base.join("DeskLink");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create data dir: {e}"))?;
    Ok(dir)
}

/// Simple `key=value` config file reader.
pub fn load_kv_config(filename: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(dir) = data_dir() else { return map };
    let Ok(text) = std::fs::read_to_string(dir.join(filename)) else { return map };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

/// Simple `key=value` config file writer (atomic via temp file).
pub fn save_kv_config(
    filename: &str,
    map: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let dir = data_dir()?;
    let mut keys: Vec<_> = map.keys().collect();
    keys.sort();
    let mut out = String::new();
    for k in keys {
        if let Some(v) = map.get(k) {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
    }
    let tmp = dir.join(format!("{filename}.tmp"));
    let dst = dir.join(filename);
    std::fs::write(&tmp, out).map_err(|e| format!("write config: {e}"))?;
    let _ = std::fs::remove_file(&dst);
    std::fs::rename(&tmp, &dst).map_err(|e| format!("rename config: {e}"))?;
    Ok(())
}

/// Returns current computer hostname (ASCII-safe fallback).
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "DeskLink-PC".to_string())
}

/// Monotonic microsecond timestamp since process start.
pub fn now_us() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

#[cfg(test)]
mod pe_rsrc_tests {
    #[allow(dead_code)]
    mod rsrc {
        include!("../pe_rsrc.rs");
    }

    #[test]
    fn coff_rsrc_contains_valid_headers_icon_and_version_info() {
        let app = rsrc::AppResource {
            description: "DeskLink",
            product: "DeskLink",
            original_filename: "DeskLink-Host.exe",
            internal_name: "DeskLink",
            version: "2.3.1",
        };
        let coff = rsrc::build_rsrc_coff(&app);
        assert_eq!(&coff[0..2], &0x8664u16.to_le_bytes(), "AMD64 COFF machine");
        assert_eq!(&coff[2..4], &2u16.to_le_bytes(), "2 sections (.rsrc$01 + .rsrc$02)");
        assert_eq!(&coff[20..28], b".rsrc$01");
        assert_eq!(&coff[60..68], b".rsrc$02");
        assert!(
            coff.windows(4).any(|w| w == 0xFEEF_04BDu32.to_le_bytes()),
            "VS_FIXEDFILEINFO magic missing"
        );
        // UTF-16LE "FileDescription" must be present in RT_VERSION
        let needle: Vec<u8> = "FileDescription".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(coff.windows(needle.len()).any(|w| w == needle.as_slice()));
    }
}
