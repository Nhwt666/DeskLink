# DeskLink v2 — Ultra-Lightweight Zero-Install Secondary Display for Windows

Turn any **phone, tablet, or laptop** into a smooth, low-latency extended secondary monitor for your Windows PC — **just run 1 `.exe` on PC and open `http://<PC-IP>:48723` (or scan the QR code) on your secondary device. Zero app install on the viewer.**

- **Zero kernel input drivers & zero mouse hooks** (`WH_MOUSE_LL` / `SendInput` never used) — 100% safe for **300Hz gaming & Riot Vanguard / kernel anti-cheat**.
- **Tiny footprint:** `DeskLink-Host.exe` is **~3.7 MB** standalone Rust (`~15 MB` idle RAM, 0% GPU/CPU when the secondary display is static).
- **Two viewer modes built in:**
  1. **Zero-Install LAN Web Viewer (default):** built-in HTTP + WebRTC (`str0m`) server inside `DeskLink-Host.exe` — works on any browser (Windows, macOS, Linux, Android, iPad) with **250Hz GPU cursor overlay** and **QR code pairing**.
  2. **Optional Native Windows Viewer (`DeskLink-Viewer.exe`, ~514 KB):** D3D11VA zero-copy decode + `DXGI_PRESENT_ALLOW_TEARING` for `< 10 ms` latency on Windows laptops.

---

## Quick Setup (1 Minute)

### 1. Prerequisite on PC (Virtual Display)
Windows needs a virtual display output to extend onto (DeskLink never bundles closed-source drivers; pick any option below):
- **Open-Source (MIT):** [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
- **WHQL-signed (best with Riot Vanguard):** Parsec Virtual Display Driver v0.45
- **Zero driver:** Any inexpensive physical HDMI / DisplayPort dummy plug

### 2. Install & Run on PC

**Option A — One-Line PowerShell Setup (Recommended):**
```powershell
irm https://raw.githubusercontent.com/Nhwt666/DeskLink/main/scripts/install.ps1 | iex
```
*(Downloads `DeskLink-Host.exe` from Releases to `%LOCALAPPDATA%\DeskLink\`, creates a Start Menu shortcut, and launches it.)*

**Option B — Manual Single-File Download:**
1. Download `DeskLink-Host.exe` from [GitHub Releases](https://github.com/Nhwt666/DeskLink/releases/latest) and double-click it.
2. Click **Firewall & Driver** once (UAC) to allow LAN ports (`48720–48724`) on **Private** networks.
3. Make sure your PC's Wi-Fi / Ethernet profile in Windows Settings is set to **Private network** (the Host panel automatically warns you if it is `Public`).

### 3. Connect from Mobile / Tablet / Laptop (No App Needed!)
1. Ensure your secondary device is on the **same Wi-Fi / LAN** as the PC.
2. Open the URL shown in the Host panel (`http://<PC-LAN-IP>:48723`) in **Chrome, Edge, or Firefox** — or simply **scan the QR code** on the Host panel.
3. Enter the **6-digit PIN** → click **Connect** → click **Fullscreen** (or double-click).
4. Move your PC mouse past the screen edge — your cursor and windows glide smoothly onto the secondary device!

*(Optional — for `< 10 ms` tearing-enabled native streaming on a Windows laptop, download `DeskLink-Viewer.exe` from [Releases](https://github.com/Nhwt666/DeskLink/releases/latest) and run it directly; press `Ctrl+Alt+F` for fullscreen and `Ctrl+Alt+Q` to disconnect.)*

---

## Why DeskLink?

| Feature | DeskLink v2 (MIT) | spacedesk | Deskreen |
|---|---|---|---|
| **PC Host Size & Idle RAM** | **~3.7 MB native Rust** (`~15 MB` RAM) | 8 drivers (6 Ring-0 `.sys`) + service | ~250 MB Electron / Chromium |
| **Zero-Install Web Viewer** | **Built-in LAN WebRTC (`:48723` + QR) + 250Hz cursor** | Legacy HTTP Canvas (CPU heavy) | ~50–200 ms Electron capture |
| **Native Windows Viewer** | **~514 KB** D3D11VA (`< 10 ms`, `ALLOW_TEARING`) | Store / Installer app (TCP-only) | Browser only |
| **Gaming & Anti-Cheat** | **Display-Only** (0 hooks, 0 HID drivers, auto-unmounts VDD) | Installs kernel mouse/bus drivers | Safe, no VDD lifecycle |
| **License** | **MIT Open-Source forever** (no expiry, no nags) | Closed-source, periodic expiry | AGPL |

---

## Architecture

- **Zero-Copy GPU Pipeline (`crates/host/src/pipeline.rs`):** `DXGI Desktop Duplication` (strictly non-primary monitor only) → `ID3D11VideoProcessor` (`BGRA → NV12` in VRAM) → **1-slot overwrite mailbox** (drops stale frames before encoding) → `Windows Media Foundation Hardware H.264` (NVENC / QSV / AMF, Constrained Baseline 0-reorder, Peak-Constrained VBR).
- **Decoupled 250Hz Cursor:** Read-only `GetCursorPos` on `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` (4 ms) — never hooks input, never interferes with high-polling gaming mice.
- **Embedded WebRTC Engine (`crates/host/src/webrtc_sink.rs`):** Single-port `UDP 48724` Sans-IO WebRTC (`str0m` + Windows CNG `wincrypto`, ICE-lite, 0 external DLLs) + embedded zero-dependency HTTP server (`TCP 48723`) serving an offline 17 KB HTML/JS client (`web_client.html`) with pure-JS HMAC-SHA256.
- **Pluggable Virtual Display (`crates/host/src/vdd.rs`):** Auto-detects Parsec VDD IOCTL, MTT Virtual-Display-Driver named pipe, or existing dummy plug / secondary monitor; automatically detaches on disconnect or exit.

---

## Security Model

- **LAN Private Only:** Firewall rules open ports `UDP 48720/48722/48724` and `TCP 48721/48723` strictly on Windows **Private** networks — never opens router ports / UPnP to the Internet.
- **Display-Only:** Viewers cannot inject mouse clicks, keystrokes, files, or shell commands into the PC.
- **Authenticated & Encrypted:**
  - **Web Mode:** Virtual display and capture start **only after** the browser proves the 6-digit PIN via HMAC-SHA256 bound to both peers' SDP DTLS SHA-256 fingerprints inside the DTLS-encrypted `control` DataChannel (1s penalty on wrong PIN).
  - **Native Mode:** Mutual authentication + ChaCha20-Poly1305 encrypted TCP stream + HMAC-authenticated UDP cursor + Windows DPAPI multi-device key storage.
- **Primary Display Hard-Guard:** DeskLink refuses to capture `DISPLAY_DEVICE_PRIMARY_DEVICE`.

---

## Building from Source

Requires **Windows x64** and **Rust 1.89+**:

```powershell
git clone https://github.com/Nhwt666/DeskLink.git
cd DeskLink

# Lint & test
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build standalone release executables
cargo build --workspace --release
```

Outputs are created at `target\release\DeskLink-Host.exe` and `target\release\DeskLink-Viewer.exe`.
*(Also builds cleanly with `x86_64-pc-windows-gnullvm` + `rust-lld` + `-C target-feature=+crt-static`.)*

---

## Known Physical & Platform Limits

- **Chroma 4:2:0 (`NV12`):** Hardware H.264 uses NV12; ultra-thin colored text on dark backgrounds is slightly softer than native RGB 4:4:4 HDMI.
- **Browser VSync:** Web browsers cannot bypass OS compositor VSync (`ALLOW_TEARING`), so Web Viewer LAN latency is typically ~20–45 ms; use `DeskLink-Viewer.exe` on Windows laptops for `< 10 ms`.
- **Safari over plain HTTP:** Safari restricts local WebRTC ICE candidates on plain `http://` LAN pages; use Chrome, Edge, or Firefox over HTTP.

---

## License

[MIT](LICENSE)
