//! A systemd user unit that runs Easy-Ares in the background, started at
//! login (or at boot with lingering) and restarted when it fails.

use std::path::Path;

/// The unit file for `exe`, with `--home` when a data directory other than
/// the default is used. Easy-Ares stops Ares gracefully on SIGTERM, which
/// can take Ares' own stop time: `stop_seconds` is how long systemd waits.
pub fn systemd_unit(exe: &Path, home: Option<&Path>, stop_seconds: u64) -> String {
    let quote = |p: &Path| {
        let text = p.to_string_lossy();
        if text.contains([' ', '"', '\\']) {
            format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            text.into_owned()
        }
    };
    let home = home
        .map(|h| format!(" --home {}", quote(h)))
        .unwrap_or_default();
    format!(
        "[Unit]
Description=Easy-Ares, the control plane for the Ares inference server
Documentation=https://github.com/EssEnn/Easy-Ares
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
ExecStart={exe}{home} serve
Restart=on-failure
RestartSec=5
# Easy-Ares stops Ares first; give it Ares' graceful stop time and some more.
KillMode=mixed
TimeoutStopSec={stop_seconds}

[Install]
WantedBy=default.target
",
        exe = quote(exe),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_this_binary_with_its_home() {
        let unit = systemd_unit(Path::new("/opt/easy-ares/easy-ares"), None, 90);
        assert!(unit.contains("ExecStart=/opt/easy-ares/easy-ares serve\n"));
        assert!(unit.contains("TimeoutStopSec=90\n"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
        let unit = systemd_unit(
            Path::new("/home/a b/easy-ares"),
            Some(Path::new("/data/ea")),
            30,
        );
        assert!(
            unit.contains("ExecStart=\"/home/a b/easy-ares\" --home /data/ea serve\n"),
            "{unit}"
        );
    }
}
