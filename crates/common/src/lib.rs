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
