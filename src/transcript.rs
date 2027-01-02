//! "Read a session": the end of a session's transcript as plain turns (what you said, what Claude said, which
//! tools it used). On this PC only; nothing here is ever pushed anywhere.

use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

/// How much of the transcript's end is read; long sessions keep only their latest turns.
const TAIL_BYTES: u64 = 3 << 20;
const MAX_ITEMS: usize = 300;
const MAX_TEXT: usize = 6000;

fn find(id: &str) -> Option<PathBuf> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return None;
    }
    let root = PathBuf::from(std::env::var_os("USERPROFILE")?).join(".claude").join("projects");
    fs::read_dir(root).ok()?.flatten().map(|d| d.path().join(format!("{id}.jsonl"))).find(|f| f.exists())
}

fn clip(s: &str) -> String {
    let s = s.trim();
    if s.len() <= MAX_TEXT {
        return s.to_string();
    }
    let mut end = MAX_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} ...", &s[..end])
}

/// What the user typed, without the blocks Claude Code puts before it (`<system-reminder>` and the like: every such tag
/// has a dash). Text that starts with other markup stays.
pub fn typed(s: &str) -> &str {
    let mut s = s.trim();
    while let Some(rest) = s.strip_prefix('<').filter(|r| r.starts_with(|c: char| c.is_ascii_alphabetic())) {
        let tag = &rest[..rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '-').unwrap_or(rest.len())];
        if !tag.contains('-') {
            break;
        }
        let Some(open) = rest.find('>') else { return "" };
        let close = format!("</{tag}>");
        s = match rest.find(&close) {
            _ if rest[..open].ends_with('/') => rest[open + 1..].trim_start(),
            Some(i) => rest[i + close.len()..].trim_start(),
            None => return "",
        };
    }
    s
}

/// One transcript line as zero or more turns: `{"t", "who": "you"|"claude"|"tool", "text"}`.
fn turns(v: &Value, out: &mut Vec<Value>) {
    let t = &v["timestamp"];
    if v["isSidechain"].as_bool() == Some(true) {
        return;
    }
    match (v["type"].as_str(), &v["message"]["content"]) {
        (Some("user"), Value::String(s)) if !typed(s).is_empty() => out.push(json!({ "t": t, "who": "you", "text": clip(typed(s)) })),
        (Some("user"), Value::Array(parts)) => {
            for p in parts {
                if p["type"] == "text" {
                    if let Some(s) = p["text"].as_str().map(typed).filter(|s| !s.is_empty()) {
                        out.push(json!({ "t": t, "who": "you", "text": clip(s) }));
                    }
                }
            }
        }
        (Some("assistant"), Value::Array(parts)) => {
            for p in parts {
                match p["type"].as_str() {
                    Some("text") => out.push(json!({ "t": t, "who": "claude", "text": clip(p["text"].as_str().unwrap_or("")) })),
                    Some("tool_use") => {
                        let input = &p["input"];
                        let what = ["description", "command", "file_path", "pattern", "url", "prompt"]
                            .iter()
                            .find_map(|k| input[*k].as_str())
                            .unwrap_or("");
                        let what: String = what.chars().take(160).collect();
                        out.push(json!({ "t": t, "who": "tool", "text": format!("{} {}", p["name"].as_str().unwrap_or("tool"), what).trim_end() }));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

pub fn read(id: &str) -> String {
    let Some(path) = find(id) else { return json!({ "id": id, "error": "transcript not found" }).to_string() };
    let mut buf = Vec::new();
    let mut tail = false;
    if let Ok(mut f) = fs::File::open(&path) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        tail = len > TAIL_BYTES;
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)));
        let _ = f.read_to_end(&mut buf);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut items = Vec::new();
    // The first line may start mid-way when the tail was cut; it fails to parse and is skipped.
    for line in text.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            turns(&v, &mut items);
        }
    }
    let skip = items.len().saturating_sub(MAX_ITEMS);
    json!({ "id": id, "cut": tail || skip > 0, "items": &items[skip..] }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_typed_is_shown() {
        assert_eq!(typed("<system-reminder>\nx\n</system-reminder>\ngo on"), "go on");
        assert_eq!(typed("<some-note/>\n<task-notification a=\"1\">x</task-notification>"), "");
        assert_eq!(typed("<div>why is this red?</div>"), "<div>why is this red?</div>");
        assert_eq!(typed("< 5 items"), "< 5 items");
    }

    #[test]
    fn turns_keep_words_and_tool_names_only() {
        let mut out = Vec::new();
        turns(&json!({ "type": "user", "timestamp": "x", "message": { "content": "hello" } }), &mut out);
        turns(&json!({ "type": "user", "message": { "content": "<system-reminder>no</system-reminder>" } }), &mut out);
        turns(&json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "content": "secret output" }] } }), &mut out);
        turns(&json!({ "type": "assistant", "message": { "content": [
            { "type": "thinking", "thinking": "hidden" },
            { "type": "text", "text": "done" },
            { "type": "tool_use", "name": "Bash", "input": { "command": "cargo test", "description": "Run tests" } },
        ] } }), &mut out);
        turns(&json!({ "type": "assistant", "isSidechain": true, "message": { "content": [{ "type": "text", "text": "sub" }] } }), &mut out);
        let got: Vec<(String, String)> = out.iter().map(|v| (v["who"].as_str().unwrap().into(), v["text"].as_str().unwrap().into())).collect();
        assert_eq!(got, vec![("you".into(), "hello".into()), ("claude".into(), "done".into()), ("tool".into(), "Bash Run tests".into())]);
    }

    #[test]
    fn odd_ids_are_refused() {
        assert!(find("..\\x").is_none());
        assert!(find("").is_none());
    }
}
