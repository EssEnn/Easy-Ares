# Ares builds, capabilities and compatibility

Ares changes quickly: options are added, renamed, removed, or change their
default. Easy-Ares therefore keeps every Ares it installed, reads from each
which options it takes, and remembers which configurations ran on it.

| Part | Code |
|---|---|
| Identity and the options a build takes | `src/capabilities.rs` |
| The build store, switching, retention | `src/builds.rs` |
| A configuration's status on a build, migrations | `src/compat.rs` |
| The known option changes | `options::OPTION_CHANGES` |

How a build gets into the store is in [updates.md](updates.md); the routes
are in [admin-api.md](admin-api.md#ares-builds) and the page is described in
the [dashboard guide](dashboard.md#ares-builds).

## Locked decisions (owner)

| Question | Decision |
|---|---|
| When is a build **proven**? | When a configuration has loaded on it and Ares has not crashed while using it: after 5 minutes with a model loaded, or at a requested stop or restart after a load. Swapping or unloading a model, or stopping Ares, is not a crash. A later crash is counted and shown on the build. |
| Is a new build used automatically? | No. Easy-Ares reports it; the user switches. |
| What if the new build fails to start? | **Nothing is rolled back.** The build stays selected, the error and the log tail are shown, and the previous build is one click away. A switch still refuses, before Ares stops, a build that lacks an option the configurations or server settings use. |
| Which builds are kept? | The newest 5, the active build, every build a configuration is set to run on, and each configuration's last good build. Each can be labelled, disabled (kept, not offered), enabled again or deleted. |
| Can a configuration have its own build? | Yes. A new one stays on the build it was made on unless it is set to follow Settings. |
| Are options migrated automatically? | No. Changes are proposed line by line, applied only when the user confirms, and can be undone. |

Non-goals: linking Ares crates, running two builds at once, and guessing
from the help that an option changed its meaning.

## Identity

A build is identified by the SHA-256 of its program; its id is the first 12
hex digits. The commit alone is not enough, since two builds of one commit
can differ. `ares --version` gives the name shown:

| Ares says | Shown as |
|---|---|
| `ares v0.1.1 (cda5925c, 2026-12-31)` | Ares v0.1.1 (a release) |
| `ares 627bb15 (2026-12-29)` | Ares 627bb15 (any other commit) |
| `ares 0.0.1 (0a8ffef, 2026-11-28)` | Ares 0a8ffef (before releases) |

Version, commit and date are all optional, and the raw line is kept. Every
probe has its input closed and is killed after 8 seconds.

An Ares program is complete in one file: CUDA and Vulkan are reached through
the driver at run time. If Ares ever ships files it needs beside the
program, the store has to copy those too.

## Capabilities

`ares --help-json` gives every option with its flag, short and off forms,
kind, choices, default, scope and group. Builds from before 2026-12-14
refuse it, and their `ares --help` text is parsed instead. The parser is
tolerant: what it cannot read becomes a `parse_warning`, never an error. The
record is kept as `state/capabilities/<id>.json` beside the raw help, and is
read again from the build when `PARSER_VERSION` changes.

The option catalog (`src/options.rs`) says how an option is labelled,
explained and edited; the build says whether it exists and what its default
is:

| Catalog | Build | Result |
|---|---|---|
| has it | has it | shown, with the build's default |
| has it | lacks it | hidden; a configuration that uses it shows it as not in this build |
| lacks it | has it | shown under **Other Ares options** with the build's help text |

Saving, applying and starting refuse an option or server flag the build
lacks, naming it, before Ares is stopped. A build with `--check-preset`
also checks the whole preset first
([ares-compatibility.md](ares-compatibility.md#the-preset-check)).

## The build store

```text
~/.local/share/easy-ares/builds/        (<home>/builds with --home)
  index.json          the active and previous build, and per configuration
                      its last good build, where it loaded and where it failed
  <id>/ares           the program, read-only
  <id>/build.json     identity, label, first and last use, crashes
```

Ares always runs from a stored copy, whose hash is checked before each
start. The store holds only what Easy-Ares installed itself.

**Switching** (`POST /ares/builds/{id}/activate`) moves the configurations
that follow Settings. When the target cannot run some of them, the switch is
refused and names them; with `keep` they stay on the build they run on now,
as a revision each, and the rest move. Undoing an apply also goes back to
the build that ran it, while that build is kept and enabled.

## A build per configuration

`ares_build` on a configuration is a kept build, or empty to follow
Settings. One Ares process runs one build:

- It is the active configuration's build. With none active, it is the
  Settings build when a configuration follows it, else the first
  configuration's.
- The preset holds only the configurations on that build
  (`FileData::for_build`). The others are `needs_restart` in `/v1/models`.
- Activating a configuration on another build restarts Ares there, through
  the apply flow with its rollback. Loading it before that is refused (409).
- An apply checks each configuration against its own build, and the server
  flags against the build Ares starts from.

## Compatibility

| Status | Meaning |
|---|---|
| `verified` | It has loaded on this build |
| `compatible` | The build takes every option it uses; not loaded there yet |
| `needs-migration` | It uses an option the build lacks, and the change is known |
| `incompatible` | It uses an option the build lacks, with no known change |
| `failed` | It failed to load there, and has not loaded since |

A **migration** drops or renames an option (`POST /configs/{id}/migrate`),
only the lines the user accepts, as a revision. It changes sampling or chat
options only by a rename. Help texts cannot tell a rename from a removal
and an addition, so each change is recorded by hand in
`options::OPTION_CHANGES`, with the first commit that has it.
