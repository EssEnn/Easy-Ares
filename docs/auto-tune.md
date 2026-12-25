# Auto-tune and hardware-safe defaults

> **Status: all four phases done.** Hardware detection, recommended
> settings with autofill and reset (Phase 1), undo for drafts, saves,
> deletes and applies (Phase 2), tuning jobs that load candidates on a real
> Ares and put it back (Phase 3), and the search, ranking, measured
> profiles and tuned configurations (Phase 4) are implemented; section 17
> says where and what is left.

All admin routes in this document are under `/_easy/api/v1`.

## 1. Purpose

Easy-Ares currently treats every configuration as hand-authored. Users must
guess context size, KV format, parallelism, placement, cache limits and memory
caps for each model and GPU. That is exactly where Ares configurations fail:
the model loads on the author's card but not on a 12 GiB card, or a context
that fit before a driver update now fails, or a per-model RAM budget is too
large.

This feature adds two things:

1. **Hardware-safe defaults** — when a configuration is created, Easy-Ares
   detects the machine and prefills a conservative, explainable plan.
2. **Auto-tune** — an explicit maintenance job that loads the model with
   candidate settings, measures real memory and speed, and produces a new
   tuned configuration.

Auto-tune never silently replaces a configuration and never changes model
quality settings.

## 2. Locked decisions

These were agreed with the project owner and must be preserved.

| Decision | Value |
|---|---|
| Default tuning objective | `balanced` |
| Downtime during tuning | Allowed |
| Tuning result | A **new** config by default; tuning never overwrites a config by itself. The user may press **Use these settings** to write the result into the tuned config as a saved revision that Undo reverses (owner, 2026-12-18) |
| Tuning base | Any known config, or hardware defaults |
| Copy source | Any known config, or hardware defaults |
| Tuning scope | Runtime, memory, placement, cache, performance |
| Sampling / chat template | **Not tuned** |
| `expert-prune` | **Never** enabled automatically; it changes model output |
| K/V format (`kv`) | **Never** tuned or chosen: q8 (the default) or what the user set. Fewer bits change how the model answers; they are only suggested, with the context they would hold (owner, 2026-11-29) |
| Indexer keys' format (`keys`) | **Never** tuned or chosen, by the same rule as `kv`: f16 changes how the model answers too. f32 (the Ares default) or what the user set |
| New-config defaults | Autofilled, editable, clearly marked |
| Reset | Per field and whole runtime section |
| Undo | Drafts, saved revisions, deletes, last apply |
| Autofill source of sampling | The model's first built-in sampling template (its makers' recommended settings, `src/sampling.rs`), else Ares defaults (owner, 2026-11-29) |
| Copy behavior | Copies everything, including sampling/chat settings |
| Tuning base behavior | Copies everything, but only tunes runtime fields |

Assumption that must remain true unless the owner changes it:

- **Autofill from scratch takes sampling from the model's first built-in
  template (Ares defaults when there is none) and leaves chat settings at
  Ares defaults. Copying from an existing config copies everything. Tuning
  only changes runtime/memory/performance fields.**

## 3. Goals

- Prevent first-load failures caused by guessed memory settings.
- Make the first configuration useful without requiring Ares expertise.
- Find the largest safe context and a good speed/context balance for the
  actual hardware.
- Keep every change explainable and reversible.
- Make tuning results reusable through a measured profile cache.
- Keep Easy-Ares a Rust application with a small JS dashboard and **no
  Python**.

## 4. Non-goals

- Model quality tuning (temperature, top-p, min-p, DRY, mirostat, etc.).
- Prompt/chat-template tuning.
- Enabling output-changing options such as `expert-prune`.
- Comparing model quality across checkpoints.
- Multi-model scheduling optimization.
- Running a second Ares instance while the active one serves (the first
  version uses downtime; a future version may use idle GPUs).
- Automatically applying a tuned config. Creation is automatic; activation is
  a user action.

## 5. Vocabulary

| Term | Meaning |
|---|---|
| Hardware profile | Detected GPUs, CPU, RAM, storage, driver, Ares capabilities |
| Model profile | GGUF metadata and file facts |
| Recommendation | A proposed set of runtime options with reasons and estimates |
| Safe defaults | Conservative recommendation used when no measured profile exists |
| Tuning job | A maintenance operation that loads candidates and measures them |
| Tuning report | Candidates, measurements, ranking, logs and recommendations |
| Measured profile | Cached calibration values for one hardware/model/Ares tuple |
| Revision | Immutable saved snapshot of a config |
| Trash | Soft-deleted configs that can be restored |
| Applied snapshot | The config set and preset Ares last started with |

## 6. New code structure

Modules as built:

```text
src/hardware.rs       detection + hardware fingerprint (capabilities: src/capabilities.rs)
src/recommend.rs      safe-default and recommendation engine
src/sampling.rs       built-in sampling templates per model
src/history.rs        config revisions, trash, applied snapshots
src/tuning.rs         tuning jobs: maintenance, probe loads, benchmarks, heat safeguard
src/search.rs         candidate search, medians, ranking, measured profiles
web/                  UI additions only; no new framework
```

The planned `src/profile.rs` and `src/bench.rs` became `src/search.rs`
(profiles, ranking) and the benchmark in `src/tuning.rs`.

Existing modules to extend:

- `src/gguf.rs` — more metadata fields (heads, KV heads, experts, etc.)
- `src/admin.rs` — new routes and operation kinds
- `src/store.rs` — config tuning metadata, trash, revision references
- `src/preset.rs` — no semantic change, but tuning writes temporary presets
- `src/supervisor.rs` — support starting a temporary Ares with a different
  preset/port and stopping it without touching the active state
- `src/stats.rs` — expose hardware/profile details if useful
- `src/web.rs` / `web/app.js` — hardware card, recommended badges, undo,
  history, trash, tuning wizard

`src/ares.rs` remains the only place that knows Ares HTTP shapes.
`src/options.rs` remains the catalog source of truth.

## 7. Hardware detection

### 7.1 GPU information

Use NVML where available, with `nvidia-smi` as a fallback. Detection must not
require CUDA headers at build time.

Collect:

- index, name, UUID (if available)
- total VRAM and currently free VRAM
- compute capability
- driver version
- display active
- temperature, power limit, current power
- ECC state
- PCIe generation and width
- memory held by other processes
- GPU topology and peer access between pairs

On the current development machine this yields:

```text
GPU 0: NVIDIA GeForce RTX 4080, 16376 MiB, compute 8.9, display disabled
Driver 620.73.04
```

Ares supports Ampere (8.6) and Ada (8.9), and refuses other classes until
tested. Ares support status must be reported prominently.

### 7.2 CPU and host

- CPU model
- physical/logical cores
- `avx2`, `avx512f`, `avx_vnni` flags
- total and available RAM
- swap
- current load

`avx_vnni` matters for Flash-Next experts computed on the CPU.

### 7.3 Storage

- free space for model directory and prompt-cache directory
- SSD vs rotational device
- free-space floor policy

The cache recommendation must never fill the disk. Keep at least 20 GiB free
after the configured cache size, and never set a cache larger than 40% of
current free space.

### 7.4 Ares capabilities

Call the configured binary:

- `ares --version`
- `ares --help`

Build a capability set:

```text
supports_vram_cap
supports_mmproj_weights
supports_image_max_tokens
supports_expert_prune
...
```

Only recommend flags that the installed binary accepts. This is not optional:
during development, an older Ares binary (`29c277e`) rejected `--vram` while a
newer one (`0a8ffef`) accepted it. A hardware default that assumes an absent
flag makes apply fail.

Also run the existing catalog coverage check and report drift.

The capability probe itself is specified in [ares-builds.md](ares-builds.md)
section 7 and is shared with that feature; auto-tune consumes its capability
record rather than parsing `--help` itself. Fingerprints and profile keys
should use its build id instead of the bare Ares commit.

### 7.5 Hardware fingerprint

Hash stable fields:

- GPU names, UUIDs, VRAM, compute capability
- driver version
- Ares build id (content hash; see ares-builds.md)
- OS architecture (not hostname)

Used for profile cache keys and config provenance. Do not include transient
values such as current temperature or free VRAM.

## 8. Model metadata

Extend `src/gguf.rs` beyond the current architecture/name/context/block count.

Needed:

- `general.architecture`
- `{arch}.context_length`
- `{arch}.block_count`
- `{arch}.embedding_length`
- `{arch}.attention.head_count`
- `{arch}.attention.head_count_kv`
- `{arch}.expert_count`
- `{arch}.expert_used_count`
- `general.file_type`
- split parts and total file size
- matching `mmproj` candidate
- drafter/MTP file candidates

Keep the parser bounded and defensive. It is a convenience and estimator, not
a replacement for Ares' loader.

## 9. Safe defaults engine

### 9.1 Inputs

- hardware profile
- model metadata
- Ares capabilities
- optional measured model profile
- optional base config
- user constraints

### 9.2 Budget calculation

Pseudo-code:

```text
vram_total = sum of usable GPU VRAM
display_reserve = 1.5 GiB if a display is active, else 0.5 GiB
other_process_reserve = memory held by other processes (at least 0.5 GiB)
vram_budget = vram_total - display_reserve - other_process_reserve - safety
vram_budget = min(vram_budget, user_vram_max)

ram_available = host available RAM + what the running Ares holds of its own
ram_reserve = total RAM / 16          # the most Ares itself keeps free
ram_budget = ram_available - ram_reserve
```

The RAM reserve follows Ares (owner decision, 2026-11-29). Ares keeps at most
a sixteenth of RAM free for other programs and its Flash-Next expert tier
gives memory back when they need more, so a larger reserve only sends experts
to the SSD: on the development machine 15 % held back gave `ram 41G`, 18.5 %
of experts on the SSD and 19 tok/s, against 21.5 tok/s at 50G.

Do not set a global VRAM cap lower than what the model needs; instead reduce
context/KV/parallel until it fits.

### 9.3 Defaults

| Setting | Default |
|---|---|
| `vram` | computed budget, unless user defined an exclusive cap |
| `ram` | computed model share when multiple models; otherwise empty or 80% available |
| `context` | estimated safe value with 512 MiB to spare, rounded down to 1024; Flash-Next: the longest up to 131,072 whose K and V fit the RAM budget beside the expert tier's floor, halved while the estimate says it would not load; none, with a warning, when less than 8,192 tokens load |
| `kv` | `q8` |
| `parallel` | 1 |
| `split` | single on one GPU; tensor on two when it fits and peer access exists; layer for MoE without peer |
| `shares` | empty; Ares measures bandwidth |
| `drafters` | `mtp` if present and exact; else `none` |
| `draft-vocab` | existing matching file if present, else empty |
| `expert-prune` | off |
| `ubatch-size` | mixtures on CUDA: 2048, else 1024 (Flash-Next 1024, its fastest), when it costs neither context nor the drafter (prompts read 15–25 % faster than at Ares' 512); left to Ares on Vulkan, which takes 8 at most for a mixture, and for dense models |
| `mmproj` | matching file if present |
| `mmproj-weights` | `ram` on ≤16 GiB; `vram` on ≥24 GiB |
| `image-max-tokens` | 1024 on 16 GiB, 2048 on 24 GiB, 4096 on 32 GiB+ |
| `cache` | shared cache directory |
| `cache-size` | `min(48G, 40% free space)`, with 20 GiB free-space floor |
| `queue` | max(32, 2 × parallel) |
| `watchdog` | 600 |
| `generation-floor` | 20 |
| `max-tokens` | min(32768, 25% of context) |
| `load-on-startup` | false |
| `favorite` | false |

Sampling and chat settings are not part of autofill. They remain at Ares
defaults unless copied from a base config.

A recommendation must load. When the estimate says the model does not load
even at 8,192 tokens of context (and, for Flash-Next, without the drafter),
no context is recommended and the warning says why and what would help: a
smaller quantization, more RAM or a larger card. When only Flash-Next's
drafter is in the way, it is left out and the plan says so.

### 9.4 Estimates and reasons

The memory side of this now exists: `src/memory.rs` estimates VRAM and RAM
per configuration, calibrated by what Ares measured at its last load
(`docs/memory.md`). Recommendations and the tuner build on it rather than on
a second formula. Real loads of the 27B and Flash-Next by K/V format,
context, parallel requests and RAM budget, with what each costs, are in
`docs/research/memory-measurements.md`; its last section lists what they mean
for tuning.

Every recommended option must carry:

- value
- estimate used to choose it
- short human explanation
- confidence: `estimated` or `measured`
- timestamp / profile key when measured

Example:

```text
context = 90112
  27B weights ~10.5 GiB + q8 KV ~34.3 MiB/1k tokens
  + projector ~0.19 GiB + safety headroom, under a 14.8 GiB cap.

parallel = 1
  a second sequence needs another ~150 MiB recurrent state
  and would reduce the viable context.
```

The UI must never present a recommendation as measured unless a measured
profile exists.

### 9.5 Unknown hardware or model

- Unknown Ares-unsupported GPU: show a warning; do not offer a “safe” plan that
  Ares will refuse.
- Unknown architecture: generic conservative defaults and a warning that Ares
  may reject the model.
- Missing `ares --help` capability: omit the option and explain why.
- No NVML and no `nvidia-smi`: recommend nothing hardware-specific; require
  manual settings.

## 10. Autofill, reset and provenance

### 10.1 New config flow

1. User chooses a model.
2. Easy-Ares reads model metadata and hardware.
3. The runtime/memory fields autofill.
4. Each field displays:
   - **Recommended** (untouched autofill)
   - **Modified** (user changed)
   - **Inherited from `<config>`**
5. A “why” line can be expanded per field.
6. `Reset` on a field restores the recommended value.
7. `Reset runtime to recommended` restores all tuning-scoped fields.

Autofill must be explicit and editable; no hidden defaults at apply time.

### 10.2 Existing configs

Opening an existing config never overwrites it. It gets:

- **Use recommended defaults** — preview diff, apply to the draft
- **History**
- **Undo**
- **Auto-tune**

Applying recommendations creates an undoable revision.

### 10.3 Copy from an existing config

New config and tuning both support:

- Recommended defaults
- Copy of an existing config
- Empty / Ares defaults

Copy copies all fields, including sampling, chat variables, aliases, idle
unload and model path. The copy is a new config with provenance metadata.

## 11. Undo system

Four levels are required.

### 11.1 Draft undo/redo

Client-side only, before save:

- `Ctrl+Z` / `Cmd+Z`
- `Ctrl+Shift+Z` / `Cmd+Shift+Z`
- undo after field reset, bulk reset, model change, copy
- visible undo/redo buttons
- a bounded action stack per open config

### 11.2 Saved revision history

Server-side snapshots:

- every successful save creates a revision
- keep last 20 per config
- action label: edit / reset / copy / tuning / restore / import
- timestamp and hardware fingerprint when relevant
- history panel with diff and restore
- “Undo last save” toast

Storage:

```text
~/.config/easy-ares/state/config-history.jsonl
```

Each line:

```json
{"at":1795890934,"action":"edit","config_id":"qwen38-27b","revision":4,"config":{...}}
```

Cap and compact the file. The main `easy-ares.toml` stays clean.

API:

```text
GET  /configs/{id}/history
GET  /configs/{id}/history/{revision}
POST /configs/{id}/undo
POST /configs/{id}/revisions/{revision}/restore
```

### 11.3 Delete + trash

`DELETE /configs/{id}` is a soft delete by default:

- config disappears from drafts/favorites immediately
- running preset still has it until the next apply
- “Configuration deleted — Undo” toast
- Trash page: restore or permanently delete
- auto-purge after 30 days
- permanent delete requires confirmation

API:

```text
GET    /trash
POST   /trash/{id}/restore
DELETE /trash/{id}
```

### 11.4 Applied-config undo

Before each apply, save:

- previous applied config snapshot
- previous preset text
- previous active config

After success, show **Undo last apply**. It uses the same safe apply flow,
restarts Ares with the previous preset and restores the active config.

Keep the last 5 applied snapshots:

```text
GET  /applied/history
POST /applied/{id}/restore
```

## 12. Auto-tune job

> **As built** (section 17, Phases 3 and 4): the modes are the objectives
> `balanced`, `context` and `speed` (`recommend` is `POST /configs/recommend`);
> K/V is never varied (section 2), so `allowed_kv` and `allow_lower_kv` do not
> exist; parallel requests are the user's choice and never searched or timed
> together (owner, 2026-12-24); the benchmark fills a share of
> the context and times cold and warm runs; the heat safeguard is set in
> Settings → Tuning. The rest of this section is the original design.

### 12.1 Modes

- `recommend` — instant, no Ares load
- `context` — max safe context/KV
- `performance` — decode/prompt/concurrency search
- `balanced` — default

### 12.2 Inputs

```json
{
  "base_config_id": "qwen38-27b",
  "model": "/models/Qwen3.8-27B-UD-IQ3_XXS.gguf",
  "objective": "balanced",
  "max_context": 131072,
  "allow_drafters": true,
  "max_vram": "14.8G",
  "max_ram": "40G",
  "time_budget_seconds": 900,
  "max_loads": 12,
  "allow_downtime": true
}
```

`allow_downtime` must be true for the first version; the UI warns and asks for
confirmation.

### 12.3 State machine

```text
queued
  ↓
snapshotting
  ↓
maintenance-entering
  ↓
probing-candidate
  ↓
benchmarking
  ↓
ranking
  ↓
restoring
  ↓
done | failed | cancelled
```

Every transition is persisted and broadcast as `tuning` SSE events.

### 12.4 Workflow

1. Snapshot current applied config/preset.
2. Enter maintenance mode; gateway returns `503 tuning` with `Retry-After`.
3. Stop active Ares.
4. Write a temporary single-model preset and choose a free tuning port.
5. For each candidate:
   - start Ares with the temporary preset
   - wait for model status `loaded` (not merely `/health`)
   - parse load-plan lines from JSON logs
   - record load time, VRAM/RAM
   - run fixed benchmark requests
   - stop Ares
6. Rank candidates by objective.
7. Save report and measured profile.
8. Restore original preset and restart Ares.
9. Create the tuned config only after the job finishes; never auto-favorite or
   auto-apply.

### 12.5 Candidate search

Budget: max 10–12 loads, default 900 seconds.

Order:

1. safe baseline
2. context candidates:
   - native context capped by user
   - estimated safe context
   - 75%, 50%, 32k, 16k
   - binary search the boundary
3. KV: never varied (section 2); a context that does not fit gets a
   suggestion of what fewer bits would hold
4. parallel: 1, then 2, then 4 when memory allows
5. drafters: `mtp` vs `none`
6. batch/ubatch/window: small grid after a safe candidate
7. image tokens: only when headroom exists

Each candidate must be independent and deterministic.

### 12.6 Benchmarks

Use Ares response timings:

- `timings.predicted_per_second`
- `timings.prompt_per_second`
- `timings.prompt_ms`
- `draft_n`, `draft_n_accepted`
- usage token counts

Rules:

- `temperature: 0`
- fixed prompt
- `ignore_eos: true`
- `cache_prompt: false`
- unique prompt per run
- 3 runs; discard first; median
- short output (e.g. 128 tokens), not a stress test

Concurrency benchmark:

- send `parallel` requests at once
- sum delivered tokens/s
- record slowest first token and failures

### 12.7 Ranking

`balanced` uses a weighted score:

```text
score = 0.55 * normalized_decode_tps
      + 0.20 * normalized_prompt_tps
      + 0.15 * normalized_context
      + 0.10 * stability
```

`max-context` ranks context first, then decode.
`max-speed` ranks decode first, then prompt.
`max-parallel` ranks concurrent throughput, then decode.

Never rank a candidate that failed to load or that exceeded a safety limit.

### 12.8 Safety

- one job at a time
- explicit downtime confirmation
- thermal/power abort (default 85 °C)
- leave display and OS headroom
- never enable `expert-prune`
- never change sampling/chat/template
- restore the original preset on cancel/failure
- clean temporary ports/presets
- preserve the tuning log in the report
- no prompt logging (`--log-text` off)

## 13. Measured profile cache

> **As built** (section 17, Phase 4): one file, `<state>/tuning-profiles.json`,
> keyed by machine fingerprint (which includes the Ares build), model, K/V
> format, parallel requests and VRAM limit; it keeps the longest context that
> loaded, Ares' own figure of the room and the winner's writing speed.
> Per-candidate speeds stay in the job reports. The rest of this section is
> the original design.

Location:

```text
~/.config/easy-ares/profiles/<fingerprint>.json
```

Key:

- GPU names/UUIDs/compute capability/VRAM
- driver version
- Ares build id
- model file hash, quantization, split count
- mmproj/drafter presence

Store:

- measured weights GiB
- measured KV GiB per 1000 tokens
- fixed overhead
- largest safe context per VRAM cap
- best parallel/drafters
- benchmark results
- created/updated timestamps

Invalidate when model, Ares build, GPU or driver changes.

Recommendations use a measured profile when available; otherwise they say
`estimated`.

## 14. Data model changes

Config gets UI-only metadata that is never rendered into the Ares preset:

```toml
[configs.tuning]
source = "recommended"        # recommended | copy | auto-tune
source_config = "qwen38-27b"
source_revision = 4
objective = "balanced"
hardware_fingerprint = "..."
ares_build = "b3f1c2d4e5f6"         # build id; the commit is shown from the build record
measured = false
created_at = 1795890934
notes = "RTX 4080, 14.8G cap, 90k context"
```

The actual values remain in `[configs.options]`, explicit and editable.

## 15. API additions

> **As built**: every route below exists except `GET /profiles`; tuning also
> has `POST /tuning/jobs/{id}/configs`. [admin-api.md](admin-api.md) is the
> reference for the shapes.

```text
GET  /_easy/api/v1/hardware
POST /_easy/api/v1/hardware/refresh

POST /_easy/api/v1/configs/recommend
POST /_easy/api/v1/configs
     optional: base_config_id, use_recommended
GET  /_easy/api/v1/configs/{id}/history
GET  /_easy/api/v1/configs/{id}/history/{revision}
POST /_easy/api/v1/configs/{id}/undo
POST /_easy/api/v1/configs/{id}/revisions/{revision}/restore

DELETE /_easy/api/v1/configs/{id}          # soft delete
GET    /_easy/api/v1/trash
POST   /_easy/api/v1/trash/{id}/restore
DELETE /_easy/api/v1/trash/{id}

GET  /_easy/api/v1/applied/history
POST /_easy/api/v1/applied/{id}/restore

POST /_easy/api/v1/tuning/jobs
GET  /_easy/api/v1/tuning/jobs
GET  /_easy/api/v1/tuning/jobs/{id}
POST /_easy/api/v1/tuning/jobs/{id}/cancel
GET  /_easy/api/v1/profiles
```

All are admin-authenticated and use the existing tokenless-localhost /
token-remote rules.

### `/hardware` response

```json
{
  "gpus": [
    {
      "index": 0,
      "name": "NVIDIA GeForce RTX 4080",
      "vram_total": 17171480576,
      "compute_capability": "8.9",
      "driver": "620.73.04",
      "display_active": false,
      "peer_group": null
    }
  ],
  "cpu": {"cores": 8, "avx2": true, "avx_vnni": false},
  "ram": {"total": 67224457216, "available": 54760833024},
  "storage": {"free": 143881404416, "rotational": false},
  "ares": {
    "binary": "/home/mo/ares/target/release/ares",
    "version": "ares 0.0.1 (0a8ffef, 2026-11-28)",
    "supported": true,
    "capabilities": ["vram", "mmproj-weights", "expert-prune"]
  }
}
```

### `/configs/recommend` response

```json
{
  "model": "/models/Qwen3.8-27B-UD-IQ3_XXS.gguf",
  "objective": "balanced",
  "options": {
    "context": 90112,
    "kv": "q8",
    "parallel": 1,
    "ram": "16G",
    "cache-size": "48G"
  },
  "reasons": {
    "context": "weights + q8 KV + projector fit under the VRAM cap",
    "parallel": "a second sequence would reduce viable context"
  },
  "estimates": {
    "vram_gib": 13.5,
    "ram_gib": 16,
    "context": 90112
  },
  "confidence": "estimated"
}
```

## 16. UI

> **As built**: the wizard is the **Test loads and auto-tune** panel on the
> Configurations page (see [dashboard.md](dashboard.md)); trash and earlier
> applies are panels there too.

### Configurations page

- Hardware card: GPU cards, VRAM, RAM, Ares version/support, refresh button.
- New config: model + “Start from” (Recommended / Copy / Empty).
- Recommended/Modified/Inherited badges.
- Per-field reason and reset.
- “Reset runtime to recommended”.
- History panel.
- Undo/redo in the editor.
- Auto-tune button.

### Auto-tune wizard

- base config selector
- model selector
- objective: balanced (default), max context, max speed, max parallel
- max context, allowed KV, allow drafters, time budget
- downtime warning
- progress:
  - stage
  - candidate number
  - load time
  - VRAM/RAM
  - decode tok/s
  - prompt tok/s
  - log tail
- results table and diff against base
- actions:
  - Create tuned config
  - Apply tuned config
  - Compare with base
  - Discard

### Trash and applied history

- Trash page with restore/permanent delete.
- Applied history with restore and undo-last-apply.

## 17. Phases and acceptance criteria

### Phase 1 — Hardware + safe defaults

**Status: done (2026-11-29).** `src/hardware.rs`, `src/recommend.rs`,
`GET /hardware`, `POST /hardware/refresh`, `POST /configs/recommend`, autofill
of new configurations, recommended/changed markers with reasons, reset to
recommended, and the MCP tools `hardware` and `recommend_config`. The
context and memory come from `src/memory.rs`, so a recommendation and the
memory panel agree. Not yet: `ram` for several models sharing a machine
(dense models leave it to Ares), multi-GPU splits, and the expanded GGUF
metadata beyond what `memory::ModelFacts` reads.

Deliver:

- `src/hardware.rs`, expanded GGUF metadata, `src/recommend.rs`
- `/hardware`, `/hardware/refresh`, `/configs/recommend`
- autofill in new config
- recommended/modified markers and reasons
- reset runtime to recommended
- capability-aware defaults

Acceptance:

- synthetic 12/16/24 GiB hardware yields different, valid plans
- unsupported GPU/model produces a clear warning, not a broken preset
- missing Ares capability removes the option
- no Ares restart during autofill
- unit tests cover estimation and capability filtering

### Phase 2 — Undo foundation

**Status: done (2026-11-29).** `src/history.rs` (revisions, trash, applied
snapshots), the routes of section 11, MCP tools for them, and in the
dashboard draft undo/redo, Undo after save and delete, a History panel,
Trash and Earlier applies. Restoring an earlier apply restarts Ares with its
preset and active configuration but leaves the saved configurations as they
are.

Deliver:

- config revisions and history
- draft undo/redo
- trash/delete restore
- applied history and undo-last-apply

Acceptance:

- edit → undo restores previous saved config
- reset → undo restores values
- delete → undo restores config and favorites
- apply → undo restarts Ares with previous preset
- history is bounded and survives restart

### Phase 3 — Tuning infrastructure

**Status: done (2026-11-29).** `src/tuning.rs`, the routes
`/tuning/jobs`, `/tuning/jobs/{id}`, `/tuning/jobs/{id}/cancel`, `tuning`
SSE events, the MCP tools `start_tuning`, `tuning_job` and
`cancel_tuning`, and **Test loads** on the Configurations page. How it
works, and where it differs from section 12:

- A job takes a base configuration and up to 16 candidates: option
  overrides limited to `recommend::RUNTIME_KEYS` without `kv` (never
  sampling, chat or the K/V format, section 2). A candidate that does not
  fit gets a suggestion of what fewer K/V bits would hold, from the number
  Ares gives in its error.
  Everything that can be refused (downtime not confirmed, a key that is not
  a runtime setting, an option the build lacks, an invalid value) is refused
  before Ares is stopped.
- It stops the supervised Ares, answers public requests with `503` and
  `Retry-After: 60`, and refuses apply, start, restart, load, activate,
  switch build and undo apply with 409.
- Each candidate runs on its own Ares from the active stored build, on a
  free port with a one-model preset in `<state>/tuning/<job>/` (no log file,
  no prompt logging). `LoadRecorder` reads the plan from its log; the result
  also goes into the measured-load profiles that correct the estimate. The
  status is read from that Ares' own `/v1/models`.
- With `benchmark` (default on): an untimed warm-up reply, then a prompt
  that fills `fill` of the context (default 25 %, within one request's
  share), built from varied text and counted with Ares' `/tokenize`, with a
  128-token reply. `runs` is `cold` (nothing from the prompt cache) or
  `cold_warm` (default; then the conversation's next turn: the cold prompt,
  its reply and a new question, from the cache). Each run
  keeps the time to the first token, the read and write rates, the cached
  tokens and the draft acceptance. The prompt cache of a run is in the
  job's folder. One run of each kind per candidate; the median of three and
  the concurrency benchmark are Phase 4.
- The applied preset is never touched, so putting Ares back is starting the
  supervised Ares again (only if it was running). No apply snapshot is
  needed. A failed candidate is recorded and the job goes on; cancel stops
  after the current step.
- Jobs are kept in `<state>/tuning/<job>.json`. A job Easy-Ares did not see
  finish is `interrupted` at the next start; the supervised Ares starts as
  usual then.
- The heat safeguard (section 12.8): Settings → Tuning turns it on or off
  (on by default) and sets the limit (85 °C by default, 50 to 100). While a
  job runs, the GPU temperature is read every 2 s; at the limit the job
  stops its current load (status `stopped`), skips the rest, says which GPU
  reached what, and puts Ares back. Turning it off is dashboard-only.
- Not in this phase: the estimate-driven candidate list (the caller gives
  the candidates) and creating a tuned configuration.

Acceptance (covered by `tuning_probes_candidates_and_puts_ares_back`):

- successful job restores original Ares
- failed candidate does not abort the whole job
- cancellation restores original Ares
- an unfinished job is marked interrupted at the next start (unit test)
- clients get 503 and Ares cannot be restarted while a job runs

Checked on real Ares `0a8ffef` (2026-11-29), 27B IQ3_XXS at the 14.8G
limit: 64K and 90,112 tokens loaded in 9 to 12 s (model file in the page
cache) and wrote 95.7 tok/s with MTP (49 % of drafts accepted); 256K
failed with Ares' own reason (about 96,128 tokens fit), and Ares was put
back. That first version timed reading on a prompt of about 20 tokens
(344 tok/s, meaningless); the benchmark now fills a share of the context.

With the prompt filling 25 % of the context (same machine, 2026-11-29):

| Candidate | Cold: first token | Reading | Warm: first token | Cached | Writing cold / warm |
|---|---|---|---|---|---|
| 64K, q8 | 9.6 s, 16,256 tokens | 1,691 tok/s | 5.0 s | 16,128 | 113 / 92 tok/s |
| 90K, q8 | 13.9 s, 22,611 tokens | 1,625 tok/s | 0.19 s | 22,528 | 112 / 86 tok/s |
| 90K, q6 (before K/V was taken out of tuning) | 14.2 s, 22,506 tokens | 1,590 tok/s | 4.3 s | 22,400 | 107 / 76 tok/s |

Two of those warm runs took 4 to 5 s for about 100 new tokens. Ares' log
said why: "16128 from the cache, 7936 of them replayed". The 27B keeps a
recurrent state besides K and V, and Ares can only resume it from a
checkpoint: at the end of a prompt, at message boundaries, and inside a
long message only every 8192 tokens (Ares `sequence-state.md`). That warm
run kept the message and changed its last sentence, so the shared prefix
ended inside a message and Ares replayed from the last 8192 checkpoint. A
chat does not do that: its next turn adds a message after the whole
previous one. The warm run is now that second turn (the cold prompt, the
reply, a new question), and records `replayed_tokens`:

| Candidate | Cold: first token | Warm: first token | Cached | Replayed |
|---|---|---|---|---|
| 64K, q8 | 9.9 s, 16,293 tokens | 0.13 s | 16,420 | 0 |
| 90K, q8 | 13.9 s, 22,306 tokens | 0.15 s | 22,433 | 0 |
| 90K, q6 set on the configuration | 14.2 s, 22,483 tokens | 0.13 s | 22,610 | 0 |

Repeating the cold request word for word made the warm reply identical, so
the drafters guessed all of it (257 tok/s, 100 % accepted); the runs end
with different questions that do not copy from the text. Writing speed
still depends on what is written.

### Phase 4 — Performance search + profiles

**Status: done (2026-11-30).** `src/search.rs`, `search: true` on
`POST /tuning/jobs`, `POST /tuning/jobs/{id}/configs`, the MCP tools
`start_tuning` (with `search`) and `create_tuned_config`, **Find the best
settings** under **Test loads and auto-tune** on the Configurations page, and
`easy-ares tune <configuration> [--goal balanced|context|speed]
[--loads N] [--repeats N] [--create [--margin P]] [--yes]` in a terminal,
which follows the job, prints each candidate as it finishes, cancels on
Ctrl+C and asks before stopping Ares unless given `--yes`.

- **Search.** The base as saved first, to compare with. For a dense model
  (unless the goal is Fastest) the longest context that loads: the
  estimate's limit first, then a step longer while it loads; on a failure
  Ares' own figure ("the devices hold about N tokens") rounded down, which
  is exact, so no halving is needed (halving only when Ares gives no
  figure); at most 5 context loads, and the last load of the job is kept
  for the drafter. A load that fails on the model itself (its weights alone
  more than the card gives: `search::context_can_help`) ends the search,
  since no context helps. **The drafter's room** (2026-12-24): a dense
  model whose context leaves its drafter no room is loaded by Ares without
  it and without an error, and may write at less than half the speed. Such
  a candidate is marked `drafter_dropped` (the plan line says "no
  speculation" though a drafter was asked for). The search then halves
  between the longest context that kept the drafter and the shortest that
  did not, to within 2,048 tokens and with at most 4 loads; when the saved
  context itself lost it, it first tries the estimate, or without a usable
  one an eighth less (at least 8,192 tokens less, but never under 8,192).
  For Balanced that context is the one the variants run at, and no longer
  one is tried, unless the drafter writes less than 10 % faster. Longest
  context still looks for the longest that loads first, and the verdict
  names the longest that kept the drafter. A wider micro-batch that takes
  the drafter's room is measured once more where Ares' plans say it has
  room again. Then the drafter on and off at that
  context (`drafters = ["none"]` and no `draft-vocab`, which Ares refuses
  without the MTP drafter), unless a context probe ran without it already.
  Flash-Next, whose context is in RAM, searches
  its context only downward, when the card cannot hold it (the indexer's
  keys are in VRAM): halving, never below 8,192, then halfway back up. When
  nothing loads, the variants run at the shortest context tried. For
  Flash-Next also the RAM budget that holds every expert (or what the
  machine can spare: available less a sixteenth). Then the micro-batch
  (`ubatch-size`) at 1,024 and 2,048 rows (Longest context on the 27B: 256);
  when a wider one does not fit at the longest context, it is measured
  again at the context Ares says it leaves. Never the K/V format or
  sampling (section 2). Limits: `max_loads` (default 12, 2 to 16) and a
  time budget (default 1800 s).
- **Repeats and medians.** `repeats` (default 3 for a search, else 1) times
  each candidate on a text of its own per repeat; `median` holds the middle
  value of each figure per kind.
- **Parallel requests** are an option the user sets, not something to tune
  (owner, 2026-12-24): a search keeps `parallel`, and no candidate is timed
  with several requests at once. The earlier goal `throughput` (tried 2 and
  4) is gone; jobs stored with it still open, as `balanced`. A test run
  measures several requests at once ([tests.md](tests.md)).
- **Ranking** (`objective`): `balanced` 0.55 writing + 0.20 reading + 0.15
  context + 0.10 steadiness (each against the best of the job), `context`
  (longest, then writing), `speed` (writing, then reading). A failed load is
  never ranked, nor one with less than 8,192 tokens of context. Drafted
  candidates that differ only in context and whose cold runs all overlap each
  other (each range widened by 15 %, since one timing shows no spread) are
  scored with those runs together, so the longer context wins: how much of a text the drafter guesses
  moves the speed far more than context does (95 to 227 tok/s seen with the
  same settings, against 1 % between contexts without a drafter). A drafted
  candidate with another setting changed (a micro-batch) is measured against
  the context probe at its own context, which ran the same text, and that
  difference counts from the speed the probes share; a micro-batch at a
  context of its own takes the shared speed when its runs come close.
  Without timings (`benchmark: false`) a candidate that lost the drafter
  ranks after those that kept it, except for `context`. `winner` and
  `verdict` say which and why.
- **Tuned configuration.** From any candidate that loaded (the winner by
  default): the job's base as it was, with only that candidate's settings
  changed; id `<base>-tuned`, not a favorite, no aliases, not loaded at
  startup, not applied; `tuned` records the job, candidate, objective and
  what changed. The base is never changed. A result with no VRAM to spare
  leaves 5 % of its context free unless the request names a margin
  (`search::default_margin`): any of a `context` job, and in a `balanced`
  job where a context lost the drafter, one that changed the context and
  kept it. The dashboard, the CLI and MCP all follow this.
- **Measured profile** (`state/tuning-profiles.json`), keyed by machine
  fingerprint (which includes the Ares build), model, K/V format, parallel
  requests and VRAM limit: the longest context that loaded and Ares' own
  figure of the room. A recommendation for the same key uses that room, less
  the usual 512 MiB to spare, instead of the estimate, and says
  `measured`. With a drafter that room does not count, since Ares may have
  loaded that context without it: the profile keeps the longest context that
  kept the drafter (`drafting`) and the shortest that lost it (`dropped`),
  for the drafter measured. A recommendation with that drafter keeps the
  estimate between the two, and uses `drafting` itself where they are within
  2,048 tokens. Ares' own figure of the room (`held`) is a limit with a
  drafter too, also when no context kept it. When these limits leave less
  than 8,192 tokens beside the drafter, with 512 MiB to spare, the drafter
  is left out and the plan says so: the context is then Ares' own figure
  less the 512 MiB, or without one no more than the longest that loaded.
- Refined after tuning nine quants (2026-11-30,
  [research/auto-tune-results.md](research/auto-tune-results.md)): halving
  when Ares' figure comes out below what already loaded; waiting for the GPU
  to give a candidate's VRAM back before the next load and before the job
  ends; the same test texts for every candidate, each with its own prompt
  cache; ranking an unset context by the context Ares chose.
- Refined after tuning on smaller machines and measuring step sizes
  (2026-11-30, [research/auto-tune-small-machines.md](research/auto-tune-small-machines.md)):
  the Flash-Next context search, variants at the shortest context when
  nothing loads, the RAM variant from what is available, no ranking below
  8,192 tokens of context, and the micro-batch variants.

Checked on real Ares (2026-11-30), 27B IQ3_XXS, q8, MTP, 14.8G limit:

| # | Tried | Result | Cold first token / writing |
|---|---|---|---|
| 1 | as saved (90,112) | loaded, 13.5 GiB | 14.2 s / 110.2 tok/s |
| 2 | the estimate's limit (109,568) | failed: room for 100,480 | |
| 3 | Ares' figure rounded (100,352) | loaded, 13.9 GiB | 16.0 s / 106.7 tok/s |
| 4 | #3 without the drafter (first version: drafter still on) | loaded | 103.7 tok/s |

Balanced picked #3. The estimate was 9 % optimistic here; the next
recommendation came from the measured room: 84,992 with 512 MiB to spare,
marked measured. A Fastest search then showed what the drafter gives: 122.2
tok/s with MTP against 44.1 without (13.5 against 13.0 GiB of VRAM).

Acceptance:

- tuned config is created, not overwritten
- sampling/chat fields are identical to base
- report shows candidate metrics and why the winner won
- measured profile improves a second recommendation
- no `expert-prune` in any generated config

## 18. Testing

### Unit

- hardware budget calculations
- context estimate with/without profile
- candidates for 12/16/24 GiB and dual-GPU
- capability filtering
- recommendation reasons
- config revision restore
- trash restore
- applied snapshot restore
- ranking functions

### Integration (fake Ares)

- tuning job success
- load failure for an oversized candidate
- cancellation
- rollback after failed restore
- base config copy preserves sampling/chat
- autofill endpoint shape
- undo endpoints
- no `expert-prune` emitted

### Manual (real hardware)

- RTX 4080 with Qwen3.8 27B IQ3_XXS 90k config
- Flash-Next MoE with RAM tier
- image request with mmproj
- temperature/VRAM abort
- tuning downtime and automatic restore

## 19. Risks

| Risk | Mitigation |
|---|---|
| Ares exposes no plan-only API | Real load probes + parse plan logs + measured profiles |
| Estimates are wrong | Conservative start, verify by loading, rollback |
| Tuning causes downtime | Explicit consent, maintenance banner, automatic restore |
| OOM or driver instability | Margins, one job, load budget, thermal abort |
| Ares flags change | `ares --help` capability probe; catalog drift check |
| Benchmark noise | Fixed prompts, cache disabled, repeated runs, median |
| Profile cache stale | Fingerprint includes GPU, driver, model hash, Ares build id |
| User loses edits | Draft undo + revisions + trash + applied undo |
| Quality accidentally changes | Never tune sampling/chat; never enable expert-prune |
| Disk full | Cache free-space floor and size cap |

## 20. Handoff checklist

Before starting:

- [ ] Read `AGENTS.md`
- [ ] Read `docs/architecture.md`
- [ ] Read `docs/ares-compatibility.md`
- [ ] Confirm the current Ares binary supports the flags you plan to emit
- [ ] Keep the fake-Ares tests green
- [ ] Do not add Python or a Node build step

Implementation order:

1. ~~hardware detection and `GET /hardware`~~ (done)
2. expand GGUF metadata (partly: what `memory::ModelFacts` reads)
3. ~~recommendation engine + `/configs/recommend`~~ (done)
4. ~~autofill/reset UI~~ (done)
5. ~~revisions/trash/undo~~ (done)
6. ~~tuning job + maintenance mode~~ (done)
7. ~~search/benchmark/profiles~~ (done)
8. ~~tuned config creation and comparison~~ (done)
9. CLI/MCP (MCP done; no CLI)

Definition of done for this feature:

- A new model can be configured from hardware defaults without manual
  memory guessing.
- A user can reset/undo every accidental change.
- Auto-tune produces a new measured config and restores the previous
  configuration.
- Sampling and chat behavior are never changed by autofill or tuning.
- All tests and clippy pass; documentation is updated.
