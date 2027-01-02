//! Shares Codex's usage limit over its window (a week) between the agents in use: a daily pace and a share per
//! project. `codex-budget.json` in the agentMon folder changes the shares: `{ "other": 3, "shares": { "<project folder>": 4 } }`,
//! `"blender": "E:\\Blender"` is the one folder Codex's Blender jobs may write in (each in its own folder there; none without it),
//! and `"daily": 20` opens that many percent each day instead of an equal part of the window.

use crate::gate;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

const DAY: u64 = 24 * 60 * 60_000;

/// Codex's own numbers: percent used, and when the window started and ends (ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub used: f64,
    pub start: u64,
    pub end: u64,
}

pub struct Budget {
    /// Weight per project folder (lowercase), and the weight of any other.
    shares: HashMap<String, f64>,
    other: f64,
    /// Percent of the limit each day opens; None: an equal part of the window.
    daily: Option<f64>,
}

/// One finished job.
pub struct Use {
    pub at: u64,
    pub project: String,
    pub tokens: u64,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Go(Option<String>),
    Stop(String),
}

fn file(name: &str) -> PathBuf {
    gate::dir().join(name)
}

fn read(name: &str) -> Value {
    std::fs::read(file(name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

/// Whether the agent in this folder is asked often for its next questions: `"often": ["<project folder>"]`, or every project
/// when the setting is missing.
#[allow(dead_code)] // used by agentmon-mcp
pub fn often(cwd: &str) -> bool {
    is_often(&read("codex-budget.json"), cwd)
}

fn is_often(v: &Value, cwd: &str) -> bool {
    let Some(list) = v["often"].as_array() else { return true };
    list.iter().filter_map(Value::as_str).any(|p| cwd.split(['\\', '/']).any(|part| part.eq_ignore_ascii_case(p)))
}

/// The folder the user set for Codex's Blender work.
pub fn blender_root() -> Option<String> {
    read("codex-budget.json")["blender"].as_str().map(str::to_string)
}

impl Budget {
    pub fn load() -> Self {
        Self::from(&read("codex-budget.json"))
    }

    fn from(v: &Value) -> Self {
        let weight = |x: &Value| x.as_f64().filter(|w| *w > 0.0);
        Budget {
            shares: v["shares"].as_object().into_iter().flatten().filter_map(|(k, w)| Some((k.to_lowercase(), weight(w)?))).collect(),
            other: weight(&v["other"]).unwrap_or(3.0),
            daily: weight(&v["daily"]),
        }
    }

    fn weight(&self, project: &str) -> f64 {
        self.shares.get(&project.to_lowercase()).copied().unwrap_or(self.other)
    }

    /// `project`'s part of what is left for the agents in use (`active`): its weight among theirs.
    fn share(&self, project: &str, active: &[String]) -> f64 {
        let mut all: std::collections::HashSet<String> = active.iter().map(|p| p.to_lowercase()).collect();
        all.insert(project.to_lowercase());
        self.weight(project) / all.iter().map(|p| self.weight(p)).sum::<f64>()
    }

    /// Whether `project` may start a job now. Each day adds its part of the limit; what is not used carries over.
    /// While the agents together are within that pace nobody is held to a share. Past it, whoever is over their own
    /// share waits for the next day.
    pub fn verdict(&self, project: &str, active: &[String], l: &Limits, uses: &[Use], now: u64) -> Verdict {
        let days = (l.end.saturating_sub(l.start) as f64 / DAY as f64).ceil().max(1.0);
        let day = ((now.saturating_sub(l.start) / DAY + 1) as f64).min(days);
        let pace = self.daily.map_or(100.0 * day / days, |d| (d * day).min(100.0));
        if l.used >= 100.0 {
            return Verdict::Stop(format!("Codex's limit is used up. It resets {}", clock(l.end)));
        }
        if l.used < pace * 0.8 {
            return Verdict::Go(None);
        }
        if l.used < pace {
            return Verdict::Go(Some(format!("Codex is at {:.0}% used; the agents' share up to today is {pace:.0}%. Ask only what you need today", l.used)));
        }
        let uses: Vec<&Use> = uses.iter().filter(|u| u.at >= l.start).collect();
        let sum = |pick: &dyn Fn(&str) -> bool| uses.iter().filter(|u| pick(&u.project)).map(|u| u.tokens).sum::<u64>() as f64;
        let mine = |p: &str| p.eq_ignore_ascii_case(project);
        let total = sum(&|_| true).max(1.0);
        let used = l.used * sum(&mine) / total;
        // What agents not in use now spent earlier is gone; the ones in use share the rest.
        let gone = l.used * sum(&|p| !mine(p) && !active.iter().any(|a| a.eq_ignore_ascii_case(p))) / total;
        let allowed = (pace - gone).max(0.0) * self.share(project, active);
        if used >= allowed {
            let next = (l.start + day as u64 * DAY).min(l.end);
            return Verdict::Stop(format!("the agents' share of Codex up to today is used, and this project is past its own part ({used:.1}% of the week, {allowed:.1}% so far). More from {}", clock(next)));
        }
        Verdict::Go(Some(format!("the agents' share of Codex up to today is used; this project still has {:.1}% of the week left until tomorrow", allowed - used)))
    }
}

/// The projects of the agents in use: a Claude session that is open and did something in the last day. One that was put
/// away gives its share to the others, and has it again as soon as it is back. `alive`: whether that claude.exe runs.
pub fn in_use(sessions: &Path, alive: impl Fn(u32) -> bool, now: u64) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(sessions)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|f| serde_json::from_slice::<Value>(&std::fs::read(f.path()).ok()?).ok())
        .filter(|s| s["pid"].as_u64().is_some_and(|p| alive(p as u32)))
        .filter(|s| s["statusUpdatedAt"].as_u64().or(s["startedAt"].as_u64()).is_some_and(|t| now.saturating_sub(t) < DAY))
        .filter_map(|s| Some(s["cwd"].as_str()?.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next()?.to_lowercase()))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// "Thu 12-31 11:38", local time.
fn clock(ms: u64) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let t = (ms + 11_644_473_600_000) * 10_000;
    let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    // SAFETY: plain structs, filled by the calls.
    let s = unsafe {
        let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = (std::mem::zeroed(), std::mem::zeroed());
        FileTimeToSystemTime(&ft, &mut utc);
        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local);
        local
    };
    let day = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][s.wDayOfWeek as usize % 7];
    format!("{day} {:02}-{:02} {:02}:{:02}", s.wMonth, s.wDay, s.wHour, s.wMinute)
}

/// The longest window in Codex's answer. One under a day is not paced: Codex enforces it itself.
fn parse_limits(answer: &Value) -> Option<Limits> {
    let r = &answer["result"]["rateLimits"];
    ["primary", "secondary"]
        .iter()
        .filter_map(|k| {
            let w = &r[*k];
            let (end, len) = (w["resetsAt"].as_u64()? * 1000, w["windowDurationMins"].as_u64()? * 60_000);
            Some(Limits { used: w["usedPercent"].as_f64()?, start: end.saturating_sub(len), end })
        })
        .filter(|l| l.end - l.start >= DAY)
        .max_by_key(|l| l.end - l.start)
}

/// Codex's limits now, else the ones it gave last while their window runs, so a failed lookup does not lift the budget.
pub fn limits(codex: &Path) -> Option<Limits> {
    if let Some(l) = ask_limits(codex) {
        gate::save_whole(&file("codex-seen.json"), json!({ "used": l.used, "start": l.start, "end": l.end }).to_string());
        return Some(l);
    }
    seen_limits(&read("codex-seen.json"), gate::now_ms())
}

fn seen_limits(v: &Value, now: u64) -> Option<Limits> {
    let l = Limits { used: v["used"].as_f64()?, start: v["start"].as_u64()?, end: v["end"].as_u64()? };
    (now < l.end).then_some(l)
}

/// Asks Codex (no job, uses nothing). None when it does not answer within 15 s.
fn ask_limits(codex: &Path) -> Option<Limits> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child = Command::new(codex)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(v) = serde_json::from_str::<Value>(&line).ok().filter(|v| v["id"] == 2) {
                let _ = tx.send(v);
                break;
            }
        }
    });
    let ask = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "agentmon", "title": "agentMon", "version": env!("CARGO_PKG_VERSION") } } }),
        json!({ "jsonrpc": "2.0", "method": "initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "account/rateLimits/read" }),
    ];
    let sent = ask.iter().all(|m| stdin.write_all(format!("{m}\n").as_bytes()).is_ok()) && stdin.flush().is_ok();
    let answer = if sent { rx.recv_timeout(std::time::Duration::from_secs(15)).ok() } else { None };
    drop(stdin);
    gate::end_tree(child.id());
    let _ = child.wait();
    parse_limits(&answer?)
}

/// The tokens a finished job used, from the last event of its output. Text it read again from the cache does not count.
pub fn tokens_used(log: &str) -> Option<u64> {
    let usage = log.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        (v["type"] == "turn.completed").then(|| v["usage"].clone())
    })?;
    let n = |k: &str| usage[k].as_u64();
    Some(n("input_tokens")?.saturating_sub(n("cached_input_tokens").unwrap_or(0)) + n("output_tokens")?)
}

pub fn uses() -> Vec<Use> {
    read("codex-usage.json")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| Some(Use { at: u["at"].as_u64()?, project: u["project"].as_str()?.to_string(), tokens: u["tokens"].as_u64()? }))
        .collect()
}

/// Adds one finished job; jobs from before this window go. A job whose tokens are
/// unknown counts as an average one.
pub fn add_use(project: &str, tokens: Option<u64>, window_start: u64) {
    // Several jobs can finish at once.
    let lock = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(file("codex-usage.lock"));
    let _held = lock.ok().filter(|f| f.lock().is_ok());
    let mut all = uses();
    all.retain(|u| u.at >= window_start);
    let average = if all.is_empty() { 1 } else { all.iter().map(|u| u.tokens).sum::<u64>() / all.len() as u64 };
    all.push(Use { at: gate::now_ms(), project: project.to_string(), tokens: tokens.unwrap_or(average).max(1) });
    let list: Vec<Value> = all.iter().map(|u| json!({ "at": u.at, "project": u.project, "tokens": u.tokens })).collect();
    gate::save_whole(&file("codex-usage.json"), json!(list).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget() -> Budget {
        Budget::from(&json!({ "other": 3, "shares": { "Big": 4, "small": 3 } }))
    }

    fn week(used: f64) -> Limits {
        Limits { used, start: 10 * DAY, end: 17 * DAY }
    }

    fn job(project: &str, tokens: u64) -> Use {
        Use { at: 10 * DAY + 5, project: project.into(), tokens }
    }

    fn on(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn only_the_named_projects_are_asked_often() {
        let v = json!({ "often": ["Big"] });
        assert!(is_often(&v, "K:\\Code\\big") && is_often(&v, "K:\\Code\\Big\\sub"));
        assert!(!is_often(&v, "K:\\Code\\bigger"));
        assert!(is_often(&json!({}), "K:\\Code\\bigger"), "no setting: every project");
    }

    #[test]
    fn within_the_pace_nobody_is_held_to_a_share() {
        // Day 1 of 7: the pace is 14.3%.
        let now = 10 * DAY + 60_000;
        let all_mine = [job("big", 1000)];
        assert_eq!(budget().verdict("big", &on(&["big", "small"]), &week(5.0), &all_mine, now), Verdict::Go(None));
        assert!(matches!(budget().verdict("big", &on(&["big", "small"]), &week(12.0), &all_mine, now), Verdict::Go(Some(_))), "warned near the end of the day's part");
        // What is not used carries over.
        assert_eq!(budget().verdict("big", &on(&["big", "small"]), &week(30.0), &all_mine, now + 3 * DAY), Verdict::Go(None));
    }

    #[test]
    fn a_daily_percentage_opens_more_each_day() {
        let b = Budget::from(&json!({ "daily": 20, "shares": { "big": 4 } }));
        let uses = [job("big", 900), job("small", 100)];
        let at = |used: f64, day: u64| b.verdict("big", &on(&["big", "small"]), &week(used), &uses, (10 + day) * DAY + 60_000);
        assert_eq!(at(15.0, 0), Verdict::Go(None));
        assert!(matches!(at(21.0, 0), Verdict::Stop(_)));
        assert_eq!(at(31.0, 1), Verdict::Go(None));
        // From day 5 on all of it is open, never more.
        assert!(matches!(at(99.0, 4), Verdict::Go(Some(_))));
        assert!(matches!(at(100.0, 6), Verdict::Stop(_)));
    }

    #[test]
    fn past_the_pace_only_projects_over_their_part_wait() {
        let now = 10 * DAY + 60_000;
        let uses = [job("big", 900), job("small", 100)];
        assert!(matches!(budget().verdict("big", &on(&["big", "small"]), &week(15.0), &uses, now), Verdict::Stop(_)));
        assert!(matches!(budget().verdict("small", &on(&["big", "small"]), &week(15.0), &uses, now), Verdict::Go(Some(_))));
        // A project that has not used Codex yet still can, also one the file does not name.
        assert!(matches!(budget().verdict("new", &on(&["big", "small"]), &week(15.0), &uses, now), Verdict::Go(Some(_))));
        // The next day adds room.
        assert_eq!(budget().verdict("big", &on(&["big", "small"]), &week(15.0), &uses, now + DAY), Verdict::Go(None));
    }

    #[test]
    fn an_agent_put_away_gives_its_share_to_the_others() {
        // Past day 1's pace of 14.3%: "small" used 6%, "big" 9%.
        let now = 10 * DAY + 60_000;
        let uses = [job("big", 60), job("small", 40)];
        let small = |active: &[String]| budget().verdict("small", active, &week(15.0), &uses, now);
        // With "big" and a third agent in use its part is 4.3%; without the third, 6.1%.
        assert!(matches!(small(&on(&["big", "small", "other"])), Verdict::Stop(_)));
        assert!(matches!(small(&on(&["big", "small"])), Verdict::Go(Some(_))));
        // What "big" used before it was put away still counts against the pace.
        assert!(matches!(small(&on(&["small"])), Verdict::Stop(_)));
    }

    #[test]
    fn only_open_sessions_that_worked_lately_are_in_use() {
        let dir = std::env::temp_dir().join(format!("agentmon-in-use-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = 100 * DAY;
        for (pid, cwd, at) in [(1, "F:\\code\\Site", now - 5), (2, "F:\\code\\shop", now - 5), (3, "F:\\code\\old", now - 2 * DAY), (4, "F:/code/site/", now - DAY / 2)] {
            std::fs::write(dir.join(format!("{pid}.json")), json!({ "pid": pid, "cwd": cwd, "statusUpdatedAt": at }).to_string()).unwrap();
        }
        std::fs::write(dir.join("5.json"), "broken").unwrap();
        // 2 was closed, 3 is open but has done nothing for two days.
        assert_eq!(in_use(&dir, |p| p != 2, now), ["site"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_whole_week_can_be_used() {
        let late = 16 * DAY + 60_000;
        assert!(matches!(budget().verdict("small", &on(&["big", "small"]), &week(99.0), &[], late), Verdict::Go(Some(_))));
        assert!(matches!(budget().verdict("small", &on(&["big", "small"]), &week(100.0), &[], late), Verdict::Stop(_)));
    }

    #[test]
    fn a_heavier_project_gets_a_larger_share() {
        let b = budget();
        assert!((b.share("BIG", &on(&["big", "small"])) - 4.0 / 7.0).abs() < 1e-9);
        assert!((b.share("small", &on(&["big", "small", "new"])) - 3.0 / 10.0).abs() < 1e-9);
        assert_eq!(b.share("small", &[]), 1.0, "nobody else in use");
        // A missing or broken file still gives a working budget.
        assert_eq!(Budget::from(&Value::Null).weight("a"), 3.0);
        assert_eq!(Budget::from(&json!({ "other": 0, "shares": { "a": -1 } })).weight("a"), 3.0);
    }

    #[test]
    fn reads_codexs_answer_and_its_token_count() {
        let a = json!({ "id": 2, "result": { "rateLimits": { "primary": { "usedPercent": 22, "windowDurationMins": 300, "resetsAt": 1_798_593_219u64 },
            "secondary": { "usedPercent": 4, "windowDurationMins": 10080, "resetsAt": 1_799_180_019u64 } } } });
        let l = parse_limits(&a).unwrap();
        assert_eq!((l.used, l.end - l.start), (4.0, 7 * DAY));
        assert_eq!(parse_limits(&json!({ "id": 2, "error": {} })), None);
        let short = json!({ "result": { "rateLimits": { "primary": { "usedPercent": 22, "windowDurationMins": 300, "resetsAt": 1_798_593_219u64 } } } });
        assert_eq!(parse_limits(&short), None);
        let end = r#"{"type":"turn.completed","usage":{"input_tokens":90571,"cached_input_tokens":86556,"output_tokens":299}}"#;
        assert_eq!(tokens_used(&format!("{{\"type\":\"turn.started\"}}\r\n{end}\r\nsome warning\r\n")), Some(4_314));
        assert_eq!(tokens_used(r#"{"type":"turn.failed","error":{"message":"no"}}"#), None);
        let seen = json!({ "used": 20.0, "start": 1, "end": 100 });
        assert_eq!(seen_limits(&seen, 50), Some(Limits { used: 20.0, start: 1, end: 100 }));
        assert_eq!(seen_limits(&seen, 100), None, "that window is over");
        assert_eq!(tokens_used("nothing"), None);
    }
}
