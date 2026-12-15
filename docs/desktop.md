# The desktop app

> Branch `desktop`, started 2026-12-09. Easy-Ares as a stand-alone Linux
> desktop app (an AppImage) that gets and builds Ares itself.

## What the owner asked for

| Decision | Value |
|---|---|
| Form | A Linux AppImage, still all Rust |
| Window | The existing dashboard (`web/`) in a native window (WebKitGTK through `wry`/`tao`); no browser, no npm |
| Closing the window | Easy-Ares and Ares keep running behind a tray icon; **Quit** in the tray menu stops both |
| Getting Ares, for now | Easy-Ares clones the Ares repository from GitHub, builds it with the machine's toolchains and stores the program in the build store |
| What to build | The newest commit of `main`, **on request**: *Check for updates* lists the new commits, *Build* builds |
| Getting Ares, later | Once Ares publishes releases, check GitHub releases and download a release build (not built yet; see "Next") |

## How it fits together

```text
easy-ares (no command, in a desktop session)
 ├─ main thread: tao event loop ── window ── wry WebView ──▶ http://127.0.0.1:8080/
 │                              └─ tray (ksni, StatusNotifierItem over D-Bus)
 └─ tokio runtime: server::run ── the same Easy-Ares as `easy-ares serve`
                                   ├─ /v1 gateway, admin API, dashboard
                                   ├─ supervisor ── Ares (stored build)
                                   └─ source ── git / cargo ── build store
```

- `src/desktop.rs` (feature `desktop`): the window, the tray, the event
  loop. It holds no Easy-Ares logic; the window shows the dashboard the
  server serves, so the dashboard, `/v1` and the admin API behave exactly as
  with `serve`.
- `src/server.rs`: the listener, Ares at launch and the orderly stop, shared
  by `serve` and the desktop app.
- `src/source.rs`: the Ares checkout, checks and builds (below).

### Commands

| Command | What runs |
|---|---|
| `easy-ares` in a desktop session (`DISPLAY` or `WAYLAND_DISPLAY` set, and GTK opens it), desktop build | the desktop app |
| `easy-ares` without a desktop session (also a `DISPLAY` that nothing answers, as a tmux or ssh shell can keep), or a build without the `desktop` feature | `serve` |
| `easy-ares desktop` | the desktop app; without a display it says so and exits |
| `easy-ares serve` | headless, as before (systemd, servers) |

### Window and tray

- Closing the window hides it; the tray icon (left click, or **Open
  Easy-Ares**) shows it again. **Open in browser** opens the dashboard in the
  default browser. **Quit (stops Ares)** stops Ares gracefully, then the
  program.
- With no tray host (a desktop without StatusNotifier support, such as GNOME
  without the AppIndicator extension), closing the window quits.
- The window shows the dashboard and nothing else: a page that leaves its
  origin is stopped (this also keeps a coding-challenge answer, which plays
  in a frame, from opening pages); a link meant for a new window opens in
  the default browser. Exports (CSV, saved answers) go to the Downloads
  folder.
- If another Easy-Ares already holds the data folder (a `serve` under
  systemd, or the app opened twice), the window opens on that one; closing
  it ends only the window.
- If the server cannot start (the port is taken, a broken settings file, a
  data folder that does not open), the window shows the error; Quit or
  closing the window ends the program.
- The WebView keeps its data (the dashboard's preferences) in
  `<home>/state/webview`.
- On NVIDIA machines `WEBKIT_DISABLE_DMABUF_RENDERER=1` is set before GTK
  starts: WebKitGTK's DMA-BUF renderer shows a blank window on that driver.
- The desktop app logs to `<home>/logs/easy-ares.log` as well as stderr;
  past 10 MB the log is moved to `easy-ares.log.1` at the next start.

## Ares from GitHub (`src/source.rs`)

Settings → **Ares updates**, and the Setup page. This is the `experimental`
channel; Easy-Ares runs only the Ares it builds this way
([updates.md](updates.md)):

1. **Check for updates** clones the repository the first time
   (`~/.local/share/easy-ares/source/ares`, or `<home>/source/ares` with
   `--home`), afterwards fetches the branch, and lists the commits after the
   last one built here (at most 50).
2. **Build** fetches again, checks out that commit (detached), runs
   `cargo build --release --locked --bin ares` in the checkout
   (`CARGO_TARGET_DIR` is the checkout's `target/` unless `[ares.source.env]`
   sets one), and stores the program cargo reports it made (its JSON
   messages name it, wherever a target, profile or target folder put it) in
   the build store like any other build, labelled `<branch> <commit>`. The
   check is then current: the newest commit of the branch and the commits
   after the one built.
3. A build becomes the build Ares runs when there is none to run yet (the
   first). Later builds are only stored: switching stays the user's choice
   ([ares-builds.md](ares-builds.md) §3).

The build's output streams into the card; a check or build can be
cancelled: the whole process group gets SIGTERM, and SIGKILL after 10
seconds. Quitting Easy-Ares (or stopping `serve`) cancels a running job the
same way, so no git or cargo outlives it. One job runs at a time. Ares keeps
running while it builds. git runs without a terminal: ssh is told not to
ask (`BatchMode=yes`, unless `GIT_SSH_COMMAND` or `GIT_SSH` is set), so a
repository that needs a host key or passphrase fails at once.

### Tools

The build uses the machine's own tools; the card lists each with its
version or what to install:

| Tool | Needed for | Looked for in |
|---|---|---|
| `git` | fetching | `PATH` |
| `cargo` | building; rustup installs the toolchain the Ares repository names | `PATH`, `~/.cargo/bin` |
| `nvcc` | NVIDIA cards (CUDA 13) | `PATH`, `$CUDA_PATH/bin`, `$CUDA_HOME/bin`, `/opt/cuda/bin`, `/usr/local/cuda/bin` |
| `glslc` | Vulkan shaders | `PATH`, `~/.local/bin`, `/opt/shaderc/bin` |

A program started from a desktop menu often lacks the shell's `PATH`, so the
folders of the tools found are added to the build's `PATH`. Inside an
AppImage, the AppImage's own variables (`APPDIR`, `APPIMAGE`,
`LD_LIBRARY_PATH` …) are removed from the build's environment.

### Settings

`[ares.source]` in `easy-ares.toml`, edited in the card's **Channel, source
and tools** (or `PUT /ares/source/settings`; `PUT /settings` keeps them):

```toml
[ares.source]
channel = "experimental"   # "releases" once Ares publishes them (updates.md)
repository = "https://github.com/prometheion/ares"   # https, ssh or a local path
branch = "main"
cargo_args = []          # more cargo build arguments, e.g. ["--features", "x"]

[ares.source.env]        # variables for the build only
# CUDA_PATH = "/opt/cuda"
```

The build variables are set last, after Easy-Ares' own (also under the
AppImage, whose `LD_LIBRARY_PATH` is otherwise dropped). A `PATH` there comes
first, before the folders where Easy-Ares found the tools.

Branch names are limited to letters, digits, `.`, `_`, `-` and `/` and may
not start with `-`; a commit to build is a hash (4 to 64 hex digits), since
a branch name would name the checkout's own stale branch. Repositories must
be https, ssh, `git@…`, `file://` or an absolute path. Commands are run
without a shell. The tool list (with each tool's `--version`) is kept for a
minute and made again when a check or build starts.

### No other Ares

Easy-Ares has no program path: it never runs, imports or watches an Ares
installed elsewhere ([updates.md](updates.md)). Before the first build, Apply
and start say to build Ares, and `easy-ares doctor` (which also works while
Easy-Ares runs) says the same. Recommendations find Ares'
`docs/user/draft-vocab` beside the folder the active build was built in, or
in the checkout.

## The AppImage

```sh
packaging/appimage/build.sh            # needs appimagetool on PATH or APPIMAGETOOL=
```

It builds `cargo build --release --locked --features desktop` and packs
`dist/Easy-Ares-<version>-<arch>.AppImage` with `packaging/appimage/AppRun`,
`easy-ares.desktop` and the logo. CI builds one on Ubuntu 22.04 and uploads
it as an artifact.

The AppImage links the system's WebKitGTK and GTK instead of carrying them
(WebKitGTK's helper processes do not run from inside an AppImage without
patching), so the machine needs `webkit2gtk-4.1`, which desktop
distributions ship. It runs on systems with a glibc at least as new as the
one it was built on; build it on the oldest system to support.

The launcher runs `easy-ares desktop`. `<AppImage> systemd-unit` writes a
unit that starts the `.AppImage` file itself (`$APPIMAGE`), not the program
in its mount, which goes away when the AppImage exits; move the AppImage
first if it is to live elsewhere.

## Next

1. **Releases.** When Ares publishes GitHub releases (asked in
   prometheion/ares#314): the `releases` channel
   ([updates.md](updates.md)), which checks
   `api.github.com/repos/<owner>/ares/releases`, lists newer ones, downloads the asset for this machine (checksum checked)
   and stores it in the build store like a built one. Building from source
   stays for branches and commits.
2. A *new commits* notice: a check at start (opt-in), shown like the new
   build banner.
3. An `easy-ares desktop-entry` command that installs a menu entry for the
   AppImage, for users without AppImageLauncher or Gear Lever.
4. MCP tools for the source (check, build, status).
