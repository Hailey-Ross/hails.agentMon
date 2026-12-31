//! What Codex is doing for the agents: every `agentmon-mcp research` keeps a small file in `codex-queue\` while it waits
//! or runs, and the last finished jobs are in `codex-recent.json`. A Codex window the user types in is not a job and
//! leaves nothing here. Nothing in this file may stop a job: a failed write only means the widget does not show it.

use crate::{gate, live};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// How many Codex jobs may run at once on this PC.
pub const PLACES: usize = 3;
const RECENT: usize = 5;
const TITLE_MAX: usize = 120;
const SAID_MAX: usize = 200;

/// This process's entry. It leaves the queue when dropped, so on every way out.
pub struct Job {
    dir: PathBuf,
    entry: Value,
}

impl Job {
    pub fn wait(dir: &Path, session: &str, project: &str, repo: &str, brief: &str) -> Self {
        let pid = std::process::id();
        let entry = json!({ "pid": pid, "processStarted": live::started_ms(pid), "session": session, "project": project,
            "title": title(brief), "kind": kind(repo), "state": "waiting", "created": gate::now_ms(), "started": 0 });
        let job = Job { dir: dir.to_path_buf(), entry };
        let _ = std::fs::create_dir_all(queue(dir));
        job.save();
        job
    }

    pub fn run(&mut self) {
        self.entry["state"] = json!("running");
        self.entry["started"] = json!(gate::now_ms());
        self.save();
    }

    /// What it is doing right now.
    pub fn progress(&mut self, p: &Progress) {
        for (k, v) in [("subs", json!(p.subs)), ("steps", json!(p.steps)), ("doing", json!(p.doing)), ("said", json!(p.said))] {
            self.entry[k] = v;
        }
        self.save();
    }

    pub fn finish(self, ok: bool, seconds: u64) {
        // Several jobs can finish at once.
        let lock = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(self.dir.join("codex-recent.lock"));
        let _held = lock.ok().filter(|f| f.lock().is_ok());
        let mut list = recent(&self.dir);
        list.insert(0, json!({ "session": self.entry["session"], "project": self.entry["project"], "title": self.entry["title"], "seconds": seconds, "ok": ok, "at": gate::now_ms() }));
        list.truncate(RECENT);
        gate::save_whole(&self.dir.join("codex-recent.json"), json!(list).to_string());
    }

    fn file(&self) -> PathBuf {
        queue(&self.dir).join(format!("{}.json", std::process::id()))
    }

    fn save(&self) {
        gate::save_whole(&self.file(), self.entry.to_string());
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.file());
    }
}

/// Follows the events of one `codex exec --json` run.
#[derive(Default, Clone, PartialEq)]
pub struct Progress {
    /// Sub-agents at work.
    pub subs: usize,
    /// Commands and searches so far.
    pub steps: usize,
    pub doing: &'static str,
    /// The first line of what Codex said last. For this PC only: the website gets `doing`.
    pub said: String,
}

impl Progress {
    /// Whether this line changed anything.
    pub fn line(&mut self, line: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return false };
        let (item, before) = (&v["item"], self.clone());
        let (starts, ends) = (v["type"] == "item.started", v["type"] == "item.completed");
        match item["type"].as_str().unwrap_or("") {
            "command_execution" if starts => {
                self.steps += 1;
                self.doing = "reading files";
            }
            // A search has no start event in some versions.
            "web_search" if ends => {
                self.steps += 1;
                self.doing = "searching the web";
            }
            "reasoning" if ends => self.doing = "thinking it through",
            "agent_message" if ends => {
                if let Some(l) = item["text"].as_str().and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty())) {
                    self.said = l.chars().take(SAID_MAX).collect();
                }
            }
            "collab_tool_call" if ends && item["tool"] == "spawn_agent" => self.subs += item["receiver_thread_ids"].as_array().map_or(0, Vec::len),
            "sub_agent_activity" if ends && item["kind"] != "started" && item["kind"] != "interacted" => self.subs = self.subs.saturating_sub(1),
            _ => {}
        }
        *self != before
    }
}

/// Codex may save only its Blender work, so a job there builds something; every other one is research.
fn kind(repo: &str) -> &'static str {
    let blender = repo.split(['/', '\\']).any(|part| part.eq_ignore_ascii_case("blender"));
    if blender { "build" } else { "research" }
}

fn queue(dir: &Path) -> PathBuf {
    dir.join("codex-queue")
}

fn read(path: &Path) -> Value {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

fn recent(dir: &Path) -> Vec<Value> {
    read(&dir.join("codex-recent.json")).as_array().cloned().unwrap_or_default()
}

/// The first line that says what the job is about. Briefs often open with the "Research only" rule; that line counts
/// only when there is no other.
pub fn title(brief: &str) -> String {
    let marks = |c: char| c.is_whitespace() || matches!(c, '#' | '*' | '>' | '\u{feff}');
    let lines: Vec<&str> = brief.lines().map(|l| l.trim_matches(marks)).filter(|l| !l.is_empty()).collect();
    let rule = |l: &str| l.to_lowercase().replace('-', " ").starts_with("research only");
    let line = lines.iter().find(|l| !rule(l)).or(lines.first()).copied().unwrap_or("");
    line.chars().take(TITLE_MAX).collect()
}

/// The entries of jobs that still run or wait, oldest first. A killed job leaves its file behind: that goes, also when
/// another process has its pid by now.
fn entries(dir: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    for f in std::fs::read_dir(queue(dir)).into_iter().flatten().flatten() {
        let path = f.path();
        // Files are named by pid, so a half-written one of a killed job is found too.
        let Some(pid) = path.file_stem().and_then(|s| s.to_str()?.parse::<u32>().ok()) else { continue };
        if gate::ended(pid) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let mut v = read(&path);
        let Some(o) = v.as_object_mut() else { continue };
        let started = o.remove("processStarted").and_then(|s| s.as_u64());
        if live::started_ms(pid).is_some_and(|s| Some(s) != started) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        out.push(v);
    }
    out.sort_by_key(|v| (v["created"].as_u64(), v["pid"].as_u64()));
    out
}

/// Whether this process may take a free place: first come, first served.
pub fn my_turn(dir: &Path) -> bool {
    is_turn(&entries(dir), std::process::id())
}

/// Whether a place is free and nobody waits for it.
pub fn has_room(dir: &Path) -> bool {
    entries(dir).len() < PLACES
}

fn is_turn(entries: &[Value], pid: u32) -> bool {
    // Oldest first, so what stands before me in the list came before me. One not listed cannot be ordered: it may try.
    let Some(at) = entries.iter().position(|e| e["pid"] == pid) else { return true };
    let running = entries.iter().filter(|e| e["state"] == "running").count();
    let ahead = entries[..at].iter().filter(|e| e["state"] == "waiting").count();
    ahead + running < PLACES
}

/// The page's Codex queue. `used` and `resets` are what Codex said last, null once that window is over.
pub fn snapshot(dir: &Path, now: u64) -> Value {
    let (jobs, waiting): (Vec<Value>, Vec<Value>) = entries(dir).into_iter().partition(|j| j["state"] == "running");
    let mut seen = read(&dir.join("codex-seen.json"));
    if seen["end"].as_u64().is_none_or(|end| now >= end) {
        seen = Value::Null;
    }
    json!({ "jobs": jobs, "waiting": waiting, "places": PLACES, "used": seen["used"], "resets": seen["end"], "recent": recent(dir), "todo": crate::codex_todo::snapshot(dir) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agentmon-codex-queue-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(queue(&dir)).unwrap();
        dir
    }

    #[test]
    fn the_title_is_the_first_line_about_the_job() {
        assert_eq!(title("Research only: do not edit.\r\n\r\n## Where is the lock taken?\nmore"), "Where is the lock taken?");
        assert_eq!(title("\u{feff}**RESEARCH-ONLY**\n**Review the diff**"), "Review the diff");
        assert_eq!(title("Research only: where is the lock taken?"), "Research only: where is the lock taken?");
        assert_eq!(title(" \n"), "");
        assert_eq!(title(&"\u{e9}".repeat(200)), "\u{e9}".repeat(120));
    }

    #[test]
    fn a_job_waits_runs_and_is_remembered() {
        let dir = folder("job");
        let mut job = Job::wait(&dir, "me", "site", r"C:\site", "Trace it");
        let s = snapshot(&dir, 0);
        assert_eq!((s["jobs"].as_array().unwrap().len(), &s["waiting"][0]["title"]), (0, &json!("Trace it")));
        assert!(s["waiting"][0].get("processStarted").is_none());
        job.run();
        let s = snapshot(&dir, 0);
        assert_eq!((s["waiting"].as_array().unwrap().len(), &s["jobs"][0]["session"]), (0, &json!("me")));
        assert!(s["jobs"][0]["started"].as_u64().unwrap() > 0);
        job.finish(true, 90);
        for n in 0..RECENT as u64 {
            Job::wait(&dir, "me", "site", r"C:\site", "Again").finish(false, n);
        }
        // One that never got to run is not a finished job.
        drop(Job::wait(&dir, "me", "site", r"C:\site", "Turned away"));
        let s = snapshot(&dir, 0);
        assert_eq!((&s["jobs"], &s["waiting"]), (&json!([]), &json!([])));
        let ran: Vec<u64> = s["recent"].as_array().unwrap().iter().map(|r| r["seconds"].as_u64().unwrap()).collect();
        assert_eq!(ran, [4, 3, 2, 1, 0], "the newest first, the oldest gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sub_agents_are_counted_while_they_work() {
        let spawn = |ids: Value| json!({ "type": "item.completed", "item": { "type": "collab_tool_call", "tool": "spawn_agent", "receiver_thread_ids": ids } }).to_string();
        let done = |t: &str| json!({ "type": t, "item": { "type": "sub_agent_activity", "kind": "completed" } }).to_string();
        let mut p = Progress::default();
        let mut after = |l: &str| (p.line(l), p.subs);
        assert_eq!(after(&spawn(json!(["a"]))), (true, 1));
        assert_eq!(after(&spawn(json!([]))), (false, 1), "one that did not start");
        assert_eq!(after(&spawn(json!(["b"]))), (true, 2));
        assert_eq!(after(&done("item.started")), (false, 2));
        assert_eq!(after("not an event"), (false, 2));
        assert_eq!([after(&done("item.completed")), after(&done("item.completed")), after(&done("item.completed"))], [(true, 1), (true, 0), (false, 0)]);
    }

    #[test]
    fn what_it_does_and_says_last_is_kept() {
        let ev = |t: &str, item: Value| json!({ "type": t, "item": item }).to_string();
        let mut p = Progress::default();
        assert!(p.line(&ev("item.started", json!({ "type": "command_execution", "command": "rg lock" }))));
        assert!(!p.line(&ev("item.completed", json!({ "type": "command_execution", "command": "rg lock" }))), "one command is one step");
        assert_eq!((p.steps, p.doing), (1, "reading files"));
        assert!(p.line(&ev("item.completed", json!({ "type": "agent_message", "text": "\n I will trace the lock.\nThen more." }))));
        assert!(p.line(&ev("item.completed", json!({ "type": "web_search", "query": "x" }))));
        assert_eq!((p.steps, p.doing, p.said.as_str()), (2, "searching the web", "I will trace the lock."));
        p.line(&ev("item.completed", json!({ "type": "agent_message", "text": "\u{e9}".repeat(500) })));
        assert_eq!(p.said.chars().count(), SAID_MAX);
    }

    #[test]
    fn only_blender_work_is_a_build() {
        assert_eq!(["D:/Blender/bee", r"d:\blender", r"D:\BlenderTools", r"D:\site"].map(kind), ["build", "build", "research", "research"]);
    }

    #[test]
    fn the_job_that_waits_longest_goes_first() {
        let e = |pid: u32, state: &str| json!({ "pid": pid, "state": state });
        let line = [e(1, "running"), e(2, "running"), e(3, "waiting"), e(4, "waiting")];
        assert!(is_turn(&line, 3));
        assert!(!is_turn(&line, 4), "one place is free, and 3 came first");
        assert!(is_turn(&line[1..], 4), "two are free");
        assert!(is_turn(&line, 9), "not listed");
    }

    #[test]
    fn files_of_dead_jobs_go() {
        use std::os::windows::process::CommandExt;
        let dir = folder("dead");
        let mut child = std::process::Command::new("cmd").args(["/c", "exit"]).creation_flags(0x0800_0000).spawn().unwrap();
        child.wait().unwrap();
        let (gone, me) = (child.id(), std::process::id());
        let file = |name: String| queue(&dir).join(name);
        std::fs::write(file(format!("{gone}.json")), json!({ "pid": gone, "processStarted": 1, "state": "running" }).to_string()).unwrap();
        std::fs::write(file(format!("{gone}.tmp{gone}")), "{").unwrap();
        // This pid runs, but it is not the process that wrote the file.
        std::fs::write(file(format!("{me}.json")), json!({ "pid": me, "processStarted": 1, "state": "running" }).to_string()).unwrap();
        assert!(entries(&dir).is_empty());
        assert_eq!(std::fs::read_dir(queue(&dir)).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_week_counts_only_while_it_runs() {
        let dir = folder("week");
        std::fs::write(dir.join("codex-seen.json"), json!({ "used": 20.0, "start": 1, "end": 100 }).to_string()).unwrap();
        let s = snapshot(&dir, 50);
        assert_eq!((&s["used"], &s["resets"]), (&json!(20.0), &json!(100)));
        let s = snapshot(&dir, 100);
        assert!(s["used"].is_null() && s["resets"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
