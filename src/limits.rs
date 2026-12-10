//! Usage limits of Claude Code, Codex and Antigravity.
//!
//! Approach follows CodeZeno/Claude-Code-Usage-Monitor (MIT, Copyright (C) 2026 Code Zeno Pty Ltd):
//! read the tool's existing sign-in without changing it and ask the tool's own service for usage
//! (Antigravity: its own CLI command `agy usage`).
//! Lišta never logs a token. Codex and Antigravity sign-ins are only read. Claude Code's sign-in runs out
//! after a few hours and the Claude app renews it only when it next works, so Lišta renews it the way
//! Claude Code does, under Claude Code's own lock, and writes the new tokens back (see `claude_renew`).

use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UA: &str = concat!("lista/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// Used share, 0–100.
    pub used_pct: f64,
    /// Reset time, seconds since the Unix epoch.
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limits {
    pub short: Option<Window>,
    pub long: Option<Window>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LimitError {
    NotSignedIn,
    Expired,
    Rejected(u16),
    Http(u16),
    Network,
    Unexpected,
    /// Claude Code is renewing its sign-in right now.
    Renewing,
}

impl std::fmt::Display for LimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSignedIn => write!(f, "nepřihlášeno"),
            Self::Expired => write!(f, "přihlášení vypršelo"),
            Self::Rejected(c) => write!(f, "přihlášení odmítnuto ({c})"),
            Self::Http(c) => write!(f, "služba vrátila {c}"),
            Self::Network => write!(f, "služba nedostupná"),
            Self::Unexpected => write!(f, "nečekaná odpověď"),
            Self::Renewing => write!(f, "přihlášení se obnovuje"),
        }
    }
}

impl LimitError {
    /// The sign-in is missing, expired or refused: only the user can fix it in the tool itself.
    pub fn is_auth(&self) -> bool {
        matches!(self, Self::NotSignedIn | Self::Expired | Self::Rejected(_))
    }
}

type Res = Result<Limits, LimitError>;

/// Claude Code's folder: CLAUDE_CONFIG_DIR when set, as Claude Code itself does, else ~/.claude.
fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".claude"))
}

fn claude_cred_path() -> PathBuf {
    claude_dir().join(".credentials.json")
}

fn codex_auth_path() -> PathBuf {
    let dir = std::env::var_os("CODEX_HOME").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".codex"));
    dir.join("auth.json")
}

/// Modification time and size of a provider's sign-in file (0 Claude, 1 Codex), to notice a fresh sign-in.
pub fn credential_signature(provider: usize) -> Option<(SystemTime, u64)> {
    let p = match provider {
        0 => claude_cred_path(),
        1 => codex_auth_path(),
        _ => return None,
    };
    let m = std::fs::metadata(p).ok()?;
    Some((m.modified().ok()?, m.len()))
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// A missing file means not signed in; one that cannot be read or parsed (busy, half written) is a passing problem.
fn read_json(path: PathBuf) -> Result<Value, LimitError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(LimitError::NotSignedIn),
        Err(_) => return Err(LimitError::Unexpected),
    };
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|_| LimitError::Unexpected)
}

fn status_err(code: u16) -> LimitError {
    if code == 401 || code == 403 { LimitError::Rejected(code) } else { LimitError::Http(code) }
}

fn body(resp: ureq::http::Response<ureq::Body>) -> Result<Value, LimitError> {
    let code = resp.status().as_u16();
    if !(200..300).contains(&code) {
        return Err(status_err(code));
    }
    resp.into_body().read_json::<Value>().map_err(|_| LimitError::Unexpected)
}

/// "2026-12-10T14:32:05.123Z" or with "+01:00" -> epoch seconds.
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    // days from civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut t = days * 86400 + h * 3600 + mi * 60 + se;
    let rest = &s[19..];
    let tz = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = tz.chars().next().filter(|c| *c == '+' || *c == '-') {
        let oh: i64 = tz.get(1..3)?.parse().ok()?;
        let om: i64 = tz.get(4..6).and_then(|x| x.parse().ok()).unwrap_or(0);
        let off = oh * 3600 + om * 60;
        t -= if sign == '+' { off } else { -off };
    }
    Some(t)
}

// ---------- Claude Code ----------

// Claude Code's own OAuth client and token endpoint (public client, no secret), as in its 2.1.x build.
const CLAUDE_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// Renew this long before the access token runs out. Claude Code renews 5 min ahead while it works,
/// so Lišta only steps in when no Claude Code process did.
const RENEW_AHEAD_MS: i64 = 60_000;

/// A renewal is under way: Lišta waits for it before it exits (`wait_for_renewal`).
static RENEWING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Hash of a refresh token the service refused, so a dead token is sent only once.
static DEAD: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);
/// Renewed sign-in that has not reached the file yet, with the file's modification time it was merged onto.
static PENDING: std::sync::Mutex<Option<(Value, Option<SystemTime>)>> = std::sync::Mutex::new(None);

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn claude_expiring(v: &Value) -> bool {
    v["claudeAiOauth"]["expiresAt"].as_i64().is_some_and(|ms| now_ms() + RENEW_AHEAD_MS >= ms)
}

/// Lišta's copy of a renewed sign-in on its way into the file (written, flushed, then renamed over it).
fn claude_pending_path() -> PathBuf {
    claude_cred_path().with_extension("json.lista")
}

fn modified(p: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn token_hash(t: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

/// Waits (at most `max`) for a renewal that already asked the service, so its new tokens reach the file.
pub fn wait_for_renewal(max: Duration) {
    let start = std::time::Instant::now();
    while RENEWING.load(std::sync::atomic::Ordering::SeqCst) && start.elapsed() < max {
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn claude(a: &ureq::Agent) -> Res {
    let mut v = read_json(claude_cred_path())?;
    if v["claudeAiOauth"]["accessToken"].as_str().is_none_or(|t| t.is_empty()) {
        return Err(LimitError::NotSignedIn);
    }
    let unsaved = PENDING.lock().unwrap().is_some() || claude_pending_path().exists();
    if claude_expiring(&v) || unsaved {
        v = claude_renew(a, false)?;
    }
    let tok = v["claudeAiOauth"]["accessToken"].as_str().filter(|t| !t.is_empty()).ok_or(LimitError::NotSignedIn)?;
    let resp = a
        .get("https://api.anthropic.com/api/oauth/usage")
        .header("Authorization", &format!("Bearer {tok}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", UA)
        .call()
        .map_err(|_| LimitError::Network)?;
    parse_claude(&body(resp)?)
}

pub fn parse_claude(v: &Value) -> Res {
    let win = |k: &str| {
        let w = &v[k];
        w["utilization"].as_f64().map(|u| Window { used_pct: u.clamp(0.0, 100.0), resets_at: w["resets_at"].as_str().and_then(parse_iso) })
    };
    let l = Limits { short: win("five_hour"), long: win("seven_day") };
    if l.short.is_none() && l.long.is_none() { Err(LimitError::Unexpected) } else { Ok(l) }
}

/// Claude Code's refresh locks: `<claude dir>/.oauth_refresh.lock` and the older `<claude dir>.lock`, both
/// directories made with mkdir (proper-lockfile; stale after 60 s without a fresh mtime). Taken in Claude
/// Code's order, so a Claude Code process renewing at the same moment waits for Lišta or Lišta for it.
/// Each entry keeps the directory's creation time: Lišta touches and removes only directories it made.
struct RefreshLock(Vec<(PathBuf, Option<SystemTime>)>);

impl RefreshLock {
    fn take(claude_dir: &std::path::Path) -> Option<Self> {
        let mut held = RefreshLock(Vec::new());
        let real = std::fs::canonicalize(claude_dir).unwrap_or_else(|_| claude_dir.to_path_buf());
        let mut legacy = real.into_os_string();
        legacy.push(".lock");
        for dir in [claude_dir.join(".oauth_refresh.lock"), PathBuf::from(legacy)] {
            let born = Self::make(&dir)?; // on None, drop releases what is held
            held.0.push((dir, born));
        }
        // An owner record left by an earlier holder: with it Claude Code could think the lock's holder died.
        let _ = std::fs::remove_file(claude_dir.join(".oauth_refresh.lock.owner"));
        Some(held)
    }

    fn make(dir: &std::path::Path) -> Option<Option<SystemTime>> {
        let born = |d: &std::path::Path| std::fs::metadata(d).and_then(|m| m.created()).ok();
        if std::fs::create_dir(dir).is_ok() {
            return Some(born(dir));
        }
        // Left behind by a process that died. A live holder refreshes the mtime every 5 s (Claude Code calls
        // a lock stale after 60 s); Lišta waits 10 min, so a lock that missed updates in sleep is not taken.
        let old = modified(dir).and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(600));
        (old && std::fs::remove_dir(dir).is_ok() && std::fs::create_dir(dir).is_ok()).then(|| born(dir))
    }

    fn owned(dir: &std::path::Path, born: Option<SystemTime>) -> bool {
        born.is_some() && std::fs::metadata(dir).and_then(|m| m.created()).ok() == born
    }

    /// Marks the locks as alive (fresh mtime), as proper-lockfile does every few seconds.
    fn touch(&self) {
        use std::os::windows::fs::OpenOptionsExt;
        for (dir, born) in &self.0 {
            if !Self::owned(dir, *born) {
                continue;
            }
            // FILE_WRITE_ATTRIBUTES on the directory itself (FILE_FLAG_BACKUP_SEMANTICS)
            if let Ok(f) = std::fs::OpenOptions::new().access_mode(0x0100).custom_flags(0x0200_0000).open(dir) {
                let _ = f.set_modified(SystemTime::now());
            }
        }
    }
}

impl Drop for RefreshLock {
    fn drop(&mut self) {
        for (dir, born) in self.0.iter().rev() {
            if Self::owned(dir, *born) {
                let _ = std::fs::remove_dir(dir);
            }
        }
    }
}

struct Busy;

impl Busy {
    fn start() -> Self {
        RENEWING.store(true, std::sync::atomic::Ordering::SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        RENEWING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Renews Claude Code's sign-in the way Claude Code does (refresh token -> new tokens) and writes it back to
/// its file, under its own lock. Returns the current sign-in, renewed by Lišta or by Claude Code meanwhile.
/// Renews Claude Code's sign-in now, even if it is still valid (diagnostics: `probe --renew-claude`).
pub fn renew_claude_now(a: &ureq::Agent) -> Result<(), LimitError> {
    claude_renew(a, true).map(|_| ())
}

fn claude_renew(a: &ureq::Agent, force: bool) -> Result<Value, LimitError> {
    let path = claude_cred_path();
    let pending = claude_pending_path();
    let unsaved = || PENDING.lock().unwrap().is_some() || pending.exists();
    let mut lock = None;
    for _ in 0..60 {
        let v = read_json(path.clone())?;
        if !force && !claude_expiring(&v) && !unsaved() {
            return Ok(v); // Claude Code renewed it meanwhile
        }
        lock = RefreshLock::take(&claude_dir());
        if lock.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let Some(lock) = lock else { return Err(LimitError::Renewing) };
    let _busy = Busy::start();

    // 1. A renewal of an earlier round that has not reached the file yet.
    let kept = PENDING.lock().unwrap().take();
    if let Some((doc, base)) = kept {
        if modified(&path) == base {
            place(&path, &pending, &lock, doc, base)?;
        } else {
            // the file changed since (a new sign-in, Claude Code itself): that version wins
            let _ = std::fs::remove_file(&pending);
        }
    } else if pending.exists() {
        // Left by an earlier run of Lišta: put it in place only if the file did not change after it.
        let newer = modified(&pending).zip(modified(&path)).is_some_and(|(p, c)| p >= c);
        let doc = read_json(pending.clone()).ok();
        let cur = read_json(path.clone())?;
        let account = |v: &Value| v["claudeAiOauth"]["accountUuid"].as_str().map(str::to_owned);
        match doc {
            Some(doc) if newer && account(&doc) == account(&cur) => {
                place(&path, &pending, &lock, doc, modified(&path))?;
            }
            _ => {
                let _ = std::fs::remove_file(&pending);
            }
        }
    }

    // 2. Read again under the lock: whoever held it before may have renewed it.
    let v = read_json(path.clone())?;
    if !force && !claude_expiring(&v) {
        return Ok(v);
    }
    let base = modified(&path);
    let o = &v["claudeAiOauth"];
    let sent = o["refreshToken"].as_str().filter(|t| !t.is_empty()).ok_or(LimitError::Expired)?.to_owned();
    if o["refreshTokenExpiresAt"].as_i64().is_some_and(|ms| ms <= now_ms()) || *DEAD.lock().unwrap() == Some(token_hash(&sent)) {
        return Err(LimitError::Expired); // only a new sign-in in Claude Code helps
    }
    let mut req = serde_json::json!({ "grant_type": "refresh_token", "refresh_token": sent, "client_id": CLAUDE_CLIENT_ID });
    let scopes: Vec<&str> = o["scopes"].as_array().map(|s| s.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if !scopes.is_empty() {
        req["scope"] = scopes.join(" ").into();
    }
    let resp = a.post(CLAUDE_TOKEN_URL).header("User-Agent", UA).send_json(&req).map_err(|_| LimitError::Network)?;
    let t = match body(resp) {
        Ok(t) => t,
        // invalid_grant and the like: the refresh token is used up or revoked
        Err(LimitError::Http(400) | LimitError::Rejected(_)) => {
            *DEAD.lock().unwrap() = Some(token_hash(&sent));
            return Err(LimitError::Expired);
        }
        Err(e) => return Err(e),
    };
    let access = t["access_token"].as_str().filter(|s| !s.is_empty());
    let refresh = t["refresh_token"].as_str().filter(|s| !s.is_empty());
    if access.is_none() && refresh.is_none() {
        return Err(LimitError::Unexpected);
    }

    // 3. Merge only the token fields into the file as it is now, and only if it still holds the token sent:
    // otherwise someone signed in again or out meanwhile, and their version wins.
    let mut cur = read_json(path.clone()).unwrap_or(v);
    if cur["claudeAiOauth"]["refreshToken"].as_str() != Some(sent.as_str()) {
        let cur = read_json(path.clone())?;
        return if claude_expiring(&cur) { Err(LimitError::Renewing) } else { Ok(cur) };
    }
    let now = now_ms();
    let o = &mut cur["claudeAiOauth"];
    match access {
        Some(x) => {
            o["accessToken"] = x.into();
            // no lifetime given: assume 30 min, a renewal then follows early rather than late
            o["expiresAt"] = (now + t["expires_in"].as_i64().unwrap_or(1800) * 1000).into();
        }
        None => o["expiresAt"] = now.into(), // only a new refresh token: renew again next round
    }
    if let Some(r) = refresh {
        o["refreshToken"] = r.into();
    }
    if let Some(r) = t["refresh_token_expires_in"].as_i64() {
        o["refreshTokenExpiresAt"] = (now + r * 1000).into();
    }
    if let Some(s) = t["scope"].as_str().filter(|s| !s.is_empty()) {
        o["scopes"] = s.split(' ').filter(|x| !x.is_empty()).collect::<Vec<_>>().into();
    }
    place(&path, &pending, &lock, cur, base)
}

/// Puts a renewed sign-in into the file: written and flushed next to it, then renamed over it, so the file is
/// always either the old or the new version. The old refresh token may be spent, so when the file cannot be
/// replaced the new version is kept (on disk and in memory) and placed in the next round instead of renewing again.
fn place(path: &std::path::Path, pending: &std::path::Path, lock: &RefreshLock, doc: Value, base: Option<SystemTime>) -> Result<Value, LimitError> {
    use std::io::Write;
    lock.touch();
    let text = doc.to_string();
    let written = (0..10).any(|i| {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::fs::File::create(pending).and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all())).is_ok()
    });
    let placed = written
        && (0..30).any(|i| {
            if i > 0 {
                std::thread::sleep(Duration::from_millis(100));
            }
            std::fs::rename(pending, path).is_ok()
        });
    if placed {
        Ok(doc)
    } else {
        *PENDING.lock().unwrap() = Some((doc, base));
        Err(LimitError::Renewing)
    }
}

// ---------- Codex ----------

pub fn codex(a: &ureq::Agent) -> Res {
    let v = read_json(codex_auth_path())?;
    let tok = v["tokens"]["access_token"].as_str().filter(|t| !t.is_empty()).ok_or(LimitError::NotSignedIn)?;
    let mut req = a
        .get("https://chatgpt.com/backend-api/wham/usage")
        .header("Authorization", &format!("Bearer {tok}"))
        .header("User-Agent", UA);
    if let Some(acc) = v["tokens"]["account_id"].as_str().filter(|s| !s.is_empty()) {
        req = req.header("ChatGPT-Account-Id", acc);
    }
    let resp = req.call().map_err(|_| LimitError::Network)?;
    parse_codex(&body(resp)?)
}

pub fn parse_codex(v: &Value) -> Res {
    let rl = &v["rate_limit"];
    let mut l = Limits::default();
    for (i, key) in ["primary_window", "secondary_window"].iter().enumerate() {
        let w = &rl[*key];
        let Some(used) = w["used_percent"].as_f64() else { continue };
        let win = Window { used_pct: used.clamp(0.0, 100.0), resets_at: w["reset_at"].as_i64() };
        // Assign by window length, not position: Codex sometimes sends the weekly window as primary.
        let weekly = w["limit_window_seconds"].as_i64().map_or(i == 1, |s| s >= 86_400);
        if weekly { l.long = Some(win) } else { l.short = Some(win) }
    }
    if l.short.is_none() && l.long.is_none() { Err(LimitError::Unexpected) } else { Ok(l) }
}

// ---------- Antigravity ----------
// Antigravity's own CLI reports quota with `agy usage --json` and keeps its sign-in fresh itself,
// so Lišta asks the CLI instead of touching the sign-in.

fn agy_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("agy").join("bin").join("agy.exe"));
    if let Some(p) = local.filter(|p| p.is_file()) {
        return Some(p);
    }
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join("agy.exe")).find(|p| p.is_file()))
}

pub fn antigravity(_: &ureq::Agent) -> Res {
    use std::process::{Command, Stdio};
    let exe = agy_path().ok_or(LimitError::NotSignedIn)?;
    let mut cmd = Command::new(exe);
    cmd.args(["usage", "--json"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|_| LimitError::NotSignedIn)?;
    // Drain stdout while waiting: a full pipe would block the CLI and look like a timeout.
    let mut stdout = child.stdout.take().ok_or(LimitError::Unexpected)?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut buf);
        buf
    });
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < Duration::from_secs(45) => std::thread::sleep(Duration::from_millis(200)),
            _ => {
                let _ = child.kill();
                return Err(LimitError::Network);
            }
        }
    }
    let out = reader.join().map_err(|_| LimitError::Unexpected)?;
    let v: Value = serde_json::from_slice(&out).map_err(|_| LimitError::Unexpected)?;
    if v["status"].as_str() != Some("SUCCESS") {
        return Err(LimitError::Expired);
    }
    parse_antigravity(&v["command"]["data"])
}

/// Main pool: the group whose name mentions Gemini (the other pool is "Claude and GPT models").
pub fn parse_antigravity(v: &Value) -> Res {
    let groups = v["groups"].as_array().ok_or(LimitError::Unexpected)?;
    let main = groups.iter().find(|g| g["name"].as_str().is_some_and(|n| n.to_lowercase().contains("gemini"))).or_else(|| groups.first());
    let mut l = Limits::default();
    for b in main.and_then(|g| g["buckets"].as_array()).into_iter().flatten() {
        let Some(rem) = b["remaining_fraction"].as_f64() else { continue };
        let win = Window { used_pct: (1.0 - rem.clamp(0.0, 1.0)) * 100.0, resets_at: b["reset_time"].as_str().and_then(parse_iso) };
        let w = format!("{} {}", b["window"].as_str().unwrap_or(""), b["id"].as_str().unwrap_or("")).to_lowercase();
        if w.contains("week") {
            l.long = Some(win);
        } else if w.contains("5h") || w.contains("five") || w.contains("hour") {
            l.short = Some(win);
        }
    }
    if l.short.is_none() && l.long.is_none() { Err(LimitError::Unexpected) } else { Ok(l) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Saving a renewed Claude sign-in, against a made-up sign-in in a scratch CLAUDE_CONFIG_DIR (no network:
    /// the sign-in is valid, so only the save path runs, or the lock is busy and nothing is sent).
    #[test]
    fn claude_save_paths() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("lista-renew-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", &dir) };
        let cred = dir.join(".credentials.json");
        let pending = dir.join(".credentials.json.lista");
        let doc = |access: &str, exp: i64| json!({ "claudeAiOauth": { "accessToken": access, "refreshToken": "r-1", "expiresAt": exp, "accountUuid": "u1" }, "mcpOAuth": { "keep": 1 } });
        let write = |p: &std::path::Path, v: &Value| {
            std::fs::write(p, v.to_string()).unwrap();
            std::thread::sleep(Duration::from_millis(30)); // distinct mtimes
        };
        let access = |p: &std::path::Path| read_json(p.to_path_buf()).unwrap()["claudeAiOauth"]["accessToken"].as_str().unwrap().to_owned();
        let a = agent();
        let later = now_ms() + 3_600_000;
        let locks_gone = || !dir.join(".oauth_refresh.lock").exists() && !PathBuf::from(format!("{}.lock", dir.display())).exists();

        // A save left by an earlier run, newer than the file: placed; the owner record of an old holder goes.
        write(&cred, &doc("old", later));
        write(&pending, &doc("new", later));
        std::fs::write(dir.join(".oauth_refresh.lock.owner"), "{}").unwrap();
        assert_eq!(claude_renew(&a, false).unwrap()["claudeAiOauth"]["accessToken"], "new");
        assert_eq!(access(&cred), "new");
        assert!(!pending.exists() && locks_gone() && !dir.join(".oauth_refresh.lock.owner").exists());
        assert_eq!(read_json(cred.clone()).unwrap()["mcpOAuth"]["keep"], 1);

        // A save older than the file (someone signed in after it): dropped, the file stays.
        write(&pending, &doc("stale", later));
        write(&cred, &doc("fresh", later));
        claude_renew(&a, false).unwrap();
        assert_eq!(access(&cred), "fresh");
        assert!(!pending.exists() && locks_gone());

        // The file cannot be replaced (held open without delete sharing): the new tokens are kept, not lost,
        // and placed in the next round.
        write(&cred, &doc("old", later));
        write(&pending, &doc("new2", later));
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&cred).unwrap();
        assert_eq!(claude_renew(&a, false).unwrap_err(), LimitError::Renewing);
        assert!(PENDING.lock().unwrap().is_some() && pending.exists() && locks_gone());
        assert_eq!(access(&cred), "old");
        drop(held);
        assert_eq!(claude_renew(&a, false).unwrap()["claudeAiOauth"]["accessToken"], "new2");
        assert_eq!(access(&cred), "new2");
        assert!(PENDING.lock().unwrap().is_none() && !pending.exists() && locks_gone());

        // Expiring, but someone else holds the lock: Lišta gives up after its wait and leaves their lock alone.
        write(&cred, &doc("old", now_ms()));
        std::fs::create_dir(dir.join(".oauth_refresh.lock")).unwrap();
        assert_eq!(claude_renew(&a, false).unwrap_err(), LimitError::Renewing);
        assert!(dir.join(".oauth_refresh.lock").exists());
        assert_eq!(access(&cred), "old");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn iso() {
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso("2026-12-10T14:00:00+01:00"), parse_iso("2026-12-10T13:00:00Z"));
        assert_eq!(parse_iso("2026-12-10T13:00:00.123456Z"), parse_iso("2026-12-10T13:00:00Z"));
    }

    #[test]
    fn claude_shape() {
        let v = json!({"five_hour": {"utilization": 84.0, "resets_at": "2026-12-10T16:20:00Z"}, "seven_day": {"utilization": 41.0, "resets_at": null}});
        let l = parse_claude(&v).unwrap();
        assert_eq!(l.short.unwrap().used_pct, 84.0);
        assert_eq!(l.long.unwrap().resets_at, None);
    }

    #[test]
    fn codex_assigns_by_length() {
        let v = json!({"rate_limit": {"primary_window": {"used_percent": 12, "limit_window_seconds": 604800, "reset_at": 100}, "secondary_window": null}});
        let l = parse_codex(&v).unwrap();
        assert!(l.short.is_none());
        assert_eq!(l.long.unwrap().used_pct, 12.0);
    }

    #[test]
    fn antigravity_remaining_to_used() {
        let v = json!({"groups": [{"name": "Claude and GPT models", "buckets": [{"window": "weekly", "remaining_fraction": 1.0}]}, {"name": "Gemini Models", "buckets": [{"id": "gemini-5h", "window": "five_hour", "remaining_fraction": 0.25, "reset_time": "2026-12-10T13:00:00Z"}, {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.78}]}]});
        let l = parse_antigravity(&v).unwrap();
        assert_eq!(l.short.unwrap().used_pct, 75.0);
        assert!((l.long.unwrap().used_pct - 22.0).abs() < 1e-9);
    }
}
