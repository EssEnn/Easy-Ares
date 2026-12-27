# Agent notes for Easy-Ares

This file is the short instruction set for a human or coding agent picking up
the repository. The longer rationale is in `docs/architecture.md`.

## What this project is

Easy-Ares is a Rust control plane for the experimental [Ares](https://github.com/prometheion/ares)
inference server. It owns the public HTTP port, supervises Ares as a child
process, renders Ares preset files from named configurations, proxies the
OpenAI/Anthropic APIs, and serves a small embedded dashboard.

## Non-negotiable boundaries

1. **The product is Rust.** The backend, supervisor, gateway, config store,
   statistics, admin API and tests are Rust.
2. **The browser UI is the only JavaScript.** `web/app.js`, `web/style.css`
   and `web/index.html` are embedded with `rust-embed`. Do not add a Node or
   npm build step.
3. **No Python.** Do not add `.py` files, Python test servers, Python build
   scripts, Python documentation examples or Python CI steps. The fake Ares
   used for tests is the Rust binary `src/bin/fake-ares.rs`, enabled by the
   `test-fixture` feature.
4. **Ares stays an external process.** Do not link Ares crates; that would
   require CUDA to build Easy-Ares and couple the wrapper to Ares internals.
5. **Configurations are self-contained.** Every model-scoped option belongs to
   a configuration. Do not reintroduce hidden global model defaults. Global
   Settings is for shared/server values only.
6. **Favorites are the public model list.** `/v1/models` is generated from
   favorited, applied configurations. Do not expose every draft configuration.
7. **No prompt logging by default.** Keep Ares `--log-text` off unless the user
   explicitly enables it.

## Repository map

| Path | Responsibility |
|---|---|
| `src/main.rs` | CLI (`serve`, `desktop`, `doctor`, `token`, `mcp`, `model-info`, `systemd-unit`), listener, shutdown |
| `src/lib.rs` | Axum router composition |
| `src/server.rs` | Running Easy-Ares: listener, Ares at launch, orderly stop (`serve` and the desktop app) |
| `src/desktop.rs` | Feature `desktop`: the window (wry/tao, WebKitGTK) on the dashboard and the tray icon (ksni) |
| `src/releases.rs` | Ares from its releases: list them on GitHub, pick the file for this machine, check its SHA-256, unpack, store the program |
| `src/update.rs` | Easy-Ares updating itself from its releases: check, replace the program, restart in place, automatic updates |
| `src/state.rs` | `AppState`, operation records, shared counters |
| `src/store.rs` | Settings + configuration schema, validation, atomic persistence |
| `src/preset.rs` | Deterministic preset renderer and Ares CLI arguments |
| `src/options.rs` | The complete Ares option catalog: group, scope, control, tooltip, default, restart behavior |
| `src/ares.rs` | Small, tolerant HTTP client for Ares + `--version` and `--help` of a build |
| `src/capabilities.rs` | Ares build identity (SHA-256, version) and the options it accepts, from `ares --help-json` (`ares --help` for older builds) |
| `src/compat.rs` | A configuration's status on a build (verified … failed) and migrations for renamed or removed options |
| `src/builds.rs` | Stored Ares builds: the copy Ares runs, proven builds, retention, switching |
| `src/setup.rs` | One-button setup: apply, wait until the model is loaded, shorten a context Ares has no room for |
| `src/bench.rs` | A test Ares for one configuration, the benchmark, and who holds Ares meanwhile (`Maintenance`) |
| `src/testbench.rs` | Test runs: chosen configurations measured on a real Ares (speed, several at once, recall, answers), kept in `state/tests/` and compared |
| `src/service.rs` | `easy-ares systemd-unit`: a systemd user unit for this binary |
| `src/hardware.rs` | GPUs, CPU, RAM, storage and the Ares build for recommendations; hardware fingerprint |
| `src/recommend.rs` | Safe runtime settings per model and machine, with reasons; never sampling or chat |
| `src/companions.rs` | The drafters and image projectors a model can use, checked as Ares checks them, for the menus and recommendations |
| `src/relocate.rs` | Files configurations name that moved, found again by file name in the model folders |
| `src/sampling.rs` | Built-in sampling templates per model (its makers' recommended settings per mode) |
| `src/history.rs` | Saved revisions, trash and earlier applies, for undo |
| `src/idle.rs` | Unloads a model that went its configuration's idle time without a request |
| `src/supervisor.rs` | Child process lifecycle, health, logs, restart, apply/rollback |
| `src/gateway.rs` | Public proxy, `/v1/models`, API-key enforcement |
| `src/admin.rs` | Admin API, auth middleware, SSE, apply operations, filesystem browser |
| `src/mcp.rs` | `easy-ares mcp`: stdio MCP server, a client of the admin API |
| `src/memory.rs` | VRAM/RAM estimate per configuration, Ares load-log recorder, GPU budget |
| `src/requests.rs` | Recent requests from Ares' per-request log lines (counts and timings, never text) |
| `src/logwatch.rs` | Warns when Ares' log lines no longer read as `src/requests.rs` and `src/memory.rs` expect |
| `src/stats.rs` | Ares metrics parser, rates, GPU/host sampling, history |
| `src/gguf.rs` | Minimal metadata reader and model scanner |
| `src/web.rs` | Embedded dashboard assets |
| `src/events.rs` | The live event bus behind `/events` (SSE) |
| `src/util.rs` | Atomic writes, path expansion, time |
| `web/` | Dashboard HTML/CSS/JS |
| `tests/e2e.rs` | End-to-end test against the Rust fake Ares |
| `packaging/appimage/` | AppImage: `build.sh`, `AppRun`, the `.desktop` file |
| `docs/desktop.md` | The desktop app: decisions, design, AppImage, next steps |
| `docs/updates.md` | Ares updates: Easy-Ares owns Ares (no program path), installed from its releases, next steps |
| `docs/self-update.md` | Easy-Ares' own updates, version numbers, publishing a release |
| `docs/simple-mode.md` | Dashboard modes (Auto, Basic, Advanced), the configuration wizard, Ares from releases: decisions and design |
| `docs/recommendations.md` | Recommended settings, what the setup does when they do not fit, undo |
| `docs/tests.md` | Test runs: the tests, the standard plan, storage and comparison |
| `docs/ares-builds.md` | Ares builds: identity, capabilities, the build store, config compatibility and a build per configuration (done) |
| `docs/memory.md` | The memory estimate: what is counted, measured and shown |
| `docs/mcp.md` | `easy-ares mcp`: setup, tools and limits |
| `docs/research/` | Measurements on real Ares behind the estimate and recommendations |
| `docs/roadmap.md` | Status and the remaining work, in order |
| `docs/handoff.md` | Current state and known issues for the next agent |
| `docs/` | Architecture, configuration, API, compatibility, development |

## Ares integration rules

Ares is experimental. Keep its surface isolated.

- All endpoints Easy-Ares calls are in `src/ares.rs`.
- Preset rendering and Ares CLI flags are in `src/preset.rs`.
- Ares option metadata is in `src/options.rs`.
- Parsing of Ares responses is tolerant. Prefer `serde_json::Value` or
  `#[serde(default)]` DTOs when Ares is likely to add fields.
- Never assume the preset can be reloaded. Ares reads it at startup. Any
  preset-affecting edit requires the staged apply/restart flow.
- Ares `--vram` is server-wide; everything else memory-related is model-scoped
  (`ram`, `cache`, `cache-size`, `queue`, `generation-floor`, `watchdog`).
  Do not pretend per-config VRAM works without an exclusive restart.
- Ares rejects unknown model files at preset parse time. Fail early and show
  the error; the apply flow rolls back.

### Adding a new Ares option

1. Add or update the `OptionSpec` in `src/options.rs` (key, flag, group, scope,
   control, default, summary, help, choices, restart behavior).
   Configuration options are advanced (hidden by default) unless wrapped in
   `basic!`; keep `basic!` for settings most users change.
   The dashboard shows the text as written, in the tooltip: `summary` (one
   plain sentence) first, then `help` (when to change it, units, limits) and
   `default`; the Settings page also shows `summary` under the label. Follow the rules at the top of `OPTIONS` and the Ares
   option reference, not the clipped style of `ares --help`; a test checks
   the summary shape.
2. If it has a non-trivial type, extend `options::validate_value`.
3. Add preset rendering if it is special (paths, repeated `chat-var`, list
   joining, JSON).
4. The dashboard reads the catalog from `GET /_easy/api/v1/options`; no manual
   UI wiring is normally needed.
   The catalog is merged with the installed build: an option the build does
   not take is hidden and refused, so a new option only works once the
   installed Ares has it.
5. Add a unit test and, when the option affects startup, run the fake-Ares
   end-to-end test.
6. Update `docs/ares-compatibility.md` if the upstream contract changed.

Never hard-code a second copy of an option in `web/app.js`.

## Configuration rules

- `Config` is the source of truth: id, name, model, aliases, favorite,
  `load-on-startup`, `idle-unload`, exclusive VRAM, its Ares build
  (`ares_build`, empty follows Settings), and an options map.
- IDs are stable and URL-safe: letters, digits, `.`, `_`, `-`.
- Aliases must be unique and must not collide with another config id.
- Paths are stored as written but rendered absolute; `~` is expanded by
  Easy-Ares.
- Reject server-scoped options inside a configuration; they belong in Settings.
- Validate model/projector/drafter paths before saving.
- Keep preset rendering deterministic. Sort configurations and option keys.
- A favorite toggle is metadata-only and must not restart Ares.
- Name/metadata changes must not restart Ares.

## Apply lifecycle

The only safe order is:

1. Validate all configurations.
2. Render the preset and hash it.
3. Stop Ares gracefully.
4. Write the new preset, keeping the previous one.
5. Start Ares and wait for `/health`.
6. On failure, restore the previous preset, start it and report the captured
   log tail.
7. On success, persist the applied snapshot and preload the active config.

Do not write a preset and leave a running Ares pointing at the old one.

## Security invariants

- Default bind is loopback.
- Tokenless admin is allowed only from a loopback peer while
  `admin_auth = "localhost"`.
- Non-loopback admin requests always need the admin token.
- Mutating admin requests require `X-Easy-Ares-Request: 1`.
- Validate `Host` for tokenless local requests.
- Admin routes must not enable permissive CORS.
- `/v1` API keys are separate from the admin token.
- Never log secrets, prompts or replies by default.
- The filesystem browser is read-only and can be disabled.

## Statistics

- Ares metrics are Prometheus text; parse them in `src/stats.rs`.
- Counters reset when a model loads. Rate calculations must handle resets.
- Labels and histogram buckets are approximate but must remain honest.
- GPU sampling uses `nvidia-smi`; failure is reported, not hidden.
- Keep collection off the async worker (`spawn_blocking` for subprocesses).

## Style

- `cargo fmt` and `cargo clippy --all-targets --all-features -- -D warnings`
  must pass.
- Prefer small, named functions with a comment only where the reason is not
  obvious.
- Keep error messages actionable and include the option/file/field name.
- Use `anyhow::Result` at boundaries and `StatusCode` + JSON in handlers.
- Do not swallow errors silently unless the failure is genuinely optional
  (for example a best-effort unload during activation).

## Testing

```sh
cargo test --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --check
```

The end-to-end test starts the Rust fake Ares and exercises:
- supervisor start/stop
- `/v1/models` favorites
- JSON and streaming proxy
- tokenless local admin access and cross-site header enforcement
- config creation
- apply rollback (rejected preset, startup timeout, failed first apply)
- a preset a build with `--check-preset` refuses (the fake's variant
  `checks`), refused before Ares is stopped, naming the configurations
- an unchanged apply with the preset file missing
- Ares from its releases: a stand-in GitHub serves a release list and
  `.tar.gz` archives whose `ares` hands its arguments to the fake; the first
  release is listed, downloaded, checked, stored and applied, a newer one is
  stored but not switched to, a wrong checksum and a release with no file
  for this machine are refused storing nothing, a download under way stops
  with Easy-Ares; bad release settings are refused and `PUT /settings` keeps
  them; with nothing installed, apply says to install Ares; the dashboard
  mode is saved on its own
- Easy-Ares updating itself from a stand-in GitHub: a wrong checksum, a wrong
  version and a program that does not run change nothing; a build from source
  is not replaced; automatic updates do nothing while off and restart only
  once idle; the real program updates its file and comes back in the same
  process with the same arguments and Ares running
- an Ares build without some options (a copy of the fake with a marker
  appended): the dashboard marks them, save and apply refuse them before Ares
  is stopped, a start with an unsupported server flag is refused
- the setup (`POST /apply` with `fit`): done only once the model is loaded, a
  context Ares has no room for shortened as an undoable revision, a context
  Easy-Ares picked shortened to keep the drafter, or put back when no shorter
  one brings it back, the user's own kept, a
  model too large in any context, and one that takes Ares down twice; a
  failed one puts the context back, a crash without automatic restart ends
  it, a second one is refused, and an unload, undoing an apply or switching the
  build ends it
- test runs: two configurations (one that does not fit), all four tests, a
  size left out for the context, 503 and a refused restart while it runs, the run kept on disk, a standard run of one test, compare and CSV,
  rename and delete, and the coding challenge (two attempts, its room
  cut to the context, verdicts refused and saved, the mean score)
- closing Easy-Ares in a test run: the test Ares is ended though it still
  writes an answer, and the supervised one is not started again
- the build store: Ares runs from a stored copy, a new build is stored and
  used only after a switch, a build that fails to start stays selected (no
  rollback) and switching back restarts Ares
- a build per configuration: a new configuration takes the running build,
  activating one on another build restarts Ares there with only its
  configurations, loading it before is refused, and its build cannot be
  deleted
- config compatibility: a build without an option a configuration uses is
  flagged before any switch, the switch is refused, a migration drops the
  option as an undoable revision, or the switch keeps the configuration on
  its current build
- moved model files found again, and an apply error naming the
  configuration
- a request Ares refuses for want of room is sent again (a stand-in Ares)
- the exclusive VRAM limit, an argument: a change restarts Ares at the next
  apply or activation, and a rollback or an undone apply brings back the one
  Ares had
- a key or address saved while Ares runs does not cut Easy-Ares off from it
  (the fake wants the key it was started with)
- a restart after a crash that fails is tried again; a refused apply leaves the
  active configuration; a failed switch that changes the preset is not rolled
  back
- a build that words its log lines otherwise (the fake's variant `reworded`)
  is warned of, and one with the known lines is not

When changing the supervisor, add a test for the failure path. When changing
the preset renderer, add a golden-style assertion.

## Documentation

Update the relevant file when behavior changes:

- `README.md` — user-facing quick start and capabilities
- `docs/dashboard.md` — how to use each page; retake the screenshots in
  `docs/assets/` when a page changes visibly
- `docs/architecture.md` — component and data-flow changes
- `docs/configuration.md` — settings/config fields
- `docs/admin-api.md` — routes, auth, SSE shapes
- `docs/ares-compatibility.md` — upstream assumptions and limitations
- `docs/development.md` — build/test workflow

If a change makes an older statement false, delete it rather than adding a
contradictory note.

## Recommended settings and the setup

`docs/recommendations.md` is the specification. Locked decisions:

- there is no auto-tuner (owner, 2026-12-25): the recommendation is what the
  setup uses. Measurements that beat it improve `src/recommend.rs`
- recommend only runtime/memory/performance, never sampling/chat behavior
- never pick the K/V format: q8 or what the user set; fewer bits are only
  suggested. The same holds for the indexer keys' format (`keys`)
- the setup says a model is ready only when Ares has it `loaded`; Ares
  answers `/models/load` when the loading starts
- a context is shortened only when Ares has no room for it, or, when
  Easy-Ares picked it, to keep the drafter; always as a revision
- new configs autofill hardware-safe defaults, and sampling from the model's
  first built-in template (`src/sampling.rs`)
- reset and undo are required at draft, saved-revision, delete and apply levels

Do not add Python for probing, benchmarking or scripting. The fake Ares and
future fixtures stay in Rust.

## Commits

- Keep commits scoped and descriptive.
- Do not commit local data directories, generated presets, logs, tokens or
  model files.
- The remote is `https://github.com/EssEnn/Easy-Ares`.

## Ares builds and capabilities

`docs/ares-builds.md` is the design for Ares builds. Phase A (build identity
and the options a build accepts, `src/capabilities.rs`) and Phase B (the
build store and switching, `src/builds.rs`) are done; section 3 has the
owner's decisions. Ares always runs from a stored copy: anything that needs
the running build uses `Builds::current_binary`. A failed
switch is deliberately not rolled back. Phase D is done: a configuration
has an `ares_build` (empty follows Settings; a new one takes the build Ares
runs), Ares runs the active configuration's build, and the preset holds
only the configurations on it (`FileData::for_build`). Phase C is done:
`src/compat.rs` gives each configuration a status on each build and
applies migrations from `options::OPTION_CHANGES`, which you extend when
Ares renames or removes an option; the build store records where each
configuration loaded or failed.

## Desktop app

`docs/desktop.md` is the design. The desktop app (feature `desktop`,
`src/desktop.rs`) is a window and a tray around the same server `serve`
runs (`src/server.rs`); keep Easy-Ares logic out of it. Closing the window
keeps Ares running; Quit stops it. The AppImage links the system
WebKitGTK; do not bundle it.

## Ares updates: Easy-Ares owns Ares

`docs/updates.md` is the design. Easy-Ares runs only the Ares releases it
installed itself (`src/releases.rs`, owner 2026-12-21: releases only, no
building from source) and keeps them in its data folder. There is no
program path: never run, import, watch or change an Ares installed
elsewhere (`PATH`, a checkout's `target/`). Before the first install,
starts refuse with `builds::NO_BUILD`. A download is checked against its
SHA-256 before anything is stored; the first release becomes the one Ares
runs, later ones wait for a switch. Updates happen only when the user asks.
`ares.releases` is dashboard-only for MCP, like `ares.env`, and its
`api_url` only in the settings file. reqwest uses rustls with `ring`: call
`util::install_tls_provider` before building any HTTP client.

## Easy-Ares updates itself

`docs/self-update.md` is the design. Easy-Ares' version follows Ares' release
numbers; a fix between two Ares releases adds a build number (`0.1.0+1`). A
build from source never replaces itself. Nothing may change the installed
file before the download is checked and has run here, and automatic updates
stay off by default and wait until nothing is going on. `[update]` is not
reachable through MCP or `PUT /settings`. The release workflow's file names
and `Installation::asset_name` must match.

## Dashboard modes

`docs/simple-mode.md` is the design and holds the owner's decisions.
`[ui] mode` is `auto` (the default), `basic` or `advanced`; it changes only
what the dashboard shows (`basic-up` and `adv-only` classes, `modeAtLeast`
in `web/app.js`), never what the API, MCP or CLI can do. Every new
configuration is made with the wizard (`startWizard` in `web/app.js`). The
Tests page shows only in Advanced. Basic settings are the `basic!` options;
add to them only with the owner.
