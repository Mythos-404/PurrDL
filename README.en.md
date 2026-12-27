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

## Installation

Download x64 builds from [GitHub Releases](https://github.com/Mythos-404/PurrDL/releases).

- **Windows setup (NSIS)**: Run `*-setup.exe` to install the desktop app and CLI for the current user. Setup adds the install directory to your user `PATH` by default. The uninstaller removes the binaries, shortcuts, `PATH` entry, and PurrDL’s file associations.
- **Windows portable**: Extract the `.zip` and run `purrdl.exe` (desktop) or `pdl.exe` (CLI). No installation required.
- **Scoop**: From the repository root, run `scoop install .\packaging\scoop\purrdl.json` using the [Scoop manifest](packaging/scoop/purrdl.json).
- **WinGet**: With local manifests enabled, run `winget install --manifest <dir>` on the `PurrDL.PurrDL` YAML files from the [Windows release workflow](https://github.com/Mythos-404/PurrDL/actions/workflows/release.yml) artifact. Use these instead of the [source templates](packaging/winget/), which lack the installer hash.
- **Linux CLI**: Extract `pdl-*-x86_64-unknown-linux-gnu.tar.gz` and put `pdl` in a directory on your `PATH`, such as `~/.local/bin`.

---

## Key Features

### 1. Three-Layer Heuristic Multi-Threaded Engine (`purrdl-core`)
- **Size-Aware Concurrency Ceiling**: Automatically caps connections by file size (`< 1 MB` → 1, `1–8 MB` → up to 4, `8–64 MB` → up to 8, `64–256 MB` → up to 16, `≥ 256 MB` → up to 32), with manual fixed-thread override available in both the new-task dialog and Settings.
- **Marginal-Gain Probing & Auto-Brake**: Ramps workers every `350 ms` and automatically brakes upon bandwidth saturation (`< 10%` consecutive gain), configured speed limits, or HTTP `429` / `503` responses.
- **Per-Host Profile Learning**: Persists optimal concurrency and `429` rate-limit ceilings per host in `redb` so subsequent downloads warm-start safely without triggering rate limits (viewable & clearable in Settings).
- **High-Throughput Transfer Pipeline**:
  - Single shared HTTP/1.1 client per task (independent TCP sockets per worker to bypass HTTP/2 single-connection bottlenecks without duplicating `rustls` root stores);
  - Lock-free dual-cursor work-stealing `SegmentPool` + slow/zombie connection kick-out + Tail Hedged Requests for stalled final chunks;
  - Add or remove mirrors during a download. `MirrorPool` weights sources by EWMA throughput and applies exponential cooldowns to failing mirrors.
- **Disk space & integrity**: Checks free space on the destination volume before preallocating a sparse file (`FSCTL_SET_SPARSE` on NTFS). Writes use reusable 512 KiB buffers with 2-second checkpoints. If a checksum is supplied, the engine streams the finished file through SHA-256, SHA-1, or MD5 and deletes it on mismatch.
- **Retries & URL renewal**: Failed tasks retry automatically with backoff. If a presigned URL expires, use **Refresh URL** to supply a new link to the same file. Segment cursors in `.purrdl` survive even if the `ETag` changes.
- **Categories & bandwidth**: PurrDL automatically groups files by extension into **Archives**, **Programs**, **Videos**, **Music**, or **Documents**. Adjust global and per-task speed limits live or schedule separate daytime and nighttime limits.

### 2. Native GPUI Desktop & Windows Integration (`purrdl-gui`)
- **On-demand UI**: The Win32 tray daemon starts without GPUI, Direct3D 11, or DirectWrite and spawns `purrdl.exe --ui` as needed. Closing to the tray pauses rendering. Reopen within 30 seconds for a **10 ms** restore; after that, the UI exits to free graphics memory. A cold reopen restores window size and position.
- **Single instance**: `purrdl.exe <URL | magnet:? | file.torrent>` uses `ipc-endpoint.json` to wake the existing instance and forward arguments even when JSON-RPC is disabled. Settings offers one-click `.torrent` and `magnet:` associations under `HKCU\Software\Classes` and silent `--minimized` login startup via `HKCU\...\Run`.
- **Large queues**: The virtualized `uniform_list` scrolls smoothly with 2,000+ tasks. After the initial snapshot, IPC `Tick` messages carry only active-task changes every 250 ms. Search live with `Ctrl+F` or choose from five sort orders.
- **New Task**: `Ctrl+N` opens the dialog, `Ctrl+V` fills in a URL or magnet link from the clipboard, and `Esc` dismisses it. Drop a `.torrent` into the window or use the file picker, choose a destination with the native Win32 folder picker, and expand advanced options as needed.
- **Task Details dialog**: Inspect segment progress and live throughput per mirror, refresh a URL, reorder the queue, or change a task’s speed limit without stopping it.
- **Safe removal**: The confirmation dialog keeps local files unless you opt in to deletion. `Shift+Click` on Remove skips the dialog and removes only the record.
- **Windows shell**: The PE embeds a multi-resolution, anti-aliased `.ico` and `VERSIONINFO`. The frameless window supports **System / Dark / Light** themes, and `ITaskbarList3` shows progress on the Windows taskbar.
- **Tray & notifications**: Check live transfer speeds, adjust the speed limit, or choose a post-completion action (**Quit / Sleep / Shutdown**) from the tray submenus. The daemon sends native notifications via `Shell_NotifyIconW(NIF_INFO)` even with the UI closed. Click actions run in FIFO order: completion reveals the file; incoming tasks and errors open the window.

### 3. On-Demand Lazy BitTorrent / Magnet Engine (`librqbit`)
- **Fast resume, low idle memory**: `librqbit::Session` starts on demand and unloads automatically after 15 seconds without active BT tasks. Lightweight resume data stays on disk.
- **File selection**: Preview a multi-file `.torrent` as a tree in New Task and select only the files you want (`select-file`). The magnet parser recognizes both BTv1 (`btih`) and BTv2 (`btmh`) links.
- **Peers & trackers**: Use DHT, apply a public tracker preset in one click, or supply a custom list via `bt-tracker`. Monitor peers, seeders, and upload speed; configure the listen port and upload limit. Pause, resume, or remove tasks at any time. Seeding after completion is off by default.

### 4. Native Aria2 JSON-RPC 2.0 Compatibility (`purrdl-rpc`)
- Drop-in compatibility with **Aria2 Explorer**, **AriaNg**, Tampermonkey scripts, and other Aria2 browser extensions.
- Supports **HTTP POST** (single & batch), **HTTP GET** (Base64 params), **WebSocket** (real-time lifecycle notifications), `aria2.addTorrent` / magnet pushes, and `token:<secret>` authentication.

### 5. Cross-Platform Standalone CLI `pdl` (`purrdl-cli`)
- **Zero-GUI, Cross-Platform Binary**: Pure console binary (`pdl.exe` on Windows, `pdl` on Linux/macOS) at just **7.48 MB**, with native TTY multi-progress bars, exit codes, and `--json` output for scripting.
- **Direct Mode + Crash-Safe Resume**: `pdl <URL | magnet:? | file.torrent>` runs `purrdl-core` directly in the terminal with its own `purrdl-cli.redb` (falling back seamlessly to an ephemeral DB when multiple terminals run concurrently). Pressing `Ctrl+C` flushes durable checkpoints for automatic resume on the next run.
- **Background daemon**: `-D`/`--daemon` discovers the tray daemon’s RPC endpoint and secret via `rpc-endpoint.json`. Use `pdl status [--watch]`, `info`, `pause`, `resume`, `rm`, and `purge` to manage its queue. GID prefixes are supported.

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
    IpcCli <-->|"Bootstrap + 250 ms Tick deltas"| IpcSrv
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
├── packaging/                # NSIS installer, Scoop and WinGet manifests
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

For the methods available in a running instance, call `system.listMethods`.

<details>
<summary>35 supported JSON-RPC methods (excluding discovery)</summary>

- **Sources & queue**: `aria2.addUri` (including `magnet:?`), `aria2.addTorrent`, `aria2.changeUri`, `aria2.changePosition`
- **Task control**: `aria2.pause`, `aria2.forcePause`, `aria2.pauseAll`, `aria2.forcePauseAll`, `aria2.unpause`, `aria2.unpauseAll`, `aria2.remove`, `aria2.forceRemove`
- **Status**: `aria2.tellStatus`, `aria2.tellActive`, `aria2.tellWaiting`, `aria2.tellStopped`, `aria2.getGlobalStat`. The `tell*` methods support `keys` filtering and BT fields such as `infoHash`, `bittorrent`, and `uploadSpeed`. Paged queries accept negative `offset` values.
- **AriaNg task details**: `aria2.getFiles`, `aria2.getUris`, `aria2.getServers`, `aria2.getPeers`
- **Task & global options**: `aria2.getOption`, `aria2.changeOption`, `aria2.getGlobalOption`, `aria2.changeGlobalOption`
- **History**: `aria2.purgeDownloadResult`, `aria2.removeDownloadResult`
- **Version & session**: `aria2.getVersion`, `aria2.getSessionInfo`, `aria2.saveSession`, `aria2.shutdown`, `aria2.forceShutdown`
- **Batching**: `system.multicall`
- **PurrDL extensions**: `purrdl.removeTask` (optionally delete local files), `purrdl.refreshUrl` (replace an expired link without losing progress)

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

# $checksum is the checksum published for this file. Torrent file indices start at 1.
pdl https://example.com/image.iso --checksum "$checksum"
pdl .\collection.torrent --select-file "1,3-5" --bt-tracker "https://tracker.example.org/announce"

# Stream a Scoop-compatible manifest from stdin (-i -). Indent options below each source.
@"
https://example.com/image.iso
  checksum=$checksum
.\collection.torrent
  select-file=1,3-5
"@ | pdl -i -

# Submit to the tray daemon and watch its queue
pdl https://example.com/file.iso -D
pdl status --watch
```

Use a GID or its unique prefix from `pdl status`. Shell completion generation does not require the daemon.

```text
pdl info <gid>                 # Show task details
pdl pause <gid|all>
pdl resume <gid|all>
pdl rm <gid>                   # Remove the record, keep local files
pdl rm <gid> -F                # --delete-files: also delete local files
pdl purge                      # Clear stopped-task history
pdl completions <powershell|bash|zsh|fish|elvish>  # Print a completion script
```

---

## Getting Started & Building from Source

### Prerequisites
- **Rust Nightly** (pinned automatically via [rust-toolchain.toml](rust-toolchain.toml) for Rust Edition 2024)
- **Windows 10 / 11** with **Windows SDK** for the desktop app (to compile `gpui-pre-windows` HLSL shaders). On Linux, build only the CLI with `cargo build --release -p purrdl-cli`.

### Commands

```powershell
# Run in development mode
cargo run -p purrdl-gui

# Build optimized single-file release binaries (outputs: target\release\purrdl.exe & pdl.exe)
cargo build --release -p purrdl-gui -p purrdl-cli

# Strict Clippy check
cargo clippy --workspace --all-targets -- -D warnings

# Run all unit & integration tests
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
