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

## 安装

从 [GitHub Releases](https://github.com/Mythos-404/PurrDL/releases) 下载适用于 Windows 或 Linux 的 x64 版本。

- **Windows 安装版（NSIS）**：运行 `*-setup.exe`，为当前用户安装桌面端与 CLI。安装程序默认将安装目录加入用户 `PATH`，卸载时会清理程序文件、快捷方式、`PATH` 条目及 PurrDL 的文件关联。
- **Windows 便携版**：解压 `.zip` 后直接运行 `purrdl.exe`（桌面端）或 `pdl.exe`（命令行），无需安装。
- **Scoop**：在仓库根目录运行 `scoop install .\packaging\scoop\purrdl.json`，使用仓库内的 [Scoop 清单](packaging/scoop/purrdl.json) 安装。
- **WinGet**：启用本地清单后，从 [Windows 发布工作流](https://github.com/Mythos-404/PurrDL/actions/workflows/release.yml) 的构建产物中提取 `PurrDL.PurrDL` 的 YAML 文件，执行 `winget install --manifest <清单目录>`。仓库中的[清单模板](packaging/winget/) 不含实际安装包的哈希值。
- **Linux 命令行版**：解压 `pdl-*-x86_64-unknown-linux-gnu.tar.gz`，将 `pdl` 放入 `PATH` 中的目录，例如 `~/.local/bin`。

---

## 核心特性

### 1. 三层启发式多线程下载引擎（`purrdl-core`）
- **体积自适应并发上限**：自动按文件大小收敛并发（`< 1 MB` 1 线程、`1–8 MB` 最高 4、`8–64 MB` 最高 8、`64–256 MB` 最高 16、`≥ 256 MB` 最高 32），也支持在新建任务弹窗与设置中手动指定固定线程数。
- **边际吞吐探测 & 自动刹车**：每 `350 ms` 渐进爬坡，当带宽饱和（连续增幅 `< 10%`）、触及限速或收到 `429` / `503` 时自动锁定并发，不再盲目压垮源站。
- **域名画像持久化记忆**：基于 `redb` 记录各域名历史最优并发与 `429` 安全上限，同域名再次下载自动热启动或规避限流，可在设置页一键查看与清空。
- **高吞吐无损传输**：
  - 单任务共享 HTTP/1.1 连接池（规避 HTTP/2 单 TCP 拥塞窗口瓶颈，同时避免重复构建 TLS 根证书库）；
  - 双游标无竞态分片窃取（Work-Stealing）+ 僵尸连接踢出 + 尾段对冲抢跑（Tail Hedging）；
  - 下载中可随时增删镜像，`MirrorPool` 按 EWMA 吞吐量分配负载，对失败的镜像采用指数冷却。
- **磁盘空间与完整性校验**：预分配稀疏文件前检查目标卷的可用空间（NTFS 使用 `FSCTL_SET_SPARSE`），复用 512 KiB 写缓冲，每 2 秒批量保存断点。指定校验值后，下载完成时流式读取文件，使用 SHA-256、SHA-1 或 MD5 校验，不匹配则删除损坏的文件。
- **自动重试与刷新链接**：任务失败后自动退避重试。预签名链接过期时，用「刷新链接」（**Refresh URL**）替换为同一文件的新地址，即使 `ETag` 发生变化也会保留 `.purrdl` 中各分片的续传游标。
- **自动分类与分时限速**：按扩展名自动归入压缩包（Archives）、程序（Programs）、视频（Videos）、音乐（Music）或文档（Documents）。全局与单任务令牌桶限速均可实时调整，也可按白天、夜间设置不同的带宽上限。

### 2. 原生 GPUI 桌面界面与 Windows 集成（`purrdl-gui`）
- **按需启动界面**：Win32 托盘守护进程不初始化 GPUI、Direct3D 11 或 DirectWrite，仅在需要时派生 `purrdl.exe --ui`。关窗到托盘即暂停渲染，30 秒内重开仅需 **10 ms**；超时后 UI 子进程退出，释放图形内存。冷启动时恢复上次的窗口大小与位置。
- **单实例唤醒**：`purrdl.exe <URL | magnet:? | file.torrent>` 通过 `ipc-endpoint.json` 唤醒已有实例并转发参数，关闭 JSON-RPC 也能使用。设置页可一键关联 `.torrent` 文件与 `magnet:` 协议（`HKCU\Software\Classes`），也可启用登录时以 `--minimized` 静默自启（`HKCU\...\Run`）。
- **大队列浏览**：即使有 2,000+ 个任务，`uniform_list` 虚拟列表仍可流畅滚动。首次获取快照后，IPC `Tick` 每 250 ms 只推送活跃任务的增量数据。支持 `Ctrl+F` 实时搜索与五种排序方式。
- **新建任务**：`Ctrl+N` 打开弹窗，`Ctrl+V` 从剪贴板填入网址或磁力链，`Esc` 关闭弹窗。可拖入 `.torrent` 或用文件选择器打开种子，通过原生 Win32 文件夹选择器指定下载目录，按需展开高级选项。
- **任务详情弹窗**：查看分段进度与各镜像的实时吞吐量，刷新下载链接、调整队列顺序，或在下载中修改单任务限速。
- **安全删除**：确认弹窗默认保留本地文件，只有勾选后才会一并删除。按住 `Shift` 点击删除（`Shift+Click`）可跳过确认，仅移除记录。
- **Windows 外观集成**：PE 文件内嵌多分辨率抗锯齿 `.ico` 图标与 `VERSIONINFO` 版本信息。无边框窗口支持跟随系统、深色、浅色三种主题，通过 `ITaskbarList3` 在 Windows 任务栏显示下载进度。
- **托盘与通知**：托盘实时显示传输速度，子菜单可调节限速或设置完成后操作（退出 / 睡眠 / 关机）。即使界面已关闭，守护进程仍通过 `Shell_NotifyIconW(NIF_INFO)` 发送原生通知。点击操作按 FIFO 顺序处理：完成通知定位文件，远程推送与失败通知唤起主窗口。

### 3. 按需惰性加载 BitTorrent / 磁力引擎（`librqbit`）
- **快速恢复与低空闲占用**：按需创建 `librqbit::Session`，轻量级续传数据持久化到磁盘。连续 15 秒没有活跃 BT 任务后自动卸载会话，释放内存。
- **按文件下载**：新建任务时可预览多文件 `.torrent` 的目录树，勾选需要的文件（`select-file`）。磁力链解析支持 BTv1（`btih`）与 BTv2（`btmh`）。
- **节点与 Tracker**：支持 DHT 节点发现、一键应用公共 Tracker 预设，或通过 `bt-tracker` 添加自定义列表。可实时查看节点数、做种数和上传速度，设置监听端口与上传限速，随时暂停、续传或移除任务。默认下载完成后停止做种。

### 4. Aria2 JSON-RPC 2.0 原生兼容（`purrdl-rpc`）
- 无缝对接 **Aria2 Explorer**、**AriaNg**、油猴脚本等浏览器插件与第三方客户端。
- 同时支持 **HTTP POST**（单条 / 批量）、**HTTP GET**（Base64 参数）、**WebSocket**（实时生命周期事件推送）、`aria2.addTorrent` / 磁力推送与 `token:<secret>` 鉴权。

### 5. 跨平台独立命令行下载器 `pdl`（`purrdl-cli`）
- **零 GUI 依赖、跨平台可用**：独立控制台二进制（Windows `pdl.exe` / Linux `pdl`），体积仅 **7.48 MB**，完美支持终端进度条、管道重定向、退出码与 `--json` 脚本输出。
- **独立直连 + 断点续传**：`pdl <URL | magnet:? | file.torrent>` 直接调用 `purrdl-core` 前台高速下载，内置独立 `purrdl-cli.redb`（多终端并发自动平滑降级临时库，绝不与托盘守护进程冲突），按 `Ctrl+C` 优雅保存断点、重跑自动续传。
- **后台守护进程联动**：`-D` / `--daemon` 通过 `rpc-endpoint.json` 自动发现托盘守护进程的 RPC 地址与密钥。可用 `pdl status [--watch]`、`info`、`pause`、`resume`、`rm`、`purge` 管理队列，支持 GID 前缀匹配。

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
    IpcCli <-->|"Bootstrap + 250 ms Tick 增量推送"| IpcSrv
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
├── packaging/                # NSIS 安装程序、Scoop 与 WinGet 清单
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

调用 `system.listMethods` 可查看当前实例实际支持的方法。

<details>
<summary>已支持的 35 个 JSON-RPC 方法（不含方法发现）</summary>

- **来源与队列**：`aria2.addUri`（含 `magnet:?`）、`aria2.addTorrent`、`aria2.changeUri`、`aria2.changePosition`
- **任务控制**：`aria2.pause`、`aria2.forcePause`、`aria2.pauseAll`、`aria2.forcePauseAll`、`aria2.unpause`、`aria2.unpauseAll`、`aria2.remove`、`aria2.forceRemove`
- **状态查询**：`aria2.tellStatus`、`aria2.tellActive`、`aria2.tellWaiting`、`aria2.tellStopped`、`aria2.getGlobalStat`。`tell*` 方法支持 `keys` 过滤与 BT 字段（`infoHash`、`bittorrent`、`uploadSpeed` 等），分页查询支持负数 `offset`。
- **AriaNg 任务详情**：`aria2.getFiles`、`aria2.getUris`、`aria2.getServers`、`aria2.getPeers`
- **任务与全局配置**：`aria2.getOption`、`aria2.changeOption`、`aria2.getGlobalOption`、`aria2.changeGlobalOption`
- **历史清理**：`aria2.purgeDownloadResult`、`aria2.removeDownloadResult`
- **版本与会话**：`aria2.getVersion`、`aria2.getSessionInfo`、`aria2.saveSession`、`aria2.shutdown`、`aria2.forceShutdown`
- **批处理**：`system.multicall`
- **PurrDL 扩展**：`purrdl.removeTask`（可选同时删除本地文件）、`purrdl.refreshUrl`（替换过期链接并保留进度）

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

# $checksum 为发布方提供的文件校验值；种子文件序号从 1 开始
pdl https://example.com/image.iso --checksum "$checksum"
pdl .\collection.torrent --select-file "1,3-5" --bt-tracker "https://tracker.example.org/announce"

# 从标准输入流式读取兼容 Scoop 的任务清单（-i -），每个来源的选项在下方缩进填写
@"
https://example.com/image.iso
  checksum=$checksum
.\collection.torrent
  select-file=1,3-5
"@ | pdl -i -

# 推送至托盘守护进程并监视后台队列
pdl https://example.com/file.iso -D
pdl status --watch
```

用 `pdl status` 查看 GID，可输入完整 GID 或唯一前缀。生成 Shell 补全脚本无需启动守护进程。

```text
pdl info <gid>                 # 查看任务详情
pdl pause <gid|all>
pdl resume <gid|all>
pdl rm <gid>                   # 仅移除记录，保留本地文件
pdl rm <gid> -F                # --delete-files：同时删除本地文件
pdl purge                      # 清空已停止任务的历史记录
pdl completions <powershell|bash|zsh|fish|elvish>  # 输出补全脚本
```

---

## 快速开始与源码构建

### 环境要求
- **Rust Nightly**（已通过 [rust-toolchain.toml](rust-toolchain.toml) 自动固定，支持 Rust Edition 2024）
- 桌面端需要 **Windows 10 / 11** 与 **Windows SDK**（用于编译 `gpui-pre-windows` HLSL 着色器）；Linux 下可用 `cargo build --release -p purrdl-cli` 单独构建 CLI。

### 常用命令

```powershell
# 开发模式运行
cargo run -p purrdl-gui

# 编译优化后的单文件 Release 版本（产物：target\release\purrdl.exe + pdl.exe）
cargo build --release -p purrdl-gui -p purrdl-cli

# 严格 Clippy 静态检查
cargo clippy --workspace --all-targets -- -D warnings

# 运行全部单元与集成测试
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
