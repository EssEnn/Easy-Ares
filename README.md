# Easy-Ares

A Rust supervisor, configuration manager and OpenAI-compatible gateway for the
[Ares](https://github.com/prometheion/ares) inference server.

Easy-Ares owns the public port, runs Ares as a supervised child process, keeps
named model configurations on disk, and exposes favorites through
`GET /v1/models`. It also serves a live dashboard with model, cache, throughput
and GPU statistics.

> **Status: pre-release.** Ares itself is experimental and has no release. The
> two projects are developed against each other, not against a stable contract.
> Easy-Ares isolates the moving Ares surface behind a small adapter, but expect
> changes.

![Easy-Ares Overview: what Ares is serving, speed, and GPU and RAM use](docs/assets/dashboard.jpg)

![Configuration editor with the live memory fit](docs/assets/configurations.jpg)

How to use every page is in the [dashboard guide](docs/dashboard.md).

## What it does

- **Supervised Ares** — starts, health-checks, restarts and gracefully stops
  Ares; captures its logs; applies configuration changes with rollback.
- **Named configurations** — every model-scoped Ares option lives on that
  configuration, including per-model RAM, prompt-cache, scheduling and sampling
  settings. There are no hidden global model defaults.
- **Favorites as models** — only favorited configurations appear in the public
  `/v1/models`, and each one can be selected by an ordinary OpenAI or Anthropic
  client.
- **Live gateway** — proxies `/v1/chat/completions`, `/v1/completions`,
  `/v1/messages`, `/v1/responses`, `/props`, `/tokenize`, `/models/*` and
  streaming responses without buffering.
- **Live dashboard** — what Ares is serving with its process controls,
  generation and prompt speed, time to first token, prompt reuse, draft
  acceptance, GPU memory split between Ares and other programs, GPU load,
  temperature and power, and RAM. Light and dark themes; works on a phone.
- **Admin API + SSE** — the dashboard is only a client of the same API that
  scripts and the MCP server use.
- **Memory fit** — the configuration editor shows, live, how much VRAM and RAM a
  configuration needs, what it is for, whether Ares can load it and the largest
  context that fits, calibrated by what Ares measured at its last load. See
  [docs/memory.md](docs/memory.md).
- **Recommended settings** — a new configuration starts from what suits this
  machine (GPU, RAM, drive, Ares build): K/V format, the most context that
  fits, drafter, image projector, prompt cache and, for Flash-Next, the RAM
  budget. Each field says why, and resets to it. Sampling and chat settings
  are never touched.
- **Auto-tune** — finds the longest context that really loads, whether
  the drafter pays and whether a larger micro-batch reads faster, on the
  real Ares, times each setting cold and warm,
  ranks them for your goal and turns the best into a new configuration;
  later recommendations use what it measured. Ares is put back afterwards.
- **Sampling templates** — the settings a model's makers recommend per mode,
  one click each (Thinking and Instruct for the Qwen3.8 27B); a new
  configuration starts from the first.
- **Undo** — undo and redo while editing, the last 20 saved versions of
  each configuration, a 30-day trash for deleted ones, and undo of the last
  5 applies.
- **Keeps Ares builds** — runs Ares from a stored copy, so rebuilding Ares
  changes nothing until you switch; keeps the last builds to switch back to,
  and reads the options each build accepts from `ares --help`, hiding and
  refusing the rest before stopping Ares. Each configuration can stay on a
  build of its own: a new one stays on the build it was made on, and
  activating it restarts Ares on that build.
- **MCP server** — `easy-ares mcp` lets an AI agent check status, edit
  configurations and apply them over stdio. Access and executable settings stay
  dashboard-only. See [docs/mcp.md](docs/mcp.md).
- **Tokenless on localhost** — local admin access needs no token by default.
  Remote access always requires the admin token.

## Requirements

Easy-Ares itself builds on any Linux machine with a recent Rust toolchain.

Running Ares needs:

- Linux
- an NVIDIA Ampere (RTX 30) or Ada (RTX 40) GPU
- CUDA 13+ and `glslc` to build Ares
- an Ares binary built from
  [prometheion/ares](https://github.com/prometheion/ares)

Easy-Ares does **not** build, download or bundle Ares.

## Quick start

```sh
cargo build --release
./target/release/easy-ares
```

Open <http://127.0.0.1:8080>.

1. Open **Settings → Ares program** and point at your `ares` executable.
   **Detect** finds it; **Validate** checks `ares --version`. Add your model
   folders under **Model discovery**, and optionally a **VRAM limit** under
   **Memory limits**, then **Save settings**.
2. Open **Configurations**, choose a model and press **New configuration**.
   It starts with settings recommended for this machine (each says why) and
   the model's sampling template when it has one, such as Thinking for the
   Qwen3.8 27B. Pick a starting point (Chat, Coding or Long documents) or
   adjust the settings; each has a tooltip with its default and when it
   takes effect.
3. Check the **Memory fit** panel beside the settings: it shows the VRAM and
   RAM the configuration needs, whether it fits, and the longest context
   that does.
4. Press **Apply & restart**. Easy-Ares writes a preset, starts Ares and waits
   for `/health`, and rolls back if Ares does not start.
5. Leave **Favorite** on. Favorites appear in `/v1/models` and can be
   selected by any OpenAI-compatible client.
6. Optional: under **Test loads and auto-tune**, press **Find the best
   settings**. Easy-Ares loads the configuration on Ares with settings it
   chooses, measures memory and speed, ranks them and offers the best as a
   new configuration.

The [dashboard guide](docs/dashboard.md) walks through every page.

```sh
curl http://127.0.0.1:8080/v1/models

curl http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "qwen27-fast",
    "messages": [{"role": "user", "content": "Hello"}],
    "stream": true
  }'
```

## How it works

```text
Browser / agents / OpenAI clients
              │
              ▼
     Easy-Ares :8080
     ├─ /                    dashboard (embedded HTML/CSS/JS)
     ├─ /_easy/api/v1/*      admin API + SSE
     ├─ /v1/models           generated from favorites
     └─ /v1/*, /props, ...   streaming reverse proxy
              │
              ▼
     Ares :18000 (child process)
     ├─ --models-preset <generated preset>
     ├─ on-demand load/unload
     └─ CUDA / GPUs
```

Ares accepts all model configurations in one preset file. Easy-Ares renders
that file from its store, starts Ares with it, and proxies API traffic. Ares
loads a model when a request names it and unloads idle models when room is
needed, so switching between already-applied configurations does not require a
restart.

Ares reads its preset only at startup. Adding, removing or editing a
configuration therefore uses a staged **Apply & restart**:

1. validate all configurations;
2. render a new preset and compare its hash;
3. stop Ares gracefully;
4. install the new preset and start Ares;
5. roll back automatically if Ares does not become healthy;
6. preload the selected configuration.

## Configuration model

A configuration is a named, self-contained model + options pair:

```toml
[[configs]]
id = "qwen27-fast"
name = "Qwen 3.8 27B — Q4, 32k"
model = "/models/Qwen3.8-27B-UD-Q4_K_S.gguf"
favorite = true
aliases = ["default"]
load_on_startup = false
idle_unload = "30m"
exclusive_vram = ""

[configs.options]
context = 32768
ram = "24G"
cache = "~/.cache/easy-ares/prompts"
cache-size = "64G"
devices = "0"
split = "single"
kv = "q5"
parallel = 4
drafters = "mtp"
temperature = 0.6
top-p = 0.95
max-tokens = 8192
```

Everything Ares accepts in a model section is available here. The full catalog,
including tooltips, defaults and controls, is in `src/options.rs` and is returned
by `GET /_easy/api/v1/options`.

Global Settings contains only shared/server values: the Ares binary, internal
and public addresses, total server RAM, global VRAM cap, timeout, access,
logging, model directories and Easy-Ares behavior.

### Per-model memory

Ares supports per-model `ram`, `cache`, `cache-size`, `queue`,
`generation-floor` and `watchdog`, so these live on the configuration.
`vram` is the one server-wide memory cap in Ares. A configuration may set an
**exclusive VRAM cap**; activating that configuration unloads other models and
restarts Ares with that cap.

## Security

- Default bind: `127.0.0.1:8080`.
- Admin auth defaults to **tokenless on loopback**, token required from any
  non-loopback address.
- Mutating admin requests require `X-Easy-Ares-Request: 1`, a JSON content type
  and a same-origin `Origin` when present. This protects tokenless localhost
  from cross-site request forgery.
- Host headers are validated for tokenless local requests to prevent DNS
  rebinding.
- The public `/v1` API can require an API key. Easy-Ares validates it and
  injects it upstream; Ares itself stays on loopback.
- Ares prompt text logging is off by default.

Do not expose the dashboard or Ares to the internet without an API key and
admin token. For shared machines, set `admin_auth = "token"`.

## Data locations

By default:

```text
~/.config/easy-ares/easy-ares.toml   settings + configurations
~/.config/easy-ares/state/preset.ini generated preset currently used by Ares
~/.config/easy-ares/state/memory-profiles.json  what Ares measured when it loaded each model
~/.config/easy-ares/state/config-history.jsonl    saved versions of each configuration (last 20)
~/.config/easy-ares/state/trash.json              deleted configurations (30 days)
~/.config/easy-ares/state/applied-history.json    presets of the last 5 applies
~/.config/easy-ares/state/capabilities/         the options each Ares build accepts
~/.config/easy-ares/state/tuning/               tuning job reports
~/.config/easy-ares/state/tuning-profiles.json   what tuning measured, used by recommendations
~/.local/share/easy-ares/builds/                 kept Ares builds; Ares runs from here
~/.config/easy-ares/logs/            reserved for on-disk logs
```

Set `EASY_ARES_HOME` or pass `--home` to use another data directory (the
builds are then kept in `<home>/builds`).

## Commands

```sh
easy-ares                 # serve the dashboard and gateway
easy-ares serve
easy-ares doctor          # binary, GPU, model directories, config checks
easy-ares token           # print the admin token
easy-ares mcp             # MCP server on stdio for AI agents
easy-ares model-info F    # GGUF metadata and tensor sizes of a model file
```

## Development and tests

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

The integration suite uses a Rust fake-Ares binary, not Python:

```sh
cargo run --features test-fixture --bin fake-ares -- \
  --models-preset /tmp/preset.ini --port 18000
```

There is **no Python in this repository**, its build, its tests or its tooling.
See `AGENTS.md` and `docs/development.md`.

## Documentation

- [Dashboard guide](docs/dashboard.md)
- [Architecture](docs/architecture.md)
- [Configuration](docs/configuration.md)
- [Admin API](docs/admin-api.md)
- [MCP server](docs/mcp.md)
- [Memory estimate](docs/memory.md)
- [Research: other tuners and dashboards](docs/research/tuners-and-dashboards.md)
- [Research: memory measurements](docs/research/memory-measurements.md)
- [Ares compatibility](docs/ares-compatibility.md)
- [Development](docs/development.md)
- [Auto-tune and safe defaults — done](docs/auto-tune.md)
- [Ares builds and config compatibility — Phases A, B and D done, C proposed](docs/ares-builds.md)
- [Roadmap](docs/roadmap.md)
- [Handoff](docs/handoff.md)
- [Agent notes](AGENTS.md)

## Roadmap

Done: build detection (per-build options), kept Ares builds with
switching, a build per configuration, hardware-aware recommended settings with autofill and reset,
sampling templates, undo for edits, saves, deletes and applies, and
auto-tune (test loads, search, ranking, tuned configurations, measured
profiles).

Next:

- Config compatibility across builds: flag configs a new build breaks and
  offer migrations ([docs/ares-builds.md](docs/ares-builds.md), Phase C)
- More detailed request/stream statistics
- Native packaging and a systemd unit

The full list of remaining work is in [docs/roadmap.md](docs/roadmap.md);
to take the project over, start with [docs/handoff.md](docs/handoff.md).

## License

Apache-2.0. Ares is also Apache-2.0; see `LICENSE`.
