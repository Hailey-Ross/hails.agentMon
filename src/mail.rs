//! The local mailbox between agents (Claude Code sessions and Codex), behind agentmon-mcp. One JSON file per peer
//! and per message under `%LOCALAPPDATA%\agentMon\mail\`, written whole (temp file, then rename). Every register,
//! send, ack and expiry also goes into an audit log (`mail\log.jsonl`, full bodies) that only the widget shows.
//! Nothing here goes on the network.

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

pub const MAX_BODY: usize = 8 * 1024;
pub const EXPIRES_MS: u64 = 24 * 3600 * 1000;
pub const KINDS: [&str; 8] = ["question", "answer", "review_request", "handoff", "accepted", "declined", "blocked", "done"];
const LOG_MAX: u64 = 4 << 20;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AGENTMON_MAIL_DIR") {
        return PathBuf::from(d);
    }
    std::env::var_os("LOCALAPPDATA").map_or_else(|| PathBuf::from("."), PathBuf::from).join("agentMon").join("mail")
}

fn peers_dir() -> PathBuf {
    dir().join("peers")
}

fn msgs_dir() -> PathBuf {
    dir().join("msgs")
}

/// A handle as a file name: letters, digits, `-` and `_` only.
pub fn safe(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(64).collect()
}

fn write_whole(path: &PathBuf, v: &Value) -> Result<(), String> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, v.to_string()).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })
}

fn read(path: &PathBuf) -> Option<Value> {
    fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

/// The finished records in a folder: a `.tmp<pid>` file is still being written and is not one yet.
fn records(d: PathBuf) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json"))
}

pub fn audit(event: &str, mut v: Value) {
    let d = dir();
    let _ = fs::create_dir_all(&d);
    let log = d.join("log.jsonl");
    if fs::metadata(&log).map(|m| m.len()).unwrap_or(0) > LOG_MAX {
        let _ = fs::rename(&log, d.join("log.old.jsonl"));
    }
    v["event"] = json!(event);
    v["at"] = json!(now());
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = f.write_all(format!("{v}\n").as_bytes());
    }
}

// ---------- peers ----------

/// Who a caller is, worked out by the bridge from its process ancestry (never from message text).
#[derive(Clone, Debug)]
pub struct Me {
    pub handle: String,
    pub client: String,
    pub name: String,
    pub project: String,
    pub cwd: String,
    /// The claude.exe / codex.exe the bridge runs under, and its start time (a reused pid is a different peer).
    pub anchor: u32,
    pub anchor_started: u64,
}

pub fn save_peer(me: &Me) -> Result<(), String> {
    let path = peers_dir().join(format!("{}.json", safe(&me.handle)));
    let first = !path.exists();
    let registered = read(&path).and_then(|v| v["registered"].as_u64()).unwrap_or_else(now);
    write_whole(&path, &json!({ "handle": me.handle, "client": me.client, "name": me.name, "project": me.project, "cwd": me.cwd,
        "anchor": me.anchor, "anchorStarted": me.anchor_started, "registered": registered, "last": now() }))?;
    if first {
        audit("register", json!({ "handle": me.handle, "client": me.client, "name": me.name, "project": me.project }));
    }
    // A Claude session has one handle: one saved under the same process earlier (a resumed session first starts
    // with a fresh id and name, then switches to the resumed one) is the same agent, so it goes.
    // Mail already sent to the old handle follows the session to its real one.
    if me.client == "claude" {
        for p in records(peers_dir()) {
            let Some(v) = read(&p) else { continue };
            if p != path && v["client"] == "claude" && v["anchor"].as_u64() == Some(me.anchor as u64) && v["anchorStarted"].as_u64() == Some(me.anchor_started) {
                if let Some(old) = v["handle"].as_str() {
                    readdress(old, &me.handle);
                }
                let _ = fs::remove_file(p);
            }
        }
    }
    Ok(())
}

fn readdress(old: &str, new: &str) {
    for (p, mut m) in messages() {
        if m["to"] == old && m["acked"].is_null() {
            m["to"] = json!(new);
            if write_whole(&p, &m).is_ok() {
                audit("readdressed", json!({ "id": m["id"], "from": old, "to": new }));
            }
        }
    }
}

/// A stored peer, if `handle` belongs to the same anchor process (so a session cannot speak as another).
pub fn owns(handle: &str, anchor: u32, started: u64) -> bool {
    read(&peers_dir().join(format!("{}.json", safe(handle)))).is_some_and(|v| v["anchor"].as_u64() == Some(anchor as u64) && v["anchorStarted"].as_u64() == Some(started))
}

fn norm(p: &str) -> String {
    p.to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string()
}

/// Two folders of the same work: the same folder, or one inside the other.
pub fn related(a: &str, b: &str) -> bool {
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && !b.is_empty() && (a == b || a.starts_with(&(b.clone() + "\\")) || b.starts_with(&(a + "\\")))
}

/// Every peer seen in the last day, newest contact first, each with `pairs`: its counterparts (the other client's
/// peers working in the same folder). `alive(anchor, started)` says whether its process still runs.
pub fn peers(alive: impl Fn(u32, u64) -> bool) -> Vec<Value> {
    let cutoff = now().saturating_sub(EXPIRES_MS);
    let raw: Vec<Value> = records(peers_dir())
        .filter_map(|p| read(&p))
        .filter(|v| v["last"].as_u64().unwrap_or(0) >= cutoff)
        .collect();
    let mut out: Vec<Value> = raw
        .iter()
        .map(|v| {
            let mut v = v.clone();
            let cwd = v["cwd"].as_str().unwrap_or("").to_string();
            let pairs: Vec<&Value> = raw.iter().filter(|o| o["client"] != v["client"] && related(&cwd, o["cwd"].as_str().unwrap_or(""))).map(|o| &o["handle"]).collect();
            v["pairs"] = json!(pairs);
            v["online"] = json!(alive(v["anchor"].as_u64().unwrap_or(0) as u32, v["anchorStarted"].as_u64().unwrap_or(0)));
            if let Some(o) = v.as_object_mut() {
                o.remove("anchor");
                o.remove("anchorStarted");
                o.remove("cwd");
            }
            v
        })
        .collect();
    out.sort_by_key(|v| std::cmp::Reverse(v["last"].as_u64().unwrap_or(0)));
    out
}

/// The project address of an agent: "codex@<project>" reaches whichever Codex next works in that project, so mail
/// outlives one conversation. Project names compare without case.
pub fn project_address(client: &str, project: &str) -> Option<String> {
    (!project.is_empty() && (client == "claude" || client == "codex")).then(|| format!("{client}@{}", project.to_lowercase()))
}

fn is_project_address(to: &str) -> bool {
    to.split_once('@').is_some_and(|(c, p)| matches!(c.to_lowercase().as_str(), "claude" | "codex") && !p.is_empty())
}

/// Messages to `me`: its own handle, or its project address in the same folder (two projects can share a name).
fn for_me(m: &Value, me: &Me) -> bool {
    m["to"] == me.handle.as_str()
        || (project_address(&me.client, &me.project).is_some_and(|a| m["to"] == a.as_str()) && m["toCwd"].as_str().is_none_or(|c| related(c, &me.cwd)))
}

/// The folder a project address means: the sender's own when it is that project, else the one folder by that
/// name agents have worked in (None when none is known, refused when several are).
fn project_folder(me: &Me, project: &str) -> Result<Option<String>, String> {
    if me.project.eq_ignore_ascii_case(project) && !me.cwd.is_empty() {
        return Ok(Some(me.cwd.clone()));
    }
    let mut seen: Vec<String> = Vec::new();
    for v in records(peers_dir()).filter_map(|p| read(&p)) {
        let cwd = v["cwd"].as_str().unwrap_or("");
        if v["project"].as_str().is_some_and(|p| p.eq_ignore_ascii_case(project)) && !cwd.is_empty() && !seen.iter().any(|s| related(s, cwd)) {
            seen.push(cwd.to_string());
        }
    }
    match seen.len() {
        0 => Ok(None),
        1 => Ok(seen.pop()),
        _ => Err(format!("several folders are named {project:?} ({}); send to an agent's handle instead", seen.join(", "))),
    }
}

/// `to` as given; for "counterpart" the one online peer of the other client paired with `me`, or when none is
/// online, that client's project address (delivered when one connects in this project).
pub fn resolve(me: &Me, to: &str, alive: impl Fn(u32, u64) -> bool) -> Result<String, String> {
    if to != "counterpart" {
        return Ok(match to.split_once('@') {
            Some((c, p)) if is_project_address(to) => format!("{}@{}", c.to_lowercase(), p.to_lowercase()),
            _ => to.to_string(),
        });
    }
    let all = peers(alive);
    let mine = all.iter().find(|p| p["handle"] == me.handle.as_str()).map(|p| p["pairs"].clone()).unwrap_or(Value::Null);
    let online: Vec<&str> = all.iter().filter(|p| p["online"] == true && mine.as_array().is_some_and(|a| a.contains(&p["handle"]))).filter_map(|p| p["handle"].as_str()).collect();
    let other = if me.client == "claude" { "codex" } else { "claude" };
    match online.as_slice() {
        [one] => Ok(one.to_string()),
        [] => project_address(other, &me.project).ok_or_else(|| "no counterpart online and no project known; register with workspace".into()),
        _ => Err(format!("several counterparts ({}); name one", online.join(", "))),
    }
}

/// A peer's stored record (with its folder), for the bridge.
pub fn stored(handle: &str) -> Option<Value> {
    read(&peers_dir().join(format!("{}.json", safe(handle))))
}

fn peer_exists(handle: &str) -> bool {
    peers_dir().join(format!("{}.json", safe(handle))).exists()
}

// ---------- messages ----------

fn new_id() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{}-{:06x}", n / 1_000_000, (n as u64 ^ (std::process::id() as u64) << 20) & 0xff_ffff)
}

fn messages() -> Vec<(PathBuf, Value)> {
    let mut v: Vec<(PathBuf, Value)> = records(msgs_dir()).filter_map(|p| read(&p).map(|m| (p, m))).collect();
    v.sort_by_key(|(_, m)| m["created"].as_u64().unwrap_or(0));
    v
}

/// Deletes expired messages (their bodies stay in the audit log) and the records of agents gone for a day, except
/// the newest of each project folder: mail to a project finds its folder there.
pub fn purge(alive: impl Fn(u32, u64) -> bool) {
    let t = now();
    for (p, m) in messages() {
        if m["expires"].as_u64().unwrap_or(0) < t {
            if fs::remove_file(&p).is_ok() {
                audit("expired", json!({ "id": m["id"], "from": m["from"], "to": m["to"], "acked": m["acked"].is_u64() }));
            }
        }
    }
    let last = |v: &Value| v["last"].as_u64().unwrap_or(0);
    let mut all: Vec<(PathBuf, Value)> = records(peers_dir()).filter_map(|p| read(&p).map(|v| (p, v))).collect();
    all.sort_by_key(|(_, v)| std::cmp::Reverse(last(v)));
    let mut folders = std::collections::HashSet::new();
    for (p, v) in all {
        let newest = folders.insert((v["project"].as_str().unwrap_or("").to_lowercase(), norm(v["cwd"].as_str().unwrap_or(""))));
        if !newest && last(&v) + EXPIRES_MS < t && !alive(v["anchor"].as_u64().unwrap_or(0) as u32, v["anchorStarted"].as_u64().unwrap_or(0)) {
            let _ = fs::remove_file(p);
        }
    }
}

pub fn send(me: &Me, to: &str, kind: &str, body: &str, retry_key: &str, reply_to: Option<&str>) -> Result<Value, String> {
    if !KINDS.contains(&kind) {
        return Err(format!("kind must be one of: {}", KINDS.join(", ")));
    }
    if body.trim().is_empty() || body.len() > MAX_BODY {
        return Err(format!("body must be 1 to {MAX_BODY} bytes"));
    }
    if retry_key.trim().is_empty() || retry_key.len() > 128 {
        return Err("retry_key is required (1 to 128 characters)".into());
    }
    if to == me.handle {
        return Err("cannot send to yourself".into());
    }
    if !peer_exists(to) && !is_project_address(to) {
        return Err(format!("no peer {to:?}; call peers for the list, or use codex@<project> / claude@<project>"));
    }
    let all = messages();
    // A retry with the same key: the same content returns the first send, different content is refused.
    if let Some((_, m)) = all.iter().find(|(_, m)| m["from"] == me.handle.as_str() && m["retryKey"] == retry_key) {
        let same = m["to"] == to && m["kind"] == kind && m["body"] == body && m["replyTo"].as_str() == reply_to;
        return if same { Ok(json!({ "id": m["id"], "thread": m["thread"], "expires": m["expires"], "duplicate": true })) } else { Err("retry_key reused with different content".into()) };
    }
    let thread = match reply_to {
        Some(r) => all.iter().find(|(_, m)| m["id"] == r).map(|(_, m)| m["thread"].clone()).unwrap_or_else(|| json!(r)),
        None => Value::Null,
    };
    let to_cwd = match to.split_once('@') {
        Some((_, p)) if is_project_address(to) => project_folder(me, p)?,
        _ => None,
    };
    let id = new_id();
    let created = now();
    let thread = if thread.is_null() { json!(id) } else { thread };
    let m = json!({ "id": id, "thread": thread, "from": me.handle, "fromName": me.name, "fromClient": me.client, "project": me.project,
        "to": to, "toCwd": to_cwd, "kind": kind, "body": body, "replyTo": reply_to, "retryKey": retry_key, "created": created, "expires": created + EXPIRES_MS, "acked": null });
    write_whole(&msgs_dir().join(format!("{id}.json")), &m)?;
    audit("send", json!({ "id": id, "thread": m["thread"], "from": me.handle, "fromName": me.name, "to": to, "kind": kind, "body": body, "replyTo": reply_to, "project": me.project }));
    Ok(json!({ "id": id, "thread": m["thread"], "expires": m["expires"] }))
}

/// Pending (not acknowledged, not expired) messages for `me` (its handle or its project address), oldest first.
pub fn inbox(me: &Me, limit: usize) -> Vec<Value> {
    let t = now();
    messages()
        .into_iter()
        .map(|(_, m)| m)
        .filter(|m| for_me(m, me) && m["acked"].is_null() && m["expires"].as_u64().unwrap_or(0) >= t)
        .take(limit.clamp(1, 50))
        .map(|mut m| {
            m.as_object_mut().map(|o| o.remove("retryKey"));
            m
        })
        .collect()
}

pub fn find(id: &str) -> Option<Value> {
    read(&msgs_dir().join(format!("{}.json", safe(id))))
}

/// Marks a message to `me` as seen (a project-address message is then gone for the others). Acknowledging again
/// changes nothing.
pub fn ack(me: &Me, id: &str) -> Result<Value, String> {
    let path = msgs_dir().join(format!("{}.json", safe(id)));
    let mut m = read(&path).ok_or("no such message (expired or never sent)")?;
    if !for_me(&m, me) && m["ackedBy"] != me.handle.as_str() {
        return Err("that message is not addressed to you".into());
    }
    if m["acked"].is_null() {
        m["acked"] = json!(now());
        m["ackedBy"] = json!(me.handle);
        write_whole(&path, &m)?;
        audit("ack", json!({ "id": id, "by": me.handle }));
    }
    Ok(json!({ "id": id, "acked": m["acked"] }))
}

/// For the widget's Mail page: peers and the newest audit entries (full bodies), newest first.
pub fn overview(alive: impl Fn(u32, u64) -> bool, max: usize) -> Value {
    let d = dir();
    let mut lines: Vec<Value> = Vec::new();
    for f in ["log.old.jsonl", "log.jsonl"] {
        for l in fs::read_to_string(d.join(f)).unwrap_or_default().lines() {
            if let Ok(v) = serde_json::from_str(l) {
                lines.push(v);
            }
        }
    }
    lines.reverse();
    lines.truncate(max);
    let pending: Vec<Value> = messages().into_iter().filter(|(_, m)| m["acked"].is_null()).map(|(_, m)| json!({ "id": m["id"], "to": m["to"], "from": m["from"] })).collect();
    json!({ "peers": peers(alive), "log": lines, "pending": pending })
}

/// Empties the mailbox (messages and peers); the audit log stays.
pub fn clear() {
    let _ = fs::remove_dir_all(msgs_dir());
    let _ = fs::remove_dir_all(peers_dir());
    audit("clear", json!({}));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static LOCK: Mutex<()> = Mutex::new(());

    fn me(h: &str, anchor: u32) -> Me {
        Me { handle: h.into(), client: "claude".into(), name: h.into(), project: "p".into(), cwd: "c".into(), anchor, anchor_started: 7 }
    }

    fn sandbox() -> std::sync::MutexGuard<'static, ()> {
        let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("agentmon-mail-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        std::env::set_var("AGENTMON_MAIL_DIR", &d);
        g
    }

    #[test]
    fn old_agents_go_but_a_project_keeps_its_folder() {
        let _g = sandbox();
        let put = |h: &str, cwd: &str, anchor: u32, last: u64| {
            write_whole(&peers_dir().join(format!("{h}.json")), &json!({ "handle": h, "client": "codex", "project": "p", "cwd": cwd, "anchor": anchor, "anchorStarted": 7, "last": last })).unwrap();
        };
        put("new", "C\\p", 1, now());
        put("old", "c/p", 2, 1);
        put("open", "C\\p", 3, 1);
        put("only", "D\\p", 4, 2);
        put("older", "D\\p", 5, 1);
        purge(|pid, _| pid == 3);
        assert_eq!(["new", "old", "open", "only", "older"].map(peer_exists), [true, false, true, true, false]);
        let _ = fs::remove_dir_all(dir());
    }

    #[test]
    fn a_message_goes_to_exactly_its_recipient_and_retries_are_one_copy() {
        let _g = sandbox();
        let (a, b, c) = (me("a", 1), me("b", 2), me("c", 3));
        for p in [&a, &b, &c] {
            save_peer(p).unwrap();
        }
        let first = send(&a, "b", "question", "phrase one", "k1", None).unwrap();
        let again = send(&a, "b", "question", "phrase one", "k1", None).unwrap();
        assert_eq!(first["id"], again["id"]);
        assert!(send(&a, "b", "question", "changed", "k1", None).is_err());
        assert_eq!(inbox(&b, 10).len(), 1);
        assert!(inbox(&c, 10).is_empty());
        assert!(ack(&c, first["id"].as_str().unwrap()).is_err());
        ack(&b, first["id"].as_str().unwrap()).unwrap();
        ack(&b, first["id"].as_str().unwrap()).unwrap();
        assert!(inbox(&b, 10).is_empty());
        let r = send(&b, "a", "answer", "phrase two", "k2", first["id"].as_str()).unwrap();
        assert_eq!(r["thread"], first["thread"]);
        assert!(send(&a, "nobody", "question", "x", "k3", None).is_err());
        assert!(send(&a, "b", "chat", "x", "k4", None).is_err());
        assert!(owns("a", 1, 7) && !owns("a", 2, 7) && !owns("a", 1, 8));
        let x = Me { handle: "x".into(), client: "codex".into(), name: "x".into(), project: "p".into(), cwd: "C\\Sub".into(), anchor: 9, anchor_started: 7 };
        save_peer(&x).unwrap();
        let ps = peers(|_, _| true);
        let pairs = |h: &str| ps.iter().find(|p| p["handle"] == h).unwrap()["pairs"].clone();
        assert_eq!(pairs("x").as_array().unwrap().len(), 3);
        assert_eq!(pairs("a"), json!(["x"]));
        assert_eq!(resolve(&a, "counterpart", |_, _| true).unwrap(), "x");
        assert!(resolve(&x, "counterpart", |_, _| true).is_err());
        assert_eq!(resolve(&a, "counterpart", |_, _| false).unwrap(), "codex@p");
        assert_eq!(resolve(&a, "Codex@P", |_, _| true).unwrap(), "codex@p");
        // Mail to a project address waits for whichever Codex next works there; the first to ack takes it.
        let m = send(&a, "codex@p", "question", "for the next codex", "k5", None).unwrap();
        let y = Me { handle: "y".into(), client: "codex".into(), name: "y".into(), project: "P".into(), cwd: "C".into(), anchor: 4, anchor_started: 7 };
        assert_eq!(inbox(&y, 10).len(), 1);
        assert_eq!(inbox(&x, 10).len(), 1);
        // Another folder with the same name is another project.
        let z = Me { handle: "z".into(), client: "codex".into(), name: "z".into(), project: "p".into(), cwd: "E\\p".into(), anchor: 5, anchor_started: 7 };
        assert!(inbox(&z, 10).is_empty());
        save_peer(&z).unwrap();
        let w = Me { handle: "w".into(), client: "claude".into(), name: "w".into(), project: "q".into(), cwd: "F\\q".into(), anchor: 6, anchor_started: 7 };
        assert!(send(&w, "codex@p", "question", "which p?", "k6", None).unwrap_err().contains("several folders"));
        // A message still being written is not in anyone's inbox yet.
        fs::write(msgs_dir().join("9.tmp1"), json!({ "id": "9", "to": "y", "expires": u64::MAX, "acked": null }).to_string()).unwrap();
        assert!(inbox(&y, 10).iter().all(|m| m["id"] != "9"));
        // A resumed Claude session's mail follows it from its first handle to its real one.
        let first_name = me("tmp", 11);
        save_peer(&first_name).unwrap();
        let held = send(&a, "tmp", "question", "before the resume", "k7", None).unwrap();
        save_peer(&me("real", 11)).unwrap();
        assert!(!peer_exists("tmp"));
        assert!(inbox(&me("real", 11), 10).iter().any(|m| m["id"] == held["id"]));
        assert!(ack(&b, m["id"].as_str().unwrap()).is_err());
        ack(&y, m["id"].as_str().unwrap()).unwrap();
        assert!(inbox(&x, 10).is_empty());
        assert!(related("F:\\Work\\proj", "f:/work/proj/src") && !related("F:\\Work\\proj", "F:\\Work\\project"));
        let log = overview(|_, _| true, 100);
        assert!(log["log"].as_array().unwrap().iter().any(|l| l["body"] == "phrase two"));
        let _ = fs::remove_dir_all(dir());
    }
}
