# Valkyrie 480 LCD (`valkyrie-480-lcd`)

> [简体中文](README.md) | English

An ultra-lightweight, anti-disconnect, pure-Rust open-source driver & dashboard for **Valkyrie 480×480 AIO LCD coolers** (`VID_374A` / `PID_A005` / `Vk-Copl-08`) — built as a drop-in replacement for the bloated, disconnect-prone official `Myth.Cool` software.

- **~28 MB** resident RAM · **0%** steady-state CPU · **Zero resident OpenGL / VRAM**
- Dedicated `THREAD_PRIORITY_HIGHEST` WinUSB I/O thread with in-place pipe self-healing — stays rock-solid during heavy gaming & stress tests
- Direct hardware telemetry: **AMD Ryzen Zen 1–5 (including 9800X3D)** via signed PawnIO + **NVIDIA NVML** GPU stats
- Built-in **temperature-reactive 3-state anime mascot**, custom transparent PNG/WebP stickers, animated GIFs, and looping MP4/WebM video backgrounds

---

## Screenshots

### 1. Settings UI & Upright Live Preview

![Valkyrie 480 LCD GUI](docs/images/gui-preview.png)

### 2. 3-State Temperature-Reactive Theme (`<60°C` Cool · `60–78°C` Boost · `≥78°C` Overheat)

![3-State Temperature Reactive Preview](docs/images/sakura-states.png)

---

## Comparison vs. Official Myth.Cool

| Aspect | Official Myth.Cool | **Valkyrie 480 LCD** |
| :--- | :--- | :--- |
| Resident Memory | Hundreds of MB (WebView / GUI runtime) | **~28 MB** (pure Win32 tray daemon) |
| Resident GPU / OpenGL | Persistent GPU context | **0 MB** (GUI child process exits completely when closed) |
| Steady-State CPU | Continuous high polling overhead | **0%** (dirty-checked rendering; 10-byte heartbeats when unchanged) |
| Stability Under Load | Frequent disconnects / freezes | **Highest-priority USB thread + single-slot frame mailbox + pipe self-healing** |
| Footprint & Driver | Full installer suite | **Single ~8 MB `.exe`**, native Windows WinUSB (no Zadig required) |
| Elevated Autostart | Heavy background service | One-click **HighestAvailable Scheduled Task** (`PT0S` unlimited runtime, zero UAC prompt on logon) |

---

## Key Features

### 1. Dual-Mode Single-Executable Architecture
- **Resident Daemon (Default)**: Pure Win32 `GetMessageW` tray loop + sensor sampler + CPU rasterizer + WinUSB streamer. Loads **zero** OpenGL drivers or CJK font atlases.
- **On-Demand GUI (`--gui`)**: Spawned when clicking the tray icon and synced over loopback TCP IPC (`127.0.0.1:48091`). Closing the window terminates the GUI process immediately, returning 100% of GPU/OpenGL/font memory to Windows.
- **Frame Deduplication**: Skips redundant redraws and 460 KB frame transfers whenever displayed telemetry is unchanged, maintaining lightweight 10-byte keep-alive heartbeats every ~950 ms.

### 2. Anti-Disconnect WinUSB Engine
- Direct Windows WinUSB access via interface GUID `{D6A0CF3F-3825-4BD5-BB19-AAE43828058C}` — no Zadig or filter driver needed.
- Compliant 128 KiB chunking with 4 KiB ZLP (Zero-Length Packet) handling; ~12.6 ms per full 480×480 BGR565 frame (460,800 bytes).
- Recovers transient bus hiccups in place via `WinUsb_AbortPipe` / `WinUsb_ResetPipe` + protocol re-handshake before falling back to exponential-backoff reconnection.
- See [docs/PROTOCOL.md](docs/PROTOCOL.md) for wire-level details.

### 3. Hardware Telemetry
- **AMD Ryzen (Zen 1 – Zen 5 / 9800X3D)**: Embeds signed [PawnIO](https://pawnio.eu/) `AMDFamily17.bin` to read SMN `0x00059800` Tctl temperature (synchronized with `Global\Access_PCI`) and MSR `0xC001029B` package power. Automatically falls back to **HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`)** if available.
- **NVIDIA GPU**: Dynamically loads `nvml.dll` for temperature, load, core clock, VRAM used/total, and power draw.
- **Windows CPU / RAM**: Real boost clock via PDH `% Processor Performance`, load via `GetSystemTimes`, and memory via `GlobalMemoryStatusEx`.

### 4. Custom Dashboards, Stickers & Video Backgrounds
- Built-in temperature-reactive 3-state chibi mascot + crisp monospace `JetBrains Mono` numerals (zero layout jitter).
- Swap in any transparent PNG/WebP sticker with configurable left/right placement and scale (60%–140%).
- Supports static images (PNG/JPG/WebP/BMP), animated GIFs, and looping MP4/WebM/MKV videos via headless `ffmpeg` pipe.
- **Decoupled Physical Orientation**: Hardware rotation (`0°/90°/180°/270°`) and mirroring are fused into the BGR565 encoder while keeping the desktop preview upright (`0°`).

### 5. Tray Menu & Zero-UAC Elevated Autostart
- Right-click the tray icon to open settings, toggle screen output, reconnect USB, toggle **Autostart (Highest Privilege)**, **Restart as Administrator**, or exit cleanly.
- Enabling autostart while elevated registers the `Valkyrie480Driver` Scheduled Task (`RunLevel=HighestAvailable`, `ExecutionTimeLimit=PT0S`) and cleans up any legacy `HKCU\Run` entry.

---

## Quick Start

### Prerequisites
1. **Exit official `Myth.Cool` completely** (WinUSB devices can only be opened by one process at a time).
2. **(Recommended for AMD CPU temp/power)** Install [PawnIO](https://pawnio.eu/) (signed, open-source kernel driver replacing legacy WinRing0), then run as Administrator.
3. **(Optional for video backgrounds)** Ensure `ffmpeg` is on your `PATH` or configure its path in the UI.

### Usage
1. Place `valkyrie-480.exe` in a permanent folder (e.g. `D:\Valkyrie480\valkyrie-480.exe`).
2. Launch **as Administrator** on first run (or right-click the tray icon → *Restart as Administrator*).
3. Right-click the tray icon and check **Autostart (Highest Privilege)** for silent, zero-UAC elevated startup on every boot.
4. Configuration is stored at `%APPDATA%\ezgame\valkyrie-480\config\config.toml`.

### CLI Flags

| Flag | Description |
| :--- | :--- |
| `valkyrie-480.exe` | Start the resident daemon (and open GUI unless `start_minimized` is enabled) |
| `valkyrie-480.exe --minimized` | Start silently in the system tray (used by autostart) |
| `valkyrie-480.exe --gui` | Launch the on-demand GUI window attached to the running daemon |
| `valkyrie-480.exe --probe 5` | Headless 5-second diagnostic probe printing USB & telemetry stats |

---

## Building from Source

Requirements: Windows 10/11 x64, Rust (MSVC toolchain), Visual Studio C++ Build Tools.

```powershell
git clone https://github.com/acbetter/valkyrie-480-lcd.git
cd valkyrie-480-lcd

cargo test
cargo build --release
```

The standalone release binary is written to `target\release\valkyrie-480.exe`.

---

## Supported Hardware

Verified on real hardware:
- **Valkyrie 480×480 AIO LCD** (`USB\VID_374A&PID_A005`, product `Vk-Copl-08`, WinUSB interface GUID `{D6A0CF3F-3825-4BD5-BB19-AAE43828058C}`)

Other Valkyrie coolers sharing `VID_374A` / `PID_A005` and 480×480 resolution should work out of the box. Contributions and USB captures for additional models are welcome.

---

## License & Acknowledgments

- Source code is licensed under the **MIT License** — see [LICENSE](LICENSE).
- Embedded third-party assets and their licenses are documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md):
  - `assets/pawnio/AMDFamily17.bin` & `IntelMSR.bin` from [namazso/PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) v0.2.12 (`LGPL-2.1-or-later`).
  - `assets/fonts/JetBrainsMono-{Bold,SemiBold}.ttf` from [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono) (`SIL Open Font License 1.1`).
- USB protocol documentation references [syntensa/libre-panel](https://github.com/syntensa/libre-panel) (`docs/protocol/valkyrie.md`).
- Independent community project; not affiliated with or endorsed by Valkyrie or Myth.Cool.
