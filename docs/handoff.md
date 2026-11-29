# Handoff

> Written 2026-11-28 for the next agent picking up Easy-Ares.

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
- documentation and CI

Repository:

```text
https://github.com/EssEnn/Easy-Ares
```

The latest implementation commit is `8bed034` (`Make apply rollback safe and
surface preload failures`). Later commits are documentation only.

CI passes on `main`: format, clippy, tests, release build.

## Current runtime setup on the development machine

This is environment-specific; do not encode it into the application.

- Easy-Ares is running on `127.0.0.1:8080`
  (started detached from the repo with `./target/release/easy-ares`; output
  goes to `~/.config/easy-ares/logs/easy-ares.out`)
- Ares is managed on `127.0.0.1:18000`
- Ares binary: `/home/mo/ares/target/release/ares`
- Ares version at handoff: `0.0.1 (0a8ffef, 2026-11-28)`
- Active config: `qwen38-27b`
- Model: `Qwen3.8-27B-UD-IQ3_XXS.gguf`
- Context: `90112`
- Model status: loaded (verify before relying on it)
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
| Stats | `src/stats.rs` |
| GGUF scanner | `src/gguf.rs` |
| Embedded assets | `src/web.rs`, `web/` |
| Fake Ares | `src/bin/fake-ares.rs` |
| E2E test | `tests/e2e.rs` |

## What is deliberately not implemented

- auto-tune and hardware-safe defaults (this is the next feature; see
  `docs/auto-tune.md`)
- Ares build detection, per-build options and kept builds (proposed in
  `docs/ares-builds.md`)
- request queue and model scheduling (proposed in `docs/queue.md`)
- config revisions/trash/undo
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

`/health` answers before a model is loaded in preset mode. Wait for a model's
`/v1/models` status to become `loaded` when testing model loads.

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

### Apply shortcut with a missing preset

`do_apply` skips the restart when the rendered preset's hash matches the
last applied one. If `state/preset.ini` is missing (for example a settings
file copied to a new data directory), the shortcut then fails to start Ares
with "no applied configuration". `force: true` works around it; the
shortcut should also check the preset file on disk.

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

`docs/auto-tune.md` is the complete handoff plan for:

- hardware-aware safe defaults
- autofill + reset
- config revisions, trash and undo
- auto-tune jobs
- measured profiles
- tuned config creation

Read it before touching the config UI or store.

`docs/ares-builds.md` proposes Ares build detection, per-build option
filtering, config compatibility checks and a store of proven builds. Its
Phase A (capability probe) is a prerequisite of auto-tune Phase 1, so start
there. Confirm the proposed defaults in its section 3 with the owner first. The plan contains locked
decisions; do not re-litigate them without the owner.

`docs/queue.md` proposes a request queue in the gateway: `fifo` and `batch`
modes that order requests across models so Ares switches models less often,
keep-alives for waiting clients, an async job API and MCP tools that tell an
agent where its request is. Its section 23 lists the decisions to confirm
with the owner before implementation, including where it goes in the phase
order relative to `docs/ares-builds.md` Phase A and auto-tune Phase 1.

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
| `docs/auto-tune.md` | Proposed next feature |
| `docs/ares-builds.md` | Proposed Ares build and compatibility design |
| `docs/queue.md` | Proposed request queue and model scheduling design |
| `docs/handoff.md` | This file |

## Rules for the next agent

- Rust backend; JS dashboard only; **no Python**.
- No Node/npm build step.
- Do not link Ares crates.
- Keep model options per configuration; no hidden global model defaults.
- Only favorites appear in public `/v1/models`.
- Preserve the staged apply/rollback and security invariants.
- Run the full checks before committing.
- Commit and push to `main` when a coherent slice is done.
