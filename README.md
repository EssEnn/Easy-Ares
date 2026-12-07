<p align="center"><img src="web/logo.png" alt="Easy-Ares logo" width="160"></p>

# Easy-Ares

Easy-Ares runs the [Ares](https://github.com/prometheion/ares) inference
server for you. You pick a model and its settings in a web dashboard;
Easy-Ares starts Ares with them, checks that it came up, and serves the
models to any OpenAI or Anthropic client on one address.

> **Status: pre-release.** Ares is experimental and has no release. The two
> projects are developed against each other, so expect changes.

![Easy-Ares Overview: what Ares is serving, speed, and GPU and RAM use](docs/assets/dashboard.jpg)

## Get started

### 1. What you need

- Linux.
- An NVIDIA RTX 30 or RTX 40 card. Other GPUs only run some models through
  Vulkan; see Ares' own docs.
- Rust 1.95 or newer: <https://rustup.rs>.
- To build Ares: the CUDA toolkit 13 or newer and `glslc` 2024 or newer. The
  [Ares quickstart](https://github.com/prometheion/ares/blob/main/docs/user/quickstart.md)
  lists them and how to install them.
- A model as a GGUF file, such as `Qwen3.8-27B-UD-Q4_K_S.gguf`.

Easy-Ares does not build, download or include Ares. You build it once
yourself (step 2).

### 2. Build Ares

```sh
git clone https://github.com/prometheion/ares
cd ares
cargo build --release
```

The build takes a while. The program is `ares/target/release/ares`.

### 3. Build and start Easy-Ares

```sh
git clone https://github.com/EssEnn/Easy-Ares
cd Easy-Ares
cargo build --release
./target/release/easy-ares
```

Open <http://127.0.0.1:8080> in a browser. On this machine the dashboard
needs no password.

### 4. Tell it where Ares and your models are

In the dashboard, open **Settings**:

1. **Ares program**: press **Detect**, or type the path to
   `ares/target/release/ares`. **Validate** checks that it runs.
2. **Model discovery**: add the folders that hold your GGUF files.
3. **Memory limits** (optional): set a **VRAM limit** to keep some GPU
   memory for your desktop, such as `14.8G` on a 16 GB card.
4. Press **Save settings**.

### 5. Make your first configuration

A configuration is one model with its settings, under a name clients use.

1. Open **Configurations**, choose your model in the **Model** list and press
   **New configuration**. It starts with settings chosen for this machine;
   each one says why. Sampling comes from the model's recommended settings.
2. Pick a starting point (**Chat**, **Coding** or **Long documents**) if you
   like, and change what you want. Every setting has a tooltip.
3. Check the **Memory fit** panel: it should say **Fits**. It also shows the
   longest context that fits.
4. Leave **Favorite** on. Only favorites are offered to clients.
5. Press **Apply & restart**. Ares restarts with the configuration. If it
   fails to start, Easy-Ares puts the previous setup back and shows why.

![Configuration editor with the live memory fit](docs/assets/configurations.jpg)

### 6. Use it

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

### 7. Optional: find the best settings

On a configuration, under **Test loads and auto-tune**, press **Find the best
settings** (or run `easy-ares tune <configuration> --goal speed` in a terminal). Easy-Ares tries settings on the real Ares, measures memory and
speed, and offers the best as a new configuration. Your configuration is not
changed. Ares is put back afterwards.

### 8. Optional: measure and compare

Open **Tests**, tick the configurations to compare and the tests you need
(speed at prompt sizes from 1K to 1M tokens, several requests at once,
recall of a fact hidden at 0 to 100 % of a long prompt, and answers to fixed
questions, plus an opt-in coding challenge: a Rube Goldberg machine as one
HTML file, which you play and score), and press **Start test run**. Every run is kept, with each
configuration as it was, its Ares build and the machine, so you can compare
runs side by side later. Ares stops serving while a run goes and is put
back afterwards. See [docs/tests.md](docs/tests.md).

### 9. Optional: let an AI agent manage it

`easy-ares mcp` is an MCP server, so an agent can check status, edit
configurations and apply them. For Claude Code:

```sh
claude mcp add easy-ares -- /path/to/Easy-Ares/target/release/easy-ares mcp
```

Other clients and the list of tools: [docs/mcp.md](docs/mcp.md).

## Day to day

- **Keep it running in the background** with a systemd user service, which
  starts it at login and restarts it if it fails:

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
- **Change a configuration:** edit it and press **Apply & restart**. Renaming
  and **Favorite** apply without a restart.
- **Undo:** undo and redo while editing, the last 20 saved versions of each
  configuration, a 30-day trash, and undo of the last 5 applies.
- **Update Ares:** pull and rebuild Ares as in step 2. Nothing changes until
  you choose: **Settings → Ares builds** shows the new build with **Switch to
  it**, and keeps the old one to switch back to. A configuration can also be
  kept on a build of its own (its **Ares build** field).
- **Something is wrong:** run `./target/release/easy-ares doctor`; it checks
  the Ares program, the GPU, the model folders and every configuration.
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
- **Ares builds**: Ares runs from a kept copy, so rebuilding it changes
  nothing until you switch; the options each build accepts are read from it,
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
```

`--home <dir>` or `EASY_ARES_HOME` uses another folder. The settings file is
described in [docs/configuration.md](docs/configuration.md).

## Commands

```sh
easy-ares                 # start the dashboard and the API (same as: easy-ares serve)
easy-ares doctor          # check the Ares program, GPU, model folders and configurations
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
