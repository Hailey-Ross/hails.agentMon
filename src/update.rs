//! Self-update from the newest stable GitHub release: read its release.json (version + build), download the exe,
//! verify the SHA-256 the release publishes, then swap the files (a running exe can be renamed on Windows) and
//! restart. Same scheme as Kitten Assistant's updater.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The version (Cargo.toml); builds of one version are told apart by `build()`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const LATEST: &str = "https://api.github.com/repos/Hailey-Ross/hails.agentMon/releases/latest";
const EXE: &str = "agentMon.exe";

/// The CI run (or the newest release's build, for tools/rebuild-install.ps1) behind this exe; 0 = a dev build.
pub fn build() -> u32 {
    option_env!("AGENTMON_BUILD").and_then(|b| b.parse().ok()).unwrap_or(0)
}

/// A dev build (plain `cargo build`) never updates itself: it could be any code.
pub fn updates_itself() -> bool {
    build() != 0
}

/// "0.1.0 (build 42)", or "0.1.0 (dev build)".
pub fn label() -> String {
    match build() {
        0 => format!("{VERSION} (dev build)"),
        b => format!("{VERSION} (build {b})"),
    }
}

/// `1.2.3` -> (1, 2, 3); a leading `v` and anything after the numbers are ignored, missing parts are 0.
fn parse(v: &str) -> (u32, u32, u32) {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let end = v.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(v.len());
    let mut n = v[..end].split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0), n.next().unwrap_or(0))
}

/// Whether (`version`, `build`) is newer than (`current`, `current_build`): the version first, then the build.
pub fn newer(version: &str, build: u32, current: &str, current_build: u32) -> bool {
    (parse(version), build) > (parse(current), current_build)
}

/// Whether a release replaces the running exe: never a dev build.
pub fn takes(version: &str, build: u32, current: &str, current_build: u32) -> bool {
    current_build != 0 && newer(version, build, current, current_build)
}

struct Release {
    info: String,
    exe: String,
    sha: String,
}

/// The value of the first `"key":"value"` (or `"key": value`) after `from`, and where it ends.
fn json_value<'a>(text: &'a str, key: &str, from: usize) -> Option<(&'a str, usize)> {
    let pat = format!("\"{key}\"");
    let at = text[from..].find(&pat)? + from + pat.len();
    let colon = text[at..].find(':')? + at + 1;
    let rest = text[colon..].trim_start();
    let start = colon + (text[colon..].len() - rest.len());
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        Some((&quoted[..end], start + 1 + end + 1))
    } else {
        let end = rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len());
        Some((rest[..end].trim(), start + end))
    }
}

/// The latest release's asset links: release.json, the exe and its .sha256.
fn parse_release(json: &str) -> Option<Release> {
    let (mut info, mut exe, mut sha) = (None, None, None);
    let mut at = 0;
    while let Some((url, end)) = json_value(json, "browser_download_url", at) {
        if url.ends_with("/release.json") {
            info = Some(url.to_string());
        } else if url.ends_with(&format!("/{EXE}")) {
            exe = Some(url.to_string());
        } else if url.ends_with(&format!("/{EXE}.sha256")) {
            sha = Some(url.to_string());
        }
        at = end;
    }
    Some(Release { info: info?, exe: exe?, sha: sha? })
}

/// (version, build) from a release.json.
fn parse_info(json: &str) -> Option<(String, u32)> {
    let version = json_value(json, "version", 0)?.0.to_string();
    let build = json_value(json, "build", 0)?.0.parse().ok()?;
    Some((version, build))
}

/// Windows' own curl.exe, run without a console window.
fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let out = Command::new(root.join(r"System32\curl.exe"))
        .args(["-fsSL", "--max-time", "120", "-A", "agentmon-updater"])
        .args(args)
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("curl {}: {}", args.last().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

fn sha256_hex(bytes: &[u8]) -> Result<String, String> {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let mut out = [0u8; 32];
    // SAFETY: valid input and output buffers for the call's duration; the pseudo-handle needs no open / close.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, bytes.as_ptr(), bytes.len() as u32, out.as_mut_ptr(), 32) };
    if status != 0 {
        return Err(format!("SHA-256 failed: 0x{status:08x}"));
    }
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}

fn exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

fn staged(exe: &Path) -> PathBuf {
    exe.with_extension("exe.new")
}

/// Leftovers of an earlier update (the old exe, old gate tools no longer running).
pub fn clean_up() {
    if let Ok(exe) = exe_path() {
        let _ = std::fs::remove_file(exe.with_extension("exe.old"));
        if let Some(rd) = exe.parent().and_then(|d| std::fs::read_dir(d).ok()) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_lowercase();
                if (n.starts_with("agentmon-run.") || n.starts_with("agentmon-mcp.")) && n.ends_with(".old") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}

/// The agentmon-run.exe built with this widget (empty in a plain dev build; CI and tools/rebuild-install.ps1 build
/// it first and embed it, see build.rs).
const GATE_TOOL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agentmon-run.exe"));
/// The agents' mailbox bridge (agentmon-mcp.exe), embedded the same way.
const MAIL_TOOL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agentmon-mcp.exe"));

/// Put the embedded agentmon-run.exe next to the widget when the one there differs or is missing, so a widget
/// update brings the gate tool along. A running agentmon-run (an agent waiting in the queue) is renamed aside; it
/// keeps running and is deleted on a later start. Some(note) when it installed one.
pub fn install_gate_tool() -> Result<Option<String>, String> {
    if GATE_TOOL.is_empty() {
        return Ok(None);
    }
    let exe = exe_path()?;
    let dir = exe.parent().ok_or("no install folder")?;
    let mut done = Vec::new();
    for (name, bytes) in [("agentmon-run", GATE_TOOL), ("agentmon-mcp", MAIL_TOOL)] {
        if !bytes.is_empty() && install_into(dir, name, bytes)? {
            done.push(format!("{name}.exe"));
        }
    }
    Ok((!done.is_empty()).then(|| format!("installed {} from agentMon {}", done.join(" and "), label())))
}

fn install_into(dir: &Path, name: &str, tool: &[u8]) -> Result<bool, String> {
    let run = dir.join(format!("{name}.exe"));
    if std::fs::read(&run).is_ok_and(|b| b == tool) {
        return Ok(false);
    }
    let new = dir.join(format!("{name}.exe.new"));
    std::fs::write(&new, tool).map_err(|e| format!("could not write {name}.exe: {e}"))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let old = dir.join(format!("{name}.{stamp}.old"));
    let had = run.exists();
    if had {
        std::fs::rename(&run, &old).map_err(|e| format!("could not move the old {name}.exe aside: {e}"))?;
    }
    if let Err(e) = std::fs::rename(&new, &run) {
        if had {
            let _ = std::fs::rename(&old, &run);
        }
        return Err(format!("could not put {name}.exe in place: {e}"));
    }
    let _ = std::fs::remove_file(&old);
    Ok(true)
}

/// Download and verify a newer stable release next to the exe; `Some("0.2.0 build 42")` once it is staged.
pub fn check_and_stage() -> Result<Option<String>, String> {
    let json = String::from_utf8_lossy(&curl(&["-H", "Accept: application/vnd.github+json", LATEST])?).into_owned();
    let release = parse_release(&json).ok_or("the latest release lacks release.json, agentMon.exe or its .sha256")?;
    let info = String::from_utf8_lossy(&curl(&[&release.info])?).into_owned();
    let (version, build_no) = parse_info(&info).ok_or("release.json has no version / build")?;
    if !takes(&version, build_no, VERSION, build()) {
        return Ok(None);
    }
    let want = String::from_utf8_lossy(&curl(&[&release.sha])?).split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    let bytes = curl(&[&release.exe])?;
    let got = sha256_hex(&bytes)?;
    if want.len() != 64 || got != want {
        return Err(format!("{version} build {build_no} failed its SHA-256 check (got {got}, release says {want})"));
    }
    let exe = exe_path()?;
    std::fs::write(staged(&exe), &bytes).map_err(|e| format!("could not save the update: {e}"))?;
    Ok(Some(format!("{version} build {build_no}")))
}

/// Put the staged exe in place of the running one (kept as .old until the next start).
pub fn swap_in() -> Result<PathBuf, String> {
    let exe = exe_path()?;
    let old = exe.with_extension("exe.old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("could not move the running exe aside: {e}"))?;
    if let Err(e) = std::fs::rename(staged(&exe), &exe) {
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("could not put the update in place: {e}"));
    }
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_first_then_build() {
        assert!(newer("0.1.1", 43, "0.1.1", 42));
        assert!(!newer("0.1.1", 42, "0.1.1", 42));
        assert!(newer("0.2.0", 1, "0.1.9", 99));
        assert!(!newer("0.1.0", 500, "0.1.1", 1));
        assert!(newer("v1.0.0", 1, "0.9.9", 900));
    }

    #[test]
    fn a_dev_build_never_takes_a_release() {
        assert!(!takes("9.0.0", 1, "0.1.0", 0));
        assert!(takes("0.1.0", 42, "0.1.0", 41));
    }

    #[test]
    fn the_release_gives_its_three_downloads() {
        let json = r#"{"assets":[{"browser_download_url":"https://x/v0.1.0/release.json"},{"browser_download_url":"https://x/v0.1.0/agentMon.exe"},{"browser_download_url":"https://x/v0.1.0/agentMon.exe.sha256"}]}"#;
        let r = parse_release(json).unwrap();
        assert_eq!((r.info.as_str(), r.exe.as_str(), r.sha.as_str()), ("https://x/v0.1.0/release.json", "https://x/v0.1.0/agentMon.exe", "https://x/v0.1.0/agentMon.exe.sha256"));
        assert!(parse_release(r#"{"assets":[]}"#).is_none());
        let info = "{\r\n    \"version\":  \"0.1.0\",\r\n    \"build\":  42,\r\n    \"sha256\":  \"ab\"\r\n}";
        assert_eq!(parse_info(info), Some(("0.1.0".to_string(), 42)));
    }

    #[test]
    fn the_gate_tool_is_installed_and_replaced_only_when_it_differs() {
        let dir = std::env::temp_dir().join(format!("agentmon-gate-tool-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = dir.join("agentmon-run.exe");
        assert!(install_into(&dir, "agentmon-run", b"one").unwrap());
        assert_eq!(std::fs::read(&run).unwrap(), b"one");
        assert!(!install_into(&dir, "agentmon-run", b"one").unwrap());
        // A running agentmon-run cannot be overwritten, only renamed: hold it open the way Windows does.
        let held = std::fs::File::open(&run).unwrap();
        assert!(install_into(&dir, "agentmon-run", b"two").unwrap());
        drop(held);
        assert_eq!(std::fs::read(&run).unwrap(), b"two");
        let left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(!left.iter().any(|n| n.ends_with(".new")), "{left:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sha256_matches_a_known_digest() {
        assert_eq!(sha256_hex(b"abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
