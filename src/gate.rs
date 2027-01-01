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
//! - A game test (a quick game launch whose shaders are already made) leaves room for one other job, if that is a
//!   plain compile or unit test (see `suitable`). Beside it, or beside an exclusive job, only the others drop to Idle.
//!
//! Everything lives in %LOCALAPPDATA%\agentMon: queue\*.json (tickets), queue\*.canceled (the user canceled that
//! ticket from the widget), queue\*.place (where the user moved that ticket), queue\*.exclusive (that game test counts as
//! exclusive from now on), gate.json (settings, optional), gate-paused.json (what the widget paused), gate.log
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
    /// Places on top of the slots, only for jobs known to be short.
    pub short_slots: usize,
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
            min_free_gb: v["minFreeGb"].as_f64().unwrap_or(8.0),
            // One heavy job at a time unless gate.json says otherwise: a number, or "auto" to scale with the machine.
            max_slots: if v["maxSlots"] == "auto" { None } else { Some(v["maxSlots"].as_u64().unwrap_or(1).max(1) as usize) },
            short_slots: v["shortSlots"].as_u64().unwrap_or(0) as usize,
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

#[derive(Clone, Copy)]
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

/// `{ "<command>": { "mb": <most memory it used>, "at": <last run, ms> } }`
fn memory_file() -> PathBuf {
    dir().join("run-memory.json")
}

fn read_memory() -> serde_json::Map<String, Value> {
    std::fs::read(memory_file()).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Remember the most memory a job used. While it runs the number only goes up (a job that gets killed has taught it too); a
/// finished run that needed less lowers it a step.
#[allow(dead_code)]
pub fn record_memory(t: &Ticket, mb: u64, finished: bool) {
    let mut map = read_memory();
    for key in [Some(duration_key(t)), family(t)].into_iter().flatten() {
        learn(&mut map, key, mb, finished, now_ms());
    }
    save_whole(&memory_file(), Value::Object(map).to_string());
}

fn learn(map: &mut serde_json::Map<String, Value>, key: String, mb: u64, finished: bool, now: u64) {
    let old = map.get(&key).and_then(|r| r["mb"].as_u64()).unwrap_or(0);
    let mb = mb.max(if finished { old * 4 / 5 } else { old });
    map.insert(key, json!({ "mb": mb, "at": now }));
    while map.len() > MAX_DURATIONS {
        let Some(k) = map.iter().min_by_key(|(_, r)| r["at"].as_u64().unwrap_or(0)).map(|(k, _)| k.clone()) else { break };
        map.remove(&k);
    }
}

/// What a job is expected to need when nothing is known about it.
const UNKNOWN_GB: f64 = 5.0;

/// The most memory `t` is expected to use. A game test has its own rule (see `GAME_GB`).
fn need_gb(t: &Ticket, memory: &serde_json::Map<String, Value>) -> f64 {
    if t.game_test {
        return 0.0;
    }
    let known = |k: &str| memory.get(k).and_then(|r| r["mb"].as_f64()).map(|mb| mb / 1000.0);
    let need = known(&duration_key(t)).or_else(|| known(&family(t)?)).or_else(|| known(&command_key(&t.cmd))).unwrap_or(UNKNOWN_GB);
    // Gradle works in a daemon outside the job's own processes, so what was measured is too low.
    if t.cmd.to_lowercase().contains("gradle") { need.max(UNKNOWN_GB) } else { need }
}

fn job_name(runner: u32) -> Vec<u16> {
    format!("Local\\agentmon-run-{runner}\0").encode_utf16().collect()
}

/// Puts this agentmon-run, and so everything it starts from now on, in a Windows job object: Git Bash starts programs that no
/// longer have it as an ancestor. The job is only for looking: it limits nothing and ends nothing.
#[allow(dead_code)]
pub fn track_children() {
    use windows_sys::Win32::System::JobObjects::*;
    // SAFETY: the name and the limits outlive the calls. The handle stays open until this process ends, which keeps the name.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), job_name(std::process::id()).as_ptr());
        if job.is_null() {
            return;
        }
        let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        // Programs that start others outside their job (browsers) fail without this.
        l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const l).cast(), std::mem::size_of_val(&l) as u32);
        AssignProcessToJobObject(job, windows_sys::Win32::System::Threading::GetCurrentProcess());
    }
}

/// The processes in the job object of agentmon-run `runner` (none for an older one, or a hold).
fn job_members(runner: u32) -> Vec<u32> {
    use windows_sys::Win32::System::JobObjects::*;
    // From winnt.h; windows-sys leaves it out.
    const JOB_OBJECT_QUERY: u32 = 4;
    // SAFETY: the handle is checked and closed; the buffer is aligned for its header and its size is passed in.
    unsafe {
        let job = OpenJobObjectW(JOB_OBJECT_QUERY, 0, job_name(runner).as_ptr());
        if job.is_null() {
            return Vec::new();
        }
        // Two counts (u32 each), then the ids.
        let mut buf = [0usize; 1024];
        let ok = QueryInformationJobObject(job, JobObjectBasicProcessIdList, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf) as u32, std::ptr::null_mut()) != 0;
        CloseHandle(job);
        let n = if ok { *buf.as_ptr().cast::<u32>().add(1) as usize } else { 0 };
        buf[1..].iter().take(n).map(|p| *p as u32).collect()
    }
}

/// Everything that belongs to the job of agentmon-run `runner`.
fn members(runner: u32, procs: &[Proc]) -> HashSet<u32> {
    let mut all: HashSet<u32> = tree(runner, procs).into_iter().collect();
    for p in job_members(runner) {
        all.extend(tree(p, procs));
    }
    all
}

/// Physical memory the job of agentmon-run `root` uses now, in GB.
#[allow(dead_code)]
pub fn tree_gb(root: u32, procs: &[Proc]) -> f64 {
    members(root, procs).into_iter().filter_map(crate::live::memory).sum::<u64>() as f64 / 1e9
}

/// The machine as it would be once every running job and `me` use the most memory they are expected to. The free memory
/// alone says nothing about jobs that only just started.
#[allow(dead_code)]
pub fn at_peak(m: &Machine, me: &Ticket, tickets: &[Ticket], procs: &[Proc]) -> Machine {
    // A hold's process is its whole agent session, so what its commands use now is not known.
    let running: Vec<(&Ticket, f64)> = tickets.iter().filter(|t| t.running && t.path != me.path).map(|t| (t, if t.kind == "hold" { 0.0 } else { tree_gb(t.pid, procs) })).collect();
    Machine { free_gb: m.free_gb - still_needed(me, &running, &read_memory()), ..*m }
}

fn still_needed(me: &Ticket, running: &[(&Ticket, f64)], memory: &serde_json::Map<String, Value>) -> f64 {
    need_gb(me, memory) + running.iter().map(|(t, now)| (need_gb(t, memory) - now).max(0.0)).sum::<f64>()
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
    /// When it joined the line (for wait times).
    pub created: u64,
    /// Where it stands in line: `created`, until the user moves it (see `move_before`).
    pub place: u64,
    pub session: String,
    pub cwd: String,
    pub cmd: String,
    pub running: bool,
    pub started: u64,
    /// "run", "batch" or "hold".
    pub kind: String,
    /// Keeps every other job out while it runs (timing-sensitive work).
    pub exclusive: bool,
    /// A quick game launch: at most one other job runs beside it, and only a suitable one (see `suitable`).
    pub game_test: bool,
    /// The agent said this job may run beside a game test.
    pub beside_game: bool,
    /// How long the agent expects it to take (ms, 0 = not said); used until the command has past runs.
    pub expect: u64,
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
pub fn ended(pid: u32) -> bool {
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

/// `{ "<command>": { "runs": [seconds, ...], "at": <last run, ms> } }`
fn durations_file() -> PathBuf {
    dir().join("run-times.json")
}

fn read_durations() -> serde_json::Map<String, Value> {
    let read = |p: PathBuf| std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned());
    read(durations_file()).unwrap_or_else(|| {
        // The list kept up to 0.1.9: only the runs, no times.
        read(dir().join("durations.json")).unwrap_or_default().into_iter().map(|(k, runs)| (k, json!({ "runs": runs, "at": 0 }))).collect()
    })
}

/// What was remembered up to 0.2.0: the command alone, so one shared by two repos mixed their numbers.
fn command_key(cmd: &str) -> String {
    cmd.trim().to_lowercase().chars().take(240).collect()
}

/// A command and the folder it runs in.
fn duration_key(t: &Ticket) -> String {
    let cmd = command_key(&t.cmd);
    if t.cwd.is_empty() { cmd } else { format!("{cmd} @{}", t.cwd.to_lowercase().replace('\\', "/").trim_end_matches('/')) }
}

const MAX_DURATIONS: usize = 800;

/// What `t` shares with other runs of the same work: its script whatever the arguments, or its build tool and what that
/// does, in one repo or output folder. None for a batch, a hold or a chain of commands.
fn family(t: &Ticket) -> Option<String> {
    const SCRIPTS: &[&str] = &[".ps1", ".sh", ".mjs", ".cjs", ".js", ".py", ".cmd", ".bat"];
    let cmd = t.cmd.to_lowercase();
    if t.kind != "run" || cmd.contains("&&") || cmd.contains("||") {
        return None;
    }
    let words: Vec<&str> = cmd.split_whitespace().map(|w| w.trim_matches(['"', '\''])).collect();
    let stem = |w: &str| w.rsplit(['/', '\\']).next().unwrap_or(w).trim_end_matches(".exe").trim_end_matches(".bat").to_string();
    let what = if let Some(i) = words.iter().position(|w| matches!(stem(w).as_str(), "cargo" | "go" | "gradlew" | "npm" | "dotnet")) {
        format!("{} {}", stem(words[i]), words[i + 1..].iter().find(|w| !w.starts_with(['-', '+']))?)
    } else {
        let end = words.iter().position(|w| SCRIPTS.iter().any(|e| w.ends_with(e)))?;
        words[..=end].join(" ").replace('\\', "/")
    };
    Some(format!("like:{what} @{}", t.locks.first().map_or("", String::as_str)))
}

/// Remember how long a command took when it succeeded (its last 5 runs), for estimates.
#[allow(dead_code)]
pub fn record_duration(t: &Ticket, secs: u64) {
    let mut map = read_durations();
    remember(&mut map, duration_key(t), secs, now_ms());
    if let Some(f) = family(t) {
        remember(&mut map, f, secs, now_ms());
    }
    save_whole(&durations_file(), Value::Object(map).to_string());
}

fn remember(map: &mut serde_json::Map<String, Value>, key: String, secs: u64, now: u64) {
    let mut runs: Vec<u64> = map.get(&key).and_then(|r| r["runs"].as_array()).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    runs.push(secs);
    let skip = runs.len().saturating_sub(5);
    map.insert(key, json!({ "runs": runs[skip..], "at": now }));
    // Forget the oldest commands that ran only once, then the least recent ones. By time: the map itself is in
    // alphabetical order.
    while map.len() > MAX_DURATIONS {
        let Some(k) = map.iter().min_by_key(|(_, r)| (r["runs"].as_array().is_some_and(|a| a.len() > 1), r["at"].as_u64().unwrap_or(0))).map(|(k, _)| k.clone()) else { break };
        map.remove(&k);
    }
}

/// The usual run time of each command seen before (median of its last successful runs), in seconds. For work that is only
/// like it (see `family`): the longest of at least two runs, so one quick run does not make a job short.
#[allow(dead_code)]
pub fn durations() -> HashMap<String, u64> {
    read_durations()
        .into_iter()
        .filter_map(|(k, r)| {
            let mut a: Vec<u64> = r["runs"].as_array()?.iter().filter_map(Value::as_u64).collect();
            a.sort_unstable();
            if k.starts_with("like:") {
                return a.last().filter(|_| a.len() > 1).map(|d| (k, *d));
            }
            a.get(a.len() / 2).map(|d| (k, *d))
        })
        .collect()
}

/// When each entry should start and end (Unix ms), from the usual run times: running entries end after their usual
/// time (a hold at its expiry), waiting ones start in line order once a slot, their locks and any exclusive entry or
/// game test allow. None where a command has no history, or waits on one that has none.
#[allow(dead_code)]
pub fn forecast(tickets: &[Ticket], (slots, short_slots): (usize, usize), usual: &HashMap<String, u64>, gaming: bool, passes: &HashMap<String, usize>, now: u64) -> HashMap<PathBuf, (Option<u64>, Option<u64>)> {
    let took = |t: &Ticket| usual_ms(t, usual);
    let short = |t: &Ticket| short_slots > 0 && is_short(t, usual, now);
    let mut out = HashMap::new();
    // (start, end, entry) of what runs or is planned.
    let mut busy: Vec<(u64, Option<u64>, &Ticket)> = Vec::new();
    let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
    for t in &running {
        let end = running_end(t, usual, now);
        out.insert(t.path.clone(), (Some(t.started), end));
        busy.push((t.started, end, *t));
    }
    let fits = |t: &Ticket, x: &Ticket| !is_test(t) && (fits_before(took(t), ready_at(x, &running, usual, now), now) || beside_next(t, tickets, gaming, usual, passes, now));
    let mut line: Vec<&Ticket> = tickets.iter().filter(|t| !t.running && !parked(t, gaming)).collect();
    line.sort_by_key(|t| order(t));
    // Beside a running game test: the jobs that suit it, one at a time, shortest first. Only the first when nobody knows
    // how long the test takes.
    if let Some(g) = running.iter().find(|t| t.game_test).filter(|_| slots > 1) {
        let test_end = running_end(g, usual, now);
        let others: Vec<&Ticket> = running.iter().filter(|t| t.path != g.path).copied().collect();
        let mut free = if others.is_empty() { Some(now) } else { drain_end(&others, usual, now) };
        for c in companions(tickets, gaming, usual, passes, now) {
            let Some(s) = free.filter(|s| test_end.map_or(*s == now, |e| *s < e)) else { break };
            free = took(c).map(|d| s + d);
            out.insert(c.path.clone(), (Some(s), free));
            busy.push((s, free, c));
            line.retain(|t| t.path != c.path);
        }
    }
    // Each exclusive entry or game test goes after the short jobs it still lets past (see can_pass) and those that fit.
    let mut i = 0;
    while i < line.len() {
        if is_test(line[i]) {
            let mut left = PASSES.saturating_sub(passes.get(&ticket_id(line[i])).copied().unwrap_or(0));
            let mut j = i + 1;
            while j < line.len() {
                let c = line[j];
                let shares = line[i..j].iter().any(|x| x.locks.iter().any(|l| c.locks.contains(l)));
                let fits = fits(c, line[i]);
                if !is_test(c) && !shares && (fits || (left > 0 && took(c).is_some_and(|d| d <= SHORT_MS))) {
                    let c = line.remove(j);
                    line.insert(i, c);
                    i += 1;
                    left -= usize::from(!fits);
                }
                j += 1;
            }
        }
        i += 1;
    }
    // (entry, planned start, whether it first waits only on a lock), in line order.
    let mut planned: Vec<(&Ticket, Option<u64>, bool)> = Vec::new();
    for t in line {
        // Not before the entries ahead that hold it up (see holds_up); unknown if one of those is unknown.
        let mut at = Some(now);
        for (a, s, lock_wait) in &planned {
            let shares = a.locks.iter().any(|l| t.locks.contains(l));
            let holds = shares || if is_test(a) { !fits(t, a) } else { !lock_wait && !(short(t) && !short(a)) };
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
            let overlap: Vec<&(u64, Option<u64>, &Ticket)> = busy.iter().filter(|b| b.0 < until && b.1.is_none_or(|e| e > s)).collect();
            let by_lock = overlap.iter().any(|b| shares_lock(b.2, t));
            let crowded = overlap.len() > 1 && (t.game_test || overlap.iter().any(|b| b.2.game_test));
            let by_other = crowded || overlap.iter().any(|b| apart(b.2, t)) || {
                let own = if short(t) { short_slots } else { short_slots.min(overlap.iter().filter(|b| short(b.2)).count()) };
                overlap.len() >= slots + own
            };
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
            busy.push((s, end, t));
        }
        planned.push((t, at, lock_wait));
    }
    out
}

/// A command's usual run time in ms if it has run before, else what the agent said it takes, else that of work like it.
pub fn usual_ms(t: &Ticket, usual: &HashMap<String, u64>) -> Option<u64> {
    let known = |k: &str| usual.get(k).map(|s| s * 1000);
    known(&duration_key(t)).or((t.expect > 0).then_some(t.expect)).or_else(|| known(&family(t)?)).or_else(|| known(&command_key(&t.cmd)))
}

/// Whether `t` is known to be short. A running one that takes longer after all no longer counts.
fn is_short(t: &Ticket, usual: &HashMap<String, u64>, now: u64) -> bool {
    !is_test(t) && t.kind != "hold" && usual_ms(t, usual).is_some_and(|d| d <= SHORT_MS) && (!t.running || now.saturating_sub(t.started) <= SHORT_MS)
}

/// The places taken as `me` sees them: short jobs have `short_slots` places of their own, on top of the slots.
fn taken(me: &Ticket, running: &[&Ticket], cfg: &Config, jobs: usize, usual: &HashMap<String, u64>, now: u64) -> usize {
    let own = if is_short(me, usual, now) { cfg.short_slots } else { cfg.short_slots.min(running.iter().filter(|t| is_short(t, usual, now)).count()) };
    // One job beside `me` always counts: the memory and the last start still matter then.
    jobs.saturating_sub(own).max(jobs.min(1))
}

/// Whether short job `me` may take a place kept for short jobs now: every slot is taken, and only longer jobs waiting for one
/// (none on a lock of `me`) are ahead of it.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn spare_place(me: &Ticket, tickets: &[Ticket], cfg: &Config, m: &Machine, jobs: usize, gaming: bool, usual: &HashMap<String, u64>, passes: &HashMap<String, usize>, now: u64) -> bool {
    let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
    let longer = Ticket::default();
    if !is_short(me, usual, now) || taken(&longer, &running, cfg, jobs, usual, now) < slots(cfg, m) {
        return false;
    }
    let rest: Vec<Ticket> = tickets.iter().filter(|t| t.running || is_test(t) || is_short(t, usual, now) || shares_lock(t, me)).cloned().collect();
    line_ahead(me, &rest, gaming, usual, passes, now) == 0
}

/// Whether a job that took `took` ms ran far past what its agent said.
#[allow(dead_code)]
pub fn overran(expect: u64, took: u64) -> bool {
    expect > 0 && took > expect * 2 && took > expect + 60_000
}

/// A job with no past runs that has run this long counts as ending this long from now, so it cannot hold short jobs
/// up for good (an exclusive entry lets past only jobs that end before the running ones do).
pub const UNKNOWN_END_MS: u64 = 15 * 60_000;

/// When a running entry should end: a hold at its expiry, a run after its usual time. Once that has passed: a minute
/// from now, but for a short job now, or a stream of overdue short jobs could let each other in and keep an exclusive
/// entry out.
fn running_end(t: &Ticket, usual: &HashMap<String, u64>, now: u64) -> Option<u64> {
    if t.kind == "hold" && t.expires > 0 {
        return Some(t.expires);
    }
    match usual_ms(t, usual) {
        Some(d) if t.started + d > now => Some(t.started + d),
        Some(d) if d <= SHORT_MS => Some(now),
        Some(_) => Some(now + 60_000),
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

/// When waiting `x` could start at the latest (what the jobs that fit before it must end by): an exclusive entry once
/// everything ended, a game test once every unsuitable job and all but one suitable one did. None if unknown, or if
/// nothing that runs keeps it out.
#[allow(dead_code)]
pub fn ready_at(x: &Ticket, running: &[&Ticket], usual: &HashMap<String, u64>, now: u64) -> Option<u64> {
    if !x.game_test {
        return drain_end(running, usual, now);
    }
    let end = |t: &Ticket| running_end(t, usual, now).unwrap_or(u64::MAX);
    let mut suited: Vec<u64> = running.iter().filter(|t| companion(t, x)).map(|t| end(t)).collect();
    suited.sort_unstable_by(|a, b| b.cmp(a));
    let others = running.iter().filter(|t| !companion(t, x)).map(|t| end(t));
    others.chain(suited.iter().skip(1).copied()).max().filter(|e| *e != u64::MAX)
}

/// Whether a job of `took` ms, started now, should end (with a quarter to spare) before the machine drains, so it
/// can use a free slot while an exclusive entry waits without making that entry start later.
#[allow(dead_code)]
pub fn fits_before(took: Option<u64>, drain: Option<u64>, now: u64) -> bool {
    // A run recorded as 0 s still takes a moment; without that, one after another could keep a waiting test out.
    matches!((took.map(|d| d.max(1000)), drain), (Some(d), Some(e)) if now + d + d / 4 <= e)
}

/// Whether `ahead` (earlier in line) keeps `me` from starting first. An entry that waits only because a running job
/// holds one of its locks lets later entries past, unless it shares a lock with `me` (jobs on one resource keep their
/// order). An exclusive entry or a game test lets `me` go first only when `past`: it ends before that one could start
/// (fits_ahead), or it is one of the few short ones the entry lets through (can_pass). Never when they share a lock.
#[allow(dead_code)]
pub fn holds_up(ahead: &Ticket, me: &Ticket, running: &[&Ticket], past: bool) -> bool {
    let shares = shares_lock(ahead, me);
    if is_test(ahead) {
        return !past || shares;
    }
    shares || !running.iter().any(|r| r.locks.iter().any(|l| ahead.locks.contains(l)))
}

fn shares_lock(a: &Ticket, b: &Ticket) -> bool {
    a.locks.iter().any(|l| b.locks.contains(l))
}

/// Exclusive entries and game tests: a waiting one holds later entries back, a running one keeps its priority.
#[allow(dead_code)]
pub fn is_test(t: &Ticket) -> bool {
    t.exclusive || t.game_test
}

/// Free memory a game test and a job beside it need on top of minFreeGb (until measured).
pub const GAME_GB: f64 = 16.0;
/// How long a started game may still be loading, so the free memory does not show yet what it takes.
const GAME_LOADS_MS: u64 = 2 * 60_000;

/// Whether `t` may run beside a game test: a plain compile or unit test, or its agent said so.
pub fn suitable(t: &Ticket) -> bool {
    !is_test(t) && t.kind != "hold" && (t.beside_game || (t.kind != "batch" && plain_build(&t.cmd)))
}

/// Whether `t` may run beside game test `game`.
#[allow(dead_code)]
pub fn companion(t: &Ticket, game: &Ticket) -> bool {
    suitable(t) && !shares_lock(t, game)
}

/// Whether two jobs never run at once, whatever room there is.
fn apart(a: &Ticket, b: &Ticket) -> bool {
    a.exclusive || b.exclusive || (a.game_test && !companion(b, a)) || (b.game_test && !companion(a, b))
}

/// A command that only compiles or runs unit tests, going by its program and first arguments: no window, browser, GPU
/// or sound. False when unsure: a shell or script could start anything, a project's own tool dozens of compilers.
fn plain_build(cmd: &str) -> bool {
    let mut words = cmd.split_whitespace().map(|w| w.trim_matches('"'));
    let program = Path::new(words.next().unwrap_or(""));
    let name = program.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let args: Vec<&str> = words.collect();
    let first = args.first().copied().unwrap_or("");
    if name == "gradlew" || name == "gradle" {
        return gradle_builds(&args);
    }
    // The ticket has no quotes: a path without an extension may be cut off at a space.
    if program.components().count() > 1 && program.extension().is_none() {
        return false;
    }
    match name.as_str() {
        "tsc" | "msbuild" | "ninja" => true,
        "cmake" => first == "--build",
        "go" => ["build", "vet", "test"].contains(&first),
        // Past a toolchain (`+nightly`) and flags (`--locked`).
        "cargo" => args.iter().find(|a| !a.starts_with(['+', '-'])).is_some_and(|a| ["build", "check", "clippy", "test"].contains(a)),
        _ => false,
    }
}

/// Whether every Gradle task named compiles or runs unit tests (`:app:assembleDebug`, `testDebugUnitTest`).
fn gradle_builds(args: &[&str]) -> bool {
    let (mut tasks, mut args) = (0, args.iter());
    while let Some(a) = args.next() {
        if ["--tests", "-x", "--exclude-task", "-p", "--project-dir"].contains(a) {
            args.next();
        } else if !a.starts_with('-') {
            let t = a.rsplit(':').next().unwrap_or("");
            if !(t.starts_with("assemble") || t.starts_with("compile") || t == "test" || (t.starts_with("test") && t.ends_with("UnitTest"))) {
                return false;
            }
            tasks += 1;
        }
    }
    tasks > 0
}

/// How many short jobs may start ahead of each exclusive entry or game test, on top of the ones that fit before the drain.
pub const PASSES: usize = 2;
/// A short job usually takes at most this long. One with no past runs and no `--takes` does not count as short.
pub const SHORT_MS: u64 = 3 * 60_000;

fn passes_file() -> PathBuf {
    dir().join("gate-passes.json")
}

/// How many jobs each waiting exclusive entry or game test (by ticket id) has let past so far.
#[allow(dead_code)]
pub fn passes() -> HashMap<String, usize> {
    std::fs::read(passes_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Counts `me` as past every exclusive entry and game test it starts ahead of; entries no longer in `tickets` are dropped. Call it
/// holding the admission lock.
#[allow(dead_code)]
pub fn add_pass(me: &Ticket, tickets: &[Ticket], gaming: bool) {
    let mut p = passes();
    p.retain(|k, _| tickets.iter().any(|t| ticket_id(t) == *k));
    for x in exclusives_before(me, tickets, gaming) {
        *p.entry(ticket_id(x)).or_insert(0) += 1;
    }
    save_whole(&passes_file(), json!(p).to_string());
}

/// What the line is sorted by.
pub fn order(t: &Ticket) -> (u64, u64, u32) {
    (t.place, t.created, t.pid)
}

fn before(a: &Ticket, b: &Ticket) -> bool {
    order(a) < order(b)
}

/// The waiting exclusive entries and game tests ahead of `me`.
fn exclusives_before<'a>(me: &Ticket, tickets: &'a [Ticket], gaming: bool) -> Vec<&'a Ticket> {
    tickets.iter().filter(|t| is_test(t) && !t.running && !parked(t, gaming) && before(t, me)).collect()
}

/// The exclusive entry or game test `me`, if short, may start ahead of: the first one in line, while it and every other
/// one before `me` have let fewer than PASSES past.
/// Never ahead of one that shares a lock with `me` (jobs on one resource keep their order).
#[allow(dead_code)]
pub fn can_pass<'a>(me: &Ticket, tickets: &'a [Ticket], gaming: bool, usual: &HashMap<String, u64>, passes: &HashMap<String, usize>) -> Option<&'a Ticket> {
    if is_test(me) || usual_ms(me, usual).is_none_or(|d| d > SHORT_MS) {
        return None;
    }
    let ahead = exclusives_before(me, tickets, gaming);
    if ahead.iter().any(|x| shares_lock(x, me)) {
        return None;
    }
    if ahead.iter().any(|x| passes.get(&ticket_id(x)).copied().unwrap_or(0) >= PASSES) {
        return None;
    }
    ahead.into_iter().min_by_key(|t| order(t))
}

/// Whether `me` ends before any exclusive entry or game test ahead of it could start.
#[allow(dead_code)]
pub fn fits_ahead(me: &Ticket, tickets: &[Ticket], gaming: bool, usual: &HashMap<String, u64>, now: u64) -> bool {
    let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
    !is_test(me) && exclusives_before(me, tickets, gaming).iter().all(|x| fits_before(usual_ms(me, usual), ready_at(x, &running, usual, now), now))
}

/// The waiting jobs that may start beside the running game test, in the order they go: shortest first, then those of
/// unknown length in line order. Left out: any that a running job's lock, an earlier entry on the same lock, or an
/// exclusive entry or game test ahead keeps back. Empty when no game test runs.
#[allow(dead_code)]
pub fn companions<'a>(tickets: &'a [Ticket], gaming: bool, usual: &HashMap<String, u64>, passes: &HashMap<String, usize>, now: u64) -> Vec<&'a Ticket> {
    let Some(game) = tickets.iter().find(|t| t.running && t.game_test) else { return Vec::new() };
    let may = |c: &Ticket| {
        companion(c, game)
            && !tickets.iter().any(|t| shares_lock(t, c) && (t.running || (!parked(t, gaming) && before(t, c))))
            && (fits_ahead(c, tickets, gaming, usual, now) || can_pass(c, tickets, gaming, usual, passes).is_some())
    };
    let mut out: Vec<&Ticket> = tickets.iter().filter(|t| !t.running && !parked(t, gaming) && may(t)).collect();
    out.sort_by_key(|t| (usual_ms(t, usual).unwrap_or(u64::MAX), order(t)));
    out
}

/// How many entries go before `me`: among the jobs that suit a running game test when `me` is one, else in line.
#[allow(dead_code)]
pub fn line_ahead(me: &Ticket, tickets: &[Ticket], gaming: bool, usual: &HashMap<String, u64>, passes: &HashMap<String, usize>, now: u64) -> usize {
    let beside = companions(tickets, gaming, usual, passes, now).iter().position(|c| c.path == me.path);
    beside.unwrap_or_else(|| ahead_of(me, tickets, gaming, fits_ahead(me, tickets, gaming, usual, now), usual, passes))
}

/// Whether `me` may start while the game tests ahead of it still wait for other jobs: it suits every one of them, and no
/// job that does runs yet, so they start beside it no later than without it. One at a time, in line order.
#[allow(dead_code)]
pub fn beside_next(me: &Ticket, tickets: &[Ticket], gaming: bool, usual: &HashMap<String, u64>, passes: &HashMap<String, usize>, now: u64) -> bool {
    let tests = exclusives_before(me, tickets, gaming);
    let Some(first) = tests.iter().min_by_key(|t| order(t)) else { return false };
    let suits = |t: &Ticket| tests.iter().any(|x| companion(t, x));
    let mut running = tickets.iter().filter(|t| t.running).peekable();
    if me.running || running.peek().is_none() || running.any(|t| is_test(t) || suits(t)) || !tests.iter().all(|x| !x.exclusive && companion(me, x)) {
        return false;
    }
    // What the tests hold back holds nobody up, unless it shares a lock with `me`.
    let rest: Vec<Ticket> = tickets.iter().filter(|t| t.running || (!is_test(t) && (before(t, first) || suits(t) || shares_lock(t, me)))).cloned().collect();
    line_ahead(me, &rest, gaming, usual, passes, now) == 0
}

/// Whether the memory a game test needs beside another job is still there with `me` running, once the jobs that run now ended.
#[allow(dead_code)]
pub fn game_fits_beside(me: &Ticket, m: &Machine, cfg: &Config, tickets: &[Ticket], procs: &[Proc]) -> bool {
    let freed: f64 = tickets.iter().filter(|t| t.running && t.kind != "hold").map(|t| tree_gb(t.pid, procs)).sum();
    m.free_gb + freed - need_gb(me, &read_memory()) >= cfg.min_free_gb + GAME_GB
}

/// Whether exclusive entry or game test `me` still has a short job to let past (one that nothing else holds up) before it takes
/// the machine.
#[allow(dead_code)]
pub fn yields(me: &Ticket, tickets: &[Ticket], gaming: bool, usual: &HashMap<String, u64>, passes: &HashMap<String, usize>) -> bool {
    is_test(me) && tickets.iter().any(|t| !t.running && !parked(t, gaming) && can_pass(t, tickets, gaming, usual, passes).is_some_and(|x| x.path == me.path) && ahead_of(t, tickets, gaming, false, usual, passes) == 0)
}

/// How many entries keep `me` from starting first (see holds_up). An entry that is itself stuck behind an exclusive
/// one or a game test holds up only jobs it shares a lock with.
#[allow(dead_code)]
pub fn ahead_of(me: &Ticket, tickets: &[Ticket], gaming: bool, fits: bool, usual: &HashMap<String, u64>, passes: &HashMap<String, usize>) -> usize {
    let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
    let past = fits || can_pass(me, tickets, gaming, usual, passes).is_some();
    let waiting: Vec<&Ticket> = tickets.iter().filter(|t| !t.running && !parked(t, gaming)).collect();
    let stuck = |t: &Ticket| !is_test(t) && waiting.iter().any(|x| is_test(x) && before(x, t)) && can_pass(t, tickets, gaming, usual, passes).is_none();
    waiting
        .iter()
        .filter(|t| before(t, me))
        .filter(|t| if past && stuck(t) { shares_lock(t, me) } else { holds_up(t, me, &running, past) })
        .count()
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
        // In one write, or lines of two processes mix.
        let text = format!("{}-{:02}-{:02} {:02}:{:02}:{:02} {exe}[{}] {line}\n", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, std::process::id());
        let _ = f.write_all(text.as_bytes());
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

/// The place the user gave a ticket. Its own file, because the waiting agentmon-run rewrites the ticket.
fn place_file(ticket: &Path) -> PathBuf {
    ticket.with_extension("place")
}

fn read_place(ticket: &Path) -> Option<u64> {
    // Tried again while another program has the file: the old place would shuffle the line for a moment.
    for _ in 0..5 {
        match std::fs::read_to_string(place_file(ticket)) {
            Ok(s) => return s.trim().parse().ok(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
    None
}

pub fn save_place(ticket: &Path, place: u64) -> bool {
    save_whole(&place_file(ticket), place.to_string());
    read_place(ticket) == Some(place)
}

pub fn drop_place(ticket: &Path) {
    let _ = std::fs::remove_file(place_file(ticket));
}

/// How long an entry that lost its agentmon-run keeps its place for the same job queued again.
const LOST_SECS: u64 = 15 * 60;

/// Keeps the place of a waiting entry whose processes were ended from outside (Claude Code stops waiting shells when memory
/// runs low), for `reclaim`.
#[allow(dead_code)]
pub fn keep_place(t: &Ticket) {
    if !t.running && t.kind != "hold" {
        let place = read_place(&t.path).unwrap_or(t.place);
        save_whole(&t.path.with_extension("lost"), json!({ "session": t.session, "cwd": t.cwd, "cmd": t.cmd, "place": place }).to_string());
    }
}

/// Gives `me`, a new entry, the place the same job of the same agent had before it was ended while waiting. True if it had one.
#[allow(dead_code)]
pub fn reclaim(me: &Ticket) -> bool {
    let Some(rd) = me.path.parent().and_then(|d| std::fs::read_dir(d).ok()) else { return false };
    let mut lost: Vec<(u64, PathBuf)> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "lost") && !older(p, LOST_SECS)).filter_map(|p| {
        let v: Value = serde_json::from_slice(&std::fs::read(&p).ok()?).ok()?;
        let same = v["session"] == me.session.as_str() && v["cwd"] == me.cwd.as_str() && v["cmd"] == me.cmd.as_str();
        Some((v["place"].as_u64().filter(|_| same)?, p))
    }).collect();
    lost.sort();
    // Whoever removes the file has the place: two new entries never share one.
    lost.into_iter().any(|(place, p)| std::fs::remove_file(&p).is_ok() && save_place(&me.path, place))
}

fn older(p: &Path, secs: u64) -> bool {
    std::fs::metadata(p).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > secs)
}

/// Says that a game test counts as exclusive now. Its own file, because its agentmon-run may rewrite the ticket.
fn exclusive_file(ticket: &Path) -> PathBuf {
    ticket.with_extension("exclusive")
}

/// Turns a running game test exclusive (it started compiling shaders): nothing new starts until it ends.
#[allow(dead_code)]
pub fn go_exclusive(ticket: &Path) -> bool {
    // Under the admission lock no job slips in halfway; without it the mark still counts.
    let _lock = wait_admit_lock();
    std::fs::write(exclusive_file(ticket), "").is_ok()
}

/// Removes what was saved next to a ticket.
fn drop_marks(ticket: &Path) {
    drop_place(ticket);
    let _ = std::fs::remove_file(exclusive_file(ticket));
}

/// Takes a ticket out of the queue, with what was saved next to it.
pub fn remove_ticket(ticket: &Path) {
    let _ = std::fs::remove_file(ticket);
    drop_marks(ticket);
}

/// A waiting runner's own copy of its ticket follows the place the user gave it.
#[allow(dead_code)]
pub fn take_place(me: &mut Ticket, tickets: &[Ticket]) {
    if let Some(t) = tickets.iter().find(|t| t.path == me.path) {
        me.place = t.place;
    }
}

/// Held while one entry starts or the user moves one; dropping it lets the next go.
pub struct AdmitLock(PathBuf);

impl Drop for AdmitLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A lock file only one process can create.
pub fn admit_lock() -> Option<AdmitLock> {
    let p = dir().join("gate-admit.lock");
    if std::fs::metadata(&p).ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|e| e.as_secs() > 15) {
        let _ = std::fs::remove_file(&p);
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(&p).ok().map(|_| AdmitLock(p))
}

/// The same, waiting up to about a second for it.
fn wait_admit_lock() -> Option<AdmitLock> {
    (0..50).find_map(|i| {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        admit_lock()
    })
}

pub fn read_tickets(alive: &HashMap<u32, &Proc>) -> Vec<Ticket> {
    read_tickets_in(&queue_dir(), alive)
}

fn read_tickets_in(queue: &Path, alive: &HashMap<u32, &Proc>) -> Vec<Ticket> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(queue) else { return out };
    // A process list without the caller in it is broken (a failed or partial snapshot) and proves nothing ended.
    let trusted = alive.contains_key(&std::process::id());
    let gone = |pid: u32| trusted && !alive.contains_key(&pid) && ended(pid);
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "lost") {
            if older(&p, LOST_SECS) {
                let _ = std::fs::remove_file(&p);
            }
            continue;
        }
        let mark = p.extension().is_some_and(|x| x == "place" || x == "exclusive");
        if mark || p.extension().is_some_and(|x| x == "canceled") {
            // A mark nobody picked up (a released hold has no runner polling it), or one whose ticket is gone.
            if !(mark && p.with_extension("json").exists()) && e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > 600) {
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
            if waiting && expires == 0 {
                let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
                keep_place(&Ticket { path: p.clone(), place: v["created"].as_u64().unwrap_or(0), session: s("session"), cwd: s("cwd"), cmd: s("cmd"), kind: s("kind"), ..Default::default() });
            }
            remove_ticket(&p);
            log(&format!("removed {}: {why} ({} processes listed)", e.file_name().to_string_lossy(), alive.len()));
            continue;
        }
        let created = v["created"].as_u64().unwrap_or(0);
        let game_test = v["gameTest"].as_bool().unwrap_or(false);
        let now_exclusive = game_test && exclusive_file(&p).exists();
        out.push(Ticket {
            place: read_place(&p).unwrap_or(created),
            path: p,
            pid,
            created,
            session: v["session"].as_str().unwrap_or("").to_string(),
            cwd: v["cwd"].as_str().unwrap_or("").to_string(),
            cmd: v["cmd"].as_str().unwrap_or("").to_string(),
            running: v["state"].as_str() == Some("running"),
            started: v["started"].as_u64().unwrap_or(0),
            kind: v["kind"].as_str().unwrap_or("run").to_string(),
            exclusive: now_exclusive || v["exclusive"].as_bool().unwrap_or(false),
            game_test: game_test && !now_exclusive,
            beside_game: v["besideGame"].as_bool().unwrap_or(false),
            expect: v["expect"].as_u64().unwrap_or(0),
            locks: v["locks"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
            expires,
            waiter,
            after_game: v["afterGame"].as_bool().unwrap_or(false),
            stalled: v["stalled"].as_u64().unwrap_or(0),
        });
    }
    out.sort_by_key(order);
    out
}

/// A ticket's file name: how the widget names a queue entry to cancel or move.
pub fn ticket_id(t: &Ticket) -> String {
    t.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[allow(dead_code)]
pub fn write_ticket(t: &Ticket) -> bool {
    let v = json!({ "pid": t.pid, "created": t.created, "session": t.session, "cwd": t.cwd, "cmd": t.cmd,
        "state": if t.running { "running" } else { "waiting" }, "started": t.started,
        "kind": t.kind, "exclusive": t.exclusive, "locks": t.locks, "expires": t.expires, "waiter": t.waiter, "afterGame": t.after_game, "stalled": t.stalled,
        "gameTest": t.game_test, "besideGame": t.beside_game, "expect": t.expect });
    let tmp = t.path.with_extension("tmp");
    std::fs::write(&tmp, v.to_string()).is_ok() && put(&tmp, &t.path)
}

/// Renames `tmp` over `path`, trying again for a moment: another program may have the file open.
fn put(tmp: &Path, path: &Path) -> bool {
    (0..5).any(|i| {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::fs::rename(tmp, path).is_ok()
    })
}

/// Heavy work outside the gate: the top-most build-tool process of each tree that is not under a gated runner,
/// and every game. (A build's child compilers belong to their root; one build = one job.)
pub struct Outsider {
    pub pid: u32,
    pub exe: String,
    pub started: u64,
    pub game: bool,
}

/// Whether a cargo does real work: it compiles, or a program of its has run for 2 s. Until then it is a quick command
/// (cargo metadata, update, tree), or a build that still holds the package cache lock every other cargo needs: it is
/// left alone and takes no slot. Goes by what runs, not by the command's name. `age`: ms since a process started.
fn cargo_works(root: u32, procs: &[Proc], age: impl Fn(u32) -> u64, cmd: impl Fn(u32) -> Option<String>) -> bool {
    // Fetching and asking the compiler its version happen under that lock.
    let helper = |exe: &str| ["cargo", "rustup", "conhost", "git", "ssh"].iter().any(|h| exe.starts_with(h));
    let compiles = |c: &str| c.contains("--crate-name ") && !c.contains("--crate-name ___");
    let pids = tree(root, procs);
    // A real compile counts at once: many small crates may each take less than 2 s.
    procs.iter().any(|p| pids.contains(&p.pid) && !helper(&p.exe) && if p.exe == "rustc.exe" { cmd(p.pid).is_some_and(|c| compiles(&c)) } else { age(p.pid) >= 2000 })
}

/// The same for a running cargo. Once it worked it stays a build, also between two of its compilers.
fn is_cargo_build(p: &Proc, procs: &[Proc]) -> bool {
    thread_local! {
        // By (pid, start time), so a reused pid is looked at again.
        static WORKED: std::cell::RefCell<HashSet<(u32, Option<u64>)>> = std::cell::RefCell::new(HashSet::new());
    }
    let key = (p.pid, started_ms(p.pid));
    WORKED.with(|w| {
        let mut w = w.borrow_mut();
        if w.contains(&key) {
            return true;
        }
        let now = now_ms();
        let works = cargo_works(p.pid, procs, |pid| started_ms(pid).map_or(0, |s| now.saturating_sub(s)), crate::live::cmdline);
        if works {
            if w.len() > 512 {
                w.clear();
            }
            w.insert(key);
        }
        works
    })
}

/// "cargo build", for the log: never its other arguments.
fn outside_label(o: &Outsider) -> String {
    crate::live::task_label(&o.exe, crate::live::cmdline(o.pid).as_deref()).split_whitespace().take(2).collect::<Vec<_>>().join(" ")
}

pub fn outsiders(procs: &[Proc], cfg: &Config, runners: &HashSet<u32>) -> Vec<Outsider> {
    outsiders_if(procs, cfg, runners, |p| is_cargo_build(p, procs))
}

fn outsiders_if(procs: &[Proc], cfg: &Config, runners: &HashSet<u32>, cargo_build: impl Fn(&Proc) -> bool) -> Vec<Outsider> {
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
        if p.exe == "cargo.exe" && !cargo_build(p) {
            continue;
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

/// Writes a file other agentMon processes read: a temp file, then a rename, so a reader never sees half of it.
pub fn save_whole(path: &Path, data: impl AsRef<[u8]>) {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, data).is_err() || !put(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Ends `root` and everything under it, children first.
#[allow(dead_code)] // used by agentmon-mcp
pub fn end_tree(root: u32) {
    terminate(&descendants(root, &crate::live::processes()));
    terminate(&[root]);
}

pub fn terminate(pids: &[u32]) {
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

fn is_ticket_name(id: &str) -> bool {
    !(id.is_empty() || id.contains(['/', '\\']) || id.contains("..") || !id.ends_with(".json"))
}

/// The user canceled a queue entry from the widget. `id` is the ticket's file name. A waiting entry leaves the
/// line (its agentmon-run sees the ticket gone and exits 4); a running command or batch is stopped (everything
/// under its runner ends, the runner reports the cancel and exits 4); a running hold is released.
pub fn cancel(id: &str, procs: &[Proc]) -> Result<String, String> {
    if !is_ticket_name(id) {
        return Err("not a queue entry".into());
    }
    // An entry about to start would write its ticket again after this removed it. A cancel goes on without the lock.
    let _lock = wait_admit_lock();
    let alive: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let tickets = read_tickets(&alive);
    let t = tickets.iter().find(|t| ticket_id(t) == id).ok_or("that entry already left the queue")?;
    let _ = std::fs::write(cancel_mark(&t.path), "");
    if let Err(e) = std::fs::remove_file(&t.path) {
        let _ = std::fs::remove_file(cancel_mark(&t.path));
        return Err(format!("could not remove it: {e}"));
    }
    drop_marks(&t.path);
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

/// Room left between two places when the line is renumbered.
const PLACE_STEP: u64 = 1000;

/// The places to save so that waiting entry `id` stands right ahead of `before` (None = at the end). Usually just its
/// own; the whole line's when no number is left between its new neighbors. Empty when it already stands there.
fn new_places(id: &str, before: Option<&str>, tickets: &[Ticket]) -> Result<Vec<(PathBuf, u64)>, String> {
    let mut line: Vec<&Ticket> = tickets.iter().filter(|t| !t.running).collect();
    line.sort_by_key(|t| order(t));
    let at = |id: &str| line.iter().position(|t| ticket_id(t) == id);
    let from = at(id).ok_or("that entry is no longer waiting")?;
    let to = match before {
        Some(b) => at(b).ok_or("the entry to go ahead of is no longer waiting")?,
        None => line.len(),
    };
    if to == from {
        return Err("an entry cannot go ahead of itself".into());
    }
    if to == from + 1 {
        return Ok(Vec::new());
    }
    let me = line.remove(from);
    let to = if to > from { to - 1 } else { to };
    line.insert(to, me);
    let prev = to.checked_sub(1).map(|i| line[i].place);
    let place = match (prev, line.get(to + 1).map(|t| t.place)) {
        (None, Some(n)) => n.checked_sub(PLACE_STEP),
        (Some(p), None) => Some(p + 1),
        (Some(p), Some(n)) if n > p + 1 => Some(p + (n - p) / 2),
        _ => None,
    };
    if let Some(n) = place {
        return Ok(vec![(me.path.clone(), n)]);
    }
    // Counted down from the highest place: a place past the clock would put the next new entry ahead of it.
    let top = line.iter().map(|t| t.place).max().unwrap_or(0).max(PLACE_STEP * line.len() as u64);
    Ok(line.iter().rev().enumerate().map(|(i, t)| (t.path.clone(), top - i as u64 * PLACE_STEP)).collect())
}

/// The user moved waiting entry `id` ahead of waiting entry `before` (None = to the end of the line). Only the line's
/// order changes: locks, slots, exclusive runs and after-game entries work as before. `from` tells the log where the
/// user did it ("widget" or "website").
#[allow(dead_code)]
pub fn move_before(id: &str, before: Option<&str>, procs: &[Proc], from: &str) -> Result<String, String> {
    if !is_ticket_name(id) || before.is_some_and(|b| !is_ticket_name(b)) {
        return Err("not a queue entry".into());
    }
    // Under the admission lock neither entry can start halfway through.
    let _lock = wait_admit_lock().ok_or("the queue is busy, try again")?;
    let alive: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let tickets = read_tickets(&alive);
    let places = new_places(id, before, &tickets)?;
    let who = |id: &str| tickets.iter().find(|t| ticket_id(t) == id).map(|t| t.session.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "the job".into());
    if places.is_empty() {
        return Ok(format!("{} is already there", who(id)));
    }
    for (path, place) in &places {
        if !save_place(path, *place) {
            return Err("could not save the new order".into());
        }
    }
    log(&format!("moved {id} {} by the user from the {from}", before.map_or("to the end of the line".into(), |b| format!("ahead of {b}"))));
    Ok(match before {
        Some(b) => format!("Moved {} ahead of {}", who(id), who(b)),
        None => format!("Moved {} to the end of the line", who(id)),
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
    save_whole(path, Value::Array(v).to_string());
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
/// running (it takes every slot); no running ticket sharing one of its locks; and room on the machine. A game test and
/// the one suitable job beside it start in either order, never beside a build started outside the gate.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn admissible(me: &Ticket, tickets: &[Ticket], cfg: &Config, m: &Machine, jobs: usize, last: u64, now: u64, usual: &HashMap<String, u64>) -> bool {
    let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running && t.path != me.path).collect();
    if running.iter().any(|t| apart(t, me) || shares_lock(t, me)) {
        return false;
    }
    if me.exclusive {
        return jobs == 0;
    }
    let game = running.iter().find(|t| t.game_test);
    if me.game_test || game.is_some() {
        if jobs > 1 || jobs > running.len() {
            return false;
        }
        // Alone it needs no more than any job: nothing else is there to take the memory.
        let loading = game.map_or(jobs > 0, |g| now.saturating_sub(g.started) < GAME_LOADS_MS);
        if loading && m.free_gb < cfg.min_free_gb + GAME_GB {
            return false;
        }
    }
    room(cfg, m, taken(me, &running, cfg, jobs, usual, now), last, now)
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

/// The processes a running entry's commands run under: its agentmon-run; for a hold, each one its owner runs.
fn roots(t: &Ticket, procs: &[Proc]) -> Vec<u32> {
    if t.kind == "hold" {
        procs.iter().filter(|p| p.exe == "agentmon-run.exe" && owner_of(p.pid, procs) == t.pid).map(|p| p.pid).collect()
    } else {
        vec![t.pid]
    }
}

/// Every process of a running entry.
fn job_tree(t: &Ticket, procs: &[Proc]) -> Vec<u32> {
    roots(t, procs).into_iter().flat_map(|r| descendants(r, procs).into_iter().chain([r])).collect()
}

/// Whether game `pid` belongs to a running entry, so nobody plays it: it runs under the entry, or what started it is
/// gone and it began after a running game test or exclusive entry did (a launcher that started the game and ended).
pub fn gate_game(pid: u32, procs: &[Proc], tickets: &[Ticket], started: impl Fn(u32) -> Option<u64>) -> bool {
    let running = || tickets.iter().filter(|t| t.running);
    if running().any(|t| job_tree(t, procs).contains(&pid)) {
        return true;
    }
    let (Some(p), Some(born)) = (procs.iter().find(|p| p.pid == pid), started(pid)) else { return false };
    // A parent younger than its child is someone else with a reused pid.
    let orphan = !procs.iter().any(|q| q.pid == p.ppid && started(q.pid).is_none_or(|s| s <= born));
    orphan && running().any(|t| is_test(t) && born >= t.started)
}

/// What drops to Idle: every running job while the user plays, or while two or more jobs share the machine. A game
/// test or exclusive entry keeps its priority beside other jobs, but not beside the user's own game.
fn to_lower(procs: &[Proc], running: &[&Ticket], outs: &[u32], playing: bool) -> HashSet<u32> {
    let mut want = HashSet::new();
    if !playing && running.len() + outs.len() < 2 {
        return want;
    }
    let keeps = |t: &Ticket| is_test(t) && !playing;
    for t in running.iter().filter(|t| !keeps(t)) {
        want.extend(job_tree(t, procs));
    }
    for &o in outs {
        want.insert(o);
        want.extend(descendants(o, procs));
    }
    // A hold's processes are all its session's gate commands, so also a test that session runs beside it.
    for t in running.iter().filter(|t| keeps(t)) {
        for p in job_tree(t, procs) {
            want.remove(&p);
        }
    }
    want
}

/// The priority to give a lowered process back: 0 (none) for one that was at Idle already, since the gate did not lower
/// it (test scripts set their own launchers and games to Idle).
fn to_give_back(was: u32) -> u32 {
    if was == IDLE_PRIORITY_CLASS { 0 } else { was }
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
    members(root, procs).into_iter().filter(|p| !gate.contains(p)).filter_map(|p| cpu_ms(p).map(|ms| (p, ms))).collect()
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
    /// Jobs lowered to Idle while a game runs: pid -> the priority class it had (0 = nothing to give back).
    lowered: HashMap<u32, u32>,
    /// Free memory is low (logged once each time).
    low: bool,
    /// The game last published in gaming.json.
    gaming: Option<String>,
    /// Usage counts: milliseconds of game mode and of shared slots not yet written, and the last tick.
    usage: (u64, u64, u64),
}

impl Keeper {
    pub fn new() -> Self {
        resume_leftovers();
        Keeper { cfg: Config::load(), cfg_read: now_ms(), cpu: CpuMeter::default(), paused: HashMap::new(), released: HashSet::new(),
            games_seen: HashMap::new(), lowered: HashMap::new(), low: false, gaming: None, usage: (0, 0, now_ms()) }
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

    /// The game the user is playing, if any (not one a gate job runs, see `gate_game`).
    fn playing(&mut self, procs: &[Proc], tickets: &[Ticket]) -> Option<String> {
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
            if game && found.is_none() && !gate_game(p.pid, procs, tickets, started_ms) {
                found = Some(p.exe.trim_end_matches(".exe").to_string());
            }
        }
        found
    }

    /// Jobs drop to Idle while a game runs, or while two or more jobs share the machine (see `to_lower`); each gets back the
    /// priority it had once that ends. A hold's own agent session is never lowered, only the commands it runs.
    fn lowering(&mut self, procs: &[Proc], tickets: &[Ticket], outs: &[Outsider]) -> Option<String> {
        let alive: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
        self.lowered.retain(|pid, _| alive.contains(pid));
        let game = self.playing(procs, tickets);
        // agentmon-run reads this to hold --after-game entries until the game ends.
        if game != self.gaming {
            match &game {
                Some(g) => save_whole(&gaming_file(), json!({ "game": g, "pid": std::process::id() }).to_string()),
                None => { let _ = std::fs::remove_file(gaming_file()); }
            }
            self.gaming = game.clone();
        }
        let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
        let outs: Vec<&Outsider> = outs.iter().filter(|o| !o.game && !self.paused.contains_key(&o.pid)).collect();
        let shared = running.len() + outs.len() >= 2;
        self.tally(game.is_some(), shared);
        let want = to_lower(procs, &running, &outs.iter().map(|o| o.pid).collect::<Vec<_>>(), game.is_some());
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
                self.lowered.insert(pid, to_give_back(set_priority(pid, IDLE_PRIORITY_CLASS)));
            }
        }
        match (&game, was_lowered, !self.lowered.is_empty()) {
            (Some(g), false, true) => log(&format!("{g} is running: jobs drop to Idle priority")),
            (None, false, true) if running.iter().any(|t| is_test(t)) => log("a test runs: the other job drops to Idle priority"),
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
        if !self.low && m.free_gb < self.cfg.min_free_gb * 0.75 {
            self.low = true;
            let who: Vec<String> = tickets.iter().filter(|t| t.running && t.kind != "hold").map(|t| format!("\"{}\" {:.1} GB", t.session, tree_gb(t.pid, procs))).collect();
            log(&format!("memory is low: {:.1} GB free; running: {}", m.free_gb, if who.is_empty() { "nothing".into() } else { who.join(", ") }));
        } else if self.low && m.free_gb >= self.cfg.min_free_gb {
            self.low = false;
            log(&format!("memory is fine again: {:.1} GB free", m.free_gb));
        }
        // An exclusive job or hold keeps the machine to itself, and an outside build does not suit a game test.
        let exclusive = tickets.iter().any(|t| t.running && is_test(t));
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
                    log(&format!("paused {} (process {}), started outside the gate", outside_label(o), o.pid));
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
                if overdue || (!exclusive && !ticket_first && room(&self.cfg, &m, active, last_admit(), now)) {
                    let pids = tree(root, procs);
                    set_suspended(&pids, false);
                    log(&format!("resumed process {root} after {} s", now.saturating_sub(at) / 1000));
                    self.released.insert(root);
                    if let Some((old, _)) = self.paused.remove(&root) {
                        set_suspended(&old, false);
                    }
                    save_whole(&last_admit_file(), now.to_string());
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
                "kind": t.kind, "exclusive": t.exclusive, "gameTest": t.game_test, "locks": t.locks, "expires": t.expires, "stalled": t.stalled }))
            .chain(outs.iter().map(|o| {
                json!({ "pid": o.pid, "gated": false, "exe": o.exe.trim_end_matches(".exe"), "started": o.started, "game": o.game,
                    "paused": self.paused.get(&o.pid).map(|(_, at)| *at) })
            }))
            .collect();
        let waiting: Vec<Value> = tickets
            .iter()
            .filter(|t| !t.running)
            .map(|t| json!({ "id": ticket_id(t), "pid": t.pid, "session": t.session, "cmd": t.cmd, "created": t.created, "kind": t.kind, "exclusive": t.exclusive, "locks": t.locks,
                "gameTest": t.game_test, "besideGame": suitable(t), "afterGame": t.after_game }))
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
            "cores": m.cores, "slots": cap + self.cfg.short_slots, "shortSlots": self.cfg.short_slots, "maxCpu": self.cfg.max_cpu, "minFreeGb": self.cfg.min_free_gb,
            "pausing": self.cfg.pause_outsiders, "jobs": jobs, "waiting": waiting, "gaming": gaming,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config { builds: vec!["cargo.exe".into()], games: vec!["skate3rust*".into()], max_cpu: 70.0, min_free_gb: 6.0, max_slots: Some(2), short_slots: 0, ramp_secs: 30, pause_outsiders: true, play: vec![] }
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
        let f = forecast(&tickets, (3, 0), &usual, false, &HashMap::new(), now);
        assert_eq!(f[&PathBuf::from("run")].1, Some(now + 360_000));
        assert_eq!(f[&PathBuf::from("same")].0, Some(now + 360_000));
        // "same" waits only on its lock, so "other" goes past it and starts now.
        assert_eq!(f[&PathBuf::from("other")].0, Some(now));
        assert_eq!(f[&PathBuf::from("excl")].0, Some(now + 480_000));
        assert_eq!(f[&PathBuf::from("after")].0, Some(now));
        assert_eq!(f[&PathBuf::from("unknown")], (Some(now + 1_380_000), None));
        // The running job has no estimate, so nothing is known to fit: a short job still goes first while "excl" has
        // passes left, past the long one, which stays behind.
        let tickets = vec![
            t("run", "mystery", true, now, now - 300_000, false, &["a"]), t("excl", "game", false, 0, now - 50_000, true, &["c"]),
            t("long", "build", false, 0, now - 40_000, false, &["d"]), t("short", "test", false, 0, now - 30_000, false, &["e"]),
        ];
        let f = forecast(&tickets, (3, 0), &usual, false, &HashMap::new(), now);
        assert_eq!(f[&PathBuf::from("short")].0, Some(now));
        assert_eq!(f[&PathBuf::from("long")].0, None);
        let f = forecast(&tickets, (3, 0), &usual, false, &HashMap::from([("excl".to_string(), PASSES)]), now);
        assert_eq!(f[&PathBuf::from("short")].0, None);
    }

    #[test]
    fn each_exclusive_entry_lets_two_short_jobs_past_then_takes_the_machine() {
        // "long" takes 10 minutes and "new" has never run; the rest are short.
        let usual: HashMap<String, u64> = [("same", 60), ("a", 60), ("b", 180), ("c", 60), ("long", 600)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
        let t = |name: &str, created: u64, running: bool, exclusive: bool, locks: &[&str]| Ticket {
            path: PathBuf::from(name), cmd: name.into(), created, running, exclusive, locks: locks.iter().map(|s| s.to_string()).collect(), ..Default::default()
        };
        let line = vec![
            t("run", 1, true, false, &["r"]), t("x1", 2, false, true, &["g"]), t("same", 3, false, false, &["g"]), t("a", 4, false, false, &["a"]),
            t("b", 5, false, false, &["b"]), t("x2", 6, false, true, &["h"]), t("c", 7, false, false, &["c"]),
        ];
        let used = |n: usize| HashMap::from([("x1".to_string(), n)]);
        let ahead = |i: usize, fits: bool, n: usize| ahead_of(&line[i], &line, false, fits, &usual, &used(n));
        // "same" shares x1's lock: it stays behind x1 and holds nobody else up. "a" goes first, then "b".
        assert_eq!(ahead(2, false, 0), 1);
        assert_eq!(ahead(3, false, 0), 0);
        assert_eq!(ahead(4, false, 0), 1);
        // Two went past: the rest wait for x1, except a job that fits before the running ones end.
        assert!(ahead(4, false, PASSES) > 0 && ahead(6, false, PASSES) > 0);
        assert_eq!(ahead(4, true, PASSES), 0);
        // Exclusive entries never pass each other.
        assert!(ahead(5, false, 0) > 0);
        assert!(yields(&line[1], &line, false, &usual, &used(1)));
        assert!(!yields(&line[1], &line, false, &usual, &used(PASSES)));
        assert!(!yields(&line[5], &line, false, &usual, &used(0)), "x1 is first");
        // Nobody else in line that may go: it does not wait.
        assert!(!yields(&line[1], &line[..3], false, &usual, &used(0)));
        // "c" is behind both: it counts for both, and waits once either has let its two past.
        let ids = |i: usize| exclusives_before(&line[i], &line, false).iter().map(|x| ticket_id(x)).collect::<Vec<_>>();
        assert_eq!(ids(3), ["x1"]);
        assert_eq!(ids(6), ["x1", "x2"]);
        assert!(can_pass(&line[6], &line, false, &usual, &HashMap::new()).is_some());
        assert!(can_pass(&line[6], &line, false, &usual, &HashMap::from([("x2".to_string(), PASSES)])).is_none());
        // Once x1 is gone, x2 lets its own two past.
        let rest = [line[5].clone(), line[6].clone()];
        assert!(yields(&rest[0], &rest, false, &usual, &used(PASSES)));
        // Long and never-run jobs stay behind the exclusive entry; a short one skips past them and it.
        let line = [t("x1", 2, false, true, &["g"]), t("long", 3, false, false, &["l"]), t("new", 4, false, false, &["n"]), t("a", 5, false, false, &["a"])];
        let ahead = |i: usize| ahead_of(&line[i], &line, false, false, &usual, &used(0));
        assert!(ahead(1) > 0 && ahead(2) > 0);
        assert_eq!(ahead(3), 0);
        assert!(!yields(&line[0], &line[..3], false, &usual, &used(0)), "nothing short in line: it starts");
        // A short job kept back by a long one on the same lock is not worth waiting for.
        let line = [t("x1", 2, false, true, &["g"]), t("long", 3, false, false, &["l"]), t("a", 4, false, false, &["l"])];
        assert!(!yields(&line[0], &line, false, &usual, &used(0)));
        // A job that fits before the drain still stays behind an exclusive entry it shares a lock with.
        let line = [t("run", 1, true, false, &["r"]), t("x1", 2, false, true, &["g"]), t("same", 3, false, false, &["g"])];
        assert!(ahead_of(&line[2], &line, false, true, &usual, &used(0)) > 0);
    }

    #[test]
    fn a_cargo_is_a_build_only_once_it_works() {
        let p = |pid: u32, ppid: u32, exe: &str| Proc { pid, ppid, exe: exe.into() };
        // `child`: what the real cargo (2, under rustup's 1) runs; 9 compiles for someone else.
        let works = |child: &str, ms: u64, line: &str| {
            let procs = [p(1, 0, "cargo.exe"), p(2, 1, "cargo.exe"), p(3, 2, child), p(9, 0, "rustc.exe")];
            cargo_works(1, &procs, |pid| if pid == 3 { ms } else { 60_000 }, |pid| Some(if pid == 3 { line } else { "rustc --crate-name b" }.to_string()))
        };
        // Quick, however long it hangs: nothing but helpers under it, or the compiler asked for its version.
        assert!(!works("conhost.exe", 60_000, ""));
        assert!(!works("git-remote-https.exe", 60_000, ""));
        assert!(!works("rustc.exe", 60_000, "rustc.exe -vV"));
        assert!(!works("rustc.exe", 60_000, "rustc.exe - --crate-name ___ --print=file-names"));
        // Real work: compiling, linting, a program or tests started through cargo.
        assert!(works("rustc.exe", 0, "rustc.exe --crate-name a src/lib.rs"), "small crates take under 2 s each");
        assert!(!works("mygame.exe", 500, ""));
        assert!(works("clippy-driver.exe", 2000, ""));
        assert!(works("mygame.exe", 2000, ""));
        assert!(works("build-script-build.exe", 2000, ""));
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
        // A fresh short job ends when it usually does, so the next one like it does not fit. An overdue long job gets a minute, an overdue
        // short one nothing: a stream of those would keep an exclusive entry out for good.
        let short = |ago: u64| Ticket { cmd: "test".into(), running: true, started: now - ago, kind: "run".into(), ..Default::default() };
        assert_eq!(drain_end(&[&short(20_000)], &usual, now), Some(now + 40_000));
        assert!(!fits_before(Some(40_000), drain_end(&[&short(20_000)], &usual, now), now));
        assert!(!fits_before(Some(10_000), drain_end(&[&short(90_000)], &usual, now), now));
        let late = Ticket { cmd: "build".into(), running: true, started: now - 700_000, kind: "run".into(), ..Default::default() };
        assert_eq!(drain_end(&[&late], &usual, now), Some(now + 60_000));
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
        assert!(admissible(&me, &[t("x", true, false, &[])], &cfg(), &m, 1, 0, now, &HashMap::new()));
        // Not next to an exclusive one.
        assert!(!admissible(&me, &[t("x", true, true, &[])], &cfg(), &m, 1, 0, now, &HashMap::new()));
        // Not next to a job holding the same lock, even with room.
        assert!(!admissible(&me, &[t("x", true, false, &["repo-a"])], &cfg(), &m, 1, 0, now, &HashMap::new()));
        assert!(admissible(&me, &[t("x", true, false, &["repo-b"])], &cfg(), &m, 1, 0, now, &HashMap::new()));
        // An exclusive job waits for an empty machine.
        let ex = t("ex", false, true, &[]);
        assert!(!admissible(&ex, &[t("x", true, false, &[])], &cfg(), &m, 1, 0, now, &HashMap::new()));
        assert!(admissible(&ex, &[], &cfg(), &m, 0, 0, now, &HashMap::new()));
        // With two slots, nothing joins a running exclusive job, not even when a slot looks free.
        assert!(!admissible(&t("y", false, false, &[]), &[t("ex", true, true, &[])], &cfg(), &m, 1, 0, now, &HashMap::new()));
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
    fn the_run_times_forget_the_oldest_command_not_the_first_by_name() {
        let mut map = serde_json::Map::new();
        for i in 0..MAX_DURATIONS as u64 {
            remember(&mut map, format!("pwsh {i}"), 5, 100 + i);
        }
        remember(&mut map, "cargo test".into(), 20, 1000);
        remember(&mut map, "cargo test".into(), 30, 1001);
        assert_eq!(map["cargo test"]["runs"], json!([20, 30]));
        assert_eq!(map.len(), MAX_DURATIONS);
        assert!(!map.contains_key("pwsh 0") && map.contains_key("pwsh 1"));
    }

    #[test]
    fn a_command_that_ran_once_is_forgotten_before_one_that_runs_again() {
        let mut map = serde_json::Map::new();
        remember(&mut map, "cargo test".into(), 20, 1);
        remember(&mut map, "cargo test".into(), 20, 2);
        for i in 0..MAX_DURATIONS as u64 {
            remember(&mut map, format!("pwsh {i}"), 5, 100 + i);
        }
        assert!(map.contains_key("cargo test") && !map.contains_key("pwsh 0"));
    }

    #[test]
    fn work_like_it_gives_a_new_command_a_time() {
        let t = |cmd: &str, lock: &str| Ticket { cmd: cmd.into(), kind: "run".into(), locks: vec![lock.into()], ..Default::default() };
        let same = |a: &str, b: &str| family(&t(a, "x")).is_some() && family(&t(a, "x")) == family(&t(b, "x"));
        assert!(same("pwsh -File C:\\w\\shot.ps1 -Page a", "pwsh -file c:/w/shot.ps1 -page b"));
        assert!(same("cargo test -p a", "cargo.exe test --locked -j 4"));
        assert!(same("cargo +nightly test", "cargo test"));
        assert!(!same("cargo test", "cargo build"));
        assert!(!same("node a.mjs", "node b.mjs"));
        assert_ne!(family(&t("cargo test", "x")), family(&t("cargo test", "y")), "another repo");
        assert_eq!(family(&t("cmd /c npm run a && npm run b", "x")), None);
        assert_eq!(family(&Ticket { kind: "batch".into(), ..t("cargo test", "x") }), None);
        // Known runs and what the agent said count before it.
        let new = t("cargo test -p new", "x");
        let usual = times(&[(family(&new).unwrap().as_str(), 90)]);
        assert_eq!(usual_ms(&new, &usual), Some(90_000));
        assert_eq!(usual_ms(&Ticket { expect: 5_000, ..new }, &usual), Some(5_000));
    }

    #[test]
    fn a_place_for_short_jobs_never_goes_to_a_long_one() {
        let c = Config { max_slots: Some(3), short_slots: 1, ..cfg() };
        let usual = times(&[("quick", 60), ("long", 600)]);
        let none = HashMap::new();
        let on = |n: &str, cmd: &str, ago: u64| runs(entry(n, cmd, 1, &[n]), NOW - ago);
        let ok = |me: &Ticket, l: &[Ticket]| admissible(me, l, &c, &ROOMY, l.len(), 0, NOW, &usual);
        let (quick, long) = (entry("q", "quick", 20, &["q"]), entry("l", "long", 10, &["l"]));
        let full = [on("1", "long", 9_000), on("2", "long", 9_000), on("3", "long", 9_000)];
        assert!(ok(&quick, &full) && !ok(&long, &full) && !ok(&entry("n", "new", 5, &["n"]), &full));
        // A short job in a slot leaves that slot to a long one; four is the most.
        let mixed = [on("1", "long", 9_000), on("2", "long", 9_000), on("3", "quick", 9_000)];
        assert!(ok(&long, &mixed) && ok(&quick, &mixed));
        let four = [full[0].clone(), full[1].clone(), full[2].clone(), on("4", "quick", 9_000)];
        assert!(!ok(&quick, &four) && !ok(&long, &four));
        // One that takes longer after all counts as long again.
        assert!(!ok(&long, &[full[0].clone(), full[1].clone(), on("3", "quick", SHORT_MS + 1)]));
        // It goes past longer jobs that wait for a slot, not past another short one or one on its lock.
        let spare = |l: &[Ticket]| spare_place(&quick, l, &c, &ROOMY, l.iter().filter(|t| t.running).count(), false, &usual, &none, NOW);
        let line = |more: Ticket| [full[0].clone(), full[1].clone(), full[2].clone(), more, quick.clone()];
        assert!(spare(&line(long.clone())));
        assert!(!spare(&line(entry("q0", "quick", 5, &["q0"]))));
        assert!(!spare(&line(entry("l", "long", 5, &["q"]))));
        assert!(!spare(&[full[0].clone(), full[1].clone(), long.clone(), quick.clone()]), "a slot is free: the first in line takes it");
        // Behind an exclusive run it still needs one of its passes.
        let excl = Ticket { exclusive: true, ..entry("x", "long", 5, &["x"]) };
        assert!(spare(&line(excl.clone())));
        assert!(!spare_place(&quick, &line(excl), &c, &ROOMY, 3, false, &times(&[("quick", 170), ("long", 200)]), &HashMap::from([("x".to_string(), PASSES)]), NOW));
        let f = forecast(&line(long.clone()), (3, 1), &usual, false, &none, NOW);
        assert_eq!(f[&PathBuf::from("q")].0, Some(NOW));
        assert!(f[&PathBuf::from("l")].0 > Some(NOW));
    }

    #[test]
    fn cancel_takes_only_a_ticket_name() {
        for bad in ["", "..\\gate.json", "x/y.json", "a\\b.json", "123-4.tmp", "..json"] {
            // Rejected before the queue is read (reading it with no live processes would drop every real ticket).
            assert_eq!(cancel(bad, &[]).unwrap_err(), "not a queue entry", "{bad}");
        }
    }

    /// A waiting entry named `<name>.json` that runs the command `name`.
    fn queued(name: &str, created: u64) -> Ticket {
        Ticket { path: PathBuf::from(format!("{name}.json")), cmd: name.into(), created, place: created, kind: "run".into(), ..Default::default() }
    }

    fn moved(line: &mut [Ticket], id: &str, before: Option<&str>) -> usize {
        let places = new_places(id, before, line).unwrap();
        for (path, place) in &places {
            line.iter_mut().find(|t| t.path == *path).unwrap().place = *place;
        }
        places.len()
    }

    fn names(line: &[Ticket]) -> String {
        let mut line: Vec<&Ticket> = line.iter().collect();
        line.sort_by_key(|t| order(t));
        line.iter().map(|t| t.cmd.as_str()).collect()
    }

    #[test]
    fn a_moved_entry_stands_where_the_user_put_it_and_new_ones_join_behind() {
        let now = 1_800_000_000_000;
        let mut line = vec![queued("a", now), queued("b", now + 5000), queued("c", now + 9000)];
        assert_eq!(moved(&mut line, "c.json", Some("a.json")), 1);
        assert_eq!(names(&line), "cab");
        assert_eq!(moved(&mut line, "c.json", Some("b.json")), 1);
        assert_eq!(names(&line), "acb");
        assert_eq!(moved(&mut line, "a.json", None), 1);
        assert_eq!(names(&line), "cba");
        assert_eq!(line[0].created, now, "wait times still count from when it joined");
        line.push(queued("d", now + 10_000));
        assert_eq!(names(&line), "cbad");
        // Already there: nothing to save.
        assert_eq!(moved(&mut line, "c.json", Some("b.json")), 0);
        assert_eq!(moved(&mut line, "d.json", None), 0);
    }

    #[test]
    fn the_line_is_renumbered_when_no_place_is_left_between_two() {
        let now = 1_800_000_000_000;
        // "a" and "b" joined in the same millisecond, "c" in the next.
        let mut line = vec![queued("a", now), queued("b", now), queued("c", now + 1), queued("d", now + 2)];
        line[1].pid = 1;
        assert_eq!(moved(&mut line, "d.json", Some("b.json")), 4);
        assert_eq!(names(&line), "adbc");
        assert!(line.iter().all(|t| t.place <= now + 2), "a new entry still joins behind them");
        assert_eq!(moved(&mut line, "c.json", Some("d.json")), 1, "there is room again");
        assert_eq!(names(&line), "acdb");
        // Halving one gap over and over uses it up; the order stays right throughout.
        for _ in 0..40 {
            moved(&mut line, "b.json", Some("d.json"));
            assert_eq!(names(&line), "acbd");
            moved(&mut line, "d.json", Some("b.json"));
            assert_eq!(names(&line), "acdb");
        }
    }

    #[test]
    fn a_move_needs_two_waiting_entries() {
        for bad in ["", "..\\gate.json", "x/y.json", "a\\b.json", "123-4.tmp", "..json"] {
            // Rejected before the real queue is touched.
            assert_eq!(move_before(bad, None, &[], "widget").unwrap_err(), "not a queue entry", "{bad}");
            assert_eq!(move_before("1-2.json", Some(bad), &[], "website").unwrap_err(), "not a queue entry", "{bad}");
        }
        let line = [Ticket { running: true, ..queued("run", 1) }, queued("a", 2), queued("b", 3)];
        assert!(new_places("run.json", None, &line).is_err());
        assert!(new_places("b.json", Some("run.json"), &line).is_err());
        assert!(new_places("gone.json", Some("a.json"), &line).is_err());
        assert!(new_places("b.json", Some("gone.json"), &line).is_err());
        assert!(new_places("b.json", Some("b.json"), &line).is_err());
    }

    #[test]
    fn exclusive_and_short_jobs_follow_the_moved_order() {
        let usual: HashMap<String, u64> = [("long", 600), ("short", 60)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
        let none = HashMap::new();
        let mut line = vec![Ticket { exclusive: true, ..queued("x", 10_000) }, queued("long", 20_000), queued("short", 30_000)];
        let ahead = |line: &[Ticket], i: usize| ahead_of(&line[i], line, false, false, &usual, &none);
        assert_eq!(ahead(&line, 0), 0);
        assert!(ahead(&line, 1) > 0);
        assert!(can_pass(&line[2], &line, false, &usual, &none).is_some());
        // The long job goes first now, and the exclusive one waits for it.
        moved(&mut line, "long.json", Some("x.json"));
        assert_eq!(ahead(&line, 1), 0);
        assert_eq!(ahead(&line, 0), 1);
        let f = forecast(&line, (3, 0), &usual, false, &none, 1_000_000);
        assert_eq!(f[&line[1].path].0, Some(1_000_000));
        assert_eq!(f[&line[0].path].0, Some(1_600_000));
        // Ahead of the exclusive entry, the short job needs no pass.
        moved(&mut line, "short.json", Some("long.json"));
        assert!(can_pass(&line[2], &line, false, &usual, &none).is_none());
        assert_eq!(ahead(&line, 2), 0);
        assert_eq!(ahead(&line, 1), 1);
    }

    #[test]
    fn a_place_outlives_its_ticket_being_rewritten_and_goes_with_it() {
        let dir = std::env::temp_dir().join(format!("agentmon-place-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = Ticket { path: dir.join("1-1.json"), ..queued("a", 100_000) };
        let b = Ticket { path: dir.join("2-2.json"), ..queued("b", 200_000) };
        assert!(write_ticket(&a) && write_ticket(&b));
        assert!(save_place(&a.path, 200_001));
        assert!(write_ticket(&a));
        // With no processes listed, no ticket counts as gone.
        let read = || read_tickets_in(&dir, &HashMap::new());
        let line = read();
        assert_eq!(names(&line), "ba");
        assert_eq!((line[1].place, line[1].created), (200_001, 100_000));
        take_place(&mut a, &line);
        assert_eq!(a.place, 200_001);
        remove_ticket(&a.path);
        assert!(!place_file(&a.path).exists());
        assert_eq!(names(&read()), "b");
        let _ = std::fs::remove_dir_all(&dir);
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
        let quick: Vec<u32> = outsiders_if(&procs, &c, &runners, |_| false).iter().map(|o| o.pid).collect();
        assert_eq!(quick, [20], "a quick cargo and what it runs take no slot");
        let o: Vec<u32> = outsiders_if(&procs, &c, &runners, |_| true).iter().map(|o| o.pid).collect();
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
        let mut cpu = tree_cpu(10, &procs, |pid| Some(pid as u64));
        cpu.sort_unstable();
        assert_eq!(cpu, vec![(10, 10), (12, 12)]);
    }

    /// An entry named `name` that runs `cmd`.
    fn entry(name: &str, cmd: &str, created: u64, locks: &[&str]) -> Ticket {
        Ticket { path: PathBuf::from(name), cmd: cmd.into(), locks: locks.iter().map(|s| s.to_string()).collect(), ..queued(name, created) }
    }

    fn runs(t: Ticket, started: u64) -> Ticket {
        Ticket { running: true, started, ..t }
    }

    fn game_test(name: &str, created: u64) -> Ticket {
        Ticket { game_test: true, ..entry(name, "game.exe --quick", created, &["game"]) }
    }

    fn times(l: &[(&str, u64)]) -> HashMap<String, u64> {
        l.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    const NOW: u64 = 1_000_000_000;
    const ROOMY: Machine = Machine { cores: 32, total_gb: 64.0, free_gb: 40.0 };

    #[test]
    fn only_plain_compiles_and_unit_tests_suit_a_game_test() {
        for yes in ["cargo build --release", "cargo +nightly test -p a", "cargo.exe --locked clippy", r"C:\tools\cargo.exe check", "go vet ./...", "go test ./...",
            "gradlew.bat :app:assembleDebug", "./gradlew testDebugUnitTest --tests Foo", "gradle test compileKotlin", "tsc -p .", "msbuild app.sln", "cmake --build out", "ninja -C out"] {
            assert!(suitable(&entry("a", yes, 1, &[])), "{yes}");
        }
        for no in ["", "cargo", "cargo run --release", "cargo bench", "cargo xtask recompile", "recompile.exe --all", "go run .", "go", "gradlew connectedAndroidTest",
            "gradlew assembleDebug installDebug", "gradlew", "cmake -S . -B out", "pwsh -Command cargo build", "cmd /c cargo build", "npx playwright test", "game.exe cargo build",
            r"D:\ninja games\play.exe"] {
            assert!(!suitable(&entry("a", no, 1, &[])), "{no}");
        }
        let build = entry("a", "cargo build", 1, &["game"]);
        assert!(!companion(&build, &game_test("g", 2)), "a shared lock");
        let flagged = Ticket { beside_game: true, ..entry("a", "pwsh -File lint.ps1", 1, &[]) };
        assert!(suitable(&flagged));
        assert!(suitable(&Ticket { kind: "batch".into(), ..flagged.clone() }));
        assert!(!suitable(&Ticket { kind: "batch".into(), ..entry("a", "cargo build", 1, &[]) }));
        assert!(!suitable(&Ticket { kind: "hold".into(), ..flagged.clone() }));
        assert!(!suitable(&Ticket { exclusive: true, ..flagged.clone() }));
        assert!(!suitable(&Ticket { game_test: true, ..flagged }));
    }

    #[test]
    fn a_game_test_runs_beside_one_suitable_job_at_most() {
        let c = Config { max_slots: Some(3), ..cfg() };
        let ok = |me: &Ticket, on: &[Ticket], outside: usize| admissible(me, on, &c, &ROOMY, on.len() + outside, 0, NOW, &HashMap::new());
        let game = game_test("g", 1);
        let build = |n: &str| entry(n, "cargo build", 2, &[n]);
        let script = entry("s", "pwsh -File shots.ps1", 2, &["s"]);
        let on = |t: &Ticket| runs(t.clone(), NOW - 600_000);
        // It starts on an empty machine or beside one suitable job.
        assert!(ok(&game, &[], 0));
        assert!(ok(&game, &[on(&build("a"))], 0));
        assert!(!ok(&game, &[on(&script)], 0));
        assert!(!ok(&game, &[on(&build("a")), on(&build("b"))], 0));
        assert!(!ok(&game, &[], 1), "a build outside the gate does not suit it");
        // And the other way around.
        assert!(ok(&build("a"), &[on(&game)], 0));
        assert!(!ok(&script, &[on(&game)], 0));
        assert!(!ok(&build("a"), &[on(&game)], 1));
        assert!(!ok(&build("b"), &[on(&game), on(&build("a"))], 0), "a second companion");
        assert!(!ok(&game_test("g2", 3), &[on(&game)], 0));
        let exclusive = Ticket { exclusive: true, ..build("x") };
        assert!(!ok(&exclusive, &[on(&game)], 0));
        assert!(!ok(&game, &[on(&exclusive)], 0));
        assert!(!admissible(&build("a"), &[on(&game)], &Config { max_slots: Some(1), ..cfg() }, &ROOMY, 1, 0, NOW, &HashMap::new()), "one slot is one job");
    }

    #[test]
    fn a_game_test_and_a_job_beside_it_need_memory_for_both() {
        let c = Config { max_slots: Some(3), ..cfg() };
        let with = |free_gb: f64| Machine { free_gb, ..ROOMY };
        let (short, enough) = (with(c.min_free_gb + GAME_GB - 1.0), with(c.min_free_gb + GAME_GB));
        let game = game_test("g", 1);
        let build = entry("a", "cargo build", 2, &[]);
        let after = |m: &Machine| admissible(&game, &[runs(build.clone(), NOW - 600_000)], &c, m, 1, 0, NOW, &HashMap::new());
        assert!(!after(&short) && after(&enough));
        assert!(admissible(&game, &[], &c, &short, 0, 0, NOW, &HashMap::new()), "alone, like any other job");
        let beside = |ago: u64, m: &Machine| admissible(&build, &[runs(game.clone(), NOW - ago)], &c, m, 1, 0, NOW, &HashMap::new());
        assert!(!beside(60_000, &short) && beside(60_000, &enough));
        assert!(beside(GAME_LOADS_MS, &short), "loaded: the usual minimum again");
        assert!(!beside(GAME_LOADS_MS, &with(c.min_free_gb - 1.0)));
    }

    #[test]
    fn the_shortest_suitable_job_goes_beside_a_game_test() {
        let usual = times(&[("cargo build", 600), ("cargo test", 60), ("cargo check", 120)]);
        let none = HashMap::new();
        let line = |more: &[Ticket]| {
            let mut l = vec![
                runs(game_test("g", 1), NOW), entry("script", "pwsh -File a.ps1", 2, &["s"]), entry("new1", "cargo clippy", 3, &["n1"]), entry("new2", "go test", 4, &["n2"]),
                entry("long", "cargo build", 5, &["l"]), entry("short", "cargo test", 6, &["t"]),
            ];
            l.extend_from_slice(more);
            l
        };
        let ids = |l: &[Ticket], gaming: bool| companions(l, gaming, &usual, &none, NOW).iter().map(|t| ticket_id(t)).collect::<Vec<_>>();
        let l = line(&[]);
        assert_eq!(ids(&l, false), ["short", "long", "new1", "new2"]);
        assert_eq!(line_ahead(&l[5], &l, false, &usual, &none, NOW), 0);
        assert_eq!(line_ahead(&l[2], &l, false, &usual, &none, NOW), 2);
        // What the agent said counts until there are past runs.
        let said = Ticket { expect: 30_000, ..entry("said", "go vet", 7, &["v"]) };
        assert_eq!(ids(&line(&[said]), false)[0], "said");
        // An earlier entry on the same lock goes first, and an after-game entry waits while the user plays.
        let same = entry("same", "cargo check", 7, &["s"]);
        assert!(!ids(&line(&[same]), false).contains(&"same".to_string()));
        let mut l = line(&[]);
        l[5].after_game = true;
        assert_eq!(ids(&l, true)[0], "long");
        assert_eq!(ids(&l, false)[0], "short");
        l[0].running = false;
        assert!(ids(&l, false).is_empty(), "no game test runs");
    }

    #[test]
    fn a_job_beside_a_game_test_respects_an_exclusive_entry_ahead() {
        let usual = times(&[("cargo build", 600), ("cargo test", 60), ("game.exe --quick", 300)]);
        let l = [
            runs(game_test("g", 1), NOW), Ticket { exclusive: true, ..entry("x", "shaders.exe", 2, &["x"]) },
            entry("long", "cargo build", 3, &["l"]), entry("short", "cargo test", 4, &["t"]),
        ];
        let ids = |used: usize, usual: &HashMap<String, u64>| companions(&l, false, usual, &HashMap::from([("x".to_string(), used)]), NOW).iter().map(|t| ticket_id(t)).collect::<Vec<_>>();
        // The short one ends before the game test should, so it needs no pass.
        assert_eq!(ids(PASSES, &usual), ["short"]);
        assert!(line_ahead(&l[2], &l, false, &usual, &HashMap::new(), NOW) > 0);
        // Nobody knows how long the game test takes: only the passes are left.
        let unknown = times(&[("cargo build", 600), ("cargo test", 60)]);
        assert_eq!(ids(0, &unknown), ["short"]);
        assert!(ids(PASSES, &unknown).is_empty());
    }

    #[test]
    fn short_jobs_cannot_keep_a_game_test_out() {
        let usual = times(&[("cargo build", 600), ("cargo test", 60), ("script", 300)]);
        let game = game_test("g", 1);
        let build = |n: &str, ago: u64| runs(entry(n, "cargo build", 1, &[n]), NOW - ago);
        let script = runs(entry("s", "script", 1, &["s"]), NOW);
        let ready = |on: &[&Ticket]| ready_at(&game, on, &usual, NOW);
        // One suitable job may stay, so nothing is waited for and nothing fits.
        assert_eq!(ready(&[&build("a", 0)]), None);
        // Of two suitable ones the first to end is enough; an unsuitable one must end.
        assert_eq!(ready(&[&build("a", 0), &build("b", 300_000)]), Some(NOW + 300_000));
        assert_eq!(ready(&[&build("a", 0), &script]), Some(NOW + 300_000));
        let new = runs(entry("n", "mystery", 1, &["n"]), NOW);
        assert_eq!(ready(&[&build("a", 0), &new]), None, "unknown");
        let short = entry("s1", "cargo test", 2, &["s1"]);
        let ahead = |line: &[Ticket], used: usize| line_ahead(&line[2], line, false, &usual, &HashMap::from([("g".to_string(), used)]), NOW);
        let line = [build("a", 0), game.clone(), short.clone()];
        assert_eq!(ahead(&line, 0), 0);
        assert!(ahead(&line, PASSES) > 0, "two went past: the game test is next");
        assert_eq!(line_ahead(&game, &line, false, &usual, &HashMap::new(), NOW), 0);
        // While an unsuitable job runs, a job that ends before it still goes first.
        let line = [script.clone(), game.clone(), short];
        assert_eq!(ahead(&line, PASSES), 0);
    }

    #[test]
    fn a_suitable_job_starts_while_a_game_test_waits() {
        let job = |name: &str, cmd: &str, created: u64, lock: &str| Ticket {
            path: PathBuf::from(name), cmd: cmd.into(), created, place: created, kind: "run".into(), locks: vec![lock.into()], ..Default::default()
        };
        let script = Ticket { running: true, started: NOW - 60_000, ..job("script", "pwsh long.ps1", 1, "s") };
        let long = |name: &str, created: u64, lock: &str| job(name, "cargo test", created, lock);
        let usual: HashMap<String, u64> = [("pwsh long.ps1", 600), ("cargo test", 1200)].iter().map(|(k, v)| (k.to_string(), *v)).collect();
        let none = HashMap::new();
        let next = |l: &[Ticket], n: &str| beside_next(l.iter().find(|t| t.path == Path::new(n)).unwrap(), l, false, &usual, &none, NOW);
        let line = vec![script.clone(), game_test("g", 2), job("plain", "pwsh other.ps1", 3, "p"), long("a", 4, "a"), long("b", 5, "b")];
        assert!(next(&line, "a"), "past the test and the script stuck behind it");
        assert!(!next(&line, "b"), "one at a time");
        assert!(!next(&line, "plain"), "does not suit a game test");
        let f = forecast(&line, (3, 0), &usual, false, &none, NOW);
        assert_eq!(f[Path::new("a")].0, Some(NOW));
        assert_eq!(f[Path::new("g")].0, Some(NOW + 540_000), "the test starts when the script ends, as before");

        let mut on = line.clone();
        on[3].running = true;
        on[3].started = NOW;
        assert!(!next(&on, "b"), "a second one would keep the test out");
        let mut alone = line.clone();
        alone.remove(0);
        assert!(!next(&alone, "a"), "nothing keeps the test out: it goes first");
        let mut same = line.clone();
        same[1].locks = vec!["a".into()];
        assert!(!next(&same, "a"), "shares the test's lock");
        assert!(next(&same, "b"));
        let mut excl = line.clone();
        excl.push(Ticket { exclusive: true, ..job("x", "bench", 2, "x") });
        assert!(!next(&excl, "a"), "never past an exclusive run");
        let mut first = line;
        first.push(job("early", "pwsh early.ps1", 1, "e"));
        assert!(!next(&first, "a"), "a job ahead of the test keeps its turn");
    }

    #[test]
    fn one_command_in_two_repos_keeps_two_estimates() {
        let t = |cwd: &str| Ticket { cmd: "go test ./...".into(), cwd: cwd.into(), kind: "run".into(), locks: vec![cwd.to_lowercase()], ..Default::default() };
        let (small, big) = (t(r"F:\Small"), t(r"F:\Big"));
        let mut usual = HashMap::from([(duration_key(&small), 7), (duration_key(&big), 900)]);
        assert_eq!((usual_ms(&small, &usual), usual_ms(&big, &usual)), (Some(7_000), Some(900_000)));
        assert_eq!(duration_key(&small), duration_key(&t("f:/small/")));
        usual.remove(&duration_key(&big));
        assert_eq!(usual_ms(&big, &usual), None);
        usual.insert("go test ./...".into(), 24);
        assert_eq!(usual_ms(&big, &usual), Some(24_000), "what was remembered before still helps");
    }

    #[test]
    fn the_forecast_puts_suitable_jobs_beside_a_game_test() {
        let usual = times(&[("cargo build", 240), ("cargo test", 120), ("game.exe --quick", 300), ("script", 60)]);
        let start = |l: &[Ticket], usual: &HashMap<String, u64>, n: &str| forecast(l, (3, 0), usual, false, &HashMap::new(), NOW)[&PathBuf::from(n)].0;
        let l = [
            runs(game_test("g", 1), NOW), entry("script", "script", 2, &["s"]), entry("long", "cargo build", 3, &["l"]), entry("short", "cargo test", 4, &["t"]),
        ];
        assert_eq!(start(&l, &usual, "short"), Some(NOW));
        assert_eq!(start(&l, &usual, "long"), Some(NOW + 120_000));
        assert_eq!(start(&l, &usual, "script"), Some(NOW + 300_000));
        // With no time known for the test, only the first is sure.
        let unknown = times(&[("cargo build", 240), ("cargo test", 120), ("script", 60)]);
        assert_eq!(start(&l, &unknown, "short"), Some(NOW));
        assert_eq!((start(&l, &unknown, "long"), start(&l, &unknown, "script")), (None, None));
        // A waiting game test starts beside the one suitable job, or once an unsuitable one ended.
        let wait = |cmd: &str| start(&[runs(entry("r", cmd, 1, &["r"]), NOW), game_test("g", 2)], &usual, "g");
        assert_eq!(wait("cargo build"), Some(NOW));
        assert_eq!(wait("script"), Some(NOW + 60_000));
    }

    #[test]
    fn a_start_leaves_room_for_what_running_jobs_still_need() {
        let mut memory = serde_json::Map::new();
        learn(&mut memory, "big".into(), 12_000, true, 1);
        learn(&mut memory, "small".into(), 1_000, true, 1);
        let (big, small, new) = (entry("b", "big", 1, &[]), entry("s", "small", 2, &[]), entry("n", "never seen", 3, &[]));
        // Just started, it uses 2 of its 12 GB; one past its usual need counts as done growing.
        assert_eq!(still_needed(&small, &[(&big, 2.0)], &memory), 11.0);
        assert_eq!(still_needed(&small, &[(&big, 14.0)], &memory), 1.0);
        assert_eq!(still_needed(&new, &[(&new, 1.0)], &memory), 2.0 * UNKNOWN_GB - 1.0);
        assert_eq!(still_needed(&game_test("g", 4), &[], &memory), 0.0);
        learn(&mut memory, "gradlew build".into(), 1_000, true, 1);
        assert_eq!(still_needed(&entry("j", "gradlew build", 5, &[]), &[], &memory), UNKNOWN_GB);
        // Less in a finished run lowers it a step, less in a running one does not.
        learn(&mut memory, "big".into(), 3_000, false, 2);
        assert_eq!(memory["big"]["mb"], 12_000);
        learn(&mut memory, "big".into(), 3_000, true, 3);
        assert_eq!(memory["big"]["mb"], 9_600);
    }

    #[test]
    fn a_job_object_lists_what_a_runner_started() {
        assert!(job_members(std::process::id()).is_empty());
        track_children();
        let mut c = std::process::Command::new("cmd").args(["/c", "ping -n 6 127.0.0.1 >nul"]).spawn().unwrap();
        let all = job_members(std::process::id());
        assert!(all.contains(&std::process::id()) && all.contains(&c.id()), "{all:?}");
        // Found without the process list, as when the parent link is gone.
        assert!(members(std::process::id(), &[]).contains(&c.id()));
        end_tree(c.id());
        let _ = c.wait();
    }

    #[test]
    fn a_waiting_job_that_was_ended_gets_its_place_back_once() {
        let dir = std::env::temp_dir().join(format!("agentmon-lost-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = |file: &str, cmd: &str, at: u64| Ticket { path: dir.join(file), session: "a".into(), ..entry("x", cmd, at, &[]) };
        let old = job("100-1.json", "cargo test", 100);
        keep_place(&old);
        assert!(!reclaim(&job("300-3.json", "cargo build", 300)), "another job");
        let again = job("400-4.json", "cargo test", 400);
        assert!(reclaim(&again));
        assert_eq!(read_place(&again.path), Some(100));
        assert!(!reclaim(&job("500-5.json", "cargo test", 500)), "used up");
        keep_place(&Ticket { running: true, ..old });
        assert!(!reclaim(&job("600-6.json", "cargo test", 600)), "it had its turn");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_running_game_test_can_turn_exclusive() {
        let dir = std::env::temp_dir().join(format!("agentmon-exclusive-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let game = Ticket { path: dir.join("1-1.json"), expect: 90_000, ..runs(game_test("g", 100_000), 100_000) };
        assert!(write_ticket(&game));
        let read = || read_tickets_in(&dir, &HashMap::new());
        let build = entry("a", "cargo build", 200_000, &[]);
        let c = Config { max_slots: Some(3), ..cfg() };
        let starts = |l: &[Ticket]| admissible(&build, l, &c, &ROOMY, 1, 0, NOW, &HashMap::new());
        let l = read();
        assert!(l[0].game_test && !l[0].exclusive && l[0].expect == 90_000 && starts(&l));
        std::fs::write(exclusive_file(&game.path), "").unwrap();
        // Its runner writes the ticket again from its own copy.
        assert!(write_ticket(&game));
        let l = read();
        assert!(l[0].exclusive && !l[0].game_test && !starts(&l));
        remove_ticket(&game.path);
        assert!(!exclusive_file(&game.path).exists());
        // A ticket from before these fields.
        std::fs::write(dir.join("2-2.json"), r#"{"pid":1,"created":5,"cmd":"cargo build","state":"waiting","kind":"run","exclusive":true}"#).unwrap();
        let l = read();
        assert!(l[0].exclusive && !l[0].game_test && !l[0].beside_game && l[0].expect == 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_test_keeps_its_priority_and_the_job_beside_it_drops() {
        let p = |pid, ppid, exe: &str| Proc { pid, ppid, exe: exe.into() };
        // One agent session (1) runs the test (11 > 13) and another command (21 > 23); 31 is outside the gate.
        let procs = [p(4_000_001, 0, "claude.exe"), p(4_000_011, 4_000_001, "agentmon-run.exe"), p(4_000_013, 4_000_011, "game.exe"), p(4_000_021, 4_000_001, "agentmon-run.exe"),
            p(4_000_023, 4_000_021, "cargo.exe"), p(4_000_031, 0, "cargo.exe")];
        let game = Ticket { pid: 4_000_011, ..runs(game_test("g", 1), 1) };
        let build = Ticket { pid: 4_000_021, ..runs(entry("b", "cargo build", 1, &[]), 1) };
        let hold = Ticket { pid: 4_000_001, kind: "hold".into(), ..build.clone() };
        let low = |running: &[&Ticket], outs: &[u32], playing: bool| {
            let mut l: Vec<u32> = to_lower(&procs, running, outs, playing).into_iter().map(|p| p - 4_000_000).collect();
            l.sort_unstable();
            l
        };
        assert_eq!(low(&[&game, &build], &[], false), [21, 23]);
        assert_eq!(low(&[&game, &hold], &[], false), [21, 23], "the hold's session also runs the test");
        let exclusive = Ticket { exclusive: true, game_test: false, ..game.clone() };
        assert_eq!(low(&[&exclusive, &build], &[4_000_031], false), [21, 23, 31]);
        assert!(low(&[&game], &[], false).is_empty());
        assert_eq!(low(&[&game, &build], &[], true), [11, 13, 21, 23], "the user's own game comes first");
        assert_eq!(low(&[&build], &[4_000_031], false), [21, 23, 31], "without a test everything drops");
        // A process its script already set to Idle is never raised.
        assert_eq!((to_give_back(IDLE_PRIORITY_CLASS), to_give_back(0x20)), (0, 0x20));
    }

    #[test]
    fn a_tests_own_game_is_not_the_user_playing() {
        let p = |pid, ppid, exe: &str| Proc { pid, ppid, exe: exe.into() };
        // 13 runs under the test, 15 was left by a launcher that ended, 17 was started by the user from the desktop (3).
        let procs = [p(4_000_003, 0, "explorer.exe"), p(4_000_011, 1, "agentmon-run.exe"), p(4_000_013, 4_000_011, "game.exe"), p(4_000_015, 4_000_099, "game.exe"), p(4_000_017, 4_000_003, "game.exe")];
        let game = Ticket { pid: 4_000_011, ..runs(game_test("g", 1), 1000) };
        let own = |pid: u32, born: u64, t: &Ticket| gate_game(4_000_000 + pid, &procs, std::slice::from_ref(t), |p| Some(if p == 4_000_003 { 10 } else { born }));
        assert!(own(13, 2000, &game));
        assert!(own(15, 2000, &game) && !own(15, 900, &game), "only one that began after the test did");
        assert!(!own(17, 2000, &game), "the user's game counts during a test too");
        assert!(own(15, 2000, &Ticket { exclusive: true, game_test: false, ..game.clone() }));
        let plain = Ticket { game_test: false, ..game.clone() };
        assert!(own(13, 2000, &plain) && !own(15, 2000, &plain));
        assert!(!own(13, 2000, &Ticket { running: false, ..game }));
    }

    #[test]
    fn a_job_overran_past_twice_what_was_said_and_a_minute() {
        assert!(!overran(0, 9_000_000), "nothing was said");
        assert!(!overran(30_000, 80_000), "under a minute more");
        assert!(!overran(600_000, 1_100_000));
        assert!(overran(600_000, 1_300_000));
        // Past runs count more than what was said.
        let t = Ticket { expect: 5_000, ..entry("a", "cargo test", 1, &[]) };
        assert_eq!(usual_ms(&t, &HashMap::new()), Some(5_000));
        assert_eq!(usual_ms(&t, &times(&[("cargo test", 60)])), Some(60_000));
    }
}
