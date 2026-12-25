//! Crash files: a panic in agentMon or agentmon-run leaves one in %LOCALAPPDATA%\agentMon\crashes, and the widget
//! shows it on its next start and asks before anything is sent (report.rs).
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use crate::gate;

const KEEP: usize = 10;

pub fn dir() -> PathBuf {
    gate::dir().join("crashes")
}

/// "0.1.7 (build 36)", or "0.1.7 (dev build)" for a local build that never sends anything.
pub fn version() -> String {
    match option_env!("AGENTMON_BUILD").and_then(|b| b.parse::<u32>().ok()).unwrap_or(0) {
        0 => format!("{} (dev build)", env!("CARGO_PKG_VERSION")),
        b => format!("{} (build {b})", env!("CARGO_PKG_VERSION")),
    }
}

/// Writes a crash file on every panic, then lets the default hook run (the release profile then aborts).
pub fn install(binary: &'static str) {
    let started = Instant::now();
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let p = info.payload();
        let msg = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into());
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let log = format!(
            "{binary} {}\nthread: {thread}\nuptime: {} s\npanic: {msg}\nat: {at}\n\nbacktrace:\n{}\n{}",
            version(),
            started.elapsed().as_secs(),
            std::backtrace::Backtrace::force_capture(),
            gate_tail()
        );
        write(&format!("{binary}: {msg} at {at}"), &log);
        default(info);
    }));
}

fn gate_tail() -> String {
    let Ok(t) = fs::read_to_string(gate::dir().join("gate.log")) else { return String::new() };
    let lines: Vec<&str> = t.lines().collect();
    format!("\ngate.log, last lines:\n{}\n", lines[lines.len().saturating_sub(200)..].join("\n"))
}

fn write(summary: &str, log: &str) {
    let d = dir();
    if fs::create_dir_all(&d).is_err() {
        return;
    }
    let name = format!("{}-{}.json", gate::now_ms(), std::process::id());
    let _ = fs::write(d.join(name), serde_json::json!({ "summary": summary, "log": log }).to_string());
    let mut all = pending();
    while all.len() > KEEP {
        let _ = fs::remove_file(all.remove(0));
    }
}

/// Crash files waiting for the user's answer, oldest first.
pub fn pending() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir())
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect())
        .unwrap_or_default();
    v.sort();
    v
}
