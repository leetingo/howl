English | [简体中文](README_zh.md)

# Howl

Self-hosted voice, chat, and screen-sharing app written in Rust.

## Features

- **Encrypted by default**: Noise-encrypted client-server links with pinned server public keys (`howl://host:port/<key>` invite links) and per-lane end-to-end sealed media packets.
- **Low-latency voice**: 48 kHz Opus voice over UDP with platform acoustic echo cancellation (macOS/iOS VPIO, Windows WASAPI communications mode, Android AAudio `VOICE_COMMUNICATION`), built-in RNNoise denoising, voice activity gating, and push-to-talk.
- **Screen & camera sharing**: Hardware-accelerated H.264 / H.265 / AV1 multi-layer encoding with adaptive bitrate control, IPv6 / LAN / IPv4 direct hole-punching (including physical interface scoping behind proxy/VPN TUNs), automatic server relay fallback (4 Mbit/s default), and 60-second mobile DVR rewind.
- **Persistent chat & files**: SQLite-backed channel history, inline image previews, and chunked/streamed file attachments up to 100 MiB.
- **Versioned wire protocol**: Backward-compatible handshake negotiation verified by frozen `wire.lock` and `wire.corpus` tests.
- **Signed updates**: Ed25519-signed release manifests (`latest.json`) and SHA-256 verified downloads, with in-app updates on desktop/Android, release-page prompts on iOS, and `howl-server update` on Linux.

## Supported Platforms

| Target | Requirements |
| --- | --- |
| macOS | Apple Silicon, macOS 14+ |
| Windows | x64 (`x86_64-pc-windows-gnu` or MSVC) |
| iOS | iOS 17+ (unsigned `.ipa` for sideloading / own signing) |
| Android | `arm64-v8a`, Android 8.0+ (API 26+); watching a screen share and the system echo canceller need Android 9+ (API 28+) |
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

Build and run the server on a host with TCP + UDP port `7878` open:

```sh
cargo build --release -p howl-server
./target/release/howl-server \
  --listen 0.0.0.0:7878 \
  --address <public-host-or-ip>:7878 \
  --key howl-server.key \
  --db howl-server.db
```

Key flags:

- `--open on` — Allow anyone with the server address to join without an invite (defaults to invite-only `off`; prints a one-time admin invite on first start).
- `--admin-invite` — Print a new admin invite if all admins lost access.
- `--channel <NAME>` — Configure initial channels (repeatable; defaults to `Lobby`).
- `--blob-quota <MiB>` — Storage cap for images and files (default `4096` MiB).
- `--relay-mbps <Mbps>` — Aggregate server media relay bandwidth cap (default `50` Mbit/s).

Back up the live SQLite database cleanly before upgrading, or check/install a signed Linux release:

```sh
./howl-server backup --db howl-server.db howl-server.db.bak
./howl-server update --check
./howl-server update
```

## Building from Source

Requires Rust (2024 edition).

```sh
# Run all workspace checks and tests
cargo test --workspace

# Run desktop client
cargo run -p howl-desktop

# Build release packages (see header comments in scripts/package.sh for toolchain prerequisites)
scripts/package.sh [mac] [windows] [android] [ios] [server]
```

## License

MIT — see [LICENSE](LICENSE).
