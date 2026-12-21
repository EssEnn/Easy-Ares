# Ares builds, capabilities and config compatibility

> **Status: all four phases done.** This document is the plan for making
> Easy-Ares aware of *which* Ares build it runs. Phase A (build identity and
> the options a build accepts, `src/capabilities.rs`), Phase B (the build
> store and switching, `src/builds.rs`), Phase C (config compatibility and
> migration, `src/compat.rs`) and Phase D (a build per configuration) are
> implemented; section 17 says what each covers and where it differs from
> the earlier sections.

All admin routes in this document are under `/_easy/api/v1`.

> The program path this document starts from (`settings.ares.binary`) was
> removed on the `updates` branch: Easy-Ares runs only the Ares it builds
> itself. See [updates.md](updates.md). Sections 6 to 13 are the first
> proposal and keep it as written; section 17 says what was built.

## 1. Problem

Ares has no releases. It changes every few commits, and its options change
with it: flags are added, renamed, removed, change defaults or change meaning.
Easy-Ares today assumes one fixed option catalog (`src/options.rs`) and one
mutable binary path (`settings.ares.binary`).

That fails in three ways:

1. **Wrong options shown.** The dashboard offers every catalog option, even
   ones the installed build does not accept. Saving one makes the next apply
   fail. (Real example: Ares `29c277e` rejected `--vram`; `0a8ffef` accepts
   it.)
2. **Configs rot silently.** A config that loaded yesterday can fail after
   `cargo build` in the Ares checkout replaces the binary, and nothing says
   why until a restart fails.
3. **No way back.** `~/ares/target/release/ares` is overwritten in place by
   every Ares build. Once it is replaced, the build a config was proven on is
   gone, so "go back to the version that worked" is impossible.

## 2. What this feature adds

1. **Build identity.** Every Ares binary is identified by the SHA-256 of its
   bytes, plus the version, commit and date it reports.
2. **Capabilities per build.** Easy-Ares reads `ares --help-json` (older
   builds: parses `ares --help`) for each build
   and stores what options it accepts. The dashboard shows only those; save
   and apply refuse options the build lacks.
3. **Config provenance.** Each config records which builds it has actually
   loaded on, and is checked against a new build before switching to it.
4. **Build store.** A copy of each build that has successfully loaded a
   config is kept. The user can switch Ares between the original and the
   updated build, with automatic rollback.

## 3. Decisions

From the owner:

| Decision | Value |
|---|---|
| Easy-Ares detects the Ares version | Yes, per binary |
| The dashboard shows only options the running build supports | Yes |
| Configs can go stale when Ares changes | Detect and report it; never fail silently |
| Keep a copy of an Ares build once a model has run on it | Yes |
| The user can choose the original or the updated build | Yes |

Confirmed by the owner (2026-11-29):

| Question | Decision |
|---|---|
| When is a build "proven"? | When a config has loaded on it and Ares has not crashed while using it: proven after 5 minutes with a model loaded, or at a requested stop or restart after a load. A model being swapped out or unloaded, or the user stopping Ares, is not a crash. A later crash is counted and shown on the build. |
| Is a new build adopted automatically? | No. Easy-Ares reports it; the user switches. (A new build is a release Easy-Ares installed from Settings → Ares: [updates.md](updates.md).) |
| Fallback if the new build fails to start | **None.** The user may be trying settings out, so nothing is reset behind their back: the build stays selected, the error and log tail are shown, and the previous build is one click away. Before stopping Ares, a switch still refuses a build that lacks an option the applied configs or server settings use. |
| Which builds are kept | The newest 5, the active build, and every build that is a saved config's last known good build. Settings → Ares builds lists them, and each can be disabled (kept, but not offered for switching), enabled again, or deleted. |
| Per-config build pinning | Done (2026-11-30): a configuration runs on a kept build of its own; a new one stays on the build it was made on unless set to follow Settings |
| Where builds are stored | `~/.local/share/easy-ares/builds/`, or `<EASY_ARES_HOME>/builds/` when set |
| Migration of renamed/removed options | Done (Phase C): proposed line by line, applied only on user confirmation, undoable |

## 4. Non-goals

- Building Ares behind the user's back. Since the desktop app
  ([desktop.md](desktop.md)) Easy-Ares fetches and builds Ares from its
  repository, but only when the user asks, and a new build is stored, not
  switched to (unless no build is stored yet).
- Linking Ares crates (`AGENTS.md` rule 4 still holds).
- Running two Ares builds at once. One process, one build, one preset.
- Guessing semantic changes. `--help` says that a flag exists and what its
  default is; it cannot say that `--kv q5` now means something different. Such
  changes are recorded by hand in the rename/notes table (section 7.4).

## 5. Vocabulary

| Term | Meaning |
|---|---|
| Source path | The binary path the user configures, usually `~/ares/target/release/ares`. Mutable; watched for new builds. |
| Build | One exact binary, identified by its content hash. Immutable once stored. |
| Build id | The first 12 hex digits of the SHA-256, e.g. `b3f1c2d4e5f6`. The full hash is stored too. |
| Active build | The build Ares is started from. |
| Capabilities | The parsed option set of one build (flags, value kinds, defaults, groups). |
| Proven / last known good | A build on which a config has reached `loaded`. |
| Compatibility status | A config's standing against a given build (section 8.2). |

## 6. Build identity

### 6.1 Fingerprint

For a binary at a path:

1. Hash the file (SHA-256, streaming, in `spawn_blocking`).
2. Run `<binary> --version`. Ares prints
   `ares <version> (<commit>, <date>)`, e.g. `ares 0.0.1 (0a8ffef, 2026-11-28)`.
   Parse it tolerantly: keep the raw string; version, commit and date are
   optional.
3. Run `<binary> --help-json` and `<binary> --help` and keep the raw texts
   (an older build refuses `--help-json`; section 7.1).

Both probes go through the existing `ares::probe` helper (current behavior):
stdin closed, an 8-second deadline (`ares::PROBE_TIMEOUT`), and the child
killed when the deadline passes, so a binary that ignores the argument and
starts serving is not left running.

The commit alone is not an identity: two builds of the same commit with local
edits, or with different build flags, report the same commit but differ in
bytes. The hash is the identity; the commit is for display.

Hash results are cached by `(path, size, mtime, inode)` so the stats loop and
the dashboard do not rehash 115 MB repeatedly.

### 6.2 Self-contained binary

Verified on the development machine: the Ares release binary links only
`libc`, `libm` and `libgcc_s`; CUDA is reached through the driver at runtime.
A copy of the file is therefore a complete, runnable build. If Ares ever
starts shipping side files (kernels, shaders, a `lib/` directory), the store
must copy those too; the capability probe should record the `ldd` result
so a change is noticed.

### 6.3 New-build detection

Easy-Ares checks the source path:

- at startup;
- when Settings → Ares binary changes;
- every 30 s while at least one dashboard is subscribed to the SSE stream
  (cheap `stat`; hash only when size/mtime/inode changed);
- on `POST /ares/builds/scan`.

When the source path's hash differs from every stored build, it is a **new
build**. Easy-Ares fingerprints it, computes capabilities and a compatibility
report for every config, and emits an SSE `builds` event. It does not switch to
it.

## 7. Capabilities

### 7.1 `ares --help-json`, and `ares --help` for older builds

Ares `9ff45848` (prometheion/ares#325, 2026-12-14) and later answer
`ares --help-json`: one JSON object with `ares` (the `--version` line),
`options` and `preset_keys`. Each option has `flag`, `short`, `off` (the off
form of a switch), `key`, `env`, `kind` (`switch`, `number`, `size`, `list`,
`choice`, `path`, `text`), `value` (the placeholder), `choices`, `default` (as
the help states it, often a sentence), `scope` (`command`, `server`,
`model`), `repeats`, `group` (set on the option that opens a group) and
`help`. The probe asks for it first (`parse_help_json`): each entry becomes a
flag of the record, an option without `group` takes the group opened before
it, fields Easy-Ares does not know are ignored, and an entry without a
`--flag` is a parse warning. `--help` is still read beside it, for the
closing notes (environment variables that are not options) and as the raw
record. A build that refuses `--help-json` ("unknown option", exit 2), or
answers something that is not that document, is read from `--help` as
below; the stored builds from before `9ff45848` are read so.

The help format (Ares `0a8ffef`) is regular:

```text
    Who may use the server.
        --api-key <KEYS>       Keys a request must carry one of, separated by
                               commas, ... [default: none, no key is asked for]
        --split <KIND>         single: one device holds the model
                               tensor: every device holds a slice of every block
                               layer: every device holds a range of blocks
                               [default: single on one device. ...]
```

Real cases the parser must handle, all present in `0a8ffef`:

```text
USAGE:
    ares --model <PATH> [OPTIONS]                      usage lines, not options
    -h, --help                 Print this help        option at 4 spaces
    -ub, --ubatch-size <ROWS>  Most rows of a step... multi-letter short flag
    -rea, --reasoning <on|off|auto>                   choices in the placeholder,
                               Whether a request ...  description on the next line
    Where the model goes. What is left out is decided from the devices and the
    model, and the log says how.                      heading over two lines
The log level is set with the RUST_LOG ...            closing notes at column 0
```

Parser rules:

- **Sections:** only lines after `OPTIONS:` are parsed. Text before it (the
  usage lines and the intro) is kept raw. Text at column 0 after the options
  is the closing notes (environment variables, section 7.5).
- **Option line:** indented 4 or more spaces and matching
  `(-short, )?--name( <PLACEHOLDER>)?`, where `-short` may have several
  letters (`-ub`, `-rea`). The description starts after two or more spaces on
  the same line, after one space following a placeholder that fills the
  column (`--allowed-hosts <LIST> Names`), or on the next line.
- **Group heading:** a run of consecutive lines indented exactly 4 spaces that
  do not start with `-`, between options. The lines are joined; the first
  sentence is the group label and the rest is the group description.
- **Continuation:** following lines indented to the description column belong
  to the same option.
- **Default:** after joining the description, a trailing
  `[default: ...]` (possibly wrapped across lines) is the default text.
- **Switch:** an option with no placeholder takes no value (preset value
  `true`/`false`).
- **Value kind:** from the placeholder (`<PATH>`, `<FILE>`, `<TOKENS>`,
  `<SECONDS>`, `<LIST>`, `<KIND>`, `<KEYS>`, `<ADDR>`, `<PORT>`, ...). Unknown
  placeholders become `text`.
- **Choices:** a placeholder of the form `<a|b|c>` lists the exact choices
  (`--reasoning <on|off|auto>`); these are validated.
- **Choices hint:** for `<KIND>`-style options, description lines of the form
  `word: explanation` at the start of a line are recorded as choice hints.
  They are hints only; validation does not reject a value outside them.

The parser must be tolerant. An unparseable line is kept in a
`parse_warnings` list, never fatal. The raw help (and `--help-json`) is
stored with the build so a better parser can re-run over old builds: a
record of an older `parser_version` is read again from the build.

### 7.2 Capability record

Illustrative shape (values abbreviated):

```json
{
  "build_id": "b3f1c2d4e5f6",
  "parser_version": 2,
  "source": "help-json",
  "flags": {
    "vram":    { "value": "size", "placeholder": "SIZE", "group": "...",
                 "default": "...", "switch": false, "scope": "server" },
    "split":   { "value": "kind", "placeholder": "KIND", "group": "Where the model goes",
                 "default": "single on one device...", "choices_hint": ["single", "tensor", "layer"] },
    "log-text":{ "switch": true, "group": "...", "default": null }
  },
  "env_vars": ["RUST_LOG", "ARES_LIBCUDA"],
  "preset_keys": ["aliases", "load-on-startup", "idle-unload"],
  "parse_warnings": []
}
```

`source` is `help-json` or `help`; `scope` and `repeats` come only from
`--help-json` (`null` and `false` from `--help`).

A switch such as `--log-text` has no `[default: ...]` in the help; its default
is off.

Stored as `state/capabilities/<id>.json`, with the raw `<id>.help.txt` and,
for a build that has it, `<id>.help.json`.

### 7.3 Merging with the catalog

`src/options.rs` stays the source of labels, tooltips, scopes, controls and
restart behavior — the things `--help` cannot express well. Capabilities
decide **existence** and **default**:

| Catalog | Build | Result |
|---|---|---|
| present | present | shown; default taken from the build, catalog default as fallback |
| present | absent | hidden in new configs; if a config uses it, shown as **unsupported in this build** |
| absent | present | shown in the advanced section as a generic option, using the build's help text and value kind |
| core preset key (`model`, `aliases`, `load-on-startup`, `idle-unload`) | — | always present |

`GET /options` gains a `build` parameter (default: active build) and returns
each option with `available`, `build_default` and `source` (`catalog`,
`build`, `both`). The dashboard keeps reading the catalog from this endpoint;
`web/app.js` still has no second copy of any option.

The existing `GET /options/check` (current behavior: runs `ares --help` and
diffs flags against the catalog) becomes a view over the stored capability
record, keeping its response fields for compatibility.

### 7.4 Renames and notes

`--help` cannot tell a rename from a removal plus an addition. A small,
hand-maintained table in `src/options.rs` records known changes:

```rust
pub struct OptionChange {
    pub key: &'static str,          // old key
    pub since_commit: &'static str, // first Ares commit with the change
    pub kind: ChangeKind,           // Renamed(new_key) | Removed | Meaning(note)
    pub note: &'static str,
}
```

It is used only to propose migrations (section 8.3). Updating it is part of
the existing "When Ares changes" checklist in `docs/ares-compatibility.md`.

### 7.5 Enforcement

- **Save:** a config option the active build lacks is rejected with an error
  naming the option and the build (`option 'kv-swap' is not accepted by Ares
  0a8ffef (b3f1c2d4e5f6)`), unless the user explicitly saves it as a draft for
  another build.
- **Apply / start:** `build_args` and the preset renderer refuse to emit any
  flag or key that the target build lacks. This replaces "find out when Ares
  exits with code 2".
- **Server settings:** the same check covers the server flags `build_args`
  emits today without checking: `--timeout`, `--ram`, `--vram`, `--api-key-file`,
  `--allowed-hosts`, `--cors-origins`, `--log-file`, `--log-text`, and
  `--log-format`, which is emitted on every start. Only the startup flags
  Easy-Ares cannot work without (`--models-preset`, `--host`, `--port`) are
  required; a build lacking one of those is refused outright. `extra_args`
  are checked against the build too.
- **Environment:** Ares reads `ARES_*` environment variables as options. A
  key in `settings.ares.env` that maps to an unknown option is reported as a
  warning. Ares also reads a few non-option variables (`RUST_LOG`,
  `ARES_LIBCUDA` for the driver library); the help text's closing paragraph
  lists them, and the parser records them so they are not flagged.

### 7.6 Relationship to auto-tune

`docs/auto-tune.md` section 7.4 requires a capability probe before
recommending any flag. This feature provides it. Auto-tune and safe defaults
consume the capability record; they do not run their own `--help` parsing.
Auto-tune fingerprints and the measured profile cache should use the build id
instead of the bare Ares commit.

## 8. Config compatibility

### 8.1 Provenance metadata

Each config gains metadata that is never rendered into the preset:

```toml
[configs.ares]
pin = ""                          # Phase D stores this as the config field ares_build
last_good_build = "b3f1c2d4e5f6"
last_good_at = 1795890934
verified_builds = ["b3f1c2d4e5f6", "9a8b7c6d5e4f"]   # bounded, newest first
```

A config is marked good on a build when, with that build active, Ares reports
the config `loaded` in `/v1/models`. The stats loop already polls
`/v1/models`, so this needs no new Ares calls.

### 8.2 Compatibility status

For a config C and a build B:

| Status | Meaning |
|---|---|
| `verified` | C has loaded on B |
| `compatible` | Every option of C exists in B; not yet loaded on B |
| `needs-migration` | C uses an option B lacks, and the rename table proposes a fix |
| `incompatible` | C uses an option B lacks, with no known fix |
| `failed` | C was applied on B and failed to load (error and log tail kept) |

The dashboard shows the status against the active build on every config, and
a full matrix (configs × builds) on the builds page.

### 8.3 Migration

For `needs-migration` and `incompatible` configs Easy-Ares proposes a diff.
Hypothetical example (these option changes and commits are invented):

```text
qwen38-27b against b3f1c2d4e5f6
  - old-option = "x"       removed in <commit> (no replacement)
  ~ old-name → new-name    renamed in <commit>
```

The user accepts or rejects each line. An accepted migration is a normal
config edit: it creates a revision (the revision/undo system from
`docs/auto-tune.md` section 11) and can be undone. Migration never runs
automatically, and never changes sampling or chat options except by an
explicit rename.

## 9. Build store

### 9.1 Layout

```text
~/.local/share/easy-ares/builds/
  b3f1c2d4e5f6/
    ares                 copy of the binary (reflink where the filesystem allows)
    build.toml           identity and bookkeeping
    help.txt             raw `ares --help`
    capabilities.json    parsed capabilities
```

`build.toml`:

```toml
id = "b3f1c2d4e5f6"
sha256 = "b3f1c2d4e5f6..."
size = 114866104
version = "0.0.1"
commit = "0a8ffef"
date = "2026-11-28"
raw_version = "ares 0.0.1 (0a8ffef, 2026-11-28)"
source_path = "/home/mo/ares/target/release/ares"
imported_at = 1795890934
first_good_at = 1795890990
label = ""        # user label, e.g. "before KV rework"
notes = ""
```

Copies are written to a temporary file in the same directory, hashed again,
made read-only (`0555`) and renamed into place. A copy whose hash does not
match is discarded. Use `cp --reflink=auto` semantics (`FICLONE` ioctl, with
a normal copy as fallback) so btrfs/xfs copies cost no space until the source
changes.

### 9.2 When a build is stored

A build is copied into the store when it first becomes **proven**: a config
reaches `loaded` on it. Builds that were only probed are fingerprinted and
cached in memory, not copied. The user can also import a build explicitly.

### 9.3 Running from the store

Once a build is stored, the supervisor starts Ares from the stored copy, not
from the source path. This makes "the running build" exact: a `cargo build`
in the Ares checkout cannot change the binary under a running or restarting
Easy-Ares. The source path becomes the place new builds are discovered.

`settings.ares.binary` keeps its current meaning for users who never use the
store: if no build is active yet, Easy-Ares runs the source path as today.

### 9.4 Switching builds

`POST /ares/builds/{id}/activate` is an operation like apply:

1. Load the target build's capabilities.
2. Check every config. If any is `incompatible` or `needs-migration`, refuse
   unless the request lists them in `exclude` (they are left out of the preset
   and reported) or they were migrated first.
3. Render the preset for the target build.
4. Stop Ares.
5. Start the target build with that preset and wait for `/health`.
6. On failure, restart the previous build with the previous preset (the
   existing rollback, extended from "preset" to "build + preset").
7. On success, record the active build and the applied snapshot, then preload
   the active config.

The applied snapshot (`applied` in the store) gains the build id, so undo of
the last apply (`docs/auto-tune.md` section 11.4) also restores the build.

### 9.5 Retention

Never deleted automatically:

- the active build and the previously active build;
- any build that is some config's `last_good_build` or `ares_build`;
- any build with a user label.

Of the remaining builds, the newest 5 (setting `ares.keep_unreferenced_builds`)
are kept; older ones are removed. The builds page shows disk usage per build
and in total (~115 MB each without reflinks). Manual deletion asks for
confirmation and is refused for protected builds.

### 9.6 First run after upgrade

On the first start with this feature:

1. Fingerprint the current `settings.ares.binary`.
2. If Ares is running and healthy with the applied preset, import that build,
   make it active, and mark each config that is currently `loaded` as good on
   it (`last_good_at` = now, provenance `assumed: pre-existing`).
3. Otherwise import nothing and wait for the first proven load.

## 10. Settings and data model

```toml
[ares]
binary = "/home/mo/ares/target/release/ares"  # source path (existing field)
active_build = "b3f1c2d4e5f6"                 # "" = run the source path directly
builds_dir = ""                               # "" = default location
keep_unreferenced_builds = 5
auto_fallback = true                          # roll back to the previous build on start failure
on_new_build = "notify"                       # notify | adopt
```

`adopt` means: on the next apply/restart, use the newest compatible build
(still with rollback). The proposed default is `notify`.

## 11. API additions

```text
GET    /ares/builds                       list stored + detected builds, disk usage
POST   /ares/builds/scan                  re-check the source path now
POST   /ares/builds/import                { "path": "/abs/ares" } store a build explicitly
GET    /ares/builds/{id}                  build.toml + compatibility of every config
GET    /ares/builds/{id}/capabilities     parsed capability record
GET    /ares/builds/{id}/help             raw help text
PUT    /ares/builds/{id}                  { "label", "notes" }
POST   /ares/builds/{id}/activate         operation; { "exclude": [config ids] }
DELETE /ares/builds/{id}                  refused for protected builds

GET    /options?build={id}                catalog merged with that build
GET    /configs/{id}/compat?build={id}    status + proposed migration
POST   /configs/{id}/migrate              { "build", "accept": [change ids] }
```

SSE gains a `builds` event (new build detected, build stored, build
activated, compatibility changed). All routes use the existing admin auth and
the `X-Easy-Ares-Request: 1` rule for mutations.

## 12. UI

- **Settings → Ares builds:** table of builds (label, version, commit, date,
  short id, size, imported, last used, number of configs proven on it,
  active/previous/new marker). Actions: activate, label, delete, view help.
- **New-build banner:** "A new Ares build was found at `<source path>`:
  `0b1c2d3` (2026-12-02). 3 configs compatible, 1 needs migration." Buttons:
  review, switch, dismiss.
- **Compatibility review:** the configs × builds matrix and each migration
  diff, with per-line accept.
- **Configurations page:** options the active build lacks are hidden for new
  configs; existing values that the build lacks are shown in red with
  "not in this build" and the migration action. A badge shows
  "verified on 0a8ffef" or "untested on the current build".

No new framework; vanilla JS as today.

## 13. Security

- Probing a build runs it (`--version`, `--help`). Importing a build, or
  changing the source path, therefore executes a file chosen by the caller.
  That is no wider than today (setting `ares.binary` and `POST /ares/validate`
  already run the file), and it stays behind the same rules: admin auth, and
  `X-Easy-Ares-Request: 1` on every mutation.
- `POST /ares/builds/import` accepts only an absolute path to a regular,
  executable file; it does not follow it if it is a directory or device.
- The builds directory is created `0700` and its files `0555`, owned by the
  Easy-Ares user. Before each start the stored binary's hash is checked against
  `build.toml`; a mismatch refuses the start and reports tampering or
  corruption instead of running the file.
- Build metadata and help text are data. They are shown escaped in the
  dashboard and never interpreted.

## 14. Code structure

Modules (all built):

```text
src/builds.rs        fingerprint, store layout, import/copy, retention
src/capabilities.rs  --help-json and --help parsers, capability record, catalog merge
src/compat.rs        compatibility status per configuration and build, migrations
```

Existing modules to extend:

- `src/ares.rs` — `--version` parsing gets commit/date fields (it stays the
  only place that knows Ares output shapes)
- `src/options.rs` — `OptionChange` table; catalog merge entry points
- `src/store.rs` — `[ares]` build settings, `[configs.ares]` provenance,
  build id on the applied snapshot
- `src/preset.rs` — render and `build_args` against a capability record;
  refuse unsupported keys
- `src/supervisor.rs` — start a given build path; apply/rollback over
  build + preset
- `src/stats.rs` — mark configs good when they reach `loaded`
- `src/admin.rs` — routes and the `activate_build` operation
- `src/bin/fake-ares.rs` — a `--help` that mirrors the Ares format, with
  variants (section 16); the variant `checks` also answers `--help-json`
  and `--check-preset`

## 15. Upstream asks for Ares

Parsing human help text was the weakest part of this design. Since Ares and
Easy-Ares are developed together, two small Ares additions made it robust
(1 and 2, done). Easy-Ares uses them when the capability probe finds them,
and falls back to `--help` parsing otherwise. Items 3 to 5 and 17 are
behaviour Easy-Ares works around; items 6 to 16 are figures Easy-Ares reads
from Ares' log text, estimates, or cannot get at all; item 18 is releases.
Each names its issue in prometheion/ares; those from 2026-12-14 were checked
against Ares main `4557d218`.

1. **`ares --help-json`** (prometheion/ares#309, done in #325, Ares
   `9ff45848`, 2026-12-14) — every option with flag, short and off forms,
   key, variable, value kind, choices, default, scope, repeats, group and
   help, plus the preset-only keys. Not given: the commit that introduced an
   option. Easy-Ares reads a build's options from it (section 7.1) and falls
   back to `--help` for older builds.
2. **`ares --check-preset <FILE>`** (prometheion/ares#308, done in #325) —
   reads a preset as a start would (keys, values, options against each
   other, model files, drafters, projector, architecture, vocabulary, chat
   template; not devices or memory) and exits 0 with `<file>: ok, N
   model(s)` or 1 with a line per problem (`<file>:<line>: …`, or
   `<file>: [<section>]: …` for a model's own file). `Supervisor::apply`
   writes the new preset to `state/preset.check.ini` and runs the target
   build's check on it, with the model options of the start's command line
   and its environment, **before** stopping the running Ares (60 s at most).
   A problem refuses the apply, each named by its configuration, and Ares
   keeps serving. A build without the flag, or a check that cannot run
   (exit 2, a timeout), is skipped: the start and rollback find the
   problem as before.

Found while running Easy-Ares on Ares `192928b` (2026-12-03):

3. **Reads are not use** (prometheion/ares#306). `GET /metrics?model=`,
   `/props?model=` and `/slots?model=` take a hold on a loaded model, and
   releasing it sets its `last_used` (`crates/server/src/models.rs`,
   `Hold::drop`), so a monitor that polls them keeps `idle-unload` from
   ever running out. Easy-Ares works around it by unloading idle models
   itself (`src/idle.rs`); if reads stopped counting, the preset's
   `idle-unload` would do it.
4. **VRAM back at once after an unload** (prometheion/ares#157, fixed on
   Ares main on 2026-12-06; the check on hardware is in #191). After
   unloading Flash-Next, Ares logged "8.07 GiB of what the model took did
   not come back", and the 27B it loaded next was refused twice ("the
   devices hold about 0 tokens", 503 `model_load_failed`); a minute later
   it loaded. Easy-Ares retries such a refusal after 10 and 20 s, and keeps
   doing so for builds from before the fix.
   Reproduced on 192928b (2026-12-03), 1 in 11 Flash-Next unloads: 6.25 of
   14.40 GiB came back, 8.01 GiB did not, and 44.6 GiB of RSS stayed; a
   second later the process held no VRAM and 1.9 GiB of RSS. Nothing leaked:
   the expert tier (`Flow`: the expert slots and the RAM tier) was freed
   late, because `Loaded::unload` waited only for the runtime's `Arc` while
   the RAM and VRAM watches could still hold the tier.
5. **Unknown metadata keys** (prometheion/ares#307). A GGUF merge
   (Qwen3.8-27B Omnimerge v6) adds `qwen35.attention.recurrent_layers`,
   which Ares refuses as an unknown key of the architecture; `qwen4exp`
   already reads the same array. When its values match the layout Ares
   derives from `full_attention_interval`, Ares could accept it, and refuse
   it only when it differs.

### Telemetry

Found by going through the Easy-Ares work up to 2026-12-14 and checking
against Ares `c8eaf75`'s `/metrics`, `/props`, `/v1/models` and `/slots`.
Easy-Ares starts Ares with `--log-format json`, but the figures are in the
English `message` of each line (only `path` is a field of its own), so a
reworded line makes Easy-Ares lose the figure without an error.

6. **`/metrics` during a step** (prometheion/ares#311). `GET /metrics`
   (plain or `?model=`) is answered only between the model's steps. One
   step of a long prompt (32K tokens, near a minute at 1M) outlasts the
   collector's 5 s timeout, so the statistics stand still and the dashboard
   estimates how far a prompt read has got from the time since it started
   (`web/app.js`). The ask: answer `/metrics` during a step, or report each
   running request's prompt tokens read so far.
7. **A gauge of waiting requests** (prometheion/ares#311).
   `ares_request_queue_seconds` counts a request once it has waited, and
   `ares_sequences` counts those running; nothing counts the requests
   waiting now. Calls that only count tokens are logged `request … taken`
   and answered with no `started` or `finished` line (8ec55ba), so
   `src/requests.rs` matches them to the counting calls Easy-Ares makes or
   passes on. The ask: an `ares_requests_waiting` gauge, and count-only
   calls logged as counts or not as taken.
8. **The load plan as data** (prometheion/ares#310). `src/memory.rs`
   (`LoadRecorder`) reads about ten differently worded lines ("a plan may
   take", "plan: context of", "plan: K in", "plan: RAM", "estimate, device
   … room for expert slots", "steps of up to", "; taken", "loaded in") for
   the device, the weights, K and V per 1000 tokens, recurrent state per
   sequence, the expert slot room, the RAM buffers and what the load took.
   The memory estimate and the recommendations rest on these. The ask: the
   plan and what the load took as JSON in `/props?model=` or `/v1/models`,
   or as fields of one log event.
9. **Each request's record as data** (prometheion/ares#310).
   `src/requests.rs` reads "taken", "started after", "prompt eval time =",
   "eval time =", "draft acceptance =" and "finished (…)" for the model,
   queue time, prompt and cached tokens, prompt time, writing speed, draft
   acceptance, tokens generated and thinking tokens. The ask: the same
   values as fields of the JSON log line, with the request ID and how it
   ended (stop, length, cancelled, refused).
10. **Memory Ares holds, per model and device** (prometheion/ares#312).
    Easy-Ares has only `nvidia-smi` for the whole card and its own estimate
    for the split; on 2026-12-13 the share of Qwen4-35B Q6_K_XL's experts in
    RAM (61 %) came from the estimate, not a measurement. The ask: gauges of
    the VRAM per device and the RAM each loaded model holds
    (`ares_vram_bytes{device}`, `ares_ram_bytes`), and the model's number of
    experts next to `expert_vram_experts` and `expert_ram_experts`.
11. **Load progress** (prometheion/ares#312). `/v1/models` says `loading`,
    at times with "fetching …" or "waiting for room: …", and nothing more. A
    Q6_K_XL load took 158 s against 12 s for IQ3_XXS, and nothing told
    whether the time went to reading the file or to uploading it. The ask:
    the phase and the bytes done of the total in `/v1/models` and
    `/models/sse`, and the time the last load took as a metric.
12. **Unloaded means the memory is back** (not filed). `/models/sse`
    reported an unload before the memory was free (item 4), so the gateway
    sends a load Ares refused for want of room again after 10 s and 20 s.
    The fix for #157 makes the unload wait for the memory, so this was not
    filed; the retry stays for older builds.
13. **Expert figures per request** (prometheion/ares#310). The expert
    counters cover the whole model, so with several requests running they
    cannot be told apart, and on 2026-12-13 three 64K decode runs of one
    configuration (125, 87 and 91 tok/s) could not be explained. The ask:
    the expert hit rate and the time spent waiting for experts in each
    request's `finished` record.
14. **Why Ares exited** (prometheion/ares#310). Easy-Ares gets the exit
    code or signal and the log tail; a CUDA out-of-memory, a panic and a
    kill look alike. The ask: a last log line with the kind of failure (out
    of memory, CUDA error, panic, bad preset) and the model, as fields.
15. **Thinking tokens as a counter** (prometheion/ares#313). The tokens
    spent thinking are only in each request's `finished` line. The ask:
    `ares_thinking_tokens_total` next to `ares_generated_tokens_total`.
16. **Tool calls the model wrote badly** (prometheion/ares#313). Nothing
    counts a tool call Ares could not read. The ask: a counter of them.

Ares `c8eaf75` already reports these, and Easy-Ares does not read them yet:
`requests_refused_total`, `requests_cancelled_total`,
`requests_outranked_total`, `requests_displaced_total`, `prefix_hits_total`,
`graph_failures_total`, the SSD cache (`cache_ssd_*`),
`checkpoint_ram_bytes`, `expert_ahead_wasted_total` and `GET /slots`.

### Also filed on 2026-12-14

17. **Checkpoints out of RAM are a 500** (prometheion/ares#305). When
    `--ram` has no room for more K and V, the request ends with a 507
    `insufficient_memory`; when it has no room for more checkpoints, with a
    500 internal error (`crates/runtime/src/ram.rs`: `book_checkpoints` maps
    the refusal to `ModelError::Invalid`). Seen on `0a8ffef` with
    Flash-Next on a machine made to look like 16 GB of RAM
    ([auto-tune-small-machines.md](research/auto-tune-small-machines.md)).
    Auto-tune treats both as "this context does not fit".
18. **Releases** (prometheion/ares#314). Easy-Ares installs Ares only from
    its releases ([updates.md](updates.md)); the file picker is to be
    checked against the first one. The ask: tagged releases with a Linux
    x86_64 CUDA build, and a version in `ares --version` that names the tag.

## 16. Testing

All in Rust; no Python.

Unit:

- help parser against captured real help texts, stored as fixtures
  (`tests/fixtures/ares-help/0a8ffef.txt`, and the older `29c277e` without
  `--vram`)
- `--help-json` parser against the real `b85c4346.json`, checked to agree
  with the `--help` of the same build; the probe falls back to `--help` for
  a build that refuses `--help-json`
- `--check-preset` lines named by their configuration; the model options of
  a start's command line passed to the check
- version-string parsing, including missing commit/date
- catalog merge table (section 7.3), every row
- compatibility status for each case in section 8.2
- rename table produces the expected migration diff
- retention never selects a protected build

Integration (fake Ares):

- Fake Ares prints a help text in the Ares format. Variants are produced by
  copying the fake binary and appending a marker to the copy (an ELF file
  tolerates trailing bytes); the fake reads the marker from its own executable
  to choose its version and help text. Each copy therefore has its own hash,
  like a real new build.
- the variant `checks` refuses a bad preset before Ares is stopped; the
  plain fake (like `0a8ffef`) refuses `--help-json` and `--check-preset`,
  so every other apply test runs the older path
- new build detected at the source path → SSE event, no switch
- first proven load stores the build; Ares then runs from the stored copy
- activating a build whose help lacks an option a config uses is refused
- activating a build that fails to start rolls back to the previous build and
  preset
- `build_args` never emits a flag the target build lacks

Manual:

- rebuild Ares from a newer commit, confirm detection, review, switch, and
  switch back to the original build

## 17. Phases

### Phase A — Build identity and capabilities

**Status: done (2026-11-29).** Implemented in `src/capabilities.rs`; the
record is stored in `<state>/capabilities/<id>.json` until the build store of
Phase B exists. Checked against Ares `0a8ffef` (build `7f4937ccfc16`).

Deliver: fingerprinting, `--help` parser, capability record, `/options?build`,
enforcement at save/apply, rework of `/options/check`.

Acceptance:

- the dashboard hides options the installed build lacks
- saving or applying an unsupported option fails with a named error, before
  Ares is stopped
- `build_args` refuses unsupported server flags (the `--vram` case)

This phase should land **before auto-tune Phase 1**, which depends on it.

### Phase B — Build store and switching

**Status: done (2026-11-29).** `src/builds.rs`, the routes under
`/ares/builds`, Settings → Ares builds, a new-build banner, and the MCP
tools `list_builds` and `switch_build`. It follows the owner's decisions in
section 3, which differ from the first proposal in sections 9 and 10:

- Ares **always** runs from a copy in the store, not only after a build is
  proven. Since [updates.md](updates.md) there is no program path: every
  stored build is one Easy-Ares installed itself (`src/releases.rs`), and the copy
  is checked against its hash before every start. A build is then marked proven by the rule in
  section 3; until then it shows "not proven yet".
- A failed switch is **not rolled back**: the build stays selected, the error
  names the build to switch back to, and switching back also starts Ares.
  Options the target build lacks are still refused before Ares is stopped.
- Retention: the newest 5, the active build, and each saved configuration's
  last good build. Builds can be disabled (kept, not offered), enabled again
  and deleted; deleting a build a configuration last worked on asks first.
- Layout: `<builds>/<id>/ares` (mode `0555`), `<builds>/<id>/build.json`,
  `<builds>/index.json` (active, previous, last good build per
  configuration). The parsed help stays in `<state>/capabilities/`.
- No new settings keys: the active build lives in `index.json`, so saving
  Settings cannot overwrite it; `keep_unreferenced_builds`, `auto_fallback`
  and `on_new_build` are fixed by the decisions above.
- A new build is one Easy-Ares made from the updates card; a stored build
  newer than the active one is `newer` in `GET /ares/builds` and shown in a
  banner and in Settings → Ares builds.

Each apply snapshot records the build that ran it, and undo of an apply
switches back to that build when it is still kept and enabled (otherwise
it stays on the current build and says so). Settings → Ares builds names a
build with **Label**.

Acceptance (covered by `ares_runs_a_stored_build_and_switches_without_rollback`):

- rebuilding Ares does not change the running binary
- the user can switch between stored builds; a build that fails to start
  stays selected and switching back is one step
- retention keeps the active build and what configurations need

### Phase C — Config compatibility and migration

Deliver: provenance metadata, compatibility statuses and matrix, rename table,
migration diffs.

Acceptance:

- a config using a removed option is flagged before any switch
- an accepted migration is undoable

Depends on the revision system from auto-tune Phase 2 for undo.

**Done (2026-12-03), as built:**

- **Where it is.** `src/compat.rs` works out the status of a configuration
  on a build and applies migrations; `options::OPTION_CHANGES` is the
  change table (`OptionChange` with `ChangeKind::Renamed(new)`,
  `Removed` or `Meaning`). It is empty for real builds: between Ares
  0a8ffef and 192928b options were only added. Under the `test-fixture`
  feature it holds one entry (`window` removed) for the end-to-end test.
- **Provenance** lives in the build store's index, not on the
  configuration (§8.1 proposed `[configs.ares]`): `verified` (config →
  the builds it has loaded on, newest first, at most 8) and `failed`
  (config → build, Ares' reason, time; cleared by a later load on that
  build). A configuration counts as verified the moment Ares reports it
  `loaded`, before the build is proven. The stats loop feeds both.
- **Statuses** are those of §8.2. `failed` wins over `verified` only while
  the options all exist; missing options decide first.
- **Routes:** `GET /configs/{id}/compat?build=` (default: the build it runs
  on), `POST /configs/{id}/migrate {"build", "accept": [keys]}` (a revision
  with action `migrated`), `GET /ares/builds/{id}/compat` (every
  configuration, `moves` for those a switch would move, `blocked` for
  those of them it cannot run).
- **Switching** (§9.4): instead of leaving configurations out of the
  preset (`exclude`), `POST /ares/builds/{id}/activate {"keep": [ids]}`
  sets them to the build they run on now as their own build (Phase D), a
  revision each (`kept on build`), and they keep running there. Without
  `keep`, the refusal names every configuration and option the build
  lacks.
- **Dashboard:** a Compatibility field under the Ares build on each
  configuration, with the migration lines to tick and apply; a
  configurations × builds table under Settings → Ares builds, with a line
  on what the newer build cannot run; Switch asks to keep
  those configurations where they run.
- **MCP:** `build_compat`, `migrate_config`, and `keep` on
  `switch_build`.

### Phase D — A build per configuration (done)

Each configuration has an `ares_build`: a kept build id, or empty to follow
the build chosen in Settings → Ares builds. A configuration created without
one takes the build Ares runs at that moment, so it stays on the build it
was made on; the editor's **Ares build** field offers the kept, enabled
builds and **Follow Settings**. Copies and tuned configurations keep their
source's build.

- **Which build runs.** One Ares process, one build: the active
  configuration's. With none active, the Settings build when a configuration
  follows it, else the build of the first configuration.
- **The preset** holds only the applied configurations that run on that
  build (`FileData::for_build`). Apply refuses a configuration whose build is
  no longer kept, and checks each configuration against its own build and
  the server flags against the build Ares starts from, before Ares is
  stopped. An apply that changes nothing but the build restarts Ares.
- **Activating** a configuration on another build restarts Ares on that
  build with the configurations that run on it, through the apply flow, with
  rollback to the previous preset and build. Loading one is refused with
  409 until it is activated. `/v1/models` lists favorites on another build
  with status `needs_restart`.
- **Switching the Settings build** moves only the configurations that follow
  it. When the active configuration has a build of its own, Ares stays on it
  and only the preset changes.
- **Retention.** A build a configuration runs on is never pruned, and
  deleting it is refused (409) until those configurations choose another.
- **Tuning** runs candidates on the base configuration's build.
- Configurations saved before this phase follow Settings; nothing moves
  until a build is chosen for them.

## 18. Risks

| Risk | Mitigation |
|---|---|
| Help format changes | Tolerant parser, stored raw help, parser version, upstream `--help-json` |
| A flag keeps its name but changes meaning | Hand-maintained `OptionChange` notes; proven-build provenance shows what last worked |
| Disk usage | Reflink copies, retention, size shown in UI |
| Stored binary corrupted | Hash verified on copy and before each start |
| Old build cannot read a newer model file | Shown as `failed` with the Ares log tail; the user picks another build |
| Users confused by source path vs active build | Builds page shows both; banner explains new builds |
