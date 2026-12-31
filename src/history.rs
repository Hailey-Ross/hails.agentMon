//! The Day chart's history: once a minute, each open session's state, one JSON line per minute in
//! `history\<yyyy-mm-dd>.jsonl` (local date). Files older than 30 days are deleted.

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

const KEEP_DAYS: i64 = 30;

fn dir() -> PathBuf {
    crate::gate::dir().join("history")
}

/// Local date as yyyy-mm-dd and the day number since 1970 (local), for file names and pruning.
pub fn local_day(ms: u64) -> (String, i64) {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ft_val = ms * 10_000 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ft_val as u32, dwHighDateTime: (ft_val >> 32) as u32 };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut loc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc);
        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut loc);
    }
    let name = format!("{:04}-{:02}-{:02}", loc.wYear, loc.wMonth, loc.wDay);
    let day = parse_day(&name).unwrap_or(0);
    (name, day)
}

/// A session's state for the chart: a = asking you, b = working, r = ready.
fn state(s: &Value, queued: &[&str]) -> &'static str {
    let id = s["id"].as_str().unwrap_or("");
    match s["status"].as_str().unwrap_or("") {
        "waiting" => "a",
        "busy" | "shell" => "b",
        _ if queued.contains(&id) => "b",
        _ if s["tasks"].as_array().is_some_and(|t| !t.is_empty()) => "b",
        _ => "r",
    }
}

/// The line for the minute now, from the latest live snapshot (`{"t", "data": {sessions, gate, ...}}`, whose own time is
/// when it last changed). Only folder names, no paths.
pub fn line(snapshot: &Value) -> Value {
    let d = &snapshot["data"];
    let queued: Vec<&str> = d["gate"]["waiting"].as_array().into_iter().flatten().filter_map(|w| w["sid"].as_str()).collect();
    let sessions: Vec<Value> = d["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let leaf = s["cwd"].as_str().unwrap_or("").trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("").to_string();
            json!([s["id"], s["name"].as_str().unwrap_or(""), leaf, state(s, &queued)])
        })
        .collect();
    let g = &d["gate"];
    json!({ "t": crate::gate::now_ms(), "s": sessions, "q": [g["jobs"].as_array().map_or(0, Vec::len), g["waiting"].as_array().map_or(0, Vec::len)] })
}

pub fn record(snapshot: &Value) {
    let (name, today) = local_day(crate::gate::now_ms());
    let dir = dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{name}.jsonl"))) {
        let _ = f.write_all(format!("{}\n", line(snapshot)).as_bytes());
    }
    // Drop days past the 30 kept.
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(day) = n.strip_suffix(".jsonl").and_then(parse_day) {
                if today - day > KEEP_DAYS {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
    }
}

pub fn parse_day(s: &str) -> Option<i64> {
    let mut it = s.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (it.next()??, it.next()??, it.next()??);
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    Some(era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468)
}

/// The days on file (newest first) and one day's lines, for the page: `{"days": [...], "day": "...", "lines": [...]}`.
pub fn read(day: &str) -> String {
    let mut days: Vec<String> = fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_string_lossy().strip_suffix(".jsonl").map(str::to_string))
        .filter(|n| parse_day(n).is_some())
        .collect();
    days.sort_unstable_by(|a, b| b.cmp(a));
    let day = if days.iter().any(|d| d == day) { day.to_string() } else { days.first().cloned().unwrap_or_default() };
    let lines: Vec<Value> = fs::read_to_string(dir().join(format!("{day}.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    json!({ "days": days, "day": day, "lines": lines }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_numbers_match_the_calendar() {
        assert_eq!(parse_day("1970-01-01"), Some(0));
        assert_eq!(parse_day("2026-12-29").unwrap() - parse_day("2026-11-29").unwrap(), 30);
        assert_eq!(parse_day("2024-03-01").unwrap() - parse_day("2024-02-28").unwrap(), 2);
        assert_eq!(parse_day("nope"), None);
    }

    #[test]
    fn a_line_keeps_folder_names_and_states_only() {
        let snap = json!({ "t": 5, "data": {
            "sessions": [
                { "id": "a", "name": "x", "cwd": "F:\\work\\proj\\", "status": "waiting" },
                { "id": "b", "name": "", "cwd": "F:\\work\\other", "status": "idle", "tasks": [] },
                { "id": "c", "name": "", "cwd": "C:/w/q", "status": "idle" },
            ],
            "gate": { "jobs": [{}], "waiting": [{ "sid": "c" }] } } });
        let l = line(&snap);
        assert_eq!(l["s"], json!([["a", "x", "proj", "a"], ["b", "", "other", "r"], ["c", "", "q", "b"]]));
        assert_eq!(l["q"], json!([1, 1]));
    }
}
