# The desktop app

> Branch `desktop`, started 2026-12-09. Easy-Ares as a stand-alone Linux
> desktop app (an AppImage) that installs Ares itself.

## What the owner asked for

| Decision | Value |
|---|---|
| Form | A Linux AppImage, still all Rust |
| Window | The existing dashboard (`web/`) in a native window (WebKitGTK through `wry`/`tao`); no browser, no npm |
| Closing the window | Easy-Ares and Ares keep running behind a tray icon; **Quit** in the tray menu stops both |
| Getting Ares | Easy-Ares downloads the official Ares release for this machine and stores the program in the build store (since 2026-12-21; it used to build Ares from source) |

## How it fits together

```text
easy-ares (no command, in a desktop session)
 ├─ main thread: tao event loop ── window ── wry WebView ──▶ http://127.0.0.1:8080/
 │                              └─ tray (ksni, StatusNotifierItem over D-Bus)
 └─ tokio runtime: server::run ── the same Easy-Ares as `easy-ares serve`
                                   ├─ /v1 gateway, admin API, dashboard
                                   ├─ supervisor ── Ares (stored build)
                                   └─ releases ── GitHub ── build store
```

- `src/desktop.rs` (feature `desktop`): the window, the tray, the event
  loop. It holds no Easy-Ares logic; the window shows the dashboard the
  server serves, so the dashboard, `/v1` and the admin API behave exactly as
  with `serve`.
- `src/server.rs`: the listener, Ares at launch and the orderly stop, shared
  by `serve` and the desktop app.
- `src/releases.rs`: Ares from its releases (below).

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

## Ares

Easy-Ares installs Ares from its official releases (`src/releases.rs`):
Settings → **Ares**, the Setup page and the first step of the setup wizard.
No toolchain is needed. Building from source was removed on 2026-12-21
([simple-mode.md](simple-mode.md) §7, [updates.md](updates.md)). A download
under way stops when Easy-Ares quits.

Easy-Ares has no program path: it never runs, imports or watches an Ares
installed elsewhere. Before the first install, Apply and start say to
install Ares, and `easy-ares doctor` (which also works while Easy-Ares runs)
says the same.

## The AppImage

```sh
packaging/appimage/build.sh            # needs appimagetool on PATH or APPIMAGETOOL=
```

It builds `cargo build --release --locked --features desktop` and packs
`dist/Easy-Ares-<version>-<arch>.AppImage` with `packaging/appimage/AppRun`,
`easy-ares.desktop` and the logo. CI builds one on Ubuntu 22.04 and uploads
it as an artifact; a pushed version tag publishes one
([self-update.md](self-update.md)).

The AppImage links the system's WebKitGTK and GTK instead of carrying them
(WebKitGTK's helper processes do not run from inside an AppImage without
patching), so the machine needs `webkit2gtk-4.1`, which desktop
distributions ship. It runs on systems with a glibc at least as new as the
one it was built on; build it on the oldest system to support.

The launcher runs `easy-ares desktop`. `<AppImage> systemd-unit` writes a
unit that starts the `.AppImage` file itself (`$APPIMAGE`), not the program
in its mount, which goes away when the AppImage exits; move the AppImage
first if it is to live elsewhere.

The app updates itself from its releases: the `.AppImage` file is replaced
under the name it has, and the app restarts in the same process, behind the
tray if its window was hidden ([self-update.md](self-update.md)).

## Next

1. An `easy-ares desktop-entry` command that installs a menu entry for the
   AppImage, for users without AppImageLauncher or Gear Lever.
2. What is left for releases is in [updates.md](updates.md) "Next".
