# Howl Architecture

`crates/howl-checks` enforces the rules below during `cargo test --workspace`.
Each rule names its file in `crates/howl-checks/src/`, which holds the exact rule and its tables.

## Layer Diagram

```text
L3  apps/* (howl-desktop, howl-mobile)     -> howl-ui, nsh-*
                                              (dev: howl-client, howl-server)
L2  howl-ui                                -> howl-client, nsh-core
L1  howl-client                            -> howl-proto, howl-audio, howl-video
                                              (dev: howl-server)
    howl-server                            -> howl-proto
    howl-bot                               -> howl-proto, howl-server
L0  howl-proto                             -> howl-wire-derive
    howl-wire-derive, howl-audio, howl-video -> (no workspace deps)

    howl-checks (test-only gate)           -> (no workspace deps)
```

### Why L3 Depends Only on `howl-ui`

Apps do not take a normal dependency on `howl-client`.
Desktop and mobile both imported `howl_client::Status` and `howl_client::Action`, and their product rules diverged.
`howl-ui` holds the intent functions that send the core its requests, so a rule such as when a server switch connects lives there once.
`howl-ui` re-exports read-only core types that apps show.
An app can still match on a re-exported enum such as `Status`, so a rule that branches on core state belongs in `howl-ui`, not in the app.
A `Server` is as the apps show it: online while `grace.rs` holds it through a short drop. What needs the link itself, as a join, takes a `Linked`, which only a link that is up gives.
Apps use `howl-client` and `howl-server` in `dev-dependencies` (for tests, examples, and benches).

Apps and `howl-ui` never depend on `howl-proto`, `howl-audio` or `howl-video`.
`howl-ui` uses `nsh-core` for its runtime (the core's latest state as signals, effects, tasks, notifications, and the app's lifecycle) and for color values.
It never uses `nsh-platform-*`, `nsh-base`, or `nsh-engine`.

### Why `howl-bot` Depends on `howl-server`

`howl-bot` runs a plugin as an extension: it speaks the extension link of `howl-proto` to a server, as `howl-client` speaks the session.
`howl-bot dev` runs a server on loopback in the same process, with the plugin's scopes granted, so a plugin author needs no server of their own.
Nothing depends on `howl-bot`.

### Why the Hotkey Trigger Lives in `howl-audio`

The trigger is the one global input Howl reads: the keys or mouse buttons bound to talk, mute and deafen, through a listen-only event tap on macOS and Raw Input on Windows.
`howl-audio` already holds the device platform code and its unsafe code, and `howl-client`, which decides when the microphone sends, already depends on it.
So the trigger adds no Howl crate and no edge between Howl crates.

### Why `howl-video` Uses `ndk` and `jni`

Android decodes a watched share with AMediaCodec, which draws each picture into the surface of a view of its own (`app.howl.video.Screen`, a TextureView, which the app packs).
`howl-video` already holds the decoders of the other platforms, their unsafe code, and their screen views.
So it takes `ndk-sys` for AMediaCodec and the native window, and `jni` to make the view and to get its surface.
No picture of a watch crosses into Rust. Only the picture of a share's still does.
This adds no Howl crate and no edge between Howl crates.

### Why the WebP Encoder Lives in `howl-video`

`howl-client` makes each sticker a WebP before upload, and libwebp is C.
`howl-video` already holds the video codecs and their unsafe code, and `howl-client` already depends on it.
So `howl-client` still holds no unsafe code, and no Howl crate or edge between Howl crates is added.

## Wire Compatibility

The handshake is frozen: the prologue `howl` and the `Hello` of `howl_proto::rev`.
Each side's hello names its wire revision and its oldest one, and a session speaks the older side's `WIRE_REV`.
A peer outside the window gets a refusal that names the version it needs.
`#[derive(Wire)]` gives each type one exact layout per revision.
`crates/howl-proto/wire.lock` holds the layouts, and `wire.corpus` holds sample bytes; `cargo test -p howl-proto` checks both.
A revision in `RELEASES` never changes. `WIRE_LOCK=update` rewrites only revisions not yet released.

First pick N: `WIRE_REV` if it is not released yet, else `WIRE_REV + 1`, which then becomes `WIRE_REV`.

1. **Add a field**: write `#[wire(since = N)]` on it, anywhere in the struct.
   Its `Default` must mean "the peer did not send it", e.g. `None`.
2. **Add a message**: add the variant at the end of its enum, with `#[wire(since = N)]`.
   Send it only on a link whose `rev()` is at least N, and hide the feature in the UI when the peer is too old.
   Name the revision as a constant, `gate(N)` of `howl_proto::rev`: once `MIN_PEER_REV` reaches N the build stops there, and the code for older peers can go.
   `Wire::holds` says whether a revision can carry a value. `Link::send` logs and leaves out one that it cannot, and the link stays; a debug build panics, so that a test finds it.
   The sender does not learn of it, so code that waits for an answer checks the revision before it asks.
3. **Add an enum value** (e.g. `Denied`, `CloseReason`): as a message. The sender picks an older value for an older session.
4. **Remove a field**: write `#[wire(until = N)]`. Delete the Rust field once `MIN_PEER_REV` passes N.
5. **Change a type or a meaning**: add a new field with `since = N`, and give the old one `until = N`.
6. **Never** reorder fields, insert a variant before the last, or change the type of a released field. The lock test fails and names the type.
7. **Lane packets** follow `LaneSetup.rev`, the older of the two ends' session revisions. **Voice packets** follow each receiver's session revision.
   From `E2E_REV` on, the server has the keys of the packets that `Layer` names as path packets, and of no others. A packet that the relay must read is a path packet, and holds nothing of the share.
8. **One message**: keep each "fits one message" test. The `Welcome` passes the users it cannot hold in `Online` messages.
9. **A limit** on what a peer may send (e.g. `MAX_STICKERS`, `PAGE`) rises only with a new revision: a released peer keeps its own number, and ends the link on each message beyond it.
   Send an older session what the old limit allows, and then change `the_limits_released_peers_enforce_hold`.
10. After each change, run `WIRE_LOCK=update cargo test -p howl-proto` and commit `wire.lock` and `wire.corpus` with it.

At a release, its version PR adds its entry to `RELEASES`, with `WIRE_REV` as `scripts/package.sh` checks, and `scripts/compat-e2e.sh` runs it against each release in its window.

## Server Database

`create` and `STEPS` in `crates/howl-server/src/store.rs` make the database, and `crates/howl-server/schema.lock` holds each schema they made.
A schema that a release in `RELEASES` may have written never changes: a change takes a new step and the next `VERSION`.
After a new step, run `SCHEMA_LOCK=update cargo test -p howl-server --lib released_schema` and commit `schema.lock` with it.
When a release came out before a new schema was merged, delete its section first: it names an older release, so the update leaves it alone.
Make no schema between a release's entry in `RELEASES` and its tag: its section would name the release that ships it, and could change until the next one.

## Rules

1. **Crate graph** (`deps.rs`): each crate depends only on the Howl crates its layer allows, and nothing depends on an app.
   Platform and UI crate families stay in the crates that `deps.rs` names.
   Only a dev-dependency turns on a feature that holds what tests use (`TEST_FEATURES`), so no product build has it.
2. **No module cycles** (`cycles.rs`): the modules of each library or binary form an acyclic graph, apart from a module's uses of the modules above it and of the crate root.
3. **Platform code** (`platform.rs`): a target-OS `cfg`, an OS module, or a platform crate path appears only in a file listed in `PLATFORM`.
   Elsewhere, a top-level `cfg` may only pick a module file or an import.
4. **Unsafe code** (`platform.rs`): the workspace forbids unsafe code.
   Only a place listed in `UNSAFE` may lower the `unsafe_code` lint or hold unsafe code.
5. **UI single source of truth** (`ui.rs`): apps hold no color, length, font size, spacing value, or user-visible string.
   Tokens and words live in `crates/howl-ui`.
   Each word holds its Chinese and its English, so a word without one does not compile.
   A `howl-ui` test fails on Chinese in the English set.
   No string in `howl-ui` or an app uses a retired word (`RETIRED`).
   Zero lengths such as `px(0.0)` pass, as do words in diagnostics and in phrases that `RETIRED` allows.
6. **One source of behavior** (`behavior.rs`): `howl-ui` re-exports no core handle (`Action`, `Client`) and not the `howl-client` crate.
   The check reads names, not types, so a public function or field of `howl-ui` that returns a handle would still leak it.
7. **UI flow parity** (`flows.rs`): `crates/howl-ui/src/flows.rs` declares every flow and `FLOWS` from one `define_flows!` list, and each app's non-ignored tests reference every `flows::<FLOW>` expression.
8. **Tasks name their kind** (`tasks.rs`): the apps and `howl-ui` start no task with a bare `spawn` or `set_timeout`.
   Such a task ends with the owner current as it starts: the view of a press, a bar's binding, or an effect's run.
   A press that closes its own view, or a binding or effect that runs again, ends it before its await returns.
   `howl_ui::task::outlive` runs work that ends in the core or the app's state; `howl_ui::task::owned` runs work for its own view's signals.

## Changing a Rule

1. Update the data table or check in `crates/howl-checks/src/`.
2. Update this document in the same commit.
3. Run the workspace gate, `scripts/gate.sh`: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -j 8 -- -D warnings` on the host and with `--target` for Windows, iOS and Android, clippy on each product with the features it ships with, and every test `cargo test --workspace` runs.
   Work done on a machine that is no Mac runs `scripts/gate.sh fmt clippy product test` there before it is pushed.
   A test that needs a tool the machine lacks says `NOT RUN`, and the gate repeats those lines at its end.
