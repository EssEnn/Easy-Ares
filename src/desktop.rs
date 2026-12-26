//! The desktop app: Easy-Ares in its own window, with a tray icon.
//!
//! The window shows the embedded dashboard (WebKitGTK through `wry`), served
//! by the same Easy-Ares that runs here; nothing else changes, so the /v1 API
//! and the admin API work as with `easy-ares serve`. Closing the window
//! leaves Easy-Ares and Ares running behind the tray icon; Quit in the tray
//! menu stops Ares and ends the program. Without a tray (no
//! StatusNotifier host), closing the window quits.
//!
//! When another Easy-Ares already holds the data directory (a `serve` under
//! systemd, or a desktop app already open), the window opens on that one and
//! closing it ends only the window.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::unix::WindowExtUnix;
use tao::window::{Icon, WindowBuilder};
use wry::{NewWindowResponse, WebContext, WebViewBuilder, WebViewBuilderExtUnix};

use crate::store::{Paths, Store, parse_listen};
use crate::update::Relaunch;

const LOGO: &[u8] = include_bytes!("../web/logo.png");

#[derive(Debug, Clone)]
enum UserEvent {
    /// The listener is up at this address.
    Ready(SocketAddr),
    /// Show the window again (tray click or menu).
    Show,
    /// Open the dashboard in the default browser.
    OpenBrowser,
    /// Stop Ares and Easy-Ares, then exit.
    Quit,
    /// The server ended; with the error if it failed.
    Stopped(Option<String>),
    /// The server ended for an update: start again on the new program.
    Restart(Relaunch),
}

/// Variables that must be set before GTK or WebKit start, while the program
/// has one thread.
pub fn prepare_environment() {
    // WebKitGTK's DMA-BUF renderer shows a blank window on the NVIDIA driver;
    // the machines Ares runs on have one.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
        && std::path::Path::new("/proc/driver/nvidia").exists()
    {
        // SAFETY: called first thing in main, before any thread exists.
        unsafe { std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1") };
    }
}

/// Whether a desktop session is there to open a window in: a display is
/// named and GTK can open it. A variable alone is not enough (a tmux or ssh
/// shell can keep `DISPLAY` of a session that ended), and the window would
/// then panic. Call on the main thread, after `prepare_environment`.
pub fn available() -> bool {
    let named =
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    named && gtk::init().is_ok()
}

pub fn run(paths: Paths) -> Result<()> {
    // tao panics when GTK cannot start; `easy-ares desktop` says why instead.
    gtk::init().map_err(|_| {
        anyhow::anyhow!(
            "no display to open a window on (DISPLAY or WAYLAND_DISPLAY is not set, or \
             nothing answers there); run `easy-ares serve` and open the dashboard in a browser"
        )
    })?;
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("easy-ares")
            .build()
            .context("starting the async runtime")?,
    );
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let webview_dir = paths.state_dir.join("webview");

    // A settings file that does not read, or a store that does not open, is
    // shown in the window: started from a menu, nobody sees stderr.
    let (mut stop_tx, owner) = match start(&runtime, paths, &proxy) {
        Ok(started) => started,
        Err(error) => {
            tracing::error!("{error:#}");
            let _ = proxy.send_event(UserEvent::Stopped(Some(format!("{error:#}"))));
            (None, false)
        }
    };

    let tray = if owner {
        spawn_tray(&runtime, proxy.clone())
    } else {
        None
    };

    let icon = logo_rgba().and_then(|(rgba, w, h)| Icon::from_rgba(rgba, w, h).ok());
    // An update that restarted Easy-Ares behind the tray opens no window.
    let hidden = tray.is_some() && crate::update::resumed_hidden();
    let window = WindowBuilder::new()
        .with_visible(!hidden)
        .with_title("Easy-Ares")
        .with_inner_size(LogicalSize::new(1400.0, 900.0))
        .with_min_inner_size(LogicalSize::new(720.0, 480.0))
        .with_window_icon(icon)
        .build(&event_loop)
        .context("opening the window")?;
    let mut context = WebContext::new(Some(webview_dir));
    let mut webview: Option<wry::WebView> = None;
    let mut address: Option<SocketAddr> = None;
    // Quit was asked and the server is stopping Ares.
    let mut stopping = false;
    let runtime_keep = runtime.clone();

    event_loop.run(move |event, _target, control_flow| {
        let _ = &runtime_keep;
        let _ = &tray;
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::Ready(at)) => {
                address = Some(at);
                let url = dashboard_url(at);
                match build_webview(&window, &mut context, &url) {
                    Ok(view) => webview = Some(view),
                    Err(error) => {
                        tracing::error!("opening the dashboard: {error:#}");
                        open_external(&url);
                    }
                }
            }
            Event::UserEvent(UserEvent::Show) => {
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
            }
            Event::UserEvent(UserEvent::OpenBrowser) => {
                if let Some(at) = address {
                    open_external(&dashboard_url(at));
                }
            }
            Event::UserEvent(UserEvent::Quit) => match stop_tx.take() {
                // Stopped arrives once Ares is down.
                Some(stop) => {
                    stopping = true;
                    window.set_visible(false);
                    let _ = stop.send(());
                }
                // Attached to another Easy-Ares, or the server failed: nothing
                // to stop. A second Quit while stopping waits for the first.
                None if !stopping => *control_flow = ControlFlow::Exit,
                None => {}
            },
            Event::UserEvent(UserEvent::Stopped(error)) => match error {
                Some(error) if !stopping => {
                    // The server could not start or failed: say so in the window.
                    stop_tx = None;
                    address = None;
                    window.set_visible(true);
                    let page = error_page(&error);
                    match webview.as_ref() {
                        Some(view) => {
                            let _ = view.load_html(&page);
                        }
                        None => match WebViewBuilder::new_with_web_context(&mut context)
                            .with_html(page)
                            .build_gtk(window.default_vbox().expect("tao window has a vbox"))
                        {
                            Ok(view) => webview = Some(view),
                            Err(e) => tracing::error!("showing the error: {e}"),
                        },
                    }
                }
                _ => *control_flow = ControlFlow::Exit,
            },
            // A Quit asked for meanwhile wins.
            Event::UserEvent(UserEvent::Restart(_)) if stopping => {
                *control_flow = ControlFlow::Exit
            }
            Event::UserEvent(UserEvent::Restart(mut relaunch)) => {
                relaunch.hidden = !window.is_visible();
                // Its helper processes end with it.
                webview = None;
                let error = relaunch.run();
                let _ = proxy.send_event(UserEvent::Stopped(Some(format!("{error:#}"))));
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // With a tray, closing only hides the window while Easy-Ares
                // serves; otherwise it is Quit.
                if tray.is_some() && stop_tx.is_some() {
                    window.set_visible(false);
                } else {
                    let _ = proxy.send_event(UserEvent::Quit);
                }
            }
            _ => {}
        }
    });
}

/// Serves here, or attaches to the Easy-Ares that already runs for this data
/// directory. Returns the server's stop and whether it runs here.
fn start(
    runtime: &tokio::runtime::Runtime,
    paths: Paths,
    proxy: &EventLoopProxy<UserEvent>,
) -> Result<(Option<tokio::sync::oneshot::Sender<()>>, bool)> {
    if Store::locked_by_other(&paths) {
        let data = Store::read_unlocked(&paths)?;
        let address = parse_listen(&data.server.listen)?;
        tracing::info!("another Easy-Ares runs for this data directory; opening its dashboard");
        let _ = proxy.send_event(UserEvent::Ready(address));
        return Ok((None, false));
    }
    let store = Arc::new(Store::open(paths)?);
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let ready = proxy.clone();
    let stopped = proxy.clone();
    runtime.spawn(async move {
        let stop = async {
            tokio::select! {
                _ = stop_rx => {}
                _ = crate::server::shutdown_signal() => {}
            }
        };
        let result = crate::server::run(store, stop, move |address| {
            let _ = ready.send_event(UserEvent::Ready(address));
        })
        .await;
        let _ = stopped.send_event(match result {
            Ok(Some(relaunch)) => UserEvent::Restart(relaunch),
            Ok(None) => UserEvent::Stopped(None),
            Err(error) => {
                tracing::error!("{error:#}");
                UserEvent::Stopped(Some(format!("{error:#}")))
            }
        });
    });
    Ok((Some(stop_tx), true))
}

fn dashboard_url(at: SocketAddr) -> String {
    // A wildcard listen address is reached on loopback, where the dashboard
    // needs no token.
    let host = if at.ip().is_unspecified() {
        if at.is_ipv4() {
            "127.0.0.1".to_owned()
        } else {
            "[::1]".to_owned()
        }
    } else if at.is_ipv6() {
        format!("[{}]", at.ip())
    } else {
        at.ip().to_string()
    };
    format!("http://{host}:{}/", at.port())
}

fn build_webview(
    window: &tao::window::Window,
    context: &mut WebContext,
    url: &str,
) -> Result<wry::WebView> {
    let origin = url.trim_end_matches('/').to_owned();
    WebViewBuilder::new_with_web_context(context)
        .with_url(url)
        // The window shows the dashboard and nothing else. The handler also
        // sees frames (a coding-challenge answer plays in one), so a page that
        // leaves is stopped, not opened: a frame could open any number.
        .with_navigation_handler(move |to| {
            let allowed = same_origin(&to, &origin)
                || to.starts_with("about:")
                || to.starts_with("blob:")
                || to.starts_with("data:");
            if !allowed {
                tracing::debug!("not opening {to} in the Easy-Ares window");
            }
            allowed
        })
        // A link meant for a new window (target=_blank) opens in the browser;
        // the sandboxed frames may not open windows.
        .with_new_window_req_handler(|to, _| {
            open_external(&to);
            NewWindowResponse::Deny
        })
        // Exports (CSV, saved answers) go to the Downloads folder.
        .with_download_started_handler(|_, _| true)
        .with_download_completed_handler(|_, path, ok| {
            if ok && let Some(path) = path {
                tracing::info!("saved {}", path.display());
            }
        })
        .build_gtk(window.default_vbox().context("the window has no GTK box")?)
        .context("starting WebKitGTK; is webkit2gtk-4.1 installed?")
}

fn open_external(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    let mut command = std::process::Command::new("xdg-open");
    command.arg(url);
    if std::env::var_os("APPIMAGE").is_some() {
        for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "LD_LIBRARY_PATH"] {
            command.env_remove(key);
        }
    }
    match command.spawn() {
        // Waited for on a thread of its own, so it leaves no zombie.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(error) => tracing::warn!("opening {url}: {error}"),
    }
}

/// Whether `to` is on the dashboard's origin (`http://host:port`, without a
/// slash): the origin itself, or followed by a path, query or fragment.
/// `http://127.0.0.1:80801/` or `http://127.0.0.1:8080@other/` are not.
fn same_origin(to: &str, origin: &str) -> bool {
    to.strip_prefix(origin)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
}

fn error_page(error: &str) -> String {
    let text = error
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Easy-Ares</title>\
         <style>body{{font:15px system-ui,sans-serif;margin:48px;color:#1f2937}}\
         pre{{white-space:pre-wrap;background:#f3f4f6;padding:12px;border-radius:6px}}</style></head>\
         <body><h1>Easy-Ares could not start</h1><pre>{text}</pre>\
         <p>Close this window, fix the cause and open Easy-Ares again. \
         <code>easy-ares doctor</code> in a terminal checks the setup.</p></body></html>"
    )
}

/// The logo as RGBA, for the window and the tray.
fn logo_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(LOGO));
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let pixels = &buffer[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        _ => return None,
    };
    Some((rgba, info.width, info.height))
}

struct Tray {
    proxy: EventLoopProxy<UserEvent>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "easy-ares".into()
    }

    fn title(&self) -> String {
        "Easy-Ares".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let Some((rgba, width, height)) = logo_rgba() else {
            return Vec::new();
        };
        // StatusNotifierItem wants ARGB32 in network byte order.
        let data = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[3], p[0], p[1], p[2]])
            .collect();
        vec![ksni::Icon {
            width: width as i32,
            height: height as i32,
            data,
        }]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "Easy-Ares".into(),
            description: "Ares keeps serving while the window is closed".into(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.proxy.send_event(UserEvent::Show);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: "Open Easy-Ares".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.proxy.send_event(UserEvent::Show);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Open in browser".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.proxy.send_event(UserEvent::OpenBrowser);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit (stops Ares)".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.proxy.send_event(UserEvent::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// The tray icon, or None when the desktop has no tray to show it in.
fn spawn_tray(
    runtime: &tokio::runtime::Runtime,
    proxy: EventLoopProxy<UserEvent>,
) -> Option<ksni::Handle<Tray>> {
    use ksni::TrayMethods;
    let result = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), Tray { proxy }.spawn()).await
    });
    match result {
        Ok(Ok(handle)) => Some(handle),
        Ok(Err(error)) => {
            tracing::warn!("no tray icon ({error}); closing the window quits Easy-Ares");
            None
        }
        Err(_) => {
            tracing::warn!("the tray did not answer; closing the window quits Easy-Ares");
            None
        }
    }
}

/// Where the desktop app writes its own log (stderr is not seen when it is
/// started from a menu).
pub fn log_file(paths: &Paths) -> PathBuf {
    paths.logs_dir.join("easy-ares.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_dashboard_origin_is_same_origin() {
        let origin = "http://127.0.0.1:8080";
        assert!(same_origin("http://127.0.0.1:8080", origin));
        assert!(same_origin("http://127.0.0.1:8080/", origin));
        assert!(same_origin("http://127.0.0.1:8080/settings?x=1", origin));
        assert!(same_origin("http://127.0.0.1:8080#top", origin));
        assert!(!same_origin("http://127.0.0.1:80801/", origin));
        assert!(!same_origin("http://127.0.0.1:8080@evil.example/", origin));
        assert!(!same_origin("http://127.0.0.1:8080.evil.example/", origin));
        assert!(!same_origin("https://github.com/", origin));
    }

    #[test]
    fn a_wildcard_listen_address_is_reached_on_loopback() {
        assert_eq!(
            dashboard_url("0.0.0.0:8080".parse().unwrap()),
            "http://127.0.0.1:8080/"
        );
        assert_eq!(
            dashboard_url("[::]:8080".parse().unwrap()),
            "http://[::1]:8080/"
        );
        assert_eq!(
            dashboard_url("[::1]:9000".parse().unwrap()),
            "http://[::1]:9000/"
        );
        assert_eq!(
            dashboard_url("192.168.1.5:8080".parse().unwrap()),
            "http://192.168.1.5:8080/"
        );
    }

    #[test]
    fn the_error_page_escapes_the_message() {
        let page = error_page("<script>alert(1)</script> & more");
        assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp; more"));
        assert!(!page.contains("<script>"));
    }

    #[test]
    fn the_logo_decodes_for_the_window_and_tray() {
        let (rgba, width, height) = logo_rgba().expect("web/logo.png decodes");
        assert_eq!(rgba.len(), (width * height * 4) as usize);
    }
}
