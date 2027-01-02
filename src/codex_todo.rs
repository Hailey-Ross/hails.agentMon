//! The to-do list for Codex: jobs agents put down with `agentmon-mcp research --later`. The widget starts the oldest one
//! whenever Codex has a free place and nobody waits for it, so nobody has to wake Codex. One file per job in
//! `codex-todo\`: `<id>.json` waits, `<id>.run-<pid>` belongs to the process working on it.

use crate::{codex_queue, gate};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A job whose process died is tried once more, then given up.
const TRIES: u64 = 2;
/// How long the list rests with Codex at its limit, or one job whose project used up its share.
const REST_MS: u64 = 30 * 60_000;
/// Fewer waiting research jobs than this, and working agents are asked for their next questions.
const LOW: usize = 12;
/// An agent with this many of its own waiting is not asked.
const ENOUGH: usize = 2;
/// How often one agent is asked at most.
const REMIND_MS: u64 = 15 * 60_000;
/// The same for a project that should use Codex only a little.
const RARE_MS: u64 = 4 * 60 * 60_000;

fn folder(dir: &Path) -> PathBuf {
    dir.join("codex-todo")
}

fn hold(dir: &Path) -> PathBuf {
    folder(dir).join("hold.txt")
}

fn read(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

const SHARING_VIOLATION: i32 = 32;

fn lock_file(folder: &Path) -> PathBuf {
    folder.join(".codex-job.lock")
}

/// Keeps a Blender folder for one job; see `taken` for the error while another has it. Windows drops the file with the handle, also after a crash.
#[allow(dead_code)] // used by agentmon-mcp
pub fn take_folder(folder: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).custom_flags(DELETE_ON_CLOSE).open(lock_file(folder))
}

/// Another job has the folder, as opposed to one that cannot be written.
pub fn taken(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(SHARING_VIOLATION)
}

/// Whether a job could start now: it does not rest, and a Blender job waits for the one that works in its folder.
fn free(job: &Value, now: u64) -> bool {
    job["notBefore"].as_u64().is_none_or(|t| now >= t)
        && job["blender"].as_str().is_none_or(|f| !std::fs::File::open(lock_file(Path::new(f))).is_err_and(|e| taken(&e)))
}

/// Puts a job on the list and returns its id.
pub fn add(dir: &Path, mut job: Value) -> std::io::Result<String> {
    std::fs::create_dir_all(folder(dir))?;
    let id = format!("t{}-{}", gate::now_ms(), std::process::id());
    job["id"] = json!(id);
    job["created"] = json!(gate::now_ms());
    let path = folder(dir).join(format!("{id}.json"));
    gate::save_whole(&path, job.to_string());
    // save_whole says nothing about a failure, and a lost job must not look like a saved one.
    if path.is_file() { Ok(id) } else { Err(std::io::Error::other("could not write the job")) }
}

/// The jobs that wait, oldest first.
pub fn list(dir: &Path) -> Vec<Value> {
    let mut out: Vec<Value> = std::fs::read_dir(folder(dir))
        .into_iter()
        .flatten()
        .flatten()
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| read(&p))
        .collect();
    out.sort_by_key(|v| (v["created"].as_u64(), v["id"].as_str().map(str::to_string)));
    out
}

/// Takes a waiting job off the list. False when it already runs or is not there.
pub fn remove(dir: &Path, id: &str) -> bool {
    let plain = id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    plain && std::fs::remove_file(folder(dir).join(format!("{id}.json"))).is_ok()
}

/// A job this process works on.
pub struct Claim {
    path: PathBuf,
    back: PathBuf,
    pub job: Value,
}

impl Claim {
    pub fn done(self) {
        let _ = std::fs::remove_file(&self.path);
    }

    /// The job goes back to its place on the list.
    pub fn back(self) {
        let _ = std::fs::rename(&self.path, &self.back);
    }

    /// Its project used up its share: only this job rests, the others go on.
    pub fn rest(mut self) {
        self.job["notBefore"] = json!(gate::now_ms() + REST_MS);
        gate::save_whole(&self.path, self.job.to_string());
        self.back();
    }

    /// Codex is at its limit: the job goes back, and the list rests for a while.
    pub fn later(self, dir: &Path) {
        self.back();
        gate::save_whole(&hold(dir), (gate::now_ms() + REST_MS).to_string());
    }
}

/// The oldest waiting job, now this process's. The rename lets only one process have it.
pub fn claim(dir: &Path) -> Option<Claim> {
    let now = gate::now_ms();
    list(dir).into_iter().filter(|j| free(j, now)).find_map(|job| {
        let id = job["id"].as_str()?.to_string();
        let back = folder(dir).join(format!("{id}.json"));
        let path = folder(dir).join(format!("{id}.run-{}", std::process::id()));
        std::fs::rename(&back, &path).ok()?;
        Some(Claim { path, back, job })
    })
}

/// Jobs whose process died go back on the list, or to `given_up` once they had their tries.
fn recover(dir: &Path, ended: impl Fn(u32) -> bool, given_up: impl Fn(&Value)) {
    for f in std::fs::read_dir(folder(dir)).into_iter().flatten().flatten() {
        let (path, name) = (f.path(), f.file_name().to_string_lossy().into_owned());
        let Some((id, pid)) = name.split_once(".run-").and_then(|(i, p)| Some((i, p.parse::<u32>().ok()?))) else { continue };
        if !ended(pid) {
            continue;
        }
        let Some(mut job) = read(&path) else { continue };
        let tries = job["tries"].as_u64().unwrap_or(0) + 1;
        if tries < TRIES {
            job["tries"] = json!(tries);
            let back = folder(dir).join(format!("{id}.json"));
            gate::save_whole(&back, job.to_string());
            if !back.is_file() {
                continue;
            }
        } else {
            given_up(&job);
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Codex is at its limit, so the list waits.
fn resting(dir: &Path, now: u64) -> bool {
    std::fs::read_to_string(hold(dir)).ok().and_then(|t| t.trim().parse::<u64>().ok()).is_some_and(|t| now < t)
}

/// Whether the widget should start the next job now.
pub fn due(dir: &Path, now: u64) -> bool {
    recover(dir, gate::ended, |job| {
        if let Some(out) = job["out"].as_str() {
            let _ = std::fs::write(out, "FAILED: this Codex job stopped twice before it finished. Look at the brief before you ask again.");
        }
    });
    !resting(dir, now) && list(dir).iter().any(|j| free(j, now)) && codex_queue::has_room(dir)
}

/// What to tell an agent that just got a prompt, when the list runs low. `who` is its mailbox handle, `often` whether its
/// project is one of those that use Codex most.
#[allow(dead_code)] // used by agentmon-mcp
pub fn reminder(dir: &Path, who: &str, often: bool, now: u64) -> Option<String> {
    let jobs: Vec<Value> = list(dir).into_iter().filter(|j| !j["blender"].is_string()).collect();
    let mine = jobs.iter().filter(|j| j["who"] == who).count();
    if jobs.len() >= LOW || mine >= ENOUGH || resting(dir, now) {
        return None;
    }
    let file = dir.join("codex-reminded.json");
    let mut asked = read(&file).filter(Value::is_object).unwrap_or_else(|| json!({}));
    let every = if often { REMIND_MS } else { RARE_MS };
    if asked[who].as_u64().is_some_and(|t| now < t.saturating_add(every)) {
        return None;
    }
    asked[who] = json!(now);
    if let Some(all) = asked.as_object_mut() {
        all.retain(|_, t| t.as_u64().is_some_and(|t| now < t.saturating_add(RARE_MS)));
    }
    gate::save_whole(&file, asked.to_string());
    Some(format!("agentMon reminder, turned on by the user: Codex's research list is low ({} waiting, {mine} of them yours). If this project has open questions \
that need real reading, put the next one to three on it with `agentmon-mcp research --later` (skill codex-research: research only, lean, no secrets), beside \
your current task. If there is no real question, add nothing. No need to report on this reminder.", jobs.len()))
}

/// What the page shows: never the brief or the paths.
pub fn snapshot(dir: &Path) -> Vec<Value> {
    list(dir)
        .iter()
        .map(|j| json!({ "id": j["id"], "session": j["whoName"], "project": j["owner"], "created": j["created"],
            "title": codex_queue::title(j["brief"].as_str().unwrap_or("")), "kind": if j["blender"].is_string() { "build" } else { "research" } }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agentmon-codex-todo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(folder(&dir)).unwrap();
        dir
    }

    fn put(dir: &Path, id: &str, created: u64) {
        let job = json!({ "id": id, "created": created, "brief": "Research only.\nWhere is it?", "whoName": "me", "owner": "site" });
        std::fs::write(folder(dir).join(format!("{id}.json")), job.to_string()).unwrap();
    }

    #[test]
    fn the_oldest_job_goes_first_and_only_once() {
        let dir = place("order");
        put(&dir, "b", 2);
        put(&dir, "a", 1);
        let first = claim(&dir).unwrap();
        assert_eq!(first.job["id"], "a");
        assert_eq!(claim(&dir).unwrap().job["id"], "b", "a is taken");
        assert!(claim(&dir).is_none());
        first.done();
        assert_eq!(std::fs::read_dir(folder(&dir)).unwrap().count(), 1, "b still runs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_agent_is_reminded_only_while_the_list_is_low_and_not_too_often() {
        let dir = place("remind");
        let now = 100 * REMIND_MS;
        assert!(reminder(&dir, "claude-a", true, now).unwrap().contains("0 waiting, 0 of them yours"));
        assert!(reminder(&dir, "claude-a", true, now + REMIND_MS - 1).is_none(), "just asked");
        assert!(reminder(&dir, "claude-b", false, now).is_some(), "another agent");
        assert!(reminder(&dir, "claude-a", true, now + REMIND_MS).is_some());
        assert!(reminder(&dir, "claude-b", false, now + RARE_MS - 1).is_none(), "uses Codex only a little");
        assert!(reminder(&dir, "claude-b", false, now + RARE_MS).is_some());
        std::fs::write(hold(&dir), (now + 10).to_string()).unwrap();
        assert!(reminder(&dir, "claude-c", true, now).is_none(), "Codex is at its limit");
        assert!(reminder(&dir, "claude-c", true, now + 10).is_some());
        for i in 0..ENOUGH {
            std::fs::write(folder(&dir).join(format!("m{i}.json")), json!({ "id": format!("m{i}"), "who": "claude-d" }).to_string()).unwrap();
        }
        assert!(reminder(&dir, "claude-d", true, now + 10).is_none(), "has its own waiting");
        for i in 0..LOW {
            put(&dir, &format!("j{i}"), i as u64);
        }
        assert!(reminder(&dir, "claude-e", true, now + 10).is_none(), "enough on the list");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_blender_jobs_never_share_a_folder() {
        let dir = place("shared");
        let project = dir.join("bee");
        std::fs::create_dir_all(&project).unwrap();
        for (id, created) in [("a", 1), ("b", 2)] {
            put(&dir, id, created);
            let file = folder(&dir).join(format!("{id}.json"));
            let mut job = read(&file).unwrap();
            job["blender"] = json!(project.display().to_string());
            std::fs::write(&file, job.to_string()).unwrap();
        }
        put(&dir, "c", 3);
        let lock = take_folder(&project).unwrap();
        assert!(taken(&take_folder(&project).unwrap_err()));
        assert!(!taken(&take_folder(&dir.join("missing")).unwrap_err()));
        assert_eq!(claim(&dir).unwrap().job["id"], "c", "the others wait for the folder");
        assert!(!due(&dir, gate::now_ms()));
        drop(lock);
        assert!(!lock_file(&project).exists());
        assert_eq!(claim(&dir).unwrap().job["id"], "a");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn at_the_limit_a_job_goes_back_and_the_list_rests() {
        let dir = place("rest");
        put(&dir, "a", 1);
        assert!(due(&dir, gate::now_ms()));
        claim(&dir).unwrap().later(&dir);
        assert_eq!(list(&dir).len(), 1);
        assert!(!due(&dir, gate::now_ms()));
        assert!(due(&dir, gate::now_ms() + REST_MS + 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_job_past_its_share_rests_alone() {
        let dir = place("share");
        put(&dir, "a", 1);
        put(&dir, "b", 2);
        claim(&dir).unwrap().rest();
        assert_eq!(list(&dir).len(), 2);
        assert!(due(&dir, gate::now_ms()));
        assert_eq!(claim(&dir).unwrap().job["id"], "b");
        assert!(!due(&dir, gate::now_ms()));
        assert!(due(&dir, gate::now_ms() + REST_MS + 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_job_that_died_is_tried_once_more() {
        let dir = place("died");
        put(&dir, "a", 1);
        let gave = std::cell::Cell::new(0);
        let dead = |live: bool| recover(&dir, |_| !live, |_| gave.set(gave.get() + 1));
        std::mem::forget(claim(&dir));
        dead(true);
        assert!(list(&dir).is_empty(), "it still runs");
        dead(false);
        assert_eq!((list(&dir)[0]["tries"].as_u64(), gave.get()), (Some(1), 0));
        std::mem::forget(claim(&dir));
        dead(false);
        assert_eq!((list(&dir).len(), gave.get()), (0, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_job_can_be_added_shown_and_removed() {
        let dir = place("add");
        let id = add(&dir, json!({ "brief": "Research only.\nWhere is it?", "out": "C:\\secret", "whoName": "me", "owner": "site" })).unwrap();
        let s = snapshot(&dir);
        assert_eq!((&s[0]["title"], &s[0]["kind"], s[0].get("out")), (&json!("Where is it?"), &json!("research"), None));
        assert!(!remove(&dir, "..\\x"));
        assert!(remove(&dir, &id) && !remove(&dir, &id));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
