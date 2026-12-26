# Development

## Prerequisites

- Linux (Easy-Ares itself has no CUDA build dependency)
- Rust stable; `rust-toolchain.toml` pins the channel
- For real inference: an Ares build, CUDA 13+, a supported NVIDIA GPU
- For the desktop feature (and so for `--all-features`): the WebKitGTK 4.1
  and GTK 3 development files (`webkit2gtk-4.1` on Arch,
  `libwebkit2gtk-4.1-dev libgtk-3-dev` on Debian and Ubuntu)

```sh
cargo build
cargo test --all-features
```

The normal binary:

```sh
cargo run -- serve
```

It listens on `127.0.0.1:8080` and stores data under
`~/.config/easy-ares/`. Use an isolated data directory while testing:

```sh
EASY_ARES_HOME=/tmp/easy-ares-dev cargo run -- serve
```

The desktop app (a window and a tray icon; [desktop.md](desktop.md)):

```sh
EASY_ARES_HOME=/tmp/easy-ares-dev cargo run --features desktop
packaging/appimage/build.sh     # dist/Easy-Ares-<version>-<arch>.AppImage; needs appimagetool
```

A real Ares build from the source needs several GB in the checkout's
`target/`: give a test instance a data folder on disk, not in a RAM `/tmp`.

## Test layers

### Unit tests

```sh
cargo test --lib
```

Cover:

- option catalog uniqueness and validation
- GGUF metadata parsing and split-file naming
- Prometheus parsing, histogram percentiles, counter-reset rates
- store round-trip
- preset rendering implicitly through the e2e test

### End-to-end test

```sh
cargo test --all-features
```

`tests/e2e.rs`:

1. creates a temporary store and dummy model file
2. builds a preset
3. starts the Rust fake Ares (`src/bin/fake-ares.rs`)
4. starts the real Easy-Ares router
5. checks `/v1/models`, JSON chat, streaming chat, tokenless local admin
   authentication and the cross-site protection header

The same file also tests the apply rollback paths: Ares rejecting the new
preset, a startup timeout, and a failed first apply with nothing to restore.
It also checks that an unchanged apply still installs a missing preset file.
Other tests cover builds without some options, the setup, the build store
and switching, a build per configuration, undo, recommendations and the MCP
server; `AGENTS.md` lists what each exercises.

It does not need a GPU.

### Fake Ares

The fake Ares is a Rust binary gated behind the `test-fixture` feature. It is
not built by default and is never installed with the normal binary.

```sh
cargo run --features test-fixture --bin fake-ares -- \
  --models-preset /tmp/preset.ini \
  --host 127.0.0.1 \
  --port 18000
```

It serves:

- `/health`
- `/v1/models`
- `/metrics`
- `/props`
- `/models/load`, `/models/unload`
- `/v1/chat/completions` (JSON and a minimal SSE response)

It reads model sections from the preset file. Metrics are static-ish counters
that increase on chat requests.

It answers `--version` and exits, and `--help` with the help of Ares
`0a8ffef` (`tests/fixtures/ares-help/0a8ffef.txt`), instead of starting a
server. Like Ares, it exits with code 2 when a section names a model file
that does not exist. A section with `fake-unhealthy = true` makes `/health`
return 503, which exercises the startup timeout, and `fake-crash-after = <ms>`
makes it exit with code 1 that long after it first says it is healthy.

A copy of the fake with `FAKE-ARES-VARIANT:no-<a>,<b>` appended is another
Ares build (its own hash) whose `--help` lacks `--<a>` and `--<b>`; the e2e
tests use it for builds without an option.
The variant `broken` answers `--version` and `--help` but exits at once when
started, like a build that fails at startup.

## Manual test against real Ares

1. Start Easy-Ares with an isolated home.
2. Settings → Ares: **Install Ares** downloads the release for this
   machine. Easy-Ares runs only builds it stored, never `ares` on `PATH`; to
   try an Ares that is not released, copy a stored build into the isolated
   home (docs/handoff.md, "Testing by hand").
3. Settings → Model directories.
4. Configurations → new configuration → choose a GGUF.
5. Apply & restart.
6. Verify:
   - process state becomes `running`
   - `/v1/models` lists the favorite with status `loaded`
   - a chat completion works
   - a streamed completion arrives incrementally
   - `/stats` shows GPU and token rates
   - stopping Ares and pressing Start works
   - a deliberately invalid option makes apply fail and roll back

## What to work on

[roadmap.md](roadmap.md) lists the remaining work in order.
[handoff.md](handoff.md) has the hands-on test setup with the real Ares.
Before changing the recommended settings, read:

- [recommendations.md](recommendations.md) — what is recommended, the
  owner's decisions, and what the setup does when the estimate is wrong
- [research/memory-measurements.md](research/memory-measurements.md) — how
  the real loads were measured
- [handoff.md](handoff.md) — current state, known issues and file map

The locked rules are also in `AGENTS.md`. Do not add Python probes or a Node
build step.

## Debugging

- Easy-Ares logs use `tracing`; set `RUST_LOG=debug`.
- Ares logs are captured in the dashboard and `GET /logs`.
- Ares is started with `--log-format json` by default; set `text` for humans in
  Settings.
- The generated preset is `state/preset.ini` in the data directory.
  `GET /preset/preview` shows the draft; `GET /preset/applied` shows the
  running file.
- If Ares does not come up, read `/logs` for the last lines and check
  `ares --version`.
- If apply succeeds but a model fails later, that is an Ares model-load
  failure, not a preset failure; `/v1/models` carries the reason.

## Adding an option

1. Add an `OptionSpec` in `src/options.rs`.
2. Extend `validate_value` if needed.
3. Extend `src/preset.rs` for special values (paths, lists, repeated keys).
4. Add or update a unit test.
5. Run the e2e test.
6. Update `docs/ares-compatibility.md` if upstream behavior is involved.

The dashboard fetches the catalog from `GET /_easy/api/v1/options`; it should
not need a new field-specific block.

## Changing the supervisor

The supervisor is deliberately separate from the gateway.

- Process spawn/stop/signals: `src/supervisor.rs`
- Ares HTTP calls: `src/ares.rs`
- Apply orchestration: `src/admin.rs::do_apply` + `src/supervisor.rs::apply`
- Preset rendering: `src/preset.rs`

When changing lifecycle behavior, test:

- clean start
- crash restart
- graceful stop with a long-running child
- apply with a valid preset
- apply with an invalid preset and rollback
- exclusive VRAM restart

## Style and CI

```sh
cargo fmt
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

The CI workflow (`.github/workflows/ci.yml`) runs those on stable Rust,
then a headless release build, and builds the AppImage as an artifact.
There is no Python step, no Node step and no separate asset build.
A pushed tag `v<version>` publishes a release
(`.github/workflows/release.yml`; [self-update.md](self-update.md)).

## Repository

Remote: <https://github.com/EssEnn/Easy-Ares>

Do not commit:

- `target/`
- local `easy-ares.toml`
- generated `preset.ini`
- logs
- tokens/API keys
- model files

## Known dev environment

The current development machine used:

- Rust 1.100
- an RTX 4080 (Ada, supported by Ares)
- the real Ares, built by Easy-Ares from its GitHub repository, for
  hands-on tests (`31ab584` was the Settings build on 2026-12-17; see
  handoff.md); the Rust fake Ares for the automated tests
