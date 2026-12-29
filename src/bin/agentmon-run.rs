//! agentmon-run: take turns on the machine through agentMon's build gate.
//!
//!   agentmon-run [OPTIONS] -- <command> [args...]        run one heavy command when a slot is free
//!   agentmon-run batch [OPTIONS] -- "<cmd>" "<cmd>" ...  one slot for several commands, run back to back
//!   agentmon-run hold [OPTIONS] [--for 30m]               reserve a slot for this session's next commands
//!   agentmon-run release                                  give this session's reserved slot back
//!   agentmon-run status [--json]                          print the queue, with estimated start and end times
//!   agentmon-run checkin [--session NAME]                 what this agent should know now (exclusive runs, its entries)
//!   agentmon-run guide                                    how agents use the gate
//!
//! OPTIONS: --session NAME   who this is (default: KITTEN_SESSION, else the folder name)
//!          --exclusive      take every slot (only for tests that need a quiet machine or launch a game)
//!          --lock NAME      never run at the same time as another job with this lock (repeatable). Every entry
//!                           also locks what it could collide on: a cargo or MSBuild build its output folder,
//!                           anything else its git repo and that repo's cargo output folder. --lock none: skip that
//!          --after-game     wait while the user plays a game: keep this place in line (others behind may go
//!                           first meanwhile), then take the next free slot when the game ends
//!          --wait-max MIN   give up after waiting this many minutes (exit 3)
//!          --keep-going     (batch) run the rest after a failure
//!
//! While an agent holds a slot, every agentmon-run from the same Claude Code session with the same --session name
//! starts at once, inside the reservation, so a series of tests cannot lose its turn between steps. Other agents of
//! that session (sub-agents share its process) use their own names and wait their turn. A hold ends with `release`, when
//! its time is up, or when the session closes. Waiting lines go to stderr; commands keep this console.
//!
//! Exit codes: the command's own; 2 usage; 3 gave up (--wait-max); 4 canceled by the user from the agentMon widget
//! (a queued entry taken out of the line, or a running one stopped): do not start it again on your own.
#![allow(dead_code)]

#[path = "../crash.rs"]
mod crash;
#[path = "../gate.rs"]
mod gate;
#[path = "../gpu.rs"]
mod gpu;
#[path = "../live.rs"]
mod live;

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use gate::{Config, CpuMeter, Ticket};

fn usage() -> ExitCode {
    eprintln!("usage: agentmon-run [--session NAME] [--exclusive] [--lock NAME] [--after-game] [--wait-max MIN] -- <command> [args...]");
    eprintln!("       agentmon-run batch [OPTIONS] [--keep-going] -- \"<cmd>\" \"<cmd>\" ...");
    eprintln!("       agentmon-run hold [OPTIONS] [--for 30m]");
    eprintln!("       agentmon-run release | status [--json] | checkin | guide");
    ExitCode::from(2)
}

fn ordinal(n: usize) -> String {
    let s = match (n % 10, n % 100) {
        (1, x) if x != 11 => "st",
        (2, x) if x != 12 => "nd",
        (3, x) if x != 13 => "rd",
        _ => "th",
    };
    format!("{n}{s}")
}

/// "30m", "90", "1h30m", "45s" -> milliseconds (a bare number = minutes).
fn parse_duration(s: &str) -> Option<u64> {
    if let Ok(m) = s.parse::<u64>() {
        return Some(m * 60_000);
    }
    let (mut total, mut num) = (0u64, String::new());
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else {
            let n: u64 = num.parse().ok()?;
            num.clear();
            total += match c {
                'h' => n * 3_600_000,
                'm' => n * 60_000,
                's' => n * 1_000,
                _ => return None,
            };
        }
    }
    num.is_empty().then_some(total)
}

struct Opts {
    session: String,
    exclusive: bool,
    locks: Vec<String>,
    wait_max: Option<Duration>,
    keep_going: bool,
    hold_for: u64,
    after_game: bool,
}

fn repo_root(cwd: &str) -> Option<String> {
    let out = Command::new("git").args(["-C", cwd, "rev-parse", "--path-format=absolute", "--git-common-dir"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let common = String::from_utf8_lossy(&out.stdout).trim().replace('/', "\\");
    let p = std::path::Path::new(&common);
    Some(if p.file_name().is_some_and(|n| n == ".git") { p.parent()?.display().to_string() } else { common })
}

/// A path as a lock key: `..` and `.` resolved, lowercase, backslashes, no trailing slash.
fn norm(p: &std::path::Path) -> String {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => { out.pop(); }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out.display().to_string().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// A command line's words: split on spaces, except inside double quotes (which are dropped).
fn words_of(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// What a command could collide on, as locks. A cargo build: the folder it builds into (`--target-dir`,
/// CARGO_TARGET_DIR, else its workspace's `target`), so builds into different folders run side by side. An MSBuild
/// or dotnet build: its project folder (obj and bin live there). Anything else (a script, a hold): its git repo (or
/// folder) and the cargo output folder it would use, since what it runs cannot be told from outside.
fn auto_locks(cmd: &[String], cwd: &str, target_env: Option<String>) -> Vec<String> {
    use std::path::{Path, PathBuf};
    let base = Path::new(cwd);
    let abs = |s: &str| -> PathBuf { let p = Path::new(s.trim_matches('"')); if p.is_absolute() { p.to_path_buf() } else { base.join(p) } };
    // Each argument as given (a path may hold spaces), then the words of any argument that is a whole command line
    // itself (cmd /c "...", powershell -Command "..."), split on spaces outside quotes.
    let split: Vec<String> = cmd.iter().filter(|c| c.contains(char::is_whitespace)).flat_map(|c| words_of(c)).collect();
    let words: Vec<&str> = cmd.iter().map(String::as_str).chain(split.iter().map(String::as_str)).collect();
    let tool = |w: &str| Path::new(w.trim_matches('"')).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let flag = |name: &str| -> Option<&str> {
        words.iter().enumerate().find_map(|(i, w)| {
            w.strip_prefix(&format!("{name}=")).or_else(|| (*w == name).then(|| words.get(i + 1).copied()).flatten())
        })
    };
    let env_target = target_env.filter(|v| !v.is_empty()).map(|v| abs(&v));
    // The outermost cargo workspace above `start`, else the nearest package: where its `target` folder is.
    let cargo_out = |start: &Path| -> Option<String> {
        let (mut nearest, mut workspace) = (None, None);
        for d in start.ancestors() {
            if let Ok(t) = std::fs::read_to_string(d.join("Cargo.toml")) {
                nearest.get_or_insert(d.to_path_buf());
                if t.contains("[workspace]") {
                    workspace = Some(d.to_path_buf());
                }
            }
        }
        workspace.or(nearest).map(|r| format!("out:{}", norm(&r.join("target"))))
    };
    if words.iter().any(|w| tool(w) == "cargo") {
        if let Some(d) = flag("--target-dir").map(|d| abs(d)).or(env_target.clone()) {
            return vec![format!("out:{}", norm(&d))];
        }
        let start = flag("--manifest-path").and_then(|m| abs(m).parent().map(Path::to_path_buf)).unwrap_or_else(|| base.to_path_buf());
        if let Some(o) = cargo_out(&start) {
            return vec![o];
        }
    } else if words.iter().any(|w| matches!(tool(w).as_str(), "msbuild" | "dotnet")) {
        let proj = words.iter().find(|w| { let l = w.to_lowercase(); [".sln", ".slnx", ".csproj", ".vcxproj", ".fsproj"].iter().any(|e| l.trim_matches('"').ends_with(e)) });
        let dir = proj.and_then(|p| abs(p).parent().map(Path::to_path_buf)).unwrap_or_else(|| base.to_path_buf());
        return vec![format!("out:{}", norm(&dir))];
    }
    let mut l = vec![repo_root(cwd).map(|r| r.to_lowercase()).unwrap_or_else(|| norm(base))];
    l.extend(env_target.map(|d| format!("out:{}", norm(&d))).or_else(|| cargo_out(base)));
    l
}
fn snapshot() -> (Vec<live::Proc>, Vec<Ticket>) {
    let procs = live::processes();
    let tickets = {
        let alive: HashMap<u32, &live::Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        gate::read_tickets(&alive)
    };
    (procs, tickets)
}

const CANCELED: u8 = 4;

/// False when the user took the ticket out from the widget. A ticket gone any other way (a cleanup that took this
/// runner for dead) is put back, so the command keeps its place.
fn still_mine(t: &Ticket) -> bool {
    if t.path.exists() {
        return true;
    }
    if gate::take_cancel(&t.path) {
        return false;
    }
    gate::write_ticket(t);
    gate::log(&format!("{} was gone without a cancel from the widget; put back", gate::ticket_id(t)));
    true
}

fn canceled() -> ExitCode {
    gate::count("gate.jobs.canceled", 1);
    eprintln!("agentmon-run: canceled by the user from the agentMon widget (exit 4); do not start it again on your own");
    ExitCode::from(CANCELED)
}

/// Wait in line until the gate admits `ticket`, then mark it running. Err(3): gave up; Err(4): the user took it
/// out of the line (its ticket file is gone).
fn wait_turn(ticket: &mut Ticket, opts: &Opts) -> Result<(), u8> {
    let cfg = Config::load();
    let mut cpu = CpuMeter::default();
    cpu.sample();
    let began = Instant::now();
    let (mut last_note, mut last_print) = (String::new(), Instant::now() - Duration::from_secs(60));
    loop {
        std::thread::sleep(Duration::from_millis(1000));
        if !still_mine(ticket) {
            return Err(CANCELED);
        }
        let load = cpu.sample();
        let m = gate::machine();
        let (procs, tickets) = snapshot();
        let runners: HashSet<u32> = tickets.iter().map(|t| t.pid).collect();
        let paused: HashSet<u32> = gate::read_paused(&gate::paused_file()).into_keys().collect();
        let outs = gate::outsiders(&procs, &cfg, &runners);
        let jobs = tickets.iter().filter(|t| t.running).count() + outs.iter().filter(|o| !paused.contains(&o.pid)).count();
        // During a game, --after-game entries keep their place without holding up the line behind them.
        let game = gate::gaming_now();
        let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
        let now = gate::now_ms();
        // A short job may use a free slot while an exclusive entry waits for the running ones to finish.
        let usual = gate::durations();
        let fits = !ticket.exclusive && gate::fits_before(gate::usual_ms(ticket, &usual), gate::drain_end(&running, &usual, now), now);
        let ahead = tickets.iter().filter(|t| !t.running && !gate::parked(t, game.is_some()) && (t.created, t.pid) < (ticket.created, ticket.pid) && gate::holds_up(t, ticket, &running, fits)).count();
        if let Some(g) = game.as_deref().filter(|_| ticket.after_game) {
            let note = format!("waiting for {g} to end; keeps its place and takes the next free slot after the game");
            if note != last_note || last_print.elapsed() > Duration::from_secs(300) {
                eprintln!("agentmon-run: {note}");
                last_note = note;
                last_print = Instant::now();
            }
            if opts.wait_max.is_some_and(|w| began.elapsed() > w) {
                eprintln!("agentmon-run: gave up after waiting {} min", began.elapsed().as_secs() / 60);
                let _ = std::fs::remove_file(&ticket.path);
                return Err(3);
            }
            continue;
        }
        if ahead == 0 && gate::admissible(ticket, &tickets, &cfg, &m, jobs, gate::last_admit(), now) {
            // One admission at a time across all runners: a lock file only one of them can create.
            let lock_path = gate::dir().join("gate-admit.lock");
            if let Ok(meta) = std::fs::metadata(&lock_path) {
                if meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|e| e > Duration::from_secs(15)) {
                    let _ = std::fs::remove_file(&lock_path);
                }
            }
            if OpenOptions::new().write(true).create_new(true).open(&lock_path).is_ok() {
                if !still_mine(ticket) {
                    let _ = std::fs::remove_file(&lock_path);
                    return Err(CANCELED);
                }
                ticket.running = true;
                ticket.started = now;
                if ticket.kind == "hold" {
                    ticket.expires = now + opts.hold_for;
                }
                gate::write_ticket(ticket);
                let _ = std::fs::write(gate::last_admit_file(), now.to_string());
                let _ = std::fs::remove_file(&lock_path);
                gate::log(&format!("started {} ({}{} \"{}\") after {} s in line", gate::ticket_id(ticket), ticket.kind, if ticket.exclusive { ", exclusive" } else { "" }, ticket.session, now.saturating_sub(ticket.created) / 1000));
                let kind = match ticket.kind.as_str() { "hold" => "gate.holds", "batch" => "gate.batches", _ => "gate.jobs" };
                for (name, on) in [(kind, true), ("gate.jobs.exclusive", ticket.exclusive), ("gate.jobs.after_game", ticket.after_game)] {
                    if on {
                        gate::count(name, 1);
                    }
                }
                gate::count("gate.wait_minutes", now.saturating_sub(ticket.created) / 1000);
                if began.elapsed() > Duration::from_secs(2) {
                    eprintln!("agentmon-run: slot free after {} s", began.elapsed().as_secs());
                }
                return Ok(());
            }
            continue;
        }
        let why = if let Some(x) = tickets.iter().find(|t| t.running && t.exclusive) {
            format!("\"{}\" runs exclusive (has run {} min)", x.session, now.saturating_sub(x.started) / 60_000)
        } else if ticket.exclusive && jobs > 0 {
            format!("waiting for the machine to clear ({jobs} running)")
        } else if let Some((t, l)) = tickets.iter().filter(|t| t.running).find_map(|t| t.locks.iter().find(|l| ticket.locks.contains(l)).map(|l| (t, l))) {
            format!("\"{}\" is using {}", t.session, l.strip_prefix("out:").map(|o| format!("the build folder {o}")).unwrap_or_else(|| l.clone()))
        } else {
            format!("{jobs} heavy job{} running, CPU {load:.0}%, {:.1} GB free", if jobs == 1 { "" } else { "s" }, m.free_gb)
        };
        let mut note = if ahead > 0 { format!("waiting for a slot: {} in line; {why}", ordinal(ahead + 1)) } else { format!("waiting for a slot: next in line; {why}") };
        let plan = gate::forecast(&tickets, gate::slots(&cfg, &m), &gate::durations(), game.is_some(), now);
        if let Some((Some(s), _)) = plan.get(&ticket.path) {
            note += &format!("; starts in {} (estimate from past runs)", about(s.saturating_sub(now)));
        }
        // Heads-up: an exclusive run is next; only jobs that finish before the machine drains start before it.
        let mut line: Vec<&Ticket> = tickets.iter().filter(|t| !t.running && !gate::parked(t, game.is_some())).collect();
        line.sort_by_key(|t| (t.created, t.pid));
        if let Some(x) = line.first().filter(|x| x.exclusive && x.path != ticket.path) {
            let took = plan.get(&x.path).and_then(|p| Some(p.1? - p.0?)).map(|d| format!(", usually {}", about(d))).unwrap_or_default();
            note += &format!("; an exclusive run by \"{}\" is next and takes every slot{took}", x.session);
        }
        // Reprint when the reason changes, not when only the numbers in it move.
        let key: String = note.chars().filter(|c| !c.is_ascii_digit() && *c != '.').collect();
        if key != last_note || last_print.elapsed() > Duration::from_secs(60) {
            eprintln!("agentmon-run: {note}");
            last_note = key;
            last_print = Instant::now();
        }
        if opts.wait_max.is_some_and(|w| began.elapsed() > w) {
            eprintln!("agentmon-run: gave up after waiting {} min", began.elapsed().as_secs() / 60);
            let _ = std::fs::remove_file(&ticket.path);
            return Err(3);
        }
    }
}

/// "about 12 min", "under a minute".
fn about(ms: u64) -> String {
    match ms / 60_000 {
        0 => "under a minute".into(),
        n => format!("about {n} min"),
    }
}

const GUIDE: &str = "\
agentMon build gate: how agents use it (agentmon-run guide prints this; it always matches the installed gate)

- Every heavy command goes through the gate: agentmon-run --session \"<your kitten session name>\" -- <command>.
  It waits its turn, runs the command, and passes its exit code through. Never start heavy work beside it.
- Slots: up to N jobs run at once (gate.json maxSlots; agentmon-run status shows the queue). While two or more
  share the machine they all drop to Low priority; the one left gets its own priority back.
- Collisions are handled for you: every entry locks what it could collide on (a cargo or MSBuild build its
  output folder, anything else its git repo and that repo's cargo output folder). Builds into different folders
  run side by side. For parallel builds of one repo, give each its own output folder (a worktree, --target-dir).
  --lock NAME adds a shared resource (a device, a port, a test database); --lock none only for a job that is
  safe beside anything.
- --exclusive takes every slot: it waits for an empty machine and nothing starts beside it (while it waits, only jobs
  known to finish before the running ones may use a free slot). Only for a test that
  needs a quiet machine (timing, benchmarks) or that launches a game. Never just because it seems safer.
- --after-game: work that must not run while the user plays; it keeps its place and goes when the game ends.
- Holds, for a series that must not be split: agentmon-run hold --session NAME --for 45m, run the steps with
  the same --session, then agentmon-run release --session NAME. Always release.
- Batches: agentmon-run batch -- \"cmd 1\" \"cmd 2\" (stops at the first failure unless --keep-going).
- Don't hog the queue: at most one waiting entry per sub-agent or task, and never more than two per agent.
  Split long series into separate entries so others can run in between. Use --wait-max MIN on steps that can hang.
- Put a time limit inside every script that waits on something (a browser, a server, a download): --wait-max only
  limits the wait in line. A running job whose processes use almost no CPU for 10 minutes is marked stalled (on the
  Queue page, in gate.log and in its own output); if yours is, stop it and fix it.
- A script that runs inside a gate job may call agentmon-run again: it runs at once in the job's slot, it does not
  queue behind it. Do not wrap a script in agentmon-run when it already queues its own steps.
- Plan with the queue: agentmon-run status (or status --json) shows each entry, its locks, and when it should
  start and end, estimated from past runs of the same command. A waiting entry prints why it waits, its
  estimated start, and a heads-up when an exclusive run is next.
- Exit 4 = the user canceled or stopped the entry from the agentMon widget: do not start it again on your own;
  tell the user. Exit 3 = gave up (--wait-max).
";

/// Runs a command to its end. Once a minute it adds up the CPU its process tree used, and marks the ticket stalled
/// while that stays near zero (gate::StallWatch): the Queue page and gate.log show it, and this output says so.
fn run_watched(c: &mut Command, ticket: Option<&Ticket>) -> std::io::Result<std::process::ExitStatus> {
    let Some(mut t) = ticket.cloned() else { return c.status() };
    let mut child = c.spawn()?;
    let mut watch = gate::StallWatch::default();
    let mut next = Instant::now() + Duration::from_secs(60);
    let mark = |t: &mut Ticket, at: u64| {
        if t.path.exists() {
            t.stalled = at;
            gate::write_ticket(t);
        }
    };
    loop {
        if let Some(s) = child.try_wait()? {
            if t.stalled != 0 {
                mark(&mut t, 0);
            }
            return Ok(s);
        }
        std::thread::sleep(Duration::from_millis(500));
        if Instant::now() < next {
            continue;
        }
        next += Duration::from_secs(60);
        let procs = live::processes();
        let cpu = gate::tree_cpu(child.id(), &procs, live::cpu_ms);
        let stalled = watch.sample(&cpu);
        if stalled == (t.stalled != 0) {
            continue;
        }
        mark(&mut t, if stalled { gate::now_ms() } else { 0 });
        let msg = if stalled {
            format!("looks stalled: under {} s of CPU in {} minutes. If it hangs, stop it and fix it (a time limit on each wait)", gate::STALL_CPU_MS / 1000, gate::STALL_MINUTES)
        } else {
            "is working again".to_string()
        };
        eprintln!("agentmon-run: this job {msg}");
        gate::log(&format!("{} (\"{}\") {msg}", gate::ticket_id(&t), t.session));
    }
}

fn exit_of(s: std::io::Result<std::process::ExitStatus>, what: &str) -> u8 {
    match s {
        Ok(s) => s.code().map(|c| c.clamp(0, 255) as u8).unwrap_or(1),
        Err(e) => {
            eprintln!("agentmon-run: could not start {what}: {e}");
            127
        }
    }
}

fn main() -> ExitCode {
    crash::install("agentmon-run");
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.first().map(String::as_str) {
        Some("hold" | "release" | "batch" | "status" | "guide" | "checkin") => args.remove(0),
        _ => "run".to_string(),
    };
    let split = args.iter().position(|a| a == "--");
    let (opt_args, cmd): (Vec<String>, Vec<String>) = match split {
        Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
        None => (args.clone(), Vec::new()),
    };
    let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
    let mut o = Opts { session: std::env::var("KITTEN_SESSION").unwrap_or_default(), exclusive: false, locks: Vec::new(), wait_max: None, keep_going: false, hold_for: 30 * 60_000, after_game: false };
    let (mut no_auto, mut as_json) = (false, false);
    let mut i = 0;
    while i < opt_args.len() {
        let next = opt_args.get(i + 1).cloned();
        match (opt_args[i].as_str(), next) {
            ("--session", Some(v)) => { o.session = v; i += 1; }
            ("--lock", Some(v)) => {
                match v.as_str() {
                    "none" => no_auto = true,
                    "auto" => {}
                    _ => o.locks.push(v.to_lowercase()),
                }
                i += 1;
            }
            ("--wait-max", Some(v)) => { o.wait_max = v.parse::<u64>().ok().map(|m| Duration::from_secs(m * 60)); i += 1; }
            ("--for", Some(v)) => { o.hold_for = parse_duration(&v).unwrap_or(30 * 60_000).clamp(60_000, 8 * 3_600_000); i += 1; }
            ("--exclusive", _) => o.exclusive = true,
            ("--after-game", _) => o.after_game = true,
            ("--keep-going", _) => o.keep_going = true,
            ("--json", _) => as_json = true,
            _ => return usage(),
        }
        i += 1;
    }
    // Every entry locks what it could collide on, unless `--lock none` says it is safe beside anything.
    if !no_auto && matches!(mode.as_str(), "run" | "batch" | "hold") {
        for l in auto_locks(&cmd, &cwd, std::env::var("CARGO_TARGET_DIR").ok()) {
            if !o.locks.contains(&l) {
                o.locks.push(l);
            }
        }
    }
    let named = !o.session.is_empty();
    if !named {
        o.session = std::path::Path::new(&cwd).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    }
    let _ = std::fs::create_dir_all(gate::queue_dir());
    let me = std::process::id();
    let (procs, tickets) = snapshot();
    let owner = gate::owner_of(me, &procs);

    match mode.as_str() {
        "guide" => {
            print!("{GUIDE}");
            return ExitCode::SUCCESS;
        }
        "checkin" => {
            let now = gate::now_ms();
            // Who checked in when (dropped after a day), so a first check-in can point to the rules.
            let path = gate::dir().join("checkins.json");
            let mut seen: serde_json::Map<String, serde_json::Value> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            seen.retain(|_, v| v.as_u64().is_some_and(|t| now.saturating_sub(t) < 24 * 3_600_000));
            if !named {
                eprintln!("agentmon-run: checkin needs --session \"<your kitten session name>\"");
                return ExitCode::from(2);
            }
            gate::count("gate.checkins", 1);
            let first = !seen.contains_key(&o.session);
            seen.insert(o.session.clone(), now.into());
            let _ = std::fs::write(&path, serde_json::Value::Object(seen).to_string());

            let cfg = Config::load();
            let slots = gate::slots(&cfg, &gate::machine());
            let game = gate::gaming_now();
            let plan = gate::forecast(&tickets, slots, &gate::durations(), game.is_some(), now);
            let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
            let mut line: Vec<&Ticket> = tickets.iter().filter(|t| !t.running).collect();
            line.sort_by_key(|t| (t.created, t.pid));
            let ends = |t: &Ticket| plan.get(&t.path).and_then(|p| p.1).map(|e| format!(", ends in {}", about(e.saturating_sub(now)))).unwrap_or_default();
            println!("agentMon gate check-in for \"{}\": {} of {slots} slots in use, {} waiting{}.", o.session, running.len(), line.len(),
                game.as_deref().map(|g| format!("; game mode ({g} is running): jobs run at Low priority")).unwrap_or_default());
            if first {
                println!("- First check-in today: read the rules with `agentmon-run guide`.");
            }
            if let Some(x) = running.iter().find(|t| t.exclusive) {
                println!("- \"{}\" runs exclusive (has run {} min{}): nothing else starts until it ends.", x.session, now.saturating_sub(x.started) / 60_000, ends(x));
            }
            if let Some(x) = line.iter().find(|t| !gate::parked(t, game.is_some())).filter(|t| t.exclusive) {
                let took = plan.get(&x.path).and_then(|p| Some(p.1? - p.0?)).map(|d| format!(", usually {}", about(d))).unwrap_or_default();
                println!("- Next in line is an exclusive run by \"{}\"{took}: once it starts, nothing else runs until it ends.", x.session);
            }
            let mine: Vec<&Ticket> = tickets.iter().filter(|t| t.session == o.session).collect();
            for t in &mine {
                let (s, _) = plan.get(&t.path).copied().unwrap_or((None, None));
                let when = if t.running { format!("running for {} min{}", now.saturating_sub(t.started) / 60_000, ends(t)) } else {
                    s.map(|s| format!("waiting, starts in {}", about(s.saturating_sub(now)))).unwrap_or_else(|| "waiting, no estimate yet".into())
                };
                println!("- Yours: {} ({when}).", t.cmd);
            }
            let waiting_mine = mine.iter().filter(|t| !t.running).count();
            if waiting_mine > 2 {
                println!("- You have {waiting_mine} entries waiting; keep it to one per sub-agent or task, two at most.");
            }
            if running.len() < slots && !running.iter().any(|t| t.exclusive) && line.is_empty() {
                println!("- The queue is clear: a new entry starts right away (unless it shares a lock with a running job).");
            }
            return ExitCode::SUCCESS;
        }
        "status" => {
            let cfg = Config::load();
            let m = gate::machine();
            let slots = gate::slots(&cfg, &m);
            let game = gate::gaming_now();
            let now = gate::now_ms();
            let plan = gate::forecast(&tickets, slots, &gate::durations(), game.is_some(), now);
            let mut list: Vec<&Ticket> = tickets.iter().collect();
            list.sort_by_key(|t| (!t.running, t.created, t.pid));
            if as_json {
                let secs = |ms: Option<u64>| ms.map(|v| (v.saturating_sub(now) / 1000) as i64);
                let entries: Vec<serde_json::Value> = list.iter().map(|t| {
                    let (s, e) = plan.get(&t.path).copied().unwrap_or((None, None));
                    serde_json::json!({
                        "id": gate::ticket_id(t), "session": t.session, "kind": t.kind, "state": if t.running { "running" } else { "waiting" },
                        "cmd": t.cmd, "exclusive": t.exclusive, "afterGame": t.after_game, "locks": t.locks, "stalled": t.stalled != 0,
                        "waitedSecs": (if t.running { t.started } else { now }).saturating_sub(t.created) / 1000,
                        "runningSecs": if t.running { Some(now.saturating_sub(t.started) / 1000) } else { None },
                        "startsInSecs": if t.running { None } else { secs(s) }, "endsInSecs": secs(e),
                    })
                }).collect();
                println!("{}", serde_json::json!({ "slots": slots, "gaming": game, "entries": entries }));
                return ExitCode::SUCCESS;
            }
            if list.is_empty() {
                println!("queue empty");
            }
            for t in list {
                let state = if t.running { "running" } else { "waiting" };
                let (s, e) = plan.get(&t.path).copied().unwrap_or((None, None));
                let when = match (t.running, s, e) {
                    (true, _, Some(e)) => format!("ends in {}", about(e.saturating_sub(now))),
                    (false, Some(s), _) => format!("starts in {}", about(s.saturating_sub(now))),
                    _ => String::new(),
                };
                let extra = [if t.stalled != 0 { "STALLED: almost no CPU for 10+ min" } else { "" }, if t.exclusive { "exclusive" } else { "" }, if t.locks.is_empty() { "" } else { "locked" }, if t.after_game { "after game" } else { "" }, when.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(", ");
                println!("{state:8} {:6} {:24} {}{}", t.kind, t.session, t.cmd, if extra.is_empty() { String::new() } else { format!("  ({extra})") });
            }
            return ExitCode::SUCCESS;
        }
        "release" => {
            // With a name: only that agent's hold. Without one: every hold of this Claude session, as before.
            let mine: Vec<&Ticket> = tickets.iter().filter(|t| if named { gate::hold_covers(t, owner, &o.session) } else { t.kind == "hold" && t.pid == owner }).collect();
            for t in &mine {
                let _ = std::fs::remove_file(&t.path);
                let held = if t.running { format!(" after {} s held", gate::now_ms().saturating_sub(t.started) / 1000) } else { String::new() };
                gate::log(&format!("removed {}: released by its agent{held}", gate::ticket_id(t)));
            }
            eprintln!("agentmon-run: {}", if mine.is_empty() { "no slot held by this session" } else { "slot released" });
            return ExitCode::SUCCESS;
        }
        _ => {}
    }

    let nested = gate::nested_in(me, &procs, &tickets).cloned();
    if let Some(p) = &nested {
        let what = if mode == "hold" { "a hold is not needed there" } else { "runs at once in its slot" };
        eprintln!("agentmon-run: started from inside a running gate job (\"{}\"); {what}", p.session);
        gate::log(&format!("{} (\"{}\") started a gate command inside itself; {what}", gate::ticket_id(p), p.session));
        if mode == "hold" {
            return ExitCode::SUCCESS;
        }
    }
    // Inside this agent's own reservation, or inside a running gate job: start at once.
    let held = tickets.iter().find(|t| t.running && gate::hold_covers(t, owner, &o.session)).cloned().or(nested);
    if held.is_none() && mode != "hold" {
        if let Some(h) = tickets.iter().find(|t| t.kind == "hold" && t.running && t.pid == owner) {
            eprintln!("agentmon-run: another agent of this Claude session holds a slot (\"{}\"); waiting for a turn. If that hold is yours, pass --session \"{}\"", h.session, h.session);
        }
    }
    if mode == "hold" {
        if let Some(h) = held {
            // Holding already: extend it.
            let mut h = h;
            h.expires = gate::now_ms() + o.hold_for;
            gate::write_ticket(&h);
            eprintln!("agentmon-run: slot already held; extended by {} min", o.hold_for / 60_000);
            return ExitCode::SUCCESS;
        }
        let created = gate::now_ms();
        let mut t = Ticket {
            path: gate::queue_dir().join(format!("{created}-{owner}-hold.json")),
            pid: owner, created, session: o.session.clone(), cwd, cmd: "(reserved for a series of commands)".into(),
            kind: "hold".into(), exclusive: o.exclusive, locks: o.locks.clone(), waiter: me, after_game: o.after_game, ..Default::default()
        };
        gate::write_ticket(&t);
        match wait_turn(&mut t, &o) {
            Err(CANCELED) => return canceled(),
            Err(c) => return ExitCode::from(c),
            Ok(()) => {}
        }
        eprintln!("agentmon-run: slot held for {} min; run commands with agentmon-run as usual, then `agentmon-run release`", o.hold_for / 60_000);
        return ExitCode::SUCCESS;
    }

    if cmd.is_empty() {
        return usage();
    }
    let mut ticket = None;
    if held.is_none() {
        let created = gate::now_ms();
        let mut t = Ticket {
            path: gate::queue_dir().join(format!("{created}-{me}.json")),
            pid: me, created, session: o.session.clone(), cwd, cmd: cmd.join(" "),
            kind: mode.clone(), exclusive: o.exclusive, locks: o.locks.clone(), waiter: me, after_game: o.after_game, ..Default::default()
        };
        gate::write_ticket(&t);
        match wait_turn(&mut t, &o) {
            Err(CANCELED) => return canceled(),
            Err(c) => return ExitCode::from(c),
            Ok(()) => {}
        }
        ticket = Some(t);
    } else if o.exclusive || !o.locks.is_empty() {
        eprintln!("agentmon-run: inside a held slot or a running gate job (its own exclusive / lock settings do not apply)");
    }

    // While it runs, a gone ticket means the user stopped it from the widget (which ended the command's processes).
    let stopped = || ticket.as_ref().is_some_and(|t| !still_mine(t));
    let code = if mode == "batch" {
        let mut first_fail = 0u8;
        for (n, c) in cmd.iter().enumerate() {
            if stopped() {
                break;
            }
            eprintln!("agentmon-run: [{}/{}] {c}", n + 1, cmd.len());
            // As typed: cmd reads its own command line, so the usual argument quoting (\") would reach the command.
            let code = exit_of(run_watched(std::os::windows::process::CommandExt::raw_arg(Command::new("cmd").arg("/C"), c), ticket.as_ref()), c);
            if code != 0 {
                if first_fail == 0 {
                    first_fail = code;
                }
                if !o.keep_going {
                    eprintln!("agentmon-run: stopped after a failure (exit {code})");
                    break;
                }
            }
        }
        first_fail
    } else {
        exit_of(run_watched(Command::new(&cmd[0]).args(&cmd[1..]), ticket.as_ref()), &cmd[0])
    };
    if stopped() {
        return canceled();
    }
    if let Some(t) = ticket {
        let _ = std::fs::remove_file(&t.path);
        let secs = gate::now_ms().saturating_sub(t.started) / 1000;
        gate::log(&format!("finished {}: exit {code} after {secs} s", gate::ticket_id(&t)));
        if code == 0 {
            gate::record_duration(&t.cmd, secs);
        } else {
            gate::count("gate.jobs.failed", 1);
        }
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_like_the_kitten() {
        assert_eq!(parse_duration("30"), Some(30 * 60_000));
        assert_eq!(parse_duration("45s"), Some(45_000));
        assert_eq!(parse_duration("1h30m"), Some(90 * 60_000));
        assert_eq!(parse_duration("2x"), None);
    }

    #[test]
    fn auto_locks_key_on_what_can_collide() {
        let root = std::env::temp_dir().join(format!("agentmon-locks-{}", std::process::id()));
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join("crates\\a")).unwrap();
        std::fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/a\"]\n").unwrap();
        std::fs::write(ws.join("crates\\a\\Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let a = ws.join("crates\\a").display().to_string();
        let out = format!("out:{}", norm(&ws.join("target")));
        // A cargo build in a member crate locks its workspace's target folder.
        assert_eq!(auto_locks(&s(&["cargo", "test", "-p", "a"]), &a, None), vec![out.clone()]);
        // Through a wrapper too (the build-gate idiom), and as one batch string.
        assert_eq!(auto_locks(&s(&["cmd", "/c", "start", "/b", "/wait", "/low", "cargo", "build"]), &a, None), vec![out.clone()]);
        assert_eq!(auto_locks(&s(&["cargo build -p a"]), &a, None), vec![out.clone()]);
        // Another output folder: its own lock, so the two builds can run side by side.
        let other = format!("out:{}", norm(&root.join("t2")));
        assert_eq!(auto_locks(&s(&["cargo", "build", "--target-dir", "..\\..\\..\\t2"]), &a, None), vec![other.clone()]);
        assert_eq!(auto_locks(&s(&["cargo", "build"]), &a, Some(root.join("t2").display().to_string())), vec![other]);
        // A folder with a space stays whole: as its own argument, and quoted inside one command string.
        let spaced = "out:k:\\vs-code output\\vi\\port-launcher-rs".to_string();
        assert_eq!(auto_locks(&s(&["cargo", "test", "-j", "4", "--target-dir", "K:/VS-Code Output/VI/port-launcher-rs"]), &a, None), vec![spaced.clone()]);
        assert_eq!(auto_locks(&s(&["cargo", "test", "--target-dir=K:/VS-Code Output/VI/port-launcher-rs"]), &a, None), vec![spaced.clone()]);
        assert_eq!(auto_locks(&s(&["cmd", "/c", "cargo test --target-dir \"K:/VS-Code Output/VI/port-launcher-rs\""]), &a, None), vec![spaced]);
        // A script in the workspace locks the folder and the cargo output it would use, so it never runs beside a build there.
        let script = auto_locks(&s(&["pwsh", "-File", "test.ps1"]), &ws.display().to_string(), None);
        assert!(script.contains(&out), "{script:?}");
        // MSBuild: the project's folder.
        let sln = ws.join("app\\app.sln").display().to_string();
        assert_eq!(auto_locks(&s(&["msbuild", &sln]), &a, None), vec![format!("out:{}", norm(&ws.join("app")))]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
