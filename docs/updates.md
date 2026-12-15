# Ares updates: Easy-Ares owns Ares

> Started 2026-12-15 on the branch `updates`; merged into `main` the same day
> (EssEnn/Easy-Ares#5). The first step is done; "Next" lists what is left.

## What the owner asked for

Easy-Ares handles all of Ares. Ares is no longer an installation of its own
that Easy-Ares points at: the program lives with Easy-Ares, and Easy-Ares
fetches and builds it when the user asks for an update. Easy-Ares does not
touch any other Ares installation.

| Decision | Value |
|---|---|
| Where Ares comes from | Only from Easy-Ares: a build it made (now) or a release it downloaded (later) |
| The program path (`ares.binary`) | **Removed.** No fallback, no import at first start, no watching for rebuilds, no Detect/Validate |
| Another Ares on the machine (`PATH`, `~/ares/target/release`, `/usr/local/bin` …) | Never run, read or watched |
| When Ares is updated | Only when the user asks: *Check for updates* lists new commits, *Build* builds and stores |
| A new build | Stored in the build store; the first build becomes the one Ares runs, later ones wait for a switch ([ares-builds.md](ares-builds.md) §3, unchanged) |
| Channels | `experimental`: a branch of the repository (`main` by default, any branch allowed). `releases`: published Ares releases, once Ares has them |

## How it works now

```text
Settings → Ares updates (or the Setup page)
  channel = experimental
   ├─ Check for updates ── git fetch <branch> ── new commits listed
   └─ Build ────────────── git checkout <commit>, cargo build --release
                            └─ Builds::import ── <data>/builds/<id>/ares
Supervisor ── Builds::run_binary ── the stored copy, hash checked
```

Everything Easy-Ares needs for Ares is under its data folder
(`~/.local/share/easy-ares`, or `--home`):

| Path | What |
|---|---|
| `source/ares/` | The checkout Easy-Ares builds in; its `target/` keeps the compiler's work |
| `builds/<id>/ares` | Stored builds, read-only copies; Ares runs only from these |
| `builds/index.json` | The build Ares runs, the one before, each configuration's last good build |

- **No build stored** (a new install): Ares cannot start. Apply, start, a
  tuning job and a test run say `no Ares build yet: build Ares in Settings →
  Ares updates`. The dashboard's setup banner links to the Setup page,
  `easy-ares doctor` and `GET /doctor` report the same.
- **Builds stored before this change** stay and keep working: they were
  already copies inside the data folder. The old `ares.binary` key in
  `easy-ares.toml` is ignored when read and dropped at the next save.
- **A newer stored build** (built, not switched to): `GET /ares/builds`
  gives it as `newer`; the dashboard shows a banner and a *Switch to it*
  button, and marks its column in the compatibility table.
- **The draft vocabulary** (`docs/user/draft-vocab`, for recommendations) is
  looked for beside the folder the active build was built in, then in the
  checkout.

### Settings

```toml
[ares.source]
channel = "experimental"   # "releases" is refused until Ares publishes releases
repository = "https://github.com/prometheion/ares"
branch = "main"
cargo_args = []

[ares.source.env]
```

`PUT /ares/source/settings` checks the channel; `PUT /settings` keeps the
source settings; MCP `update_settings` refuses any change under
`ares.source` (it decides what code is built and run, like `ares.env`).

### What was removed

| Removed | Was |
|---|---|
| `ares.binary` | The Ares program to run, default `ares` on `PATH` |
| `GET /ares/detect`, `POST /ares/validate` | Looking for Ares on `PATH` and in build folders; `--version` of a path |
| The `source` build id | `GET /ares/builds` → `source`, switching or checking compatibility with id `source` (the program at the path) |
| The 30-second build watch | A `builds` event `new_build` when the program at the path changed |
| `Builds::clear_active` | Choosing another program in Settings |
| `bootstrap.binary_found`, `status.binary` | Replaced by `bootstrap.build_stored` and `status.build` |

## Next

1. **Releases channel.** When Ares publishes GitHub releases
   (prometheion/ares#314): `channel = "releases"` checks
   `api.github.com/repos/<owner>/ares/releases`, lists the newer ones,
   downloads the asset for this machine (checksum checked) into a staging
   folder under the data folder and stores it with `Builds::import`, labelled
   with the release tag. Same rule as builds: the first becomes active,
   later ones wait for a switch. No toolchain needed, so the Setup page
   offers it first once it exists.
2. **Experimental, more choice.** The Branch field is a menu of the
   repository's live branches (`git ls-remote --heads`, `GET
   /ares/source/branches`). Still to do: a tag or a chosen commit to build.
3. **An update notice.** An opt-in check at start (or daily) for new commits
   or a new release, shown like the newer-build banner. Still never builds
   or downloads on its own.
4. **One button to update.** *Update* = check, build, then offer the switch
   in one step, for users who do not want the separate steps.
5. **MCP tools** for the updates card (check, build, status), with the
   channel and repository still dashboard-only.
6. **Clean up after the source.** A way to delete the checkout's `target/`
   (several GB) from the card when disk is short.
