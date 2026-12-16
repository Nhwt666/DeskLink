use crate::vdd::{is_parsec_vdd_available, is_vdd_available, parsec_vdd_instance_ids};
use desklink_common::autostart::{get_autostart_command, set_autostart};
use desklink_common::crypto::{hex_encode, sha256_bytes};
use desklink_common::data_dir;
use std::ffi::OsStr;
use std::net::{Ipv4Addr, UdpSocket};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::Foundation::{CloseHandle, ERROR_BUFFER_OVERFLOW, HWND};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::NetworkListManager::{
    INetwork, INetworkListManager, NLM_ENUM_NETWORK_CONNECTED, NLM_NETWORK_CATEGORY_PRIVATE,
    NLM_NETWORK_CATEGORY_PUBLIC, NetworkListManager,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_DWORD, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::PCWSTR;

pub const HOST_AUTOSTART_NAME: &str = "DeskLinkHostV2";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PARSEC_VDD_URL: &str = "https://builds.parsec.app/vdd/parsec-vdd-0.45.0.0.exe";
const PARSEC_VDD_SHA256: &str =
    "e23332448fdaf5aa017cb308db5ef6855fac526a7ded05d80c039404126d5362";

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn setup_error_log_path() -> PathBuf {
    std::env::temp_dir().join("desklink-setup-error.log")
}

/// Returns `true` for virtual/VPN/container adapter or network names that should not be preferred for LAN.
pub fn is_virtual_adapter_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("wsl")
        || lower.contains("vethernet")
        || lower.contains("hyper-v")
        || lower.contains("vmware")
        || lower.contains("virtualbox")
        || lower.contains("radmin")
        || lower.contains("tailscale")
        || lower.contains("zerotier")
        || lower.contains("wireguard")
        || lower.contains("nordlynx")
        || lower.contains("vpn")
        || lower.contains("docker")
}

fn classify_network_profiles(connected: &[(String, bool)]) -> (bool, bool) {
    let mut has_public = false;
    let mut has_private_or_domain = false;
    for (name, is_public) in connected {
        if is_virtual_adapter_name(name) {
            continue;
        }
        if *is_public {
            has_public = true;
        } else {
            has_private_or_domain = true;
        }
    }
    (has_public, has_private_or_domain)
}

fn classify_public_only(connected: &[(String, bool)]) -> bool {
    let (has_public, has_private_or_domain) = classify_network_profiles(connected);
    has_public && !has_private_or_domain
}

fn classify_private_safe(connected: &[(String, bool)]) -> bool {
    let (has_public, has_private_or_domain) = classify_network_profiles(connected);
    has_private_or_domain && !has_public
}

/// Queries active Windows network profiles safely from any thread (initializing COM if needed).
fn query_connected_networks() -> Option<Vec<(String, bool)>> {
    let mut connected = Vec::new();
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = (|| -> Option<()> {
            let mgr: INetworkListManager =
                CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
            let iter = mgr.GetNetworks(NLM_ENUM_NETWORK_CONNECTED).ok()?;
            loop {
                let mut batch: [Option<INetwork>; 1] = [None];
                let mut fetched = 0u32;
                if iter.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                    break;
                }
                if let Some(net) = batch[0].take() {
                    let name = net.GetName().map(|b| b.to_string()).unwrap_or_default();
                    if let Ok(cat) = net.GetCategory() {
                        connected.push((name, cat == NLM_NETWORK_CATEGORY_PUBLIC));
                    }
                }
            }
            Some(())
        })();
        if com_ok {
            CoUninitialize();
        }
        res.map(|()| connected)
    }
}

/// Returns `true` if Windows reports active physical LAN/Wi-Fi network(s) only under the `Public`
/// firewall profile (where DeskLink's `Private`-scoped inbound rules will not apply).
pub fn is_active_network_public() -> bool {
    query_connected_networks().map(|c| classify_public_only(&c)).unwrap_or(false)
}

/// Returns `true` strictly when at least one active physical Private/Domain network is connected
/// and NO active physical Public network is connected (fails closed if NLM is unavailable).
pub fn is_active_network_private() -> bool {
    query_connected_networks().map(|c| classify_private_safe(&c)).unwrap_or(false)
}

/// Scores candidate LAN IPv4 addresses so real Ethernet/Wi-Fi LAN adapters always beat WSL/VPN/APIPA.
pub fn pick_best_lan_ip(candidates: &[(String, Ipv4Addr)]) -> Option<Ipv4Addr> {
    let mut best: Option<(i32, Ipv4Addr)> = None;
    for (name, ip) in candidates {
        if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let is_virtual = is_virtual_adapter_name(name);

        let oct = ip.octets();
        let is_rfc1918 = oct[0] == 192 && oct[1] == 168
            || oct[0] == 10
            || (oct[0] == 172 && (16..=31).contains(&oct[1]));

        let mut score = 0i32;
        if is_rfc1918 {
            score += 100;
        }
        if oct[0] == 192 && oct[1] == 168 {
            score += 30;
        }
        if !is_virtual {
            score += 200;
        }
        if lower.contains("ethernet") || lower.contains("wi-fi") || lower.contains("wlan") {
            score += 40;
        }

        if best.map(|(bs, _)| score > bs).unwrap_or(true) {
            best = Some((score, *ip));
        }
    }
    best.map(|(_, ip)| ip)
}

/// Enumerates active local IPv4 adapters via Win32 `GetAdaptersAddresses` (works 100% offline on LAN/hotspot!).
pub fn list_local_ipv4_adapters() -> Vec<(String, Ipv4Addr)> {
    let mut out = Vec::new();
    unsafe {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size = 16 * 1024u32;
        let mut buf = vec![0u8; size as usize];
        let mut ret = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut size,
        );
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(size as usize, 0);
            ret = GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            );
        }
        if ret != 0 {
            return out;
        }

        let mut ptr = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !ptr.is_null() {
            let adapter = &*ptr;
            // IfOperStatusUp == 1
            if adapter.OperStatus.0 == 1 {
                let friendly = if !adapter.FriendlyName.is_null() {
                    adapter.FriendlyName.to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                let mut ua = adapter.FirstUnicastAddress;
                while !ua.is_null() {
                    let sockaddr = (*ua).Address.lpSockaddr;
                    if !sockaddr.is_null() && (*sockaddr).sa_family == AF_INET {
                        let sin = &*(sockaddr as *const SOCKADDR_IN);
                        let raw = u32::from_be(sin.sin_addr.S_un.S_addr.to_be());
                        let ip = Ipv4Addr::from(raw.to_le_bytes());
                        out.push((friendly.clone(), ip));
                    }
                    ua = (*ua).Next;
                }
            }
            ptr = adapter.Next;
        }
    }
    out
}

/// Detects the PC's real LAN IPv4 address (works offline without Internet, skips WSL/VPN).
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let adapters = list_local_ipv4_adapters();
    if let Some(ip) = pick_best_lan_ip(&adapters) {
        return Some(ip);
    }
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("1.1.1.1:80").is_ok() {
            if let Ok(std::net::SocketAddr::V4(v4)) = sock.local_addr() {
                if !v4.ip().is_loopback() && !v4.ip().is_unspecified() {
                    return Some(*v4.ip());
                }
            }
        }
    }
    None
}

pub fn detect_lan_ip() -> String {
    detect_lan_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

fn parse_command_exe_path(cmd: &str) -> &str {
    let s = cmd.trim();
    if let Some(rest) = s.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        s.split_whitespace().next().unwrap_or("")
    }
}

fn cleanup_old_backups(dst: &Path) {
    let _ = std::fs::remove_file(dst.with_extension("exe.old"));
    let (Some(dir), Some(stem)) = (dst.parent(), dst.file_stem().and_then(|s| s.to_str())) else {
        return;
    };
    let prefix = format!("{stem}.");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.len() > prefix.len() + 4
                && s[..prefix.len()].eq_ignore_ascii_case(&prefix)
                && s[s.len() - 4..].eq_ignore_ascii_case(".old")
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Copies `src` over `dst`, falling back to renaming `dst` -> `*.exe.old` (or a unique
/// PID-stamped `*.<pid>.old` if `*.exe.old` is still locked by an earlier running instance).
fn copy_replacing_if_locked(src: &Path, dst: &Path) -> bool {
    if std::fs::copy(src, dst).is_ok() {
        return true;
    }
    if dst.exists() {
        let primary = dst.with_extension("exe.old");
        let _ = std::fs::remove_file(&primary);
        let candidates = [
            primary,
            dst.with_extension(format!("exe.{}.old", std::process::id())),
        ];
        for backup in candidates {
            let _ = std::fs::remove_file(&backup);
            if std::fs::rename(dst, &backup).is_ok() {
                if std::fs::copy(src, dst).is_ok() {
                    return true;
                }
                let _ = std::fs::rename(&backup, dst);
            }
        }
    }
    false
}

fn sync_autostart_binary_inner(cur: &Path, dst: &Path, reg_cmd: Option<&str>) -> bool {
    // Clean up any leftover backups from previous live autostart upgrades
    cleanup_old_backups(dst);

    let Some(cmd) = reg_cmd else {
        return false;
    };
    let reg_exe = parse_command_exe_path(cmd);
    if !reg_exe.eq_ignore_ascii_case(&dst.to_string_lossy()) {
        return false;
    }
    let same_file = cur
        .canonicalize()
        .ok()
        .zip(dst.canonicalize().ok())
        .map(|(a, b)| a == b)
        .unwrap_or(false);
    if same_file {
        return false;
    }

    let Ok(cur_meta) = std::fs::metadata(cur) else {
        return false;
    };
    let should_sync = match std::fs::metadata(dst) {
        Err(_) => true,
        Ok(dst_meta) => match (cur_meta.modified().ok(), dst_meta.modified().ok()) {
            (Some(cm), Some(dm)) => cm > dm || (cm == dm && cur_meta.len() != dst_meta.len()),
            _ => cur_meta.len() != dst_meta.len(),
        },
    };
    if !should_sync {
        return false;
    }
    copy_replacing_if_locked(cur, dst)
}

/// If the user has opted into autostart pointing at `%LOCALAPPDATA%\DeskLink\DeskLink-Host.exe`,
/// running a newer `DeskLink-Host.exe` keeps that installed autostart copy up to date automatically.
pub fn sync_autostart_binary_if_enabled() -> bool {
    let Ok(cur) = std::env::current_exe() else {
        return false;
    };
    let Ok(dir) = data_dir() else {
        return false;
    };
    let dst = dir.join("DeskLink-Host.exe");
    let reg_cmd = get_autostart_command(HOST_AUTOSTART_NAME);
    sync_autostart_binary_inner(&cur, &dst, reg_cmd.as_deref())
}

/// Copies `DeskLink-Host.exe` into `%LOCALAPPDATA%\DeskLink\DeskLink-Host.exe` and toggles autostart (opt-in only).
pub fn set_user_autostart(enabled: bool) -> Result<PathBuf, String> {
    let cur = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = data_dir()?;
    let dst = dir.join("DeskLink-Host.exe");

    if enabled {
        let same_file = cur
            .canonicalize()
            .ok()
            .zip(dst.canonicalize().ok())
            .map(|(a, b)| a == b)
            .unwrap_or(false);
        if !same_file {
            let _ = copy_replacing_if_locked(&cur, &dst);
        }
    }

    // Remove legacy v1 startup entry if present
    unsafe {
        let subkey = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let old_name = to_wide("DeskLink Host");
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(old_name.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }

    let reg_target = if enabled && dst.exists() { dst } else { cur };
    set_autostart(HOST_AUTOSTART_NAME, &reg_target, "--autostart", enabled)?;
    Ok(reg_target)
}

/// Launches this executable elevated (`--install-driver <cur_exe> [autostart_exe]`) via standard Windows UAC
/// and waits for completion.
pub fn launch_elevated_setup_and_wait(hwnd: HWND, installed_exe: &Path) -> Result<(), String> {
    let cur = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let autostart_copy = data_dir().ok().map(|d| d.join("DeskLink-Host.exe"));
    let verb = to_wide("runas");
    let file = to_wide(&cur.to_string_lossy());
    let params_str = match autostart_copy {
        Some(ref ac) if ac != installed_exe => {
            format!("--install-driver \"{}\" \"{}\"", installed_exe.display(), ac.display())
        }
        _ => format!("--install-driver \"{}\"", installed_exe.display()),
    };
    let params = to_wide(&params_str);
    let err_log = setup_error_log_path();
    let _ = std::fs::remove_file(&err_log);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        ShellExecuteExW(&mut sei).map_err(|e| format!("Elevation canceled or denied: {e}"))?;
        if !sei.hProcess.is_invalid() {
            let _ = WaitForSingleObject(sei.hProcess, INFINITE);
            let mut exit_code = 1u32;
            let _ = GetExitCodeProcess(sei.hProcess, &mut exit_code);
            let _ = CloseHandle(sei.hProcess);
            if exit_code != 0 {
                let detail = std::fs::read_to_string(&err_log).unwrap_or_default();
                let _ = std::fs::remove_file(&err_log);
                return Err(if detail.is_empty() {
                    format!("Setup exited with code {exit_code}")
                } else {
                    detail
                });
            }
        }
    }
    Ok(())
}

fn should_switch_profile_to_private(name: &str, is_public: bool) -> bool {
    is_public && !is_virtual_adapter_name(name)
}

fn verify_installer_sha256(bytes: &[u8], expected_hex: &str) -> bool {
    hex_encode(&sha256_bytes(bytes)).eq_ignore_ascii_case(expected_hex)
}

/// Switches active physical LAN/Wi-Fi network profile(s) from Public to Private (requires Admin).
/// Virtual/VPN/container adapters (WSL, Hyper-V, Radmin, Tailscale, etc.) are untouched.
fn switch_active_public_networks_to_private() {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let _ = (|| -> Option<()> {
            let mgr: INetworkListManager =
                CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
            let iter = mgr.GetNetworks(NLM_ENUM_NETWORK_CONNECTED).ok()?;
            loop {
                let mut batch: [Option<INetwork>; 1] = [None];
                let mut fetched = 0u32;
                if iter.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                    break;
                }
                if let Some(net) = batch[0].take() {
                    let name = net.GetName().map(|b| b.to_string()).unwrap_or_default();
                    let is_public = net.GetCategory().ok() == Some(NLM_NETWORK_CATEGORY_PUBLIC);
                    if should_switch_profile_to_private(&name, is_public) {
                        let _ = net.SetCategory(NLM_NETWORK_CATEGORY_PRIVATE);
                    }
                }
            }
            Some(())
        })();
        if com_ok {
            CoUninitialize();
        }
    }

    if is_active_network_public() {
        // Fallback via PowerShell NetConnection module if NLM COM did not flip the active profile
        let _ = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-NetConnectionProfile | Where-Object { $_.NetworkCategory -eq 'Public' -and $_.InterfaceAlias -notmatch 'WSL|vEthernet|Hyper-V|VMware|VirtualBox|Radmin|Tailscale|ZeroTier|WireGuard|NordLynx|VPN|Docker' } | Set-NetConnectionProfile -NetworkCategory Private",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    // Give Windows Network List Manager a brief moment to propagate Private state before returning
    for _ in 0..15 {
        if !is_active_network_public() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Ensures a virtual display driver is installed (local Parsec installer first, else verified
/// official SHA-256 download). Failures are non-fatal so Private LAN & Firewall setup still runs.
fn ensure_vdd_installed() {
    if is_vdd_available() {
        return;
    }

    let local_parsec = Path::new(r"C:\Program Files\Parsec\vdd\parsec-vdd.exe");
    let (installer, cleanup_tmp) = if local_parsec.exists() {
        (local_parsec.to_path_buf(), false)
    } else {
        let tmp = std::env::temp_dir().join(format!("desklink-parsec-vdd-{}.exe", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let dl_ok = Command::new("curl.exe")
            .args(["-fsSL", "--max-time", "60", "-o"])
            .arg(&tmp)
            .arg(PARSEC_VDD_URL)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !dl_ok {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        let verified = std::fs::read(&tmp)
            .map(|bytes| verify_installer_sha256(&bytes, PARSEC_VDD_SHA256))
            .unwrap_or(false);
        if !verified {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        (tmp, true)
    };

    let ran = Command::new(&installer)
        .arg("/S")
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if cleanup_tmp {
        let _ = std::fs::remove_file(&installer);
    }
    if ran {
        for _ in 0..25 {
            if is_parsec_vdd_available() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

/// Runs inside the elevated `--install-driver` child process:
/// 1. Auto-installs official Parsec VDD v0.45 (SHA-256 verified) if no virtual display driver is present.
/// 2. If Parsec VDD is present, writes 5 high-Hz presets to `HKLM\SOFTWARE\Parsec\vdd\0..4`.
/// 3. Switches active physical LAN/Wi-Fi network(s) from Public to Private (leaving VPN/WSL untouched).
/// 4. Opens Private-network-only Windows Firewall rules for Native + Embedded Web Viewer ports
///    (for both the current executable and `%LOCALAPPDATA%\DeskLink\DeskLink-Host.exe` if different).
///
/// Does NOT touch or disable any third-party software/services.
pub fn run_elevated_driver_setup(target_exe: &str, autostart_exe: Option<&str>) -> Result<(), String> {
    ensure_vdd_installed();

    if is_parsec_vdd_available() {
        let presets: [(&str, u32, u32, u32); 5] = [
            ("0", 1920, 1080, 120),
            ("1", 1920, 1080, 144),
            ("2", 1920, 1200, 60),
            ("3", 1920, 1200, 120),
            ("4", 2560, 1600, 60),
        ];
        for (slot, w, h, hz) in presets {
            let key_path = format!("SOFTWARE\\Parsec\\vdd\\{slot}");
            let _ = write_hklm_dword(&key_path, "width", w);
            let _ = write_hklm_dword(&key_path, "height", h);
            let _ = write_hklm_dword(&key_path, "hz", hz);
        }
        let mut instance_ids = parsec_vdd_instance_ids();
        if instance_ids.is_empty() {
            instance_ids.push(r"ROOT\PARSEC\VDA\0000".to_string());
        }
        for id in &instance_ids {
            let _ = Command::new("pnputil")
                .args(["/restart-device", id])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }

    switch_active_public_networks_to_private();

    // Open Private-network-only Windows Firewall rules for DeskLink Host (Native + Embedded Web Viewer)
    let rules: [(&str, &str, &str); 5] = [
        ("DeskLink v2 Host (Discovery UDP)", "UDP", "48720"),
        ("DeskLink v2 Host (Stream TCP)", "TCP", "48721"),
        ("DeskLink v2 Host (Cursor UDP)", "UDP", "48722"),
        ("DeskLink v2 Host (Web UI TCP)", "TCP", "48723"),
        ("DeskLink v2 Host (WebRTC UDP)", "UDP", "48724"),
    ];
    let mut targets: Vec<(&str, &str)> = vec![("", target_exe)];
    if let Some(ae) = autostart_exe {
        if !ae.is_empty() && !ae.eq_ignore_ascii_case(target_exe) {
            targets.push((" [Autostart]", ae));
        }
    }
    for (name, proto, port) in rules {
        // Clean up any stale Autostart rule even when paths match
        let auto_name = format!("name={name} [Autostart]");
        let _ = Command::new("netsh")
            .args(["advfirewall", "firewall", "delete", "rule", &auto_name])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        for &(suffix, exe) in &targets {
            let name_arg = format!("name={name}{suffix}");
            let proto_arg = format!("protocol={proto}");
            let port_arg = format!("localport={port}");
            let prog_arg = format!("program={exe}");
            let _ = Command::new("netsh")
                .args(["advfirewall", "firewall", "delete", "rule", &name_arg])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
            let _ = Command::new("netsh")
                .args([
                    "advfirewall",
                    "firewall",
                    "add",
                    "rule",
                    &name_arg,
                    "dir=in",
                    "action=allow",
                    &proto_arg,
                    &port_arg,
                    "profile=private",
                    &prog_arg,
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }

    Ok(())
}

fn write_hklm_dword(subkey: &str, name: &str, value: u32) -> Result<(), String> {
    let w_sub = to_wide(subkey);
    let w_name = to_wide(name);
    let mut hkey = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(w_sub.as_ptr()),
            0,
            None,
            Default::default(),
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| format!("RegCreateKeyExW({subkey}): {e}"))?;
        let bytes = value.to_le_bytes();
        let res = RegSetValueExW(hkey, PCWSTR(w_name.as_ptr()), 0, REG_DWORD, Some(&bytes))
            .ok()
            .map_err(|e| format!("RegSetValueExW({name}): {e}"));
        let _ = RegCloseKey(hkey);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_physical_lan_over_wsl_and_vpn() {
        let list = vec![
            ("vEthernet (WSL (Hyper-V firewall))".into(), Ipv4Addr::new(172, 21, 16, 1)),
            ("Radmin VPN".into(), Ipv4Addr::new(26, 31, 234, 234)),
            ("Ethernet".into(), Ipv4Addr::new(192, 168, 1, 238)),
            ("Loopback".into(), Ipv4Addr::new(127, 0, 0, 1)),
        ];
        assert_eq!(pick_best_lan_ip(&list), Some(Ipv4Addr::new(192, 168, 1, 238)));
        assert!(is_virtual_adapter_name("Radmin VPN"));
        assert!(!is_virtual_adapter_name("Ethernet"));
    }

    #[test]
    fn classifies_public_vs_private_network_profiles() {
        assert!(classify_public_only(&[
            ("Network".into(), true),
            ("Radmin VPN".into(), true),
        ]));
        assert!(!classify_public_only(&[
            ("Network".into(), false),
            ("Radmin VPN".into(), true),
        ]));
        assert!(!classify_public_only(&[("Radmin VPN".into(), true)]));
        assert!(!classify_public_only(&[]));

        assert!(classify_private_safe(&[
            ("Network".into(), false),
            ("Radmin VPN".into(), true),
        ]));
        assert!(!classify_private_safe(&[
            ("Network".into(), true),
            ("Radmin VPN".into(), true),
        ]));
        assert!(!classify_private_safe(&[
            ("Ethernet".into(), false),
            ("Wi-Fi".into(), true),
        ]));
        assert!(!classify_private_safe(&[]));

        assert!(should_switch_profile_to_private("Network", true));
        assert!(should_switch_profile_to_private("HomeWiFi", true));
        assert!(!should_switch_profile_to_private("Network", false));
        assert!(!should_switch_profile_to_private("Radmin VPN", true));
        assert!(!should_switch_profile_to_private("vEthernet (WSL)", true));

        assert!(verify_installer_sha256(
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        ));
        assert!(!verify_installer_sha256(b"abc", PARSEC_VDD_SHA256));

        // On machines with Parsec VDD installed, SetupAPI must resolve the live PnP Instance ID
        // (e.g. ROOT\DISPLAY\0000 on Windows 11, not hardcoded ROOT\PARSEC\VDA\0000).
        if is_parsec_vdd_available() {
            let ids = parsec_vdd_instance_ids();
            assert!(!ids.is_empty(), "expected live Parsec VDD PnP Instance ID");
        }
    }

    #[test]
    fn autostart_sync_updates_newer_skips_older_and_respects_opt_in() {
        let dir = std::env::temp_dir().join(format!("desklink-sync-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cur = dir.join("new_host.exe");
        let dst = dir.join("DeskLink-Host.exe");
        let reg_cmd = format!("\"{}\" --autostart", dst.display());

        // 1. Autostart disabled -> must never copy
        std::fs::write(&cur, b"v1-binary").unwrap();
        assert!(!sync_autostart_binary_inner(&cur, &dst, None));
        assert!(!dst.exists());

        // 2. Autostart points elsewhere -> must not overwrite dst
        assert!(!sync_autostart_binary_inner(&cur, &dst, Some("\"C:\\Other\\Host.exe\" --autostart")));
        assert!(!dst.exists());

        // 3. Autostart enabled for dst, dst missing -> copies cur to dst
        assert!(sync_autostart_binary_inner(&cur, &dst, Some(&reg_cmd)));
        assert_eq!(std::fs::read(&dst).unwrap(), b"v1-binary");

        // 4. Same file -> no-op
        assert!(!sync_autostart_binary_inner(&dst, &dst, Some(&reg_cmd)));

        // 5. Newer cur -> overwrites dst
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&cur, b"v2-newer-binary").unwrap();
        assert!(sync_autostart_binary_inner(&cur, &dst, Some(&reg_cmd)));
        assert_eq!(std::fs::read(&dst).unwrap(), b"v2-newer-binary");

        // 6. Older cur -> must NOT downgrade newer dst
        let older = dir.join("old_host.exe");
        std::fs::write(&older, b"v0-old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&dst, b"v3-newest-binary").unwrap();
        assert!(!sync_autostart_binary_inner(&older, &dst, Some(&reg_cmd)));
        assert_eq!(std::fs::read(&dst).unwrap(), b"v3-newest-binary");

        // 7. Double-locked upgrade: both dst and dst.exe.old open with FILE_SHARE_READ | FILE_SHARE_DELETE
        //    (matching how Windows locks running executables) -> must still succeed via PID-stamped backup
        use std::os::windows::fs::OpenOptionsExt;
        let lock_flags = 0x0000_0001 | 0x0000_0004; // FILE_SHARE_READ | FILE_SHARE_DELETE (blocks write)
        let primary_old = dst.with_extension("exe.old");
        std::fs::write(&primary_old, b"still-running-v1").unwrap();
        let old_lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(lock_flags)
            .open(&primary_old)
            .unwrap();
        let dst_lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(lock_flags)
            .open(&dst)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&cur, b"v4-double-locked-upgrade").unwrap();
        assert!(sync_autostart_binary_inner(&cur, &dst, Some(&reg_cmd)));
        assert_eq!(std::fs::read(&dst).unwrap(), b"v4-double-locked-upgrade");
        drop(dst_lock);
        drop(old_lock);

        // Next startup cleans up all .old backups
        cleanup_old_backups(&dst);
        assert!(!primary_old.exists());
        assert!(!dst.with_extension(format!("exe.{}.old", std::process::id())).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
