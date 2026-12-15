<div align="center">

# DeskLink

### Zero-install LAN secondary display for Windows — built in native Rust.

Turn any **phone, tablet, or laptop** into an extended monitor in seconds.<br>
Run **one 3.3 MB `.exe`** on PC. Open `http://<PC-IP>:48723` or scan the QR code. **Zero app install on the viewer.**

<p>
  <a href="https://github.com/Nhwt666/DeskLink/actions/workflows/ci-release.yml"><img src="https://img.shields.io/github/actions/workflow/status/Nhwt666/DeskLink/ci-release.yml?style=flat-square&label=CI%20%2F%20Release" alt="CI & Release"></a>
  <a href="https://github.com/Nhwt666/DeskLink/releases/latest"><img src="https://img.shields.io/github/v/release/Nhwt666/DeskLink?style=flat-square&color=3b82f6" alt="Latest Release"></a>
  <img src="https://img.shields.io/badge/Host-3.34%20MB%20Rust-111827?style=flat-square&logo=rust&logoColor=white" alt="Host Size">
  <img src="https://img.shields.io/badge/Viewer-0%20Install%20Web%20%7C%20366%20KB%20Native-10b981?style=flat-square" alt="Viewer Modes">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0284c7?style=flat-square" alt="Windows x64">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-6366f1?style=flat-square" alt="MIT License"></a>
</p>

<p>
  <a href="#quick-start">Quick Start</a> &nbsp;·&nbsp;
  <a href="#why-desklink">Why DeskLink</a> &nbsp;·&nbsp;
  <a href="#architecture">Architecture</a> &nbsp;·&nbsp;
  <a href="#security--ports">Security</a> &nbsp;·&nbsp;
  <a href="#build-from-source">Build</a>
</p>

</div>

---

## Highlights

- **Zero-Install Web Display:** `DeskLink-Host.exe` embeds an offline HTTP server + single-port WebRTC engine (`str0m`). Any browser on Windows, macOS, Linux, Android, or iPad joins via LAN URL or QR code — no app, no driver, no cloud account.
- **Built for High-Hz Gaming & Anti-Cheat:** Strictly **Display-Only** — zero Ring-0 input drivers, zero `WH_MOUSE_LL` hooks, zero `SendInput`. Safe alongside **Riot Vanguard** and high-polling 300 Hz+ setups; virtual monitor unmounts cleanly on disconnect.
- **250 Hz Decoupled Cursor:** Read-only `GetCursorPos` on a Windows high-resolution waitable timer (`4 ms`) streams over an independent unordered channel and composites directly on the GPU — smooth pointer glide even while video is idle.
- **Featherweight Native Footprint:** `~15 MB` idle RAM, `0%` GPU/CPU on static screens, zero FFmpeg, zero Electron, zero external DLLs.
- **Optional `< 10 ms` Native Viewer:** Drop a single `366 KB` `DeskLink-Viewer.exe` onto a Windows laptop for D3D11VA zero-copy decode and `DXGI_PRESENT_ALLOW_TEARING`.

---

## Quick Start

### 1. One-Line Install on PC (Windows 10/11 x64)

```powershell
irm https://raw.githubusercontent.com/Nhwt666/DeskLink/main/scripts/install.ps1 | iex
```

Downloads `DeskLink-Host.exe` from the latest GitHub Release into `%LOCALAPPDATA%\DeskLink\`, adds a Start Menu shortcut, and launches the Host panel.

> [!TIP]
> Prefer manual download? Grab `DeskLink-Host.exe` directly from [**GitHub Releases**](https://github.com/Nhwt666/DeskLink/releases/latest) and double-click it — no installer required.

### 2. First-Time PC Setup (30 Seconds)

1. **Virtual Display Output** *(pick one — DeskLink never bundles proprietary drivers)*:
   - **Open-Source (MIT):** [VirtualDrivers/Virtual-Display-Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
   - **WHQL-signed (recommended with Riot Vanguard):** Parsec Virtual Display Driver v0.45
   - **Zero driver:** Any physical HDMI / DisplayPort dummy plug
2. **Allow LAN Access:** In the DeskLink Host panel, click **Firewall & Driver** once (UAC) and ensure your PC's Wi-Fi / Ethernet network profile is set to **Private network** *(the panel automatically warns you if it is `Public`)*.

### 3. Connect Any Device (No App Needed)

1. Connect your phone, tablet, or laptop to the **same LAN / Wi-Fi**.
2. Open the URL shown on the PC panel (`http://<PC-LAN-IP>:48723`) in **Chrome, Edge, or Firefox** — or **scan the QR code**.
3. Enter the **6-digit PIN** → click **Connect** → **Fullscreen** (or double-click).
4. Slide your PC mouse across the screen edge — your extended display is live.

<details>
<summary><b>Optional: Ultra-Low-Latency Native Viewer (&lt; 10 ms on Windows Laptops)</b></summary>

1. Download `DeskLink-Viewer.exe` (`366 KB`) from [**GitHub Releases**](https://github.com/Nhwt666/DeskLink/releases/latest) onto your Windows laptop and run it.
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
| **PC Host Footprint** | **`3.34 MB` native Rust** (`~15 MB` idle RAM) | 8 drivers (`6` Ring-0 `.sys`) + service | `~250 MB` Electron / Chromium |
| **Zero-Install Web Mode** | **Built-in WebRTC (`:48723` + QR) + 250 Hz cursor** | Legacy HTTP Canvas (CPU-heavy) | `~50–200 ms` Electron capture |
| **Native Windows Viewer** | **`366 KB` D3D11VA (`< 10 ms`, `ALLOW_TEARING`)** | Store / Installer app (TCP-only) | Browser only |
| **Anti-Cheat / Gaming Safety** | **Display-Only** (0 mouse hooks, 0 HID drivers) | Installs kernel mouse & bus drivers | Safe, no VDD lifecycle |
| **License & Longevity** | **MIT Open-Source** (no expiry, no telemetry) | Closed-source, periodic build expiry | AGPL |

---

## Architecture

```mermaid
flowchart LR
    VDD["Virtual Display (Parsec / MTT / Dummy Plug)"] --> DXGI["DXGI Desktop Duplication (Secondary Only)"]
    DXGI --> VP["D3D11 VideoProcessor (BGRA to NV12 VRAM)"]
    VP --> MB["1-Slot Overwrite Mailbox (Drops Stale Frames)"]
    MB --> ENC["Hardware H.264 MFT (NVENC / QSV / AMF)"]
    CUR["250 Hz GetCursorPos (4 ms Timer · 0 Hooks)"]

    ENC --> WRTC["WebRTC ICE-lite str0m (UDP 48724 · HTTP 48723)"]
    CUR --> WRTC
    WRTC --> WEB["Any Browser (HW Video + GPU Cursor Canvas)"]

    ENC --> NAT["Native Transport (TCP 48721 · UDP 48722)"]
    CUR --> NAT
    NAT --> APP["DeskLink-Viewer.exe 366 KB (D3D11VA · ALLOW_TEARING)"]
```

<details>
<summary><b>Repository Layout</b></summary>

```text
DeskLink/
├── crates/
│   ├── common/   # Wire protocol, ChaCha20-Poly1305, DPAPI keystore, DTLS-bound PIN HMAC, DXGI cursor
│   ├── host/     # Pluggable VDD, DXGI capture, zero-copy NVENC, str0m WebRTC mux, HTTP server, QR UI
│   └── viewer/   # D3D11VA hardware decoder, ALLOW_TEARING renderer, HLSL cursor overlay, Win32 HUD
├── scripts/
│   ├── install.ps1       # One-line end-user installer from GitHub Releases
│   ├── setup-pc.ps1      # Elevated Private Firewall + Parsec VDD preset helper
│   └── setup-laptop.ps1  # Optional Native Viewer installer
└── .github/workflows/
    └── ci-release.yml    # Automated Windows MSVC clippy, tests & GitHub Release publishing
```

</details>

---

## Security & Ports

DeskLink is engineered for **trusted local networks** with strict least privilege:

- **LAN Private Only:** Firewall rules apply strictly to Windows **Private** profiles — no router UPnP, no port forwarding, no public Internet exposure.
- **Display-Only by Design:** Viewers cannot inject mouse clicks, keystrokes, clipboard commands, or file transfers into the PC.
- **Primary Monitor Hard-Guard:** `DISPLAY_DEVICE_PRIMARY_DEVICE` is explicitly excluded from capture — only the virtual extended display is streamed.
- **Cryptographic Pairing:**
  - **Web:** Virtual display and video capture stay **off** until the client proves the 6-digit PIN via HMAC-SHA256 bound to both peers' SDP DTLS SHA-256 fingerprints inside the DTLS-encrypted `control` DataChannel (`1 s` delay on invalid PIN).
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
