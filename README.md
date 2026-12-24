<p align="center"><img src="web/logo.png" alt="Easy-Ares logo" width="160"></p>

# Easy-Ares

Easy-Ares runs the [Ares](https://github.com/prometheion/ares) inference
server for you. You pick a model and its settings in a web dashboard;
Easy-Ares starts Ares with them, checks that it came up, and serves the
models to any OpenAI or Anthropic client on one address.

> **Status: pre-release.** Easy-Ares installs Ares from its official
> releases; the two projects are developed against each other, so expect
> changes.

![Easy-Ares Overview: what Ares is serving, speed, and GPU and RAM use](docs/assets/dashboard.jpg)

## Get started

### 1. What you need

- Linux.
- An NVIDIA RTX 30 or RTX 40 card. Other GPUs only run some models through
  Vulkan; see Ares' own docs.
- Rust 1.95 or newer: <https://rustup.rs>.
- An NVIDIA driver for CUDA 13, or Vulkan. Easy-Ares downloads Ares itself;
  no toolchain is needed for it.
- For the desktop app only: WebKitGTK 4.1 (`webkit2gtk-4.1`; most desktops
  have it). The server needs nothing graphical.
- A model as a GGUF file, such as `Qwen3.8-27B-UD-Q4_K_S.gguf`.

### 2. Start Easy-Ares: desktop app or server

Easy-Ares comes two ways. Both are the same program with the same
dashboard, API and features; the desktop app adds a window and a tray icon.

| | Desktop app | Server |
|---|---|---|
| For | a Linux desktop | a machine without a desktop: a headless box, a server, SSH only |
| The dashboard | in its own window | in a browser |
| Runs | while you are logged in; closing the window keeps it behind the tray icon | in a terminal, or in the background as a systemd service |
| Needs | WebKitGTK 4.1 | nothing graphical |

#### Desktop app

The desktop app is an AppImage: make it executable and open it.

```sh
chmod +x Easy-Ares-*.AppImage
./Easy-Ares-*.AppImage
```

Or build it from source:

```sh
git clone https://github.com/EssEnn/Easy-Ares
cd Easy-Ares
cargo build --release --features desktop
./target/release/easy-ares
```

Easy-Ares opens in its own window. Closing the window keeps Ares serving
behind the tray icon; **Quit** in the tray menu stops it. On this machine the
dashboard needs no password.

#### Server

Build it without the desktop feature, which leaves out the window and its
libraries:

```sh
git clone https://github.com/EssEnn/Easy-Ares
cd Easy-Ares
cargo build --release
./target/release/easy-ares serve
```

Open <http://127.0.0.1:8080> in a browser on the same machine; it needs no
password there. `Ctrl+C` stops Easy-Ares and Ares. To keep it running in the
background and start it at boot, make it a systemd service (see
[Day to day](#day-to-day)).

On a machine you reach over SSH, either forward the port and use the
dashboard as if it were local:

```sh
ssh -L 8080:127.0.0.1:8080 you@the-server     # then open http://127.0.0.1:8080 on your own machine
```

or open it to the network: see **Use it from another machine** under
[Day to day](#day-to-day). Every step below works the same in both.

### 3. The setup wizard

The first time you open the dashboard, with no configuration yet, it opens
the **setup wizard**; it is also on the **Setup** page. It takes you from
nothing to a running model in four steps:

1. **Ares.** **Download Ares** installs the official Ares release made for
   this machine, with a progress bar. You can go on to the next steps while
   it downloads.
2. **Models.** Name the folders that hold your GGUF files (**Browse…**
   helps), and **Scan the folders**. Each model is marked **compatible** or
   with the architecture Ares does not run. Choose the one to set up.
3. **Set up.** Pick how you will use it: **Quick chat** (128K context, one
   request at a time), **Agentic** (256K, two at a time) or **Power user**
   (up to 1M, four at a time), each marked whether it fits this machine
   and with the VRAM and RAM it takes. Or choose **Custom** and set the
   context length, the parallel requests and the context precision (the
   quantization of the K/V cache) yourself, with the memory they take shown
   as you change them. In Basic and Advanced mode the reply limit, thinking
   and the tuning goal can be changed too.
4. **Tune and start.** **Auto-tune and set up** saves the configuration,
   loads it on Ares up to eight times with settings near yours (about a
   minute each, usually a few minutes in all), times the replies, keeps the best as your configuration (a favorite) and starts
   Ares with it. **Set up without tuning** skips the loads. The wizard ends
   with the API address and a `curl` line to try.

**Skip setup** leaves the wizard for the dashboard; the steps below do the
same by hand.

### 4. Install Ares

On the **Setup** page (or Settings → **Ares**) press **Install Ares**.
Easy-Ares downloads the official release made for this machine, checks it
and keeps the program. Later, **Check for updates** shows a newer release
and **Update** installs it and asks before Ares restarts on it. See
[docs/updates.md](docs/updates.md).

Easy-Ares runs only the Ares it installed itself and keeps it in its own
data folder; it never runs or changes an Ares installed elsewhere on the
machine.

### Dashboard modes

**Settings → Dashboard mode** sets how much the dashboard shows: **Auto**
(the default) sets everything for this machine and makes and changes
configurations with the wizard; **Basic** also lets you set the context,
parallel requests, thinking, sampling, images, drafting, context precision
and reply limit; **Advanced** shows every Ares option, Ares builds, test
loads and the Tests page. The command line and MCP can change everything in
any mode. See [docs/dashboard.md](docs/dashboard.md#dashboard-modes).

### 5. Tell it where your models are

In the dashboard, open **Settings**:

1. **Ares**: built in step 4, nothing to set.
2. **Model discovery**: add the folders that hold your GGUF files.
3. **Memory limits** (optional): left empty, Ares may use 92% of each GPU's
   memory; set a lower **VRAM limit** to keep more for your desktop or other
   programs.
4. Press **Save settings**.

### 6. Make your first configuration

A configuration is one model with its settings, under a name clients use.

1. Open **Configurations** and press **New configuration**. The wizard asks
   which model and how you will use it, picks settings for this machine
   (sampling from the model's recommended settings), tunes them if you like
   and starts Ares with it. It is a favorite, so clients see it.
2. To change it later: in Auto, **Change settings** on its card runs the
   wizard again; in Basic and Advanced, edit it, check that the **Memory
   fit** panel says **Fits**, and press **Save & apply** (Basic) or **Apply
   & restart** (Advanced). If Ares fails to start, Easy-Ares puts the
   previous setup back and shows why.

![Configuration editor with the live memory fit](docs/assets/configurations.jpg)

### 7. Use it

Clients talk to Easy-Ares, not to Ares. Use the configuration's id (or one
of its aliases) as the model name.

```sh
curl http://127.0.0.1:8080/v1/models

curl http://127.0.0.1:8080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model": "qwen27", "messages": [{"role": "user", "content": "Hello"}]}'
```

- **OpenAI clients** (Open WebUI, editors, SDKs): base URL
  `http://127.0.0.1:8080/v1`, any API key unless you set one in
  **Settings → Easy-Ares address and access**.
- **Claude Code and other Anthropic clients:**

  ```sh
  export ANTHROPIC_BASE_URL=http://127.0.0.1:8080 ANTHROPIC_API_KEY=unused
  claude --model qwen27
  ```

If you have several configurations, name the one you want in the request;
Ares loads it when needed.

### 8. Optional: find the best settings

In Advanced mode, on a configuration, under **Test loads and auto-tune**, press **Find the best
settings** (or run `easy-ares tune <configuration> --goal speed` in a terminal). Easy-Ares tries settings on the real Ares, measures memory and
speed, and offers the best as a new configuration. Your configuration is not
changed. Ares is put back afterwards.

To tune a configuration again later (after an Ares or driver update, say),
press **Auto-tune again** at the top of it. When the run finds better
settings you choose: **Use these settings** updates the configuration (Undo
puts it back), or **Keep as a new configuration**.

### 9. Optional: measure and compare

In Advanced mode, open **Tests**, tick the configurations to compare and the tests you need
(speed at prompt sizes from 1K to 1M tokens, several requests at once,
recall of a fact hidden at 0 to 100 % of a long prompt, and answers to fixed
questions, plus an opt-in coding challenge: a Rube Goldberg machine as one
HTML file, which you play and score), and press **Start test run**. Every run is kept, with each
configuration as it was, its Ares build and the machine, so you can compare
runs side by side later. Ares stops serving while a run goes and is put
back afterwards. See [docs/tests.md](docs/tests.md).

### 10. Optional: let an AI agent manage it

`easy-ares mcp` is an MCP server, so an agent can check status, edit
configurations and apply them. For Claude Code:

```sh
claude mcp add easy-ares -- /path/to/Easy-Ares/target/release/easy-ares mcp
```

Other clients and the list of tools: [docs/mcp.md](docs/mcp.md).

## Day to day

- **Keep it running in the background** (the server, or the desktop app's
  Easy-Ares without its window) with a systemd user service, which starts it
  at login and restarts it if it fails:

  ```sh
  mkdir -p ~/.config/systemd/user
  ./target/release/easy-ares systemd-unit > ~/.config/systemd/user/easy-ares.service
  systemctl --user daemon-reload
  systemctl --user enable --now easy-ares
  ```

  `systemctl --user status easy-ares` shows it, `journalctl --user -u
  easy-ares` its log, and `systemctl --user restart easy-ares` restarts it
  after a rebuild. To start it at boot without logging in, run `loginctl
  enable-linger` once. Stopping Easy-Ares stops Ares too.
- **Watch it:** the **Overview** page shows speed, GPU and RAM; **Logs**
  shows Ares' output.
- **Change a configuration:** **Change settings** (Auto), or edit it and
  press **Save & apply** (Basic) or **Apply & restart** (Advanced). Renaming
  and **Favorite** apply without a restart.
- **Undo:** undo and redo while editing, the last 20 saved versions of each
  configuration, a 30-day trash, and undo of the last 5 applies.
- **Update Ares:** **Check for updates** and **Update** as in step 4. Nothing changes until
  you choose: **Settings → Ares** shows the new release with **Switch to
  it**, and keeps the old one to switch back to. A configuration can also be
  kept on a build of its own (its **Ares build** field).
- **Something is wrong:** run `./target/release/easy-ares doctor`; it checks
  the stored Ares build, the GPU, the model folders and every configuration.
- **Use it from another machine:** set the public address under **Settings →
  Easy-Ares address and access** and set an API key. The dashboard then asks
  for the admin token, which `easy-ares token` prints. Do not put it on the
  internet without both.

The [dashboard guide](docs/dashboard.md) explains every page and button.

## What it does

- **Runs Ares for you**: starts, health-checks, restarts and stops it, keeps
  its logs, and rolls back a change that makes it fail.
- **Named configurations**: every model setting Ares has lives on a
  configuration; there are no hidden global defaults.
- **One address for clients**: OpenAI chat, completions and Responses, and
  Anthropic Messages, streamed. `/v1/models` lists the favorites.
- **Memory fit**: the VRAM and RAM a configuration needs and the longest
  context that fits, corrected by what Ares measured
  ([docs/memory.md](docs/memory.md)).
- **Recommended settings** for your GPU, RAM, drive and Ares build. Sampling
  and chat settings are never changed for you.
- **Auto-tune** on the real Ares: longest context, whether the drafter pays,
  cold and warm speed, several requests at once, ranked for your goal; from
  the dashboard, the MCP server or `easy-ares tune`.
- **Recent requests** on the Overview: prompt tokens and cache use, time to
  the first token, writing speed, and refusals with Ares' reason.
- **Sampling templates**: the settings a model's makers recommend per mode.
- **Ares updates and builds**: Easy-Ares installs Ares from its official
  releases, only when you ask, checks each download's SHA-256, and never
  touches another Ares on the machine. A new release changes nothing until
  you switch; the options each build accepts are read from it,
  each configuration shows whether a build can run it, renamed or removed
  options are migrated on your say-so, and a configuration can stay on a
  build of its own.
- **Idle unload**: a model unloads after 10 minutes without a request (set
  per configuration, or Never), freeing VRAM and RAM.
- **Admin API, live events and MCP**: the dashboard uses the same API as
  scripts and agents ([docs/admin-api.md](docs/admin-api.md)).
- **Safe by default**: listens on `127.0.0.1` only; another machine always
  needs the admin token; prompts are not logged.

## Where your data is

```text
~/.config/easy-ares/easy-ares.toml   settings and configurations
~/.config/easy-ares/state/           the Ares preset, history, trash, measurements, tuning reports, test runs
~/.config/easy-ares/logs/            logs
~/.local/share/easy-ares/builds/     the kept Ares builds
~/.local/share/easy-ares/releases/   the unpacked Ares releases (their files besides the program)
```

`--home <dir>` or `EASY_ARES_HOME` uses another folder. The settings file is
described in [docs/configuration.md](docs/configuration.md).

## Commands

```sh
easy-ares                 # the desktop app in a desktop session; else the same as serve
easy-ares desktop         # the dashboard in a window, Ares behind a tray icon
easy-ares serve           # the dashboard and the API, headless
easy-ares doctor          # check the Ares build, GPU, model folders and configurations
easy-ares token           # print the admin token
easy-ares mcp             # MCP server on stdio for AI agents
easy-ares model-info F    # what is inside a GGUF file
easy-ares systemd-unit    # print a systemd user unit that runs this Easy-Ares
easy-ares tune ID         # find the best settings for a configuration (stops Ares while it runs)
```

## More documentation

[docs/README.md](docs/README.md) lists every document: the dashboard guide,
settings, API, MCP, memory, the measurements, and the design documents.

To work on Easy-Ares, read [docs/development.md](docs/development.md) and
[AGENTS.md](AGENTS.md); to take the project over, start with
[docs/handoff.md](docs/handoff.md). What is planned next is in
[docs/roadmap.md](docs/roadmap.md).

## License

Apache-2.0. Ares is also Apache-2.0; see `LICENSE`.
