# Ares compatibility

Ares is an external program that Easy-Ares starts and talks to over HTTP.
This page says what Easy-Ares relies on, and what to check when Ares
changes.

## Tested with

Ares v0.1.2 (`a202083d`, 2027-01-01).
`ares::TESTED_ARES_COMMIT` holds the commit and `GET /status`
reports it. A test checks that the option catalog and that build's
`--help` name the same options.

Easy-Ares does not refuse other versions. It reads the options of each
build and offers only those ([ares-builds.md](ares-builds.md)). Builds from
`0a8ffef` (2026-11-28) on are read; older or newer ones may lack a figure or
an option.

## What Easy-Ares uses

| Area | What |
|---|---|
| Program | `--version`, `--help-json` (else `--help`), `--check-preset` |
| Start | `--models-preset`, `--host`, `--port`, `--timeout`, `--ram`, `--vram`, `--backend`, `--api-key-file`, `--allowed-hosts`, `--cors-origins`, `--log-format`, `--log-file`, `--log-text`. Options that make Ares report and exit are refused in extra arguments |
| Preset | INI sections: `model`, `aliases`, `load-on-startup`, `idle-unload` and the model options |
| Models | `GET /v1/models`, `GET /models/sse`, `POST /models/load`, `POST /models/unload` |
| State | `GET /health`, `GET /props`, `GET /metrics?model=<id>` |
| API passed on | `/v1/*`, `/tokenize`, `/detokenize`, `GET /props` |
| Log | the JSON log: the lines of a load and of each request |
| Stop | SIGTERM, a second SIGTERM to end requests, then SIGKILL. Ares writes its prompt cache as it stops, for up to 2 minutes a model; the kill waits for that |
| Releases | the tag, file names and archive layout in [updates.md](updates.md#picking-the-file) |

## Assumptions

1. **The preset is read only at start.** Every change to it needs a restart,
   which is why edits are staged.
2. **Scopes.** `vram`, the address, timeout, keys, CORS and logging belong
   to the server; everything else belongs to a model. A VRAM limit for one
   configuration therefore needs Ares to itself (the exclusive limit).
3. **A missing model file stops Ares** at start, so paths are checked before
   saving and applying.
4. **Models load on demand**, and `/v1/models` is the truth about what is
   loaded, loading or failed. `/models/load` answers when loading starts,
   not when it ends.
5. **Counters restart at each load.** A decrease is a reset, not a negative
   rate.
6. **Errors are Ares' own.** Easy-Ares passes status codes and bodies on, and
   writes its own only for failures of its own (Ares not reachable, keys,
   body size).
7. **Without `--drafters` the first load takes minutes.** Ares may download a
   DFlash2 drafter, then measures the drafters for up to 8 minutes and
   keeps the fastest. Recommended settings name the drafter where they find one,
   which skips this. A load may take 30 minutes before the setup gives up.

## GPUs

Easy-Ares needs no GPU to build or run. Ares runs on Linux:

| GPU | Runs through |
|---|---|
| NVIDIA RTX 30, 40 and 50 | CUDA, with an NVIDIA driver of the 580 series or newer |
| NVIDIA RTX 20, GTX 16, A100 | CUDA in the release; Ares has not checked it on such cards |
| AMD, and other discrete GPUs | Vulkan; a mixture of experts on AMD runs on one card |
| Intel and integrated GPUs | not supported by Ares 0.1.2 |

Mixtures of experts also need Linux 6.0 or newer with io_uring. Ares'
`docs/user/hardware.md` has the details. Easy-Ares reads GPUs with
`nvidia-smi`: on other GPUs it has no memory fit, no recommended context and
no GPU charts.

## The preset check

Before an apply stops Ares, a build with `--check-preset` checks the new
preset, written to `state/preset.check.ini`, with the start's model options
and environment (60 s at most). Exit 1 refuses the apply with Ares' lines,
each named by its configuration, and Ares keeps running. Exit 0 goes on.
Anything else, or a build without the flag, skips the check; the start and
its rollback then find the problem.

## Behaviour worked around

- **Idle models.** Older builds count reads of `/metrics`, `/props` and
  `/slots` as use, so their own `idle-unload` never runs out while Easy-Ares
  watches. Easy-Ares unloads idle models itself (`src/idle.rs`), on every
  build.
- **VRAM that comes back late.** Builds before 2026-12-06 may refuse a load
  right after an unload (503 `model_load_failed`). The gateway sends such a
  request again after 10 s and 20 s.
- **Figures during a long step.** `/metrics` can stand still while Ares
  works on a long prompt. A test run follows the log lines instead and
  estimates how far a prompt has got.
- **Token counts in the log.** Older builds log `taken` for calls that only
  count tokens, and nothing after it. `src/requests.rs` matches those lines
  to the calls Easy-Ares made or passed on. Newer builds log `counted`.
- **Refusals without a request id.** A 400 for a prompt that is too long ends
  the newest request of that route that was taken within 2 s.

## When Ares changes

1. Read Ares' `CHANGELOG.md`, `docs/user/options.md` and
   `docs/user/hardware.md`.
2. Replace the newest pair in `tests/fixtures/ares-help/` with
   `ares --help` and `ares --help-json` of the new commit, and set
   `ares::TESTED_ARES_COMMIT`. `0a8ffef.txt` stays: it is the oldest help
   that is read, and the fake Ares answers with it.
3. Run the tests. `the_catalog_covers_the_ares_it_is_made_for` names every
   option missing from the catalog or gone from Ares.
4. Update `src/options.rs`, and add renamed and removed options to
   `OPTION_CHANGES`.
5. Check the log lines read in `src/requests.rs` and `src/memory.rs`,
   architectures in `companions::ARCHITECTURES`, GPU classes in
   `hardware::CUDA_CLASSES`, and the release file names.
6. Try a real build by hand ([development.md](development.md#by-hand-with-the-real-ares)).

## Known limits

- The figures of loads and requests are read from the wording of Ares' log
  lines. When a build words one differently, `src/logwatch.rs` warns on the
  Overview. It cannot tell for lines that are only written sometimes, or
  while Ares logs as text or below level info.
- A DFlash drafter is sized the way Ares sizes it (as of `b1d142c5` and
  `b85c4346`); each load recorded shows how far the estimate is off
  ([memory.md](memory.md#dflash-drafters-muse-glimmer)).
- Decisions (`/v1/systemone`) are passed on, with the pictures Ares takes there
  from 0.1.2 on, but are not listed in Recent requests: Ares words their
  log line differently and logs no end for them.
- Easy-Ares knows the architectures `qwen35`, `qwen4exp` and `muse-glimmer`.
  Other GGUF files are listed as ones Ares does not run. The list is not per
  build: a build too old for a model refuses it at load, and the apply rolls
  back.
