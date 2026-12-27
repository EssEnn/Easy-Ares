# Ares updates: Easy-Ares owns Ares

> Started 2026-12-15 (EssEnn/Easy-Ares#5): Easy-Ares runs only the Ares it
> got itself. Since 2026-12-21 (branch `simple-mode`, [simple-mode.md](simple-mode.md)
> §7) that is the official Ares releases; building from source was removed.

## What the owner asked for

Easy-Ares handles all of Ares. Ares is not an installation of its own that
Easy-Ares points at: the program lives with Easy-Ares, and Easy-Ares
installs it when the user asks. Easy-Ares does not touch any other Ares
installation.

| Decision | Value |
|---|---|
| Where Ares comes from | Only the official releases on GitHub, downloaded by Easy-Ares (owner, 2026-12-21: releases only; building from source is removed) |
| The program path (`ares.binary`) | **Removed.** No fallback, no import at first start, no watching for rebuilds |
| Another Ares on the machine (`PATH`, `~/ares/target/release`, `/usr/local/bin` …) | Never run, read or watched |
| When Ares is updated | Only when the user asks: *Check for updates* lists the releases, *Install* / *Update* downloads one |
| A new release | Stored in the build store; the first becomes the one Ares runs, later ones wait for a switch ([ares-builds.md](ares-builds.md) §3, unchanged). *Update* downloads and then asks to switch |

## How it works

```text
Settings → Ares (or the Setup page, or the setup wizard's first step)
   ├─ Check for updates ── GET {api}/repos/{repository}/releases
   └─ Install / Update ─── the asset for this OS, architecture and GPU backend
                            ├─ SHA-256 checked (GitHub's digest, or SHA256SUMS)
                            ├─ unpacked into <data>/releases/<tag>/
                            └─ Builds::import ── <data>/builds/<id>/ares
Supervisor ── Builds::run_binary ── the stored copy, hash checked
```

Everything Easy-Ares needs for Ares is under its data folder
(`~/.local/share/easy-ares`, or `--home`):

| Path | What |
|---|---|
| `releases/<tag>/` | An unpacked release without its program: its licences, and the draft vocabularies in `docs/user/draft-vocab` |
| `releases/download/` | A download under way; emptied when a download starts, and its file removed when it fails or is stopped |
| `builds/<id>/ares` | Stored builds, read-only copies; Ares runs only from these |
| `builds/index.json` | The build Ares runs, the one before, each configuration's last good build |

- **Nothing installed** (a new install): Ares cannot start. Apply, start
  and a test run say `Ares is not installed yet: install it in
  Settings → Ares`. The dashboard's setup banner links to the Setup page;
  `easy-ares doctor` and `GET /doctor` report the same.
- **Builds stored before releases** (built from source) stay and keep
  working; the old `[ares.source]` table is ignored when read and dropped at
  the next save. At start, Easy-Ares cleans up the old checkout
  (`<data>/source/ares`), and only when its own record of it,
  `<state>/source.json`, is there too: with `--home`, `<data>/source` may
  be a folder of the user's. Its build output (`target/`, often gigabytes)
  is removed, as the builds are copies in the build store, and the whole
  checkout with its record once no stored build came from it. While one
  does, its sources stay for that build's draft vocabulary.
- **A newer stored release** (installed, not switched to): `GET
  /ares/builds` gives it as `newer`; the dashboard shows a banner, and the
  Ares card in Settings a *Switch to* button.
- **The draft vocabulary** (`docs/user/draft-vocab`, for recommendations) is
  looked for in the release the active build came from.

### Picking the file

The newest release (drafts left out, pre-releases unless asked) or the one
asked for. Its file must name this OS (`linux`) and architecture (`x86_64`,
`amd64` …; `aarch64`, `arm64`); when several do, the one naming this GPU
backend (`cuda` when an NVIDIA GPU answers or Settings asks for CUDA, else
`vulkan`), else one naming no backend. Checksum and signature files are left
out. No match, or no checksum, refuses before anything is downloaded.
`.tar.gz` archives and bare programs are read, a `.tar.gz` taken before a
bare program; other archives and packages (`.zip`, `.tar.xz`, `.deb`,
`.rpm`, `.AppImage` …) are never picked. The program is the file named
`ares` nearest the top of the archive.

A server that stops sending fails the request after a minute, and Stop ends
a check or download at any step that waits on the network.

Ares has published no release yet. Its release workflow (`release.yml` and
`docs/dev/releases.md` at Ares `e5c733a`) says what one will hold, and the
tests use the same names and layout:

| | |
|---|---|
| Tag | `v<version>`, such as `v0.1.0` |
| Files | `ares-linux-x86_64.tar.gz` (CUDA and Vulkan in one program; no other system or architecture) and `SHA256SUMS` |
| Archive | the folder `ares-linux-x86_64/` with `ares`, `LICENSE` and `THIRD-PARTY-NOTICES` |

The archive has no draft vocabularies. When a release brings none, the
installer takes them from the source at the release's tag
(`GET {api}/repos/{repository}/contents/docs/user/draft-vocab?ref=<tag>`)
into `releases/<tag>/docs/user/draft-vocab`. If that fails, Ares is installed
without them, the job's log says so, and recommendations leave
`draft-vocab` out.

### Settings

```toml
[ares.releases]
repository = "prometheion/ares"
prereleases = false
api_url = "https://api.github.com"   # only in this file
```

`PUT /ares/releases/settings` changes the repository and pre-releases;
`PUT /settings` keeps all three; MCP `update_settings` refuses any change
under `ares.releases` (it decides what program is run, like `ares.env`).

### HTTPS

reqwest uses rustls with the `ring` provider (`rustls-no-provider` plus
`rustls` with `ring`): the default provider, aws-lc-rs, needs cmake to
build. `util::install_tls_provider` installs it once; everything that builds
an HTTP client calls it first, the e2e tests through `http_client()`.

### What was removed

| Removed | Was |
|---|---|
| `src/source.rs`, `[ares.source]`, `/ares/source/*` | Building Ares from a branch with the user's `git` and `cargo` (the `experimental` channel) |
| `ares.binary` | The Ares program to run, default `ares` on `PATH` |
| `GET /ares/detect`, `POST /ares/validate` | Looking for Ares on `PATH` and in build folders |
| The `source` build id | The program at the path as a build |

## Next

1. **Install the first real release**: the file names and layout above are
   read from Ares' workflow, not from a published release.
2. **An update notice.** An opt-in check at start (or daily), shown like the
   newer-build banner. Still never downloads on its own.
3. **MCP tools** for releases (check, install, status), with the repository
   still dashboard-only.
4. **Clean up old releases**: delete `releases/<tag>/` when its build is
   pruned from the build store.
