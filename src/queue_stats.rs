//! Queue stats for the website, from gate.log and gate.log.old: per local day and per agent, how many jobs started,
//! how long they waited in line and how long they ran. Names and numbers only, no commands.

use crate::history::{local_day, parse_day};
use crate::{dashboard, gate};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;

const DAYS: i64 = 7;
/// As many agents per day as the site keeps.
const MAX_AGENTS: usize = 40;
const MAX_NAME: usize = 60;

struct Job<'a> {
    day: i64,
    date: &'a str,
    /// Seconds on the log's own (local) clock.
    start: i64,
    name: String,
    wait: u32,
    run: u32,
    failed: bool,
}

pub fn read() -> Value {
    let text: String = ["gate.log.old", "gate.log"].iter().filter_map(|f| fs::read(gate::dir().join(f)).ok()).map(|b| String::from_utf8_lossy(&b).into_owned()).collect();
    let now = gate::now_ms();
    from_log(&text, now, local_day(now).1)
}

/// `2026-12-30 13:20:38 agentmon-run.exe[1] <message>`: the date, its day number, the time in seconds, the message.
fn split(line: &str) -> Option<(&str, i64, i64, &str)> {
    let (date, rest) = (line.get(..10)?, line.get(11..)?);
    let day = parse_day(date)?;
    let mut t = rest.get(..8)?.split(':').map(|p| p.parse::<u8>().ok().map(i64::from));
    let (h, m, s) = (t.next()??, t.next()??, t.next()??);
    Some((date, day, day * 86_400 + h * 3600 + m * 60 + s, rest.split_once("] ")?.1))
}

/// `started <id> (<kind>[, exclusive or game test] "<session>") after N s in line[, X GB free]`: the id, the session, the wait.
fn started(msg: &str) -> Option<(&str, &str, u32)> {
    let (id, rest) = msg.strip_prefix("started ")?.split_once(" (")?;
    let (who, wait) = rest.rsplit_once(" s in line")?.0.rsplit_once(" after ")?;
    Some((id, who.split_once('"')?.1.strip_suffix("\")")?, wait.parse().ok()?))
}

/// `finished <id>: exit C after N s[, up to X GB]`: the id, whether it failed, the run time.
fn finished(msg: &str) -> Option<(&str, bool, u32)> {
    let (id, rest) = msg.strip_prefix("finished ")?.split_once(": exit ")?;
    let (code, secs) = rest.split_once(" after ")?;
    Some((id, code.parse::<i32>().ok()? != 0, secs.split_once(" s")?.0.parse().ok()?))
}

fn from_log(text: &str, at: u64, today: i64) -> Value {
    let mut jobs: HashMap<&str, Job> = HashMap::new();
    for (date, day, secs, msg) in text.lines().filter_map(split) {
        if let Some((id, session, wait)) = started(msg) {
            let name: String = dashboard::scrub_text(session).trim().chars().take(MAX_NAME).collect();
            let name = if name.is_empty() { "(no name)".to_string() } else { name };
            jobs.insert(id, Job { day, date, start: secs, name, wait, run: 0, failed: false });
        } else if let Some((id, failed, run)) = finished(msg) {
            if let Some(j) = jobs.get_mut(id) {
                (j.failed, j.run) = (failed, run);
            }
        } else if let Some((id, _)) = msg.strip_prefix("removed ").and_then(|m| m.split_once(": ")) {
            // An entry that never started is no job.
            if let Some(j) = jobs.get_mut(id) {
                j.run = (secs - j.start).clamp(0, u32::MAX.into()) as u32;
            }
        }
    }
    let mut days: BTreeMap<i64, Vec<&Job>> = BTreeMap::new();
    for j in jobs.values().filter(|j| j.day <= today && j.day > today - DAYS) {
        days.entry(j.day).or_default().push(j);
    }
    let days: Vec<Value> = days.values().rev().map(|jobs| day_stats(jobs)).collect();
    json!({ "at": at, "days": days })
}

fn day_stats(jobs: &[&Job]) -> Value {
    let mut by_name: HashMap<&str, Vec<&Job>> = HashMap::new();
    for j in jobs {
        by_name.entry(&j.name).or_default().push(j);
    }
    let mut agents: Vec<(&str, Vec<&Job>)> = by_name.into_iter().collect();
    agents.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(b.0)));
    let agents: Vec<Value> = agents
        .iter()
        .take(MAX_AGENTS)
        .map(|(name, jobs)| {
            let w = waits(jobs);
            json!({ "name": name, "jobs": jobs.len(), "waitMedianS": median(&w), "waitMaxS": w.last(), "runMin": run_min(jobs) })
        })
        .collect();
    let w = waits(jobs);
    json!({ "day": jobs[0].date, "jobs": jobs.len(), "failed": jobs.iter().filter(|j| j.failed).count(),
        "waitMedianS": median(&w), "waitP90S": w[(w.len() * 9).div_ceil(10) - 1], "waitMaxS": w.last(), "runMin": run_min(jobs), "agents": agents })
}

/// Sorted, and never empty: a day or an agent is only there because of a job.
fn waits(jobs: &[&Job]) -> Vec<u32> {
    let mut w: Vec<u32> = jobs.iter().map(|j| j.wait).collect();
    w.sort_unstable();
    w
}

fn median(sorted: &[u32]) -> u64 {
    let n = sorted.len();
    (u64::from(sorted[(n - 1) / 2]) + u64::from(sorted[n / 2])) / 2
}

/// Minutes, to one decimal.
fn run_min(jobs: &[&Job]) -> f64 {
    let secs: u64 = jobs.iter().map(|j| u64::from(j.run)).sum();
    (secs as f64 / 6.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_in_the_log_lines_changes_nothing() {
        for s in ["", ", 22.1 GB free"] {
            assert_eq!(started(&format!("started 1-2.json (run, exclusive \"a after b\") after 9 s in line{s}")), Some(("1-2.json", "a after b", 9)));
        }
        for s in ["", ", up to 3.4 GB"] {
            assert_eq!(finished(&format!("finished 1-2.json: exit 101 after 75 s{s}")), Some(("1-2.json", true, 75)));
        }
    }

    #[test]
    fn stats_come_from_the_log_lines() {
        let log = r#"
2026-12-23 09:00:00 agentmon-run.exe[1] started 0-1.json (run "too old") after 9 s in line
2026-12-29 10:00:00 agentmon-run.exe[1] started 1-1.json (run "site") after 10 s in line
2026-12-29 10:02:00 agentmon-run.exe[1] finished 1-1.json: exit 0 after 120 s
2026-12-29 10:03:00 agentmon-run.exe[2] started 2-2.json (run, exclusive "a "b" (c) after 5 s in line") after 30 s in line
2026-12-29 10:04:00 agentmon-run.exe[2] finished 2-2.json: exit 101 after 60 s
2026-12-29 10:05:00 agentmon-run.exe[3] started 3-3-hold.json (hold "site") after 20 s in line
2026-12-29 10:10:00 agentmon-run.exe[4] removed 3-3-hold.json: released by its agent after 300 s held
2026-12-29 10:11:00 agentmon-run.exe[5] started 5-5.json (batch "") after 0 s in line
2026-12-29 10:12:00 agentMon.exe[6] removed 6-6.json: its process ended (600 processes listed)
2026-12-29 10:12:00 agentMon.exe[6] two jobs share the machine: both drop to Idle priority
2026-12-29 10:12
2026-12-29 10:12:00 agentmon-run.exe[7] started 7-7.json (run "cut
2026-12-29 10:12:00 agentmon-run.exe[7] started 7-7.json (run "x") after many s in line
2026-12-29 10:12:00 agentmon-run.exe[7] finished 1-1.json: exit
ééééééééééééééééééé started
2026-12-29 23:59:30 agentmon-run.exe[8] started 8-8.json (run "night C:\secret\x") after 4 s in line
2026-12-30 00:01:00 agentMon.exe[6] removed 8-8.json: canceled by the user from the widget
2026-12-30 08:00:00 agentmon-run.exe[9] started 9-9.json (run "site") after 7 s in line
2026-12-31 08:00:00 agentmon-run.exe[9] started 10-9.json (run "tomorrow") after 7 s in line
"#;
        let v = from_log(log, 5, parse_day("2026-12-30").unwrap());
        assert_eq!(v["at"], 5);
        let days = v["days"].as_array().unwrap();
        assert_eq!(days.iter().map(|d| d["day"].as_str().unwrap()).collect::<Vec<_>>(), ["2026-12-30", "2026-12-29"]);
        assert_eq!(days[0], json!({ "day": "2026-12-30", "jobs": 1, "failed": 0, "waitMedianS": 7, "waitP90S": 7, "waitMaxS": 7, "runMin": 0.0,
            "agents": [{ "name": "site", "jobs": 1, "waitMedianS": 7, "waitMaxS": 7, "runMin": 0.0 }] }));
        let d = &days[1];
        // 120 + 60 + 300 + 90 s; the job past midnight counts on the day it started.
        assert_eq!((&d["jobs"], &d["failed"], &d["runMin"]), (&json!(5), &json!(1), &json!(9.5)));
        assert_eq!((&d["waitMedianS"], &d["waitP90S"], &d["waitMaxS"]), (&json!(10), &json!(30), &json!(30)));
        assert_eq!(d["agents"][0], json!({ "name": "site", "jobs": 2, "waitMedianS": 15, "waitMaxS": 20, "runMin": 7.0 }));
        let names: Vec<&str> = d["agents"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["site", "(no name)", "a \"b\" (c) after 5 s in line", "night ..."]);
        assert_eq!(from_log("", 1, 0), json!({ "at": 1, "days": [] }));
    }
}
