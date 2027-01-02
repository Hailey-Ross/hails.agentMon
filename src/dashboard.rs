//! The web dashboard's push (orchestrate.hails.app): off until the user turns it on. Outbound only: the widget
//! POSTs signed snapshots; nothing connects in. The reply to an accepted push may ask to reorder waiting queue entries
//! (web_moves.rs), and nothing else. What leaves the PC is status only: no conversation text (last
//! prompt, last reply, left-off notes) except a question while it is open, and no full paths (each path becomes
//! `\<project>\...`), gate commands cut to their first words.

use crate::web_moves::Moves;
use crate::{gate, live, queue_stats, report};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SERVER: &str = "https://orchestrate.hails.app";
const EVERY: Duration = Duration::from_secs(10);
/// The next push when the site is owed something: a move's result, or the live part a full push left out. Long enough
/// for the live thread, which polls every second, to see the new order.
const SOON: Duration = Duration::from_secs(2);
const STATS_EVERY: Duration = Duration::from_secs(5 * 60);
const MAX_BODY: usize = 60 * 1024;
const MAX_QUESTIONS: usize = 24 * 1024;
/// A longer reply is dropped unread.
const MAX_REPLY: usize = 4 * 1024;

/// Only a test build can push anywhere else (a local copy of the site).
fn server() -> String {
    #[cfg(test)]
    if let Ok(s) = std::env::var("AGENTMON_TEST_SERVER") {
        return s;
    }
    SERVER.into()
}

fn settings_file() -> PathBuf {
    gate::dir().join("dashboard.json")
}

pub fn settings() -> Value {
    fs::read(settings_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}))
}

fn save(s: &Value) {
    let _ = fs::write(settings_file(), s.to_string());
}

pub fn set_push(on: bool) {
    let mut s = settings();
    s["push"] = json!(on);
    if !on {
        s["state"] = json!("off");
    }
    save(&s);
}

/// What the page shows: `{"push": bool, "state": "off|enrolling|pending|on|revoked|error", "code", "note"}`.
pub fn status() -> Value {
    let s = settings();
    json!({ "push": s["push"].as_bool().unwrap_or(false), "state": s["state"].as_str().unwrap_or("off"), "code": s["code"], "note": s["note"] })
}

fn b64url(b: &[u8]) -> String {
    report::base64(b).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------- what leaves the PC ----------

fn leaf(p: &str) -> &str {
    p.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("")
}

/// Path prefixes from the slow scan: each project root becomes `\<name>`, each worktree `\<name>\~<leaf>`.
pub fn path_map(slow: &Value) -> Vec<(String, String)> {
    let mut map = Vec::new();
    for p in slow["projects"].as_array().into_iter().flatten() {
        let name = p["name"].as_str().unwrap_or("");
        if let Some(root) = p["root"].as_str() {
            map.push((root.to_string(), format!("\\{name}")));
        }
        for w in p["git"]["worktrees"].as_array().into_iter().flatten() {
            if let Some(path) = w["path"].as_str() {
                map.push((path.to_string(), format!("\\{name}\\~{}", leaf(path))));
            }
        }
    }
    map.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    map
}

fn norm(p: &str) -> String {
    p.to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string()
}

/// A path as it may leave the PC: under a known project its place there, else only its last folder.
pub fn scrub_path(p: &str, map: &[(String, String)]) -> String {
    let n = norm(p);
    let orig = p.replace('/', "\\");
    let orig = orig.trim_end_matches('\\');
    for (from, to) in map {
        let f = norm(from);
        if n == f {
            return to.clone();
        }
        if n.starts_with(&(f.clone() + "\\")) {
            // The rest keeps its own case from the original path.
            if let Some(tail) = orig.get(from.trim_end_matches(['\\', '/']).len() + 1..) {
                return format!("{to}\\{tail}");
            }
        }
    }
    format!("\\?\\{}", leaf(p))
}

/// A command as it may leave the PC: the program, plus the script it runs or, for a tool with subcommands, that word
/// ("cargo build"). Never options, paths or other arguments.
fn short_cmd(c: &str) -> String {
    const SCRIPTS: [&str; 7] = [".ps1", ".sh", ".py", ".vbs", ".js", ".cmd", ".bat"];
    const TOOLS: [&str; 11] = ["cargo", "npm", "pnpm", "yarn", "git", "go", "gh", "dotnet", "docker", "flutter", "adb"];
    let words: Vec<&str> = c.split_whitespace().map(|w| w.trim_matches(['"', '\''])).collect();
    let Some((program, rest)) = words.split_first() else { return String::new() };
    let script = rest.iter().filter(|w| !w.starts_with('-') && !w.contains(['=', '?'])).find(|w| SCRIPTS.iter().any(|e| w.to_lowercase().ends_with(e))).map(|w| leaf(w));
    let tool = leaf(program).to_lowercase();
    let plain = rest.first().copied().filter(|_| TOOLS.contains(&tool.trim_end_matches(".exe"))).filter(|w| w.starts_with(|c: char| c.is_ascii_alphabetic()) && w.chars().all(|c| c.is_ascii_alphabetic() || c == '-'));
    script.or(plain).map_or_else(|| leaf(program).to_string(), |w| format!("{} {w}", leaf(program)))
}

/// Whether a full path with a drive letter starts at this byte, also right behind an option ("/IC:\\inc"). With a slash the
/// letter stands alone, or "https://" would be one.
fn drive_at(b: &[u8], i: usize) -> bool {
    b[i].is_ascii_alphabetic()
        && b.get(i + 1) == Some(&b':')
        && (b.get(i + 2) == Some(&b'\\') || b.get(i + 2) == Some(&b'/') && (i == 0 || !b[i - 1].is_ascii_alphanumeric()))
}

/// A status line as it may leave the PC: up to the first full path, which can hold spaces and so has no clear end.
pub fn scrub_text(s: &str) -> String {
    let b = s.as_bytes();
    let drive = (0..b.len()).find(|&i| drive_at(b, i));
    match drive.into_iter().chain(s.find("\\\\")).min() {
        Some(i) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

/// A question as it may leave the PC: whole, with each full path cut to its place in a project or its last part.
fn scrub_paths(s: &str, map: &[(String, String)]) -> String {
    let b = s.as_bytes();
    let (mut out, mut from, mut i) = (String::new(), 0, 0);
    while i < b.len() {
        if !drive_at(b, i) && !b[i..].starts_with(b"\\\\") {
            i += 1;
            continue;
        }
        let rest = &s[i..];
        // A known folder may hold spaces. Quotes end a path that is in them; otherwise a space does.
        let known = map.iter().map(|(root, _)| root.trim_end_matches(['\\', '/']).len()).find(|&n| {
            rest.get(..n).is_some_and(|r| map.iter().any(|(root, _)| norm(root) == norm(r))) && !rest[n..].starts_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_')
        });
        let quote = s[..i].chars().next_back().filter(|c| matches!(c, '`' | '"' | '\''));
        let start = known.unwrap_or(0);
        let end = match quote.and_then(|c| rest.find(c)) {
            Some(n) => n,
            None => start + rest[start..].find(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | ',' | ';' | ')' | '?' | '*')).unwrap_or(rest.len() - start),
        };
        out.push_str(&s[from..i]);
        out.push_str(&scrub_path(&rest[..end], map));
        i += end.max(1);
        from = i;
    }
    out + &s[from..]
}

/// Words that look like a password, key or code are left out.
fn hide_secrets(s: &str) -> String {
    const STARTS: [&str; 9] = ["ghp_", "gho_", "ghs_", "github_pat_", "sk-", "xox", "AKIA", "eyJ", "-----BEGIN"];
    const NAMES: [&str; 8] = ["password", "passphrase", "token", "secret", "key", "code", "pin", "bearer"];
    // "Exit code: 4" and "Key: the door" are no secrets.
    let secret = |name: &str, v: &str| {
        let name = name.to_lowercase();
        NAMES.iter().any(|n| name.ends_with(n)) && v.len() >= 4 && (name.contains("pass") || v.contains(|c: char| c.is_ascii_digit()) || v.len() >= 16 && v.chars().all(|c| c.is_ascii_alphanumeric()))
    };
    // Without a colon only a word with a digit counts: "the password works", but "password hunter2". A code of plain digits has
    // its own rule.
    let named = |name: &str, v: &str| !name.ends_with("code") && secret(name, v) && v.contains(|c: char| c.is_ascii_digit());
    let codes = s.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| w.ends_with("code") || w.ends_with("codes"));
    let (mut before, mut last) = (String::new(), String::new());
    s.split_inclusive(char::is_whitespace)
        .map(|part| {
            let word = part.trim().trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-');
            let has = |f: fn(&char) -> bool| word.chars().any(|c| f(&c));
            let random = word.len() >= 24
                && word.chars().all(|c| c.is_ascii_alphanumeric() || "_-+=".contains(c))
                && has(char::is_ascii_uppercase) && has(char::is_ascii_lowercase) && has(char::is_ascii_digit);
            let digits = codes && (6..=8).contains(&word.len()) && word.chars().all(|c| c.is_ascii_digit());
            let value = word.split_once(['=', ':']).is_some_and(|(n, v)| secret(n, v));
            let hide = !word.is_empty() && (secret(&before, word) || named(&last, word) || random || digits || value || STARTS.iter().any(|p| word.starts_with(p)));
            let bare = part.trim().trim_end_matches('*');
            // "password = x" and "password is x" still name what follows.
            if matches!(bare, "=" | ":") {
                before = last.clone();
            } else if bare != "is" {
                before = bare.strip_suffix([':', '=']).unwrap_or("").to_string();
                last = word.to_lowercase();
            }
            if hide { part.replace(word, "[hidden]") } else { part.to_string() }
        })
        .collect()
}

/// The open questions for the site, never more than MAX_QUESTIONS bytes of the push.
fn scrub_questions(list: &Value, map: &[(String, String)]) -> Value {
    let clean = |v: &Value, most: usize, end: bool| {
        let s = hide_secrets(&scrub_paths(v.as_str().unwrap_or(""), map));
        let n = s.chars().count();
        match n > most {
            true if end => format!("... {}", s.chars().skip(n - most).collect::<String>()),
            true => s.chars().take(most).collect::<String>() + " ...",
            false => s,
        }
    };
    let mut most = 6000;
    loop {
        let out: Vec<Value> = list.as_array().into_iter().flatten().map(|q| {
            let mut o = json!({ "session": scrub_text(q["session"].as_str().unwrap_or("")), "id": q["id"], "asked": q["asked"] });
            for f in ["line", "text"] {
                if q[f].is_string() {
                    o[f] = json!(clean(&q[f], most, f == "text"));
                }
            }
            if let Some(items) = q["items"].as_array() {
                o["items"] = items.iter().map(|i| {
                    let options: Vec<Value> = i["options"].as_array().into_iter().flatten()
                        .map(|x| json!({ "label": clean(&x["label"], most, false), "description": clean(&x["description"], most, false) })).collect();
                    json!({ "header": clean(&i["header"], most, false), "question": clean(&i["question"], most, false), "multi": i["multi"], "options": options })
                }).collect();
            }
            o
        }).collect();
        let out = Value::Array(out);
        if out.to_string().len() <= MAX_QUESTIONS || most < 50 {
            return out;
        }
        most /= 2;
    }
}

/// A name or title someone typed can hold a path too.
fn scrub_names(o: &mut Value) {
    for f in ["name", "title", "session"] {
        if let Some(s) = o.get(f).and_then(Value::as_str) {
            o[f] = json!(scrub_text(s));
        }
    }
}

pub fn scrub_slow(slow: &Value, map: &[(String, String)]) -> Value {
    let mut v = slow.clone();
    for p in v["projects"].as_array_mut().into_iter().flatten() {
        if let Some(r) = p["root"].as_str() {
            p["root"] = json!(scrub_path(r, map));
        }
        p["leftOff"] = json!({ "lines": [], "todoCount": 0 });
        // Not by index: indexing would add the key to a project that is no git repo.
        for w in p.pointer_mut("/git/worktrees").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(path) = w["path"].as_str() {
                w["path"] = json!(scrub_path(path, map));
            }
        }
        for s in p["sessions"].as_array_mut().into_iter().flatten() {
            scrub_names(s);
            s["lastPrompt"] = json!("");
            s["lastSaid"] = json!("");
        }
    }
    v
}

pub fn scrub_live(live: &Value, map: &[(String, String)]) -> Value {
    let mut v = live.clone();
    let d = &mut v["data"];
    if let Some(q) = d.get_mut("questions") {
        *q = scrub_questions(q, map);
    }
    for s in d["sessions"].as_array_mut().into_iter().flatten() {
        scrub_names(s);
        if let Some(c) = s["cwd"].as_str() {
            s["cwd"] = json!(scrub_path(c, map));
        }
        for t in s["tasks"].as_array_mut().into_iter().flatten() {
            t["label"] = json!(short_cmd(t["label"].as_str().unwrap_or("")));
        }
        for a in s["subagents"].as_array_mut().into_iter().flatten() {
            a["description"] = json!("");
        }
    }
    for k in d["kitten"].as_array_mut().into_iter().flatten() {
        scrub_names(k);
        for f in ["text", "progress_label"] {
            if let Some(s) = k[f].as_str() {
                k[f] = json!(hide_secrets(&scrub_text(s)));
            }
        }
    }
    for j in d["jobs"].as_array_mut().into_iter().flatten() {
        j["detail"] = Value::Null;
        j["needs"] = if j["needs"].as_str().is_some_and(|n| !n.is_empty()) { json!("your answer") } else { Value::Null };
    }
    // What Codex says is conversation text; the page shows "doing" instead.
    for list in d.get_mut("codex").and_then(Value::as_object_mut).into_iter().flat_map(|c| c.values_mut()) {
        for j in list.as_array_mut().into_iter().flatten().filter(|j| j.is_object()) {
            scrub_names(j);
            if let Some(o) = j.as_object_mut() {
                o.remove("said");
            }
        }
    }
    for list in ["jobs", "waiting"] {
        for j in d["gate"][list].as_array_mut().into_iter().flatten() {
            scrub_names(j);
            if let Some(c) = j["cmd"].as_str() {
                j["cmd"] = json!(short_cmd(c));
            }
            if let Some(c) = j["cwd"].as_str() {
                j["cwd"] = json!(scrub_path(c, map));
            }
            // Automatic locks are full folder paths.
            for l in j["locks"].as_array_mut().into_iter().flatten() {
                *l = json!(leaf(l.as_str().unwrap_or("")));
            }
        }
    }
    v
}

/// The chart's line for this minute; its sessions are [id, name, folder, state].
fn minute_line(live: &Value) -> Value {
    let mut m = crate::history::line(live);
    for s in m["s"].as_array_mut().into_iter().flatten() {
        s[1] = json!(scrub_text(s[1].as_str().unwrap_or("")));
    }
    m
}

// ---------- sending ----------

/// curl's output: the reply, then a line with the HTTP status. Never holds more than the longest reply allowed; a
/// longer one is read to its end only for the status (None).
fn read_reply(mut out: impl Read) -> (u16, Option<Vec<u8>>) {
    const STATUS_LINE: usize = "\n200".len();
    let mut kept = Vec::new();
    let mut chunk = [0u8; 512];
    let mut over = false;
    while let Ok(n @ 1..) = out.read(&mut chunk) {
        kept.extend_from_slice(&chunk[..n]);
        if kept.len() > MAX_REPLY + STATUS_LINE {
            over = true;
            kept.drain(..kept.len() - STATUS_LINE);
        }
    }
    let split = kept.iter().rposition(|&b| b == b'\n').unwrap_or(0);
    let status = String::from_utf8_lossy(&kept[split..]).trim().parse().unwrap_or(0);
    kept.truncate(split);
    (status, (!over).then_some(kept))
}

/// The HTTP status and the reply (None = over MAX_REPLY).
fn post(path: &str, headers: &[(String, String)], body: &[u8]) -> Result<(u16, Option<Vec<u8>>), String> {
    let file = gate::dir().join(format!("dashboard-{}.tmp", std::process::id()));
    fs::write(&file, body).map_err(|e| e.to_string())?;
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let mut c = Command::new(root.join(r"System32\curl.exe"));
    c.args(["-sS", "--max-time", "20", "-A", "agentmon", "-w", "\n%{http_code}", "-X", "POST", "-H", "Content-Type: application/json"]);
    for (k, v) in headers {
        c.arg("-H").arg(format!("{k}: {v}"));
    }
    c.arg("--data-binary").arg(format!("@{}", file.display())).arg(format!("{}{path}", server())).creation_flags(0x0800_0000);
    let out = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().and_then(|mut child| {
        let reply = child.stdout.take().map(read_reply).unwrap_or_default();
        Ok((child.wait()?, reply))
    });
    let _ = fs::remove_file(&file);
    let (exit, reply) = out.map_err(|e| format!("curl: {e}"))?;
    if !exit.success() {
        return Err("could not reach orchestrate.hails.app".into());
    }
    Ok(reply)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn enroll(s: &mut Value, key: &report::Key, point: &[u8; 65]) -> Result<(), String> {
    let pubk = b64url(point);
    let time = now_ms();
    let sig = b64url(&report::sign(key, format!("agentmon-enroll-v1\n{time}\n{pubk}").as_bytes())?);
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    let body = json!({ "v": 1, "name": name, "pub": pubk, "time": time, "sig": sig }).to_string();
    let (status, answer) = post("/v1/enroll", &[], body.as_bytes())?;
    let a: Value = serde_json::from_slice(&answer.unwrap_or_default()).unwrap_or(Value::Null);
    match (status, a["code"].as_str()) {
        (200 | 202, Some(code)) => {
            s["code"] = json!(code);
            s["state"] = json!("pending");
            Ok(())
        }
        _ => Err(format!("enrolling: HTTP {status}")),
    }
}

/// What one push should carry: the latest live, slow only when it changed, a minute line once a minute, the answers to
/// moves until they got through, and the queue stats when due.
struct Parts<'a> {
    live: Option<Value>,
    slow: Option<Value>,
    minute: Option<Value>,
    done: &'a [Value],
    stats: Option<&'a Value>,
}

/// What an accepted push carried, and the reply when it may hold moves.
struct Sent {
    live: bool,
    slow: bool,
    stats: bool,
    reply: Option<Vec<u8>>,
}

/// The body to send, and which parts are in it. When not everything fits, slow or the stats go without live, which
/// follows in the next push; slow is left out only when it is too large even alone.
fn compose(seq: u64, p: &Parts) -> (Vec<u8>, Sent) {
    let build = |(live, slow, stats): (bool, bool, bool)| {
        let mut body = json!({ "v": 1, "seq": seq, "sent": now_ms(), "live": p.live.as_ref().filter(|_| live), "slow": p.slow.as_ref().filter(|_| slow), "minute": p.minute });
        if !p.done.is_empty() {
            body["movesDone"] = json!(p.done);
        }
        if let Some(s) = p.stats.filter(|_| stats) {
            body["stats"] = s.clone();
        }
        (body.to_string().into_bytes(), Sent { live, slow, stats, reply: None })
    };
    let (live, slow, stats) = (p.live.is_some(), p.slow.is_some(), p.stats.is_some());
    [(live, slow, stats), (true, true, false), (false, true, false), (true, false, true), (false, false, true)]
        .into_iter()
        .filter(|&(l, w, t)| l <= live && w <= slow && t <= stats)
        .map(build)
        .find(|(bytes, _)| bytes.len() <= MAX_BODY)
        .unwrap_or_else(|| build((live, false, false)))
}

/// One push. Returns what it carried, or None when the server did not take it (this PC is not approved).
fn push(s: &mut Value, key: &report::Key, point: &[u8; 65], parts: &Parts) -> Result<Option<Sent>, String> {
    let seq = s["seq"].as_u64().unwrap_or(0) + 1;
    let (bytes, sent) = compose(seq, parts);
    let time = now_ms().to_string();
    let sig = b64url(&report::sign(key, format!("agentmon-snapshot-v1\n{time}\n{}", hex(&report::sha256(&bytes)?)).as_bytes())?);
    let kid = b64url(&report::sha256(point)?[..16]);
    let headers = [("X-AgentMon-Key".to_string(), kid), ("X-AgentMon-Time".to_string(), time), ("X-AgentMon-Signature".to_string(), sig)];
    s["seq"] = json!(seq);
    let (status, answer) = post("/v1/snapshot", &headers, &bytes)?;
    let reason = String::from_utf8_lossy(answer.as_deref().unwrap_or_default()).to_lowercase();
    match status {
        200..=299 => {
            s["state"] = json!("on");
            s["code"] = Value::Null;
            Ok(Some(Sent { reply: answer.filter(|_| status == 200), ..sent }))
        }
        401 if reason.contains("pending") => Ok(None),
        401 if reason.contains("unknown") => {
            // The pending entry expired, or the key was never enrolled: enroll again.
            s["state"] = json!("enrolling");
            Ok(None)
        }
        403 if reason.contains("revoked") => {
            s["state"] = json!("revoked");
            s["push"] = json!(false);
            Ok(None)
        }
        _ => Err(format!("push: HTTP {status}")),
    }
}

/// The latest snapshots, kept by the live and scan threads for the pusher.
#[derive(Default)]
pub struct Latest {
    pub live: Option<String>,
    pub slow: Option<String>,
    pub slow_rev: u64,
}

pub fn start(latest: Arc<Mutex<Latest>>) {
    std::thread::spawn(move || {
        let mut sent_slow = 0u64;
        let mut next_minute = Instant::now();
        let mut moves = Moves::load(gate::dir().join("dashboard-moves.json"));
        // Kept until a push carried them, so the log is read only once per period.
        let mut stats: Option<Value> = None;
        let mut next_stats = Instant::now();
        let mut live_due = false;
        let mut wait = EVERY;
        loop {
            std::thread::sleep(wait);
            wait = EVERY;
            let mut s = settings();
            if !s["push"].as_bool().unwrap_or(false) {
                continue;
            }
            let Ok((key, point)) = report::key_at(&gate::dir().join("dashboard-key.bin")) else { continue };
            let (live, slow, rev) = {
                let l = latest.lock().unwrap_or_else(|e| e.into_inner());
                (l.live.clone(), l.slow.clone(), l.slow_rev)
            };
            let live: Option<Value> = live.and_then(|x| serde_json::from_str(&x).ok());
            let slow: Option<Value> = slow.and_then(|x| serde_json::from_str(&x).ok());
            let state = s["state"].as_str().unwrap_or("off").to_string();
            let mut reply = None;
            let result = if matches!(state.as_str(), "off" | "enrolling" | "revoked") {
                enroll(&mut s, &key, &point)
            } else {
                // Until this PC is approved a push only asks whether it is: nothing about the work goes along.
                let on = state == "on";
                let minute = if on && Instant::now() >= next_minute { live.as_ref().map(minute_line) } else { None };
                if on && stats.is_none() && Instant::now() >= next_stats {
                    stats = Some(queue_stats::read());
                }
                // Always from the latest slow scan, also when that is not sent.
                let map = slow.as_ref().map(path_map).unwrap_or_default();
                let had_minute = minute.is_some();
                let parts = Parts {
                    live: live.as_ref().filter(|_| on).map(|l| scrub_live(l, &map)),
                    slow: slow.as_ref().filter(|_| on && rev != sent_slow && !live_due).map(|x| scrub_slow(x, &map)),
                    minute,
                    done: moves.done(),
                    stats: stats.as_ref().filter(|_| !live_due),
                };
                let r = push(&mut s, &key, &point, &parts);
                drop(parts);
                if r.is_ok() && had_minute {
                    next_minute = Instant::now() + Duration::from_secs(60);
                }
                r.map(|sent| {
                    let Some(sent) = sent else { return };
                    moves.answers_sent();
                    if sent.slow {
                        sent_slow = rev;
                    }
                    if sent.stats {
                        stats = None;
                        next_stats = Instant::now() + STATS_EVERY;
                    }
                    live_due = live.is_some() && !sent.live;
                    if live_due {
                        wait = SOON;
                    }
                    reply = sent.reply;
                })
            };
            match result {
                Ok(()) => s["note"] = Value::Null,
                Err(e) => s["note"] = json!(e),
            }
            // The user may have turned it off meanwhile.
            let now = settings();
            if !now["push"].as_bool().unwrap_or(false) {
                continue;
            }
            save(&s);
            let act = |id: &str, before: Option<&str>| {
                let r = gate::move_before(id, before, &live::processes(), "website");
                r.map(|note| scrub_text(&note)).map_err(|e| scrub_text(&e))
            };
            if reply.is_some_and(|r| moves.handle(&r, now_ms(), act)) {
                wait = SOON;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pushes a made-up queue to a local copy of the site until three of its moves were answered (run by hand:
    /// AGENTMON_TEST_SERVER=http://127.0.0.1:<port>, --ignored --nocapture). Uses its own key and never the real queue.
    #[test]
    #[ignore]
    fn local_site_moves_a_made_up_queue() {
        let at = std::env::var("AGENTMON_TEST_SERVER").unwrap_or_default();
        assert!(["http://127.0.0.1:", "http://localhost:"].iter().any(|l| at.starts_with(l)), "a local address only");
        let tmp = std::env::temp_dir().join(format!("agentmon-site-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let (key, point) = report::key_at(&tmp.join("key.bin")).unwrap();
        let mut moves = Moves::load(tmp.join("moves.json"));
        let mut line: Vec<String> = (1..=4).map(|i| format!("{i}-{i}.json")).collect();
        let stats = json!({ "at": now_ms(), "days": [{ "day": crate::history::local_day(now_ms()).0, "jobs": 3, "failed": 1, "waitMedianS": 20, "waitP90S": 90, "waitMaxS": 90, "runMin": 12.5,
            "agents": [{ "name": "test agent 1", "jobs": 3, "waitMedianS": 20, "waitMaxS": 90, "runMin": 12.5 }] }] });
        let mut s = json!({});
        enroll(&mut s, &key, &point).unwrap();
        println!("APPROVE {}", s["code"]);
        let codex = json!({ "places": 3, "used": 12, "resets": now_ms() + 86_400_000, "recent": [{ "session": "test agent 1", "project": "test", "title": "A made-up job that ended", "seconds": 90, "ok": true, "at": now_ms() - 60_000 }],
            "jobs": [{ "pid": 1, "session": "test agent 1", "project": "test", "title": "A made-up job", "kind": "research", "subs": 2, "state": "running", "created": now_ms() - 90_000, "started": now_ms() - 60_000 }],
            "waiting": [{ "pid": 2, "session": "test agent 2", "project": "test", "title": "Another made-up job", "kind": "build", "state": "waiting", "created": now_ms() - 30_000, "started": 0 }] });
        let mut answered = 0;
        for _ in 0..100 {
            let waiting: Vec<Value> = line
                .iter()
                .map(|id| json!({ "id": id, "pid": 1, "session": format!("test agent {}", &id[..1]), "cmd": "cargo test", "created": now_ms() - 60_000, "kind": "run", "exclusive": false, "locks": [] }))
                .collect();
            let live = json!({ "t": now_ms(), "data": { "sessions": [], "kitten": [], "agents": [], "jobs": [], "gate": { "slots": 3, "jobs": [], "waiting": waiting }, "codex": codex } });
            let parts = Parts { live: Some(live), slow: None, minute: None, done: moves.done(), stats: Some(&stats) };
            let carried = parts.done.len();
            let sent = push(&mut s, &key, &point, &parts).unwrap();
            println!("push {}: {}", s["seq"], sent.as_ref().map_or("not approved yet".into(), |r| format!("taken, {} bytes back", r.reply.as_ref().map_or(0, Vec::len))));
            if let Some(sent) = sent {
                moves.answers_sent();
                if carried > 0 {
                    println!("ANSWERED {carried}, the site now has {line:?}");
                    answered += carried;
                    if answered >= 3 {
                        break;
                    }
                }
                moves.handle(&sent.reply.unwrap_or_default(), now_ms(), |id, before| {
                    println!("MOVE {id} before {before:?}");
                    let from = line.iter().position(|x| x == id).ok_or("no longer waiting")?;
                    if before.is_some_and(|b| b == id || !line.iter().any(|x| x == b)) {
                        return Err("no longer waiting".into());
                    }
                    let id = line.remove(from);
                    let to = before.and_then(|b| line.iter().position(|x| x == b)).unwrap_or(line.len());
                    line.insert(to, id);
                    Ok("Moved".into())
                });
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        let _ = fs::remove_dir_all(&tmp);
        assert!(answered >= 3, "{answered} moves answered");
    }

    #[test]
    fn a_reply_over_the_limit_is_dropped_but_its_status_counts() {
        let out = |body: usize, status: &str| [vec![b'x'; body], format!("\n{status}").into_bytes()].concat();
        assert_eq!(read_reply(&out(0, "204")[..]), (204, Some(Vec::new())));
        assert_eq!(read_reply(&b"{\n}\n200"[..]), (200, Some(b"{\n}".to_vec())));
        assert_eq!(read_reply(&out(MAX_REPLY, "200")[..]), (200, Some(vec![b'x'; MAX_REPLY])));
        for over in [MAX_REPLY + 1, MAX_REPLY + 3, MAX_REPLY + 600, 100_000] {
            assert_eq!(read_reply(&out(over, "200")[..]), (200, None), "{over}");
        }
        assert_eq!(read_reply(&b""[..]), (0, Some(Vec::new())));
    }

    #[test]
    fn a_full_push_sends_slow_or_stats_first_and_live_next() {
        let part = |kb: usize| Some(json!("x".repeat(kb * 1024)));
        let done = [json!({ "id": "a", "ok": true, "note": "" })];
        // Sizes in KB (0 = none) of live, slow, stats; then which of them go.
        for (sizes, want) in [
            ((10, 10, 10), (true, true, true)),
            ((30, 25, 20), (true, true, false)),
            ((40, 40, 0), (false, true, false)),
            ((40, 40, 10), (false, true, false)),
            ((40, 0, 0), (true, false, false)),
            ((40, 0, 30), (false, false, true)),
            ((40, 70, 0), (true, false, false)),
            ((40, 70, 10), (true, false, true)),
            ((0, 40, 0), (false, true, false)),
            ((62, 0, 0), (true, false, false)),
        ] {
            let some = |kb: usize| part(kb).filter(|_| kb > 0);
            let stats = some(sizes.2);
            let p = Parts { live: some(sizes.0), slow: some(sizes.1), minute: Some(json!({ "t": 1 })), done: &done, stats: stats.as_ref() };
            let (bytes, sent) = compose(7, &p);
            assert_eq!((sent.live, sent.slow, sent.stats), want, "{sizes:?}");
            let b: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!((!b["live"].is_null(), !b["slow"].is_null(), b.get("stats").is_some()), want, "{sizes:?}");
            assert!(b.get("live").is_some() && b["minute"]["t"] == 1 && b["seq"] == 7);
            assert_eq!(b["movesDone"], json!(done));
        }
        let (bytes, _) = compose(1, &Parts { live: None, slow: None, minute: None, done: &[], stats: None });
        let b: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(b.get("movesDone").is_none() && b.get("stats").is_none());
        // What a PC waiting for approval sends.
        assert!(["live", "slow", "minute"].iter().all(|k| b[*k].is_null()) && b.as_object().unwrap().len() == 6);
    }

    fn slow() -> Value {
        json!({ "projects": [{ "name": "agentMon", "root": "F:\\Code\\agentMon", "leftOff": "notes",
            "git": { "worktrees": [{ "leaf": "wt1", "path": "K:\\trees\\wt1" }] },
            "sessions": [{ "id": "1", "lastPrompt": "secret prompt", "lastSaid": "secret reply", "title": "t" }] }] })
    }

    #[test]
    fn paths_become_project_places() {
        let map = path_map(&slow());
        assert_eq!(scrub_path("F:\\Code\\agentMon", &map), "\\agentMon");
        assert_eq!(scrub_path("f:/code/agentmon/src/Bin", &map), "\\agentMon\\src\\Bin");
        assert_eq!(scrub_path("K:\\trees\\wt1\\x", &map), "\\agentMon\\~wt1\\x");
        assert_eq!(scrub_path("C:\\Users\\someone\\secret\\thing", &map), "\\?\\thing");
    }

    #[test]
    fn the_push_says_what_codex_works_on() {
        let job = |state: &str| json!({ "pid": 7, "session": "me", "project": "site", "title": "Trace the lock", "state": state, "created": 1, "started": 2 });
        let recent = json!([{ "session": "me", "project": "site", "seconds": 90, "ok": true, "at": 3 }]);
        let mut talks = job("running");
        talks["said"] = json!("Codex's own words");
        let live = json!({ "t": 1, "data": { "codex": { "jobs": [talks], "waiting": [job("waiting")], "places": 3, "used": 20.0, "resets": 9, "recent": recent } } });
        let c = scrub_live(&live, &[])["data"]["codex"].clone();
        for (list, state) in [("jobs", "running"), ("waiting", "waiting")] {
            assert_eq!(c[list][0], json!({ "pid": 7, "session": "me", "project": "site", "title": "Trace the lock", "state": state, "created": 1, "started": 2 }));
        }
        assert_eq!((&c["used"], &c["recent"]), (&json!(20.0), &recent));
        // The page tells an older widget by the missing key.
        assert!(scrub_live(&json!({ "t": 1, "data": {} }), &[])["data"].get("codex").is_none());
    }

    #[test]
    fn a_question_goes_out_whole_without_paths_or_secrets() {
        let map = vec![("F:\\My Code\\site".to_string(), "\\site".to_string())];
        assert_eq!(scrub_paths("Delete F:\\My Code\\site\\a b.txt, then push?", &map), "Delete \\site\\a b.txt, then push?");
        assert_eq!(scrub_paths("See `C:\\Users\\me\\my files\\x.txt` and d:/tmp/y.log?", &map), "See `\\?\\x.txt` and \\?\\y.log?");
        assert_eq!(scrub_paths("Is https://a.b/c fine \u{2665}?", &map), "Is https://a.b/c fine \u{2665}?");
        assert_eq!(hide_secrets("The password: hunter2 works"), "The password: [hidden] works");
        assert_eq!(hide_secrets("Exit code: 4. Key: the door"), "Exit code: 4. Key: the door");
        assert_eq!(hide_secrets("Use ghp_abc or Zx81kQ0pLm27TtYwQe55RrBn?"), "Use [hidden] or [hidden]?");
        assert_eq!(hide_secrets("Enter code 482913, commit 6c1c981?"), "Enter code [hidden], commit 6c1c981?");
        for (said, sent) in [
            ("Is the password hunter2 right?", "Is the password [hidden] right?"),
            ("The password is hunter2.", "The password is [hidden]."),
            ("Set password = hunter?", "Set password = [hidden]?"),
            ("Use token: abcdefghijklmnop?", "Use token: [hidden]?"),
            ("Send Authorization: Bearer abc123def456?", "Send Authorization: Bearer [hidden]?"),
            ("The password works. Is the key ready, or exit code 1073741819?", "The password works. Is the key ready, or exit code 1073741819?"),
        ] {
            assert_eq!(hide_secrets(said), sent);
        }
        assert_eq!(scrub_paths("Add /IC:\\me\\inc to cl?", &map), "Add /I\\?\\inc to cl?");
        let line = scrub_live(&json!({ "data": { "kitten": [{ "text": "Question: is password: hunter2 right?" }] } }), &map).to_string();
        assert!(!line.contains("hunter2"), "{line}");
        assert_eq!(hide_secrets("Keep 482913 rows?\n\nYes"), "Keep 482913 rows?\n\nYes");
        assert_eq!(hide_secrets("Should Codex read 482913 encoded rows?"), "Should Codex read 482913 encoded rows?");
        assert_eq!(hide_secrets("My backup codes: 482913"), "My backup codes: [hidden]");
        let q = json!({ "session": "Site", "id": "1", "asked": 5, "line": "push?", "text": "x ".repeat(1500), "items": [{ "header": "H", "question": "Q?", "multi": false, "options": [{ "label": "A", "description": "at C:\\a\\b" }] }] });
        let one = scrub_live(&json!({ "data": { "questions": [q] } }), &map)["data"]["questions"][0].clone();
        assert_eq!((&one["text"], &one["items"][0]["options"][0]["description"]), (&q["text"], &json!("at \\?\\b")));
        assert!(scrub_questions(&json!(vec![q; 12]), &map).to_string().len() <= MAX_QUESTIONS);
    }

    #[test]
    fn the_push_leaves_conversations_out() {
        let map = path_map(&slow());
        let out = scrub_slow(&slow(), &map).to_string();
        assert!(!out.contains("secret") && !out.contains("notes") && !out.contains("F:\\\\") && !out.contains("K:\\\\"), "{out}");
        // A project that is no git repo stays that way, and the page can read leftOff.
        let plain = scrub_slow(&json!({ "projects": [{ "name": "docs", "root": "F:\\docs", "git": null, "leftOff": { "lines": ["x"], "todoCount": 2 } }] }), &map);
        assert!(plain["projects"][0]["git"].is_null());
        assert_eq!(plain["projects"][0]["leftOff"], json!({ "lines": [], "todoCount": 0 }));
        let live = json!({ "t": 1, "data": {
            "sessions": [{ "cwd": "F:\\Code\\agentMon", "tasks": [{ "label": "curl secret9token" }], "subagents": [{ "description": "secret plan", "type": "Explore" }] }],
            "jobs": [{ "detail": "secret detail", "needs": "secret question" }, { "detail": "x", "needs": null }],
            "gate": { "jobs": [{ "cmd": "C:\\tools\\cargo.exe test --release -j 4", "locks": ["f:\\code\\agentmon", "out:k:\\out\\target", "phone"] }],
                "waiting": [{ "cmd": "deploy --token secret", "locks": ["f:\\private\\x"] }] } } });
        let l = scrub_live(&live, &map);
        assert_eq!(l["data"]["sessions"][0]["cwd"], "\\agentMon");
        assert_eq!(l["data"]["gate"]["jobs"][0]["cmd"], "cargo.exe test");
        assert_eq!(l["data"]["gate"]["jobs"][0]["locks"], json!(["agentmon", "target", "phone"]));
        assert_eq!(l["data"]["jobs"][0]["needs"], "your answer");
        assert!(l["data"]["jobs"][1]["needs"].is_null());
        let text = l.to_string();
        assert!(!text.contains("secret") && !text.contains("private") && !text.contains(":\\\\"), "{text}");
        assert_eq!(short_cmd("pwsh -NoProfile -File C:\\a\\build.ps1 -Key abc"), "pwsh build.ps1");
        assert_eq!(short_cmd("deploy --password=private.js"), "deploy");
        assert_eq!(short_cmd("node key=a.js run.js"), "node run.js");
        assert_eq!(short_cmd("bash -c go test"), "bash");
        assert_eq!(short_cmd("echo confidential"), "echo");
        assert_eq!(scrub_text("Question: delete C:\\Users\\me\\my files\\x.txt?"), "Question: delete ...");
        assert_eq!(scrub_text("Reading \\\\nas\\share"), "Reading ...");
        let typed = json!({ "data": { "sessions": [{ "id": "1", "name": "Fix C:\\p\\a.db", "cwd": "F:\\x" }], "kitten": [{ "session": "Fix C:\\p\\a.db" }],
            "gate": { "waiting": [{ "session": "Fix C:\\p\\a.db", "cmd": "x" }] },
            "codex": { "jobs": [{ "title": "Look at C:\\p\\b.txt", "said": "s" }], "waiting": [{ "title": "Look at C:\\p\\b.txt", "said": "s" }], "recent": [{ "title": "Look at C:\\p\\b.txt" }] } } });
        let sent = scrub_live(&typed, &[]).to_string() + &minute_line(&typed).to_string();
        assert!(!sent.contains("p\\\\") && !sent.contains("said"), "{sent}");
        assert!(sent.contains("Look at ...") && sent.contains("Fix ..."), "{sent}");
        // Nothing is added to an entry that has no such field.
        assert_eq!(scrub_live(&json!({ "data": { "kitten": [{ "text": "a" }] } }), &[])["data"]["kitten"], json!([{ "text": "a" }]));
        assert_eq!(scrub_text("Waiting: https://a.b, step 2: tests"), "Waiting: https://a.b, step 2: tests");
    }
}
