<div align="center">

# DeskLink

### Zero-install LAN secondary display for Windows — built in native Rust.

Turn any **phone, tablet, or laptop** into an extended monitor in seconds.<br>
Run **one 3.42 MB `.exe`** on PC. Open `http://<PC-IP>:48723` or scan the QR code. **Zero app install on the viewer.**

<p>
  <a href="https://github.com/Nhwt666/DeskLink/actions/workflows/ci-release.yml"><img src="https://img.shields.io/github/actions/workflow/status/Nhwt666/DeskLink/ci-release.yml?style=flat-square&label=CI%20%2F%20Release" alt="CI & Release"></a>
  <a href="https://github.com/Nhwt666/DeskLink/releases/latest"><img src="https://img.shields.io/github/v/release/Nhwt666/DeskLink?style=flat-square&color=3b82f6" alt="Latest Release"></a>
  <img src="https://img.shields.io/badge/Host-3.42%20MB%20Rust-111827?style=flat-square&logo=rust&logoColor=white" alt="Host Size">
  <img src="https://img.shields.io/badge/Viewer-0%20Install%20Web%20%7C%20404%20KB%20Native-10b981?style=flat-square" alt="Viewer Modes">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0284c7?style=flat-square" alt="Windows x64">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-6366f1?style=flat-square" alt="MIT License"></a>
</p>

<p>
  <a href="#quick-start">Quick Start</a> &nbsp;·&nbsp;
  <a href="#benchmarks">Benchmarks</a> &nbsp;·&nbsp;
  <a href="#why-desklink">Comparison</a> &nbsp;·&nbsp;
  <a href="#security--ports">Security</a> &nbsp;·&nbsp;
  <a href="#build-from-source">Build</a>
</p>

<br>

<img src="assets/preview.png" alt="DeskLink Host (Terminal Mono) streaming to zero-install Web Viewer over LAN WebRTC" width="100%">

</div>

---

## Highlights

- **Zero-Install Web Display:** `DeskLink-Host.exe` embeds an offline HTTP server + single-port WebRTC engine (`str0m`) with negotiated **H.264 High Profile** (0-frame reorder, BT.709, `125 ms` VBV, `20 Mbps` default), zero-drop `11 KB/ms` token-bucket pacing with RTX bypass, and `±4 px` HiDPI resolution matching. Any browser on Windows, macOS, Linux, Android, or iPad joins via LAN URL or QR code — no app, no driver, no cloud account.
- **Built for High-Hz Gaming & Anti-Cheat:** Strictly **Display-Only** — zero Ring-0 input drivers, zero `WH_MOUSE_LL` hooks, zero `SendInput`. Safe alongside **Riot Vanguard** and high-polling 300 Hz+ setups; virtual monitor unmounts cleanly on disconnect.
- **Decoupled Cursor Pipeline:** Read-only `GetCursorPos` on a Windows high-resolution waitable timer (`250 Hz` Native · `120 Hz` zero-reflow `rAF` Web) streams over an independent unordered channel with a 32-entry LRU RLE shape cache (`5 B` repeat updates) — smooth pointer glide even while video is idle.
- **Featherweight Native Footprint:** `15.9 MB` idle tray RAM (`0.00%` CPU), `0.08%` CPU on static `1080p @ 120 Hz` streams, `0.37%` CPU under active `60 fps` motion — zero FFmpeg, zero Electron, zero external DLLs.
- **Optional `< 10 ms` Native Viewer:** Drop a single `404 KB` `DeskLink-Viewer.exe` onto a Windows laptop for D3D11VA zero-copy decode and `DXGI_PRESENT_ALLOW_TEARING`.

---

## Quick Start

### 1. One-Line Install on PC (Windows 10/11 x64)

```powershell
irm https://raw.githubusercontent.com/Nhwt666/DeskLink/main/scripts/install.ps1 | iex
```

Downloads `DeskLink-Host.exe` from the latest GitHub Release into `%LOCALAPPDATA%\DeskLink\`, adds a Start Menu shortcut, and launches the Host panel.

> [!TIP]
> Prefer manual download? Grab `DeskLink-Host.exe` directly from [**GitHub Releases**](https://github.com/Nhwt666/DeskLink/releases/latest) and double-click it — no installer required.
> Binaries are compiled directly by public GitHub Actions (unsigned MIT open-source build; verify with `SHA256SUMS.txt` if Windows SmartScreen prompts *More info → Run anyway*).

### 2. First-Time PC Setup (One Click)

Click **setup** in the DeskLink Host panel once (UAC). It automatically:
- Downloads and silently installs SHA-256-verified **Parsec Virtual Display Driver v0.45** *(WHQL-signed, Riot Vanguard safe)* if no virtual display driver is present, writes 5 high-Hz presets (`1080p120/144`, `1440p120`, `720p120`, `4K60`), and restarts the live PnP adapter — zero manual settings.
- Switches active physical Wi-Fi / Ethernet adapters from **Public** → **Private** *(leaving VPN, WSL, and Hyper-V virtual adapters untouched)* and adds Private-LAN-only Windows Firewall rules (`48720–48724`).

> [!NOTE]
> Prefer another virtual display? DeskLink never bundles proprietary binaries in its `.exe` and also auto-detects the open-source MIT [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) or any physical HDMI / DisplayPort dummy plug.

### 3. Connect Any Device (No App Needed)

1. Connect your phone, tablet, or laptop to the **same LAN / Wi-Fi**.
2. Open the URL shown on the PC panel (`http://<PC-LAN-IP>:48723`) in **Chrome, Edge, or Firefox** — or **scan the QR code**.
3. Enter the **6-digit PIN** once → press **Enter** → instant borderless fullscreen *(on Private LAN, subsequent visits pre-fill your paired session so pressing **Enter** reconnects immediately)*.
4. Slide your PC mouse across the screen edge — your extended display is live. Move to the top edge to reveal the HUD (`Balanced 16 ms` / `Low-Lag 0 ms` / `Smooth 40 ms` playout, `Quality: Auto / 10M / 20M / 30M`, and click the live stats pill for `1:1` pixel-match & decode diagnostics).

<details>
<summary><b>Optional: Ultra-Low-Latency Native Viewer (&lt; 10 ms on Windows Laptops)</b></summary>

1. Download `DeskLink-Viewer.exe` (`404 KB`) from [**GitHub Releases**](https://github.com/Nhwt666/DeskLink/releases/latest) onto your Windows laptop and run it.
2. It auto-discovers your PC on the LAN — enter the 6-digit PIN **once** (saved securely via Windows DPAPI).
3. Shortcuts on Native Viewer:
   - `Ctrl + Alt + F` or **Double-Click** — Toggle borderless fullscreen / windowed
   - `Ctrl + Alt + Q` — Disconnect (PC detaches virtual display within ~1 s)
   - Move laptop cursor to top edge — Reveal live FPS / RTT HUD

</details>

---

## Why DeskLink

| Capability | **DeskLink v2** | spacedesk | Deskreen |
| :--- | :--- | :--- | :--- |
| **PC Host Footprint** | **`3.42 MB` native Rust** (`15.9 MB` tray RAM · `0.00%` CPU) | 8 drivers (`6` Ring-0 `.sys`) + service | `~250 MB` Electron / Chromium |
| **Zero-Install Web Mode** | **Built-in WebRTC (`:48723` + QR) · H.264 High · 120 Hz cursor** | Legacy HTTP Canvas (CPU-heavy) | `~50–200 ms` Electron capture |
| **Native Windows Viewer** | **`404 KB` D3D11VA (`< 10 ms`, `ALLOW_TEARING`)** | Store / Installer app (TCP-only) | Browser only |
| **Anti-Cheat / Gaming Safety** | **Display-Only** (0 mouse hooks, 0 HID drivers) | Installs kernel mouse & bus drivers | Safe, no VDD lifecycle |
| **License & Longevity** | **MIT Open-Source** (no expiry, no telemetry) | Closed-source, periodic build expiry | AGPL |

---

## Benchmarks

Measured live on **Windows 11 26H2 · Intel Core i5-12400F (12T) · 16 GB RAM · NVIDIA GeForce RTX 3060 · Parsec VDD v0.45 (`1920×1080 @ 120 Hz`)**:

### Runtime Resource Footprint

| Scenario (`1920×1080 @ 120 Hz`) | Host CPU | Host RAM (`WS` / Private) | Native Viewer CPU / RAM | Notes |
| :--- | :---: | :---: | :---: | :--- |
| **Idle in Tray** *(VDD unmounted)* | **`0.00%`** | **`15.9 MB`** (`2.6 MB` priv) | — | `11` threads · `261` handles · `0` virtual monitors |
| **Idle (Panel Open)** | **`0.00%`** | **`30.0 MB`** (`5.6 MB` priv) | — | Pure Win32 GDI · zero WebView / Electron |
| **Live Stream · Static Screen** | **`0.08%`** | **`80.6 MB`** *(incl. D3D11/NVENC)* | **`0.29%`** · `59.9 MB` | Discord / docs / Spotify on 2nd display while gaming |
| **Live Stream · Active 60 fps Motion** | **`0.37%`** | **`81.0 MB`** *(zero-copy VRAM)* | **`0.59%`** · `70.0 MB` | Full-screen animation · `0` CPU pixel readback |

### Latency, Lifecycle & Zero-Mouse-Delay Audit

| Metric | Measured Result | Engineering Proof |
| :--- | :---: | :--- |
| **Zero-Copy DXGI → NVENC IDR** | **`3.6–6 ms`** *(avg `3.58 ms` High · `6 ms` IDR)* | `BGRA → NV12 → NVENC` High Profile (`0`-frame reorder · BT.709 · `125 ms` VBV) stays 100% in VRAM |
| **Virtual Display Lifecycle** | **`251 ms`** attach · **`226 ms`** unmount | Mounts on connect; detaches cleanly back to 1 monitor on disconnect |
| **WebRTC Streaming (Chrome LAN)** | **`0` dropped frames · `0–1 ms` RTT · `125 ms` bye** | Single-port `UDP 48724` `str0m` mux · `11 KB/ms` token-bucket pacer with RTX bypass |
| **Mouse Input Overhead** | **`0` hooks · `0` `SendInput` · `0` kernel HID `.sys`** | PE binary audit confirms `0` `SetWindowsHookEx*`, `SendInput`, `mouse_event`, `BlockInput` |
| **Decoupled Cursor Stream** | **`250 Hz`** Native / **`120 Hz`** Web · **`5 B`** cached shape | Read-only `GetCursorPos` + 32-entry LRU RLE shape cache over unordered channel; Vanguard-safe |
| **Standalone Release Footprint** | **`3.42 MB`** Host · **`404 KB`** Viewer · **`0` ext DLLs** | Native Rust + Windows System32/UCRT only — no Electron, no FFmpeg |

Verify zero-copy hardware encode latency & clean virtual display teardown on your own PC in 2 seconds:

```powershell
.\DeskLink-Host.exe --self-test
```

---

## Security & Ports

DeskLink is engineered for **trusted local networks** with strict least privilege:

- **LAN Private Only:** Firewall rules apply strictly to Windows **Private** profiles — no router UPnP, no port forwarding, no public Internet exposure.
- **Display-Only by Design:** Viewers cannot inject mouse clicks, keystrokes, clipboard commands, or file transfers into the PC.
- **Primary Monitor Hard-Guard:** `DISPLAY_DEVICE_PRIMARY_DEVICE` is explicitly excluded from capture — only the virtual extended display is streamed.
- **Cryptographic Pairing:**
  - **Web:** Virtual display and video capture stay **off** until the client proves the 6-digit PIN (or a Private-LAN-only 256-bit paired token issued inside DTLS after first PIN login, revoked instantly via `rekey`) via HMAC-SHA256 bound to both peers' SDP DTLS SHA-256 fingerprints inside the DTLS-encrypted `control` DataChannel (`1 s` delay on invalid auth).
  - **Native:** Mutual authentication + `ChaCha20-Poly1305` stream encryption + Windows `DPAPI` multi-device keystore.

| Port | Proto | Scope | Purpose |
| :--- | :---: | :---: | :--- |
| `48720` | UDP | Private LAN | Native Viewer auto-discovery |
| `48721` | TCP | Private LAN | Native Viewer encrypted H.264 stream & control |
| `48722` | UDP | Private LAN | Native Viewer 250 Hz HMAC-authenticated cursor |
| `48723` | TCP | Private LAN | Embedded Web Viewer HTTP UI & `/api/offer` signaling |
| `48724` | UDP | Private LAN | Multiplexed WebRTC media & DataChannels (`str0m` ICE-lite) |

---

## Build from Source

Requires **Windows x64** and **Rust 1.89+** (MSVC toolchain):

```powershell
git clone https://github.com/Nhwt666/DeskLink.git
cd DeskLink

# Lint & test
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build standalone executables
cargo build --workspace --release
```

Binaries are emitted to `target\release\DeskLink-Host.exe` and `target\release\DeskLink-Viewer.exe`.
*(Also builds statically on `x86_64-pc-windows-gnullvm` with `rust-lld` and `-C target-feature=+crt-static`.)*

---

## Known Limits

> [!NOTE]
> - **NV12 4:2:0 Chroma:** Hardware H.264 uses `NV12`; fine colored sub-pixel text on dark backgrounds is slightly softer than native RGB 4:4:4 HDMI.
> - **Browser VSync:** Browsers cannot disable OS compositor VSync (`ALLOW_TEARING`), so Web Viewer LAN latency is typically `~20–45 ms` (use `DeskLink-Viewer.exe` on Windows laptops for `< 10 ms`).
> - **Safari over plain HTTP:** Safari restricts local WebRTC ICE candidates on unencrypted `http://` LAN origins; use Chrome, Edge, or Firefox.

---

<div align="center">

Released under the [**MIT License**](LICENSE).

</div>
