# Roadmap

> Updated 2026-12-25. What is built, what is left, in the order to do it,
> and where each piece is designed. Read [handoff.md](handoff.md) first for
> how to run and test the project.

## Where the project stands

| Track | Status | Design |
|---|---|---|
| Core: supervisor, configurations, preset, apply with rollback, gateway, favorites, statistics, dashboard, admin API, MCP | Done | [architecture.md](architecture.md) |
| Memory estimate (VRAM/RAM per configuration, calibrated on real loads) | Done | [memory.md](memory.md) |
| Hardware detection, recommended settings with reasons, autofill, reset; undo (drafts, saves, deletes, applies) | Done | [recommendations.md](recommendations.md) |
| Sampling templates per model | Done | [dashboard.md](dashboard.md#sampling-templates) |
| Ares builds Phase A: build identity, options each build accepts | Done | [ares-builds.md](ares-builds.md) §17 |
| Ares builds Phase B: kept builds, switching, labels | Done | [ares-builds.md](ares-builds.md) §17 |
| Ares builds Phase C: config compatibility and migration | Done | [ares-builds.md](ares-builds.md) §8, §17 |
| Ares builds Phase D: a build per configuration | Done | [ares-builds.md](ares-builds.md) §17 |
| Idle unload (10 minutes by default), moved model files, Flash-Next sampling templates | Done | [dashboard.md](dashboard.md) |
| Tests page: test runs of chosen configurations (speed 1K to 1M, several at once, recall at depths, answers), a versioned standard test, kept and compared | Done | [tests.md](tests.md) |
| A systemd user unit (`easy-ares systemd-unit`); recent requests on the Overview; Flash-Next's estimate calibrated by its loads | Done | [dashboard.md](dashboard.md) |
| One-button setup: a model that fits, Ares installed, settings sized for the use, done only when the model is loaded (the context shortened when it has to be). The auto-tuner is removed | Done | [simple-mode.md](simple-mode.md) §5, [recommendations.md](recommendations.md) §5 |
| Desktop app: a window on the dashboard, a tray icon, an AppImage; Ares fetched from GitHub and built on request | Done | [desktop.md](desktop.md) |
| Up to date with Ares `31ab584`: its December options (`keys`, `draft-device`, the `dflash` drafter Ares downloads), the load-end line it reworded; context in use counted from the running requests; a larger micro-batch recommended for mixtures on CUDA | Done | [ares-compatibility.md](ares-compatibility.md) |
| Ares updates: Easy-Ares owns Ares (no program path; it runs only the releases it installed) | Done; the file picker is to be checked against the first release | [updates.md](updates.md) |
| Easy-Ares updates itself: a button and automatic updates in Settings, a release workflow, version numbers that follow Ares | Done; to be checked against the first two releases | [self-update.md](self-update.md) |
| Simple Easy-Ares: dashboard modes Auto / Basic / Advanced, a wizard for every configuration, Ares from releases only | In progress | [simple-mode.md](simple-mode.md) |

Locked decisions (owner): [recommendations.md](recommendations.md) §1 and
[ares-builds.md](ares-builds.md) §3. Do not change them without the owner.
The most important: recommendations never change sampling, chat or the K/V
format; a failed build switch is not rolled back.

## Next: smaller pieces, in order

| # | Piece | Why | Where |
|---|---|---|---|
| 0 | The first Ares release: check the file picker and archive layout against it, then retake the dashboard screenshots per mode | Release file names are not known yet; the screenshots show the dashboard before the modes | [simple-mode.md](simple-mode.md) §8 |
| 1 | Ares upstream asks: [ares-builds.md](ares-builds.md) §15, filed as prometheion/ares#305 to #314 on 2026-12-14: reads not counted as use, unknown metadata keys, checkpoints out of RAM answered with a 500, telemetry (`/metrics` during a step, waiting requests, the load plan and each request's record as data, memory held per model, load progress, expert figures per request, why Ares exited, thinking tokens, bad tool calls) and releases. VRAM back after an unload is fixed (#157). Help in JSON and the preset check are done (#325) and used: options from `--help-json`, a preset checked before Ares is stopped | Easy-Ares unloads idle models itself because its own polling keeps Ares' idle timer from running out; the memory estimate and the request list read figures from Ares' English log lines, which a rewording breaks (Easy-Ares warns of it) | [ares-builds.md](ares-builds.md) §15 |
| 2 | Read the Ares figures Easy-Ares ignores: outranked and displaced requests, prefix hits, graph failures, the SSD cache, checkpoint RAM, wasted expert reads, `/slots` | Ares already reports them; the Overview shows refused and cancelled requests, and could show SSD cache activity | `src/stats.rs`; [ares-builds.md](ares-builds.md) §15, end of "Telemetry" |
| 3 | Recommendations for several models sharing RAM, multi-GPU splits | Not needed on the development machine (one GPU) | `src/recommend.rs`; [recommendations.md](recommendations.md) §8 |

## Parked, not planned

- **Request queue and model-switch scheduling.** The owner's idea of
  queueing requests per model and batching them to save model switches is
  written up on the branch `docs/queue-proposal` (pushed, not merged). The
  owner asked to park it; do not build it unless asked.

## Known limits to keep in mind

- Ares is experimental and moves; `docs/ares-compatibility.md` lists what
  Easy-Ares relies on. Pin the Ares commit you test against.
- Writing speed depends on the text: drafts are accepted more on some
  replies (one setting gave 107 and 199 tok/s on two texts). Use at least
  3 repeats when comparing.
- The test bench's warm run is the conversation's next turn. A prompt
  changed in the middle of a message makes Ares replay from its last
  checkpoint (every 8,192 tokens inside a message) and is several seconds
  slower; that is Ares' design, not a fault.
