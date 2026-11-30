# Handoff

> Updated 2026-11-29 for the next agent picking up Easy-Ares.

## Current state

Easy-Ares has a working Rust MVP:

- supervisor for a child Ares process
- configuration store with per-model options
- deterministic Ares preset rendering
- staged apply with automatic rollback
- OpenAI/Anthropic-compatible gateway with streaming passthrough
- favorites exposed through `/v1/models`
- live statistics from Ares metrics, `nvidia-smi` and `sysinfo`
- embedded dashboard with model/config editing, settings, logs and theme
- admin API + SSE
- tokenless localhost admin, token-required remote admin
- Rust fake-Ares test binary
- live VRAM/RAM estimate per configuration, calibrated on 22 real loads of
  the 27B and Flash-Next (`docs/research/memory-measurements.md`)
- Ares build identity and the options it accepts (`ares --help`)
- a build store: Ares runs from a stored copy, new builds are reported, the
  user switches (no rollback), the last builds are kept
- hardware detection and recommended runtime settings with autofill, markers
  and reset
- undo: draft undo/redo, saved revisions, trash, earlier applies
- auto-tune: a search for the longest context that loads and whether the
  drafter pays, ranked for a goal, the best turned into a new configuration,
  measured profiles used by later recommendations (`src/search.rs`)
- tuning jobs (test loads): candidates loaded on a real Ares, cold and warm
  prefill and writing speed measured, Ares put back; a heat safeguard
  (Settings → Tuning) stops a job at a set GPU temperature
- built-in sampling templates per model (`src/sampling.rs`; Thinking and
  Instruct for the Qwen3.8 27B); a new configuration starts from the first
- the K/V format is never tuned or chosen: q8 or what the user set; fewer
  bits are only suggested
- MCP server (`easy-ares mcp`)
- documentation and CI

Repository:

```text
https://github.com/EssEnn/Easy-Ares
```

`git log` names the latest commit. This note was last brought up to date
with the heat safeguard, build labels, undo of an apply restoring its
build, and the warm run as a conversation's next turn.

CI passes on `main`: format, clippy, tests, release build.

## Current runtime setup on the development machine

This is environment-specific; do not encode it into the application.

- Easy-Ares is running on `127.0.0.1:8080`
  (started detached from the repo with `./target/release/easy-ares`; output
  goes to `~/.config/easy-ares/logs/easy-ares.out`)
- Ares is managed on `127.0.0.1:18000`
- Ares program: `/home/mo/ares/target/release/ares`; Ares runs from its
  stored copy in `~/.local/share/easy-ares/builds/<id>/ares`
- Ares version at handoff: `0.0.1 (0a8ffef, 2026-11-28)`
- Configurations: `qwen38-27b` (`Qwen3.8-27B-UD-IQ3_XXS.gguf`, context
  90112, `ram 16G`) and `qwen38-flash-next` (Flash-Next UD-IQ4_XS in
  `~/Strata-data/models`, context 131072, `ram 50G`); both favorites
- Flash-Next's MTP drafter is in `~/Strata-data/mtp`; `~/Strata-data` is a
  model folder in Settings
- Model status: the 27B was loaded last (verify before relying on it)
- Global VRAM cap: `14.8G`
- OpenCode has a local provider `easy-ares/qwen38-27b` pointing at
  `http://127.0.0.1:8080/v1`

Do not print the admin token from `~/.config/easy-ares/easy-ares.toml` in logs
or documentation. It is local user data.

## What is already implemented

| Area | File |
|---|---|
| CLI | `src/main.rs` |
| Router composition | `src/lib.rs` |
| State/operations | `src/state.rs` |
| Config + settings store | `src/store.rs` |
| Option catalog | `src/options.rs` |
| Preset/CLI rendering | `src/preset.rs` |
| Ares HTTP adapter | `src/ares.rs` |
| Process supervisor | `src/supervisor.rs` |
| Public gateway | `src/gateway.rs` |
| Admin API/SSE/auth | `src/admin.rs` |
| MCP server | `src/mcp.rs` |
| Memory estimate | `src/memory.rs` |
| Ares build capabilities | `src/capabilities.rs` |
| Stored Ares builds | `src/builds.rs` |
| Hardware detection | `src/hardware.rs` |
| Recommended settings | `src/recommend.rs` |
| Revisions, trash, earlier applies | `src/history.rs` |
| Tuning jobs | `src/tuning.rs` |
| Auto-tune search, ranking, profiles | `src/search.rs` |
| Stats | `src/stats.rs` |
| GGUF scanner | `src/gguf.rs` |
| Embedded assets | `src/web.rs`, `web/` |
| Fake Ares | `src/bin/fake-ares.rs` |
| E2E test | `tests/e2e.rs` |

## What is deliberately not implemented

- auto-tune leftovers (`docs/auto-tune.md` section 17): parallel requests
  in a search (needs a concurrency benchmark), a CLI, a route listing the
  measured profiles
- config compatibility across Ares builds and pinning (`docs/ares-builds.md`
  Phases C and D; Phases A and B are done)
- request-level detailed tracing
- TUI
- chat playground
- multi-user accounts
- packaging/systemd unit

## Known issues and sharp edges

### Ares binary capability drift

During development, the configured Ares binary was an older commit (`29c277e`)
that did not accept `--vram`. Easy-Ares started Ares with a global VRAM cap and
Ares exited with code 2:

```text
error: unknown option '--vram'
```

The newer binary (`0a8ffef`) accepts it. Any feature that emits Ares flags must
check `ares --help` first. The auto-tune/safe-default design requires this.

### Preset changes restart Ares

Ares reads the preset only at startup. Easy-Ares has no live reload. Do not try
to update a running preset in place. Use the staged apply/rollback flow in
`src/admin.rs::do_apply` and `src/supervisor.rs::apply`.

### Apply is asynchronous

`POST /apply` returns an operation id. The actual stop/start/rollback runs in a
background task. Tests and UI must poll the operation or the SSE stream.

### Ares status is not readiness

`/health` answers before a model is loaded in preset mode. Wait for the
model's status in Ares' own `/v1/models`, or in Easy-Ares' `/stats` models,
to become `loaded`. Easy-Ares' public `/v1/models` lists favorites only, so
a probe that waits on it for a non-favorite never sees the load finish.

### Tokenless localhost relies on peer address

Admin auth uses `ConnectInfo`, not `X-Forwarded-For`. A reverse proxy on
localhost makes remote requests look local. Documented mitigation: set
`admin_auth = "token"` behind a proxy.

### Graceful shutdown

The HTTP server uses a shutdown watch channel because SSE connections would
otherwise keep graceful shutdown open forever. The supervisor is stopped after
the server drains, with a 10-second cap. Do not remove the watch-channel logic
or SSE shutdown handling.

### Stats counters reset at load

Ares counters restart when a model loads. Rate calculations must treat a
decrease as a reset, not a negative rate.

### Browser connection limit

Browsers allow six HTTP/1.1 connections per server across all tabs, and each
SSE stream holds one. A dashboard tab keeps only the events stream open, adds
the log stream on the Logs page, and closes both after 15 seconds in the
background. Six tabs shown side by side at once would still use them all.
Do not add another always-open stream; carry new live data on `/events`.

### Testing on this machine

Run a second Easy-Ares with its own data folder for hands-on tests, so the
live install and its settings stay untouched:

```sh
./target/release/easy-ares --home /tmp/easy-ares-test serve
```

with `[server] listen = "127.0.0.1:8093"`, `[ares] internal_listen =
"127.0.0.1:18093"` and `start_on_launch = false` in its `easy-ares.toml`,
and the real Ares as its program. The GPU is shared: unload the live
model first, or the test's loads fail for lack of VRAM. Stop processes
by pid, never with `pkill -f` (it matches the shell that runs it).

### Apply shortcut

`do_apply` skips the restart only when the rendered preset matches both the
last applied hash and `state/preset.ini` on disk. Without the second check a
missing preset file (settings copied to a new data directory) made Apply
fail with "no applied configuration"; the e2e test
`apply_installs_a_missing_preset_even_when_nothing_changed` covers it.

## How to run and verify

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo build --release
```

Fake Ares:

```sh
cargo run --features test-fixture --bin fake-ares -- \
  --models-preset /tmp/preset.ini --port 18000
```

Run Easy-Ares with isolated data:

```sh
EASY_ARES_HOME=/tmp/easy-ares-dev ./target/release/easy-ares
```

Dashboard:

```text
http://127.0.0.1:8080
```

## Next feature

`docs/auto-tune.md` is done: Phase 1 (hardware detection, recommended
settings, autofill, markers and reset), Phase 2 (undo), Phase 3 (tuning
jobs, `src/tuning.rs`) and Phase 4 (search, ranking, measured profiles,
tuned configs, `src/search.rs`). Its section 17 lists what is left. The
next track is `docs/ares-builds.md` Phases C and D. `docs/research/memory-measurements.md` is both the method and the
test oracle for the estimate.

Read it before touching the config UI or store.

`docs/ares-builds.md` Phases A and B are done: `src/capabilities.rs` identifies the
installed build and its options, the dashboard and the save, apply and start
paths use them; `src/builds.rs` keeps the copies Ares runs from and switches
between them. The owner's decisions are in its section 3. Phases C and D
(config compatibility, pinning) are next on that track. The plan contains locked
decisions; do not re-litigate them without the owner.

## Documentation map

| File | Purpose |
|---|---|
| `README.md` | User overview and quick start |
| `docs/dashboard.md` | How to use each dashboard page, with screenshots |
| `AGENTS.md` | Rules and architecture for coding agents |
| `docs/architecture.md` | Current implemented architecture |
| `docs/configuration.md` | Current config/settings format |
| `docs/admin-api.md` | Current admin API |
| `docs/ares-compatibility.md` | Ares assumptions and drift handling |
| `docs/development.md` | Build/test/debug workflow |
| `docs/auto-tune.md` | Auto-tune: all four phases done |
| `docs/ares-builds.md` | Ares builds: Phases A and B done, C and D proposed |
| `docs/memory.md` | How the memory estimate works |
| `docs/research/memory-measurements.md` | Real loads behind the estimate |
| `docs/handoff.md` | This file |

## Rules for the next agent

- Rust backend; JS dashboard only; **no Python**.
- No Node/npm build step.
- Do not link Ares crates.
- Keep model options per configuration; no hidden global model defaults.
- Only favorites appear in public `/v1/models`.
- Preserve the staged apply/rollback and security invariants.
- Run the full checks before committing.
- Never tune or pick the K/V format; never tune sampling or chat settings.
- Check features by hand against the real Ares, not only the fake (see
  "Testing on this machine").
- Commit, push and restart only when the owner says so.
