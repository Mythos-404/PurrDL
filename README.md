<div align="center">

# PurrDL

**基于 Rust + GPUI 的极低后台占用多线程下载器，原生兼容 Aria2 JSON-RPC 2.0**

简体中文 | [English](README.en.md)

[![CI](https://github.com/Mythos-404/PurrDL/actions/workflows/ci.yml/badge.svg)](https://github.com/Mythos-404/PurrDL/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024%20(Nightly)-orange.svg)](https://www.rust-lang.org/)
[![UI](https://img.shields.io/badge/UI-GPUI%20(gpui--kit)-6366f1.svg)](https://gpui-kit.com/)
[![RPC](https://img.shields.io/badge/RPC-Aria2%20JSON--RPC%202.0-10b981.svg)](#aria2-json-rpc-20-接入指南)
[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)

![PurrDL 界面预览](docs/preview.png)

</div>

---

## 为什么选择 PurrDL？

传统 Electron / WebView 下载器常驻后台动辄占用 150–300 MB 内存；单进程 GPU 框架在关闭窗口后也会将 D3D11 / 显卡驱动与上百条线程长期留在内存里。

**PurrDL 采用单二进制双模式架构**，在提供原生 GPUI 现代界面与最高 32 线程启发式高速下载的同时，将长期后台待机开销压到极致：

### Windows 11 Release 实测数据（`purrdl.exe`）

| 指标 | 实测值 | 说明 |
| :--- | ---: | :--- |
| **深度后台待机内存（Private Commit）** | **~4.6 MB** | 关窗超过 30 秒自动退出 UI 子进程，GPU 驱动与空闲 BT 引擎完全卸载 |
| **后台工作集（Working Set）** | **~16.9 MB** | 含 Windows 系统共享只读 DLL 页 |
| **后台常驻线程数** | **6** | 原生 Win32 托盘消息循环 + 2 线程 Tokio，空闲 0% CPU |
| **热重开窗口耗时（关窗 30 秒内）** | **10 ms** | 隐藏宽限期内直接 `SW_SHOW` 瞬时恢复 |
| **冷重开窗口耗时（深度休眠后）** | **231 ms** | 单次 `Bootstrap` IPC + 并行事件流拉起 |
| **单文件 Release 体积** | **17.96 MB / 7.48 MB** | 桌面端 `purrdl.exe` 17.96 MB；独立 CLI `pdl.exe` 仅 **7.48 MB**（含完整 HTTP + BT/DHT） |

---

## 核心特性

### 1. 三层启发式多线程下载引擎（`purrdl-core`）
- **体积自适应并发上限**：自动按文件大小收敛并发（`< 1 MB` 1 线程、`1–8 MB` 最高 4、`8–64 MB` 最高 8、`64–256 MB` 最高 16、`≥ 256 MB` 最高 32），也支持在新建任务弹窗与设置中手动指定固定线程数。
- **边际吞吐探测 & 自动刹车**：每 `350 ms` 渐进爬坡，当带宽饱和（连续增幅 `< 10%`）、触及限速或收到 `429` / `503` 时自动锁定并发，不再盲目压垮源站。
- **域名画像持久化记忆**：基于 `redb` 记录各域名历史最优并发与 `429` 安全上限，同域名再次下载自动热启动或规避限流，可在设置页一键查看与清空。
- **高吞吐无损传输**：
  - 单任务共享 HTTP/1.1 连接池（规避 HTTP/2 单 TCP 拥塞窗口瓶颈，同时避免重复构建 TLS 根证书库）；
  - 双游标无竞态分片窃取（Work-Stealing）+ 僵尸连接踢出 + 尾段对冲抢跑（Tail Hedging）；
  - 多镜像源 EWMA 吞吐自适应调度与死源指数冷却；
  - Windows NTFS 稀疏文件预分配（`FSCTL_SET_SPARSE`）+ 512 KiB 写缓冲零过冲复用 + 崩溃安全 2 秒批量断点落盘；
  - 全局与单任务令牌桶限速支持运行时热更新。

### 2. 原生 GPUI 桌面界面、系统通知与自启动（`purrdl-gui`）
- **单二进制双模式**：默认以纯 Win32 托盘守护模式常驻（不初始化 GPUI / Direct3D 11 / DirectWrite），打开界面时按需派生 `purrdl.exe --ui` 子进程。
- **30 秒热重开宽限期**：点击 `×` 最小化到托盘后瞬间隐藏并暂停离屏渲染，30 秒内重开仅需 **10 ms**；超时自动退出 UI 子进程，由系统 100% 回收全部图形内存与线程。
- **零依赖原生系统通知**：由后台守护进程直接通过 Win32 `Shell_NotifyIconW(NIF_INFO)` 推送 Windows 10/11 原生下载完成 / 远程推送 / 失败通知（关窗后后台依然生效，无需写入开始菜单快捷方式）；点击下载完成通知可直接打开下载目录并定位文件，点击推送/失败通知可唤起主窗口。
- **一键开机自启动**：设置页支持一键开关 Windows 登录静默自启动（写入当前用户 `HKCU\...\Run`，附带 `--minimized` 静默驻留托盘）。
- **现代交互体验**：自定义无边框标题栏、深/浅色主题一键切换、多段并发可视化进度条、剪贴板 HTTP / `magnet:?` 自动识别、原生 `.torrent` 文件选择对话框与零轮询系统托盘菜单。

### 3. 按需惰性加载 BitTorrent / 磁力引擎（`librqbit`）
- **零空载代价**：仅在启动磁力链或 `.torrent` 任务时才惰性初始化 BT 会话，无活跃 BT 任务超过 15 秒后自动停止 DHT/Peer 会话并触发堆紧缩，回归极低后台内存。
- **完整 BT 体验**：支持 `magnet:?` 磁力链、本地 `.torrent` 种子文件、DHT 分布式网络、暂停/续传/删除、实时 Peers / 做种数 / 上传速率展示、监听端口与上传限速设置，默认下载完成后自动停止做种（可在设置中按需开启持续做种）。

### 4. Aria2 JSON-RPC 2.0 原生兼容（`purrdl-rpc`）
- 无缝对接 **Aria2 Explorer**、**AriaNg**、油猴脚本等浏览器插件与第三方客户端。
- 同时支持 **HTTP POST**（单条 / 批量）、**HTTP GET**（Base64 参数）、**WebSocket**（实时生命周期事件推送）、`aria2.addTorrent` / 磁力推送与 `token:<secret>` 鉴权。

### 5. 跨平台独立命令行下载器 `pdl`（`purrdl-cli`）
- **零 GUI 依赖、跨平台可用**：独立控制台二进制（Windows `pdl.exe` / Linux `pdl`），体积仅 **7.48 MB**，完美支持终端进度条、管道重定向、退出码与 `--json` 脚本输出。
- **独立直连 + 断点续传**：`pdl <URL | magnet:? | file.torrent>` 直接调用 `purrdl-core` 前台高速下载，内置独立 `purrdl-cli.redb`（多终端并发自动平滑降级临时库，绝不与托盘守护进程冲突），按 `Ctrl+C` 优雅保存断点、重跑自动续传。
- **后台守护进程联动**：支持 `-D/--daemon` 自动无锁发现本地 `purrdl.exe` 端口与密钥一键推送后台下载，以及 `pdl status [--watch]`、`pause`、`resume`、`rm`（支持 GID 前缀匹配）、`purge` 队列管理。

---

## 架构总览

```mermaid
flowchart LR
    subgraph Daemon["守护进程 purrdl.exe（无 GPUI / 无 D3D11）"]
        Tray["原生 Win32 托盘循环"]
        Core["purrdl-core 启发式引擎\n(2-thread Tokio + 2 MiB redb)"]
        Rpc["purrdl-rpc\nAria2 JSON-RPC 2.0"]
        IpcSrv["本机 NDJSON IPC\n(127.0.0.1:0 + 随机 Token)"]
        Tray --> Core
        Rpc --> Core
        IpcSrv <--> Core
    end

    subgraph UI["按需 UI 子进程 purrdl.exe --ui"]
        GPUI["GPUI 无边框界面\n(30s 隐藏宽限期自动退出)"]
        IpcCli["零 Tokio TcpStream 客户端"]
        GPUI <--> IpcCli
    end

    Ext["浏览器插件 / AriaNg"] <-->|"HTTP / WS :6800"| Rpc
    Tray -.->|"按需派生 / 10ms 唤醒"| UI
    IpcCli <-->|"Bootstrap + 实时快照推送"| IpcSrv
```

### Workspace 结构

```text
PurrDL/
├── crates/
│   ├── purrdl-core/          # 下载核心引擎
│   │   ├── src/bt/           # 按需惰性 BitTorrent / 磁力引擎（librqbit）
│   │   ├── src/engine/       # 调度队列、事件广播与堆紧缩
│   │   ├── src/worker/       # 探测、分片窃取池、多镜像调度、启发式学习、分段/对冲传输
│   │   ├── src/storage.rs    # redb 崩溃安全持久化（任务、配置、域名画像）
│   │   ├── src/writer.rs     # 无锁定位写盘与 NTFS 稀疏预分配
│   │   └── src/limiter.rs    # 可热更新令牌桶限速器
│   ├── purrdl-rpc/           # Aria2 JSON-RPC 2.0 服务端（HTTP / GET / WebSocket）
│   ├── purrdl-cli/           # 跨平台独立命令行工具 pdl（直连下载 + 后台 RPC 管理）
│   └── purrdl-gui/           # 单二进制双模式入口（守护进程 + GPUI 前端）
│       ├── src/daemon.rs     # 无头 Win32 托盘守护进程与子进程管理
│       ├── src/notify.rs     # 原生 Win32 系统通知与点击跳转（SetWindowSubclass）
│       ├── src/autostart.rs  # Windows 登录自启动注册表同步
│       ├── src/ipc/          # 鉴权本机 NDJSON IPC 服务端与零 Tokio 客户端
│       ├── src/ui/           # 无边框标题栏、任务卡片、新建弹窗、懒加载设置页
│       └── src/win32_window.rs # Win32 显隐、置顶、图标与 .torrent 文件选择器
├── docs/preview.png
├── Cargo.toml
└── rust-toolchain.toml
```

---

## Aria2 JSON-RPC 2.0 接入指南

1. 启动 PurrDL 后，默认监听 `http://127.0.0.1:6800/jsonrpc`（可在「偏好设置」中开关、修改端口或设置 RPC Secret）。
2. 在 **Aria2 Explorer** / **AriaNg** 中填入上述 RPC 地址即可自动接管浏览器下载。
3. 命令行快速推送测试（PowerShell）：
   ```powershell
   Invoke-RestMethod -Method Post -Uri http://127.0.0.1:6800/jsonrpc `
     -ContentType "application/json" `
     -Body '{"jsonrpc":"2.0","id":"1","method":"aria2.addUri","params":[["https://mirrors.tuna.tsinghua.edu.cn/speedtest/100mb.bin"]]}'
   ```

<details>
<summary>已支持的 23 个 Aria2 JSON-RPC 方法</summary>

- 任务控制：`aria2.addUri`（含 `magnet:?`）、`aria2.addTorrent`、`aria2.pause`、`aria2.forcePause`、`aria2.pauseAll`、`aria2.forcePauseAll`、`aria2.unpause`、`aria2.unpauseAll`、`aria2.remove`、`aria2.forceRemove`
- 状态查询：`aria2.tellStatus`、`aria2.tellActive`、`aria2.tellWaiting`、`aria2.tellStopped`（支持 `keys` 过滤、负数 `offset` 与 BT `infoHash`/`bittorrent`/`uploadSpeed`）、`aria2.getGlobalStat`
- 历史清理：`aria2.purgeDownloadResult`、`aria2.removeDownloadResult`
- 配置与元信息：`aria2.getGlobalOption`、`aria2.changeGlobalOption`、`aria2.getVersion`、`aria2.getSessionInfo`
- 系统批处理：`system.multicall`、`system.listMethods`

</details>

---

## 命令行工具 `pdl` 速查

```powershell
# 前台直连下载（默认三层启发式多线程；支持 HTTP/HTTPS、magnet:?、本地 .torrent）
pdl https://mirrors.tuna.tsinghua.edu.cn/speedtest/100mb.bin
pdl "magnet:?xt=urn:btih:..." ./ubuntu.torrent -d D:\Downloads

# 并发调优、限速、请求头/Cookie、代理控制、自动重试与同名策略（默认跳过；-f 覆盖，--rename 重命名）
pdl https://example.com/file.iso -o custom.iso --max-splits 8 --limit 5M -A wget -b "sid=1" --retries 3 --timeout 20 -f
pdl https://internal.example/pkg.zip --no-proxy --no-resume
pdl -i urls.txt -j 4 --rename --json   # urls.txt 支持 aria2 缩进式 dir/out/referer/header 局部选项

# 推送至后台托盘守护进程 & 终端队列管理（自动发现端口与 RPC Secret）
pdl https://example.com/file.iso -D
pdl status --watch
pdl pause <gid前缀|all>
pdl resume <gid前缀|all>
pdl rm <gid前缀>
```

---

## 快速开始与源码构建

### 环境要求
- **Rust Nightly**（已通过 [rust-toolchain.toml](rust-toolchain.toml) 自动固定，支持 Rust Edition 2024）
- **Windows 10 / 11** 与 **Windows SDK**（编译 `gpui-pre-windows` HLSL 着色器所需）

### 常用命令

```powershell
# 开发模式运行
cargo run -p purrdl-gui

# 编译优化后的单文件 Release 版本（产物：target\release\purrdl.exe + pdl.exe）
cargo build --release -p purrdl-gui -p purrdl-cli

# 严格 Clippy 静态检查
cargo clippy --workspace --all-targets -- -D warnings

# 运行全部单元与集成测试（27 项）
cargo test --workspace
```

---

## 命令行参数与环境变量

| 参数 / 环境变量 | 默认值 | 说明 |
| :--- | :--- | :--- |
| `--minimized` | 关闭 | 以纯后台守护模式静默启动到系统托盘（适合开机自启） |
| `PURRDL_UI_GRACE_SECS` | `30` | 关窗最小化到托盘后的热重开宽限秒数；设为 `0` 则关窗立即退出 UI 子进程 |
| `RUST_LOG` | `info`（GPUI 为 `warn`） | 自定义日志过滤级别，例如 `RUST_LOG=purrdl_core=debug` |

---

## 开源协议

本项目基于 **[GNU General Public License v3.0 or later (GPL-3.0-or-later)](LICENSE)** 开源发布。
