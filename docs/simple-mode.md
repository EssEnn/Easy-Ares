# Simple Easy-Ares: dashboard modes and Ares from releases

> **Status: built** on the branch `simple-mode`. Section 8 lists the phases
> and what is still open (the first real Ares release, screenshots).

## 1. Why

Ares is about to publish its first official release. Easy-Ares grew with
Ares: every option, build, compatibility check, tuning table and test run
is on screen. That suits the people who built it, not someone who wants a
model served. The overhaul makes the dashboard **simple by default**:
everything Easy-Ares can set by itself is hidden, and people who want to
tune by hand turn on Advanced, or use the CLI and MCP.

## 2. Locked decisions (owner, 2026-12-21)

Do not change these without the owner.

| Decision | Value |
|---|---|
| Dashboard modes | **Auto** (the default), **Basic**, **Advanced**, chosen in Settings |
| What a mode changes | The dashboard only. The admin API, MCP and CLI keep every feature; nothing is removed from the backend for the modes |
| Advanced | Today's full dashboard |
| Basic, by hand | Context length and parallel requests; thinking and the sampling templates; the Images and Speculative decoding switches; context precision (K/V format) and the default reply limit |
| Auto, by hand | Configurations are made and changed through the wizard; its **Custom** choice asks for context length, parallel requests and context precision, nothing else per option (owner, 2026-12-24) |
| Wizards | The first-run setup wizard stays, and every new configuration is made through a wizard, in every mode |
| Tests | The Tests page is shown only in Advanced |
| Setup | One button does everything; the settings are optional. The auto-tuner is removed (owner, 2026-12-25) |
| Ares | **Releases only.** Easy-Ares downloads the official release for this machine; building Ares from source (git and cargo) is removed |

The earlier locked decisions still hold: [recommendations.md](recommendations.md) §1
(recommendations never change sampling, chat or the K/V format) and [ares-builds.md](ares-builds.md) §3 (a failed
build switch is not rolled back).

## 3. The mode setting

- `[ui] mode = "auto" | "basic" | "advanced"`, default `"auto"`, in
  `UiSettings` (`src/store.rs`). It is a server setting so every browser
  sees the same dashboard. Saving it is metadata only: Ares is not
  restarted.
- Settings shows it first, as a three-way switch with one line on what each
  mode shows. It saves at once.
- It replaces the browser preference `easy-ares-show-advanced` and the
  Everyday / Everyday + advanced switch on the Configurations page:
  Basic shows the Basic settings, Advanced shows all of them.
- The page reads it as `state.mode`; `body` carries `mode-auto`,
  `mode-basic` or `mode-advanced`; elements marked `basic-up` show in Basic
  and Advanced, `adv-only` only in Advanced.

## 4. What each mode shows

`✓` shown, `–` hidden. Hidden is hidden from view, not disabled.

### Navigation

| Page | Auto | Basic | Advanced |
|---|---|---|---|
| Overview | ✓ | ✓ | ✓ |
| Configurations | ✓ | ✓ | ✓ |
| Tests | – (the address goes to the Overview) | – | ✓ |
| Settings | ✓ | ✓ | ✓ |
| Logs | ✓ | ✓ | ✓ |

### Overview

| Element | Auto | Basic | Advanced |
|---|---|---|---|
| Now serving, its buttons, Switch configuration | ✓ | ✓ | ✓ |
| Tiles: Generating, Reading prompts, First token / Reuse, Context in use / Requests | ✓ | ✓ | ✓ |
| Tokens per second chart | ✓ | ✓ | ✓ |
| This computer (GPU memory by owner, load, temperature) | ✓ | ✓ | ✓ |
| GPU busy and VRAM chart, PCIe and SSD chart | – | – | ✓ |
| Last 10 requests, Recent requests | – | ✓ | ✓ |
| Test run banner | ✓ | ✓ | ✓ |

### Configurations

| Element | Auto | Basic | Advanced |
|---|---|---|---|
| **New configuration** → the configuration wizard | ✓ | ✓ | ✓ |
| A card per configuration: name, model, size, context and parallel, fits, active, favorite, applied | ✓ | – | – |
| Card buttons: Use now (starts it on the wizard's last page, installing Ares when it is missing), ☆ Favorite, Change settings (the wizard again), Delete (it restarts Ares without an applied configuration) | ✓ | – | – |
| Model and Configuration menus, the editor | – | ✓ | ✓ |
| Editor head: Duplicate, Delete, Favorite, Activate | – | ✓ | ✓ |
| **Save & apply** (one button: saves and restarts Ares) | – | ✓ | – |
| **Save draft** and **Apply & restart** apart | – | – | ✓ |
| The "not applied" badge and banner (only when changes came from elsewhere, such as MCP, in Auto and Basic) | ✓ | ✓ | ✓ |
| Undo / Redo of the draft | – | ✓ | ✓ |
| Identity: Model file, Display name, Favorite | – | ✓ | ✓ |
| Switches: Images, Speculative decoding | – | ✓ | ✓ |
| Prompt cache switch | – | – | ✓ |
| Context length, Parallel requests, Context precision, Default reply limit | – | ✓ | ✓ |
| Thinking, sampling templates | – | ✓ | ✓ |
| Memory fit panel | – | ✓ | ✓ |
| Starting points (Chat / Coding / Long documents) | – | ✓ | ✓ |
| Every other option, config id, aliases, load on startup, idle unload, exclusive VRAM, Ares build, Compatibility | – | – | ✓ |
| Filter settings, This machine, Recommended settings, Reset runtime to recommended, the recommended / changed markers | – | – | ✓ |
| Shared server settings, What Ares receives, History, Trash, Earlier applies | – | – | ✓ |
| Files moved banner | ✓ | ✓ | ✓ |

### Settings

| Card / field | Auto | Basic | Advanced |
|---|---|---|---|
| **Dashboard mode** | ✓ | ✓ | ✓ |
| Ares: the release Ares runs, **Check for updates**, **Update** (download and switch) | ✓ | ✓ | ✓ |
| Model discovery: Model folders with Browse | ✓ | ✓ | ✓ |
| Model discovery: search depth, symbolic links, split models | – | – | ✓ |
| Access: **Who can connect** (this computer / my network), API key | ✓ | ✓ | ✓ |
| Access: admin access, admin token, folder browser | – | ✓ | ✓ |
| Memory limits: VRAM limit, RAM limit | – | ✓ | ✓ |
| Memory limits: GPU backend | – | – | ✓ |
| Ares process: Start with Easy-Ares, Load the active model | – | ✓ | ✓ |
| Ares process: timeouts, restart after a crash, restart limit | – | – | ✓ |
| Ares builds (kept releases, labels, switch, which build runs which configuration) | – | – | ✓ |
| Release channel (repository, pre-releases) | – | – | ✓ |
| Running Ares: working folder, extra arguments, environment | – | – | ✓ |
| Ares network, Logging | – | – | ✓ |
| Test runs: heat safeguard | – | – | ✓ |
| Appearance: theme | ✓ | ✓ | ✓ |
| Appearance: default theme, density, chart history, motion | – | – | ✓ |

**Who can connect** writes the public address: *This computer* is
`127.0.0.1:<port>`, *My network* is `0.0.0.0:<port>`. A listen address
that is neither shows as *Custom* and is changed in Advanced. From the
network the admin token is always required, as now; the switch says so.

## 5. The configuration wizard

One button, used by the first run, by **New configuration** in every mode
and, for the settings only, by **Change settings** in Auto. What it shows
is in [dashboard.md](dashboard.md#first-run).

- Routes: `/welcome`, `/configs/new` and `/configs/<id>/setup`.
- **Model** (the first page): the models found, each checked with a
  recommendation for Quick chat; the largest file that fits with at least
  32,768 tokens, and reads no experts from the SSD, is chosen. **Set up and start** needs nothing else.
- **Settings** (optional): Quick chat, Agentic and Power user are
  `POST /configs/recommend` with their `parallel` and `longest`, so each
  gives as much of its context as fits and always fits itself. Custom
  (owner, 2026-12-24) asks for the context length, the parallel requests and
  the context precision (K/V format) in every mode; the other settings are
  sized for them. Basic and Advanced show the Basic settings under them;
  Auto shows only the name. In Advanced, **Open in the editor** saves the
  draft and opens it.
- **Start**: installs Ares when it is missing (pressing the button asks for
  it), saves the configuration as a favorite, and applies it with `fit`
  ([recommendations.md](recommendations.md) §5). The page says **ready**
  only when Ares has the model loaded, never when the loading has merely
  started.
- **Change settings** keeps the model, the ID and every option it does not
  show, saves a revision (History in Advanced can restore the one before)
  and applies it the same way.
- An apply carries on if the page is left; opening any wizard page shows it
  until it ends.

## 6. The option catalog

Basic settings are the options marked `basic!` in `src/options.rs`:
`model`, `context`, `parallel`, `kv`, `reasoning`, `max-tokens`. `kv` joins
them in this overhaul. The sampling templates and the Images and
Speculative decoding switches are Basic too; the Prompt cache switch is
Advanced. The catalog test pins this set.

## 7. Ares from releases

### 7.1 What changes

- Easy-Ares gets Ares only from published releases. `src/source.rs`
  (git, cargo, the checkout, branches) is removed with its routes
  (`/ares/source/*`), its settings and its tests.
- `src/releases.rs` lists the releases, downloads the asset for this
  machine, checks it, unpacks it and stores the program with
  `Builds::import`, labelled with the release tag. The build store, its
  switching, retention, compatibility and a build per configuration stay
  as they are.
- The first release stored becomes the one Ares runs; a later one waits
  until the user switches (same rule as builds today). Easy-Ares never
  downloads by itself; it may check for a newer release and say so.

### 7.2 Settings

```toml
[ares.releases]
repository = "prometheion/ares"   # owner/name on GitHub
prereleases = false               # offer pre-releases too
api_url = "https://api.github.com" # only in the file; tests point it at a local server
```

Downloading over HTTPS added three dependencies: reqwest's
`rustls-no-provider` with `rustls` on `ring` (the default provider needs
cmake), and `tar` with `flate2` to unpack. See [updates.md](updates.md).

An old `[ares.source]` table is ignored when the file is read, so existing
settings files still load. Builds already in the build store keep working.
At start, the old checkout's build output is removed, and the whole
checkout once no stored build came from it; only a checkout Easy-Ares
recorded is touched ([updates.md](updates.md)).

### 7.3 Picking the asset

GitHub: `GET {api_url}/repos/{repository}/releases`. For the newest release
(skipping drafts, and pre-releases unless asked), the asset is picked by
its name: it must name this OS (`linux`) and architecture (`x86_64` /
`aarch64`), and the GPU backend this machine has (`cuda`, else `vulkan`,
from `src/hardware.rs`) when the release offers several. No match refuses
before anything is downloaded and lists the assets. The checksum comes from
the asset's `digest` (`sha256:…`) or a `SHA256SUMS` asset; without either
the download is refused. Archives (`.tar.gz`, `.zip`) are unpacked into a
staging folder under the data folder and the `ares` program in them is
stored; a bare program is stored as is.

The names and layout Ares' release workflow gives its files are in
[updates.md](updates.md#picking-the-file); they are to be checked against
its first published release.

### 7.4 Admin API

| Route | Does |
|---|---|
| `GET /ares/releases` | The settings, the release Ares runs, the newest release found and its asset, the job running |
| `PUT /ares/releases/settings` | Repository and pre-releases |
| `POST /ares/releases/check` | Lists the releases newer than the newest stored |
| `POST /ares/releases/download` | Downloads, checks and stores a release (the newest by default); an operation with progress |
| `POST /ares/releases/cancel` | Stops a download |

**Update** in Settings (every mode) is check, download, then switch,
asking before Ares restarts. The first-run wizard's button downloads Ares
when it is missing: no toolchain is needed.

## 8. Phases

| # | Phase | Status |
|---|---|---|
| 1 | This document | Done |
| 2 | The mode setting and the page gating; Tests only in Advanced; the Everyday switch removed | Done |
| 3 | The configuration wizard, reused by the first run | Done |
| 4 | Auto configuration cards; the Basic editor with Save & apply | Done |
| 5 | Overview and Settings per mode | Done |
| 6 | Ares from releases; source builds removed | Done; the file picker still to be checked against the first real release |
| 7 | Documentation and screenshots | Text done; the setup page, Overview and editor retaken 2026-12-25 |

Still open:

- **Check against the first Ares release**: the asset names and the archive
  layout (section 7.3).
- **Retake the remaining screenshots** in `docs/assets/` (Settings, builds and
  the editor's details).

## 9. Testing

- Unit: the mode setting parses, defaults to auto and refuses other values;
  the basic set in the catalog; the release asset picker and checksum
  parsing.
- End to end (`tests/e2e.rs`): the mode is saved and does not restart
  Ares; a fake release server (axum, inside the test) serves a release list
  and an archive holding a copy of `fake-ares`: the asset is picked,
  downloaded, checked, stored and becomes the build Ares runs; a second
  release is stored and waits for a switch; a wrong checksum and a release
  with no asset for this machine are refused before anything is stored.
- By hand: an isolated Easy-Ares with the real Ares, each mode walked in a
  browser.
