# Admin API

Base path:

```text
/_easy/api/v1
```

The dashboard is a client of this API. Scripts and the MCP server
(`easy-ares mcp`) use the same surface.

## Authentication

Default policy:

| Request source | Requirement |
|---|---|
| `127.0.0.1` / `::1`, `admin_auth = "localhost"` | no token |
| any non-loopback address | `Authorization: Bearer <admin_token>` or `x-easy-ares-admin: <admin_token>` |
| anywhere, `admin_auth = "token"` | token always |

Tokenless local admin still has CSRF protection:

- mutations require `X-Easy-Ares-Request: 1`
- mutations require a JSON content type when they have a body
- an `Origin` header, when present, must match `Host`
- `Host` must be local for tokenless local requests

Error responses use the shape:

```json
{ "error": "message" }
```

The public `/v1` API uses a separate client API key. See
`docs/configuration.md`.

## Bootstrap

`GET /_easy/api/v1/bootstrap` is public and contains no secrets.

```json
{
  "name": "Easy-Ares",
  "version": "0.1.0",
  "default_theme": "system",
  "setup_required": true,
  "build_stored": false,
  "has_configs": false,
  "has_applied": false,
  "listen": "127.0.0.1:8080"
}
```

## Status and statistics

### `GET /status`

Process, active configuration, counts, pending state, the stored build Ares
runs (`build`: `id`, `name`, or `null` before Easy-Ares has made one),
request counters and masked settings.

### `GET /stats`

The latest live snapshot. It may return `{ "waiting": true }` for the first
second after startup.

```json
{
  "at": 1795887633,
  "ares": { "healthy": true, "base": "http://127.0.0.1:18000", "error": null },
  "process": { "status": "running", "pid": 16786, "desired": true },
  "active_config": "qwen27-fast",
  "pending": false,
  "models": [
    {
      "id": "qwen27-fast",
      "status": "loaded",
      "generated_tokens_per_s": 42.1,
      "prompt_tokens_per_s": 850.0,
      "ttft_ms": 210.0,
      "ttft_p50_ms": 180.0,
      "ttft_p90_ms": 400.0,
      "cache_hit_ratio": 0.73,
      "draft_acceptance": 0.81,
      "sequences": 1,
      "pages_used": 60,
      "pages_total": 100
    }
  ],
  "gpus": [
    {
      "index": 0,
      "name": "NVIDIA GeForce RTX 4080",
      "utilization": 97.0,
      "memory_used": 15833497600,
      "memory_total": 17171480576,
      "temperature": 65.0,
      "power_w": 280.0,
      "ares_memory": 14537457664,
      "reserved_memory": 399507456,
      "pcie_rx": 1200000000,
      "pcie_tx": 40000000
    }
  ],
  "host": { "ram_used": 6883336192, "ram_total": 67224457216, "cpu_usage": 3.4, "ares_ram": 3971350528,
            "disk_read": 850000000, "disk_write": 2000000 },
  "warnings": [],
  "requests": {
    "waiting": 0,
    "running": 1,
    "recent": [
      { "id": "18eda3404bf33da0", "model": "qwen38-27b", "kind": "chat", "status": "done",
        "taken_at": 1796271330, "finished_at": 1796271330, "waited_ms": 0.122,
        "prompt_tokens": 20, "cached_tokens": 3, "prompt_ms": 166.53,
        "generated": 46, "thinking": 32, "decode_tps": 166.72,
        "drafts_accepted": 0.88372, "finish": "stop", "first_token_ms": 166.65 }
    ]
  }
}
```

`requests` comes from the lines Ares logs for each request (`src/requests.rs`):
the newest 12, newest first (`status` `waiting`, `running`, `done` or `failed`; a failed one has `finish` "503 model_load_failed" and Ares' reason in `error`), and how
many wait or run now; Easy-Ares keeps the last 100. They hold counts and
timings only. TTFT percentiles are approximated from Ares' fixed histogram buckets. Counter
rates become zero rather than negative when Ares resets counters at a load.

`pcie_rx` and `pcie_tx` are bytes a second over PCIe to and from each GPU,
the driver's short sample from `nvidia-smi dmon -s t` (taken every two
seconds; absent when it gives none). `disk_read` and `disk_write` are bytes a
second over all physical disks together (whole disks from `/proc/diskstats`;
no partitions, zram, loop or device-mapper devices).

### `GET /stats/history?window=300`

Returns the in-memory history points (maximum 900):

```json
{
  "points": [
    { "at": 1795887633, "generated_tokens_per_s": 0, "prompt_tokens_per_s": 0,
      "gpu_utilization": 27, "vram_used": 1048576000, "active_requests": 1,
      "pcie_rx": 1200000000, "pcie_tx": 40000000, "disk_read": 850000000, "disk_write": 2000000 }
  ]
}
```

### `GET /events`

Server-Sent Events. Each frame is:

```text
data: {"kind":"stats","data":{...}}

```

Kinds:

- `stats` — a full snapshot, once per second
- `process` — process state changed
- `configs` — configurations changed
- `operation` — apply/restart progress

### `GET /logs?limit=300`

```json
{
  "lines": [
    { "at": 1795887633, "stream": "stderr", "line": "..." }
  ]
}
```

### `GET /logs/stream`

Server-Sent Events, one log line per frame.

## Configurations

A configuration object:

```json
{
  "id": "qwen27-fast",
  "name": "Qwen 3.8 27B — Q4, 32k",
  "model": "/models/Qwen3.8-27B-UD-Q4_K_S.gguf",
  "favorite": true,
  "aliases": ["default"],
  "load_on_startup": false,
  "idle_unload": "30m",
  "exclusive_vram": "",
  "ares_build": "4b5ba3c0c963",
  "options": {
    "context": 32768,
    "ram": "24G",
    "cache-size": "64G",
    "kv": "q5",
    "parallel": 4,
    "temperature": 0.6
  }
}
```

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/configs` | list + pending/applied state |
| `POST` | `/configs` | create |
| `GET` | `/configs/{id}` | read |
| `PUT` | `/configs/{id}` | update (id immutable) |
| `DELETE` | `/configs/{id}` | delete |
| `PUT` | `/configs/{id}/favorite` | `{"favorite": true}` or `{}` to toggle |
| `POST` | `/configs/{id}/duplicate` | `{"id":"new-id","name":"New name"}` |
| `POST` | `/configs/{id}/activate` | `{"unload_others": false}` |
| `POST` | `/configs/{id}/load` | ask Ares to load it |
| `POST` | `/configs/{id}/unload` | ask Ares to unload it |
| `GET` | `/configs/{id}/effective` | rendered preset section + warnings |
| `GET` | `/configs/moved` | files configurations name that no longer exist: `{"moved":[{"config","field","from","to","found"}]}`; `to` is set when the model folders hold exactly one file of that name |
| `POST` | `/configs/moved` | point configurations at the `to` of their moved files, a revision each (action `files moved`); returns `{"updated","moved"}` with what is left |
| `POST` | `/configs/estimate` | memory estimate for a draft: `{"model","options","exclusive_vram"}` |
| `GET` | `/configs/{id}/estimate` | memory estimate for a saved configuration |

Activation requires that the configuration is in the running preset. For a
non-exclusive configuration, activation preloads it with `/models/load`. For a
configuration with `exclusive_vram`, activation restarts Ares with that cap and
unloads other models.

`ares_build` is the kept Ares build the configuration runs on, or `""` to
follow the build chosen in Settings. Left out on create, it is the build Ares
runs at that moment; left out on update, it stays as it was. A build that is
not kept is refused (400), and a disabled one unless the configuration
already had it. Ares runs the active configuration's build, with the
configurations on that build in its preset: activating one on another build
restarts Ares there (`"restarted": true`), and `load` of one refuses with
409 until it is activated. Deleting a build a configuration runs on is
refused with 409. `GET /preset/preview` also returns the `build` it is for.

Example:

```sh
curl -X POST http://127.0.0.1:8080/_easy/api/v1/configs \
  -H 'Content-Type: application/json' \
  -H 'X-Easy-Ares-Request: 1' \
  -d '{
    "id": "qwen27-fast",
    "name": "Qwen 27B fast",
    "model": "/models/Qwen3.8-27B-UD-Q4_K_S.gguf",
    "favorite": true,
    "aliases": ["default"],
    "options": { "context": 32768, "kv": "q5", "parallel": 4 }
  }'
```

A configuration may carry `recommended` (from `keep` of `POST
/configs/recommend`): the recommended options, their reasons, confidence and
the hardware fingerprint. It is metadata only and never rendered into the
preset.

### Memory estimate

The estimate response:

```json
{
  "source": "measured",
  "status": "fits",
  "headline": "Fits, with 796 MiB of VRAM to spare.",
  "basis": "Calibrated by what Ares measured when it loaded this file (2 hours ago).",
  "vram": {
    "budget": 15354000000, "used": 14527000000, "spare": 827000000, "status": "fits",
    "budget_detail": "NVIDIA GeForce RTX 4080: cap 14.8 GiB, 732 MiB used by other programs",
    "segments": [
      { "key": "weights", "label": "Model weights", "bytes": 10157000000, "detail": "every layer of the model", "elastic": false }
    ]
  },
  "ram": { "budget": 17179869184, "used": 1825000000, "segments": [] },
  "context": { "requested": 90112, "used": 90112, "chosen_by_ares": false, "max_fit": 112640, "trained": 262144, "per_1000_tokens": 35966156 },
  "suggestions": [],
  "notes": []
}
```

`source`: `measured`, `estimated`, `rough` (mixture of experts),
`unsupported` (Ares refuses the architecture) or `unavailable` (no model
file, or it cannot be read). `status`: `fits`, `tight`, `over` or
`unknown` (no GPU reading). For a mixture of experts, `experts` gives
`total`, `in_vram`, `in_ram`, `on_ssd`, `expert_bytes`, `count`,
`used_per_token`, `layers`, `ngram_table`, `context_in_vram` and
`context_in_ram` (bytes); it is `null` for dense models. A dense model with
a DFlash drafter file also gives `dflash_form`, the form Ares loads it in
(`asis`, `q4`, `q2`, or `without` when no form fits), and `dflash_max_fit`,
the most context each form leaves room for (`[["asis", 0], ["q4", 0],
["q2", 52224]]`). `GET /memory/measured` lists the recorded loads; a load
with a DFlash drafter has `dflash: true` and `dflash_ledger` (`weights`,
`ring`, `scratch`, `records`: its reservations in Ares' ledger, in bytes). How it is worked out: [memory.md](memory.md).

## Apply

### `GET /preset/preview`

Renders the draft preset and the effective Ares command line.

### `GET /preset/applied`

Returns the preset file currently on disk.

### `POST /apply`

```json
{ "config_id": "qwen27-fast", "force": false }
```

Returns `202 Accepted`:

```json
{ "operation_id": "op-..." }
```

The operation runs asynchronously:

1. validate every configuration
2. set the active configuration if requested
3. render and hash the preset
4. no-op if the hash matches and `force` is false
5. otherwise stop Ares, install the preset, start it and wait for health
6. on failure, restore the previous preset and restart
7. on success, record the applied snapshot

### `GET /operations`

### `GET /operations/{id}`

```json
{
  "id": "op-...",
  "kind": "apply",
  "status": "running",
  "message": "stopping Ares and writing the preset",
  "started_at": 1795887629,
  "ended_at": null,
  "error": null,
  "config_id": "qwen27-fast"
}
```

`status`: `running`, `done`, `failed`.

## Settings

### `GET /settings`

Returns `server`, `ui`, `ares` and `models` sections. Secrets are masked.

### `PUT /settings`

Accepts the full sections. `admin_token` and `api_key` may be `null` to keep the
stored value; an `admin_token` of only spaces keeps it too. A new admin token
needs at least 16 characters and no spaces (400 otherwise). `api_key` is one
key or several separated by commas, none with a space (Ares refuses one; a
stored key with a space, saved before this was checked, does not stop other
settings from saving, but Ares does not start and an apply is refused, with
a message saying to set a new key). `tuning` (`heat_guard`, `max_gpu_temp`
from 50 to 100 °C) is optional; left out, it stays as it is. So is
`ui.mode` (`auto`, `basic` or `advanced`, 400 otherwise; `PUT
/settings/mode` saves it alone). The response includes
`ares_restart_required`, `easy_ares_restart_required` and, when changed,
`admin_token`.

Changing the public listen address requires restarting the Easy-Ares process;
the running listener cannot rebind through this API yet.

### `POST /settings/rotate-token`

Returns the new token once:

```json
{ "admin_token": "..." }
```

Update your client and any remote agents immediately.

## Options catalog

### `GET /options`

Returns every catalogued Ares option with:

```json
{
  "key": "context",
  "flag": "--context",
  "label": "Context length",
  "group": "Context and parallel requests",
  "scope": "model",
  "control": "number",
  "default": "the model's own, as far as VRAM allows",
  "summary": "...",
  "help": "...",
  "choices": [],
  "secret": false,
  "advanced": false,
  "restart": "model load"
}
```

The response also has `groups`, the display order, and `group_notes`, a one-line
explanation per group that the dashboard shows under its heading.

Each option is checked against the installed Ares build (its `--help-json`,
or `--help` for an older build, see
[ares-builds.md](ares-builds.md)): `available` is false when the build does
not take it, `build_default` is the default its help names, and `source` is
`both` (catalog and build), `catalog` (Ares does not receive it, or the build
could not be probed) or `build` (only the build has it). Options only the
build has are added as advanced options of the group `Other Ares options`.
`build` is the build's identity: `id` (the first 12 hex digits of the
SHA-256 of the binary), `sha256`, `size`, `path`, `raw_version`, `version`,
`commit`, `date`; `null` when the binary cannot be probed.

`advanced` is true for every configuration option not marked as an everyday
setting; the dashboard hides those unless asked. Server options are never
advanced.

The dashboard renders this catalog without a second copy in JavaScript.

### `GET /options/check`

Compares the catalog with the installed build's options, from its stored
capability record (`state/capabilities/<id>.json`, made once per build from
`ares --help-json`, or `ares --help` for an older build):

```json
{
  "flags_seen": 72,
  "catalog": 67,
  "missing_from_catalog": [],
  "not_in_this_build": [],
  "handled_by_easy_ares": ["--config", "--help", "--models-preset", "--version"]
  "build": { "id": "7f4937ccfc16", "commit": "0a8ffef", "date": "2026-11-28", ... },
  "parse_warnings": [],
  "unknown_env": [],
  "configs_with_unsupported_options": []
}
```

- `missing_from_catalog`: Ares flags the dashboard cannot set. The off form
  `--no-x` of a catalogued switch `--x` is not counted.
- `not_in_this_build`: catalogued flags this build does not list. Preset keys
  (`aliases`, `load-on-startup`, `idle-unload`) and Easy-Ares additions
  (`exclusive-vram`) are not Ares flags and are never compared.
- `handled_by_easy_ares`: flags Easy-Ares sets itself (`--models-preset`, ...)
  or never uses (`--help`, `--version`, `--config`).
- `parse_warnings`: help lines the parser did not understand.
- `unknown_env`: `ARES_*` variables in Settings that name no option of the
  build.
- `configs_with_unsupported_options`: each configuration with options the
  build does not take.

Saving a configuration with an option the build does not take, and applying
when any configuration or server setting needs one, are refused with an
error that names the option and the build, before Ares is stopped.

The probe has an 8-second deadline; a binary that does not finish in time is
killed and the response is `{ "error": "..." }`, like any other probe failure.

## Model discovery and files

### `GET /models/scan`

Scans the configured directories and returns GGUF models:

```json
{
  "models": [
    {
      "key": "...",
      "path": "/models/model.gguf",
      "name": "Qwen3.8-27B",
      "architecture": "qwen35",
      "context_length": 262144,
      "quant": "Q4_K_S",
      "size_bytes": 16000000000,
      "split_count": 1,
      "kind": "model",
      "modified": 1760000000,
      "ares_runs": true
    }
  ]
}
```

`kind`: `model`, `projector` or `drafter`. A Flash-Next MTP file as its
makers publish it (architecture `qwen4exp`, holding only the block) is a
`drafter`.

`ares_runs` is true for a `model` whose architecture Ares runs (`qwen35`,
`qwen4exp`); false for other models and for drafters and projectors.

### `PUT /models/directories`

Saves the model folders alone (the setup wizard's step; `PUT /settings`
saves them with everything else) and scans them. Body
`{"directories": ["~/models", "/mnt/models"]}`: folders are trimmed and kept
once each; 400 when none is left. A folder that does not exist is kept (it
may be a disk not mounted yet) and reported:

```json
{
  "folders": [
    { "path": "~/models", "absolute": "/home/me/models", "exists": true, "models": 3 },
    { "path": "/mnt/models", "absolute": "/mnt/models", "exists": false, "models": 0 }
  ],
  "models": [ ... ]
}
```

`folders[].models` counts the models Ares runs under that folder; `models`
is as `GET /models/scan` returns it.

### `GET /models/companions?model=/models/model.gguf`

The drafters and image projectors a model can use, for the editor's
**Drafters** and **Image projector** menus and for recommended settings:
the MTP block in the model file, and the drafter and projector files in the
model folders, each marked whether Ares would take it for this model.

```json
{
  "architecture": "qwen35",
  "problem": null,
  "mtp_block": { "bytes": 351008768 },
  "dflash_download": true,
  "drafters": [
    {
      "path": "/models/mtp-q2_0.gguf",
      "name": "mtp-q2_0.gguf",
      "architecture": "qwen4exp-mtp",
      "kind": "mtp",
      "size_bytes": 889017216,
      "matches": false,
      "reason": "an MTP block of a qwen4exp model"
    }
  ],
  "projectors": [
    {
      "path": "/models/mmproj-Qwen3.8-27B-F16.gguf",
      "name": "mmproj-Qwen3.8-27B-F16.gguf",
      "architecture": "clip",
      "kind": "projector",
      "size_bytes": 927000000,
      "matches": true,
      "reason": null
    }
  ]
}
```

- `problem`: why nothing can match (the model file cannot be read, or Ares
  does not run its architecture); `null` otherwise.
- `mtp_block`: the block inside the model file, `null` when it has none.
- `dflash_download`: whether Ares has a DFlash2 drafter of this model to
  download (`drafters = dflash`), by the model's name: Qwen3.8 27B and
  Flash-Next, not Qwen4-35B-A3B.
- `kind`: `mtp`, `dflash` or `projector`.
- `matches` is true when Ares would take the file for this model; `reason`
  says why it would refuse it otherwise. Matching files come first.

The checks are the ones Ares makes when it loads the model
(`src/companions.rs` names each):

| File | Made for the model when |
|---|---|
| MTP block of a `qwen35` model | architecture `qwen35-mtp`, `block_count` the model's layers and one, `embedding_length` the model's |
| MTP block of a `qwen4exp` model | architecture `qwen4exp-mtp` with the model's shapes (width, attention heads, experts), or architecture `qwen4exp` holding only the block, at the model's layer count |
| DFlash drafter | architecture `dflash`, the variant Ares runs, the model's width and vocabulary, and only layers the model has |
| Image projector | architecture `clip`, projector type `qwen3vl_merger`, `clip.vision.projection_dim` = the model's `embedding_length` |

### `GET /fs/browse?path=/models&hidden=false`

Read-only directory listing, folders first, then by name. Returns entries with
`name`, `path`, `is_dir` and `size` (a link is shown as what it points to),
plus `parent`, and `truncated`: true when the folder held more than the 4,000
entries returned. Of a folder with more than 100,000 entries, only the first
100,000 are read. Disabled when `allow_fs_browse = false`.

## Ares lifecycle

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/ares/start` | start the child |
| `POST` | `/ares/stop` | graceful stop |
| `POST` | `/ares/restart` | stop + start with current settings/preset |

### Ares releases

Easy-Ares runs only the Ares it installed itself, from the official
releases on GitHub; see [simple-mode.md](simple-mode.md) §7 and
[updates.md](updates.md). One check or download runs at a time (409
otherwise). Nothing is checked or downloaded unless asked.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/ares/releases` | `settings` (`repository`, `prereleases`), `checked_at`, `releases` (newest first: `tag`, `name`, `published_at`, `prerelease`, `url`, `assets`: `name`, `url`, `size`, `digest`), `installed` (`tag`, `build_id`, `published_at`, `at`; a release whose build was pruned or deleted is left out), `running` (the installed release Ares runs, or null), `newer` (tags newer than any installed; all when none is), `update_available` (a newer release and a build stored already, also one from before releases), `builds_stored`, `job` (`id`, `kind` `check`/`download`, `status` running/done/failed/cancelled, `step`, `started_at`, `ended_at`, `error`, `release`, `asset`, `build_id`, `activated`, `progress`: `phase` `download` (`done` and `total` bytes), `unpack` or `store`, `log`) |
| `PUT` | `/ares/releases/settings` | `{"repository", "prereleases"}`; 400 for a repository that is not `owner/name`, 409 while a job runs. The API address (`api_url`) is only set in the settings file; `PUT /settings` keeps all of these |
| `POST` | `/ares/releases/check` | lists the releases; returns `job_id` |
| `POST` | `/ares/releases/download` | body (optional) `{"tag"}`, the newest release when left out: picks the asset for this machine (it names this OS and architecture, and the GPU backend when the release has several), checks its SHA-256 (GitHub's `digest`, else a `SHA256SUMS` file of the release), unpacks it into `<data>/releases/<tag>/` and stores its `ares` in the build store, labelled `release <tag>`. It becomes the active build only when none is. 400 for a tag that is not one; the job fails, storing nothing, for a wrong checksum or a release with no file for this machine. Returns `job_id`; SSE `builds` follows a stored release |
| `POST` | `/ares/releases/cancel` | stops the running job; 409 when none runs |

SSE `releases` events (`kind`, `status`, `step`) mark each step; poll
`GET /ares/releases` for the progress.

### Ares builds

Ares runs from a copy in the build store (`~/.local/share/easy-ares/builds`,
or `<home>/builds` with `--home` or `EASY_ARES_HOME`). See
[ares-builds.md](ares-builds.md) Phase B.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/ares/builds` | `builds` (newest first: `id`, `name`, `raw_version`, `version`, `commit`, `date`, `size`, `imported_at`, `last_used_at`, `proven_at`, `crashes`, `last_crash_at`, `enabled`, `label`, `active`, `previous`, `needed_by`), `active`, `previous`, `dir`, `keep_recent`, and `newer`: the newest stored build when it is newer than the one Ares runs (`id`, `name`, `label`), else `null` |
| `PUT` | `/ares/builds/{id}` | `{"enabled": bool, "label": "..."}`; the running build cannot be disabled (409) |
| `DELETE` | `/ares/builds/{id}?force=true` | deletes the stored copy; 409 for the running build, and 409 with `needed_by` for a build a saved configuration last worked on unless `force` |
| `POST` | `/ares/builds/{id}/activate` | an operation (`switch-build`) that restarts Ares on that build. Body (optional): `{"keep": [config ids]}` sets those configurations to the build they run on now (a revision each, action `kept on build`) before the switch. Options the build lacks in the configurations moving to it are refused before Ares is stopped, naming each. A build that fails to start is not rolled back; the error names the build to switch back to. |
| `GET` | `/ares/builds/{id}/compat` | every configuration's compatibility with the build: `build`, `build_name`, `blocked` (configurations a switch would move that it cannot run), `configs` (the fields of `/configs/{id}/compat` plus `name` and `moves`) |
| `GET` | `/profiles` | what test loads measured: `machine` (this machine's fingerprint) and `profiles` (newest first: `key`, `machine`, `this_machine`, `model`, `model_name`, `kv`, `parallel`, `vram_limit`, `loaded`, `held`, `room`, `drafter`, `drafting` (the longest context that ran with that drafter), `dropped` (the shortest Ares loaded without it), `decode_tps`, `at`, `job`); recommendations use the ones of this machine and build |
| `DELETE` | `/profiles?key=` | forgets one profile, so recommendations go back to the estimate; 404 when there is none |
| `GET` | `/configs/{id}/compat?build=` | `config`, `build`, `build_name`, `status` (`verified`, `compatible`, `needs-migration`, `incompatible`, `failed`), `missing` (options the build lacks), `migrations` (`key`, `kind` `renamed`/`removed`, `to`, `value`, `since_commit`, `note`), `notes` (options whose meaning changed), `failure` (Ares' reason); the build defaults to the one the configuration runs on |
| `POST` | `/configs/{id}/migrate` | `{"build", "accept": [keys]}` applies those migrations as a revision (action `migrated`); returns `migrated`, `config`, `compat`. 400 when nothing accepted applies |

A build is proven once a configuration has run on it without a crash (5
minutes loaded, or a requested stop after a load). SSE `builds` events
announce changes to the store (`built` after a build from the updates card).

## Doctor and version

### `GET /doctor`

Runs checks for the Ares build (the active stored build; none before
Easy-Ares has made one), `ares --version`, NVIDIA GPUs, model
directories, configuration validity, applied preset, internal address, and
process state.

### `GET /version`

Easy-Ares version information.

## HTTP and streaming notes

- Request bodies are limited to 64 MiB, matching Ares.
- Responses are streamed byte-for-byte.
- Client disconnect drops the upstream request.
- Ares' status code, body and headers are preserved except hop-by-hop headers.
- `accept-encoding` is forced to `identity`; encoding headers are not forwarded.
- `/health` is answered by Easy-Ares and reports the upstream state.
- Only Ares' API passes: `/v1/*`, `/tokenize`, `/detokenize`, `GET /props`
  (and `OPTIONS /props`). Its control routes (loading, unloading and
  downloading models, tools, slots, metrics) answer 404 on the public port,
  however the path is written: it is checked after dot segments, also
  percent-encoded ones, are resolved.
- A CORS preflight needs no API key; the request it is for does.

## Hardware and recommendations

### `GET /hardware`, `POST /hardware/refresh`

This machine: `gpus` (name, `vram_total`, `compute_capability`, `driver`,
`display_active`, PCIe, `ares_supported`), `cpu` (model, cores, `avx2`,
`avx512f`, `vnni`), `ram` (`total`, `available`, `swap_total`), `storage`
(free space and drive type where the prompt cache goes), `ares` (the build
identity, `supported`), `fingerprint` (a hash of the GPUs, driver, Ares build
and architecture; not of free memory) and `warnings`. A reading is kept for
30 s; `refresh` reads again.

### `POST /configs/recommend`

`{ "model": "/models/Qwen3.8-27B-UD-IQ3_XXS.gguf" }` returns safe runtime
settings for that model on this machine. It reads only: nothing is saved and
Ares is not touched.

```json
{
  "objective": "balanced",
  "options": { "context": 82944, "kv": "q8", "parallel": 1, "drafters": ["mtp"], "...": "..." },
  "reasons": { "context": "The most context that fits with 512 MiB to spare: ..." },
  "omitted": { "drafters": "No Flash-Next MTP block file ... was found" },
  "estimates": { "status": "fits", "headline": "...", "vram_used": 14600260018, "vram_budget": 15172894720, "context": 82944 },
  "confidence": "measured",
  "warnings": [],
  "hardware": "96e8fbc15e94",
  "keep": { "objective": "balanced", "confidence": "measured", "options": {}, "reasons": {} }
}
```

Only runtime options are recommended (`context`, `parallel`, `drafters`,
`draft-vocab`, `mmproj`, `mmproj-weights`, `image-max-tokens`, `cache`,
`cache-size`, `ram` for Flash-Next, `queue`, `max-tokens`, `ubatch-size`
for a mixture, and `kv` only as the default q8); never sampling, chat or
`expert-prune`. A mixture gets a micro-batch of 2,048 rows, else 1,024 (Flash-Next 1,024),
when it costs neither context nor the drafter; on the Vulkan backend
(Settings) it is left to Ares and named in `omitted`, because Ares refuses
more than 8 rows for a mixture there. The request may
carry `kv`, the K/V format set on the configuration: it is kept as the
user's choice (left out of `options`, without a note) and the context is sized for it. Fewer
K/V bits are never chosen, because they change how the model answers;
`suggestions` says what they would hold. Options the installed build does not take
are moved to `omitted`. `keep` is what a configuration stores as
`recommended` (see Configurations) so the dashboard can mark its fields.

## Sampling templates

### `GET /sampling/templates?model=/path/to/model.gguf`

`templates`: the built-in templates for that model file, matched by the name
in its metadata or its file name; the first is the default for a new
configuration. Each has `id`, `name`, `summary`, `source` and `options`, a
list of `[key, value]` pairs of sampling and thinking options to put in a
configuration. Empty for a model without known recommendations.

## History, undo and trash

Kept in the state folder (`config-history.jsonl`, `trash.json`,
`applied-history.json`), never in the settings file.

| Route | Does |
|---|---|
| `GET /configs/{id}/history` | `revisions`, newest first: `revision`, `at`, `action` (create, edit, saved, favorite, copy, restore, undo) and `config` as saved. The last 20 per configuration are kept; a save that changed nothing adds none. A configuration saved before history existed gets its state as a `saved` revision at its next save. |
| `GET /configs/{id}/history/{revision}` | one revision |
| `POST /configs/{id}/undo` | saves again the newest revision that differs from what is saved now; 409 when there is none |
| `POST /configs/{id}/revisions/{revision}/restore` | saves that revision again (adds it back if the configuration was deleted) |
| `DELETE /configs/{id}` | moves the configuration to the trash; Ares keeps serving it until the next apply |
| `GET /trash` | `trash`: `config`, `deleted_at`, `was_active`; entries older than 30 days are deleted |
| `POST /trash/{id}/restore` | puts it back (409 if that id exists), active again if it was and nothing else is |
| `DELETE /trash/{id}` | deletes it for good |
| `GET /applied/history` | the presets of the last 5 applies before they were replaced: `id`, `at`, `active`, `config_ids`, `applied_at`, `build` (the Ares build that ran it) |
| `POST /applied/{id}/restore` | an operation (`undo-apply`) that restarts Ares with that preset through the safe apply flow (rollback on failure) and restores the active configuration; it switches back to the build that ran it when that build is still kept and enabled; the preset it replaces is kept the same way. Saved configurations are not changed and show as not applied where they differ. |

Configuration saves take an optional `action` (edit, reset, recommended) for
the history label.

## Tuning jobs

A job loads candidate runtime settings of one configuration on a real Ares,
one after another, measures each and puts Ares back. See
[auto-tune.md](auto-tune.md) section 17, Phase 3.

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/tuning/jobs` | starts a job (202 `{"job_id"}`); 400 for a refused request, 409 while one runs |
| `GET` | `/tuning/jobs` | `jobs` (newest first) and `running` |
| `GET` | `/tuning/jobs/{id}` | one job |
| `POST` | `/tuning/jobs/{id}/cancel` | stops after the current step and puts Ares back |
| `POST` | `/tuning/jobs/{id}/configs` | a new configuration from a candidate that loaded (`{"candidate": n, "id", "name", "context_margin": per cent}`, all optional; the winner by default; `context_margin`, 0 to 50, shortens the context by that share, rounded down to 1,024 tokens and recorded in `tuned.context_margin`; left out, 5 for a result of a `context` job, or of a `balanced` job where a context lost the drafter and this one changed the context and kept it, else none; 0 for none): the job's base with only that candidate's settings changed, not a favorite, no aliases, not applied; `tuned` records where it came from. 409 for a candidate that did not load or an id that exists |
| `POST` | `/tuning/jobs/{id}/use` | "Use these settings": a candidate that loaded (`{"candidate": n, "context_margin": per cent}`, both optional; the winner by default; the same default margin, but none when the result did not change the context) written into the configuration the job tuned, as it is saved now: only the candidate's settings change, `tuned` records where they came from, the save is a revision with action `tuned` that `POST /configs/{id}/undo` reverses. Not applied. 409 while the job runs or for a candidate that did not load, 404 when the job or the configuration is gone |

Request:

```json
{
  "base_config_id": "qwen38-27b",
  "candidates": [{ "context": 65536 }, { "context": 98304, "kv": "q6" }],
  "benchmark": true,
  "fill": 0.25,
  "runs": "cold_warm",
  "search": false,
  "objective": "balanced",
  "max_loads": 12,
  "repeats": 1,
  "allow_downtime": true,
  "load_timeout_seconds": 900
}
```

`allow_downtime` must be `true`. Candidates are option overrides (`null`
removes one), at most 16, limited to runtime settings (`context`,
`parallel`, `drafters`, `draft-vocab`, `mmproj`, `mmproj-weights`,
`image-max-tokens`, `cache`, `cache-size`, `ram`, `queue`, `max-tokens`,
`batch-size`, `ubatch-size`). No
candidates: the configuration as saved.
With `search: true` (and no `candidates`) Easy-Ares chooses the candidates:
the base as saved, the longest context that loads (dense models, unless
`objective` is `speed`), the drafter on and off, and Flash-Next's RAM
budget; see [auto-tune.md](auto-tune.md) Phase 4. `objective` is `balanced`
(default), `context` or `speed`; `max_loads` 2 to 16 (default 12);
`repeats` 1 to 5 (default 3 for a search, else 1); `time_budget_seconds`
(default 1800).

`kv` and `keys` are refused: the K/V format and the indexer keys' format
change how the model answers, so they stay as the configuration sets them.
When a candidate does not fit, the job's `suggestions` say what fewer K/V
bits would hold, from Ares' own figure.

With `benchmark`, each loaded candidate gets a short untimed warm-up reply,
then a prompt that fills `fill` of its context (0.01 to 0.9, default 0.25;
at most what one request may hold when the context is shared by parallel
requests), counted with Ares' `/tokenize`, answered with 128 tokens. `runs`
`cold` reads that prompt with nothing from the prompt cache; `cold_warm`
(the default) then sends the conversation's next turn (that prompt, the
reply and a new question), so the prompt comes from the prompt cache. The
prompt cache of a tuning run is in the job's own folder, never the
configuration's.

A job has `status` (`running`, `done`, `failed`, `cancelled`, `stopped` by
the heat safeguard, `interrupted`), `stage`, `build`, `ares_was_running`,
`restore`, `error`, `suggestions`, `search`, `objective`, `repeats`, `base`
(the base configuration as it was), `ranking` (best first: `n`, `score`,
`context`, `decode_tps`, `prompt_tps`, `steadiness`, `drafter_dropped`), `winner`, `verdict`
(why it won) and `created` (configurations made from it), and per candidate `status` (`pending`,
`starting`, `loading`, `benchmarking`, `done`, `failed`, `cancelled`,
`stopped`, `skipped`), `load_seconds`,
`measured` (Ares' load plan, as in `/memory/measured`), `runs` (per run:
`kind` cold or warm, `prompt_tokens`, `cached_tokens`, `replayed_tokens`
(cached tokens Ares computed again to rebuild the model's running state),
`prompt_seconds` to
the first token, `prompt_tps` for the tokens read, `decode_tps`, `generated`,
`drafts_accepted`), `median` (the middle value per kind over the repeats),
`purpose` (why a search tried it), `decode_tps`, `prompt_tps` and
`drafts_accepted` of the cold median, `drafter_dropped` (Ares ran it without
the drafter it asked for, which had no room beside the context), `error` and `log_tail`. Every change is sent
as a `tuning` SSE event, and `GET /status` has `tuning` while one runs.

While a job runs, the public API answers `503` with `Retry-After: 60`, and
apply, start, stop, restart, load, activate, switch build and undo apply
answer 409.

Measured profiles are kept in `state/tuning-profiles.json` and used by `POST /configs/recommend` (its `confidence` is then `measured`); `GET /profiles` lists them.

## Test runs

A run loads chosen configurations one after another on a real Ares, runs
the tests asked for and keeps everything; see [tests.md](tests.md).

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/tests` | starts a run (202 `{"run_id"}`); 400 for a refused request, 409 while a run or tuning job holds Ares |
| `GET` | `/tests` | `runs` (summaries, newest first), `running`, and `standard`: the standard plan |
| `GET` | `/tests/{id}` | one run in full |
| `PATCH` | `/tests/{id}` | `{"name", "notes"}`, either optional |
| `DELETE` | `/tests/{id}` | deletes a finished run and its file; 409 while it runs |
| `POST` | `/tests/{id}/cancel` | stops after the current step, keeps what was measured and puts Ares back |
| `PUT` | `/tests/{id}/challenge/{config}/{attempt}` | your verdict on one coding-challenge attempt: `{"score": 0-5 or null, "works": {"ramps": true, "seesaw": false, ...}, "note"}`; the element keys are `ramps`, `seesaw`, `string`, `trapdoor`, `finale`; 404 for an unknown run or attempt, 400 otherwise |
| `GET` | `/tests/compare?runs=a,b&format=json\|csv` | `rows` (a configuration at one prompt size each), `differences` (settings and environments not the same for all) and `warnings`; `format=csv` gives the rows as a CSV download |

Request (only `config_ids` and `allow_downtime` are needed; a `standard`
run reads only `tests` and `load_timeout_seconds`):

```json
{
  "config_ids": ["27b-mtp", "27b-plain"],
  "allow_downtime": true,
  "name": "27B: MTP on and off",
  "notes": "",
  "kind": "custom",
  "tests": { "speed": true, "concurrent": false, "recall": true, "answers": true, "challenge": true },
  "prompt_sizes": [4096, 16384, 1048576],
  "reply_tokens": 256,
  "repeats": 3,
  "long_repeats": 3,
  "warm": true,
  "grow": true,
  "recall_sizes": [16384],
  "recall_depths": [0, 25, 50, 75, 100],
  "recall_reply_tokens": 2048,
  "questions": ["What is 17 times 23?"],
  "answer_tokens": 1024,
  "challenge_attempts": 2,
  "challenge_tokens": 32768,
  "challenge_thinking_tokens": 16384,
  "sampling": { "mode": "fixed", "temperature": 0.6, "top_p": 0.95, "top_k": 20, "seed": 42 },
  "load_timeout_seconds": 900
}
```

`sampling.mode` is `fixed`, `config` (each configuration's own) or
`greedy`. `repeats` is the replies timed per size (`long_repeats` over
131,072 tokens): the prompt is read once and the replies are written on top
of it. `grow` (default true) reads each size on top of the one before,
from the prompt cache; false reads each from nothing. A recall size the
context does not hold is tested once at the longest prompt it holds.
`challenge_thinking_tokens` is the challenge's budget of thinking tokens
(`reasoning_budget_tokens`), cut to leave 8,192 tokens for the file; 0
sends none. A `tests` object leaves out every test it does not name. While a
run goes, `GET /status` has `testing: {id, name, stage}`, the public API
answers 503 and the routes that start Ares answer 409, as for a tuning job.

## MCP server

`easy-ares mcp` is a client of this API for AI agents. See
[mcp.md](mcp.md).
