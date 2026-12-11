[English](README.md) | 简体中文

# Howl

使用 Rust 编写的自托管语音、聊天与屏幕共享应用。

## 核心特性

- **默认加密传输**：客户端与服务端基于 Noise 协议加密通信，支持服务器公钥固定（`howl://host:port/<key>` 邀请链接）以及媒体通道端到端加密封装。
- **低延迟语音**：基于 UDP 的 48 kHz Opus 语音通话，集成各平台系统级回声消除（macOS/iOS VPIO、Windows WASAPI 通信模式、Android AAudio `VOICE_COMMUNICATION`），叠加内置 RNNoise 降噪、语音活动门控（VAD）及按键说话（PTT）。
- **屏幕与摄像头共享**：硬件加速 H.264 / H.265 / AV1 多分辨率编码与自适应码率控制；支持 IPv6 / 局域网 / IPv4 UDP 打洞直连（含代理 TUN 场景下的物理网卡穿透）、服务器自动转发兜底（默认单路 4 Mbit/s）以及移动端最近 60 秒直播回看。
- **持久化聊天与文件**：基于 SQLite 存储频道历史消息，支持图片预览与最高 100 MiB 分片流式文件传输。
- **版本化线协议**：握手自动协商兼容版本，并通过冻结的 `wire.lock` 与 `wire.corpus` 测试保证跨版本互通。
- **签名校验更新**：基于 Ed25519 签名发布清单（`latest.json`）与 SHA-256 校验，支持桌面端和 Android 应用内自动更新、iOS 跳转发布页以及 Linux 服务端 `howl-server update` 自更新。

## 支持平台

| 平台 | 运行要求 |
| --- | --- |
| macOS | Apple Silicon，macOS 14 或更新版本 |
| Windows | x64（`x86_64-pc-windows-gnu` 或 MSVC） |
| iOS | iOS 17 或更新版本（未签名 `.ipa`，需自行签名或通过 SideStore 安装） |
| Android | `arm64-v8a`，Android 8.0（API 26）或更新版本；观看屏幕共享和系统回声消除需要 Android 9（API 28）或更新版本 |
| Linux 服务端 | `x86_64` / `aarch64`，glibc 2.28 或更新版本 |

## 仓库结构

- `apps/desktop` — macOS 与 Windows 桌面端（`howl-desktop`）
- `apps/mobile` — iOS 与 Android 移动端（`howl-mobile`）
- `crates/howl-proto` — 线协议、Noise 握手与媒体通道帧格式
- `crates/howl-server` — 单文件服务端（`howl-server`），包含 SQLite 存储与 UDP 媒体转发
- `crates/howl-client` — 客户端状态机、媒体管线与网络链路
- `crates/howl-audio` — 跨平台双工音频、RNNoise 降噪、Opus 编解码与全局按键监听
- `crates/howl-video` — 跨平台屏幕/摄像头采集、硬件编解码与画面渲染
- `crates/howl-ui` — 统一设计 Token、中英文文案及跨端界面逻辑
- `crates/howl-checks` — 工作区架构分层、平台隔离与 UI 一致性检查

详细分层约束与协议演进规范见 [docs/architecture.md](docs/architecture.md)。

## 自托管服务端（`howl-server`）

在放行 TCP + UDP `7878` 端口的主机上编译并启动：

```sh
cargo build --release -p howl-server
./target/release/howl-server \
  --listen 0.0.0.0:7878 \
  --address <公网域名或IP>:7878 \
  --key howl-server.key \
  --db howl-server.db
```

常用参数：

- `--open on`：允许任何拿到服务器地址的用户直接加入（默认 `off` 仅限邀请加入，首次启动会输出一次性管理员邀请链接）。
- `--admin-invite`：当所有管理员丢失访问权限时生成新的管理员邀请链接。
- `--channel <名称>`：指定初始频道名称（可重复指定，默认为 `Lobby`）。
- `--blob-quota <MiB>`：图片与文件缓存总上限（默认 `4096` MiB）。
- `--relay-mbps <Mbps>`：服务器媒体转发总带宽上限（默认 `50` Mbit/s）。

升级服务端前可通过内置命令在线备份数据库（同时请妥善保管 `howl-server.key`），或检查并安装已签名的 Linux 服务端更新：

```sh
./howl-server backup --db howl-server.db howl-server.db.bak
./howl-server update --check
./howl-server update
```

## 从源码构建

需要 Rust（2024 edition）。

```sh
# 运行工作区架构检查与测试
cargo test --workspace

# 运行桌面客户端
cargo run -p howl-desktop

# 构建发布包（各平台所需交叉工具链见 scripts/package.sh 头部说明）
scripts/package.sh [mac] [windows] [android] [ios] [server]
```

## 开源协议

MIT — 详见 [LICENSE](LICENSE)。
