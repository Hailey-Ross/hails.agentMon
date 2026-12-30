//! The web dashboard's push (orchestrate.hails.app): off until the user turns it on. Outbound only: the widget
//! POSTs signed snapshots; nothing connects in. What leaves the PC is status only: no conversation text (last
//! prompt, last reply, left-off notes) and no full paths (each path becomes `\<project>\...`), gate commands
//! cut to their first words.

use crate::{gate, report};
use serde_json::{json, Value};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SERVER: &str = "https://orchestrate.hails.app";
const EVERY: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 60 * 1024;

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

fn short_cmd(c: &str) -> String {
    c.split_whitespace().take(3).map(leaf).collect::<Vec<_>>().join(" ")
}

pub fn scrub_slow(slow: &Value, map: &[(String, String)]) -> Value {
    let mut v = slow.clone();
    for p in v["projects"].as_array_mut().into_iter().flatten() {
        if let Some(r) = p["root"].as_str() {
            p["root"] = json!(scrub_path(r, map));
        }
        p["leftOff"] = Value::Null;
        for w in p["git"]["worktrees"].as_array_mut().into_iter().flatten() {
            if let Some(path) = w["path"].as_str() {
                w["path"] = json!(scrub_path(path, map));
            }
        }
        for s in p["sessions"].as_array_mut().into_iter().flatten() {
            s["lastPrompt"] = json!("");
            s["lastSaid"] = json!("");
        }
    }
    v
}

pub fn scrub_live(live: &Value, map: &[(String, String)]) -> Value {
    let mut v = live.clone();
    let d = &mut v["data"];
    for s in d["sessions"].as_array_mut().into_iter().flatten() {
        if let Some(c) = s["cwd"].as_str() {
            s["cwd"] = json!(scrub_path(c, map));
        }
    }
    for list in ["jobs", "waiting"] {
        for j in d["gate"][list].as_array_mut().into_iter().flatten() {
            if let Some(c) = j["cmd"].as_str() {
                j["cmd"] = json!(short_cmd(c));
            }
            if let Some(c) = j["cwd"].as_str() {
                j["cwd"] = json!(scrub_path(c, map));
            }
        }
    }
    v
}

// ---------- sending ----------

fn post(path: &str, headers: &[(String, String)], body: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let file = gate::dir().join(format!("dashboard-{}.tmp", std::process::id()));
    fs::write(&file, body).map_err(|e| e.to_string())?;
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let mut c = Command::new(root.join(r"System32\curl.exe"));
    c.args(["-sS", "--max-time", "20", "-A", "agentmon", "-w", "\n%{http_code}", "-X", "POST", "-H", "Content-Type: application/json"]);
    for (k, v) in headers {
        c.arg("-H").arg(format!("{k}: {v}"));
    }
    let out = c.arg("--data-binary").arg(format!("@{}", file.display())).arg(format!("{SERVER}{path}")).creation_flags(0x0800_0000).output();
    let _ = fs::remove_file(&file);
    let out = out.map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err("could not reach orchestrate.hails.app".into());
    }
    let split = out.stdout.iter().rposition(|&b| b == b'\n').unwrap_or(0);
    let status = String::from_utf8_lossy(&out.stdout[split..]).trim().parse().unwrap_or(0);
    Ok((status, out.stdout[..split].to_vec()))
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
    let a: Value = serde_json::from_slice(&answer).unwrap_or(Value::Null);
    match (status, a["code"].as_str()) {
        (200 | 202, Some(code)) => {
            s["code"] = json!(code);
            s["state"] = json!("pending");
            Ok(())
        }
        _ => Err(format!("enrolling: HTTP {status}")),
    }
}

/// One push: the latest live / slow (slow only when it changed) and a minute line once a minute.
fn push(s: &mut Value, key: &report::Key, point: &[u8; 65], live: Option<&Value>, slow: Option<&Value>, minute: Option<Value>) -> Result<(), String> {
    let map = slow.map(path_map).unwrap_or_default();
    let seq = s["seq"].as_u64().unwrap_or(0) + 1;
    let mut body = json!({ "v": 1, "seq": seq, "sent": now_ms(),
        "live": live.map(|l| scrub_live(l, &map)), "slow": slow.map(|x| scrub_slow(x, &map)), "minute": minute });
    let mut bytes = body.to_string().into_bytes();
    if bytes.len() > MAX_BODY {
        body["slow"] = Value::Null;
        bytes = body.to_string().into_bytes();
    }
    let time = now_ms().to_string();
    let sig = b64url(&report::sign(key, format!("agentmon-snapshot-v1\n{time}\n{}", hex(&report::sha256(&bytes)?)).as_bytes())?);
    let kid = b64url(&report::sha256(point)?[..16]);
    let headers = [("X-AgentMon-Key".to_string(), kid), ("X-AgentMon-Time".to_string(), time), ("X-AgentMon-Signature".to_string(), sig)];
    s["seq"] = json!(seq);
    let (status, answer) = post("/v1/snapshot", &headers, &bytes)?;
    let reason = String::from_utf8_lossy(&answer).to_lowercase();
    match status {
        200..=299 => {
            s["state"] = json!("on");
            s["code"] = Value::Null;
            Ok(())
        }
        401 if reason.contains("pending") => Ok(()),
        401 if reason.contains("unknown") => {
            // The pending entry expired, or the key was never enrolled: enroll again.
            s["state"] = json!("enrolling");
            Ok(())
        }
        403 if reason.contains("revoked") => {
            s["state"] = json!("revoked");
            s["push"] = json!(false);
            Ok(())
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
        loop {
            std::thread::sleep(EVERY);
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
            let result = if matches!(state.as_str(), "off" | "enrolling" | "revoked") {
                enroll(&mut s, &key, &point)
            } else {
                let minute = if Instant::now() >= next_minute { live.as_ref().map(crate::history::line) } else { None };
                let send_slow = rev != sent_slow;
                let r = push(&mut s, &key, &point, live.as_ref(), if send_slow { slow.as_ref() } else { None }, minute.clone());
                if r.is_ok() {
                    if send_slow {
                        sent_slow = rev;
                    }
                    if minute.is_some() {
                        next_minute = Instant::now() + Duration::from_secs(60);
                    }
                }
                r
            };
            match result {
                Ok(()) => s["note"] = Value::Null,
                Err(e) => s["note"] = json!(e),
            }
            // The user may have turned it off meanwhile.
            let now = settings();
            if now["push"].as_bool().unwrap_or(false) {
                save(&s);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_push_leaves_conversations_out() {
        let map = path_map(&slow());
        let out = scrub_slow(&slow(), &map).to_string();
        assert!(!out.contains("secret") && !out.contains("notes") && !out.contains("F:\\\\") && !out.contains("K:\\\\"), "{out}");
        let live = json!({ "t": 1, "data": { "sessions": [{ "cwd": "F:\\Code\\agentMon" }],
            "gate": { "jobs": [{ "cmd": "C:\\tools\\cargo.exe test --release -j 4" }], "waiting": [] } } });
        let l = scrub_live(&live, &map);
        assert_eq!(l["data"]["sessions"][0]["cwd"], "\\agentMon");
        assert_eq!(l["data"]["gate"]["jobs"][0]["cmd"], "cargo.exe test --release");
    }
}
