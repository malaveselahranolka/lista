//! Agent sessions that run now or finished a moment ago, read from the tools' own local files.
//! Everything is read-only; databases are opened through `sqlite::open_ro`, which leaves no files behind.
//!
//! The tools leave stale records (a crashed run stays "running"), so a record also has to be recent:
//! working records within `STALE_AFTER`, finished ones within `DONE_FOR`.

use crate::limits::parse_iso;
use crate::sqlite::open_ro;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A finished session stays in "Běží teď" this long.
pub const DONE_FOR: i64 = 30 * 60;
/// A "working" record that has not changed for this long is treated as left over from a crash.
pub const STALE_AFTER: i64 = 15 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Antigravity,
}

impl Agent {
    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Antigravity => "Antigravity",
        }
    }
    /// Index of the matching limits provider (0 Claude, 1 Codex, 2 Antigravity).
    pub fn provider(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    /// Working since this time (epoch seconds).
    Working { since: i64 },
    /// Finished its turn at this time (epoch seconds).
    Done { at: i64 },
}

/// Where a click on the session takes the user.
#[derive(Debug, Clone, PartialEq)]
pub enum Open {
    /// A Code session of the Claude app: `claude://code/continue?session=<id>` opens exactly that chat
    /// (the app's own taskbar jump list uses the same link). The id matches `local_[A-Za-z0-9-]{1,64}`.
    ClaudeApp(String),
    /// A thread of the Codex app: `codex://threads/<id>` (the app's own link format).
    CodexApp(String),
    /// A command-line run: bring forward the window that hosts this process (terminal, editor).
    Process(u32),
    /// The tool's own window, found by its process name; the project name picks among several.
    Window { exe: &'static str, project: String },
    /// Nothing left to open (a command-line run that has ended).
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub agent: Agent,
    /// The tool's own id: Claude Code session id, Codex thread id (empty for Antigravity).
    pub id: String,
    pub project: String,
    pub branch: Option<String>,
    pub state: State,
    pub tokens: Option<u64>,
    pub open: Open,
}

pub fn claude_app_id(v: &Value) -> Option<String> {
    let id = v["hostSessionId"].as_str()?;
    let rest = id.strip_prefix("local_")?;
    (v["entrypoint"].as_str() == Some("claude-desktop") && (1..=64).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .then(|| id.to_owned())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn ms_to_s(v: i64) -> i64 {
    if v > 100_000_000_000 { v / 1000 } else { v }
}

fn project_name(cwd: &Path) -> String {
    cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| cwd.to_string_lossy().into_owned())
}

/// Current branch from `.git/HEAD` of the folder or a parent (worktrees included). Never runs git.
pub fn git_branch(dir: &Path) -> Option<String> {
    let mut d = Some(dir);
    for _ in 0..8 {
        let cur = d?;
        let git = cur.join(".git");
        let head = if git.is_dir() {
            git.join("HEAD")
        } else if git.is_file() {
            let link = std::fs::read_to_string(&git).ok()?;
            let p = PathBuf::from(link.trim().strip_prefix("gitdir:")?.trim());
            let p = if p.is_absolute() { p } else { cur.join(p) };
            p.join("HEAD")
        } else {
            d = cur.parent();
            continue;
        };
        let h = std::fs::read_to_string(head).ok()?;
        let h = h.trim();
        return Some(match h.strip_prefix("ref: refs/heads/") {
            Some(b) => b.to_owned(),
            None => h.chars().take(7).collect(), // detached HEAD: short commit
        });
    }
    None
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(h);
        ok
    }
}

#[cfg(not(windows))]
fn pid_alive(_: u32) -> bool {
    false
}

// ---------- Claude Code: ~/.claude/sessions/<pid>.json ----------

pub fn claude() -> Vec<Session> {
    let t = now();
    let Ok(dir) = std::fs::read_dir(home().join(".claude").join("sessions")) else { return Vec::new() };
    let mut out = Vec::new();
    for e in dir.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(v) = std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { continue };
        let Some(pid) = v["pid"].as_u64().map(|p| p as u32).filter(|p| pid_alive(*p)) else { continue };
        let changed = ms_to_s(v["statusUpdatedAt"].as_i64().or(v["updatedAt"].as_i64()).unwrap_or(0));
        let state = match v["status"].as_str() {
            Some("busy") => State::Working { since: changed },
            Some("idle") if t - changed <= DONE_FOR => State::Done { at: changed },
            _ => continue,
        };
        let Some(cwd) = v["cwd"].as_str().map(PathBuf::from) else { continue };
        let open = claude_app_id(&v).map(Open::ClaudeApp).unwrap_or(Open::Process(pid));
        out.push(Session { agent: Agent::Claude, id: v["sessionId"].as_str().unwrap_or("").to_owned(), project: project_name(&cwd), branch: git_branch(&cwd), state, tokens: None, open });
    }
    out
}

// ---------- Codex: ~/.codex/state_5.sqlite + thread_history_1.sqlite ----------

fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".codex"))
}

fn safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() < 80 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub fn codex() -> Vec<Session> {
    let t = now();
    let dir = codex_home();
    let Some(state) = open_ro(&dir.join("state_5.sqlite")) else { return Vec::new() };
    let since_ms = (t - DONE_FOR.max(STALE_AFTER)) * 1000;
    // sub-agents and reviewers run inside their parent's thread: not a session of their own
    let threads = state
        .query(&format!(
            "SELECT id, cwd, git_branch, tokens_used, updated_at_ms, originator FROM threads WHERE archived = 0 AND updated_at_ms > {since_ms} AND source NOT LIKE '{{\"subagent\"%' ORDER BY updated_at_ms DESC LIMIT 20"
        ))
        // older databases have no originator column
        .or_else(|| state.query(&format!("SELECT id, cwd, git_branch, tokens_used, updated_at_ms, NULL FROM threads WHERE archived = 0 AND updated_at_ms > {since_ms} ORDER BY updated_at_ms DESC LIMIT 20")))
        .unwrap_or_default();
    if threads.is_empty() {
        return Vec::new();
    }
    let history = open_ro(&dir.join("thread_history_1.sqlite"));
    let mut out = Vec::new();
    for r in threads {
        let Some(id) = r[0].text().filter(|s| safe_id(s)) else { continue };
        let updated = ms_to_s(r[4].int().unwrap_or(0));
        let last = history.as_ref().and_then(|h| {
            h.query(&format!("SELECT status, started_at, completed_at FROM thread_turns WHERE thread_id = '{id}' ORDER BY rollout_ordinal DESC LIMIT 1"))
                .and_then(|rows| rows.into_iter().next())
        });
        let state = match last.as_ref().and_then(|l| l[0].text()) {
            Some("inProgress") if t - updated <= STALE_AFTER => State::Working { since: last.as_ref().and_then(|l| l[1].int()).map(ms_to_s).unwrap_or(updated) },
            Some("inProgress") => continue,
            _ => {
                let at = last.as_ref().and_then(|l| l[2].int()).map(ms_to_s).unwrap_or(updated);
                if t - at > DONE_FOR {
                    continue;
                }
                State::Done { at }
            }
        };
        let cwd = r[1].text().map(PathBuf::from).unwrap_or_default();
        let branch = r[2].text().filter(|b| !b.is_empty()).map(str::to_owned).or_else(|| git_branch(&cwd));
        let project = project_name(&cwd);
        // the desktop app marks its threads; everything else ran from the command line or an editor
        let desktop = r[5].text().is_some_and(|o| o.to_ascii_lowercase().contains("desktop"));
        let open = if desktop { Open::CodexApp(id.to_owned()) } else { Open::Window { exe: "codex", project: project.clone() } };
        out.push(Session { agent: Agent::Codex, id: id.to_owned(), project, branch, state, tokens: r[3].int().map(|x| x.max(0) as u64), open });
    }
    out
}

// ---------- Antigravity: conversation_summaries.db of the IDE and of the CLI ----------

pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file:///")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?.replace('/', "\\")))
}

pub fn antigravity() -> Vec<Session> {
    let t = now();
    let mut out = Vec::new();
    for d in ["antigravity", "antigravity-cli"] {
        let Some(c) = open_ro(&home().join(".gemini").join(d).join("conversation_summaries.db")) else { continue };
        let rows = c
            .query("SELECT status, last_modified_time, workspace_uris, last_user_input_time, killed, conversation_id FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 20")
            .unwrap_or_default();
        for r in rows {
            let Some(modified) = r[1].text().and_then(parse_iso) else { continue };
            if t - modified > DONE_FOR.max(STALE_AFTER) {
                break; // sorted newest first
            }
            if r[4].int() == Some(1) {
                continue;
            }
            let state = match r[0].text() {
                Some("CASCADE_RUN_STATUS_RUNNING") if t - modified <= STALE_AFTER => {
                    State::Working { since: r[3].text().and_then(parse_iso).unwrap_or(modified) }
                }
                Some("CASCADE_RUN_STATUS_IDLE") if t - modified <= DONE_FOR => State::Done { at: modified },
                _ => continue,
            };
            let uris: Vec<String> = r[2].text().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
            let Some(cwd) = uris.iter().find_map(|u| file_uri_to_path(u)) else { continue };
            let project = project_name(&cwd);
            let open = Open::Window { exe: if d == "antigravity" { "antigravity" } else { "agy" }, project: project.clone() };
            out.push(Session { agent: Agent::Antigravity, id: r[5].text().unwrap_or("").to_owned(), project, branch: git_branch(&cwd), state, tokens: None, open });
        }
    }
    out
}

/// All sessions, working first, then most recent.
pub fn all() -> Vec<Session> {
    let mut v = claude();
    v.extend(codex());
    v.extend(antigravity());
    let key = |s: &Session| match s.state {
        State::Working { since } => (0, -since),
        State::Done { at } => (1, -at),
    };
    v.sort_by_key(key);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri() {
        assert_eq!(file_uri_to_path("file:///c%3A/Users/x/My%20App"), Some(PathBuf::from("c:\\Users\\x\\My App")));
    }
}
