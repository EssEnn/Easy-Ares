<p align="center"><img src="web/logo.png" alt="Easy-Ares logo" width="160"></p>

# Easy-Ares

Easy-Ares runs the [Ares](https://github.com/prometheion/ares) inference
server for you. You pick a model and its settings in a web dashboard;
Easy-Ares starts Ares with them, checks that it came up, and serves the
models to any OpenAI or Anthropic client on one address.

> **Early days.** Ares and Easy-Ares are young and change together. An
> Easy-Ares version goes with the Ares release of the same number.

![Easy-Ares Overview: what Ares is serving, speed, and GPU and RAM use](docs/assets/dashboard.jpg)

## Get started

### 1. What you need

- Linux on x86_64.
- A GPU [Ares supports](docs/ares-compatibility.md#gpus). NVIDIA RTX 30, 40
  and 50 cards work best, with driver 580 or newer. RTX 20 and GTX 16 cards
  should run too, but Ares has not checked them. AMD cards run through
  Vulkan, or HIP with Ares 0.2; Easy-Ares cannot read their memory yet, so it shows no memory fit
  and suggests no context for them.
- For the mixture-of-experts models (Qwen4 35B A3B, Flash-Next, Mistral 5 Nano): Linux 6.0
  or newer, and RAM for the experts the GPU does not hold.
- For the desktop app only: WebKitGTK 4.1 (`webkit2gtk-4.1`; most desktops
  have it). The server needs nothing graphical.
- A model as a GGUF file: Qwen3.8 27B or Flash-Next, Qwen4 35B A3B or Muse
  Glimmer, such as `Qwen3.8-27B-UD-Q4_K_S.gguf`. Mistral 5 Nano needs Ares
  0.2, which is not released yet.
- To build Easy-Ares from source: a current stable Rust, <https://rustup.rs>.

Easy-Ares downloads Ares itself; you install nothing for it.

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

The desktop app is an AppImage from the
[releases](https://github.com/EssEnn/Easy-Ares/releases): make it executable
and open it. Keep it in a folder of yours, and it can update itself.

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

Take `easy-ares-linux-x86_64.tar.gz` from the
[releases](https://github.com/EssEnn/Easy-Ares/releases), unpack it and run
`./easy-ares serve`. Or build it without the desktop feature, which leaves out
the window and its libraries:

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

### 3. Press Set up and start

The first time, the dashboard opens on **Run a model on this computer**. It
lists the models it found, says which fit this computer and with how much
context, and has picked one. Press **Set up and start**. Easy-Ares then

- installs Ares, if it is missing;
- saves settings made for this computer and this model;
- starts Ares and loads the model, with a shorter context if there turns out
  to be less room than expected.

![The setup page: the models found, which fit, and the one button](docs/assets/setup.jpg)

When the model is loaded, it shows the address and the model name for your
chat app. That is all.

It looks for models in `~/models`, and when there are none, where LM Studio,
Hugging Face, llama.cpp and your browser keep them; open **Model folders** to
choose another place. **Change settings first** asks how you will use the
model: **Quick chat** (up to 128K context, one request at a time),
**Agentic** (up to 256K, two at a time), **Power user** (up to 1M, four at a
time), or **Custom**, with your own context length, parallel requests and
context precision (the quantization of the K/V cache). Each shows the
context that fits and the VRAM and RAM it takes.

### 4. Use it

Clients talk to Easy-Ares, not to Ares. The model name is the one
the setup showed (the configuration's id, or one of its aliases).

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

For another model, press **New configuration** under **Configurations**: the
same button again. With several, name the one you want in the request; Ares
loads it when needed.

### Changing things

**Change settings** on a configuration's card opens the same choices again,
and **Use now** starts that configuration. Everything can be undone.

**Settings → Dashboard mode** sets how much the dashboard shows: **Auto**
(the default) sets everything for this machine and makes and changes
configurations with the wizard; **Basic** also lets you set the context,
parallel requests, thinking, sampling, images, drafting, context precision
and reply limit; **Advanced** shows every Ares option, Ares builds and the
Tests page. The command line and MCP can change everything in
any mode. See [docs/dashboard.md](docs/dashboard.md#dashboard-modes).

![Configuration editor with the live memory fit](docs/assets/configurations.jpg)

### By hand

**Skip setup** leaves the wizard; the same steps are then:

1. **Settings → Ares → Install Ares** downloads the official release made for
   this machine, checks it and keeps the program. Easy-Ares runs only the
   Ares it installed itself; it never runs or changes one installed
   elsewhere. See [docs/updates.md](docs/updates.md).
2. **Settings → Model discovery**: the folders that hold your GGUF files.
   Under **Memory limits** (Basic and Advanced) a lower **VRAM limit** keeps
   more for your desktop; left empty, Ares may use 92% of each GPU's memory.
3. **Configurations → New configuration**, then in Basic or Advanced edit it,
   check that **Memory fit** says **Fits**, and press **Save & apply** (Basic)
   or **Apply & restart** (Advanced). If Ares fails to start, Easy-Ares puts
   the previous setup back and shows why.

### Optional: measure and compare

In Advanced mode, open **Tests**, tick the configurations to compare and the tests you need
(speed at prompt sizes from 1K to 1M tokens, several requests at once,
recall of a fact hidden at 0 to 100 % of a long prompt, and answers to fixed
questions, plus an opt-in coding challenge: a Rube Goldberg machine as one
HTML file, which you play and score), and press **Start test run**. Every run is kept, with each
configuration as it was, its Ares build and the machine, so you can compare
runs side by side later. Ares stops serving while a run goes and is put
back afterwards. See [docs/tests.md](docs/tests.md).

### Optional: let an AI agent manage it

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
- **Update Ares:** **Settings → Ares → Check for updates**, then **Update**. Nothing
  changes until you choose: it shows the new release with **Switch to
  it**, and keeps the old one to switch back to. A configuration can also be
  kept on a build of its own (its **Ares build** field).
- **Update Easy-Ares:** **Settings → Easy-Ares updates → Check for updates**,
  then **Update to …**: it downloads and checks the release, then restarts
  Easy-Ares and Ares. **Automatic updates** does it for you when nothing is
  going on. A build from source is updated by building it again. See
  [docs/self-update.md](docs/self-update.md).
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
- **One-button setup**: finds your models, picks one that fits, installs
  Ares, and is done only when the model is loaded.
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
- **Updates itself** from its own releases, with a button or automatically
  when idle ([docs/self-update.md](docs/self-update.md)).
- **Idle unload**: a model unloads after 10 minutes without a request (set
  per configuration, or Never), freeing VRAM and RAM.
- **Admin API, live events and MCP**: the dashboard uses the same API as
  scripts and agents ([docs/admin-api.md](docs/admin-api.md)).
- **Safe by default**: listens on `127.0.0.1` only; another machine always
  needs the admin token; prompts are not logged.

## Where your data is

```text
~/.config/easy-ares/easy-ares.toml   settings and configurations
~/.config/easy-ares/state/           the Ares preset, history, trash, measurements, test runs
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
```

## More documentation

[docs/README.md](docs/README.md) lists every document: the dashboard guide,
settings, API, MCP, memory and the measurements.

To work on Easy-Ares, read [docs/development.md](docs/development.md) and
[AGENTS.md](AGENTS.md). What is planned next is in
[docs/roadmap.md](docs/roadmap.md).

## License

Apache-2.0. Ares is also Apache-2.0; see `LICENSE`.
