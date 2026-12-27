# Ares compatibility

Easy-Ares treats Ares as an external, experimental service. This document
records exactly what Easy-Ares depends on and what must be checked when Ares
changes.

## Tested surface

Developed against Ares `main` at commit
`192928b85a6bb0446422dcb7517733395000fdc9` (2026-11-30); `0a8ffef` (2026-11-28) before it.
Tested with `e67c0cd` (2026-12-06), the first build that runs Qwen4-35B-A3B
and keeps a mixture's K and V in RAM (page 0 and the indexer keys of every
page in VRAM, prometheion/ares#201): the memory estimate follows that
placement, and a load recorded on an earlier build is translated to it. Its
options are those of `192928b` with only help texts changed; the reasoning
effort follows one rule (`none` and `off` switch thinking off, `medium` or
`high` that a template does not know is its default, prometheion/ares#202).
The catalog follows `fc3b54d` (2026-12-16): it adds `cache-write-budget`,
`max-request-context`, `mtp-window`, `ngram-table` and `step-profile`, and
`ares --check-preset` of that build accepts them as Easy-Ares writes them.
`--quant` and `--models-dir` serve only a model given by name, so Easy-Ares
leaves them out.
`31ab584` (2026-12-16) adds `keys` (the format of the indexer's pooled
keys, `f32` or `f16`) and `draft-device` (a mixture's DFlash drafter on a
GPU of its own); its `--check-preset` accepts them as Easy-Ares writes
them, and earlier builds refuse `keys`. Ares has kept the pooled keys in
`f32` since the indexer was built, one key per 4 tokens whatever the K/V
format: the memory estimate prices them so (1 byte per token and key
value, half with `keys = f16`) and reads the format from the load's plan
line. Save refuses what Ares refuses of `draft-device` at load: without a
DFlash drafter, with the MTP block on a GPU of its own, or on a GPU
the model uses (one `devices` names, or any GPU when `devices` is unset). `drafters = dflash` is the model's DFlash2 drafter that
Ares downloads (since `fc3b54d`), not a file. The line that ends a load
changed from "loaded in N s" to "weights on the devices and the engine
started in N s" (Ares `2a17813`); Easy-Ares ends a recorded load at its
event, `model_loaded`, which stayed.

Ares has no release. Treat this as a snapshot, not a version guarantee.

| Area | What Easy-Ares uses |
|---|---|
| Binary | `ares --version` output and exit behavior of a stored build (Easy-Ares builds Ares itself; it does not look on `PATH`) |
| Startup | `--models-preset`, `--host`, `--port`, `--timeout`, `--ram`, `--vram`, `--api-key-file`, `--allowed-hosts`, `--cors-origins`, `--backend`, `--log-format`, `--log-file`, `--log-text`. `--self-check` and its options, `--help-json`, `--check-preset` and `--list-devices` are refused in extra arguments: Ares would report and exit instead of serving |
| Preset | INI sections; `model`, `aliases`, `load-on-startup`, `idle-unload`; all model-scoped options |
| Model state | `GET /v1/models`, `GET /models/sse`, `POST /models/load`, `POST /models/unload` |
| Runtime | `GET /health`, `GET /props`, `GET /metrics?model=<id>` |
| Proxy | `POST /v1/chat/completions`, `/v1/completions`, `/v1/messages`, `/v1/responses`, `/v1/systemone`, token counting, `/tokenize`, `/detokenize` |
| Metrics | `ares_model_loaded`, request/token/cache/draft counters, KV gauges, latency histograms, Flash-Next expert metrics |
| Process control | SIGTERM for graceful stop, second SIGTERM to end requests, SIGKILL as last resort |

## Assumptions Easy-Ares makes

1. **The preset file is read at startup only.**
   - Ares has no reload endpoint.
   - Any preset-affecting edit requires stopping and starting Ares.
   - This is why the UI has staged editing and Apply & restart.

2. **Server scope versus model scope.**
   - `vram`, `host`, `port`, `timeout`, credentials, CORS and logs are
     server-wide.
   - `ram`, `cache`, `cache-size`, `queue`, `generation-floor`, `watchdog`,
     placement, sequence state, drafters, images, prompts, sampling and reply
     limits are model-scoped.
   - The catalog in `src/options.rs` mirrors those scopes.

3. **Ares refuses a preset whose model file is missing.**
   - Easy-Ares validates model and auxiliary paths before saving and before
     applying.
   - A bad option combination that only Ares knows is caught at apply and
     triggers rollback.

4. **Models are loaded on demand.**
   - Switching between already-applied configurations does not need a restart.
   - Ares unloads idle models or makes room for a requested model.
   - Ares' own `idle-unload` counts every call that names a loaded model as
     a use, including `GET /metrics?model=` and `/props?model=`, which the
     statistics collector makes every second, so Ares never sees the model
     idle. Easy-Ares therefore unloads idle models itself (`src/idle.rs`):
     a model whose request counters and running requests stand still for its
     `idle-unload` is unloaded through `POST /models/unload`. The preset
     still carries `idle-unload`. Upstream ask (prometheion/ares#306): do not
     count reads of `/metrics`, `/props` and `/slots` as use.
   - `/v1/models` status is used as the source of truth for loaded/loading/
     failed.
   - `GET /metrics` (plain or `?model=`) is answered only between the
     model's steps; one step of a long prompt (32K tokens, near a minute at
     1M) outlasts the collector's 5 s timeout, so the figures stand still
     until it ends. A test Ares' running request is therefore followed by
     its log lines (`started after …`, `prompt eval time`, `finished`),
     which arrive whatever the model is doing; how far a prompt read has got
     is estimated from the time since it started. Upstream ask (prometheion/ares#311):
     answer `/metrics` during a step.
   - A call that only counts tokens (`/tokenize` with messages,
     `/v1/messages/count_tokens`, `/v1/chat/completions/input_tokens`,
     `/v1/responses/input_tokens`) is prepared as a chat request and logged
     `request … taken` with an id of its own, then answered with no
     `started` or `finished` line (8ec55ba). Ares reports no queue length,
     so Easy-Ares matches these lines to the counting calls it makes or
     passes on (`src/requests.rs`). Newer builds (1c90f89f) log
     `request … counted` instead, which settles the call.
   - A request the engine does not take (a prompt too long for the context,
     an empty one) is logged `request … taken` and then refused in a line
     without its id (`POST /v1/chat/completions: 400
     context_length_exceeded: …`, 1c90f89f), with no `finished` line.
     Easy-Ares takes a 400 without an id as the end of the newest request of
     that route taken within 2 s and not started. A bad parameter reads the
     same though it was never taken: a request matched wrongly is put right
     when it starts.
   - Ares gives an unloaded model's VRAM back with a delay at times (8 GiB
     after about a minute, Flash-Next on 192928b), and refuses the next load
     meanwhile (503 `model_load_failed`, "the devices hold about 0 tokens").
     The gateway sends such a POST again after 10 s and then 20 s, only for
     refusals about room ("hold about", "no room", "do not fit"), and logs it;
     Ares refuses before it streams, so the client has received nothing yet.
     Fixed in Ares main on 2026-12-06 (prometheion/ares#157); the retry
     stays for older builds.

5. **Ares counters reset when a model loads.**
   - The statistics collector treats a counter decrease as a reset, not a
     negative rate.

6. **`--vram` cannot vary per model.**
   - An exclusive VRAM cap per configuration is implemented as an exclusive
     profile: unload others, restart Ares with that cap, preload.

7. **Ares owns the OpenAI/Anthropic shapes and errors.**
   - Easy-Ares proxies status codes, bodies and error shapes.
   - It only synthesizes errors for wrapper-level failures (Ares unreachable,
     admin auth, payload limit).

8. **Ares is Linux/CUDA-only.**
   - Easy-Ares itself builds on Linux without CUDA.
   - Model execution requires a supported NVIDIA GPU.

## Ares option catalog

`src/options.rs` contains the catalog used by the dashboard and validation. It
includes, for every option:

- flag and config key
- human label
- group/heading
- scope (`model`, `server`, `preset`, `easy`)
- control type
- default and help text
- choices, secret flag, advanced flag
- restart impact

Easy-Ares identifies the installed build by the SHA-256 of its binary and
reads its options once per build (`src/capabilities.rs`; each probe killed
after 8 s, like `ares --version`): from `ares --help-json` (Ares `9ff45848`,
2026-12-14, and later), else by parsing `ares --help`, which older builds
answer. The record is kept in `state/capabilities/<id>.json` with the raw
`<id>.help.txt` and `<id>.help.json`.

Before an apply stops Ares, a build with `ares --check-preset` checks the new
preset (written to `state/preset.check.ini`, with the start's model options
and environment; 60 s at most). Exit 1 refuses the apply with Ares' lines,
each named by its configuration (`<file>:<line>:` belongs to the section
above the line, `<file>: [<section>]:` names it); Ares keeps running. Exit 0
is logged; anything else (exit 2, a timeout), or a build without the flag,
skips the check, and the start's rollback catches what it would have. The dashboard hides options
the build does not take; saving or applying one is refused before Ares is
stopped, and Easy-Ares never starts Ares with a server flag the build lacks.
`GET /_easy/api/v1/options/check` reports:

- flags in Ares that are missing from the catalog
- catalog flags absent from the installed build
- flags Easy-Ares manages itself or never uses

Only catalog entries passed to Ares as `--flags` are compared, and `--no-x` is
treated as the off form of the switch `--x`.

Options a build has that the catalog does not describe appear in the
dashboard's advanced group "Other Ares options", with the build's own help
text; they are validated generically and passed through to Ares.

## When Ares changes

1. Read the Ares `docs/user/options.md` and `crates/server/src/options.rs`.
2. Capture `ares --help-json` and `ares --help` as fixtures in
   `tests/fixtures/ares-help/<commit>.json` and `.txt` and run the parser
   tests on them; fix the parsers in `src/capabilities.rs` (and bump
   `PARSER_VERSION`) if the format changed.
3. Update `src/options.rs` scopes, defaults, controls and help. When Ares
   renamed, removed or changed the meaning of an option, add it to
   `OPTION_CHANGES` with the first commit that has the change: that is
   what proposes the migration to configurations that use it.
4. Update `src/ares.rs` only if an HTTP shape changed.
5. Update `src/preset.rs` only if preset rendering changed.
6. Update this document with the new tested commit.
7. Run:
   ```sh
   cargo test --all-features
   cargo clippy --all-targets --all-features -- -D warnings
   ```
8. Run a manual test against a real Ares build: health, model list, one chat,
   one stream, load/unload, apply/rollback.

## Known limitations

- No live preset reload; apply restarts Ares.
- No load percentage; only status plus elapsed time and logs.
- Ares' per-model VRAM cap does not exist; use the exclusive profile.
- Request-level live progress is limited to the normal Ares stream and
  aggregate counters.
- The memory estimate's load measurements (`LoadRecorder` in
  `src/memory.rs`) and the recent requests (`src/requests.rs`) are read
  from the English text of Ares' log lines. When Ares rewords one, the
  figure is lost. Easy-Ares then warns on the Overview and in the log
  (`src/logwatch.rs`): when Ares' `/metrics` counts finished requests or
  `/v1/models` shows a model loaded and no line was read for it, or when
  finished requests or a load lack the figures of a line they always have.
  It cannot tell for lines Ares writes only sometimes (draft acceptance,
  images, RAM), for the token counts inside a line, or while Ares logs as
  text or below level info: check those after an Ares upgrade.
  [ares-builds.md](ares-builds.md) §15 lists what Ares could report as data
  instead.
- A dense model's DFlash drafter is sized from its file as Ares sizes it
  (`dflash::bytes_of`), in the forms Ares writes of it in four and two bits
  (`drafters::Full`) and tried in Ares' order (`load/drafters.rs`,
  `decide`), all as of Ares b1d142c5. When Ares changes these, the estimate
  drifts; the ledger Easy-Ares records with each load shows how far
  ([memory.md](memory.md#dflash-drafters-muse-glimmer)).
- Ares' experimental API may add or rename fields. Easy-Ares reads unknown
  model fields tolerantly, but a renamed core field needs an adapter update.
- Easy-Ares knows the architectures Ares runs: `qwen35`, `qwen4exp` and
  `muse-glimmer` (`companions::ARCHITECTURES`). The scanner shows other GGUFs
  but Ares will refuse them at load. The list is not per build: `muse-glimmer`
  runs only on a build with Ares PR 431 (branch `model/muse-glimmer`), text
  only; an older build refuses it at load and the apply rolls back.
- Ares is not a stable dependency; pin a commit in your deployment notes.

## Version checks

Easy-Ares runs `ares --version` when starting and exposes it in `/status` and
the process state. It does not block startup on a mismatch. Use `doctor` and
`GET /options/check` after upgrading Ares.

A real example from development: an Ares build at commit `29c277e`
rejected `--vram` with `error: unknown option '--vram'`, while `0a8ffef`
accepted it. Easy-Ares now refuses such a start itself, naming the flag and
the build. Hardware defaults use the capability record, not their
own `--help` parsing.

Build identity, per-build options and the build store (Phases A and B) are
implemented: Ares runs from a stored copy of a build Easy-Ares made, so a new
build waits for a switch. Each configuration's compatibility with each build,
and migrations for renamed or removed options, are in
[ares-builds.md](ares-builds.md) (Phase C).
