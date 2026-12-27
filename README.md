<p align="center">
  <img src="docs/howl-icon.png" width="112" height="112" alt="Howl">
</p>
<h1 align="center">Howl</h1>
<p align="center">Self-hosted voice calls, chat, and screen sharing.</p>
<p align="center">
  <a href="https://github.com/leetingo/howl/releases/latest"><img src="https://img.shields.io/github/v/release/leetingo/howl?logo=github&amp;color=e84c0b" alt="Latest release"></a>&nbsp;<a href="https://github.com/leetingo/howl/releases"><img src="https://img.shields.io/github/downloads/leetingo/howl/total?label=total%20downloads&amp;color=167d71" alt="Total downloads"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust_edition-2024-9b4a29?logo=rust" alt="Rust 2024 edition"></a>&nbsp;<a href="LICENSE"><img src="https://img.shields.io/github/license/leetingo/howl?color=3768b2" alt="MIT license"></a>
</p>
<p align="center">
  <a href="https://github.com/leetingo/howl/releases/latest">Download</a> · <a href="#self-hosting-howl-server">Self-host</a> · <a href="README_zh.md">简体中文</a>
</p>

## Features

- **Encrypted by default**: Noise-encrypted client-server links with pinned server public keys (`howl://host:port/<key>` invite links), and sealed voice and share packets. Only the sharer and its watchers hold the keys of a live screen or camera share, also when the server relays it. The server, the sharer and the watcher must all run a version later than 0.1.17: else the server makes the keys of that share, and can read it. Whoever runs the server can still see who shares to whom, the still pictures of a share, and the voice, whose keys the server makes. A modified server can also claim that an end is older, or add a watcher of its own.
- **Low-latency voice**: 48 kHz Opus voice over UDP with acoustic echo cancellation (VPIO on macOS/iOS; a built-in WebRTC AEC3 canceller on Windows 10 and 11; AAudio `VOICE_COMMUNICATION` on Android 9 and later when the device reports an `AcousticEchoCanceler`, else the built-in canceller), built-in RNNoise denoising, automatic gain control (WebRTC AGC2 where the platform has none), voice activity gating, push-to-talk, global mute and deafen shortcuts, and a mic test that plays your voice back as a call sends it.
- **Screen & camera sharing**: Hardware-accelerated H.264 / H.265 / AV1 multi-layer encoding with adaptive bitrate control, IPv6 / LAN / IPv4 direct hole-punching (including physical interface scoping behind proxy/VPN TUNs), automatic server relay fallback (4 Mbit/s default), and DVR rewind of up to 60 seconds (less at high bitrates).
- **Persistent chat & files**: SQLite-backed channel history, inline image previews, and chunked/streamed file attachments up to 100 MiB.
- **Versioned wire protocol**: Backward-compatible handshake negotiation verified by frozen `wire.lock` and `wire.corpus` tests.
- **Signed updates**: Ed25519-signed release manifests (`latest.json`) and SHA-256 verified downloads, with in-app updates on desktop/Android, release-page prompts on iOS, and `howl-server update` on Linux.

## Supported Platforms

| Target | Requirements |
| --- | --- |
| macOS | Apple Silicon, macOS 14+ |
| Windows | x64 (`x86_64-pc-windows-gnu` or MSVC) |
| iOS | iOS 17+ (unsigned `.ipa` for sideloading / own signing) |
| Android | `arm64-v8a`, Android 8.0+ (API 26+); watching a screen share needs Android 9+ (API 28+) |
| Linux Server | `x86_64` or `aarch64`, glibc 2.28+ |

## Workspace Layout

- `apps/desktop` — Desktop app for macOS and Windows (`howl-desktop`)
- `apps/mobile` — Mobile app for iOS and Android (`howl-mobile`)
- `crates/howl-proto` — Wire protocol, Noise handshake, and lane packet framing
- `crates/howl-server` — Single-binary server (`howl-server`) with SQLite storage and UDP media relay
- `crates/howl-client` — Core client state machine, media pipeline, and network link
- `crates/howl-audio` — Platform audio duplex, RNNoise denoising, Opus codec, and global PTT triggers
- `crates/howl-video` — Platform screen/camera capture, hardware codecs, and rendering
- `crates/howl-ui` — Shared design tokens, localized strings (`en` / `zh-Hans`), and view logic
- `crates/howl-checks` — Workspace architecture, platform isolation, and UI consistency checks

See [docs/architecture.md](docs/architecture.md) for the layering rules and wire compatibility workflow.

## Self-Hosting `howl-server`

Allow TCP and UDP traffic on port `7878`. Replace `voice.example.com` with your server's public hostname or IP address.

```sh
cargo build --release -p howl-server
./target/release/howl-server \
  --listen 0.0.0.0:7878 \
  --address voice.example.com:7878 \
  --key howl-server.key \
  --db howl-server.db
```

The server prints a single-use admin invite on first start. Open it in Howl to become the first admin.

| Server option | Effect |
| --- | --- |
| `--open on` | Anyone with the server address can join. New servers require an invite by default. |
| `--admin-invite` | Use this option if all admins lose access. The server replaces the previous startup invite. |
| `--channel <NAME>` | A new server starts with this channel. Repeat the option for more channels. The default is `Lobby`. An existing database keeps its own channels. |
| `--blob-quota <MiB>` | The server limits storage for images and files. The default is 4096 MiB. |
| `--relay-mbps <Mbps>` | The server limits total media relay bandwidth. The default is 50 Mbit/s. |

Back up the live database before upgrading. Keep `howl-server.key` with the backup.

```sh
./target/release/howl-server backup --db howl-server.db howl-server.db.bak
```

On Linux, check for and install a signed update. Restart the server after installation.

```sh
./target/release/howl-server update --check
./target/release/howl-server update
```

## Building from Source

Requires Rust (2024 edition).

```sh
# Run all workspace checks and tests
cargo test --workspace

# Run desktop client
cargo run -p howl-desktop

# Choose one or more targets from mac, windows, android, ios, server and bot.
# Check scripts/package.sh for requirements. Each run clears target/dist.
scripts/package.sh ios

# Build the phone app for the iOS simulator with the widget extension of
# the call's Live Activity, and install it in the booted simulator.
crates/howl-audio/ios/build-widgets.sh sim
(cd apps/mobile && nsh package --target ios-simulator -o ../../target/sim)
xcrun simctl install booted target/sim/Howl.app
```

## License

MIT — see [LICENSE](LICENSE).
