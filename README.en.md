<div align="center">

# PurrDL

**Ultra-low-idle-footprint multi-threaded desktop downloader built with Rust + GPUI, natively compatible with Aria2 JSON-RPC 2.0**

[简体中文](README.md) | English

[![CI](https://github.com/Mythos-404/PurrDL/actions/workflows/ci.yml/badge.svg)](https://github.com/Mythos-404/PurrDL/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024%20(Nightly)-orange.svg)](https://www.rust-lang.org/)
[![UI](https://img.shields.io/badge/UI-GPUI%20(gpui--kit)-6366f1.svg)](https://gpui-kit.com/)
[![RPC](https://img.shields.io/badge/RPC-Aria2%20JSON--RPC%202.0-10b981.svg)](#aria2-json-rpc-20-integration)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)

![PurrDL UI Preview](docs/preview.png)

</div>

---

## Why PurrDL?

Electron / WebView download managers routinely hold 150–300 MB of RAM in the background, and even single-process GPU UI frameworks keep Direct3D 11, GPU driver heaps, and 100+ threads resident after closing the window to the tray.

**PurrDL solves this with a single-binary dual-mode architecture**: a headless background daemon manages downloads, Aria2 RPC, and the native tray icon, while the GPUI frontend runs on demand and exits cleanly after an idle grace window.

### Measured Windows 11 Release Benchmarks (`purrdl.exe`)

| Metric | Measured | Notes |
| :--- | ---: | :--- |
| **Deep Background Idle (Private Commit)** | **~4.6 MB** | `--ui` process & idle BT session exit cleanly; GPU drivers completely unloaded |
| **Background Working Set** | **~16.9 MB** | Includes shared read-only Windows OS DLL pages |
| **Background Thread Count** | **6** | Native Win32 tray message loop + 2-thread Tokio; 0% idle CPU |
| **Warm Reopen Latency (within 30s)** | **10 ms** | Instant `SW_SHOW` restore during the hidden grace period |
| **Cold Reopen Latency (from deep sleep)** | **231 ms** | Single-shot `Bootstrap` IPC + parallel event stream |
| **Single-File Release Binary Size** | **17.96 MB / 7.48 MB** | Desktop `purrdl.exe` 17.96 MB; standalone CLI `pdl.exe` **7.48 MB** (HTTP + BT/DHT) |

---

## Key Features

### 1. Three-Layer Heuristic Multi-Threaded Engine (`purrdl-core`)
- **Size-Aware Concurrency Ceiling**: Automatically caps connections by file size (`< 1 MB` → 1, `1–8 MB` → up to 4, `8–64 MB` → up to 8, `64–256 MB` → up to 16, `≥ 256 MB` → up to 32), with manual fixed-thread override available in both the new-task dialog and Settings.
- **Marginal-Gain Probing & Auto-Brake**: Ramps workers every `350 ms` and automatically brakes upon bandwidth saturation (`< 10%` consecutive gain), configured speed limits, or HTTP `429` / `503` responses.
- **Per-Host Profile Learning**: Persists optimal concurrency and `429` rate-limit ceilings per host in `redb` so subsequent downloads warm-start safely without triggering rate limits (viewable & clearable in Settings).
- **High-Throughput Transfer Pipeline**:
  - Single shared HTTP/1.1 client per task (independent TCP sockets per worker to bypass HTTP/2 single-connection bottlenecks without duplicating `rustls` root stores);
  - Lock-free dual-cursor work-stealing `SegmentPool` + slow/zombie connection kick-out + Tail Hedged Requests for stalled final chunks;
  - Adaptive multi-mirror `MirrorPool` with EWMA throughput weighting and exponential failure cooldown;
  - Windows NTFS sparse file preallocation (`FSCTL_SET_SPARSE`) + zero-overshoot recyclable 512 KiB write buffers + crash-safe batched 2s checkpoints;
  - Live-reconfigurable global and per-task token-bucket rate limiters.

### 2. Native GPUI Frontend, OS Notifications & Auto-Start (`purrdl-gui`)
- **Single-Binary Dual-Mode**: Runs headless by default without initializing GPUI, Direct3D 11, or DirectWrite; spawns `purrdl.exe --ui` on demand whenever the window is opened.
- **30-Second Warm-Reopen Grace Window**: Closing to the tray hides the window instantaneously (`SW_HIDE`) and pauses offscreen rendering; reopening within 30 seconds takes **10 ms**, while leaving it hidden past 30 seconds terminates `--ui` to return 100% of GPU/GUI RAM to the OS.
- **Zero-Dependency Native OS Notifications**: The headless daemon fires Windows 10/11 native notifications for download completion, incoming Aria2 RPC pushes, and errors via `Shell_NotifyIconW(NIF_INFO)` (no Start Menu `.lnk` pollution; works even while `--ui` is closed). Clicking a completion notification opens the download folder and selects the file; clicking a push/error notification wakes the main window.
- **One-Click Login Auto-Start**: Toggle silent `--minimized` startup on Windows login via `HKCU\...\Run` directly from Settings.
- **Polished Desktop UX**: Frameless custom themed titlebar, one-click dark/light theme toggle, multi-segment real-time progress bar, clipboard HTTP / `magnet:?` auto-fill, native `.torrent` file picker, and zero-polling system tray menu.

### 3. On-Demand Lazy BitTorrent / Magnet Engine (`librqbit`)
- **Zero Idle Overhead**: `librqbit::Session` initializes lazily only when a BitTorrent or magnet task runs, and tears down automatically after 15 seconds with zero active BT tasks to restore ultra-low idle RAM.
- **Full BT Workflow**: Supports `magnet:?` links, local `.torrent` files, DHT peer discovery, pause/resume/remove, live peers / seeders / upload speed telemetry, custom listen port & upload rate limits, and optional post-completion seeding (off by default).

### 4. Native Aria2 JSON-RPC 2.0 Compatibility (`purrdl-rpc`)
- Drop-in compatibility with **Aria2 Explorer**, **AriaNg**, Tampermonkey scripts, and other Aria2 browser extensions.
- Supports **HTTP POST** (single & batch), **HTTP GET** (Base64 params), **WebSocket** (real-time lifecycle notifications), `aria2.addTorrent` / magnet pushes, and `token:<secret>` authentication.

### 5. Cross-Platform Standalone CLI `pdl` (`purrdl-cli`)
- **Zero-GUI, Cross-Platform Binary**: Pure console binary (`pdl.exe` on Windows, `pdl` on Linux/macOS) at just **7.48 MB**, with native TTY multi-progress bars, exit codes, and `--json` output for scripting.
- **Direct Mode + Crash-Safe Resume**: `pdl <URL | magnet:? | file.torrent>` runs `purrdl-core` directly in the terminal with its own `purrdl-cli.redb` (falling back seamlessly to an ephemeral DB when multiple terminals run concurrently). Pressing `Ctrl+C` flushes durable checkpoints for automatic resume on the next run.
- **Background Daemon Integration**: Pass `-D`/`--daemon` to push tasks straight to the running tray daemon via lock-free RPC endpoint discovery, or manage the queue with `pdl status [--watch]`, `pause`, `resume`, `rm` (supports GID prefixes), and `purge`.

---

## Architecture Overview

```mermaid
flowchart LR
    subgraph Daemon["Headless Daemon purrdl.exe (No GPUI / No D3D11)"]
        Tray["Native Win32 Tray Loop"]
        Core["purrdl-core Heuristic Engine\n(2-thread Tokio + 2 MiB redb)"]
        Rpc["purrdl-rpc\nAria2 JSON-RPC 2.0"]
        IpcSrv["Local NDJSON IPC\n(127.0.0.1:0 + Random Token)"]
        Tray --> Core
        Rpc --> Core
        IpcSrv <--> Core
    end

    subgraph UI["On-Demand UI Process purrdl.exe --ui"]
        GPUI["GPUI Frameless Window\n(30s Hide Grace Auto-Exit)"]
        IpcCli["Zero-Tokio TcpStream Client"]
        GPUI <--> IpcCli
    end

    Ext["Browser Extensions / AriaNg"] <-->|"HTTP / WS :6800"| Rpc
    Tray -.->|"On-Demand Spawn / 10ms Wake"| UI
    IpcCli <-->|"Bootstrap + Live Snapshot Push"| IpcSrv
```

### Workspace Layout

```text
PurrDL/
├── crates/
│   ├── purrdl-core/          # Multi-threaded download engine
│   │   ├── src/bt/           # On-demand lazy BitTorrent / Magnet engine (librqbit)
│   │   ├── src/engine/       # Task scheduler, zero-idle broadcaster, heap compaction
│   │   ├── src/worker/       # Probing, segment work-stealing pool, mirror pool, heuristics, transfer
│   │   ├── src/storage.rs    # Crash-safe redb persistence (tasks, config, host profiles)
│   │   ├── src/writer.rs     # Lock-free positional writer & NTFS sparse preallocation
│   │   └── src/limiter.rs    # Live-reconfigurable token-bucket rate limiter
│   ├── purrdl-rpc/           # Aria2 JSON-RPC 2.0 server (HTTP / GET / WebSocket)
│   ├── purrdl-cli/           # Cross-platform standalone CLI `pdl` (direct + daemon RPC)
│   └── purrdl-gui/           # Single-binary dual-mode app (daemon + GPUI frontend)
│       ├── src/daemon.rs     # Headless Win32 tray daemon & child UI lifecycle
│       ├── src/notify.rs     # Native Win32 notifications & click-to-open handler
│       ├── src/autostart.rs  # Windows login auto-start registry sync
│       ├── src/ipc/          # Authenticated loopback NDJSON server & zero-Tokio client
│       ├── src/ui/           # Custom titlebar, task cards, new-task dialog, lazy settings view
│       └── src/win32_window.rs # Win32 hide/show/focus, HICON & .torrent file picker
├── docs/preview.png
├── Cargo.toml
└── rust-toolchain.toml
```

---

## Aria2 JSON-RPC 2.0 Integration

1. PurrDL listens on `http://127.0.0.1:6800/jsonrpc` by default (configurable in Settings, including optional RPC Secret).
2. Point **Aria2 Explorer** or **AriaNg** to that URL to intercept browser downloads seamlessly.
3. Quick push test via PowerShell:
   ```powershell
   Invoke-RestMethod -Method Post -Uri http://127.0.0.1:6800/jsonrpc `
     -ContentType "application/json" `
     -Body '{"jsonrpc":"2.0","id":"1","method":"aria2.addUri","params":[["https://mirrors.tuna.tsinghua.edu.cn/speedtest/100mb.bin"]]}'
   ```

<details>
<summary>23 Supported Aria2 JSON-RPC Methods</summary>

- Task Control: `aria2.addUri` (including `magnet:?`), `aria2.addTorrent`, `aria2.pause`, `aria2.forcePause`, `aria2.pauseAll`, `aria2.forcePauseAll`, `aria2.unpause`, `aria2.unpauseAll`, `aria2.remove`, `aria2.forceRemove`
- Status Queries: `aria2.tellStatus`, `aria2.tellActive`, `aria2.tellWaiting`, `aria2.tellStopped` (supports `keys` filtering, negative `offset`, and BT `infoHash`/`bittorrent`/`uploadSpeed`), `aria2.getGlobalStat`
- History Cleanup: `aria2.purgeDownloadResult`, `aria2.removeDownloadResult`
- Config & Metadata: `aria2.getGlobalOption`, `aria2.changeGlobalOption`, `aria2.getVersion`, `aria2.getSessionInfo`
- System Batching: `system.multicall`, `system.listMethods`

</details>

---

## CLI Quick Reference (`pdl`)

```powershell
# Direct download (heuristic multi-threaded by default; supports HTTP/HTTPS, magnet:?, .torrent)
pdl https://mirrors.tuna.tsinghua.edu.cn/speedtest/100mb.bin
pdl "magnet:?xt=urn:btih:..." ./ubuntu.torrent -d D:\Downloads

# Concurrency tuning, rate limit, headers/cookies, proxy control, auto-retries & conflict policy (default skip)
pdl https://example.com/file.iso -o custom.iso --max-splits 8 --limit 5M -A wget -b "sid=1" --retries 3 --timeout 20 -f
pdl https://internal.example/pkg.zip --no-proxy --no-resume
pdl -i urls.txt -j 4 --rename --json   # urls.txt supports aria2-style indented dir/out/referer/header options

# Push to running background daemon & manage queue (auto-discovers RPC port & secret)
pdl https://example.com/file.iso -D
pdl status --watch
pdl pause <gid-prefix|all>
pdl resume <gid-prefix|all>
pdl rm <gid-prefix>
```

---

## Getting Started & Building from Source

### Prerequisites
- **Rust Nightly** (pinned automatically via [rust-toolchain.toml](rust-toolchain.toml) for Rust Edition 2024)
- **Windows 10 / 11** with **Windows SDK** (for compiling `gpui-pre-windows` HLSL shaders)

### Commands

```powershell
# Run in development mode
cargo run -p purrdl-gui

# Build optimized single-file release binaries (outputs: target\release\purrdl.exe & pdl.exe)
cargo build --release -p purrdl-gui -p purrdl-cli

# Strict Clippy check
cargo clippy --workspace --all-targets -- -D warnings

# Run all unit & integration tests (27 tests)
cargo test --workspace
```

---

## CLI Flags & Environment Variables

| Flag / Env Var | Default | Description |
| :--- | :--- | :--- |
| `--minimized` | Off | Start headless directly in the system tray without opening the UI window (ideal for auto-start) |
| `PURRDL_UI_GRACE_SECS` | `30` | Warm-reopen grace period (in seconds) after closing to tray; set `0` to exit `--ui` immediately |
| `RUST_LOG` | `info` (`warn` for GPUI) | Override log filter, e.g., `RUST_LOG=purrdl_core=debug` |

---

## License

Licensed under the **[GNU General Public License v3.0 or later (GPL-3.0-or-later)](LICENSE)**.
