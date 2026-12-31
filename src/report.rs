//! Crash reports and usage counts for submit.hails.app (protocol v2), only with the user's consent: a crash is
//! shown and asked about first (or sent because the user chose "always send"), usage counts are off until the user
//! turns them on. Each install signs with its own ECDSA P-256 key, made at the first opt-in and kept DPAPI-encrypted
//! in %LOCALAPPDATA%\agentMon; nothing secret is built into the exe. A dev build (build 0) never sends.
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{json, Value};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    BCryptDestroyKey, BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptHash, BCryptImportKeyPair, BCryptSignHash,
    CryptProtectData, CryptUnprotectData, BCRYPT_ECCPRIVATE_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE, BCRYPT_KEY_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

use crate::{crash, gate};

const SERVER: &str = "https://submit.hails.app";
const APP: &str = "agentmon";
const LOG_MAX: usize = 256 * 1024;
const USAGE_EVERY: u64 = 7 * 86_400;

/// The counters the server accepts from agentMon (protocol v2, section 11). `*_minutes` are logged in seconds.
pub const COUNTERS: [&str; 16] = [
    "gate.batches", "gate.checkins", "gate.game_minutes", "gate.holds", "gate.jobs", "gate.jobs.after_game", "gate.jobs.canceled",
    "gate.jobs.exclusive", "gate.jobs.failed", "gate.shared_minutes", "gate.wait_minutes", "widget.page.agents", "widget.page.hive",
    "widget.page.queue", "widget.starts", "widget.updates",
];

// ---------- settings ----------

pub fn settings() -> Value {
    fs::read(gate::reports_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}))
}

fn save_settings(s: &Value) {
    gate::save_whole(&gate::reports_file(), s.to_string());
}

pub fn always_send() -> bool {
    settings()["alwaysCrash"].as_bool().unwrap_or(false)
}

pub fn set_always_send(on: bool) {
    let mut s = settings();
    s["alwaysCrash"] = json!(on);
    save_settings(&s);
}

/// Usage counting starts (and its first week begins) when the user turns it on; off stops it and drops the counts.
pub fn set_usage(on: bool) {
    let mut s = settings();
    s["usage"] = json!(on);
    s["usageFrom"] = json!(now());
    save_settings(&s);
    let _ = fs::remove_file(gate::usage_file());
    let _ = fs::remove_file(gate::usage_file().with_extension("sending"));
}

/// Whether this exe may send at all: numbered release builds only, never a dev or test build.
pub fn can_send() -> bool {
    crate::update::build() != 0
}

fn now() -> u64 {
    gate::now_ms() / 1000
}

// ---------- the crash prompt ----------

/// The oldest crash waiting for an answer, for the page: { id, summary, log } as they would be sent.
pub fn next_crash() -> Option<Value> {
    let path = crash::pending().into_iter().next()?;
    let v: Value = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    let id = path.file_name()?.to_string_lossy().into_owned();
    Some(json!({ "id": id, "summary": summary_of(v["summary"].as_str().unwrap_or("panic")), "log": log_of(v["log"].as_str().unwrap_or("")) }))
}

fn crash_path(id: &str) -> Option<PathBuf> {
    (!id.is_empty() && !id.contains(['/', '\\']) && !id.contains("..") && id.ends_with(".json")).then(|| crash::dir().join(id))
}

pub fn drop_crash(id: &str) {
    if let Some(p) = crash_path(id) {
        let _ = fs::remove_file(p);
    }
}

/// Sends one crash file and removes it once the server took it. Returns the receipt.
pub fn send_crash(id: &str) -> Result<String, String> {
    if !can_send() {
        return Err("a dev build never sends reports".into());
    }
    let path = crash_path(id).ok_or("no such crash")?;
    let v: Value = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or("the crash file is unreadable")?;
    let body = crash_body(&os(), &summary_of(v["summary"].as_str().unwrap_or("panic")), &log_of(v["log"].as_str().unwrap_or("")));
    let receipt = submit("crash", &body)?;
    let _ = fs::remove_file(path);
    Ok(receipt)
}

/// At start, with "always send" on: send every waiting crash (at most 10 a day reach the server anyway).
pub fn send_waiting() {
    if !always_send() || !can_send() {
        return;
    }
    for p in crash::pending() {
        let id = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match send_crash(&id) {
            Ok(r) => gate::log(&format!("crash report sent ({r})")),
            Err(e) => {
                gate::log(&format!("crash report not sent: {e}"));
                return;
            }
        }
    }
}

// ---------- usage ----------

/// Once a week while usage is on: the counts since the last send, then a fresh week.
pub fn send_usage_if_due() {
    let s = settings();
    if !s["usage"].as_bool().unwrap_or(false) || !can_send() {
        return;
    }
    let from = s["usageFrom"].as_u64().unwrap_or_else(now);
    let to = now();
    if to < from + USAGE_EVERY {
        return;
    }
    let sending = gate::usage_file().with_extension("sending");
    if !sending.exists() && fs::rename(gate::usage_file(), &sending).is_err() {
        let mut s = s;
        s["usageFrom"] = json!(to);
        save_settings(&s);
        return;
    }
    let counts = tally(&fs::read_to_string(&sending).unwrap_or_default());
    let done = counts.is_empty() || {
        let body = usage_body(&os(), from, to.min(from + 31 * 86_400 - 1), &counts);
        match submit("usage", &body) {
            Ok(r) => {
                gate::log(&format!("usage counts sent ({r})"));
                true
            }
            Err(e) => {
                gate::log(&format!("usage counts not sent: {e}"));
                false
            }
        }
    };
    if done {
        let _ = fs::remove_file(&sending);
        let mut s = settings();
        s["usageFrom"] = json!(to);
        save_settings(&s);
    }
}

/// usage.log lines ("name n") summed into the server's counters, in name order.
fn tally(log: &str) -> Vec<(String, u64)> {
    let mut sums: std::collections::BTreeMap<&str, u64> = Default::default();
    for line in log.lines() {
        let mut it = line.split_whitespace();
        if let (Some(name), Some(n)) = (it.next(), it.next().and_then(|n| n.parse::<u64>().ok())) {
            if let Some(&known) = COUNTERS.iter().find(|c| **c == name) {
                *sums.entry(known).or_default() += n;
            }
        }
    }
    sums.into_iter()
        .map(|(k, v)| (k.to_string(), if k.ends_with("_minutes") { v / 60 } else { v }.min(10_000_000)))
        .collect()
}

// ---------- the package (byte-exact, no escapes) ----------

fn crash_body(os: &str, summary: &str, log: &str) -> String {
    format!(r#"{{"os":"{os}","summary":"{summary}","log":"{}"}}"#, base64(log.as_bytes()))
}

fn usage_body(os: &str, from: u64, to: u64, counts: &[(String, u64)]) -> String {
    let pairs: Vec<String> = counts.iter().map(|(k, v)| format!(r#"["{k}",{v}]"#)).collect();
    format!(r#"{{"os":"{os}","from":{from},"to":{to},"counts":[{}]}}"#, pairs.join(","))
}

fn package(kind: &str, version: &str, key: &str, nonce: &str, created: u64, body: &str) -> String {
    format!(r#"{{"v":2,"kind":"{kind}","app":"{APP}","version":"{version}","key":"{key}","nonce":"{nonce}","created":{created},"body":{body}}}"#)
}

/// The version as the server takes it: "0.1.7 (build 36)".
fn version() -> String {
    crash::version().chars().filter(|c| c.is_ascii_alphanumeric() || " .,()+-".contains(*c)).take(80).collect()
}

/// One line of printable ASCII without `"` or `\`, at most 200 characters.
fn summary_of(s: &str) -> String {
    let s = scrub(s);
    let t: String = s.chars().map(|c| match c { '\\' => '/', '"' => '\'', '\n' | '\r' | '\t' => ' ', c => c }).filter(|c| (' '..='~').contains(c)).collect();
    let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    if t.is_empty() { "panic".into() } else { t }
}

/// The log as sent: secrets out, `\n` line endings, printable text only, at most 256 KB.
fn log_of(s: &str) -> String {
    let s = scrub(s).replace("\r\n", "\n").replace('\t', "    ");
    let mut out: String = s.chars().filter(|c| *c == '\n' || !c.is_control()).collect();
    if out.len() > LOG_MAX {
        let mut cut = LOG_MAX;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

/// Takes out credentials and secrets only (tokens, keys, bearer values, private-key blocks); paths, names and
/// stack traces stay so the log can be used to fix the bug.
pub fn scrub(s: &str) -> String {
    let mut s = s.to_string();
    while let Some(a) = s.find("-----BEGIN") {
        let Some(b) = s[a..].find("PRIVATE KEY-----") else { break };
        let end = s[a + b..].find("-----END").and_then(|e| s[a + b + e..].find("KEY-----").map(|k| a + b + e + k + 8)).unwrap_or(s.len());
        s.replace_range(a..end, "[private key removed]");
    }
    let token = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    for (prefix, min) in [("github_pat_", 20), ("ghp_", 20), ("gho_", 20), ("ghu_", 20), ("ghs_", 20), ("ghr_", 20), ("pt_", 16), ("sk-", 20), ("AKIA", 16)] {
        let mut from = 0;
        while let Some(i) = s[from..].find(prefix).map(|i| from + i) {
            let start_ok = s[..i].chars().next_back().is_none_or(|c| !token(c));
            let len = s[i + prefix.len()..].chars().take_while(|c| token(*c)).count();
            if start_ok && len >= min {
                s.replace_range(i..i + prefix.len() + len, "[secret removed]");
            }
            from = i + prefix.len();
        }
    }
    let mut out = String::with_capacity(s.len());
    for line in s.split_inclusive('\n') {
        let lower = line.to_ascii_lowercase();
        let cut = ["authorization:", "authorization=", "bearer ", "x-api-key:", "api_key=", "apikey=", "password=", "token="]
            .iter()
            .filter_map(|k| lower.find(k).map(|i| i + k.len()))
            .min();
        match cut {
            Some(i) => {
                out.push_str(&line[..i]);
                out.push_str("[secret removed]");
                if line.ends_with('\n') {
                    out.push('\n');
                }
            }
            None => out.push_str(line),
        }
    }
    out
}

pub fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// "windows-11" from build 22000 on, else "windows-10".
fn os() -> String {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (key, val) = (wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"), wide("CurrentBuildNumber"));
    let mut data = [0u16; 16];
    let mut len = 32u32;
    // SAFETY: a 32-byte buffer with its size; a longer value fails and counts as Windows 10.
    let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut len) } == 0;
    let build: u32 = if ok { String::from_utf16_lossy(&data[..(len as usize / 2).saturating_sub(1)]).trim().parse().unwrap_or(0) } else { 0 };
    if build >= 22000 { "windows-11" } else { "windows-10" }.into()
}

// ---------- the install's key ----------

pub struct Key(BCRYPT_KEY_HANDLE);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: a key handle this module created and owns.
        unsafe { BCryptDestroyKey(self.0) };
    }
}

fn check(status: i32, what: &str) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("{what} failed: 0x{status:08x}")) }
}

fn key_file() -> PathBuf {
    gate::dir().join("report-key.bin")
}

/// The install's key, made (and saved DPAPI-encrypted) the first time it is needed.
fn key() -> Result<(Key, [u8; 65]), String> {
    key_at(&key_file())
}

/// A key kept DPAPI-encrypted in `file`, made the first time. Returns it with its public point (0x04 || X || Y).
pub fn key_at(file: &std::path::Path) -> Result<(Key, [u8; 65]), String> {
    if let Ok(sealed) = fs::read(file) {
        let blob = dpapi(&sealed, false)?;
        return import(&blob);
    }
    let mut h: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
    // SAFETY: the P-256 pseudo-handle and an out pointer for the new key.
    check(unsafe { BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut h, 256, 0) }, "making the key")?;
    let k = Key(h);
    // SAFETY: a generated, not yet finalized key.
    check(unsafe { BCryptFinalizeKeyPair(k.0, 0) }, "making the key")?;
    let mut blob = vec![0u8; 8 + 32 * 3];
    let mut n = 0u32;
    // SAFETY: a buffer of the ECC private blob's size for P-256 (header + X + Y + d).
    check(unsafe { BCryptExportKey(k.0, std::ptr::null_mut(), BCRYPT_ECCPRIVATE_BLOB, blob.as_mut_ptr(), blob.len() as u32, &mut n, 0) }, "saving the key")?;
    blob.truncate(n as usize);
    fs::write(file, dpapi(&blob, true)?).map_err(|e| format!("saving the key: {e}"))?;
    let point = point_of(&blob)?;
    blob.fill(0);
    Ok((k, point))
}

fn import(blob: &[u8]) -> Result<(Key, [u8; 65]), String> {
    let mut h: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
    // SAFETY: an ECC private blob this module exported earlier.
    check(unsafe { BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, std::ptr::null_mut(), BCRYPT_ECCPRIVATE_BLOB, &mut h, blob.as_ptr(), blob.len() as u32, 0) }, "loading the key")?;
    Ok((Key(h), point_of(blob)?))
}

/// The public key as sent: 0x04 || X || Y.
fn point_of(blob: &[u8]) -> Result<[u8; 65], String> {
    if blob.len() < 8 + 64 {
        return Err("the saved key is damaged".into());
    }
    let mut p = [0u8; 65];
    p[0] = 4;
    p[1..].copy_from_slice(&blob[8..72]);
    Ok(p)
}

fn dpapi(data: &[u8], seal: bool) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: valid in / out blobs; the output buffer is freed with LocalFree below.
    let ok = unsafe {
        if seal {
            CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 {
        return Err("the key's encryption failed".into());
    }
    // SAFETY: DPAPI returned cbData bytes at pbData.
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    // SAFETY: memory DPAPI allocated for us.
    unsafe { LocalFree(out.pbData.cast()) };
    Ok(v)
}

pub fn sha256(b: &[u8]) -> Result<[u8; 32], String> {
    let mut out = [0u8; 32];
    // SAFETY: valid input and output buffers; the pseudo-handle needs no open / close.
    check(unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, b.as_ptr(), b.len() as u32, out.as_mut_ptr(), 32) }, "SHA-256")?;
    Ok(out)
}

/// ECDSA P-256 over SHA-256 of the exact bytes, as r || s (CNG's own form).
pub fn sign(k: &Key, body: &[u8]) -> Result<[u8; 64], String> {
    let hash = sha256(body)?;
    let mut sig = [0u8; 64];
    let mut n = 0u32;
    // SAFETY: a 32-byte hash and a 64-byte output for a P-256 key.
    check(unsafe { BCryptSignHash(k.0, std::ptr::null(), hash.as_ptr(), 32, sig.as_mut_ptr(), 64, &mut n, 0) }, "signing")?;
    Ok(sig)
}

// ---------- sending ----------

/// Challenge, then the signed package. Returns the server's receipt.
fn submit(kind: &str, body: &str) -> Result<String, String> {
    let (k, point) = key()?;
    let key = base64(&point);
    let (status, answer) = post("/v1/challenge", "application/json", None, format!(r#"{{"key":"{key}"}}"#).as_bytes())?;
    let ch: Value = serde_json::from_slice(&answer).map_err(|_| format!("challenge: HTTP {status}"))?;
    let (Some(nonce), Some(at)) = (ch["nonce"].as_str(), ch["now"].as_u64()) else { return Err(format!("challenge: HTTP {status}")) };
    let pkg = package(kind, &version(), &key, nonce, at, body);
    let sig = base64(&sign(&k, pkg.as_bytes())?);
    let (status, answer) = post(&format!("/v2/submit/{kind}"), "application/vnd.hails.package+json", Some(&sig), pkg.as_bytes())?;
    let v: Value = serde_json::from_slice(&answer).unwrap_or(Value::Null);
    match (status, v["receipt"].as_str()) {
        (202, Some(r)) => Ok(r.to_string()),
        _ => Err(format!("the server answered HTTP {status}")),
    }
}

/// One POST with Windows' own curl.exe: the body goes as a file so its bytes reach the server exactly.
fn post(path: &str, content_type: &str, sig: Option<&str>, body: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let file = gate::dir().join(format!("report-{}.tmp", std::process::id()));
    fs::write(&file, body).map_err(|e| e.to_string())?;
    let root = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    let mut c = Command::new(root.join(r"System32\curl.exe"));
    c.args(["-sS", "--max-time", "60", "-A", "agentmon", "-w", "\n%{http_code}", "-X", "POST", "-H"])
        .arg(format!("Content-Type: {content_type}"));
    if let Some(s) = sig {
        c.arg("-H").arg(format!("X-NM-Signature: {s}"));
    }
    let out = c.arg("--data-binary").arg(format!("@{}", file.display())).arg(format!("{SERVER}{path}")).creation_flags(0x0800_0000).output();
    let _ = fs::remove_file(&file);
    let out = out.map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("could not reach the server: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let split = out.stdout.iter().rposition(|&b| b == b'\n').unwrap_or(0);
    let status = String::from_utf8_lossy(&out.stdout[split..]).trim().parse().unwrap_or(0);
    Ok((status, out.stdout[..split].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn scrub_takes_secrets_and_keeps_paths() {
        let log = "at F:\\VS-Code\\personal projects\\hails.agentMon\\src\\gate.rs:12\ntoken ghp_ABCDEFGHIJKLMNOPQRSTUVWX123 here\nAuthorization: Bearer abc.def\nsite pt_abcdefghijklmnop1234 ok\nopt_level stays\n-----BEGIN EC PRIVATE KEY-----\nMHcC\n-----END EC PRIVATE KEY-----\nend";
        let s = scrub(log);
        assert!(s.contains("F:\\VS-Code\\personal projects\\hails.agentMon\\src\\gate.rs:12"), "{s}");
        for gone in ["ghp_ABC", "abc.def", "pt_abcdef", "MHcC"] {
            assert!(!s.contains(gone), "{gone} left in {s}");
        }
        assert!(s.contains("opt_level stays") && s.ends_with("end"), "{s}");
    }

    #[test]
    fn summary_and_log_fit_the_wire_rules() {
        assert_eq!(summary_of("agentMon: called `unwrap` on \"x\" at src\\main.rs:9\n"), "agentMon: called `unwrap` on 'x' at src/main.rs:9");
        assert_eq!(summary_of(&"é".repeat(300)), "panic");
        assert_eq!(summary_of(&"a".repeat(300)).len(), 200);
        assert_eq!(log_of("a\r\nb\tc\u{7}"), "a\nb    c");
        assert!(log_of(&"x".repeat(LOG_MAX + 10)).len() == LOG_MAX);
    }

    #[test]
    fn packages_are_byte_exact() {
        let body = crash_body("windows-11", "agentMon: boom", "line\n");
        assert_eq!(body, r#"{"os":"windows-11","summary":"agentMon: boom","log":"bGluZQo="}"#);
        assert_eq!(
            package("crash", "0.1.7 (build 36)", "BA==", "bm9uY2U=", 1_800_000_000, &body),
            r#"{"v":2,"kind":"crash","app":"agentmon","version":"0.1.7 (build 36)","key":"BA==","nonce":"bm9uY2U=","created":1800000000,"body":{"os":"windows-11","summary":"agentMon: boom","log":"bGluZQo="}}"#
        );
        let counts = tally("gate.jobs 1\nwidget.starts 1\ngate.jobs 2\ngate.wait_minutes 150\nnot.a.counter 5\n");
        assert_eq!(usage_body("windows-11", 10, 20, &counts), r#"{"os":"windows-11","from":10,"to":20,"counts":[["gate.jobs",3],["gate.wait_minutes",2],["widget.starts",1]]}"#);
        assert!(COUNTERS.windows(2).all(|w| w[0] < w[1]), "counters in rising order");
    }

    /// One real crash report to the live server, labeled as a test (run by hand: AGENTMON_LIVE_SEND=1, --ignored).
    #[test]
    #[ignore]
    fn live_send_one_test_crash() {
        if std::env::var("AGENTMON_LIVE_SEND").as_deref() != Ok("1") {
            return;
        }
        let log = format!(
            "agentMon sender test, please delete.\nNot a real crash: one package sent by hand to check the whole path\n(install key, challenge, signature, upload, receipt).\nversion: {}\nos: {}\n{}\n",
            version(),
            os(),
            "padding line to reach the minimum package size\n".repeat(8)
        );
        let body = crash_body(&os(), "agentMon sender test, please delete", &log_of(&log));
        match submit("crash", &body) {
            Ok(r) => println!("RECEIPT {r}"),
            Err(e) => panic!("NOT SENT: {e}"),
        }
    }

    #[test]
    fn a_new_key_signs_and_comes_back_from_its_sealed_copy() {
        let mut h: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
        unsafe { check(BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut h, 256, 0), "gen").unwrap() };
        let k = Key(h);
        unsafe { check(BCryptFinalizeKeyPair(k.0, 0), "fin").unwrap() };
        let mut blob = vec![0u8; 104];
        let mut n = 0u32;
        unsafe { check(BCryptExportKey(k.0, std::ptr::null_mut(), BCRYPT_ECCPRIVATE_BLOB, blob.as_mut_ptr(), 104, &mut n, 0), "exp").unwrap() };
        let sealed = dpapi(&blob, true).unwrap();
        assert_ne!(sealed, blob);
        let (k2, point) = import(&dpapi(&sealed, false).unwrap()).unwrap();
        assert_eq!(point[0], 4);
        let sig = sign(&k2, b"body").unwrap();
        // The public half verifies what the reloaded key signed.
        use windows_sys::Win32::Security::Cryptography::{BCryptVerifySignature, BCRYPT_ECCPUBLIC_BLOB};
        let mut pubh: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
        let mut pb = vec![0u8; 72];
        pb[..8].copy_from_slice(&[0x45, 0x43, 0x53, 0x31, 32, 0, 0, 0]);
        pb[8..].copy_from_slice(&point[1..]);
        unsafe { check(BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, std::ptr::null_mut(), BCRYPT_ECCPUBLIC_BLOB, &mut pubh, pb.as_ptr(), 72, 0), "pub").unwrap() };
        let pk = Key(pubh);
        let hash = sha256(b"body").unwrap();
        assert_eq!(unsafe { BCryptVerifySignature(pk.0, std::ptr::null(), hash.as_ptr(), 32, sig.as_ptr(), 64, 0) }, 0);
    }
}
