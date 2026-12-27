# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.5.0](https://github.com/Mythos-404/PurrDL/compare/v0.4.0...v0.5.0) - 2026-12-27

### Added

- *(gui)* add virtualized list, task detail drawer, advanced dialog, collapsible sidebar, and Win32 integrations

## [0.4.0](https://github.com/Mythos-404/PurrDL/compare/v0.3.0...v0.4.0) - 2026-12-06

### Added

- *(cli)* add `--no-proxy`, `--timeout`, `--retries`, `--retry-wait`, `--max-splits`, `--no-resume`, `-b/--cookie`, curl-style short flags (`-A`/`-e`/`-x`), and aria2-style indented per-URL options (`dir`/`out`/`referer`/`header`/`user-agent`/`splits`) in `-i/--input-file`
- *(core)* support per-task `no_proxy` bypass and timeout-coupled connect deadline in `build_http_client`

## [0.3.0](https://github.com/Mythos-404/PurrDL/compare/v0.2.0...v0.3.0) - 2026-12-05

### Added

- *(cli)* add standalone cross-platform `pdl` CLI with direct downloads, marquee filename scrolling, inverted status badges, orphan checkpoint pruning, and daemon RPC control
- *(core)* add engine-level `FileConflictPolicy` (`Skip` / `Rename` / `Overwrite`), shared formatting helpers, and lock-free `rpc-endpoint.json` discovery
- *(rpc)* wire Aria2 `allow-overwrite` / `auto-file-renaming` options and skipped task completion events
- *(gui)* add file conflict policy selector in settings, skipped-file tray notifications, and RPC endpoint metadata sync

### Other

- *(ci)* bundle `pdl.exe` in Windows release archive and publish standalone Linux x64 CLI tarball

## [0.2.0](https://github.com/Mythos-404/PurrDL/compare/v0.1.0...v0.2.0) - 2026-12-02

### Added

- *(ui)* add BitTorrent dialog/cards, notification and auto-start settings
- *(gui)* add Win32 clickable notifications, auto-start, and BT IPC

### Other

- derive runtime version strings from CARGO_PKG_VERSION
