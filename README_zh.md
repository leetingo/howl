<p align="center">
  <img src="docs/howl-icon.png" width="112" height="112" alt="Howl">
</p>
<h1 align="center">Howl</h1>
<p align="center">自托管语音通话、聊天与屏幕共享</p>
<p align="center">
  <a href="https://github.com/leetingo/howl/releases/latest"><img src="https://img.shields.io/github/v/release/leetingo/howl?logo=github&amp;color=e84c0b" alt="最新版本"></a>&nbsp;<a href="https://github.com/leetingo/howl/releases"><img src="https://img.shields.io/github/downloads/leetingo/howl/total?label=total%20downloads&amp;color=167d71" alt="累计下载量"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust_edition-2024-9b4a29?logo=rust" alt="Rust 2024 版"></a>&nbsp;<a href="LICENSE"><img src="https://img.shields.io/github/license/leetingo/howl?color=3768b2" alt="MIT 许可证"></a>
</p>
<p align="center">
  <a href="https://github.com/leetingo/howl/releases/latest">下载应用</a> · <a href="#自托管服务端howl-server">部署服务端</a> · <a href="README.md">English</a>
</p>

## 核心特性

- **默认加密传输**：客户端与服务端基于 Noise 协议加密通信，支持服务器公钥固定（`howl://host:port/<key>` 邀请链接），语音和共享的数据包也加密。屏幕与摄像头直播的密钥只有共享者和观看者持有，服务器转发时也无法解密。这要求服务器、共享者和观看者的版本都高于 0.1.17；否则该路直播的密钥由服务器生成，运营者能够解密。服务器的运营者仍然能看到谁共享给谁、共享的静态预览图，以及语音：语音密钥由服务器生成。被改动过的服务器还可以谎称某一端是旧版本，或者自行添加一名观看者。
- **低延迟语音**：基于 UDP 的 48 kHz Opus 语音通话，支持回声消除（macOS/iOS 使用 VPIO；Windows 10 和 11 使用内置的 WebRTC AEC3 回声消除器；Android 9 及以上且设备报告有 `AcousticEchoCanceler` 时使用 AAudio `VOICE_COMMUNICATION`，否则使用内置回声消除器），叠加内置 RNNoise 降噪、自动增益（平台没有自动增益时使用内置的 WebRTC AGC2）、语音活动门控（VAD）、按键说话（PTT）、全局闭麦和关闭声音快捷键，以及按通话发送效果回放自己声音的试音。
- **屏幕与摄像头共享**：硬件加速 H.264 / H.265 / AV1 多分辨率编码与自适应码率控制；支持 IPv6 / 局域网 / IPv4 UDP 打洞直连（含代理 TUN 场景下的物理网卡穿透）、服务器自动转发兜底（默认单路 4 Mbit/s）以及直播回看（最多 60 秒，码率高时更短）。
- **持久化聊天与文件**：基于 SQLite 存储频道历史消息，支持图片预览与最高 100 MiB 分片流式文件传输。
- **版本化线协议**：握手自动协商兼容版本，并通过冻结的 `wire.lock` 与 `wire.corpus` 测试保证跨版本互通。
- **签名校验更新**：基于 Ed25519 签名发布清单（`latest.json`）与 SHA-256 校验，支持桌面端和 Android 应用内自动更新、iOS 跳转发布页以及 Linux 服务端 `howl-server update` 自更新。

## 支持平台

| 平台 | 运行要求 |
| --- | --- |
| macOS | Apple Silicon，macOS 14 或更新版本 |
| Windows | x64（`x86_64-pc-windows-gnu` 或 MSVC） |
| iOS | iOS 17 或更新版本（未签名 `.ipa`，需自行签名或通过 SideStore 安装） |
| Android | `arm64-v8a`，Android 8.0（API 26）或更新版本；观看屏幕共享需要 Android 9（API 28）或更新版本 |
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

在服务器上放行 TCP 和 UDP 的 `7878` 端口。
将 `voice.example.com` 换成服务器的公网域名或 IP 地址。

```sh
cargo build --release -p howl-server
./target/release/howl-server \
  --listen 0.0.0.0:7878 \
  --address voice.example.com:7878 \
  --key howl-server.key \
  --db howl-server.db
```

服务端首次启动时会输出一次性管理员邀请链接。
在 Howl 中打开链接，即可成为首位管理员。

| 服务端选项 | 作用 |
| --- | --- |
| `--open on` | 知道服务器地址的用户可以直接加入。新服务器默认只允许受邀用户加入。 |
| `--admin-invite` | 所有管理员都失去访问权限时，用此选项生成新的管理员邀请链接。上次启动生成的链接会失效。 |
| `--channel <名称>` | 指定新服务器的初始频道。多次使用此选项可创建多个频道。默认频道为 `Lobby`。已有数据库保留自己的频道。 |
| `--blob-quota <MiB>` | 限制图片和文件占用的总空间。默认上限为 4096 MiB。 |
| `--relay-mbps <Mbps>` | 限制服务器转发媒体的总带宽。默认上限为 50 Mbit/s。 |

升级前先在线备份数据库。请同时妥善保管 `howl-server.key`。

```sh
./target/release/howl-server backup --db howl-server.db howl-server.db.bak
```

在 Linux 上可以检查并安装已签名的更新。安装后请重启服务端。

```sh
./target/release/howl-server update --check
./target/release/howl-server update
```

## 从源码构建

需要 Rust（2024 edition）。

```sh
# 运行工作区架构检查与测试
cargo test --workspace

# 运行桌面客户端
cargo run -p howl-desktop

# 可选 mac、windows、android、ios、server 和 bot，支持多选。
# 工具链要求见 scripts/package.sh。每次打包都会清空 target/dist。
scripts/package.sh ios

# 为 iOS 模拟器构建手机 App，包含通话实时活动的小组件扩展，并装进已启动的模拟器。
crates/howl-audio/ios/build-widgets.sh sim
(cd apps/mobile && nsh package --target ios-simulator -o ../../target/sim)
xcrun simctl install booted target/sim/Howl.app
```

## 开源协议

MIT — 详见 [LICENSE](LICENSE)。
