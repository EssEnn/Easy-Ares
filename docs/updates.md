# Ares updates: Easy-Ares owns Ares

Easy-Ares installs Ares itself, from the official releases on GitHub, and
runs nothing else. Its own updates are in [self-update.md](self-update.md).

## Locked decisions (owner)

| Decision | Value |
|---|---|
| Where Ares comes from | Only the releases on GitHub, downloaded by Easy-Ares. Nothing is built from source |
| Another Ares on the machine (`PATH`, a checkout) | Never run, read, watched or changed. There is no setting for a program path |
| When Ares is updated | Only when the user asks. *Check for updates* lists the releases, *Install* or *Update* downloads one |
| A new release | Goes to the build store. The first becomes the one Ares runs; later ones wait for a switch ([ares-builds.md](ares-builds.md#locked-decisions-owner)). *Update* downloads and then asks to switch |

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
- **Builds from before releases** (Easy-Ares once built Ares from source)
  stay and keep working. At start the old checkout under `<data>/source/ares`
  is cleaned up, only when Easy-Ares' own record of it (`<state>/source.json`)
  is there: its build output first, and all of it once no stored build came
  from it.
- **A newer stored release** (installed, not switched to): `GET
  /ares/builds` gives it as `newer`; the dashboard shows a banner, and the
  Ares card in Settings a *Switch to* button.
- **The draft vocabulary** (`docs/user/draft-vocab`, for recommendations) is
  looked for in the release the active build came from.

### Picking the file

The newest release (drafts left out, pre-releases unless asked) or the one
asked for. Its file must name this OS (`linux`) and architecture (`x86_64`,
`amd64` …; `aarch64`, `arm64`); when several do, the one naming this GPU
backend (the one Settings asks for, else `cuda` when an NVIDIA GPU answers,
else `vulkan`), else one naming no backend. Checksum and signature files are left
out. No match, or no checksum, refuses before anything is downloaded.
`.tar.gz` archives and bare programs are read, a `.tar.gz` taken before a
bare program; other archives and packages (`.zip`, `.tar.xz`, `.deb`,
`.rpm`, `.AppImage` …) are never picked. The program is the file named
`ares` nearest the top of the archive.

A server that stops sending fails the request after a minute, and Stop ends
a check or download at any step that waits on the network.

What Ares' release workflow publishes (its `docs/dev/releases.md`), and what
the tests use:

| | |
|---|---|
| Tag | `v<version>`, such as `v0.1.0` |
| Files | `ares-linux-x86_64.tar.gz` (CUDA and Vulkan in one program, glibc 2.28 or newer; no other system or architecture) and `SHA256SUMS` |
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

## Next

1. **An update notice.** An opt-in check at start or daily, shown like the
   newer-build banner. It would still never download on its own.
2. **MCP tools** for releases (check, install, status), with the repository
   still dashboard-only.
3. **Clean up old releases**: delete `releases/<tag>/` when its build leaves
   the build store.
