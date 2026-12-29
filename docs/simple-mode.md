# Dashboard modes and the wizard

The dashboard is **simple by default**: what Easy-Ares can set by itself is
hidden. People who want to tune by hand turn on Advanced, or use the command
line and MCP.

## Locked decisions (owner, 2026-12-21)

Do not change these without the owner.

| Decision | Value |
|---|---|
| Dashboard modes | **Auto** (the default), **Basic**, **Advanced**, chosen in Settings |
| What a mode changes | The dashboard only. The admin API, MCP and CLI keep every feature; nothing is removed from the backend for the modes |
| Advanced | Everything |
| Basic, by hand | Context length and parallel requests; thinking and the sampling templates; the Images and Speculative decoding switches; context precision (K/V format) and the default reply limit |
| Auto, by hand | Configurations are made and changed through the wizard; its **Custom** choice asks for context length, parallel requests and context precision, nothing else per option (owner, 2026-12-24) |
| Wizards | The first-run setup wizard stays, and every new configuration is made through a wizard, in every mode |
| Tests | The Tests page is shown only in Advanced |
| Setup | One button does everything; the settings are optional. The auto-tuner is removed (owner, 2026-12-25) |
| Ares | **Releases only** ([updates.md](updates.md)) |

The earlier locked decisions still hold: [recommendations.md](recommendations.md)
(recommendations never change sampling, chat or the K/V format) and [ares-builds.md](ares-builds.md) (a failed
build switch is not rolled back).

## The mode setting

- `[ui] mode = "auto" | "basic" | "advanced"`, default `"auto"`, in
  `UiSettings` (`src/store.rs`). It is a server setting so every browser
  sees the same dashboard. Saving it is metadata only: Ares is not
  restarted.
- Settings shows it first, as a three-way switch with one line on what each
  mode shows. It saves at once.
- The page reads it as `state.mode`; `body` carries `mode-auto`,
  `mode-basic` or `mode-advanced`; elements marked `basic-up` show in Basic
  and Advanced, `adv-only` only in Advanced.

## What each mode shows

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

## The configuration wizard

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

## The option catalog

Basic settings are the options marked `basic!` in `src/options.rs`:
`model`, `context`, `parallel`, `kv`, `reasoning`, `max-tokens`. The sampling templates and the Images and
Speculative decoding switches are Basic too; the Prompt cache switch is
Advanced. The catalog test pins this set.
