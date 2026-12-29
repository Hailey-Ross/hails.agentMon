//! The build gate: keeps heavy work (builds, tests, games) from piling up on the machine.
//!
//! - `agentmon-run -- <command>` takes a ticket in the queue folder, waits until the gate admits it (first come,
//!   first served, except that an entry waiting only on a lock a running job holds lets later ones past; a slot
//!   free; memory to spare), then runs the command.
//! - Heavy work started any other way still counts against the slots. While the widget runs it pauses such a
//!   build (suspends it) when the machine is full, and resumes it when a slot frees, when the widget closes, or
//!   on the widget's next start. Games are never paused.
//! - One heavy job at a time by default; gate.json "maxSlots" sets another number, or "auto" to scale with the
//!   machine (about one per 8 cores and 16 GB, 1 to 4).
//! - Game mode: while the user plays a game (a program in a game library folder, or one on gate.json "play"),
//!   every running job drops to Idle priority, and gets its own priority back when the game ends. The widget
//!   publishes the game in gaming.json; `--after-game` entries wait while it is there (see `parked`).
//! - Sharing: while two or more jobs run at once, all of them drop to Idle priority; the one left gets its own back.
//!   An exclusive job takes every slot: it waits for an empty machine and nothing starts beside it.
//!
//! Everything lives in %LOCALAPPDATA%\agentMon: queue\*.json (tickets), queue\*.canceled (the user canceled that
//! ticket from the widget), gate.json (settings, optional), gate-paused.json (what the widget paused), gate.log
//! (every ticket removal and why).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetPriorityClass, GetSystemTimes, OpenProcess, OpenThread, QueryFullProcessImageNameW, ResumeThread, SetPriorityClass,
    SuspendThread, TerminateProcess, IDLE_PRIORITY_CLASS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    PROCESS_TERMINATE, THREAD_SUSPEND_RESUME,
};

use crate::live::{started_ms, Proc};

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("agentMon")
}

/// The user's report choices (crash "always send", usage on / off), written by the widget.
pub fn reports_file() -> PathBuf {
    dir().join("reports.json")
}

pub fn usage_file() -> PathBuf {
    dir().join("usage.log")
}

/// Adds to a usage counter, only while the user has usage counts turned on (`*_minutes` counters take seconds).
pub fn count(name: &str, n: u64) {
    use std::io::Write;
    if n == 0 {
        return;
    }
    let on = std::fs::read(reports_file()).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).is_some_and(|v| v["usage"].as_bool() == Some(true));
    if on {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(usage_file()) {
            let _ = f.write_all(format!("{name} {n}\n").as_bytes());
        }
    }
}

/// Settings, with defaults; gate.json may override any of them.
pub struct Config {
    /// Build tools: count as heavy and may be paused when started outside the gate.
    pub builds: Vec<String>,
    /// Games and other heavy apps: count as heavy, never paused.
    pub games: Vec<String>,
    pub max_cpu: f64,
    pub min_free_gb: f64,
    pub max_slots: Option<usize>,
    /// Seconds between two admissions, so the load of the last one shows before the next starts.
    pub ramp_secs: u64,
    pub pause_outsiders: bool,
    /// Games the user plays that are not in a game library folder (see `game_path`): an exe name, or a full exe
    /// path when the same exe also runs from other folders for tests.
    pub play: Vec<String>,
}

impl Config {
    pub fn load() -> Self {
        let v: Value = std::fs::read(dir().join("gate.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let list = |k: &str, d: &[&str]| -> Vec<String> {
            v[k].as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_lowercase())).collect())
                .unwrap_or_else(|| d.iter().map(|s| s.to_string()).collect())
        };
        Config {
            builds: list("builds", &["cargo.exe", "rustc.exe", "msbuild.exe", "cmake.exe", "ninja.exe", "cl.exe", "link.exe", "devenv.exe", "gradle.exe"]),
            games: list("games", &["skate3rust*", "skate3recomp*"]),
            max_cpu: v["maxCpu"].as_f64().unwrap_or(70.0),
            min_free_gb: v["minFreeGb"].as_f64().unwrap_or(6.0),
            // One heavy job at a time unless gate.json says otherwise: a number, or "auto" to scale with the machine.
            max_slots: if v["maxSlots"] == "auto" { None } else { Some(v["maxSlots"].as_u64().unwrap_or(1).max(1) as usize) },
            ramp_secs: v["rampSecs"].as_u64().unwrap_or(10),
            pause_outsiders: v["pauseOutsiders"].as_bool().unwrap_or(true),
            play: list("play", &[]),
        }
    }
}

/// A program running from a game library folder is a game being played (launchers and tools there are not).
pub fn game_path(path: &str) -> bool {
    const LIBRARIES: &[&str] = &["\\steamapps\\common\\", "\\epic games\\", "\\epicgames\\", "\\xboxgames\\", "\\gog games\\", "\\gog galaxy\\games\\",
        "\\riot games\\", "\\ea games\\", "\\ubisoft game launcher\\games\\"];
    const NOT_GAMES: &[&str] = &["\\epic games\\launcher\\", "\\epic games\\epic online services\\", "\\epic games\\directxredist\\", "\\epic games\\ue_",
        "\\steamapps\\common\\steamworks shared\\", "\\steamapps\\common\\steam controller configs\\", "\\riot games\\riot client\\"];
    let p = path.to_lowercase().replace('/', "\\");
    LIBRARIES.iter().any(|d| p.contains(d)) && !NOT_GAMES.iter().any(|d| p.contains(d))
}

fn image_path(pid: u32) -> Option<String> {
    // SAFETY: a query-only handle we close; the buffer outlives the call and its size is passed in.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n) != 0;
        CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

/// Set a process's priority class; returns the one it had (0 when it could not be read or set).
fn set_priority(pid: u32, class: u32) -> u32 {
    // SAFETY: a handle we close; both calls only take that handle.
    unsafe {
        let h = OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return 0;
        }
        let was = GetPriorityClass(h);
        let ok = was != 0 && (was == class || SetPriorityClass(h, class) != 0);
        CloseHandle(h);
        if ok { was } else { 0 }
    }
}

fn matches(name: &str, pats: &[String]) -> bool {
    pats.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == p,
    })
}

pub struct Machine {
    pub cores: usize,
    pub total_gb: f64,
    pub free_gb: f64,
}

pub fn machine() -> Machine {
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    // SAFETY: MEMORYSTATUSEX is plain data with dwLength set as the call requires.
    let (total, free) = unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) != 0 { (m.ullTotalPhys, m.ullAvailPhys) } else { (0, 0) }
    };
    Machine { cores, total_gb: total as f64 / 1e9, free_gb: free as f64 / 1e9 }
}

pub fn slots(cfg: &Config, m: &Machine) -> usize {
    cfg.max_slots.unwrap_or_else(|| (m.cores / 8).min((m.total_gb / 16.0) as usize).clamp(1, 4))
}

/// System CPU load between two samples, in percent.
#[derive(Default)]
pub struct CpuMeter {
    last: Option<(u64, u64)>,
    pub load: f64,
}

impl CpuMeter {
    pub fn sample(&mut self) -> f64 {
        let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        // SAFETY: three FILETIME outputs, plain data.
        let (idle, kernel, user) = unsafe {
            let (mut i, mut k, mut u): (FILETIME, FILETIME, FILETIME) = std::mem::zeroed();
            if GetSystemTimes(&mut i, &mut k, &mut u) == 0 {
                return self.load;
            }
            (ft(i), ft(k), ft(u))
        };
        let busy_total = (kernel + user, idle);
        if let Some((t0, i0)) = self.last {
            let (dt, di) = (busy_total.0.saturating_sub(t0), busy_total.1.saturating_sub(i0));
            if dt > 0 {
                let now = 100.0 * (dt.saturating_sub(di)) as f64 / dt as f64;
                // Smooth over a few seconds so one spike does not open or close the gate.
                self.load = if self.load == 0.0 { now } else { self.load * 0.7 + now * 0.3 };
            }
        }
        self.last = Some(busy_total);
        self.load
    }
}

/// A queue ticket: one `agentmon-run` command or batch, or a hold (a slot reserved for a session's series of
/// commands). `pid` keeps it alive: the runner for a command, the owning Claude session (or shell) for a hold.
#[allow(dead_code)]
#[derive(Clone, Default)]
pub struct Ticket {
    pub path: PathBuf,
    pub pid: u32,
    pub created: u64,
    pub session: String,
    pub cwd: String,
    pub cmd: String,
    pub running: bool,
    pub started: u64,
    /// "run", "batch" or "hold".
    pub kind: String,
    /// Keeps every other job out while it runs (timing-sensitive work).
    pub exclusive: bool,
    /// Resources it uses; two jobs with a lock in common never run at once.
    pub locks: Vec<String>,
    /// When a hold ends on its own (Unix ms; 0 = no end).
    pub expires: u64,
    /// The agentmon-run process waiting for this ticket's turn (for a hold it differs from `pid`). A waiting
    /// ticket whose waiter is gone is dropped, or nothing would ever admit it and it would block the line.
    pub waiter: u32,
    /// Waits while the user plays a game: keeps its place in line without blocking it, and takes the next free
    /// slot once the game ends (see `parked`).
    pub after_game: bool,
    /// When its process tree went quiet (almost no CPU for STALL_MINUTES; Unix ms), 0 while it works.
    pub stalled: u64,
}

/// A waiting after-game ticket during a game: it keeps its place but lets the line move past it.
pub fn parked(t: &Ticket, gaming: bool) -> bool {
    gaming && t.after_game && !t.running
}

fn gaming_file() -> PathBuf {
    dir().join("gaming.json")
}

/// The game the user is playing, as the widget last saw it (none when the widget that wrote it is gone).
#[allow(dead_code)]
pub fn gaming_now() -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(gaming_file()).ok()?).ok()?;
    let pid = v["pid"].as_u64()? as u32;
    if ended(pid) {
        return None;
    }
    v["game"].as_str().map(str::to_string)
}

pub fn queue_dir() -> PathBuf {
    dir().join("queue")
}

/// Whether a process really ended (not just missing from a process list).
fn ended(pid: u32) -> bool {
    // SAFETY: the handle is checked and closed.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code) != 0;
        CloseHandle(h);
        ok && code != 259 // STILL_ACTIVE
    }
}

fn durations_file() -> PathBuf {
    dir().join("durations.json")
}

fn duration_key(cmd: &str) -> String {
    cmd.trim().to_lowercase().chars().take(240).collect()
}

/// Remember how long a command took when it succeeded (its last 5 runs), for estimates.
#[allow(dead_code)]
pub fn record_duration(cmd: &str, secs: u64) {
    let p = durations_file();
    let mut v: Value = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    let Some(map) = v.as_object_mut() else { return };
    let key = duration_key(cmd);
    let mut runs: Vec<u64> = map.get(&key).and_then(|r| r.as_array()).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    runs.push(secs);
    let skip = runs.len().saturating_sub(5);
    map.insert(key, json!(runs[skip..]));
    // Forget the least recent commands past 400.
    while map.len() > 400 {
        let Some(k) = map.keys().next().cloned() else { break };
        map.remove(&k);
    }
    let _ = std::fs::write(&p, v.to_string());
}

/// The usual run time of each command seen before (median of its last successful runs), in seconds.
#[allow(dead_code)]
pub fn durations() -> HashMap<String, u64> {
    let v: Value = std::fs::read(durations_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    v.as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, r)| {
                    let mut a: Vec<u64> = r.as_array()?.iter().filter_map(Value::as_u64).collect();
                    a.sort_unstable();
                    a.get(a.len() / 2).map(|d| (k.clone(), *d))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// When each entry should start and end (Unix ms), from the usual run times: running entries end after their usual
/// time (a hold at its expiry), waiting ones start in line order once a slot, their locks and any exclusive entry
/// allow. None where a command has no history, or waits on one that has none.
#[allow(dead_code)]
pub fn forecast(tickets: &[Ticket], slots: usize, usual: &HashMap<String, u64>, gaming: bool, now: u64) -> HashMap<PathBuf, (Option<u64>, Option<u64>)> {
    let took = |t: &Ticket| usual_ms(t, usual);
    let mut out = HashMap::new();
    // (start, end, locks, exclusive) of what runs or is planned.
    let mut busy: Vec<(u64, Option<u64>, &[String], bool)> = Vec::new();
    let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
    for t in &running {
        let end = running_end(t, usual, now);
        out.insert(t.path.clone(), (Some(t.started), end));
        busy.push((t.started, end, &t.locks, t.exclusive));
    }
    let drain = drain_end(&running, usual, now);
    let mut line: Vec<&Ticket> = tickets.iter().filter(|t| !t.running && !parked(t, gaming)).collect();
    line.sort_by_key(|t| (t.created, t.pid));
    // (entry, planned start, whether it first waits only on a lock), in line order.
    let mut planned: Vec<(&Ticket, Option<u64>, bool)> = Vec::new();
    for t in line {
        let fits = !t.exclusive && fits_before(took(t), drain, now);
        // Not before the entries ahead that hold it up (see holds_up); unknown if one of those is unknown.
        let mut at = Some(now);
        for (a, s, lock_wait) in &planned {
            let holds = if a.exclusive { !fits } else { a.locks.iter().any(|l| t.locks.contains(l)) || !lock_wait };
            if holds {
                at = match (at, s) {
                    (Some(x), Some(y)) => Some(x.max(*y)),
                    _ => None,
                };
            }
        }
        let mut lock_wait = false;
        let mut first = true;
        while let Some(s) = at {
            // Whatever overlaps this entry's whole run (just its start when its length is unknown).
            let until = s + took(t).unwrap_or(1);
            let overlap: Vec<&(u64, Option<u64>, &[String], bool)> = busy.iter().filter(|b| b.0 < until && b.1.is_none_or(|e| e > s)).collect();
            let by_lock = overlap.iter().any(|b| b.2.iter().any(|l| t.locks.contains(l)));
            let by_other = overlap.iter().any(|b| b.3) || (t.exclusive && !overlap.is_empty()) || overlap.len() >= slots;
            if first {
                lock_wait = by_lock && !by_other;
                first = false;
            }
            if !by_lock && !by_other {
                break;
            }
            // The next time something ends; unknown if what blocks has no estimate.
            at = if overlap.iter().any(|b| b.1.is_none()) { None } else { overlap.iter().filter_map(|b| b.1).filter(|e| *e > s).min() };
        }
        let end = at.and_then(|s| took(t).map(|d| s + d));
        out.insert(t.path.clone(), (at, end));
        if let Some(s) = at {
            busy.push((s, end, &t.locks, t.exclusive));
        }
        planned.push((t, at, lock_wait));
    }
    out
}

/// A command's usual run time in ms, if it has run before.
pub fn usual_ms(t: &Ticket, usual: &HashMap<String, u64>) -> Option<u64> {
    usual.get(&duration_key(&t.cmd)).map(|s| s * 1000)
}

/// A job with no past runs that has run this long counts as ending this long from now, so it cannot hold short jobs
/// up for good (an exclusive entry lets past only jobs that end before the running ones do).
pub const UNKNOWN_END_MS: u64 = 15 * 60_000;

/// When a running entry should end: a hold at its expiry, a run after its usual time (at least a minute from now).
fn running_end(t: &Ticket, usual: &HashMap<String, u64>, now: u64) -> Option<u64> {
    if t.kind == "hold" && t.expires > 0 {
        return Some(t.expires);
    }
    match usual_ms(t, usual) {
        Some(d) => Some((t.started + d).max(now + 60_000)),
        None if t.kind != "hold" && now >= t.started + UNKNOWN_END_MS => Some(now + UNKNOWN_END_MS),
        None => None,
    }
}

#[allow(dead_code)]
pub const STALL_MINUTES: usize = 10;
#[allow(dead_code)]
pub const STALL_CPU_MS: u64 = 3_000;

/// A running job's CPU use, sampled once a minute: stalled when its whole process tree used under STALL_CPU_MS in
/// the last STALL_MINUTES (a hung script waiting on a browser, a stuck download).
#[allow(dead_code)]
#[derive(Default)]
pub struct StallWatch {
    last: HashMap<u32, u64>,
    minutes: std::collections::VecDeque<u64>,
}

#[allow(dead_code)]
impl StallWatch {
    /// `cpu`: (pid, CPU ms so far) for each process in the tree now.
    pub fn sample(&mut self, cpu: &[(u32, u64)]) -> bool {
        let used = cpu.iter().map(|(p, ms)| ms.saturating_sub(self.last.get(p).copied().unwrap_or(0))).sum();
        self.last = cpu.iter().copied().collect();
        self.minutes.push_back(used);
        if self.minutes.len() > STALL_MINUTES {
            self.minutes.pop_front();
        }
        self.minutes.len() == STALL_MINUTES && self.minutes.iter().sum::<u64>() < STALL_CPU_MS
    }
}

/// When everything running now should be done (what an exclusive entry waits for); None if nothing runs or one
/// running entry has no estimate.
#[allow(dead_code)]
pub fn drain_end(running: &[&Ticket], usual: &HashMap<String, u64>, now: u64) -> Option<u64> {
    let ends: Option<Vec<u64>> = running.iter().map(|t| running_end(t, usual, now)).collect();
    ends?.into_iter().max()
}

/// Whether a job of `took` ms, started now, should end (with a quarter to spare) before the machine drains, so it
/// can use a free slot while an exclusive entry waits without making that entry start later.
#[allow(dead_code)]
pub fn fits_before(took: Option<u64>, drain: Option<u64>, now: u64) -> bool {
    matches!((took, drain), (Some(d), Some(e)) if now + d + d / 4 <= e)
}

/// Whether `ahead` (earlier in line) keeps `me` from starting first. An entry that waits only because a running job
/// holds one of its locks lets later entries past, unless it shares a lock with `me` (jobs on one resource keep their
/// order). An exclusive entry waiting for the machine to drain lets past only jobs that `fit` (fits_before), so it
/// never starts later because of them.
#[allow(dead_code)]
pub fn holds_up(ahead: &Ticket, me: &Ticket, running: &[&Ticket], fits: bool) -> bool {
    if ahead.exclusive {
        return !fits;
    }
    ahead.locks.iter().any(|l| me.locks.contains(l)) || !running.iter().any(|r| r.locks.iter().any(|l| ahead.locks.contains(l)))
}

/// One line in %LOCALAPPDATA%\agentMon\gate.log (kept under 256 KB, one older file): who removed a ticket and why.
pub fn log(line: &str) {
    use std::io::Write;
    let p = dir().join("gate.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 256 * 1024) {
        let _ = std::fs::rename(&p, dir().join("gate.log.old"));
    }
    // SAFETY: GetLocalTime fills a plain struct.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    let exe = std::env::current_exe().ok().and_then(|e| e.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}-{:02}-{:02} {:02}:{:02}:{:02} {exe}[{}] {line}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, std::process::id());
    }
}

/// The mark the widget leaves next to a ticket it takes out, so its agentmon-run knows the user did it.
fn cancel_mark(ticket: &Path) -> PathBuf {
    ticket.with_extension("canceled")
}

/// Whether the user took this ticket out from the widget (the mark is used up).
#[allow(dead_code)]
pub fn take_cancel(ticket: &Path) -> bool {
    std::fs::remove_file(cancel_mark(ticket)).is_ok()
}

pub fn read_tickets(alive: &HashMap<u32, &Proc>) -> Vec<Ticket> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(queue_dir()) else { return out };
    // A process list without the caller in it is broken (a failed or partial snapshot) and proves nothing ended.
    let trusted = alive.contains_key(&std::process::id());
    let gone = |pid: u32| trusted && !alive.contains_key(&pid) && ended(pid);
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "canceled") {
            // A mark nobody picked up (a released hold has no runner polling it).
            if e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > 600) {
                let _ = std::fs::remove_file(&p);
            }
            continue;
        }
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(v) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        let pid = v["pid"].as_u64().unwrap_or(0) as u32;
        let expires = v["expires"].as_u64().unwrap_or(0);
        let waiter = v["waiter"].as_u64().unwrap_or(0) as u32;
        let waiting = v["state"].as_str() != Some("running");
        let why = if gone(pid) {
            "its process ended"
        } else if expires > 0 && now_ms() > expires {
            "the hold ran out"
        } else if waiting && waiter != 0 && gone(waiter) {
            "its waiting agentmon-run ended"
        } else {
            ""
        };
        if !why.is_empty() {
            let _ = std::fs::remove_file(&p);
            log(&format!("removed {}: {why} ({} processes listed)", e.file_name().to_string_lossy(), alive.len()));
            continue;
        }
        out.push(Ticket {
            path: p,
            pid,
            created: v["created"].as_u64().unwrap_or(0),
            session: v["session"].as_str().unwrap_or("").to_string(),
            cwd: v["cwd"].as_str().unwrap_or("").to_string(),
            cmd: v["cmd"].as_str().unwrap_or("").to_string(),
            running: v["state"].as_str() == Some("running"),
            started: v["started"].as_u64().unwrap_or(0),
            kind: v["kind"].as_str().unwrap_or("run").to_string(),
            exclusive: v["exclusive"].as_bool().unwrap_or(false),
            locks: v["locks"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            expires,
            waiter,
            after_game: v["afterGame"].as_bool().unwrap_or(false),
            stalled: v["stalled"].as_u64().unwrap_or(0),
        });
    }
    out.sort_by_key(|t| (t.created, t.pid));
    out
}

/// A ticket's file name: how the widget names a queue entry to cancel.
pub fn ticket_id(t: &Ticket) -> String {
    t.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[allow(dead_code)]
pub fn write_ticket(t: &Ticket) {
    let v = json!({ "pid": t.pid, "created": t.created, "session": t.session, "cwd": t.cwd, "cmd": t.cmd,
        "state": if t.running { "running" } else { "waiting" }, "started": t.started,
        "kind": t.kind, "exclusive": t.exclusive, "locks": t.locks, "expires": t.expires, "waiter": t.waiter, "afterGame": t.after_game, "stalled": t.stalled });
    let tmp = t.path.with_extension("tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &t.path);
    }
}

/// Heavy work outside the gate: the top-most build-tool process of each tree that is not under a gated runner,
/// and every game. (A build's child compilers belong to their root; one build = one job.)
pub struct Outsider {
    pub pid: u32,
    pub exe: String,
    pub started: u64,
    pub game: bool,
}

pub fn outsiders(procs: &[Proc], cfg: &Config, runners: &HashSet<u32>) -> Vec<Outsider> {
    let parent: HashMap<u32, u32> = procs.iter().map(|p| (p.pid, p.ppid)).collect();
    let by: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let heavy = |p: &Proc| matches(&p.exe, &cfg.builds) || matches(&p.exe, &cfg.games);
    let mut out = Vec::new();
    'next: for p in procs {
        if !heavy(p) || left_behind_node(p, &by, || crate::live::cmdline(p.pid)) || go_tool(p) {
            continue;
        }
        // Skip it when an ancestor is heavy (it is part of that job) or a gated runner (it is that job).
        let mut cur = parent.get(&p.pid).copied().unwrap_or(0);
        let mut hops = 0;
        while cur != 0 && hops < 32 {
            if runners.contains(&cur) {
                continue 'next;
            }
            if let Some(a) = by.get(&cur) {
                if heavy(a) {
                    continue 'next;
                }
            } else {
                break;
            }
            cur = parent.get(&cur).copied().unwrap_or(0);
            hops += 1;
        }
        out.push(Outsider { pid: p.pid, exe: p.exe.clone(), started: started_ms(p.pid).unwrap_or(0), game: matches(&p.exe, &cfg.games) });
    }
    out.sort_by_key(|o| o.started);
    out
}

/// Go's own linker (`<go>\pkg\tool\<os_arch>\link.exe`), not MSVC's: `go list` (gopls, editors) runs it for a
/// moment to read its version. Pausing it hangs the language server, and real Go builds are not gated anyway.
fn go_tool(p: &Proc) -> bool {
    thread_local! {
        // By (pid, start time), so a reused pid is looked up again.
        static SEEN: std::cell::RefCell<HashMap<(u32, Option<u64>), bool>> = std::cell::RefCell::new(HashMap::new());
    }
    p.exe == "link.exe"
        && SEEN.with(|s| {
            let mut s = s.borrow_mut();
            if s.len() > 512 {
                s.clear();
            }
            *s.entry((p.pid, started_ms(p.pid))).or_insert_with(|| image_path(p.pid).is_some_and(|x| is_go_tool(&x)))
        })
}

fn is_go_tool(path: &str) -> bool {
    path.to_ascii_lowercase().replace('/', "\\").contains("\\pkg\\tool\\")
}

/// An MSBuild node that node reuse kept alive after the build that started it ended. It idles until a new build
/// (counted on its own) reuses it, so it is not a job.
fn left_behind_node(p: &Proc, by: &HashMap<u32, &Proc>, cmd: impl FnOnce() -> Option<String>) -> bool {
    thread_local! {
        // Whether each MSBuild (pid, parent) is a worker node: its command line is read once, not every second.
        static NODES: std::cell::RefCell<HashMap<(u32, u32), bool>> = std::cell::RefCell::new(HashMap::new());
    }
    p.exe == "msbuild.exe"
        && by.get(&p.ppid).is_none_or(|_| started_ms(p.ppid) > started_ms(p.pid))
        && NODES.with(|n| {
            let mut n = n.borrow_mut();
            n.retain(|(pid, _), _| by.get(pid).is_some_and(|q| q.exe == "msbuild.exe"));
            *n.entry((p.pid, p.ppid)).or_insert_with(|| cmd().is_some_and(|c| c.to_lowercase().contains("/nodemode:")))
        })
}

/// Every process in the tree under `root`, root first.
pub fn tree(root: u32, procs: &[Proc]) -> Vec<u32> {
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs {
        kids.entry(p.ppid).or_default().push(p.pid);
    }
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() && out.len() < 600 {
        if let Some(k) = kids.get(&out[i]) {
            out.extend(k.iter().copied());
        }
        i += 1;
    }
    out
}

/// Suspend (or resume) every thread of every process in `pids`.
pub fn set_suspended(pids: &[u32], suspend: bool) {
    let want: HashSet<u32> = pids.iter().copied().collect();
    // SAFETY: a thread snapshot we close below; each thread handle is checked and closed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return;
        }
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut e) != 0;
        while ok {
            if want.contains(&e.th32OwnerProcessID) {
                let h = OpenThread(THREAD_SUSPEND_RESUME, 0, e.th32ThreadID);
                if !h.is_null() {
                    if suspend {
                        SuspendThread(h);
                    } else {
                        ResumeThread(h);
                    }
                    CloseHandle(h);
                }
            }
            ok = Thread32Next(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
}

/// The processes under `root` (not `root` itself) that really are its descendants: a child must have started
/// after its parent, or its parent pid is a reused number and it belongs to someone else.
fn descendants(root: u32, procs: &[Proc]) -> Vec<u32> {
    let mut kids: HashMap<u32, Vec<u32>> = HashMap::new();
    for p in procs {
        if p.pid != p.ppid {
            kids.entry(p.ppid).or_default().push(p.pid);
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![(root, started_ms(root).unwrap_or(0))];
    while let Some((pid, born)) = stack.pop() {
        for &k in kids.get(&pid).map(Vec::as_slice).unwrap_or(&[]) {
            let kb = started_ms(k).unwrap_or(0);
            if kb >= born && out.len() < 600 && !out.contains(&k) {
                out.push(k);
                stack.push((k, kb));
            }
        }
    }
    out
}

fn terminate(pids: &[u32]) {
    for &pid in pids {
        // SAFETY: the handle is checked and closed.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }
}

/// The user canceled a queue entry from the widget. `id` is the ticket's file name. A waiting entry leaves the
/// line (its agentmon-run sees the ticket gone and exits 4); a running command or batch is stopped (everything
/// under its runner ends, the runner reports the cancel and exits 4); a running hold is released.
pub fn cancel(id: &str, procs: &[Proc]) -> Result<String, String> {
    if id.is_empty() || id.contains(['/', '\\']) || id.contains("..") || !id.ends_with(".json") {
        return Err("not a queue entry".into());
    }
    let alive: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let tickets = read_tickets(&alive);
    let t = tickets.iter().find(|t| ticket_id(t) == id).ok_or("that entry already left the queue")?;
    let _ = std::fs::write(cancel_mark(&t.path), "");
    if let Err(e) = std::fs::remove_file(&t.path) {
        let _ = std::fs::remove_file(cancel_mark(&t.path));
        return Err(format!("could not remove it: {e}"));
    }
    log(&format!("removed {id}: canceled by the user from the widget"));
    let who = if t.session.is_empty() { "the job".to_string() } else { t.session.clone() };
    Ok(match (t.running, t.kind.as_str()) {
        (false, _) => format!("Canceled {who}'s queued {}", if t.kind == "hold" { "hold" } else { "command" }),
        (true, "hold") => format!("Released {who}'s reserved slot"),
        (true, _) => {
            terminate(&descendants(t.pid, procs));
            format!("Stopped {who}'s {}", if t.kind == "batch" { "batch" } else { "command" })
        }
    })
}

pub fn paused_file() -> PathBuf {
    dir().join("gate-paused.json")
}

/// What the widget paused: root pid -> (the pids it suspended, when).
pub fn read_paused(path: &Path) -> HashMap<u32, (Vec<u32>, u64)> {
    let v: Value = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    let mut out = HashMap::new();
    if let Some(a) = v.as_array() {
        for e in a {
            let root = e["root"].as_u64().unwrap_or(0) as u32;
            let pids = e["pids"].as_array().map(|x| x.iter().filter_map(|p| p.as_u64().map(|p| p as u32)).collect()).unwrap_or_default();
            out.insert(root, (pids, e["at"].as_u64().unwrap_or(0)));
        }
    }
    out
}

pub fn write_paused(path: &Path, paused: &HashMap<u32, (Vec<u32>, u64)>) {
    let v: Vec<Value> = paused.iter().map(|(r, (p, at))| json!({ "root": r, "pids": p, "at": at })).collect();
    let _ = std::fs::write(path, Value::Array(v).to_string());
}

/// Resume everything a previous widget paused (it closed or crashed before it could).
pub fn resume_leftovers() {
    let path = paused_file();
    let paused = read_paused(&path);
    for (pids, _) in paused.values() {
        set_suspended(pids, false);
    }
    let _ = std::fs::remove_file(path);
}

/// Whether one more job may start now, given what already runs: a free slot, enough memory, and the last start
/// settled. CPU load does not keep a second job out; jobs sharing the machine drop to Idle instead (see `lowering`).
pub fn room(cfg: &Config, m: &Machine, jobs: usize, last_admit: u64, now: u64) -> bool {
    if jobs == 0 {
        return true;
    }
    jobs < slots(cfg, m) && m.free_gb >= cfg.min_free_gb && now.saturating_sub(last_admit) >= cfg.ramp_secs * 1000
}

/// Whether `me` (first in line) may start: nothing exclusive running; if `me` is exclusive, nothing at all
/// running (it takes every slot); no running ticket sharing one of its locks; and room on the machine.
#[allow(dead_code)]
pub fn admissible(me: &Ticket, tickets: &[Ticket], cfg: &Config, m: &Machine, jobs: usize, last: u64, now: u64) -> bool {
    let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running && t.path != me.path).collect();
    if running.iter().any(|t| t.exclusive) {
        return false;
    }
    if me.exclusive {
        return jobs == 0;
    }
    if running.iter().any(|t| t.locks.iter().any(|l| me.locks.contains(l))) {
        return false;
    }
    room(cfg, m, jobs, last, now)
}

/// Whether hold `t` covers a command from `owner` run under `session`. Sub-agents run inside their parent's
/// claude.exe, so the owner alone cannot tell two agents of one session apart: a hold taken with a session name
/// covers only commands with that same name. A hold without a name covers everything its owner runs.
#[allow(dead_code)]
pub fn hold_covers(t: &Ticket, owner: u32, session: &str) -> bool {
    t.kind == "hold" && t.pid == owner && (t.session.is_empty() || t.session == session)
}

/// The process that owns a command run from `pid`: the nearest Claude Code session above it (so a hold covers
/// everything that session runs), else the shell that started it.
#[allow(dead_code)]
pub fn owner_of(pid: u32, procs: &[Proc]) -> u32 {
    let by: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let first_parent = by.get(&pid).map(|p| p.ppid).unwrap_or(0);
    let mut cur = first_parent;
    for _ in 0..32 {
        let Some(p) = by.get(&cur) else { break };
        if p.exe == "claude.exe" {
            return cur;
        }
        cur = p.ppid;
    }
    first_parent
}

/// The running gate job that `pid` was started from, if any: a gate command inside a gate job runs in its
/// parent's slot, since waiting in line behind its own parent would never end.
#[allow(dead_code)]
pub fn nested_in<'a>(pid: u32, procs: &[Proc], tickets: &'a [Ticket]) -> Option<&'a Ticket> {
    let by: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut cur = by.get(&pid)?.ppid;
    for _ in 0..32 {
        if let Some(t) = tickets.iter().find(|t| t.running && t.kind != "hold" && t.pid == cur) {
            return Some(t);
        }
        cur = by.get(&cur)?.ppid;
    }
    None
}

/// CPU per process of `root`'s tree, leaving out agentmon-run: a gate command waiting in line inside a job
/// polls the queue, and must not make a job that only waits look busy.
#[allow(dead_code)]
pub fn tree_cpu(root: u32, procs: &[Proc], cpu_ms: impl Fn(u32) -> Option<u64>) -> Vec<(u32, u64)> {
    let gate: HashSet<u32> = procs.iter().filter(|p| p.exe == "agentmon-run.exe").map(|p| p.pid).collect();
    tree(root, procs).into_iter().filter(|p| !gate.contains(p)).filter_map(|p| cpu_ms(p).map(|ms| (p, ms))).collect()
}

pub fn last_admit_file() -> PathBuf {
    dir().join("gate-last-admit")
}

pub fn last_admit() -> u64 {
    std::fs::read_to_string(last_admit_file()).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// The widget's side of the gate: watches the machine every second, pauses builds started outside the gate
/// while the machine is full, resumes them in order when room frees up, and reports the queue for the page.
pub struct Keeper {
    cfg: Config,
    cfg_read: u64,
    cpu: CpuMeter,
    paused: HashMap<u32, (Vec<u32>, u64)>,
    /// Builds resumed once are never paused again (no flip-flopping a build in and out).
    released: HashSet<u32>,
    /// Which processes are games (by pid and exe, looked up once each).
    games_seen: HashMap<(u32, String), bool>,
    /// Jobs lowered to Idle while a game runs: pid -> the priority class it had.
    lowered: HashMap<u32, u32>,
    /// The game last published in gaming.json.
    gaming: Option<String>,
    /// Usage counts: milliseconds of game mode and of shared slots not yet written, and the last tick.
    usage: (u64, u64, u64),
}

impl Keeper {
    pub fn new() -> Self {
        resume_leftovers();
        Keeper { cfg: Config::load(), cfg_read: now_ms(), cpu: CpuMeter::default(), paused: HashMap::new(), released: HashSet::new(),
            games_seen: HashMap::new(), lowered: HashMap::new(), gaming: None, usage: (0, 0, now_ms()) }
    }

    /// Resume everything this keeper paused and give lowered jobs their priority back (the widget is closing).
    pub fn release_all(&mut self) {
        for (pids, _) in self.paused.values() {
            set_suspended(pids, false);
        }
        self.paused.clear();
        let _ = std::fs::remove_file(paused_file());
        self.restore_priorities();
        let _ = std::fs::remove_file(gaming_file());
        self.gaming = None;
    }

    fn restore_priorities(&mut self) {
        for (&pid, &class) in &self.lowered {
            if class != 0 {
                set_priority(pid, class);
            }
        }
        self.lowered.clear();
    }

    /// The game the user is playing, if any.
    fn playing(&mut self, procs: &[Proc]) -> Option<String> {
        let alive: HashSet<(u32, &str)> = procs.iter().map(|p| (p.pid, p.exe.as_str())).collect();
        self.games_seen.retain(|(pid, exe), _| alive.contains(&(*pid, exe.as_str())));
        let (paths, names): (Vec<String>, Vec<String>) = self.cfg.play.iter().map(|s| s.replace('/', "\\")).partition(|s| s.contains('\\'));
        let mut found = None;
        for p in procs {
            let key = (p.pid, p.exe.clone());
            let game = *self.games_seen.entry(key).or_insert_with(|| {
                matches(&p.exe, &names)
                    || image_path(p.pid).is_some_and(|x| game_path(&x) || paths.contains(&x.to_lowercase().replace('/', "\\")))
            });
            if game && found.is_none() {
                found = Some(p.exe.trim_end_matches(".exe").to_string());
            }
        }
        found
    }

    /// Jobs drop to Idle while a game runs, or while two or more jobs share the machine; each gets back the
    /// priority it had once that ends. A hold's own agent session is never lowered, only the commands it runs.
    fn lowering(&mut self, procs: &[Proc], tickets: &[Ticket], outs: &[Outsider]) -> Option<String> {
        let alive: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
        self.lowered.retain(|pid, _| alive.contains(pid));
        let game = self.playing(procs);
        // agentmon-run reads this to hold --after-game entries until the game ends.
        if game != self.gaming {
            match &game {
                Some(g) => { let _ = std::fs::write(gaming_file(), json!({ "game": g, "pid": std::process::id() }).to_string()); }
                None => { let _ = std::fs::remove_file(gaming_file()); }
            }
            self.gaming = game.clone();
        }
        let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
        let outs: Vec<&Outsider> = outs.iter().filter(|o| !o.game && !self.paused.contains_key(&o.pid)).collect();
        let shared = running.len() + outs.len() >= 2;
        self.tally(game.is_some(), shared);
        let mut roots: Vec<u32> = Vec::new();
        if game.is_some() || shared {
            for t in &running {
                if t.kind == "hold" {
                    roots.extend(procs.iter().filter(|p| p.exe == "agentmon-run.exe" && owner_of(p.pid, procs) == t.pid).map(|p| p.pid));
                } else {
                    roots.push(t.pid);
                }
            }
            roots.extend(outs.iter().map(|o| o.pid));
        }
        let mut want: HashSet<u32> = HashSet::new();
        for r in roots {
            want.insert(r);
            want.extend(descendants(r, procs));
        }
        let was_lowered = !self.lowered.is_empty();
        let back: Vec<u32> = self.lowered.keys().copied().filter(|p| !want.contains(p)).collect();
        for pid in back {
            if let Some(class) = self.lowered.remove(&pid) {
                if class != 0 {
                    set_priority(pid, class);
                }
            }
        }
        for &pid in &want {
            if !self.lowered.contains_key(&pid) {
                self.lowered.insert(pid, set_priority(pid, IDLE_PRIORITY_CLASS));
            }
        }
        match (&game, was_lowered, !self.lowered.is_empty()) {
            (Some(g), false, true) => log(&format!("{g} is running: jobs drop to Idle priority")),
            (None, false, true) => log("two jobs share the machine: both drop to Idle priority"),
            (_, true, false) => log("jobs back to their own priority"),
            _ => {}
        }
        game
    }

    /// Time in game mode and with shared slots, added to the usage counts about once a minute.
    fn tally(&mut self, gaming: bool, shared: bool) {
        let now = now_ms();
        let step = now.saturating_sub(self.usage.2).min(10_000);
        self.usage.2 = now;
        if gaming {
            self.usage.0 += step;
        }
        if shared {
            self.usage.1 += step;
        }
        if self.usage.0 + self.usage.1 >= 60_000 || (!gaming && !shared && self.usage.0 + self.usage.1 >= 1000) {
            count("gate.game_minutes", self.usage.0 / 1000);
            count("gate.shared_minutes", self.usage.1 / 1000);
            self.usage.0 %= 1000;
            self.usage.1 %= 1000;
        }
    }

    /// The user stopped a build started outside the gate: a build tool's whole tree, never a game.
    pub fn stop_outsider(&mut self, pid: u32, procs: &[Proc]) -> Result<String, String> {
        let alive: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        let runners: HashSet<u32> = read_tickets(&alive).iter().map(|t| t.pid).collect();
        let o = outsiders(procs, &self.cfg, &runners).into_iter().find(|o| o.pid == pid && !o.game).ok_or("that build is no longer running")?;
        let mut pids = descendants(pid, procs);
        pids.push(pid);
        // A paused build is resumed first so it can end.
        if let Some((old, _)) = self.paused.remove(&pid) {
            set_suspended(&old, false);
            if self.paused.is_empty() {
                let _ = std::fs::remove_file(paused_file());
            } else {
                write_paused(&paused_file(), &self.paused);
            }
        }
        set_suspended(&pids, false);
        terminate(&pids);
        Ok(format!("Stopped {}", o.exe.trim_end_matches(".exe")))
    }

    pub fn tick(&mut self, procs: &[Proc]) -> Value {
        let now = now_ms();
        if now - self.cfg_read > 30_000 {
            let cfg = Config::load();
            // A game added to "play" while it already runs is checked again.
            if cfg.play != self.cfg.play {
                self.games_seen.clear();
            }
            self.cfg = cfg;
            self.cfg_read = now;
        }
        let load = self.cpu.sample();
        let m = machine();
        let cap = slots(&self.cfg, &m);
        let alive: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        let tickets = read_tickets(&alive);
        let runners: HashSet<u32> = tickets.iter().map(|t| t.pid).collect();
        let outs = outsiders(procs, &self.cfg, &runners);
        let mut changed = false;
        let before = self.paused.len();
        self.paused.retain(|root, _| alive.contains_key(root));
        self.released.retain(|root| alive.contains_key(root));
        // A paused process that no longer counts as a build (an MSBuild node left behind) is resumed.
        self.paused.retain(|root, (pids, _)| {
            let keep = outs.iter().any(|o| o.pid == *root);
            if !keep {
                set_suspended(pids, false);
            }
            keep
        });
        changed |= before != self.paused.len();

        let running_tickets = tickets.iter().filter(|t| t.running).count();
        // An exclusive job or hold keeps the machine to itself: no outside build fits next to it.
        let exclusive = tickets.iter().any(|t| t.running && t.exclusive);
        if self.cfg.pause_outsiders {
            // Pause: in start order, an outside build that does not fit next to what started before it.
            let mut jobs = running_tickets;
            for o in &outs {
                if self.paused.contains_key(&o.pid) {
                    continue;
                }
                // A build resumed once keeps running (it counts, but is never paused again).
                if self.released.contains(&o.pid) {
                    jobs += 1;
                    continue;
                }
                let fits = !exclusive && (jobs == 0 || (jobs < cap && load < self.cfg.max_cpu + 15.0 && m.free_gb >= self.cfg.min_free_gb * 0.75));
                if fits || o.game {
                    jobs += 1;
                } else {
                    let pids = tree(o.pid, procs);
                    set_suspended(&pids, true);
                    self.paused.insert(o.pid, (pids, now));
                    changed = true;
                }
            }
            // Resume: the longest-paused build first, once there is room and no queued ticket was there before it.
            let active = running_tickets + outs.iter().filter(|o| !self.paused.contains_key(&o.pid)).count();
            if let Some((&root, &(_, at))) = self.paused.iter().min_by_key(|(_, (_, at))| *at) {
                let gaming = self.gaming.is_some();
                let ticket_first = tickets.iter().any(|t| !t.running && !parked(t, gaming) && t.created < at);
                // A pause never lasts more than 20 minutes, whatever else is running.
                let overdue = now.saturating_sub(at) > 20 * 60_000;
                if overdue || (!ticket_first && room(&self.cfg, &m, active, last_admit(), now)) {
                    let pids = tree(root, procs);
                    set_suspended(&pids, false);
                    self.released.insert(root);
                    if let Some((old, _)) = self.paused.remove(&root) {
                        set_suspended(&old, false);
                    }
                    let _ = std::fs::write(last_admit_file(), now.to_string());
                    changed = true;
                }
            }
        } else if !self.paused.is_empty() {
            self.release_all();
            changed = true;
        }
        if changed {
            if self.paused.is_empty() {
                let _ = std::fs::remove_file(paused_file());
            } else {
                write_paused(&paused_file(), &self.paused);
            }
        }

        let gaming = self.lowering(procs, &tickets, &outs);

        let jobs: Vec<Value> = tickets
            .iter()
            .filter(|t| t.running)
            .map(|t| json!({ "id": ticket_id(t), "pid": t.pid, "gated": true, "session": t.session, "cmd": t.cmd, "started": t.started,
                "kind": t.kind, "exclusive": t.exclusive, "locks": t.locks, "expires": t.expires, "stalled": t.stalled }))
            .chain(outs.iter().map(|o| {
                json!({ "pid": o.pid, "gated": false, "exe": o.exe.trim_end_matches(".exe"), "started": o.started, "game": o.game,
                    "paused": self.paused.get(&o.pid).map(|(_, at)| *at) })
            }))
            .collect();
        let waiting: Vec<Value> = tickets
            .iter()
            .filter(|t| !t.running)
            .map(|t| json!({ "id": ticket_id(t), "pid": t.pid, "session": t.session, "cmd": t.cmd, "created": t.created, "kind": t.kind, "exclusive": t.exclusive, "locks": t.locks,
                "afterGame": t.after_game }))
            .collect();
        // Agents that checked in with `agentmon-run checkin` in the last day, newest first (minutes ago, rounded to 5
        // so the page only redraws when it moved).
        let seen: Value = std::fs::read(dir().join("checkins.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let mut checkins: Vec<(String, u64)> = seen.as_object().map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), now.saturating_sub(v.as_u64()?) / 60_000))).collect()).unwrap_or_default();
        checkins.retain(|(_, mins)| *mins < 24 * 60);
        checkins.sort_by_key(|(_, mins)| *mins);
        let checkins: Vec<Value> = checkins.iter().map(|(s, mins)| json!({ "session": s, "mins": mins / 5 * 5 })).collect();
        json!({
            "checkins": checkins,
            // Rounded so the page only redraws when something worth seeing moved.
            "cpu": (load / 5.0).round() * 5.0, "freeGb": (m.free_gb * 2.0).round() / 2.0, "totalGb": m.total_gb.round(),
            "cores": m.cores, "slots": cap, "maxCpu": self.cfg.max_cpu, "minFreeGb": self.cfg.min_free_gb,
            "pausing": self.cfg.pause_outsiders, "jobs": jobs, "waiting": waiting, "gaming": gaming,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config { builds: vec!["cargo.exe".into()], games: vec!["skate3rust*".into()], max_cpu: 70.0, min_free_gb: 6.0, max_slots: Some(2), ramp_secs: 30, pause_outsiders: true, play: vec![] }
    }

    #[test]
    fn an_after_game_entry_steps_aside_only_while_a_game_runs() {
        let t = Ticket { after_game: true, ..Default::default() };
        assert!(parked(&t, true));
        assert!(!parked(&t, false));
        assert!(!parked(&Ticket { after_game: true, running: true, ..Default::default() }, true));
        assert!(!parked(&Ticket::default(), true));
    }

    #[test]
    fn games_are_found_by_their_library_folder() {
        assert!(game_path(r"K:\SteamLibrary\steamapps\common\rocketleague\Binaries\Win64\RocketLeague.exe"));
        assert!(game_path(r"I:\EpicGames/Satisfactory/FactoryGameEGS.exe"));
        assert!(game_path(r"C:\XboxGames\Forza\Content\forza.exe"));
        assert!(!game_path(r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe"));
        assert!(!game_path(r"D:\Epic Games\UE_5.4\Engine\Binaries\Win64\UnrealEditor.exe"));
        assert!(!game_path(r"C:\Program Files (x86)\Steam\steam.exe"));
        assert!(!game_path(r"K:\VS-Code Output\agentMon\main\release\agentmon.exe"));
    }

    #[test]
    fn an_empty_machine_always_takes_a_job() {
        let m = Machine { cores: 4, total_gb: 8.0, free_gb: 1.0 };
        assert!(room(&cfg(), &m, 0, 0, 1));
    }

    #[test]
    fn a_second_job_needs_a_slot_memory_and_the_ramp_not_idle_cpu() {
        let m = Machine { cores: 32, total_gb: 64.0, free_gb: 20.0 };
        let now = 1_000_000;
        assert!(room(&cfg(), &m, 1, now - 31_000, now));
        assert!(!room(&cfg(), &m, 2, now - 31_000, now), "slots full");
        assert!(!room(&cfg(), &m, 1, now - 5_000, now), "still ramping");
        let low = Machine { free_gb: 3.0, ..m };
        assert!(!room(&cfg(), &low, 1, now - 31_000, now), "memory short");
    }

    #[test]
    fn the_forecast_follows_slots_locks_and_exclusive_runs() {
        let now = 1_000_000_000u64;
        let t = |name: &str, cmd: &str, running: bool, started: u64, created: u64, exclusive: bool, locks: &[&str]| Ticket {
            path: PathBuf::from(name), cmd: cmd.into(), running, started, created, exclusive, kind: "run".into(),
            locks: locks.iter().map(|s| s.to_string()).collect(), ..Default::default()
        };
        let usual: HashMap<String, u64> = [("build", 600), ("test", 120), ("game", 900)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
        let tickets = vec![
            // Running for 4 of its usual 10 minutes, in folder a.
            t("run", "build", true, now - 240_000, now - 300_000, false, &["a"]),
            // Same folder: waits for it (6 min). Another folder: starts now.
            t("same", "test", false, 0, now - 200_000, false, &["a"]),
            t("other", "test", false, 0, now - 100_000, false, &["b"]),
            // Exclusive: waits until everything before it is done, then holds the machine 15 min.
            t("excl", "game", false, 0, now - 50_000, true, &["c"]),
            // Behind it: short enough to finish before the build does, so it runs while the exclusive one waits.
            // Unknown command: after the exclusive run, no estimate.
            t("after", "test", false, 0, now - 40_000, false, &["d"]),
            t("unknown", "mystery", false, 0, now - 30_000, false, &["e"]),
        ];
        let f = forecast(&tickets, 3, &usual, false, now);
        assert_eq!(f[&PathBuf::from("run")].1, Some(now + 360_000));
        assert_eq!(f[&PathBuf::from("same")].0, Some(now + 360_000));
        // "same" waits only on its lock, so "other" goes past it and starts now.
        assert_eq!(f[&PathBuf::from("other")].0, Some(now));
        assert_eq!(f[&PathBuf::from("excl")].0, Some(now + 480_000));
        assert_eq!(f[&PathBuf::from("after")].0, Some(now));
        assert_eq!(f[&PathBuf::from("unknown")], (Some(now + 1_380_000), None));
    }

    #[test]
    fn gos_linker_is_not_an_outside_build() {
        assert!(is_go_tool(r"C:\Users\x\go\pkg\mod\golang.org\toolchain@v0.0.1-go1.26.5.windows-amd64\pkg\tool\windows_amd64\link.exe"));
        assert!(is_go_tool(r"C:\Program Files\Go\pkg\tool\windows_amd64\link.exe"));
        assert!(!is_go_tool(r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64\link.exe"));
    }

    #[test]
    fn entries_go_past_one_that_waits_on_a_lock() {
        let t = |name: &str, running: bool, exclusive: bool, locks: &[&str]| Ticket {
            path: PathBuf::from(name), running, exclusive, locks: locks.iter().map(|s| s.to_string()).collect(), ..Default::default()
        };
        let run = t("run", true, false, &["repo-a"]);
        let running = [&run];
        let me = t("me", false, false, &["repo-b"]);
        // Waiting on repo-a, which a running job holds: me goes past it.
        assert!(!holds_up(&t("a", false, false, &["repo-a"]), &me, &running, false));
        // Waiting for a slot, not a lock: it keeps its place.
        assert!(holds_up(&t("c", false, false, &["repo-c"]), &me, &running, false));
        // An exclusive entry is not passed by a job that does not fit before the drain, nor one that shares a lock.
        assert!(holds_up(&t("x", false, true, &["repo-a"]), &me, &running, false));
        assert!(holds_up(&t("ab", false, false, &["repo-a", "repo-b"]), &me, &running, false));
        // A job that fits before the machine drains goes past a waiting exclusive entry.
        assert!(!holds_up(&t("x", false, true, &["repo-a"]), &me, &running, true));
    }

    #[test]
    fn only_jobs_that_end_before_the_drain_go_past_an_exclusive_entry() {
        let now = 1_000_000_000u64;
        let usual: HashMap<String, u64> = [("build", 600), ("test", 60)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
        let running = Ticket { path: PathBuf::from("r"), cmd: "build".into(), running: true, started: now - 300_000, kind: "run".into(), ..Default::default() };
        // The build should end in 5 minutes.
        let drain = drain_end(&[&running], &usual, now);
        assert_eq!(drain, Some(now + 300_000));
        assert!(fits_before(Some(60_000), drain, now));
        assert!(!fits_before(Some(280_000), drain, now), "needs a quarter to spare");
        assert!(!fits_before(None, drain, now), "no history, no guess");
        assert!(!fits_before(Some(60_000), None, now), "nothing running: the exclusive entry starts");
        let unknown = Ticket { cmd: "mystery".into(), running: true, started: now, kind: "run".into(), ..Default::default() };
        assert_eq!(drain_end(&[&running, &unknown], &usual, now), None);
    }

    #[test]
    fn exclusive_jobs_and_locks_take_turns() {
        let m = Machine { cores: 32, total_gb: 64.0, free_gb: 30.0 };
        let now = 10_000_000;
        let t = |name: &str, running: bool, exclusive: bool, locks: &[&str]| Ticket {
            path: PathBuf::from(name), running, exclusive, locks: locks.iter().map(|s| s.to_string()).collect(), ..Default::default()
        };
        let me = t("me", false, false, &["repo-a"]);
        // A plain job next to another plain job: room decides.
        assert!(admissible(&me, &[t("x", true, false, &[])], &cfg(), &m, 1, 0, now));
        // Not next to an exclusive one.
        assert!(!admissible(&me, &[t("x", true, true, &[])], &cfg(), &m, 1, 0, now));
        // Not next to a job holding the same lock, even with room.
        assert!(!admissible(&me, &[t("x", true, false, &["repo-a"])], &cfg(), &m, 1, 0, now));
        assert!(admissible(&me, &[t("x", true, false, &["repo-b"])], &cfg(), &m, 1, 0, now));
        // An exclusive job waits for an empty machine.
        let ex = t("ex", false, true, &[]);
        assert!(!admissible(&ex, &[t("x", true, false, &[])], &cfg(), &m, 1, 0, now));
        assert!(admissible(&ex, &[], &cfg(), &m, 0, 0, now));
        // With two slots, nothing joins a running exclusive job, not even when a slot looks free.
        assert!(!admissible(&t("y", false, false, &[]), &[t("ex", true, true, &[])], &cfg(), &m, 1, 0, now));
    }

    #[test]
    fn a_hold_covers_only_its_own_agent() {
        let hold = |session: &str| Ticket { kind: "hold".into(), pid: 7, session: session.into(), ..Default::default() };
        let named = hold("nativeMons speed");
        assert!(hold_covers(&named, 7, "nativeMons speed"));
        // Another agent of the same Claude session (same claude.exe) waits its turn.
        assert!(!hold_covers(&named, 7, "nativeMons recompile"));
        assert!(!hold_covers(&named, 7, ""));
        assert!(!hold_covers(&named, 8, "nativeMons speed"));
        // An unnamed hold covers its whole owner, as before.
        assert!(hold_covers(&hold(""), 7, "anything"));
        let run = Ticket { kind: "run".into(), pid: 7, ..Default::default() };
        assert!(!hold_covers(&run, 7, ""));
    }

    #[test]
    fn only_a_process_that_really_ended_counts_as_gone() {
        assert!(!ended(std::process::id()));
        let mut c = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        // The handle `c` still holds keeps the pid from being reused; the process has ended.
        assert!(ended(pid));
        assert!(!ended(4)); // System: not openable by us, never taken for gone
    }

    #[test]
    fn cancel_takes_only_a_ticket_name() {
        for bad in ["", "..\\gate.json", "x/y.json", "a\\b.json", "123-4.tmp", "..json"] {
            // Rejected before the queue is read (reading it with no live processes would drop every real ticket).
            assert_eq!(cancel(bad, &[]).unwrap_err(), "not a queue entry", "{bad}");
        }
    }

    #[test]
    fn a_runners_tree_is_found_without_the_runner() {
        let p = |pid, ppid, exe: &str| Proc { pid, ppid, exe: exe.into() };
        let procs = vec![p(30, 1, "agentmon-run.exe"), p(31, 30, "cmd.exe"), p(32, 31, "cargo.exe"), p(40, 1, "other.exe")];
        let mut d = descendants(30, &procs);
        d.sort();
        assert_eq!(d, vec![31, 32]);
    }

    #[test]
    fn stopping_ends_the_whole_tree() {
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("cmd").args(["/C", "ping -n 30 127.0.0.1 >nul"]).creation_flags(0x0800_0000).spawn().unwrap();
        let root = child.id();
        // Wait for ping to start (slower while other tests run beside this one).
        let mut tries = 0;
        let (procs, kids) = loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let procs = crate::live::processes();
            let kids = descendants(root, &procs);
            tries += 1;
            if tries >= 40 || kids.iter().any(|k| procs.iter().any(|p| p.pid == *k && p.exe == "ping.exe")) {
                break (procs, kids);
            }
        };
        assert!(kids.iter().any(|k| procs.iter().any(|p| p.pid == *k && p.exe == "ping.exe")), "{kids:?}");
        terminate(&kids);
        terminate(&[root]);
        let began = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(began.elapsed().as_secs() < 5, "cmd still running");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        let after = crate::live::processes();
        assert!(!kids.iter().any(|k| after.iter().any(|p| p.pid == *k && p.exe == "ping.exe")), "ping survived");
    }

    #[test]
    fn slots_scale_with_cores_and_memory() {
        let c = Config { max_slots: None, ..cfg() };
        assert_eq!(slots(&c, &Machine { cores: 8, total_gb: 16.0, free_gb: 8.0 }), 1);
        assert_eq!(slots(&c, &Machine { cores: 32, total_gb: 64.0, free_gb: 8.0 }), 4);
        assert_eq!(slots(&c, &Machine { cores: 24, total_gb: 32.0, free_gb: 8.0 }), 2);
        assert_eq!(slots(&c, &Machine { cores: 4, total_gb: 8.0, free_gb: 4.0 }), 1);
    }

    #[test]
    fn a_builds_compilers_are_part_of_its_job() {
        let p = |pid, ppid, exe: &str| Proc { pid, ppid, exe: exe.into() };
        let procs = vec![p(1, 0, "explorer.exe"), p(10, 1, "powershell.exe"), p(11, 10, "cargo.exe"), p(12, 11, "rustc.exe"), p(20, 1, "skate3rust.exe"), p(30, 1, "agentmon-run.exe"), p(31, 30, "cargo.exe")];
        let c = Config { builds: vec!["cargo.exe".into(), "rustc.exe".into()], ..cfg() };
        let runners: HashSet<u32> = [30].into_iter().collect();
        let o: Vec<u32> = outsiders(&procs, &c, &runners).iter().map(|o| o.pid).collect();
        assert!(o.contains(&11) && o.contains(&20), "{o:?}");
        assert!(!o.contains(&12), "rustc under cargo belongs to the cargo job");
        assert!(!o.contains(&31), "a gated build is not an outsider");
    }

    #[test]
    fn an_msbuild_node_left_behind_is_not_a_job() {
        let p = |pid, ppid, exe: &str| Proc { pid, ppid, exe: exe.into() };
        let node = || Some(r#""MSBuild.exe" /noautoresponse /nologo /nodemode:1 /nodeReuse:true /low:false"#.to_string());
        let procs = [p(4_000_001, 4_000_000, "msbuild.exe"), p(4_000_002, 4_000_000, "msbuild.exe"), p(4_000_003, 4_000_000, "msbuild.exe"), p(4_000_004, 4_000_000, "cargo.exe")];
        let by: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        assert!(left_behind_node(&procs[0], &by, node), "its build ended");
        assert!(left_behind_node(&procs[0], &by, || panic!("read again")), "read once");
        assert!(!left_behind_node(&procs[1], &by, || Some("msbuild.exe app.sln".into())), "a build run on its own counts");
        assert!(!left_behind_node(&procs[2], &by, || None), "unknown command line counts");
        assert!(!left_behind_node(&procs[3], &by, node), "only MSBuild");
    }

    #[test]
    fn a_job_with_no_past_runs_stops_holding_short_jobs_up_after_a_while() {
        let now = 100 * 60_000;
        let usual: HashMap<String, u64> = [("short", 60)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
        let fresh = Ticket { cmd: "new-script".into(), kind: "run".into(), running: true, started: now - 5 * 60_000, ..Default::default() };
        let old = Ticket { started: now - UNKNOWN_END_MS, ..fresh.clone() };
        let short = Ticket { cmd: "short".into(), ..Default::default() };
        assert_eq!(drain_end(&[&fresh], &usual, now), None);
        assert!(!fits_before(usual_ms(&short, &usual), drain_end(&[&fresh], &usual, now), now));
        assert_eq!(drain_end(&[&old], &usual, now), Some(now + UNKNOWN_END_MS));
        assert!(fits_before(usual_ms(&short, &usual), drain_end(&[&old], &usual, now), now));
        // A hold with no end stays unknown.
        let hold = Ticket { kind: "hold".into(), ..old };
        assert_eq!(drain_end(&[&hold], &usual, now), None);
    }

    #[test]
    fn a_job_is_stalled_after_ten_quiet_minutes_and_not_before() {
        let mut w = StallWatch::default();
        // The first minute counts its start-up work.
        assert!(!w.sample(&[(1, 5_000)]));
        for i in 1..STALL_MINUTES as u64 - 1 {
            assert!(!w.sample(&[(1, 5_000 + i * 10)]));
        }
        // Ten minutes, with the start-up minute still among them.
        assert!(!w.sample(&[(1, 5_100)]));
        // The start-up minute drops out: ten quiet minutes.
        assert!(w.sample(&[(1, 5_110)]));
        // A new process in the tree doing real work ends it.
        assert!(!w.sample(&[(1, 5_120), (2, 4_000)]));
    }

    #[test]
    fn a_gate_command_inside_a_running_gate_job_runs_in_its_slot() {
        let p = |pid, ppid, exe: &str| Proc { pid, ppid, exe: exe.into() };
        // agent 1 > agentmon-run 10 (running exclusive) > powershell 11 > agentmon-run 12 (the inner command).
        let procs = [p(1, 0, "agent.exe"), p(10, 1, "agentmon-run.exe"), p(11, 10, "powershell.exe"), p(12, 11, "agentmon-run.exe"), p(20, 1, "agentmon-run.exe")];
        let job = Ticket { pid: 10, running: true, kind: "run".into(), exclusive: true, ..Default::default() };
        assert_eq!(nested_in(12, &procs, std::slice::from_ref(&job)).map(|t| t.pid), Some(10));
        // A sibling started by the same agent is not inside it, and a waiting entry has no slot to share.
        assert!(nested_in(20, &procs, std::slice::from_ref(&job)).is_none());
        let waiting = Ticket { running: false, ..job.clone() };
        assert!(nested_in(12, &procs, &[waiting]).is_none());
        // Holds already let their own agent's commands in.
        let hold = Ticket { kind: "hold".into(), ..job };
        assert!(nested_in(12, &procs, &[hold]).is_none());
    }

    #[test]
    fn a_job_that_only_waits_on_the_gate_counts_as_quiet() {
        let p = |pid, ppid, exe: &str| Proc { pid, ppid, exe: exe.into() };
        let procs = [p(10, 1, "powershell.exe"), p(11, 10, "agentmon-run.exe"), p(12, 10, "game.exe")];
        assert_eq!(tree_cpu(10, &procs, |pid| Some(pid as u64)), vec![(10, 10), (12, 12)]);
    }
}
