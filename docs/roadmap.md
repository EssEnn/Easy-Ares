# Roadmap

> Updated 2026-12-01. What is built, what is left, in the order to do it,
> and where each piece is designed. Read [handoff.md](handoff.md) first for
> how to run and test the project.

## Where the project stands

| Track | Status | Design |
|---|---|---|
| Core: supervisor, configurations, preset, apply with rollback, gateway, favorites, statistics, dashboard, admin API, MCP | Done | [architecture.md](architecture.md) |
| Memory estimate (VRAM/RAM per configuration, calibrated on real loads) | Done | [memory.md](memory.md) |
| Auto-tune Phase 1: hardware detection, recommended settings, autofill, reset | Done | [auto-tune.md](auto-tune.md) §17 |
| Auto-tune Phase 2: undo (drafts, saves, deletes, applies) | Done | [auto-tune.md](auto-tune.md) §17 |
| Auto-tune Phase 3: tuning jobs (test loads, cold/warm prefill, heat safeguard) | Done | [auto-tune.md](auto-tune.md) §17 |
| Auto-tune Phase 4: search, ranking, tuned configurations, measured profiles | Done | [auto-tune.md](auto-tune.md) §17 |
| Sampling templates per model | Done | [dashboard.md](dashboard.md#sampling-templates) |
| Ares builds Phase A: build identity, options each build accepts | Done | [ares-builds.md](ares-builds.md) §17 |
| Ares builds Phase B: kept builds, switching, labels | Done | [ares-builds.md](ares-builds.md) §17 |
| Ares builds Phase C: config compatibility and migration | **Next** | [ares-builds.md](ares-builds.md) §8, §17 |
| Ares builds Phase D: a build per configuration | Done | [ares-builds.md](ares-builds.md) §17 |

Locked decisions (owner): [auto-tune.md](auto-tune.md) §2 and
[ares-builds.md](ares-builds.md) §3. Do not change them without the owner.
The most important: tuning and recommendations never change sampling, chat
or the K/V format; a failed build switch is not rolled back; tuning never
overwrites a configuration.

## Next: Ares builds Phase C — config compatibility

Why: when a new Ares build drops or renames an option, the configurations
that use it fail at the next apply. Phase A already refuses such an apply
before Ares is stopped; Phase C tells the user beforehand and offers a fix.

Scope (design: [ares-builds.md](ares-builds.md) §8, §7.4, §11, §12):

1. A compatibility status per configuration against a build: `verified`
   (it loaded on that build), `compatible`, `needs-migration`,
   `incompatible`, `failed` (§8.2). The build store already records the last
   good build of each configuration (`src/builds.rs`), which is `verified`. Shown on the Configurations page and in
   Settings → Ares builds; the new-build banner says how many configurations
   a new build would break.
2. `OptionChange` notes in `src/options.rs` (renamed, removed, changed
   meaning) and a migration diff from them, accepted line by line, saved as
   an undoable revision (`src/history.rs` exists for that).
3. `GET /configs/{id}/compat?build=`, `POST /configs/{id}/migrate`.
4. Switching builds (`POST /ares/builds/{id}/activate`) lists the
   configurations the target build cannot run and offers to leave them out
   of the preset (§9.4 `exclude`).

Done when: a configuration using an option a new build lacks is flagged
before any switch, the migration is offered and undoable, and an e2e test
with a fake-Ares variant (`FAKE-ARES-VARIANT:no-<option>`) covers it.
Check by hand with the real Ares (`handoff.md` → Testing on this machine).

## Then: smaller pieces, in order

| # | Piece | Why | Where |
|---|---|---|---|
| 1 | Concurrency benchmark, then parallel requests in the auto-tune search | One-request timings cannot judge `parallel` 2 or 4: they need several requests at once and the summed throughput | `src/tuning.rs` `benchmark`, `src/search.rs` `planned_variants`; [auto-tune.md](auto-tune.md) §12.6 |
| 2 | Flash-Next estimate corrected by each measured load | Dense models are; the MoE estimate is fixed rules checked against eight loads, marked *rough* | `src/memory.rs` `estimate_moe`; [memory.md](memory.md) |
| 3 | `GET /profiles` and a view of the measured profiles | Today they are only read by recommendations (`state/tuning-profiles.json`) | `src/search.rs` `Profiles` |
| 4 | A context margin option for tuned configurations | A "longest context" result loads with no VRAM to spare and can fail another day when the desktop takes more (seen on the RTX 4080: room for the 27B moved from 100,480 to 89,984 tokens in a day) | `src/admin.rs` `create_tuned_config` |
| 5 | Ares upstream asks: `ares --help-json`, `ares --check-preset`, and reads of `/metrics` and `/props` not counted as use | Parsing human help text is the weakest part of build detection; a preset check would avoid most rollback restarts; Easy-Ares unloads idle models itself because its own polling keeps Ares' idle timer from running out | [ares-builds.md](ares-builds.md) §15 |
| 6 | Request-level statistics | Per-request timings and queue depth on the Overview | `src/stats.rs` |
| 7 | Packaging and a systemd unit | Today Easy-Ares is started by hand (see handoff) | new |
| 8 | Recommendations for several models sharing RAM, multi-GPU splits | Not needed on the development machine (one GPU) | `src/recommend.rs`; [auto-tune.md](auto-tune.md) §17 Phase 1 |
| 9 | A CLI for tuning | MCP covers agents; the dashboard covers people | `src/main.rs` |
| 10 | Flash-Next: shorten the recommended context when RAM is tight | UD-Q3_K_XL on 62.6 GiB: the experts fill the RAM budget and a 32K prompt is refused (507); see [research/auto-tune-results.md](research/auto-tune-results.md) | `src/recommend.rs` `moe_ram`, `src/memory.rs` `estimate_moe` |
| 11 | Read Flash-Next's load log into the measured loads | `LoadRecorder` only understands the dense plan lines, so tuning jobs record no VRAM or RAM for Flash-Next | `src/memory.rs` `LoadRecorder` |
| 12 | Shorten the context only for a context error | On a 6 GB card the dense weights do not fit at any length, yet the search halves down to 8,192 | `src/search.rs` `learn` |
| 13 | Keep a load for the drafter when the context search is long | IQ3_XXS and Q3_K_XL at 16 GB RAM: the context probes used every load and the drafter was never tried off | `src/search.rs` `next` |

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
- The tuning benchmark's warm run is the conversation's next turn. A prompt
  changed in the middle of a message makes Ares replay from its last
  checkpoint (every 8,192 tokens inside a message) and is several seconds
  slower; that is Ares' design, not a fault.
