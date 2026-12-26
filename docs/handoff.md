# Handoff

> Updated 2026-12-25 for the next agent or developer picking up Easy-Ares.
> `git log` names the latest commit; CI (format, clippy, tests, release
> build) passes on `main`.

## Start here

Read in this order (about half an hour):

1. [README.md](../README.md): what Easy-Ares is and how a user runs it.
2. [AGENTS.md](../AGENTS.md): the rules that are not negotiable.
3. This file: how to build, run, test and change it safely.
4. [roadmap.md](roadmap.md): what is done and what is next, in order.
5. For the piece you take on: its design (named in the roadmap) and
   [architecture.md](architecture.md).

## What it is, and where it stands

Easy-Ares is a Rust control plane for the experimental
[Ares](https://github.com/prometheion/ares) inference server: it owns the
public port, runs Ares as a child process from a kept copy of its build,
renders Ares presets from named configurations, applies them with rollback,
proxies the OpenAI/Anthropic APIs, serves a dashboard, an admin API and an
MCP server, estimates memory per configuration, recommends settings for the
machine, sets a model up with one button, keeps undo history, and measures
configurations on the real Ares.

All of it is built and on `main`; see the table in
[roadmap.md](roadmap.md), which lists what is left in order.

## Rules

From [AGENTS.md](../AGENTS.md) and the owner, in short:

- Rust backend; the dashboard (`web/`) is the only JavaScript; **no Python**
  anywhere; no Node or npm build step.
- Ares stays an external process; all Ares HTTP calls are in `src/ares.rs`,
  preset rendering and flags in `src/preset.rs`, option metadata in
  `src/options.rs`.
- Configurations are self-contained; only favorites appear in `/v1/models`.
- Never write a preset under a running Ares; use the staged apply.
- Recommendations never change sampling, chat or the **K/V
  format** (it is q8 or what the user set; fewer bits are only suggested).
- There is no auto-tuner: it was removed on 2026-12-25 because it changed
  little on any machine measured
  ([research/defaults-against-tuning.md](research/defaults-against-tuning.md)).
  Improve the recommendation instead.
- A failed Ares build switch is not rolled back (the owner's choice).
- Easy-Ares runs only the Ares releases it installed itself
  ([updates.md](updates.md)): no program path, nothing on `PATH`, no other
  installation read or changed, and (since 2026-12-21) no building from
  source.
- The dashboard mode (Auto, Basic, Advanced; [simple-mode.md](simple-mode.md))
  hides things in the dashboard only; the API, MCP and CLI keep everything.
- Check features by hand against the **real Ares**, not only the fake (see
  "Testing by hand").
- Commit, push and restart the owner's running Easy-Ares only when the owner
  says so.

Locked decisions: [recommendations.md](recommendations.md) §1 and
[ares-builds.md](ares-builds.md) §3.

## Build and run

Needs a recent Rust toolchain (the development machine has 1.100) on Linux.
Running Ares needs an NVIDIA RTX 30/40 GPU (other GPUs run only some
models, through Vulkan) and an Ares build: Easy-Ares
installs Ares from its releases on request (Settings → Ares, `src/releases.rs`) and
runs nothing else ([updates.md](updates.md)). The desktop app (window, tray,
AppImage) is built with the `desktop` feature
(`cargo build --release --features desktop`); see [desktop.md](desktop.md).

```sh
cargo build --release
./target/release/easy-ares            # dashboard on http://127.0.0.1:8080
./target/release/easy-ares --home /tmp/easy-ares-dev   # isolated data folder
```

A fresh data folder opens the setup wizard (`/welcome`: one button that
installs Ares, sets up the suggested model and loads it); the README quick
start also has the same steps by hand.

## Checks before every commit

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo build --release
```

`node --check web/app.js` catches a syntax error in the dashboard (Node is
only used for that check here, never as a build step).

## Code map

| Area | File |
|---|---|
| CLI (`desktop`, `serve`, `doctor`, `token`, `mcp`, `model-info`, `systemd-unit`) | `src/main.rs` |
| Running Easy-Ares (listener, Ares at launch, orderly stop), shared by `serve` and the desktop app | `src/server.rs` |
| Desktop window and tray (feature `desktop`) | `src/desktop.rs` |
| Ares from its releases: list, pick the file, check, unpack, store | `src/releases.rs` |
| Easy-Ares updating itself | `src/update.rs` |
| Router | `src/lib.rs` |
| Live events for SSE | `src/events.rs` |
| Atomic writes, paths, time | `src/util.rs` |
| Shared state, operations | `src/state.rs` |
| Settings and configurations, persistence | `src/store.rs` |
| Ares option catalog | `src/options.rs` |
| Preset and command line | `src/preset.rs` |
| Ares HTTP client, binary probes | `src/ares.rs` |
| Ares process supervisor | `src/supervisor.rs` |
| Public gateway | `src/gateway.rs` |
| Admin API, auth, SSE, apply | `src/admin.rs` |
| MCP server (client of the admin API) | `src/mcp.rs` |
| Memory estimate, load recorder | `src/memory.rs` |
| Statistics | `src/stats.rs` |
| GGUF reader and model scan | `src/gguf.rs` |
| Ares build identity and options | `src/capabilities.rs` |
| Kept Ares builds, switching | `src/builds.rs` |
| Hardware detection | `src/hardware.rs` |
| Recommended settings | `src/recommend.rs` |
| Drafters and image projectors a model can use | `src/companions.rs` |
| Moved model files | `src/relocate.rs` |
| Config compatibility per build, migrations | `src/compat.rs` |
| Idle unload | `src/idle.rs` |
| Recent requests from Ares' log | `src/requests.rs` |
| `easy-ares systemd-unit` | `src/service.rs` |
| Sampling templates | `src/sampling.rs` |
| Revisions, trash, earlier applies | `src/history.rs` |
| One-button setup: apply, wait for the load, shorten the context | `src/setup.rs` |
| Test Ares, benchmark, who holds Ares | `src/bench.rs` |
| Test runs: speed, several at once, recall, answers; kept and compared | `src/testbench.rs` |
| Dashboard | `web/index.html`, `web/app.js`, `web/style.css` (embedded by `src/web.rs`) |
| Fake Ares for tests | `src/bin/fake-ares.rs` |
| End-to-end tests | `tests/e2e.rs` |

The flows that matter most:

- **Apply**: `admin::do_apply` → `FileData::for_build` (the active
  configuration's build and the configurations on it) → `supervisor::apply`
  (stop, write preset, start on that build, roll back on failure) → history
  snapshot.
- **Start Ares**: `supervisor::start_on` (the build of the active
  configuration, else the Settings build) → `builds::run_binary` (stored
  copy, hash checked) → capability check → spawn → wait for `/health`.
- **Activate**: `admin::activate_config` → `follow_active_build` restarts
  Ares through `supervisor::apply` when the configuration is on another
  build, else loads it.
- **Setup**: `POST /apply` with `fit` → `setup::run`: apply, load, wait
  until Ares says `loaded` → no room, or the drafter left out: shorten the
  context as a revision and apply again.
- **Test run**: `testbench` stops Ares, claims `Maintenance` (503), and
  measures each configuration on a `bench::TestAres` → start Ares again. The
  applied preset is never written.

## Testing

### Automated

`cargo test --all-features` runs the unit tests and `tests/e2e.rs`, which
drive Easy-Ares against the Rust fake Ares. What the fake can do, for
writing a new test:

| Trigger | Fake behaviour |
|---|---|
| A preset section naming a missing model file | exits like Ares at preset parse (rollback tests) |
| `fake-unhealthy = true` in a section | `/health` never answers (startup timeout) |
| `fake-crash-after = <ms>` | exits with code 1 that long after it is first healthy (crash restarts) |
| `parallel` 28, 29, 31, 32 | no room for any context, without a figure; never done loading; exits when loading; too large in any context |
| `POST /models/unload` within 100 ms of a load | answered, and forgotten, like Ares `b85c4346` |
| `context` over 1,048,576 | load status `failed` with Ares' "hold about N tokens" text |
| A copy of the binary with `FAKE-ARES-VARIANT:no-a,b` appended | another build whose `--help` lacks `--a` and `--b` |
| … with `FAKE-ARES-VARIANT:broken` | answers `--version`/`--help`, exits when started |
| `/tokenize`, `cache_prompt` | token counts and a prefix prompt cache, with `timings.cache_n` |

### By hand, with the real Ares

Use a second Easy-Ares with its own data folder, so the owner's install and
settings stay untouched:

```toml
# /tmp/easy-ares-test/easy-ares.toml
[server]
listen = "127.0.0.1:8093"

[ares]
internal_listen = "127.0.0.1:18093"
start_on_launch = false
preload_active = false

[ares.server]
vram = "14.8G"
```

```sh
./target/release/easy-ares --home /tmp/easy-ares-test serve
```

- The test instance runs only an Ares it installed itself: install the
  release (`POST /_easy/api/v1/ares/releases/download` on port 8093, or its
  Settings → Ares). Until Ares publishes a release, copy a stored build
  instead: `~/.local/share/easy-ares/builds/<id>/` into
  `/tmp/easy-ares-test/builds/<id>/`, with a `builds/index.json` there
  naming it as `active` (the format is `builds::Index`).

- Copy a configuration into it through the admin API, pointing its
  `cache` at a folder of the test, and apply it.
- The GPU is shared: unload the live model first
  (`POST /_easy/api/v1/configs/<id>/unload` on port 8080), and stop the test
  instance before loading the live model again. An idle test Ares still
  holds about 240 MiB of VRAM, enough to stop the 27B at 90,112 tokens from
  loading.
- Stop processes by pid. Never use `pkill -f` or `pgrep -f`: they match the
  shell that runs them.
- Ares only runs `qwen35` and `qwen4exp` models; on the development machine
  that means the 27B, Flash-Next or Qwen4-35B-A3B for any load test.

### Screenshots

The images in `docs/assets/` are taken from the live dashboard with headless
Chromium through the DevTools protocol (`Page.captureScreenshot`), at
1440 px wide and a device scale of 1.5, with `/home/<user>/` replaced by `~/`
in the page first. Retake the ones for a page whose look changed. One trap:
Chromium puts its lock socket in `TMPDIR`; a long `TMPDIR` path makes it
abort with "Socket path too long", so start it with a short `TMPDIR` such as
`/tmp`.

## The development machine

This is the owner's setup; do not build any of it into the application.

- Easy-Ares runs from the repository on port 8080, started detached:

  ```sh
  setsid nohup ./target/release/easy-ares >> ~/.config/easy-ares/logs/easy-ares.out 2>&1 < /dev/null &
  ```

  To restart it after a release build, find its pid with
  `ps -eo pid,args | grep "target/release/easy-ares$"`, `kill` that pid,
  wait for it to exit, and start it again as above. Ares restarts with it
  and loads the active configuration. `easy-ares systemd-unit` prints a
  systemd user unit (README → Day to day); the owner has not installed it,
  so check with `systemctl --user status easy-ares` before assuming either.
- Ares: built by Easy-Ares from `https://github.com/prometheion/ares`
  before releases (the source builds were removed on 2026-12-21; the builds
  stay and keep working) and run from its stored
  builds in `~/.local/share/easy-ares/builds/`, on `127.0.0.1:18000`, VRAM
  limit 14.8G, RTX 4080 16 GB, 62.6 GiB RAM. On 2026-12-17 the Settings
  build was `80f3cb80f036` (Ares `31ab584`); several configurations keep
  earlier builds of their own. List them with `GET /_easy/api/v1/ares/builds`.
- Configurations: 32 on 2026-12-17: Flash-Next (`qwen3.8-flash-next`) and
  Qwen4-35B-A3B in many variants (`qwen4-35b-…`: quants, contexts from 128K
  to 1M, K/V formats, some pinned to earlier builds). The owner adds and
  changes them, so list them with `GET /_easy/api/v1/configs` before
  relying on any. New configurations unload after 10 minutes without a
  request.
- **The 27B at 90,112 tokens is at the edge** of the 16 GB card: Ares' room
  for it is about 89,300 to 100,500 tokens depending on what else uses
  VRAM that day. If it fails to load, lower its context (Recommended
  settings gives a value with 512 MiB to spare) or close other GPU
  programs.
- OpenCode on that machine has an Easy-Ares provider
  (`http://127.0.0.1:8080/v1`), and Claude Code has Easy-Ares as an MCP
  server (`easy-ares mcp`, user scope).
- Never print or commit the admin token from
  `~/.config/easy-ares/easy-ares.toml`.

## Sharp edges

- **Ares may not give VRAM back at once after unloading Flash-Next.** Seen
  on 192928b (2026-12-03): "8.07 GiB of what the model took did not come
  back"; the 27B loaded next was refused twice ("the devices hold about 0
  tokens", 503 `model_load_failed`) and loaded a minute later. The gateway
  now tries such a request again after 10 s and 20 s; the Recent requests
  card lists refusals that remain. It is a race in Ares' unload, not a
  leak (reproduced 1 in 11, memory back about a second later); see
  `docs/ares-builds.md` section 15, item 4.
- **Easy-Ares unloads idle models itself.** Ares counts reads of
  `/metrics?model=` and `/props?model=` as use, and the statistics sampler
  makes them every second, so Ares' own `idle-unload` never fires; see
  `src/idle.rs`.

- **Ares changes.** Options appear and disappear between Ares commits (an
  older build lacked `--vram` and exited with code 2). Every flag Easy-Ares
  emits is checked against the build's `--help` first
  (`src/capabilities.rs`); keep it that way. `ares --self-check` (since
  `192928b`) checks the machine instead of serving, so Easy-Ares refuses its
  flags in extra arguments; run it by hand (`ares --self-check quick
  --self-check-models ~/models`), it writes a JSON report and a summary.
- **One Ares, one build.** Ares runs the active configuration's build and
  only the configurations on that build are in its preset; the others are
  `needs_restart` in `/v1/models` until one of them is activated.
- **Ares reads the preset only at startup.** No live reload; use the staged
  apply.
- **Apply is asynchronous.** `POST /apply` returns an operation id; poll it
  or watch `/events`.
- **`/health` is not readiness.** Wait for the model's status in Ares'
  `/v1/models` (or Easy-Ares' `/stats`). Easy-Ares' public `/v1/models` lists
  favorites only.
- **Tokenless admin trusts the peer address.** Behind a reverse proxy set
  `admin_auth = "token"`.
- **Graceful shutdown** relies on a watch channel that ends SSE streams;
  keep it.
- **Ares counters reset at each load**; rates treat a decrease as a reset.
- **Browsers allow six connections per server.** A dashboard tab holds one
  SSE stream (`/events`), plus the log stream on the Logs page only. Put new
  live data on `/events`.
- **The apply shortcut** skips a restart only when the preset matches both
  the last applied hash and `state/preset.ini` on disk, and the running Ares
  was started as it would be now (`Supervisor::starts_differently`): the
  VRAM limit and the server settings are arguments, not preset lines.
- **Talk to the running Ares with `Supervisor::client`**, not
  `AresClient::from_settings`: a saved address or key waits for a restart.
- **Writing speed depends on the text** (drafts are accepted more on some
  replies); compare with 3 replies or more. The test bench asks for long
  replies and no longer forces them past their end (`ignore_eos`), where
  models repeat themselves.
- **The 27B keeps a recurrent state**: Ares resumes a cached prompt only at
  a checkpoint (end of a prompt, a message boundary, or every 8,192 tokens
  inside a message). A prompt changed inside a message replays from the last
  one; the test bench's warm run is a conversation's next turn for that
  reason.
- **The Flash-Next estimate** is from Ares' placement rules, checked against
  eight loads (marked *rough*), until a load with the same K/V format,
  parallel requests, drafter and step rows calibrates its expert slots
  (marked *measured*). Flash-Next logs no "taken" summary, so test runs
  show no VRAM taken for it.

## Documentation map

| File | Purpose |
|---|---|
| [README.md](../README.md) | What it is, quick start, data locations |
| [AGENTS.md](../AGENTS.md) | Rules and extension points for coding agents |
| [roadmap.md](roadmap.md) | Status and the remaining work, in order |
| [dashboard.md](dashboard.md) | How to use every dashboard page, with screenshots |
| [architecture.md](architecture.md) | Components and data flow |
| [configuration.md](configuration.md) | The settings file and configuration fields |
| [admin-api.md](admin-api.md) | Every admin route |
| [mcp.md](mcp.md) | The MCP server and its tools |
| [memory.md](memory.md) | How the memory estimate works |
| [recommendations.md](recommendations.md) | Recommended settings, what the setup does when they do not fit, undo |
| [tests.md](tests.md) | Test runs: the tests, the standard plan, storage and comparison |
| [ares-builds.md](ares-builds.md) | Ares build design, decisions, Phases A to D |
| [desktop.md](desktop.md) | The desktop app, Ares from GitHub, the AppImage |
| [updates.md](updates.md) | Easy-Ares owns Ares: update channels and what is next |
| [self-update.md](self-update.md) | Easy-Ares updating itself, version numbers, publishing a release |
| [ares-compatibility.md](ares-compatibility.md) | What Easy-Ares relies on in Ares |
| [development.md](development.md) | Build, test and debug workflow |
| [research/memory-measurements.md](research/memory-measurements.md) | The real loads behind the estimate |
| [research/defaults-against-tuning.md](research/defaults-against-tuning.md) | Recommended, Ares' own and auto-tuned settings on 6–16 GB cards with 24–64 GB RAM |
| [research/auto-tune-results.md](research/auto-tune-results.md) | What auto-tune found for nine quants on the development machine |
| [research/auto-tune-small-machines.md](research/auto-tune-small-machines.md) | Auto-tune on 6–12 GB cards and 16–32 GB RAM; batch and micro-batch measured |
| [research/llama-cpp-comparison.md](research/llama-cpp-comparison.md) | The 27B on Ares and llama.cpp; Ares `192928b` against `0a8ffef`, with and without the drafter |
| [research/flash-next-ram-levels.md](research/flash-next-ram-levels.md) | Flash-Next IQ4_XS at 90K with 64 to 16 GB of RAM |
| [research/qwen4-35b.md](research/qwen4-35b.md) | Qwen4-35B-A3B on Ares at 90K to 1M tokens: speed, the MTP block, VRAM and RAM |
| [research/tuners-and-dashboards.md](research/tuners-and-dashboards.md) | How other tools tune and estimate |
