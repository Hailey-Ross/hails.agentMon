//! Queue moves from the website: the one thing it can ask of this PC. They arrive only in the reply to a push the
//! server accepted (see dashboard.rs); each is acted on once and answered in the next push.

use crate::gate;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

const MAX_MOVES: usize = 10;
const LIFE_MS: u64 = 2 * 60_000;
/// The server refuses a push whose clock is further off than this, so a move from later than that is not real.
const SKEW_MS: u64 = 5 * 60_000;
/// Longer than any move is accepted (LIFE_MS + SKEW_MS), so a forgotten id can never count again.
const REMEMBER_MS: u64 = 60 * 60_000;
const MAX_ID: usize = 64;
const MAX_NOTE: usize = 120;

pub struct Moves {
    file: PathBuf,
    /// Move id and when it was handled.
    handled: Vec<(String, u64)>,
    /// Answers no accepted push has carried yet.
    done: Vec<Value>,
}

impl Moves {
    pub fn load(file: PathBuf) -> Self {
        let v: Value = fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let handled = v["handled"].as_array().into_iter().flatten().filter_map(|h| Some((h[0].as_str()?.to_string(), h[1].as_u64()?))).collect();
        Moves { file, handled, done: v["done"].as_array().cloned().unwrap_or_default() }
    }

    fn save(&self) {
        gate::save_whole(&self.file, json!({ "handled": self.handled, "done": self.done }).to_string());
    }

    pub fn done(&self) -> &[Value] {
        &self.done
    }

    /// An accepted push carried every answer in `done`.
    pub fn answers_sent(&mut self) {
        if !self.done.is_empty() {
            self.done.clear();
            self.save();
        }
    }

    /// Handles the moves in a reply; `act` moves a ticket ahead of another (None = the end). Returns whether any was new.
    pub fn handle(&mut self, reply: &[u8], now: u64, mut act: impl FnMut(&str, Option<&str>) -> Result<String, String>) -> bool {
        let v: Value = serde_json::from_slice(reply).unwrap_or(Value::Null);
        self.handled.retain(|(_, at)| now.saturating_sub(*at) < REMEMBER_MS);
        let mut any = false;
        for m in v["moves"].as_array().into_iter().flatten().take(MAX_MOVES) {
            let (Some(id), Some(at)) = (m["id"].as_str(), m["at"].as_u64()) else { continue };
            let timely = now.saturating_sub(at) <= LIFE_MS && at.saturating_sub(now) <= SKEW_MS;
            if id.is_empty() || id.len() > MAX_ID || !timely || self.handled.iter().any(|(h, _)| h == id) {
                continue;
            }
            // Saved before it is done: a widget that ends halfway must not do it again.
            self.handled.push((id.to_string(), now));
            self.save();
            let r = match (m["ticket"].as_str(), m.get("before")) {
                (Some(t), Some(Value::Null)) => act(t, None),
                (Some(t), Some(Value::String(b))) => act(t, Some(b.as_str())),
                // A damaged `before` must not read as "the end".
                _ => Err("not a valid move".into()),
            };
            let ok = r.is_ok();
            let note: String = r.unwrap_or_else(|e| e).chars().take(MAX_NOTE).collect();
            self.done.push(json!({ "id": id, "ok": ok, "note": note }));
            self.save();
            any = true;
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(name: &str) -> Self {
            let f = std::env::temp_dir().join(format!("agentmon-moves-{name}-{}.json", std::process::id()));
            let _ = fs::remove_file(&f);
            Tmp(f)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn mv(id: &str, at: u64) -> Value {
        json!({ "id": id, "ticket": format!("{id}.json"), "before": null, "at": at })
    }

    /// Handles `list` and returns the tickets that were moved.
    fn run(m: &mut Moves, list: Value, now: u64) -> Vec<String> {
        let mut acted = Vec::new();
        m.handle(json!({ "moves": list }).to_string().as_bytes(), now, |t, b| {
            acted.push(format!("{t}>{}", b.unwrap_or("end")));
            Ok("Moved".into())
        });
        acted
    }

    #[test]
    fn stale_and_repeated_moves_are_ignored_also_after_a_restart() {
        let f = Tmp::new("once");
        let mut m = Moves::load(f.0.clone());
        let list = json!([mv("old", NOW - LIFE_MS - 1), mv("future", NOW + SKEW_MS + 1), mv("huge", u64::MAX), mv("a", NOW - LIFE_MS), mv("a", NOW), mv("", NOW), { "id": "timeless", "ticket": "x.json", "before": null }]);
        assert_eq!(run(&mut m, list, NOW), ["a.json>end"]);
        assert_eq!(m.done().len(), 1, "an ignored move gets no answer");
        assert!(run(&mut m, json!([mv("a", NOW)]), NOW + 1000).is_empty());
        let mut again = Moves::load(f.0.clone());
        assert!(run(&mut again, json!([mv("a", NOW + 10 * 60_000)]), NOW + 10 * 60_000).is_empty());
        assert_eq!(again.done().len(), 1, "the answer outlives the restart too");
    }

    #[test]
    fn at_most_ten_moves_count_per_reply() {
        let f = Tmp::new("ten");
        let mut m = Moves::load(f.0.clone());
        let list: Vec<Value> = (0..12).map(|i| mv(&format!("m{i}"), NOW)).collect();
        assert_eq!(run(&mut m, json!(list), NOW).len(), 10);
        assert_eq!(m.done().len(), 10);
    }

    #[test]
    fn answers_stay_until_a_push_carried_them() {
        let f = Tmp::new("answers");
        let mut m = Moves::load(f.0.clone());
        let before = |id: &str, b: Value| json!({ "id": id, "ticket": "t.json", "before": b, "at": NOW });
        let reply = json!({ "moves": [before("good", json!("b.json")), before("gone", json!("c.json")), before("bad", json!(7)), { "id": "none", "ticket": "t.json", "at": NOW }] });
        let mut acted = 0;
        assert!(m.handle(reply.to_string().as_bytes(), NOW, |_, b| {
            acted += 1;
            if b == Some("b.json") { Ok("Moved".into()) } else { Err("x".repeat(500)) }
        }));
        assert_eq!(acted, 2, "a damaged or missing `before` moves nothing");
        let oks: Vec<bool> = m.done().iter().map(|d| d["ok"].as_bool().unwrap()).collect();
        assert_eq!(oks, [true, false, false, false]);
        assert_eq!(m.done()[0], json!({ "id": "good", "ok": true, "note": "Moved" }));
        assert_eq!(m.done()[1]["note"].as_str().unwrap().len(), MAX_NOTE);
        // No push got through: still there after the next reply without news.
        for junk in ["", "{}", "[1]", "{\"moves\":7}", "{\"moves\":[null,3]}"] {
            assert!(!m.handle(junk.as_bytes(), NOW, |_, _| panic!("nothing to do")));
        }
        assert_eq!(m.done().len(), 4);
        m.answers_sent();
        assert!(m.done().is_empty() && Moves::load(f.0.clone()).done().is_empty());
        assert!(run(&mut m, json!([before("good", Value::Null)]), NOW).is_empty(), "answered, and still handled only once");
    }
}
