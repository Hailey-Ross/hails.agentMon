//! What agents are asking right now: the choices of an open question, or the message that ends with one. Read from the
//! session's transcript while it waits, and gone as soon as it is answered. The web dashboard gets these too, without
//! paths or secrets (dashboard.rs).

use crate::transcript::typed;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// An open question is at the very end; only long tool results can stand between.
const TAIL_BYTES: u64 = 1 << 20;
const MAX_TEXT: usize = 6000;

#[derive(Default, Clone)]
struct Open {
    /// The choices of an open question.
    items: Option<Value>,
    /// Another tool that waits for an OK.
    wants: Option<String>,
    /// Its last words.
    said: String,
}

#[derive(Default)]
pub struct Questions {
    /// Per session: the transcript's length when it was read, and what stood at its end.
    reads: HashMap<String, (u64, Open)>,
    /// Per kitten line (session + text): when it was first seen, and the full message behind it.
    lines: HashMap<String, (u64, String)>,
}

/// The end of a text, from the start of a paragraph when one begins in reach.
fn end_of(s: &str) -> String {
    let s = s.trim();
    let n = s.chars().count();
    if n <= MAX_TEXT {
        return s.to_string();
    }
    let cut: String = s.chars().skip(n - MAX_TEXT).collect();
    format!("... {}", cut.find("\n\n").map_or(cut.as_str(), |i| cut[i..].trim_start()))
}

fn items(input: &Value) -> Value {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let list = input["questions"].as_array().into_iter().flatten().map(|q| {
        let options: Vec<Value> = q["options"].as_array().into_iter().flatten().map(|o| json!({ "label": text(&o["label"]), "description": text(&o["description"]) })).collect();
        json!({ "header": text(&q["header"]), "question": text(&q["question"]), "multi": q["multiSelect"].as_bool().unwrap_or(false), "options": options })
    });
    Value::Array(list.collect())
}

fn parse(tail: &str) -> Open {
    let mut pending: Vec<(String, String, Value)> = Vec::new();
    let mut said = String::new();
    for line in tail.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["isSidechain"].as_bool() == Some(true) || v["isMeta"].as_bool() == Some(true) {
            continue;
        }
        let content = &v["message"]["content"];
        match v["type"].as_str() {
            Some("assistant") => {
                for p in content.as_array().into_iter().flatten() {
                    match p["type"].as_str() {
                        Some("text") => said = p["text"].as_str().unwrap_or("").to_string(),
                        Some("tool_use") => pending.push((p["id"].as_str().unwrap_or("").into(), p["name"].as_str().unwrap_or("").into(), p["input"].clone())),
                        _ => {}
                    }
                }
            }
            Some("user") => {
                let mut wrote = content.as_str().is_some_and(|s| !typed(s).is_empty());
                for p in content.as_array().into_iter().flatten() {
                    match p["type"].as_str() {
                        Some("tool_result") => pending.retain(|(id, ..)| p["tool_use_id"] != id.as_str()),
                        Some("text") => wrote |= p["text"].as_str().is_some_and(|s| !typed(s).is_empty()),
                        _ => {}
                    }
                }
                if wrote {
                    pending.clear();
                    said.clear();
                }
            }
            _ => {}
        }
    }
    let ask = pending.iter().find(|(_, name, _)| name == "AskUserQuestion").map(|(.., input)| items(input));
    let wants = pending.last().filter(|_| ask.is_none()).map(|(_, name, input)| match input["description"].as_str() {
        Some(d) => format!("{name}: {d}"),
        None => name.clone(),
    });
    Open { items: ask, wants, said: end_of(&said) }
}

fn tail(path: &Path) -> String {
    let mut buf = Vec::new();
    if let Ok(mut f) = fs::File::open(path) {
        let len = f.metadata().map_or(0, |m| m.len());
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)));
        let _ = f.read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Whether a kitten line ("<project folder> <task>") belongs to a session in this folder.
fn in_folder(line: &str, cwd: &str) -> bool {
    let leaf = cwd.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    let line = line.to_lowercase();
    !leaf.is_empty() && line.strip_prefix(&leaf).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

impl Questions {
    fn read(&mut self, id: &str, path: Option<&PathBuf>) -> Open {
        let Some(path) = path else { return Open::default() };
        let len = fs::metadata(path).map_or(0, |m| m.len());
        if let Some((_, open)) = self.reads.get(id).filter(|(l, _)| *l == len) {
            return open.clone();
        }
        let open = parse(&tail(path));
        self.reads.insert(id.to_string(), (len, open.clone()));
        open
    }

    /// The open questions, oldest first: `[{"session", "id", "asked" (ms), "line", "text", "items"}]`.
    pub fn collect(&mut self, sessions: &[Value], transcripts: &HashMap<String, PathBuf>, kitten: &Value, now: u64) -> Value {
        let mut out = Vec::new();
        let mut asking = HashSet::new();
        for s in sessions.iter().filter(|s| s["status"] == "waiting") {
            let id = s["id"].as_str().unwrap_or("");
            let open = self.read(id, transcripts.get(id));
            asking.insert(id.to_string());
            let mut q = json!({ "session": s["name"], "id": id, "asked": s["since"] });
            match open.items {
                Some(items) => q["items"] = items,
                None => q["text"] = json!(open.wants.map_or("Waiting for you in its window.".to_string(), |w| format!("Needs your OK in its window: {w}"))),
            }
            out.push(q);
        }
        let mut seen = HashSet::new();
        for k in kitten.as_array().into_iter().flatten().filter(|k| k["mood"] == "question") {
            let (name, line) = (k["session"].as_str().unwrap_or(""), k["text"].as_str().unwrap_or(""));
            let mut here = sessions.iter().filter(|s| in_folder(name, s["cwd"].as_str().unwrap_or("")));
            // Two sessions in one folder: whose line it is cannot be told, so the line stands for itself.
            let owner = here.next().filter(|_| here.next().is_none());
            let id = owner.and_then(|s| s["id"].as_str()).unwrap_or("");
            if asking.contains(id) {
                continue;
            }
            let key = format!("{name}\n{line}");
            let first = now.saturating_sub(k["age_secs"].as_u64().unwrap_or(0) * 1000);
            let (asked, mut text) = self.lines.get(&key).cloned().unwrap_or((first, String::new()));
            // While it works the last words are about something else; the message that asked stays.
            if owner.is_some_and(|s| s["status"] != "busy") {
                text = self.read(id, transcripts.get(id)).said;
            }
            self.lines.insert(key.clone(), (asked, text.clone()));
            seen.insert(key);
            out.push(json!({ "session": owner.and_then(|s| s["name"].as_str()).unwrap_or(name), "id": id, "asked": asked,
                "line": line.strip_prefix("Question:").unwrap_or(line).trim(), "text": text }));
        }
        self.lines.retain(|k, _| seen.contains(k));
        self.reads.retain(|id, _| sessions.iter().any(|s| s["id"] == id.as_str()));
        out.sort_by_key(|q| q["asked"].as_u64().unwrap_or(0));
        Value::Array(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[Value]) -> String {
        v.iter().map(|x| x.to_string() + "\n").collect()
    }

    fn ask() -> Value {
        json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": { "questions": [
            { "header": "Scope", "question": "Which one?", "multiSelect": true, "options": [{ "label": "A", "description": "the first" }] }] } }] } })
    }

    #[test]
    fn an_open_question_shows_until_it_is_answered() {
        let said = json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "Ship it tonight?" }] } });
        let open = parse(&lines(&[said.clone(), ask()]));
        assert_eq!(open.items.unwrap(), json!([{ "header": "Scope", "question": "Which one?", "multi": true, "options": [{ "label": "A", "description": "the first" }] }]));
        let answered = json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "A" }] } });
        assert!(parse(&lines(&[ask(), answered])).items.is_none());
        // A word typed instead of an answer ends it too; what Claude Code itself adds does not.
        let note = json!({ "type": "user", "message": { "content": "<task-notification>x</task-notification>" } });
        assert_eq!(parse(&lines(&[said.clone(), note])).said, "Ship it tonight?");
        let open = parse(&lines(&[said, ask(), json!({ "type": "user", "message": { "content": "never mind" } })]));
        assert!(open.items.is_none() && open.said.is_empty());
    }

    #[test]
    fn a_tool_that_waits_for_an_ok_is_named() {
        let run = json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "t", "name": "Bash", "input": { "command": "x", "description": "Delete the old build" } }] } });
        assert_eq!(parse(&lines(&[run])).wants.as_deref(), Some("Bash: Delete the old build"));
    }

    #[test]
    fn a_kitten_question_brings_the_whole_message() {
        let file = std::env::temp_dir().join(format!("agentmon-questions-{}.jsonl", std::process::id()));
        let said = |t: &str| lines(&[json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": t }] } })]);
        fs::write(&file, said("All green.\n\nPush it now?")).unwrap();
        let paths = HashMap::from([("1".to_string(), file.clone())]);
        let session = |status: &str| [json!({ "id": "1", "name": "Site", "cwd": "F:\\code\\site", "status": status, "since": 5 })];
        let kitten = json!([{ "session": "site deploy", "text": "Question: push?", "mood": "question", "age_secs": 2 }, { "session": "site x", "text": "Building", "mood": "building" }]);
        let mut q = Questions::default();
        let first = q.collect(&session("idle"), &paths, &kitten, 10_000);
        assert_eq!(first, json!([{ "session": "Site", "id": "1", "asked": 8000, "line": "push?", "text": "All green.\n\nPush it now?" }]));
        // A background event wakes it: the question stays as it was asked.
        fs::write(&file, said("Something else entirely")).unwrap();
        assert_eq!(q.collect(&session("busy"), &paths, &kitten, 90_000), first);
        assert_eq!(q.collect(&session("busy"), &paths, &json!([]), 91_000), json!([]));
        // Two sessions in that folder: only the line itself.
        let two = [session("idle")[0].clone(), json!({ "id": "2", "cwd": "F:\\code\\site", "status": "idle" })];
        assert_eq!(q.collect(&two, &paths, &kitten, 10_000)[0]["text"], "");
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn a_line_belongs_to_its_project_folder() {
        assert!(in_folder("Big Site notes", "F:\\x\\Big Site"));
        assert!(!in_folder("site-mobile login", "F:\\x\\site"));
        assert!(end_of(&format!("{}\n\nReally?", "x".repeat(MAX_TEXT))).ends_with("... Really?"));
    }
}