//! The newest pictures from Codex's work, for the Queue page: the Blender folder's renders and what Codex drew in its
//! chats. On this PC only: the list goes to the page alone and is no part of what the website gets.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const SHOWN: usize = 24;
/// One folder full of test renders must not push the others out.
const PER_FOLDER: usize = 4;
/// A folder with more numbered pictures than this holds the frames of an animation.
const FRAMES: usize = 12;
const DEPTH: usize = 6;
const MAX_BYTES: u64 = 40 << 20;

/// The pictures of the last list by id. Only these can be opened, so the page never names a path.
static LISTED: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);

struct Picture {
    path: PathBuf,
    at: u64,
}

fn mime(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    })
}

fn numbered(path: &Path) -> bool {
    path.file_stem().is_some_and(|s| s.to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
}

/// Links are not followed.
fn walk(folder: &Path, depth: usize, out: &mut Vec<Picture>) {
    let mut here = Vec::new();
    for f in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(kind) = f.file_type() else { continue };
        let path = f.path();
        if kind.is_dir() {
            if depth > 0 {
                walk(&path, depth - 1, out);
            }
        } else if kind.is_file() && mime(&path).is_some() {
            let Ok(m) = f.metadata() else { continue };
            let at = m.modified().ok().and_then(|t: SystemTime| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
            if m.len() > 0 && m.len() <= MAX_BYTES {
                here.push(Picture { path, at });
            }
        }
    }
    if here.iter().filter(|p| numbered(&p.path)).count() > FRAMES {
        here.retain(|p| !numbered(&p.path));
    }
    here.sort_by_key(|p| std::cmp::Reverse(p.at));
    here.truncate(PER_FOLDER);
    out.append(&mut here);
}

fn newest(roots: &[PathBuf]) -> Vec<Picture> {
    let mut out = Vec::new();
    for r in roots {
        walk(r, DEPTH, &mut out);
    }
    out.sort_by_key(|p| std::cmp::Reverse(p.at));
    out.truncate(SHOWN);
    out
}

fn id(p: &Picture) -> String {
    let mut h = std::hash::DefaultHasher::new();
    (&p.path, p.at).hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Lists the newest pictures and lets `open` hand them out.
pub fn recent(dir: &Path) -> Value {
    let budget: Value = std::fs::read(dir.join("codex-budget.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let blender = budget["blender"].as_str().filter(|b| !b.trim().is_empty()).map(PathBuf::from);
    let drawn = std::env::var_os("USERPROFILE").map(|h| Path::new(&h).join(".codex").join("generated_images"));
    list(blender, drawn)
}

fn list(blender: Option<PathBuf>, drawn: Option<PathBuf>) -> Value {
    let roots: Vec<PathBuf> = blender.iter().chain(&drawn).cloned().collect();
    let mut open = HashMap::new();
    let shown: Vec<Value> = newest(&roots)
        .into_iter()
        .map(|p| {
            let id = id(&p);
            // A drawn picture is named by numbers only, which say nothing.
            let inside = blender.as_ref().and_then(|b| p.path.strip_prefix(b).ok());
            let folder = inside.and_then(Path::parent).map_or("Drawn by Codex".into(), |f| f.display().to_string().replace('\\', " / "));
            let name = inside.and_then(Path::file_name).map_or(String::new(), |n| n.to_string_lossy().into_owned());
            let v = json!({ "id": id, "folder": folder, "name": name, "at": p.at });
            open.insert(id, p.path);
            v
        })
        .collect();
    *LISTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(open);
    json!(shown)
}

/// The picture with this id and its type, if the last list had it.
pub fn open(id: &str) -> Option<(Vec<u8>, &'static str)> {
    let path = LISTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(id)?.clone();
    Some((std::fs::read(&path).ok()?, mime(&path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_pictures_are_listed_and_only_those_open() {
        let root = std::env::temp_dir().join(format!("agentmon-pictures-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (blender, drawn) = (root.join("blender"), root.join("drawn"));
        let put = |path: PathBuf, at: u64| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "x").unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(at)).unwrap();
        };
        for n in 0..20 {
            put(blender.join(format!(r"bee\frames\{n:04}.png")), 900 + n);
        }
        for n in 0..6 {
            put(blender.join(format!(r"car\step\view{n}.PNG")), 100 + n);
        }
        put(blender.join(r"car\scene.blend"), 999);
        put(drawn.join(r"chat\exec-1.webp"), 500);
        let l = list(Some(blender.clone()), Some(drawn.clone()));
        let l = l.as_array().unwrap();
        let seen: Vec<(&str, &str)> = l.iter().map(|p| (p["folder"].as_str().unwrap(), p["name"].as_str().unwrap())).collect();
        assert_eq!(seen, [("Drawn by Codex", ""), ("car / step", "view5.PNG"), ("car / step", "view4.PNG"), ("car / step", "view3.PNG"), ("car / step", "view2.PNG")]);
        let id = l[0]["id"].as_str().unwrap();
        assert_eq!(open(id), Some((b"x".to_vec(), "image/webp")));
        assert_eq!(open(r"..\scene.blend"), None);
        list(Some(blender), None);
        assert_eq!(open(id), None, "no longer listed");
        let _ = std::fs::remove_dir_all(&root);
    }
}
