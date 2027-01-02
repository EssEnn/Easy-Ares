# Architecture

Easy-Ares is a Rust control plane in front of the experimental
[Ares](https://github.com/prometheion/ares) server. It does not link Ares; it
runs it as a child process and talks to it over HTTP.

```text
                       ┌──────────────────────────────────────────┐
                       │              Easy-Ares                    │
 Browser / agent ─────▶│  axum public router                      │
 OpenAI client  ──────▶│   ├─ /v1/models        generated           │
                       │   ├─ /v1/*             streaming proxy     │
                       │   ├─ /_easy/api/v1/*   admin API + SSE     │
                       │   └─ /                 embedded dashboard  │
                       │                                          │
                       │  config store ──▶ preset renderer        │
                       │  supervisor ────▶ child process          │
                       │  stats collector ◀── /metrics, /models   │
                       └───────────────┬──────────────────────────┘
                                       │ HTTP + process control
                                       ▼
                       ┌──────────────────────────────────────────┐
                       │  Ares :18000 (managed child)              │
                       │  --models-preset <generated preset>       │
                       │  on-demand load / unload                  │
                       └──────────────────────────────────────────┘
```

## Trust boundaries

| Boundary | Rule |
|---|---|
| Public `/v1` | Optional API key. Proxied to loopback Ares. |
| Admin API | Tokenless from a loopback peer in `admin_auth = "localhost"`; token required from non-loopback peers or in `admin_auth = "token"`. |
| Admin mutations | Require `X-Easy-Ares-Request: 1`, JSON content type, and a same-origin `Origin` when present. |
| Ares | Bound to loopback by default; Ares may have its own API key. |
| Filesystem browser | Read-only, admin-only, disableable. |
| Logs | Prompts/replies off unless `log-text` is explicitly enabled. |

The dashboard is a client of the same admin API. No UI-only authorization
exists.

## Components

### `AppState` (`src/state.rs`)

Shared handles:

- `Arc<Store>` — settings, configurations and the applied snapshot
- `Supervisor` — process lifecycle
- `Stats` — latest snapshot and history
- `EventBus` — broadcast SSE events of kind `stats`, `process`, `configs`,
  `operation`
- operation registry for apply/restart jobs
- counters for active proxied requests and proxy failures

### Store (`src/store.rs`)

A single TOML file at `~/.config/easy-ares/easy-ares.toml` by default:

- `server` — public listen, admin auth/token, client API key
- `ui` — the dashboard mode (auto, basic, advanced), density, chart window,
  reduce motion, time format
- `ares` — internal listen, environment, log, timeouts, restart policy,
  shared server options, and `releases`: where Ares is installed from
- `models` — model directories and scan behavior
- `configs` — a list of self-contained model configurations
- `applied` — the last configuration snapshot and preset hash Ares accepted
- `active` — the dashboard's active configuration

Writes are atomic (temp file + rename) with mode `0600`; a process lock prevents
two Easy-Ares instances from writing the same store.

`Config::validate` owns field validation. The global `pending()` check compares
current configurations with the applied snapshot by save time
(`updated_at`). A save that is the same for Ares as the applied version takes
the applied copy's time (`FileData::saved_at`), so it is not pending: one
that changes only what Ares never sees (name, favorite, the
recommendation; `Config::same_for_ares`), an undo, an edit typed back, a
configuration kept on its build.

### Preset renderer (`src/preset.rs`)

Renders one Ares preset section per configuration:

```ini
[id]
model = /absolute/path.gguf
aliases = a,b
load-on-startup = true
idle-unload = 30m
context = 32768
ram = 24G
...
```

Paths are expanded and made absolute. Values are validated for INI safety.
`chat-var` arrays become repeated lines. The renderer also builds the Ares CLI
arguments for server-scoped options and refuses `extra_args` that would collide
with flags Easy-Ares manages.

The output is deterministic so its SHA-256 can identify an applied snapshot.

### History (`src/history.rs`)

Every configuration save adds a revision (the last 20 per configuration, in
`state/config-history.jsonl`), a delete moves the configuration to
`state/trash.json` (30 days), and every apply keeps the preset it replaces
(the last 5, `state/applied-history.json`). Undoing an apply runs the kept
preset through `Supervisor::apply`, so it has the same rollback.

### Hardware and recommendations (`src/hardware.rs`, `src/recommend.rs`)

`hardware` reads the GPUs (`nvidia-smi`), CPU features and RAM (`/proc`), free
space and drive type of the prompt-cache folder, and the Ares build, and
hashes the stable parts into a fingerprint. `recommend` turns a model and
that reading into safe runtime settings with a reason each: it searches the
K/V format and context with `memory::estimate`, matches the model's own
projector and drafter files, sizes the prompt cache from free space, and
drops options the build lacks. It only reads; the dashboard fills a draft
with it, and a saved configuration keeps the recommendation as metadata.

### Ares builds (`src/capabilities.rs`, `src/builds.rs`)

Identifies an Ares binary by its SHA-256 (cached by size, mtime
and inode) and the version, commit and date it reports, and reads its
`--help-json` (`--help` text for older builds)
into a capability record: every option with its short form, value kind,
default, choices, group and, from `--help-json`, scope. The record is kept per build in
`state/capabilities/`. `GET /options` marks catalog options the build does not
take; saving a configuration, applying, and starting Ares refuse an option or
flag the build lacks, before anything is stopped.

The build store keeps a read-only copy of each build
(`~/.local/share/easy-ares/builds/<id>/ares`) and the supervisor always starts
Ares from a kept copy, after checking its hash: the active configuration's
own build (`ares_build`), else the build chosen in Settings. Every build in
the store is one Easy-Ares installed itself (`src/releases.rs`); no Ares outside the
data folder is run or watched ([updates.md](updates.md)). The supervisor reports each run's start and
end, and the stats loop reports loaded models, so a build is marked proven
once a configuration ran on it without a crash, and each configuration
remembers its last good build. A new build waits for the user to switch;
switching is not rolled back. Capability checks of a configuration read its own build; the hardware
card and recommendations read the Settings build.

### Ares releases (`src/releases.rs`)

The only way Easy-Ares gets Ares. A check lists the releases of the
configured repository from the GitHub API; a download picks the file for
this OS, architecture and GPU backend, streams it into the data folder,
checks its SHA-256 (GitHub's `digest`, else a checksum file of the
release), unpacks it (`tar` + `flate2`) into `releases/<tag>/` and hands the
`ares` program to `Builds::import`, labelled `release <tag>`. Jobs run one at
a time; a cancel or Easy-Ares stopping ends a download under way. HTTPS is
reqwest on rustls with the `ring` provider (`util::install_tls_provider`).
See [updates.md](updates.md).

### Easy-Ares updates (`src/update.rs`)

Easy-Ares replacing its own program from its GitHub releases, with the
download code of `src/releases.rs`. The new program is run once
(`--version`) beside the installed file, then renamed over it. A restart asked
for ends `server::run` like a stop does (Ares, test runs and downloads end),
which returns a `Relaunch`: `serve` and the desktop app then `exec` the new
program, so the process id and the arguments stay. Two environment variables
tell it whether Ares ran and whether the window was hidden. Automatic updates
are one task (`Updater::run_automatic`) that also decides when Easy-Ares is
idle. See [self-update.md](self-update.md).

### Ares adapter (`src/ares.rs`)

A small tolerant HTTP client:

- `GET /health`
- `GET /v1/models`
- `GET /metrics?model=<id>`
- `GET /props`
- `POST /models/load` / `POST /models/unload`
- `ares --version` of a stored build

Everything that assumes an Ares HTTP shape lives here. When Ares changes,
this is the first file to inspect.

### Supervisor (`src/supervisor.rs`)

Lifecycle:

```text
stopped ──start──▶ starting ──health──▶ running
   ▲                    │                  │
   │                    └──failure─────────┤
   └────────stop────────────────────────────┘
```

Details:

- runs only a stored build (`Builds::run_binary`): one Easy-Ares installed; with
  none stored it refuses to start and says to install Ares
- starts Ares in its own session (`setsid`) and sets a parent-death signal
- captures stdout/stderr into a bounded ring buffer and a broadcast stream
- waits for `/health` until the startup timeout
- marks unexpected exits failed and restarts with exponential backoff, up to
  `max_restarts` exits in a row; a run that stayed healthy for five minutes,
  or a start, restart or apply by hand, starts the count again. A restart that
  exits before it is healthy counts as one more exit and is tried again; a
  start by hand that fails is not repeated
- remembers what Ares was started with (arguments, address, keys): Easy-Ares
  talks to the running Ares with those (`Supervisor::client`) until it is
  started again, whatever Settings say meanwhile
- stops with `SIGTERM`, waits for the graceful timeout, signals again, waits
  10 s, and 2 minutes more for each loaded model with a `cache` folder, which
  Ares writes as it stops, then sends `SIGKILL`
- auto-restart is driven by a dedicated watchdog task, not the child monitor

### Apply and rollback

`Supervisor::apply` receives the rendered preset:

1. read the current preset; refuse what no preset can fix (API keys, the
   start's arguments)
2. when the target build has `--check-preset`, write the new preset to
   `state/preset.check.ini` and check it with the build, the model options
   of the start's command line and its environment (60 s at most); a
   problem refuses the apply, each line named by its configuration, and the
   running Ares is not touched. A build without it, or a check that cannot
   run, skips this step
3. stop Ares; a failed stop returns before anything is written
4. save the current preset as `preset.previous.ini`, then write the new one
5. start Ares and wait for health; a startup timeout waits for the unhealthy
   child to exit before returning
6. on start failure, restore the previous preset and start it again, with the
   build and exclusive VRAM limit it ran with; on a
   first apply with no previous preset, remove the rejected preset and leave
   Ares stopped
7. return a useful error with the captured log tail

The admin `apply` operation validates configurations first, renders and hashes
the preset, then calls the supervisor. A successful apply records an applied
snapshot. A no-op (same hash, and the running Ares was started with the
arguments, keys and environment it would get now: the VRAM limit is not in the
preset) only refreshes metadata and starts Ares if it was stopped. A failed
apply leaves the active configuration as it was. After either, the active configuration is preloaded; a preload
failure does not fail the operation but is appended to its message.

### Gateway (`src/gateway.rs`)

- Owns `GET /v1/models` and `GET /v1/models/{id}`.
- Proxies Ares' API: `/v1/*`, `/tokenize`, `/detokenize` and `GET /props`
  (and its CORS preflight). Every other path is answered 404: Ares' control
  routes (`/models/load`, `/models/unload`, `/models`, `/tools`, `/slots`,
  `/metrics`) are Easy-Ares' alone, so an API client cannot change what it
  runs. The path is checked as Ares will receive it, after dot segments
  (also percent-encoded ones such as `%2e%2e`) and backslashes are resolved,
  and the request is sent to Ares in that form.
- A CORS preflight (`OPTIONS` with `Origin` and
  `Access-Control-Request-Method`) passes without an API key: browsers send
  none with it. Ares answers it from `cors_origins`.
- Buffers a request body up to 64 MiB (Ares' limit) so it can enforce auth and
  instrument the request. Response bodies are streamed without buffering.
- Strips hop-by-hop headers, credentials and `accept-encoding`; injects the
  first of the configured keys; forwards Ares' status and error bodies.
- `/health` is answered by Easy-Ares so the wrapper is observable even when
  Ares is down.
- A POST that Ares refuses with 503 `model_load_failed` for want of room
  ("hold about", "no room", "do not fit") is sent again after 10 s and then
  20 s: Ares sometimes gives an unloaded model's VRAM back late. Other
  refusals pass through at once. Ares refuses before it streams, so the
  client has received nothing when the gateway retries.

`/v1/models` is generated from favorited configurations, with Ares status and
defaults overlaid when Ares is reachable. The context, reply limit and aliases
are the applied ones; `GET /v1/models/{id}` takes an alias too:

```json
{
  "id": "qwen27-fast",
  "object": "model",
  "owned_by": "easy-ares",
  "context_length": 32768,
  "aliases": ["default"],
  "status": { "value": "loaded" },
  "easy_ares": {
    "favorite": true,
    "config_name": "...",
    "applied": true,
    "active": true
  }
}
```

### Admin API (`src/admin.rs`)

Routes are versioned under `/_easy/api/v1`. See `docs/admin-api.md`.

Authentication middleware:

1. peer address comes from `ConnectInfo` (never from `X-Forwarded-For`)
2. token required when `admin_auth = "token"` or the peer is not loopback
3. tokenless loopback requests validate `Host`
4. mutations require `X-Easy-Ares-Request: 1`
5. an `Origin`, when present, must match `Host`

The admin API is the integration surface for scripts, the dashboard and the
MCP server (`src/mcp.rs`, see `docs/mcp.md`).

### Memory estimate (`src/memory.rs`)

Works out the VRAM and RAM a configuration needs and checks it against the
budget Ares would plan with (cap, reserves and 256 MiB unreserved, from
`nvidia-smi`). Facts come from the GGUF header (`gguf::read_layout`, cached
per file); a background task follows Ares' log and records the figures Ares
measures at every load in `state/memory-profiles.json`, which then
calibrate the formula. Blocking work (file reads, `nvidia-smi`) runs in
`spawn_blocking`. See `docs/memory.md`.

### Statistics (`src/stats.rs`)

Sampling loop, once per second:

- `GET /v1/models` for model state
- `GET /metrics?model=<id>` for each loaded model
- `nvidia-smi` for GPU utilization, VRAM, temperature, power, fan, clock
- `sysinfo` for host RAM/swap/CPU/load

Derived values:

- generated and prompt tokens/s from counter deltas
- requests/min
- TTFT mean and approximate p50/p90 from histogram buckets
- prompt, queue and inter-token times
- prefix-cache hit ratio
- draft acceptance
- context in use: each running request's prompt (from Ares' log) plus its
  share of the tokens written since the last sample, less what requests
  that ended meanwhile wrote; only requests the running Ares took count,
  and a request sent by an alias counts for its configuration. The pages
  cannot tell it: Ares puts every page a request fills into its prefix
  cache at once. The room is the pages × 128 tokens.
- Flash-Next expert hits/misses and wait time

Counter resets (Ares counters restart when a model loads) produce a zero rate
for that sample rather than a negative or huge value. A 15-minute history is
kept in memory for the charts.

The same loop feeds three more parts:

- **Idle unload** (`src/idle.rs`): a loaded model whose request counters
  and running requests stand still for its configuration's `idle-unload` is
  unloaded through `POST /models/unload`. Ares' own idle unload never fires
  under Easy-Ares on builds that count the `/metrics?model=` reads above as
  use.
- **The build store**: a configuration Ares reports `loaded` is verified on
  the running build, one it reports `failed` is recorded with Ares' reason
  (config compatibility, below).
- **Log wording** (`src/logwatch.rs`): requests and load measurements are
  read from Ares' English log lines. Each tick compares the lines read with
  Ares' own count of finished requests and with the models it reports
  loaded; when lines stay out, or lack figures several requests in a row,
  the snapshot's `warnings` say so. An idle Ares moves neither count.
- **Recent requests** (`src/requests.rs`): a separate follower of Ares'
  log keeps the last 100 requests from the lines Ares writes for each one
  (taken, started, eval times, finished, refusals): counts and timings,
  never text. The snapshot carries the newest 12 and the open count.
  Ares also logs "taken" for calls that only count tokens (`/tokenize`
  with messages, `/v1/messages/count_tokens`, the `input_tokens` routes)
  and then nothing more. It reports no queue and does not admit requests
  in order, so Easy-Ares matches these lines to the counting calls it
  makes or passes on (`Requests::count_call`, from the gateway and the
  test bench): a "taken" line read while one is open, or up to 2 s after
  it was answered, is left out of the list. A real request matched wrongly
  comes back with its next line. While a test run goes, the
  snapshot carries that Ares' requests instead, and the Overview says so.

### Moved model files (`src/relocate.rs`)

A configuration whose model, projector or drafter file no longer exists
blocks every apply (each checks every configuration's files). The
Configurations page lists such files and, when the model folders hold
exactly one file of that name, offers to point the configuration there, as
an undoable revision.

### Command line

`easy-ares mcp` is a client of the admin API of a running Easy-Ares;
`easy-ares systemd-unit`
(`src/service.rs`) prints a systemd user unit for the binary.

### Server and desktop app (`src/server.rs`, `src/desktop.rs`)

`server::run` binds the listener, starts Ares when settings ask for it and
stops Ares after the listener drains; `serve` runs it until a signal. The
desktop app (feature `desktop`) runs it on a tokio runtime while the main
thread runs the GTK event loop: a `tao` window holding a `wry` WebView on the
dashboard, and a `ksni` tray icon. Closing the window hides it; Quit stops
the server and so Ares. See [desktop.md](desktop.md).

### Web (`src/web.rs`, `web/`)

Static HTML/CSS/JS embedded with `rust-embed`. No Node/npm build. The app uses
`fetch` and a small SSE parser so it can send the admin token when needed.

Browsers allow six HTTP/1.1 connections per server across all tabs, so each
tab keeps as few streams open as it can: the events stream always, the log
stream only while the Logs page is shown. A tab in the background closes its
streams after 15 seconds and reopens them when shown again. The Overview
charts are filled from `GET /stats/history` (the last 15 minutes) when the
page opens and when a tab comes back, then from the events stream.

The dashboard has four pages:

- Overview: what Ares is serving with its process controls, speed tiles,
  token and GPU charts, GPU memory by owner (Ares, other programs, driver),
  RAM, and the models table; the chart window switch sits by the title
- Configurations: in Auto a card per configuration; in Basic and Advanced
  model/config dropdowns, starting points, a settings filter (Advanced),
  options with tooltips (a slider for the context length, buttons for short
  choices; Basic shows only the `basic!` options, plus any the installed
  Ares does not take), and the memory fit panel
- The configuration wizard (`/configs/new`, `/configs/<id>/setup`): model,
  settings and start; the same steps as the setup wizard
- Settings: the dashboard mode, Ares (releases: check, install, update) and
  builds, shared Ares settings, UI settings
- Logs: live Ares and Easy-Ares output

The setup wizard (`/welcome`) is a page without the sidebar that opens by
itself while there is no configuration: it chains the admin API the other
pages use (release download, `PUT /models/directories`, recommend, estimate,
create, apply with `fit`) and keeps only its step and
form in `localStorage`, so it resumes after a reload. Each phase of its
last step checks what exists before making it, so repeating one makes
nothing twice.

### GGUF scanner (`src/gguf.rs`)

Reads a bounded prefix of a GGUF file to extract architecture, name, context
length and block count. Groups the split files of one folder (a copy in
another folder is a model of its own), detects projectors/drafters and falls
back to filename quantization detection. It is intentionally not a full GGUF
implementation.

## Extensibility

Ares is experimental. The repository is arranged so upstream changes are local:

| Change | Touch |
|---|---|
| New Ares flag | `src/options.rs` (catalog + validation), maybe `src/preset.rs` for special rendering |
| New Ares endpoint | `src/ares.rs` |
| New preset semantic | `src/preset.rs` + tests |
| New dashboard feature | `src/admin.rs` + `web/app.js` |
| New stats metric | `src/stats.rs` |
| New server behavior | `src/supervisor.rs` |
| New client API | `src/gateway.rs` |

The option catalog drives the dashboard, so adding a normal option does not
require a second copy in JavaScript.

## The one-button setup (`src/setup.rs`)

`POST /apply` with `{"config_id", "fit": true}` is an apply that ends only
when the model is loaded. `setup::run` applies the configuration through the
same staged apply, asks Ares to load it and watches its status in Ares'
`/v1/models`: `/models/load` answers when the loading starts, not when it
ends. When Ares has no room for the context, or drops the drafter to make
room for a context Easy-Ares picked, the context is shortened, saved as a
revision and applied again. The operation's `message` says what it is doing
and, at the end, what changed. A failed setup puts the context back.
`setup::Current` allows one at a time and lets the admin routes end it, so an
unload is not undone by the next poll. See [recommendations.md](recommendations.md)
§5.

## Test Ares and benchmark (`src/bench.rs`)

`TestAres` starts an Ares of its own for one configuration: from that
configuration's build, on a free port, with a one-model preset and a
`LoadRecorder` on its log. It waits for the load and stops it by pid.
`Maintenance::claim` stops anything else from starting Ares meanwhile (the
gateway answers 503; admin routes that start Ares answer 409). The applied
preset is never written, so restoring is starting the supervised Ares again.

## Test runs (`src/testbench.rs`)

A run stops the supervised Ares and claims `Maintenance`. It loads each
chosen configuration on a `TestAres` from that configuration's build, runs
the tests asked for (speed and several-at-once use the benchmark in `src/bench.rs`;
recall and answers send their own chats through `AresClient::chat`), samples
GPU and process peaks every 2 s, and stops it. Runs are saved to
`state/tests/<run>.json` after every step and sent as `tests` events.
`compare` turns runs into rows, the settings that differ and warnings. See
[tests.md](tests.md).

## Config compatibility across builds

Every configuration has a status on every build (`src/compat.rs`):
verified, compatible, needs-migration, incompatible or failed, from the
options the build takes, the known option changes
(`options::OPTION_CHANGES`) and what the build store saw load or fail. A
migration renames or drops options, accepted line by line, as a revision.
A build switch refuses what the target cannot run unless the user keeps
those configurations on their current build. A configuration has
a build of its own: Ares runs the active configuration's build,
and its preset holds only the configurations on that build
(`FileData::for_build`, `Supervisor::start_on`). See
[ares-builds.md](ares-builds.md).

## Known trade-offs

- Applying a preset restarts Ares. Ares has no live preset reload.
- Ares' server-wide `--vram` cannot vary per model without an exclusive restart.
- Model load progress has no percentage in Ares; the UI shows elapsed time and
  logs.
- The dashboard is vanilla JS; this is deliberate to avoid a Node toolchain.
- Easy-Ares currently supervises one Ares process. Multiple independent Ares
  instances are out of scope.
