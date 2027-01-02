//! agentmon-run: take turns on the machine through agentMon's build gate.
//!
//!   agentmon-run [OPTIONS] -- <command> [args...]        run one heavy command when a slot is free
//!   agentmon-run batch [OPTIONS] -- "<cmd>" "<cmd>" ...  one slot for several commands, run back to back
//!   agentmon-run hold [OPTIONS] [--for 30m]               reserve a slot for this session's next commands
//!   agentmon-run release                                  give this session's reserved slot back
//!   agentmon-run status [--json]                          print the queue, with estimated start and end times
//!   agentmon-run checkin [--session NAME]                 what this agent should know now (exclusive runs, its entries)
//!   agentmon-run exclusive-now [--session NAME]           this agent's running game test compiles shaders after all: it
//!                                                         counts as exclusive until it ends (exit 1: none runs)
//!   agentmon-run guide                                    how agents use the gate
//!
//! OPTIONS: --session NAME   who this is (default: KITTEN_SESSION, else the folder name)
//!          --exclusive      everything stops: take every slot (shader compiling, measurements)
//!          --game-test      a quick game launch whose shaders are already made (run and batch): one compile or unit
//!                           test job may run beside it, at Idle priority
//!          --beside-game    this job may run beside a game test (opens no window or browser, uses no GPU or sound)
//!          --takes 5m       how long you expect it to take (5m, 90s), used until the command has past runs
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

// Like the standard ones, but a closed output is no crash (whatever started this may be gone).
macro_rules! println {
    ($($t:tt)*) => {{ use std::io::Write as _; let _ = writeln!(std::io::stdout(), $($t)*); }};
}
macro_rules! eprintln {
    ($($t:tt)*) => {{ use std::io::Write as _; let _ = writeln!(std::io::stderr(), $($t)*); }};
}

#[path = "../codex_queue.rs"]
mod codex_queue;
#[path = "../codex_todo.rs"]
mod codex_todo;
#[path = "../crash.rs"]
mod crash;
#[path = "../gate.rs"]
mod gate;
#[path = "../gpu.rs"]
mod gpu;
#[path = "../live.rs"]
mod live;
#[path = "../questions.rs"]
mod questions;
#[path = "../transcript.rs"]
mod transcript;

use std::collections::{HashMap, HashSet};
use std::process::{Command, ExitCode};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use gate::{Config, CpuMeter, Ticket};

fn usage() -> ExitCode {
    eprintln!("usage: agentmon-run [--session NAME] [--exclusive | --game-test] [--beside-game] [--takes 5m] [--lock NAME] [--after-game] [--wait-max MIN] -- <command> [args...]");
    eprintln!("       agentmon-run batch [OPTIONS] [--keep-going] -- \"<cmd>\" \"<cmd>\" ...");
    eprintln!("       agentmon-run hold [OPTIONS] [--for 30m]");
    eprintln!("       agentmon-run release | status [--json] | checkin | exclusive-now | guide");
    eprintln!("       --exclusive stops everything (shader compiling, measurements); --game-test is a quick game launch, one compile or unit test job may run beside it");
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
    game_test: bool,
    beside_game: bool,
    /// ms, 0 = not said.
    expect: u64,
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
/// The automatic locks of an entry; for a batch, of every command in it.
fn job_locks(batch: bool, cmd: &[String], cwd: &str, target_env: Option<String>) -> Vec<String> {
    if !batch {
        return auto_locks(cmd, cwd, target_env);
    }
    cmd.chunks(1).flat_map(|c| auto_locks(c, cwd, target_env.clone())).collect()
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
    if !t.running && t.place != t.created {
        gate::save_place(&t.path, t.place);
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
    let mut clear_since: Option<Instant> = None;
    // Seconds spent on each reason to wait, for the log.
    let (mut held, mut tick) = (HashMap::<&str, f64>::new(), Instant::now());
    loop {
        std::thread::sleep(Duration::from_millis(1000));
        if !still_mine(ticket) {
            return Err(CANCELED);
        }
        let load = cpu.sample();
        let m = gate::machine();
        let (procs, tickets) = snapshot();
        gate::take_place(ticket, &tickets);
        let runners: HashSet<u32> = tickets.iter().map(|t| t.pid).collect();
        let paused: HashSet<u32> = gate::read_paused(&gate::paused_file()).into_keys().collect();
        let outs = gate::outsiders(&procs, &cfg, &runners);
        // A test's own game, started through a launcher that ended, is no second job.
        let outside = outs.iter().filter(|o| !paused.contains(&o.pid) && !(o.game && gate::gate_game(o.pid, &procs, &tickets, live::started_ms))).count();
        let jobs = tickets.iter().filter(|t| t.running).count() + outside;
        // During a game, --after-game entries keep their place without holding up the line behind them.
        let game = gate::gaming_now();
        let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
        let now = gate::now_ms();
        let usual = gate::durations();
        let passes = gate::passes();
        let ahead = gate::line_ahead(ticket, &tickets, game.is_some(), &usual, &passes, now);
        // An exclusive entry or game test on a clear machine first lets those jobs start, but waits only seconds for them to do it.
        let yields = jobs == 0 && gate::yields(ticket, &tickets, game.is_some(), &usual, &passes);
        if yields { clear_since.get_or_insert_with(Instant::now); } else { clear_since = None; }
        let yields = clear_since.is_some_and(|c| c.elapsed() < Duration::from_secs(10));
        if let Some(g) = game.as_deref().filter(|_| ticket.after_game) {
            *held.entry("the user's game").or_default() += tick.elapsed().as_secs_f64();
            tick = Instant::now();
            let note = format!("waiting for {g} to end; keeps its place and takes the next free slot after the game");
            if note != last_note || last_print.elapsed() > Duration::from_secs(300) {
                eprintln!("agentmon-run: {note}");
                last_note = note;
                last_print = Instant::now();
            }
            if opts.wait_max.is_some_and(|w| began.elapsed() > w) {
                eprintln!("agentmon-run: gave up after waiting {} min", began.elapsed().as_secs() / 60);
                gate::remove_ticket(&ticket.path);
                return Err(3);
            }
            continue;
        }
        let spare = gate::spare_place(ticket, &tickets, &cfg, &m, jobs, game.is_some(), &usual, &passes, now);
        let beside_next = |tickets: &[Ticket], procs: &[live::Proc], m: &gate::Machine, passes: &HashMap<String, usize>| {
            gate::beside_next(ticket, tickets, game.is_some(), &usual, passes, now) && gate::game_fits_beside(ticket, m, &cfg, tickets, procs)
        };
        let turn = (ahead == 0 || spare || beside_next(&tickets, &procs, &m, &passes)) && !yields;
        let peak = if turn && jobs > 0 { gate::at_peak(&m, ticket, &tickets, &procs) } else { m };
        if turn && gate::admissible(ticket, &tickets, &cfg, &peak, jobs, gate::last_admit(), now, &usual) {
            // One admission at a time across all runners.
            if let Some(lock) = gate::admit_lock() {
                if !still_mine(ticket) {
                    return Err(CANCELED);
                }
                // Another entry may have started, or the user moved one, since the look above.
                let (procs, tickets) = snapshot();
                gate::take_place(ticket, &tickets);
                let jobs = tickets.iter().filter(|t| t.running).count() + outside;
                let passes = gate::passes();
                // A short job may use a free slot while an exclusive entry or game test waits for the running ones to finish.
                let fits = gate::fits_ahead(ticket, &tickets, game.is_some(), &usual, now);
                // Starting ahead of one any other way uses up one of the few passes it gives.
                let beside = gate::beside_next(ticket, &tickets, game.is_some(), &usual, &passes, now) && gate::game_fits_beside(ticket, &gate::machine(), &cfg, &tickets, &procs);
                let past = if fits || beside { None } else { gate::can_pass(ticket, &tickets, game.is_some(), &usual, &passes) };
                let first = beside || gate::line_ahead(ticket, &tickets, game.is_some(), &usual, &passes, now) == 0 || gate::spare_place(ticket, &tickets, &cfg, &m, jobs, game.is_some(), &usual, &passes, now);
                let peak = gate::at_peak(&gate::machine(), ticket, &tickets, &procs);
                if !first || !gate::admissible(ticket, &tickets, &cfg, &peak, jobs, gate::last_admit(), now, &usual) {
                    continue;
                }
                ticket.running = true;
                ticket.started = now;
                if ticket.kind == "hold" {
                    ticket.expires = now + opts.hold_for;
                }
                // Not saved: the others would not see it running, so it does not start.
                if !gate::write_ticket(ticket) {
                    ticket.running = false;
                    ticket.started = 0;
                    if opts.wait_max.is_some_and(|w| began.elapsed() > w) {
                        eprintln!("agentmon-run: gave up: could not save the entry");
                        gate::remove_ticket(&ticket.path);
                        return Err(3);
                    }
                    continue;
                }
                gate::drop_place(&ticket.path);
                if let Some(x) = past {
                    gate::add_pass(ticket, &tickets, game.is_some());
                    gate::log(&format!("{} goes ahead of the {} by \"{}\"", gate::ticket_id(ticket), test_name(x), x.session));
                }
                gate::save_whole(&gate::last_admit_file(), now.to_string());
                drop(lock);
                gate::log(&format!("started {} ({}{} \"{}\") after {} s in line, {:.1} GB free{}", gate::ticket_id(ticket), ticket.kind, if ticket.exclusive { ", exclusive" } else if ticket.game_test { ", game test" } else { "" }, ticket.session, now.saturating_sub(ticket.created) / 1000, m.free_gb, held_by(&held)));
                let kind = match ticket.kind.as_str() { "hold" => "gate.holds", "batch" => "gate.batches", _ => "gate.jobs" };
                for (name, on) in [(kind, true), ("gate.jobs.exclusive", ticket.exclusive), ("gate.jobs.after_game", ticket.after_game)] {
                    if on {
                        gate::count(name, 1);
                    }
                }
                gate::count("gate.wait_minutes", now.saturating_sub(ticket.created) / 1000);
                if began.elapsed() > Duration::from_secs(2) {
                    use std::io::Write;
                    if writeln!(std::io::stderr(), "agentmon-run: slot free after {} s", began.elapsed().as_secs()).is_err() {
                        gate::log(&format!("{} did not start: what started it is gone", gate::ticket_id(ticket)));
                        gate::remove_ticket(&ticket.path);
                        return Err(3);
                    }
                }
                return Ok(());
            }
            continue;
        }
        let (mut by, why) = if let Some(x) = tickets.iter().find(|t| t.running && t.exclusive) {
            ("an exclusive run", format!("\"{}\" runs exclusive (has run {} min)", x.session, now.saturating_sub(x.started) / 60_000))
        } else if let Some(g) = running.iter().find(|t| t.game_test) {
            let why = if !gate::companion(ticket, g) {
                "only one job that is a plain compile or unit test (or has --beside-game) may run beside it".to_string()
            } else if jobs > 1 {
                "another job already runs beside it".to_string()
            } else {
                format!("the shortest suitable job goes beside it first, once enough memory is free (now {:.1} GB)", m.free_gb)
            };
            ("a game test", format!("\"{}\" runs a game test (has run {} min): {why}", g.session, now.saturating_sub(g.started) / 60_000))
        } else if ticket.exclusive && jobs > 0 {
            ("a clear machine", format!("waiting for the machine to clear ({jobs} running)"))
        } else if let Some((t, l)) = tickets.iter().filter(|t| t.running).find_map(|t| t.locks.iter().find(|l| ticket.locks.contains(l)).map(|l| (t, l))) {
            ("a lock", format!("\"{}\" is using {}", t.session, l.strip_prefix("out:").map(|o| format!("the build folder {o}")).unwrap_or_else(|| l.clone())))
        } else if ticket.game_test && jobs > 0 {
            ("a clear machine", format!("a game test starts alone, or beside one compile or unit test job with {:.0} GB free ({jobs} running, now {:.1} GB)", cfg.min_free_gb + gate::GAME_GB, m.free_gb))
        } else if turn && jobs > 0 && peak.free_gb < cfg.min_free_gb {
            ("memory", format!("not enough memory: {:.1} GB free, but this job and the {jobs} running may still need {:.1} GB, and {:.0} GB stay free", m.free_gb, m.free_gb - peak.free_gb, cfg.min_free_gb))
        } else {
            (if ahead > 0 { "the line" } else { "a slot" }, format!("{jobs} heavy job{} running, CPU {load:.0}%, {:.1} GB free", if jobs == 1 { "" } else { "s" }, m.free_gb))
        };
        let mut note = if ahead > 0 { format!("waiting for a slot: {} in line; {why}", ordinal(ahead + 1)) } else { format!("waiting for a slot: next in line; {why}") };
        let plan = gate::forecast(&tickets, (gate::slots(&cfg, &m), cfg.short_slots), &usual, game.is_some(), &passes, now);
        if let Some((Some(s), _)) = plan.get(&ticket.path) {
            note += &format!("; starts in {} (estimate from past runs)", about(s.saturating_sub(now)));
        }
        if ticket.kind != "hold" && gate::usual_ms(ticket, &usual).is_none() {
            note += "; the gate does not know how long this takes: with --takes 2m a short job can start sooner";
        }
        // Heads-up: an exclusive run or a game test is next; only a few short jobs start before it.
        let mut line: Vec<&Ticket> = tickets.iter().filter(|t| !t.running && !gate::parked(t, game.is_some())).collect();
        line.sort_by_key(|t| gate::order(t));
        if let Some(x) = line.first().filter(|x| gate::is_test(x) && x.path != ticket.path) {
            if by == "the line" { by = "a test that waits first"; }
            let took = plan.get(&x.path).and_then(|p| Some(p.1? - p.0?)).map(|d| format!(", usually {}", about(d))).unwrap_or_default();
            let takes = if x.exclusive { "takes every slot" } else { "leaves room for one compile or unit test job" };
            note += &format!("; the {} by \"{}\" is next and {takes}{took}; up to {} short jobs go before it", test_name(x), x.session, gate::PASSES);
        }
        *held.entry(by).or_default() += tick.elapsed().as_secs_f64();
        tick = Instant::now();
        // Reprint when the reason changes, not when only the numbers in it move.
        let key: String = note.chars().filter(|c| !c.is_ascii_digit() && *c != '.').collect();
        if key != last_note || last_print.elapsed() > Duration::from_secs(60) {
            use std::io::Write;
            // Nobody reads this any more: the shell or agent that queued it is gone, so it leaves the line.
            if writeln!(std::io::stderr(), "agentmon-run: {note}").is_err() {
                gate::log(&format!("{} left the line: what started it is gone", gate::ticket_id(ticket)));
                gate::keep_place(ticket);
                gate::remove_ticket(&ticket.path);
                return Err(3);
            }
            last_note = key;
            last_print = Instant::now();
        }
        if opts.wait_max.is_some_and(|w| began.elapsed() > w) {
            eprintln!("agentmon-run: gave up after waiting {} min", began.elapsed().as_secs() / 60);
            gate::remove_ticket(&ticket.path);
            return Err(3);
        }
    }
}

/// What kept a job waiting, longest first; nothing for a wait under a minute.
fn held_by(held: &HashMap<&str, f64>) -> String {
    if held.values().sum::<f64>() < 60.0 {
        return String::new();
    }
    let mut by: Vec<_> = held.iter().filter(|(_, s)| **s >= 5.0).collect();
    by.sort_by(|a, b| b.1.total_cmp(a.1));
    format!("; waited for {}", by.iter().map(|(k, s)| format!("{k} {s:.0} s")).collect::<Vec<_>>().join(", "))
}

fn test_name(t: &Ticket) -> &'static str {
    if t.exclusive { "exclusive run" } else { "game test" }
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
- Slots: up to N jobs run at once (gate.json maxSlots; agentmon-run status shows the queue), plus shortSlots more for
  jobs known to take 3 min or less; those go past longer jobs that wait for a slot. While two or more
  share the machine they all drop to Low priority; the one left gets its own priority back. An exclusive run or a game
  test keeps its own priority; only what runs beside it drops.
- Memory: the gate remembers the most memory each command used (5 GB until it has seen it) and starts a job only when that,
  what the running jobs may still need, and minFreeGb all fit. Don't raise how much a script runs side by side without need.
- Ended while waiting (Claude Code stops waiting shells when memory runs low): queue the same command again under the same
  --session within 15 minutes and it gets its old place back.
- Collisions are handled for you: every entry locks what it could collide on (a cargo or MSBuild build its
  output folder, anything else its git repo and that repo's cargo output folder). Builds into different folders
  run side by side. For parallel builds of one repo, give each its own output folder (a worktree, --target-dir).
  --lock NAME adds a shared resource (a device, a port, a test database); --lock none only for a job that is
  safe beside anything.
- Two kinds of test runs. Pick by what the test does to the machine, never just because one seems safer:
  --exclusive: everything stops. It waits for an empty machine and nothing starts beside it. For compiling shaders and
  for measurements (timing, benchmarks).
  --game-test: a quick game launch whose shaders are already made. One other job may run beside it at Idle priority: a
  plain compile or unit test (cargo build / check / clippy / test, go build / vet / test, gradle assemble / compile /
  unit tests, tsc, msbuild, cmake --build, ninja), the shortest one first. It needs memory free for the game. For run
  and batch, not hold.
  While it waits for its turn, one such job behind it may start already.
  Up to two short jobs queued behind either go first (3 min or less, none that shares its lock), plus any known to
  finish before it could start.
- agentmon-run exclusive-now --session NAME: your running game test started compiling shaders after all. Nothing new
  starts until it ends; a job already beside it stays, at Idle priority.
- --beside-game: your job is no plain compile (a script, a batch, a project's own build tool) but may run beside a game
  test. Only when it opens no window or browser and uses no GPU or sound.
- --takes 5m (or 90s): how long you expect a command to take. Say it for a command the gate has not seen: short jobs go
  first beside a game test and past a waiting test. Past runs replace it (without either, runs of the same script or
  the same build tool in that repo count); far too low a number is reported.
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
  estimated start, and a heads-up when an exclusive run or a game test is next.
- Only the user changes the order of the line, from the agentMon widget; there is no command for it.
- Exit 4 = the user canceled or stopped the entry from the agentMon widget: do not start it again on your own;
  tell the user. Exit 3 = gave up (--wait-max).
";

/// The most memory (MB) this job used at once.
static PEAK_MB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Runs a command to its end, noting the memory it uses. Once a minute it adds up the CPU its process tree used, and
/// marks the ticket stalled while that stays near zero (gate::StallWatch): the Queue page and gate.log show it, and this
/// output says so.
fn run_watched(c: &mut Command, ticket: Option<&Ticket>) -> std::io::Result<std::process::ExitStatus> {
    let Some(mut t) = ticket.cloned() else { return c.status() };
    static TRACKED: std::sync::Once = std::sync::Once::new();
    TRACKED.call_once(gate::track_children);
    let me = std::process::id();
    let mut child = c.spawn()?;
    let mut watch = gate::StallWatch::default();
    let mut next = Instant::now() + Duration::from_secs(60);
    let (mut look, mut saved) = (Instant::now() + Duration::from_secs(1), 0);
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
        if Instant::now() >= look {
            look = Instant::now() + Duration::from_secs(5);
            let mb = (gate::tree_gb(me, &live::processes()) * 1000.0) as u64;
            let peak = PEAK_MB.fetch_max(mb, Relaxed).max(mb);
            if peak > saved + 500 {
                saved = peak;
                gate::record_memory(&t, peak, false);
            }
        }
        if Instant::now() < next {
            continue;
        }
        next += Duration::from_secs(60);
        let procs = live::processes();
        let cpu = gate::tree_cpu(me, &procs, live::cpu_ms);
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

/// The command's own code, whole: a crash is a negative number (0xC0000005), which must not turn into 0.
fn exit_of(s: std::io::Result<std::process::ExitStatus>, what: &str) -> i32 {
    match s {
        Ok(s) => s.code().unwrap_or(1),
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
        Some("hold" | "release" | "batch" | "status" | "guide" | "checkin" | "exclusive-now") => args.remove(0),
        _ => "run".to_string(),
    };
    let split = args.iter().position(|a| a == "--");
    let (opt_args, cmd): (Vec<String>, Vec<String>) = match split {
        Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
        None => (args.clone(), Vec::new()),
    };
    let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
    let mut o = Opts { session: std::env::var("KITTEN_SESSION").unwrap_or_default(), exclusive: false, game_test: false, beside_game: false, expect: 0, locks: Vec::new(), wait_max: None, keep_going: false, hold_for: 30 * 60_000, after_game: false };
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
            ("--takes", Some(v)) => {
                let Some(ms) = parse_duration(&v).filter(|ms| *ms > 0) else { return usage() };
                o.expect = ms.min(4 * 3_600_000);
                i += 1;
            }
            ("--exclusive", _) => o.exclusive = true,
            ("--game-test", _) => o.game_test = true,
            ("--beside-game", _) => o.beside_game = true,
            ("--after-game", _) => o.after_game = true,
            ("--keep-going", _) => o.keep_going = true,
            ("--json", _) => as_json = true,
            _ => return usage(),
        }
        i += 1;
    }
    if o.game_test && o.exclusive {
        eprintln!("agentmon-run: --exclusive or --game-test, not both");
        return usage();
    }
    if mode == "hold" && (o.game_test || o.beside_game) {
        eprintln!("agentmon-run: --game-test and --beside-game are for one command or a batch, not for a hold");
        return usage();
    }
    // Every entry locks what it could collide on, unless `--lock none` says it is safe beside anything.
    if !no_auto && matches!(mode.as_str(), "run" | "batch" | "hold") {
        for l in job_locks(mode == "batch", &cmd, &cwd, std::env::var("CARGO_TARGET_DIR").ok()) {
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
            println!("{}", GUIDE.trim_end());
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
            gate::save_whole(&path, serde_json::Value::Object(seen).to_string());

            let cfg = Config::load();
            let slots = gate::slots(&cfg, &gate::machine());
            let game = gate::gaming_now();
            let plan = gate::forecast(&tickets, (slots, cfg.short_slots), &gate::durations(), game.is_some(), &gate::passes(), now);
            let running: Vec<&Ticket> = tickets.iter().filter(|t| t.running).collect();
            let mut line: Vec<&Ticket> = tickets.iter().filter(|t| !t.running).collect();
            line.sort_by_key(|t| gate::order(t));
            let ends = |t: &Ticket| plan.get(&t.path).and_then(|p| p.1).map(|e| format!(", ends in {}", about(e.saturating_sub(now)))).unwrap_or_default();
            println!("agentMon gate check-in for \"{}\": {} of {} slots in use, {} waiting{}.", o.session, running.len(), slots + cfg.short_slots, line.len(),
                game.as_deref().map(|g| format!("; game mode ({g} is running): jobs run at Low priority")).unwrap_or_default());
            if first {
                println!("- First check-in today: read the rules with `agentmon-run guide`.");
            }
            if let Some(x) = running.iter().find(|t| t.exclusive) {
                println!("- \"{}\" runs exclusive (has run {} min{}): nothing else starts until it ends.", x.session, now.saturating_sub(x.started) / 60_000, ends(x));
            }
            if let Some(x) = running.iter().find(|t| t.game_test) {
                println!("- \"{}\" runs a game test (has run {} min{}): one compile or unit test job (or one with --beside-game) may run beside it, the shortest first.", x.session, now.saturating_sub(x.started) / 60_000, ends(x));
            }
            if let Some(x) = line.iter().find(|t| !gate::parked(t, game.is_some())).filter(|t| gate::is_test(t)) {
                let took = plan.get(&x.path).and_then(|p| Some(p.1? - p.0?)).map(|d| format!(", usually {}", about(d))).unwrap_or_default();
                let then = if x.exclusive { "nothing else runs until it ends" } else { "one compile or unit test job may run beside it" };
                println!("- Next in line is the {} by \"{}\"{took}: once it starts, {then}.", test_name(x), x.session);
            }
            println!("- Tests: --exclusive stops everything (shader compiling, measurements); --game-test is for a quick game launch. Add --takes 5m to a command the gate has not seen.");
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
            if running.len() < slots && !running.iter().any(|t| gate::is_test(t)) && line.is_empty() {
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
            let plan = gate::forecast(&tickets, (slots, cfg.short_slots), &gate::durations(), game.is_some(), &gate::passes(), now);
            let mut list: Vec<&Ticket> = tickets.iter().collect();
            list.sort_by_key(|t| (!t.running, gate::order(t)));
            if as_json {
                let secs = |ms: Option<u64>| ms.map(|v| (v.saturating_sub(now) / 1000) as i64);
                let entries: Vec<serde_json::Value> = list.iter().map(|t| {
                    let (s, e) = plan.get(&t.path).copied().unwrap_or((None, None));
                    serde_json::json!({
                        "id": gate::ticket_id(t), "session": t.session, "kind": t.kind, "state": if t.running { "running" } else { "waiting" },
                        "cmd": t.cmd, "exclusive": t.exclusive, "gameTest": t.game_test, "besideGame": gate::suitable(t), "expectSecs": if t.expect > 0 { Some(t.expect / 1000) } else { None },
                        "afterGame": t.after_game, "locks": t.locks, "stalled": t.stalled != 0,
                        "waitedSecs": (if t.running { t.started } else { now }).saturating_sub(t.created) / 1000,
                        "runningSecs": if t.running { Some(now.saturating_sub(t.started) / 1000) } else { None },
                        "startsInSecs": if t.running { None } else { secs(s) }, "endsInSecs": secs(e),
                    })
                }).collect();
                println!("{}", serde_json::json!({ "slots": slots + cfg.short_slots, "shortSlots": cfg.short_slots, "gaming": game, "entries": entries }));
                return ExitCode::SUCCESS;
            }
            if list.is_empty() {
                println!("queue empty");
            }
            for t in list {
                let state = if t.running { "running" } else { "waiting" };
                let user = tickets.iter().find(|r| !t.running && r.running && r.locks.iter().any(|l| t.locks.contains(l)));
                let blocked = user.map(|r| format!("\"{}\" uses the same files", r.session)).unwrap_or_default();
                let (s, e) = plan.get(&t.path).copied().unwrap_or((None, None));
                let when = match (t.running, s, e) {
                    (true, _, Some(e)) => format!("ends in {}", about(e.saturating_sub(now))),
                    (false, Some(s), _) => format!("starts in {}", about(s.saturating_sub(now))),
                    _ => String::new(),
                };
                let extra = [if t.stalled != 0 { "STALLED: almost no CPU for 10+ min" } else { "" }, if t.exclusive { "exclusive" } else if t.game_test { "game test" } else { "" }, if t.beside_game { "beside a game test" } else { "" }, blocked.as_str(), if t.after_game { "after game" } else { "" }, when.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(", ");
                println!("{state:8} {:6} {:24} {}{}", t.kind, t.session, t.cmd, if extra.is_empty() { String::new() } else { format!("  ({extra})") });
            }
            return ExitCode::SUCCESS;
        }
        "exclusive-now" => {
            // The job this runs inside, else the caller's by name (the folder name is no name: other agents share it).
            let test = |t: &&Ticket| t.running && t.kind != "hold" && gate::is_test(t);
            let mine = gate::nested_in(me, &procs, &tickets).filter(test).or_else(|| tickets.iter().filter(test).find(|t| named && t.session == o.session));
            let Some(t) = mine else {
                eprintln!("agentmon-run: no running game test of yours{}", if named { format!(" (\"{}\")", o.session) } else { "; pass --session \"<the name it runs under>\"".into() });
                return ExitCode::from(1);
            };
            if t.exclusive {
                eprintln!("agentmon-run: \"{}\" already counts as exclusive", t.session);
                return ExitCode::SUCCESS;
            }
            if !gate::go_exclusive(&t.path) {
                eprintln!("agentmon-run: could not save that; try again");
                return ExitCode::from(1);
            }
            gate::log(&format!("{} (\"{}\") counts as exclusive from now on", gate::ticket_id(t), t.session));
            eprintln!("agentmon-run: \"{}\" counts as exclusive now: nothing new starts until it ends", t.session);
            return ExitCode::SUCCESS;
        }
        "release" => {
            // With a name: only that agent's hold. Without one: every hold of this Claude session, as before.
            let mine: Vec<&Ticket> = tickets.iter().filter(|t| if named { gate::hold_covers(t, owner, &o.session) } else { t.kind == "hold" && t.pid == owner }).collect();
            for t in &mine {
                // One still in line has a runner that would put its ticket back.
                if !t.running {
                    gate::terminate(&[t.waiter]);
                }
                gate::remove_ticket(&t.path);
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
    if o.exclusive && held.is_none() {
        eprintln!("agentmon-run: --exclusive stops everything (for shader compiling or measurements); a quick game test belongs in --game-test");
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
            pid: owner, created, place: created, session: o.session.clone(), cwd, cmd: "(reserved for a series of commands)".into(),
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
            pid: me, created, place: created, session: o.session.clone(), cwd, cmd: cmd.join(" "),
            kind: mode.clone(), exclusive: o.exclusive, game_test: o.game_test, beside_game: o.beside_game, expect: o.expect, locks: o.locks.clone(), waiter: me,
            after_game: o.after_game, ..Default::default()
        };
        if gate::reclaim(&t) {
            eprintln!("agentmon-run: this job was ended while it waited; it gets its old place in line back");
            gate::log(&format!("{} (\"{}\") gets its old place back", gate::ticket_id(&t), t.session));
        }
        gate::write_ticket(&t);
        match wait_turn(&mut t, &o) {
            Err(CANCELED) => return canceled(),
            Err(c) => return ExitCode::from(c),
            Ok(()) => {}
        }
        ticket = Some(t);
    } else if o.exclusive || o.game_test || !o.locks.is_empty() {
        eprintln!("agentmon-run: inside a held slot or a running gate job (its own exclusive / game test / lock settings do not apply)");
    }

    // While it runs, a gone ticket means the user stopped it from the widget (which ended the command's processes).
    let stopped = || ticket.as_ref().is_some_and(|t| !still_mine(t));
    let code = if mode == "batch" {
        let mut first_fail = 0;
        for (n, c) in cmd.iter().enumerate() {
            // Asking uses the cancel up.
            if stopped() {
                return canceled();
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
        gate::remove_ticket(&t.path);
        let secs = gate::now_ms().saturating_sub(t.started) / 1000;
        let mb = PEAK_MB.load(Relaxed);
        if mb > 0 {
            gate::record_memory(&t, mb, true);
        }
        gate::log(&format!("finished {}: exit {code} after {secs} s, up to {:.1} GB", gate::ticket_id(&t), mb as f64 / 1000.0));
        if gate::overran(t.expect, secs * 1000) {
            let said = format!("took {secs} s, --takes said {} s", t.expect / 1000);
            eprintln!("agentmon-run: this job {said}; others plan by that number, so give a closer one next time");
            gate::log(&format!("{} (\"{}\") {said}", gate::ticket_id(&t), t.session));
        }
        if code == 0 {
            gate::record_duration(&t, secs);
        } else {
            gate::count("gate.jobs.failed", 1);
        }
    }
    // ExitCode holds 0 to 255 only.
    std::process::exit(code)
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
    fn a_crash_is_never_a_success() {
        let code = |c: &str| exit_of(Command::new("cmd").args(["/C", "exit", c]).status(), "cmd");
        assert_eq!([code("0"), code("7"), code("300"), code("-1073741819")], [0, 7, 300, 0xC000_0005u32 as i32]);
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
        assert_eq!(auto_locks(&s(&["cargo", "build"]), &a, Some(root.join("t2").display().to_string())), vec![other.clone()]);
        // A batch: the folders of all its commands.
        assert_eq!(job_locks(true, &s(&["cargo build", "cargo build --target-dir ..\\..\\..\\t2"]), &a, None), vec![out.clone(), other]);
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
