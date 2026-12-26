# Easy-Ares updates itself

> Started 2026-12-26. Updates of Easy-Ares itself, from its own GitHub
> releases. Ares' updates are another matter: [updates.md](updates.md).

## What the owner asked for

| Decision | Value |
|---|---|
| Where | A button in Settings, in every dashboard mode |
| Automatic updates | An option, off by default |
| Version numbers | Easy-Ares follows Ares' release numbers, from 0.1.0 |

## Version numbers

An Easy-Ares release has the number of the Ares release it goes with:
Easy-Ares 0.2.0 is made for Ares 0.2.0. A fix of Easy-Ares between two Ares
releases adds a build number: `0.1.0+1`, `0.1.0+2`, then `0.1.1` or whatever
Ares publishes next. `0.1.0+1` comes after `0.1.0` (a plain `0.1.0-1` would
come before it). The numbers only match by convention: Easy-Ares does not
pick its version by the Ares it runs, or the other way round.

## Publishing a release

1. Set `version` in `Cargo.toml`, run `cargo build` so `Cargo.lock` follows,
   and merge that to `main`.
2. Tag that commit `v<version>` and push the tag:
   `git tag v0.1.0 && git push origin v0.1.0`.

`.github/workflows/release.yml` checks that the tag is the version in
`Cargo.toml`, runs the tests, and publishes:

| File | For |
|---|---|
| `Easy-Ares-x86_64.AppImage` | the desktop app |
| `easy-ares-linux-x86_64.tar.gz` | `easy-ares serve` without a desktop |
| `SHA256SUMS` | their checksums |

The names carry no version: `src/update.rs` looks for them, and an update
keeps the name of the file it replaces, so menu entries and units stay valid.
Release files are built with `EASY_ARES_RELEASE=1`, which marks the program as
a published release.

## What an update does

```text
Settings → Easy-Ares updates
   ├─ Check for updates ── GET {api}/repos/EssEnn/Easy-Ares/releases, the highest version
   └─ Update to … ── the file for this installation and machine
        ├─ SHA-256 checked (GitHub's digest, or SHA256SUMS)
        ├─ copied beside the installed file, run with --version: it has to
        │  run on this machine and be the version the release says
        ├─ the installed file kept as <data>/update/previous
        ├─ renamed over the installed file
        └─ Easy-Ares stops Ares and replaces itself with the new program
```

- **The same process.** The restart is an `exec`: the process id, the
  arguments and the systemd unit stay. Ares runs again if it ran before, and
  the window stays behind the tray if it was there.
- **Any failure before the rename changes nothing.** When the new program
  cannot be started afterwards, the previous one is put back and started.
- **Going back by hand**: quit Easy-Ares and copy
  `~/.local/share/easy-ares/update/previous` over the installed file.
- A manual update is refused while a setup, an apply, a test run or an Ares
  download is under way. If one begins during the download, the update is
  installed and waits: the card offers **Restart now**.
- Pre-releases are never offered.

### Which installations update

| Installation | Update |
|---|---|
| The AppImage | replaces the `.AppImage` file |
| The program from a release's `.tar.gz` | replaces that file |
| Either, in a folder this user may not write to | refused, with the reason |
| Built from source | told of a release, never replaced. An AppImage built with `build.sh` does update, and is also offered the release of its own version |

### Automatic updates

`[update] auto`, saved by the switch on the card. Easy-Ares looks a minute
after it starts and then once a day (6 hours after a failure), installs what
it finds at once, and restarts when nothing was going on for 15 minutes: no
request, load, operation, test run or Ares download. If it is quit first,
the next start runs the update. It only goes forward: the release of the
version a source build already has is left to the button. While it is off,
nothing is looked for.

A dashboard left open across an update shows a **Reload** banner.

### Settings

```toml
[update]
auto = false
repository = "EssEnn/Easy-Ares"        # only in this file
api_url = "https://api.github.com"     # only in this file
```

`PUT /settings` and MCP leave the section alone: it decides what program
runs. A SHA-256 from the release shows that the download is whole, not who
made it: trust rests on HTTPS and the GitHub repository, as for Ares.

## Next

1. The first release: publish 0.1.0 with Ares' 0.1.0, then check an update
   from it to the next one.
2. Release files for `aarch64`.
3. Signed releases.
