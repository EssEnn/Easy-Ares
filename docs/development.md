# Development

## Prerequisites

- Linux (Easy-Ares itself has no CUDA build dependency)
- Rust stable; `rust-toolchain.toml` pins the channel
- For real inference: a GPU Ares supports
  ([ares-compatibility.md](ares-compatibility.md#gpus))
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

`node --check web/app.js` catches a syntax error in the dashboard; Node is
used for nothing else.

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

It reads model sections from the preset file. Metrics are static-ish counters
that increase on chat requests.

It answers `--version`, and `--help` with the help of Ares `0a8ffef`
(`tests/fixtures/ares-help/0a8ffef.txt`).

What the fake does on request, for writing a test:

| Trigger | Fake behaviour |
|---|---|
| A section naming a missing model file | exits like Ares when it reads the preset |
| `fake-unhealthy = true` in a section | `/health` never answers |
| `fake-crash-after = <ms>` | exits with code 1 that long after it is first healthy |
| `parallel` 28, 29, 31, 32 | no room for any context, without a figure; never done loading; exits when loading; too large in any context |
| `POST /models/unload` within 100 ms of a load | answered, and forgotten |
| `context` over 1,048,576 | the load fails with Ares' "hold about N tokens" text |
| A copy with `FAKE-ARES-VARIANT:no-a,b` appended | another build whose `--help` lacks `--a` and `--b` |
| … `FAKE-ARES-VARIANT:broken` | answers `--version` and `--help`, exits when started |
| … `FAKE-ARES-VARIANT:checks` | also answers `--help-json` and `--check-preset` |
| … `FAKE-ARES-VARIANT:reworded` | words its log lines differently |

## By hand, with the real Ares

Check features on the real Ares too, not only on the fake. Use a second
Easy-Ares with a data folder of its own:

```toml
# /var/tmp/easy-ares-test/easy-ares.toml
[server]
listen = "127.0.0.1:8093"

[ares]
internal_listen = "127.0.0.1:18093"
start_on_launch = false
preload_active = false
```

```sh
./target/release/easy-ares --home /var/tmp/easy-ares-test serve
```

- **Ares:** install a release in Settings → Ares. To try an Ares that is not
  released, copy a stored build,
  `~/.local/share/easy-ares/builds/<id>/`, into
  `/var/tmp/easy-ares-test/builds/<id>/` and write a `builds/index.json`
  there that names it as `active` (the format is `builds::Index`).
- **The GPU is shared.** Unload the model of the Easy-Ares you use every day
  first (`POST /_easy/api/v1/configs/<id>/unload`), and stop the test
  instance before loading it again. An idle Ares still holds about 240 MiB
  of VRAM.
- **Stop processes by pid.** `pkill -f` and `pgrep -f` also match the shell
  that runs them.
- **Verify:** the setup ends with the model loaded, a chat and a streamed
  chat work, the Overview shows GPU and token rates, Stop and Start work, and
  an apply that fails rolls back.

### Screenshots

The pictures in `docs/assets/` are taken with headless Chromium, 1440 px wide
at a device scale of 1.5, in the light theme, with `/home/<user>/` replaced by
`~/` in the page first. Retake the ones of a page whose look changed.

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

## Pitfalls

- **`/health` is not readiness.** Wait for the model's status in Ares'
  `/v1/models`; `/models/load` answers when loading starts.
- **Apply is asynchronous.** `POST /apply` returns an operation id: poll it
  or watch `/events`.
- **Talk to the running Ares with `Supervisor::client`**, not
  `AresClient::from_settings`: a saved address or key waits for a restart.
- **An apply skips the restart** only when the preset matches both the last
  applied hash and the file on disk, and the running Ares was started as it
  would be now (`Supervisor::starts_differently`). The VRAM limit and the
  server settings are arguments, not preset lines.
- **Browsers allow six connections per server.** Each dashboard tab holds
  one event stream. Put new live data on `/events`.
- **Event streams end through a watch channel** when Easy-Ares stops. Keep
  that, or closing it hangs.
- **Tokenless admin trusts the peer address.** Behind a reverse proxy, set
  `admin_auth = "token"`.
- **Writing speed depends on the text**, since drafts are accepted more on
  some replies. Compare with 3 replies or more, and do not force replies
  past their end (`ignore_eos`): models repeat themselves there.
- **A prompt changed inside a message is read again** from Ares' last
  checkpoint, at most 8,192 tokens back. That is why the test bench measures
  its warm run on a conversation's next turn.
