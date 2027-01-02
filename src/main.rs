//! agentMon: a small always-available desktop widget that shows what every AI agent on the PC is doing.
//! The hive UI (index.html, board.js, board.css, fonts) is built into the exe; settings and window
//! position live in %LOCALAPPDATA%\agentMon. Everything that collects data is native Rust:
//!
//! - live.rs, every second: open Claude Code sessions, their sub-agents, the work running under each,
//!   other agent tools, background jobs, the kitten, and the build gate (gate.rs);
//! - scan.rs, every minute: projects, recent sessions, git, PRs and CI, where you left off.
//!
//! Both are pushed straight into the page (no files, no polling).
#![windows_subsystem = "windows"]

#[allow(dead_code)] // shared with the bridge, which writes the entries
mod codex_queue;
#[allow(dead_code)] // mostly used by agentmon-mcp
mod codex_todo;
mod crash;
mod dashboard;
mod focus;
mod gate;
mod gpu;
mod history;
mod live;
#[allow(dead_code)] // shared with the bridge, which uses the rest
mod mail;
mod pictures;
mod questions;
mod queue_stats;
mod report;
mod scan;
mod transcript;
mod update;
mod web_moves;

use std::borrow::Cow;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tao::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::{IconExtWindows, WindowExtWindows};
use tao::window::{Icon, ResizeDirection, UserAttentionType, Window, WindowBuilder};
use wry::http::{header::CONTENT_TYPE, Request, Response, StatusCode};
use wry::{MemoryUsageLevel, WebContext, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

const INDEX: &str = include_str!("../index.html");
const BOARD_JS: &str = include_str!("../board.js");
const BOARD_CSS: &str = include_str!("../board.css");
const THEME_JS: &str = include_str!("../theme.js");
const WEB_JS: &str = include_str!("../web.js");
const FONTS: [(&str, &[u8]); 3] = [
    ("/fonts/bricolage-grotesque-latin.woff2", include_bytes!("../fonts/bricolage-grotesque-latin.woff2")),
    ("/fonts/figtree-latin.woff2", include_bytes!("../fonts/figtree-latin.woff2")),
    ("/fonts/jetbrains-mono-latin.woff2", include_bytes!("../fonts/jetbrains-mono-latin.woff2")),
];

const IMAGES: [(&str, &[u8]); 8] = [
    ("/art/mote.webp", include_bytes!("../art/mote.webp")),
    ("/art/mote-read.webp", include_bytes!("../art/mote-read.webp")),
    ("/art/mote-write.webp", include_bytes!("../art/mote-write.webp")),
    ("/art/mote-search.webp", include_bytes!("../art/mote-search.webp")),
    ("/art/mote-sit.webp", include_bytes!("../art/mote-sit.webp")),
    ("/art/mote-sleep.webp", include_bytes!("../art/mote-sleep.webp")),
    ("/art/mote-eureka.webp", include_bytes!("../art/mote-eureka.webp")),
    ("/art/motes.webp", include_bytes!("../art/motes.webp")),
];

const REFRESH_EVERY: Duration = Duration::from_secs(60);
const LIVE_EVERY: Duration = Duration::from_millis(1000);
const UPDATE_EVERY: Duration = Duration::from_secs(6 * 3600);
const SAVE_DELAY: Duration = Duration::from_millis(600);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

enum UserEvent {
    Drag,
    Resize(ResizeDirection),
    Minimize,
    Close,
    Pin(bool),
    Size(f64, f64),
    /// Grow into the dashboard (true) or back to the widget (false); each keeps its own place and size.
    Dash(bool),
    /// A live-tier snapshot (JSON) for the page.
    Live(String),
    /// A slow-tier scan (JSON) for the page.
    Slow(String),
    /// The page has loaded and wants the latest data.
    Ready,
    /// Whether a session's window could be brought to the front.
    Focused(bool),
    /// Flash the taskbar button (the page decides when).
    Attention,
    /// An update is staged ("0.2.0 build 42"), or the check said none / failed.
    UpdateStaged(String),
    UpdateNote(String),
    /// Swap the staged update in and restart.
    UpdateNow,
    /// One day of the Day chart's history (JSON).
    History(String),
    /// The end of one session's transcript (JSON), for Read a session.
    Transcript(String),
    /// The web dashboard push's state (JSON), after the user turned it on or off or asked.
    WebPush(String),
    /// The agents' mailbox for the Mail page: peers, pending, the audit log (JSON).
    Mail(String),
    /// The newest pictures from Codex's work (JSON), for the Queue page.
    Pictures(String),
    /// A short note for the page (the result of a queue action).
    Note(String),
    /// The window is fully covered (true) or can be seen again (false).
    Covered(bool),
    /// The next crash to ask the user about (JSON), or "null" once none is left.
    Crash(String),
}

/// Asks the page about the oldest waiting crash (only on builds that can send).
fn next_crash(proxy: &EventLoopProxy<UserEvent>) {
    let next = if report::can_send() && !report::always_send() { report::next_crash() } else { None };
    let _ = proxy.send_event(UserEvent::Crash(next.map_or_else(|| "null".into(), |v| v.to_string())));
}

/// Crash and usage reports from the page: send, always send, don't send, and the two settings.
fn report_action(msg: &str, proxy: EventLoopProxy<UserEvent>) {
    let (act, arg) = msg.split_once(':').unwrap_or((msg, ""));
    let arg = arg.to_string();
    match act {
        "crash-drop" => {
            report::drop_crash(&arg);
            next_crash(&proxy);
        }
        "crash-send" | "crash-always" => {
            let always = act == "crash-always";
            if always {
                report::set_always_send(true);
            }
            thread::spawn(move || {
                let note = match report::send_crash(&arg) {
                    Ok(_) => "Crash report sent. Thank you!".to_string(),
                    Err(e) => format!("Crash report not sent: {e}"),
                };
                let _ = proxy.send_event(UserEvent::Note(note));
                if always {
                    report::send_waiting();
                }
                next_crash(&proxy);
            });
        }
        "reports-always" => report::set_always_send(arg == "1"),
        "reports-usage" => report::set_usage(arg == "1"),
        "count" if arg.starts_with("widget.page.") && report::COUNTERS.contains(&arg.as_str()) => gate::count(&arg, 1),
        _ => {}
    }
}

/// At start, then once a day: crashes the user chose to always send, and the weekly usage counts.
fn start_reports() {
    thread::spawn(|| loop {
        thread::sleep(Duration::from_secs(90));
        report::send_waiting();
        report::send_usage_if_due();
        thread::sleep(Duration::from_secs(86_400));
    });
}

/// Tells the page when the window is fully covered, so it stops drawing nobody can see.
fn start_cover_watch(hwnd: isize, proxy: EventLoopProxy<UserEvent>) {
    thread::spawn(move || {
        let mut was = false;
        loop {
            thread::sleep(LIVE_EVERY);
            let covered = !focus::shown(hwnd);
            if covered != was {
                was = covered;
                if proxy.send_event(UserEvent::Covered(covered)).is_err() {
                    return;
                }
            }
        }
    });
}

/// "size:440x760" -> logical width and height, within sane bounds.
fn parse_size(m: &str) -> Option<(f64, f64)> {
    let (w, h) = m.strip_prefix("size:")?.split_once('x')?;
    let (w, h) = (w.parse::<f64>().ok()?, h.parse::<f64>().ok()?);
    ((340.0..=3840.0).contains(&w) && (300.0..=2160.0).contains(&h)).then_some((w, h))
}

fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("agentMon")
}

/// Scans now, then every minute, or sooner when the page asks through `wake`.
fn start_scanner(wake: mpsc::Receiver<()>, proxy: EventLoopProxy<UserEvent>) {
    thread::spawn(move || {
        // First paint: the last scan saved on disk at once, then a quick scan (no GitHub), then full scans.
        let saved = data_dir().join("last-scan.json");
        if let Ok(text) = fs::read_to_string(&saved) {
            if serde_json::from_str::<Value>(&text).is_ok() && proxy.send_event(UserEvent::Slow(text)).is_err() {
                return;
            }
        }
        let mut scanner = scan::Scanner::new();
        if proxy.send_event(UserEvent::Slow(scanner.scan_quick().to_string())).is_err() {
            return;
        }
        loop {
            let data = scanner.scan().to_string();
            let _ = fs::write(&saved, &data);
            if proxy.send_event(UserEvent::Slow(data)).is_err() {
                return;
            }
            // Several quick wake-ups in a row (sessions opening) collapse into one run.
            match wake.recv_timeout(REFRESH_EVERY) {
                Ok(()) => while wake.try_recv().is_ok() {},
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
}

/// Polls the live tier every second; sends a snapshot only when something changed. A queue action from the
/// page is done at once and followed by a fresh poll, so the page shows the result right away.
fn start_live(proxy: EventLoopProxy<UserEvent>, actions: mpsc::Receiver<String>) {
    thread::spawn(move || {
        let mut w = live::Watcher::new();
        let mut last = String::new();
        let mut next_minute = Instant::now();
        loop {
            if let Some(snapshot) = w.poll() {
                last.clone_from(&snapshot);
                if proxy.send_event(UserEvent::Live(snapshot)).is_err() {
                    return;
                }
            }
            if Instant::now() >= next_minute && !last.is_empty() {
                next_minute = Instant::now() + Duration::from_secs(60);
                if let Ok(v) = serde_json::from_str::<Value>(&last) {
                    history::record(&v);
                }
            }
            match actions.recv_timeout(LIVE_EVERY) {
                Ok(a) => {
                    if proxy.send_event(UserEvent::Note(w.act(&a))).is_err() {
                        return;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => thread::sleep(LIVE_EVERY),
            }
        }
    });
}

/// Starts the next job of Codex's to-do list whenever Codex has a free place, so nobody has to wake it. Each job is its
/// own process and outlives the widget.
fn start_codex_todo() {
    thread::spawn(|| loop {
        thread::sleep(Duration::from_secs(10));
        let dir = gate::dir();
        if codex_todo::due(&dir, gate::now_ms()) {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new(dir.join("agentmon-mcp.exe"))
                .arg("todo-next")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    });
}

/// Checks for a newer stable release a minute after start, then every 6 hours (numbered builds only).
fn start_updater(proxy: EventLoopProxy<UserEvent>, now: mpsc::Receiver<()>) {
    update::clean_up();
    match update::install_gate_tool() {
        Ok(Some(note)) => gate::log(&note),
        Ok(None) => {}
        Err(e) => gate::log(&e),
    }
    thread::spawn(move || {
        let mut wait = Duration::from_secs(60);
        loop {
            let asked = matches!(now.recv_timeout(wait), Ok(()));
            wait = UPDATE_EVERY;
            if !update::updates_itself() {
                if asked {
                    let _ = proxy.send_event(UserEvent::UpdateNote(format!("{} does not update itself", update::label())));
                }
                continue;
            }
            let ev = match update::check_and_stage() {
                Ok(Some(v)) => UserEvent::UpdateStaged(v),
                Ok(None) => UserEvent::UpdateNote(format!("Up to date ({})", update::label())),
                Err(e) => UserEvent::UpdateNote(format!("Update check failed: {e}")),
            };
            let staged = matches!(ev, UserEvent::UpdateStaged(_));
            if (staged || asked) && proxy.send_event(ev).is_err() {
                return;
            }
        }
    });
}

fn load_state(path: &Path) -> Value {
    fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({}))
}

fn save_state(path: &Path, state: &mut Value, window: &Window) {
    if let Ok(p) = window.outer_position() {
        state["x"] = json!(p.x);
        state["y"] = json!(p.y);
    }
    let s = window.inner_size();
    if s.width > 0 && s.height > 0 {
        state["w"] = json!(s.width);
        state["h"] = json!(s.height);
    }
    let _ = fs::write(path, state.to_string());
}

/// The app icon embedded by build.rs (resource 1), the same one Explorer and the taskbar show.
fn app_icon() -> Option<Icon> {
    Icon::from_resource(1, None).ok()
}

fn serve(req: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let (body, mime): (Cow<'static, [u8]>, &str) = match req.uri().path() {
        "/" | "/index.html" => (Cow::Borrowed(INDEX.as_bytes()), "text/html; charset=utf-8"),
        "/board.js" => (Cow::Borrowed(BOARD_JS.as_bytes()), "text/javascript; charset=utf-8"),
        "/board.css" => (Cow::Borrowed(BOARD_CSS.as_bytes()), "text/css; charset=utf-8"),
        "/theme.js" => (Cow::Borrowed(THEME_JS.as_bytes()), "text/javascript; charset=utf-8"),
        "/web.js" => (Cow::Borrowed(WEB_JS.as_bytes()), "text/javascript; charset=utf-8"),
        p => match FONTS.iter().chain(&IMAGES).find(|(n, _)| *n == p) {
            Some((_, b)) => (Cow::Borrowed(*b), if p.ends_with(".webp") { "image/webp" } else { "font/woff2" }),
            None => return Response::builder().status(StatusCode::NOT_FOUND).body(Cow::Borrowed(&b""[..])).unwrap(),
        },
    };
    Response::builder().header(CONTENT_TYPE, mime).header("Cache-Control", "no-store").body(body).unwrap()
}

fn picture(id: &str) -> Response<Cow<'static, [u8]>> {
    match pictures::open(id) {
        Some((b, mime)) => Response::builder().header(CONTENT_TYPE, mime).header("Cache-Control", "no-store").body(Cow::Owned(b)).unwrap(),
        None => Response::builder().status(StatusCode::NOT_FOUND).body(Cow::Borrowed(&b""[..])).unwrap(),
    }
}

/// Opens a link from the page in the default browser (https only).
fn open_external(url: &str) {
    if url.starts_with("https://") && !url.contains('"') {
        let _ = Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

/// A JSON string literal for evaluate_script.
fn js_str(s: &str) -> String {
    Value::String(s.to_string()).to_string()
}

fn main() {
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);

    // One agentMon at a time: the lock file stays open, unshared, while the app runs.
    let lock = fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).open(dir.join("instance.lock"));
    let Ok(lock) = lock else { return };
    crash::install("agentMon");
    gate::count("widget.starts", 1);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let (update_tx, update_rx) = mpsc::channel::<()>();
    let (action_tx, action_rx) = mpsc::channel::<String>();
    start_scanner(wake_rx, proxy.clone());
    start_live(proxy.clone(), action_rx);
    start_codex_todo();
    start_updater(proxy.clone(), update_rx);
    start_reports();
    let latest = std::sync::Arc::new(std::sync::Mutex::new(dashboard::Latest::default()));
    dashboard::start(latest.clone());

    let state_path = dir.join("window.json");
    let mut state = load_state(&state_path);
    let pinned = state["pinned"].as_bool().unwrap_or(false);

    let mut wb = WindowBuilder::new()
        .with_title("agentMon")
        .with_decorations(false)
        .with_always_on_top(pinned)
        .with_window_icon(app_icon())
        .with_min_inner_size(LogicalSize::new(340.0, 300.0))
        .with_inner_size(LogicalSize::new(440.0, 760.0));
    if let (Some(w), Some(h)) = (state["w"].as_u64(), state["h"].as_u64()) {
        wb = wb.with_inner_size(PhysicalSize::new(w as u32, h as u32));
    }
    if let (Some(x), Some(y)) = (state["x"].as_i64(), state["y"].as_i64()) {
        let (x, y) = (x as i32, y as i32);
        // Only restore a position that is still on a connected monitor.
        let on_screen = event_loop.available_monitors().any(|m| {
            let (p, s) = (m.position(), m.size());
            x + 40 >= p.x && x < p.x + s.width as i32 - 40 && y >= p.y && y < p.y + s.height as i32 - 40
        });
        if on_screen {
            wb = wb.with_position(PhysicalPosition::new(x, y));
        }
    }
    let window = wb.build(&event_loop).expect("agentMon: could not open its window");
    start_cover_watch(window.hwnd() as isize, proxy.clone());

    let mut web_context = WebContext::new(Some(dir.join("webview")));
    let ipc_proxy = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        // A lean WebView2: one renderer, no background networking, sync, updates, extensions or translate.
        // The small heap needs small semi-spaces: once those grow past the room left in the old space, V8 starts a full
        // collection on every frame and never stops (74% of a core).
        .with_additional_browser_args(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,OptimizationHints,MediaRouter,AutofillServerCommunication \
             --disable-background-networking --disable-component-update --disable-sync --disable-default-apps --disable-extensions \
             --no-first-run --renderer-process-limit=1 --disk-cache-size=1048576 --js-flags=--max-old-space-size=64,--max-semi-space-size=8",
        )
        .with_browser_accelerator_keys(false)
        .with_default_context_menus(false)
        .with_background_color((20, 16, 10, 255))
        .with_initialization_script(&format!(
            "window.AGENTMON_APP = true; window.AGENTMON_PINNED = {pinned}; window.AGENTMON_DASH = {}; window.AGENTMON_WEBPUSH = {}; window.AGENTMON_VERSION = {}; window.AGENTMON_REPORTS = {};",
            state["dash"].as_bool().unwrap_or(false),
            dashboard::status(),
            js_str(&update::label()),
            {
                let s = report::settings();
                json!({ "canSend": report::can_send(), "always": s["alwaysCrash"].as_bool().unwrap_or(false), "usage": s["usage"].as_bool().unwrap_or(false) })
            }
        ))
        .with_asynchronous_custom_protocol("agentmon".into(), move |_id, req, answer| match req.uri().path().strip_prefix("/pic/") {
            // Large files from any drive: read off the window's thread.
            Some(id) => {
                let id = id.to_string();
                thread::spawn(move || answer.respond(picture(&id)));
            }
            None => answer.respond(serve(&req)),
        })
        .with_ipc_handler(move |req: Request<String>| {
            let msg = req.body().as_str();
            let ev = match msg {
                "drag" => Some(UserEvent::Drag),
                "min" => Some(UserEvent::Minimize),
                "close" => Some(UserEvent::Close),
                "pin:1" => Some(UserEvent::Pin(true)),
                "pin:0" => Some(UserEvent::Pin(false)),
                "dash:1" => Some(UserEvent::Dash(true)),
                "dash:0" => Some(UserEvent::Dash(false)),
                "resize:n" => Some(UserEvent::Resize(ResizeDirection::North)),
                "resize:s" => Some(UserEvent::Resize(ResizeDirection::South)),
                "resize:e" => Some(UserEvent::Resize(ResizeDirection::East)),
                "resize:w" => Some(UserEvent::Resize(ResizeDirection::West)),
                "resize:ne" => Some(UserEvent::Resize(ResizeDirection::NorthEast)),
                "resize:nw" => Some(UserEvent::Resize(ResizeDirection::NorthWest)),
                "resize:se" => Some(UserEvent::Resize(ResizeDirection::SouthEast)),
                "resize:sw" => Some(UserEvent::Resize(ResizeDirection::SouthWest)),
                "attention" => Some(UserEvent::Attention),
                "update-check" => {
                    let _ = update_tx.send(());
                    None
                }
                "update-now" => Some(UserEvent::UpdateNow),
                "ready" => Some(UserEvent::Ready),
                "refresh" => {
                    let _ = wake_tx.send(());
                    None
                }
                m if ["cancel:", "move:", "stop:"].iter().any(|a| m.starts_with(*a)) => {
                    let _ = action_tx.send(m.to_string());
                    None
                }
                m if m.starts_with("crash-") || m.starts_with("reports-") || m.starts_with("count:") => {
                    report_action(m, ipc_proxy.clone());
                    None
                }
                m => {
                    if let Some(p) = m.strip_prefix("perf:") {
                        let _ = std::fs::write(gate::dir().join("perf.txt"), p);
                        None
                    } else if let Some(day) = m.strip_prefix("history:") {
                        let (day, p) = (day.to_string(), ipc_proxy.clone());
                        thread::spawn(move || {
                            let _ = p.send_event(UserEvent::History(history::read(&day)));
                        });
                        None
                    } else if let Some(on) = m.strip_prefix("webpush:") {
                        if on != "?" {
                            dashboard::set_push(on == "1");
                        }
                        Some(UserEvent::WebPush(dashboard::status().to_string()))
                    } else if m == "mail" || m == "mail-clear" {
                        let (clear, p) = (m == "mail-clear", ipc_proxy.clone());
                        thread::spawn(move || {
                            if clear {
                                mail::clear();
                            }
                            let alive = |pid: u32, started: u64| live::started_ms(pid) == Some(started);
                            let _ = p.send_event(UserEvent::Mail(mail::overview(alive, 400).to_string()));
                        });
                        None
                    } else if m == "pictures" {
                        let p = ipc_proxy.clone();
                        thread::spawn(move || {
                            let _ = p.send_event(UserEvent::Pictures(pictures::recent(&gate::dir()).to_string()));
                        });
                        None
                    } else if let Some(id) = m.strip_prefix("read:") {
                        let (id, p) = (id.to_string(), ipc_proxy.clone());
                        thread::spawn(move || {
                            let _ = p.send_event(UserEvent::Transcript(transcript::read(&id)));
                        });
                        None
                    } else if let Some(url) = m.strip_prefix("open:") {
                        open_external(url);
                        None
                    } else if let Some(rest) = m.strip_prefix("focus:") {
                        // focus:<pid>|<project folder name>|<session name>
                        let mut parts = rest.splitn(3, '|');
                        let pid = parts.next().unwrap_or("");
                        let (folder, name) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                        pid.parse::<u32>().ok().map(|pid| UserEvent::Focused(focus::focus_session(pid, name, folder)))
                    } else {
                        parse_size(m).map(|(w, h)| UserEvent::Size(w, h))
                    }
                }
            };
            if let Some(ev) = ev {
                let _ = ipc_proxy.send_event(ev);
            }
        })
        .with_url("http://agentmon.localhost/index.html")
        .build(&window)
        .expect("agentMon: could not start WebView2 (is the Microsoft Edge WebView2 Runtime installed?)");

    let mut save_at: Option<Instant> = None;
    let mut lock = Some(lock);
    let mut hidden = false;
    let mut last_live: Option<String> = None;
    let mut last_slow: Option<String> = None;
    event_loop.run(move |event, _, control_flow| {
        let js = |code: String| {
            let _ = webview.evaluate_script(&code);
        };
        match event {
            Event::WindowEvent { event: WindowEvent::Moved(_), .. } => save_at = Some(Instant::now() + SAVE_DELAY),
            Event::WindowEvent { event: WindowEvent::Resized(size), .. } => {
                // Minimized: stop the page from drawing (no animation work while nobody can see it).
                let now_hidden = size.width == 0 || size.height == 0 || window.is_minimized();
                if now_hidden != hidden {
                    hidden = now_hidden;
                    let _ = webview.set_visible(!hidden);
                    // While minimized WebView2 may drop caches and trim its memory.
                    let _ = webview.set_memory_usage_level(if hidden { MemoryUsageLevel::Low } else { MemoryUsageLevel::Normal });
                    if !hidden {
                        if let Some(s) = &last_slow {
                            js(format!("window.agentMonSlow && window.agentMonSlow({s})"));
                        }
                        if let Some(s) = &last_live {
                            js(format!("window.agentMonLive && window.agentMonLive({s})"));
                        }
                    }
                }
                if !hidden {
                    save_at = Some(Instant::now() + SAVE_DELAY);
                }
            }
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                if save_at.take().is_some() {
                    save_state(&state_path, &mut state, &window);
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } | Event::UserEvent(UserEvent::Close) => {
                save_state(&state_path, &mut state, &window);
                // Never leave a build paused behind.
                gate::resume_leftovers();
                *control_flow = ControlFlow::Exit;
                return;
            }
            Event::UserEvent(UserEvent::Drag) => {
                let _ = window.drag_window();
            }
            Event::UserEvent(UserEvent::Resize(d)) => {
                let _ = window.drag_resize_window(d);
            }
            Event::UserEvent(UserEvent::Minimize) => window.set_minimized(true),
            Event::UserEvent(UserEvent::Pin(on)) => {
                window.set_always_on_top(on);
                state["pinned"] = json!(on);
                save_state(&state_path, &mut state, &window);
            }
            Event::UserEvent(UserEvent::Dash(on)) => {
                if state["dash"].as_bool().unwrap_or(false) != on {
                    // Park this mode's place and size, then take the other mode's (a first dashboard fills most of the monitor).
                    let here = json!({ "x": state["x"], "y": state["y"], "w": state["w"], "h": state["h"] });
                    let there = state["other"].take();
                    state["other"] = here;
                    state["dash"] = json!(on);
                    let rect = (there["x"].as_i64(), there["y"].as_i64(), there["w"].as_u64(), there["h"].as_u64());
                    if let (Some(x), Some(y), Some(w), Some(h)) = rect {
                        window.set_inner_size(PhysicalSize::new(w as u32, h as u32));
                        window.set_outer_position(PhysicalPosition::new(x as i32, y as i32));
                    } else if let Some(m) = window.current_monitor() {
                        let (mp, ms) = (m.position(), m.size());
                        let (w, h) = (ms.width * 4 / 5, ms.height * 4 / 5);
                        window.set_inner_size(PhysicalSize::new(w, h));
                        window.set_outer_position(PhysicalPosition::new(mp.x + (ms.width - w) as i32 / 2, mp.y + (ms.height - h) as i32 / 2));
                    }
                    save_state(&state_path, &mut state, &window);
                }
            }
            Event::UserEvent(UserEvent::Size(w, h)) => {
                window.set_inner_size(LogicalSize::new(w, h));
                // Keep the whole window on its monitor after it grows.
                if let (Some(m), Ok(p)) = (window.current_monitor(), window.outer_position()) {
                    let (mp, ms, os) = (m.position(), m.size(), window.outer_size());
                    let x = p.x.min(mp.x + ms.width as i32 - os.width as i32).max(mp.x);
                    let y = p.y.min(mp.y + ms.height as i32 - os.height as i32).max(mp.y);
                    if (x, y) != (p.x, p.y) {
                        window.set_outer_position(PhysicalPosition::new(x, y));
                    }
                }
                save_at = Some(Instant::now() + SAVE_DELAY);
            }
            Event::UserEvent(UserEvent::Mail(s)) => js(format!("window.agentMonMail && window.agentMonMail({s})")),
            Event::UserEvent(UserEvent::Pictures(s)) => js(format!("window.agentMonPictures && window.agentMonPictures({s})")),
            Event::UserEvent(UserEvent::WebPush(s)) => js(format!("window.agentMonWebPush && window.agentMonWebPush({s})")),
            Event::UserEvent(UserEvent::Transcript(r)) => js(format!("window.agentMonTranscript && window.agentMonTranscript({r})")),
            Event::UserEvent(UserEvent::History(h)) => js(format!("window.agentMonHistory && window.agentMonHistory({h})")),
            Event::UserEvent(UserEvent::Live(snapshot)) => {
                latest.lock().unwrap_or_else(|e| e.into_inner()).live = Some(snapshot.clone());
                if !hidden {
                    js(format!("window.agentMonLive && window.agentMonLive({snapshot})"));
                }
                last_live = Some(snapshot);
            }
            Event::UserEvent(UserEvent::Slow(data)) => {
                {
                    let mut l = latest.lock().unwrap_or_else(|e| e.into_inner());
                    l.slow = Some(data.clone());
                    l.slow_rev += 1;
                }
                if !hidden {
                    js(format!("window.agentMonSlow && window.agentMonSlow({data})"));
                }
                last_slow = Some(data);
            }
            Event::UserEvent(UserEvent::Ready) => {
                next_crash(&proxy);
                if let Some(s) = &last_slow {
                    js(format!("window.agentMonSlow && window.agentMonSlow({s})"));
                }
                if let Some(s) = &last_live {
                    js(format!("window.agentMonLive && window.agentMonLive({s})"));
                }
            }
            Event::UserEvent(UserEvent::Note(t)) => js(format!("window.agentMonNote && window.agentMonNote({})", js_str(&t))),
            Event::UserEvent(UserEvent::Crash(c)) => js(format!("window.agentMonCrash && window.agentMonCrash({c})")),
            Event::UserEvent(UserEvent::Covered(c)) => js(format!("window.agentMonCovered && window.agentMonCovered({c})")),
            Event::UserEvent(UserEvent::Focused(ok)) => js(format!("window.agentMonFocused && window.agentMonFocused({ok})")),
            Event::UserEvent(UserEvent::Attention) => {
                if !window.is_focused() {
                    window.request_user_attention(Some(UserAttentionType::Informational));
                }
            }
            Event::UserEvent(UserEvent::UpdateStaged(v)) => js(format!("window.agentMonUpdate && window.agentMonUpdate({}, true)", js_str(&v))),
            Event::UserEvent(UserEvent::UpdateNote(t)) => js(format!("window.agentMonUpdate && window.agentMonUpdate({}, false)", js_str(&t))),
            Event::UserEvent(UserEvent::UpdateNow) => {
                save_state(&state_path, &mut state, &window);
                match update::swap_in() {
                    Ok(exe) => {
                        gate::count("widget.updates", 1);
                        // Let go of the single-instance lock, start the new exe, leave.
                        gate::resume_leftovers();
                        drop(lock.take());
                        let _ = Command::new(exe).spawn();
                        *control_flow = ControlFlow::Exit;
                        return;
                    }
                    Err(e) => js(format!("window.agentMonUpdate && window.agentMonUpdate({}, false)", js_str(&e))),
                }
            }
            _ => {}
        }
        *control_flow = match save_at {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        };
    });
}
