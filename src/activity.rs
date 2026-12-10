//! Today's activity of the agents, for Přehled, the pop-up's "Co dělá" line and the alerts: every session
//! of today with its model, tokens, tool calls, context fill and last action; tokens per project per
//! 15 minutes; the latest steps (trace); failed builds and tests.
//!
//! Read-only. Claude Code transcripts (~/.claude/projects/*/<session>.jsonl) are read incrementally: each
//! scan reads only the bytes appended since the last one. Codex comes from its history database.
//! Antigravity keeps no tool or token records, so its sessions carry state only.
//!
//! Tokens: Claude = new input + cache writes + output of each message (cache reads are left out: they repeat
//! the whole context on every request and would dwarf the real work). Codex = the thread's own counter.

use crate::limits::parse_iso;
use crate::sessions::{git_branch, Agent, Open};
use crate::sqlite::open_ro;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const BUCKET_S: i64 = 15 * 60;
pub const BUCKETS: usize = 96;
const TRACE_MAX: usize = 30;
const TOOL_TIMES_MAX: usize = 200;
/// A Claude context above this many tokens means the session runs with the 1M window.
const SMALL_WINDOW: u64 = 200_000;
const BIG_WINDOW: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Edit,
    Read,
    Run,
    Search,
    Web,
    Delegate,
    Other,
}

impl Kind {
    /// Verb while the call runs ("Upravuje").
    pub fn now(self) -> &'static str {
        match self {
            Kind::Edit => "Upravuje",
            Kind::Read => "Čte",
            Kind::Run => "Spouští",
            Kind::Search => "Hledá",
            Kind::Web => "Hledá na webu",
            Kind::Delegate => "Deleguje",
            Kind::Other => "Používá",
        }
    }
    /// Verb once it finished ("Upravil").
    pub fn past(self) -> &'static str {
        match self {
            Kind::Edit => "Upravil",
            Kind::Read => "Četl",
            Kind::Run => "Spustil",
            Kind::Search => "Hledal",
            Kind::Web => "Hledal na webu",
            Kind::Delegate => "Delegoval",
            Kind::Other => "Použil",
        }
    }
}

/// The last tool call of a session: "Upravuje src/tray.rs" while it runs, "Upravil src/tray.rs" after.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub kind: Kind,
    pub target: String,
    pub done: bool,
}

impl Action {
    pub fn text(&self) -> String {
        let v = if self.done { self.kind.past() } else { self.kind.now() };
        if self.target.is_empty() {
            v.to_owned()
        } else {
            format!("{v} {}", self.target)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Run,
    Wait,
    Done,
    Stale,
    Error,
}

/// One row of "Živý průběh".
#[derive(Clone, Debug)]
pub struct Step {
    /// Epoch milliseconds.
    pub at_ms: i64,
    pub agent: Agent,
    pub project: String,
    pub branch: Option<String>,
    pub verb: String,
    pub target: String,
    pub state: StepState,
    pub dur_ms: Option<u64>,
}

/// A failed build or test (or an API error) for "Chyby".
#[derive(Clone, Debug)]
pub struct Failure {
    pub at: i64,
    pub agent: Agent,
    pub id: String,
    pub project: String,
    pub branch: Option<String>,
    pub log: String,
    /// The same command succeeded later in the same session.
    pub resolved: bool,
    pub open: Open,
}

/// A session that was active today.
#[derive(Clone, Debug)]
pub struct Run {
    pub agent: Agent,
    pub id: String,
    pub project: String,
    pub branch: Option<String>,
    pub model: Option<String>,
    pub started: i64,
    pub last: i64,
    pub tokens: Option<u64>,
    /// Claude: tokens by kind — input, output, cache write, cache read.
    pub parts: Option<[u64; 4]>,
    pub tools: Option<u32>,
    /// Times of recent tool calls (for the activity glyph).
    pub tool_times: Vec<i64>,
    /// Fill of the context window, percent.
    pub context: Option<f64>,
    pub action: Option<Action>,
    /// Claude: the last three steps, newest first (ms, "Upravuje src/tray.rs").
    pub recent: Vec<(i64, String)>,
    /// Its last build or test failed and was not fixed yet.
    pub failed: bool,
    pub open: Open,
}

#[derive(Clone, Debug, Default)]
pub struct Day {
    /// Local midnight, epoch seconds.
    pub start: i64,
    /// Most recent activity first.
    pub runs: Vec<Run>,
    /// Tokens per project per 15 minutes of today, projects by today's total, largest first.
    pub buckets: Vec<(String, Vec<u64>)>,
    /// Newest first.
    pub trace: Vec<Step>,
    /// Newest first.
    pub failures: Vec<Failure>,
    /// Claude tokens today and yesterday up to the same time of day (only Claude keeps per-message records).
    pub claude_today: u64,
    pub claude_yesterday: u64,
}

impl Day {
    pub fn run(&self, agent: Agent, id: &str) -> Option<&Run> {
        self.runs.iter().find(|r| r.agent == agent && r.id == id)
    }
}

pub fn model_label(m: &str) -> String {
    // claude-opus-5-5 -> Opus 5.5, claude-fable-5-2-20261201 -> Fable 5.2
    if let Some(rest) = m.strip_prefix("claude-") {
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() >= 3 && parts[1].chars().all(|c| c.is_ascii_digit()) && parts[2].len() <= 2 && parts[2].chars().all(|c| c.is_ascii_digit()) {
            let mut name = parts[0].to_owned();
            if let Some(f) = name.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            return format!("{name} {}.{}", parts[1], parts[2]);
        }
    }
    m.to_owned()
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

/// Local midnight of the day holding `t`.
pub fn day_start(t: i64) -> i64 {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let v = (t.max(0) as u64 + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: v as u32, dwHighDateTime: (v >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut l = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut l).is_err() {
            return t - t.rem_euclid(86_400);
        }
    }
    t - (l.wHour as i64 * 3600 + l.wMinute as i64 * 60 + l.wSecond as i64)
}

/// ISO time with milliseconds.
fn ts_ms(s: &str) -> Option<i64> {
    let base = parse_iso(s)? * 1000;
    let frac = s.get(19..).and_then(|r| r.strip_prefix('.')).map(|r| r.chars().take_while(|c| c.is_ascii_digit()).take(3).collect::<String>()).unwrap_or_default();
    let ms = if frac.is_empty() { 0 } else { frac.parse::<i64>().unwrap_or(0) * 10i64.pow(3 - frac.len() as u32) };
    Some(base + ms)
}

fn project_name(cwd: &Path) -> String {
    cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| cwd.to_string_lossy().into_owned())
}

fn clip(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        t.to_owned()
    } else {
        format!("{}…", t.chars().take(n - 1).collect::<String>())
    }
}

/// A file path as the user knows it: relative to the project with forward slashes, else the file name.
fn rel_path(p: &str, cwd: Option<&Path>) -> String {
    let path = Path::new(p);
    if let Some(c) = cwd {
        if let Ok(r) = path.strip_prefix(c) {
            return r.to_string_lossy().replace('\\', "/");
        }
    }
    path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_owned())
}

/// First meaningful line of a shell command: no leading `cd … &&`, no shell wrapper, at most 120 chars.
pub fn short_command(c: &str) -> String {
    let mut s = c.trim();
    // Codex runs commands through a shell: "…powershell.exe" -Command '…'
    if let Some(i) = s.find(" -Command ") {
        s = s[i + 10..].trim().trim_matches(|c| c == '\'' || c == '"');
    }
    let line = s.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("");
    let mut l = line;
    while let Some(rest) = l.strip_prefix("cd ").and_then(|r| r.split_once("&&").map(|x| x.1)) {
        l = rest.trim();
    }
    clip(l, 120)
}

/// Commands whose failure is worth showing in "Chyby": builds, tests, type checks, linters.
pub fn build_like(cmd: &str) -> bool {
    let c = cmd.to_ascii_lowercase();
    const WORDS: [&str; 30] = [
        "npm run build", "npm test", "npm run test", "npm run lint", "npm run check", "pnpm build", "pnpm test", "pnpm run build", "pnpm run test", "yarn build",
        "yarn test", "tsc", "cargo build", "cargo test", "cargo check", "cargo clippy", "pytest", "go build", "go test", "dotnet build", "dotnet test", "mvn ",
        "gradle", "vitest", "jest", "next build", "vite build", "bun test", "playwright test", "eslint",
    ];
    WORDS.iter().any(|w| c.contains(w))
}

/// The lines of a failed command's output that say what broke (at most 4), else its last lines.
fn error_lines(out: &str) -> Vec<String> {
    let lines: Vec<&str> = out.lines().map(str::trim_end).filter(|l| !l.trim().is_empty() && !l.starts_with("Exit code")).collect();
    let hits: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            let x = l.to_ascii_lowercase();
            x.contains("error") || x.contains("failed") || x.contains("fail ") || x.contains("panicked") || x.contains("exception") || x.contains("chyba")
        })
        .take(4)
        .collect();
    let pick = if hits.is_empty() { lines[lines.len().saturating_sub(4)..].to_vec() } else { hits };
    pick.into_iter().map(|l| clip(l, 160)).collect()
}

fn failure_log(cmd: &str, code: Option<i64>, out: &str) -> String {
    let mut s = short_command(cmd);
    if let Some(c) = code {
        s.push_str(&format!(" — kód {c}"));
    }
    for l in error_lines(out) {
        s.push('\n');
        s.push_str(&l);
    }
    s
}

// ---------- Claude Code transcripts ----------

struct LocalStep {
    at_ms: i64,
    verb: String,
    target: String,
    state: StepState,
    dur_ms: Option<u64>,
}

struct LocalFailure {
    at: i64,
    key: String,
    log: String,
    resolved: bool,
}

#[derive(Default)]
struct ClaudeFile {
    offset: u64,
    partial: Vec<u8>,
    cwd: Option<PathBuf>,
    branch: Option<String>,
    model: Option<String>,
    first: i64,
    last: i64,
    tokens: u64,
    tools: u32,
    tool_times: Vec<i64>,
    ctx: Option<u64>,
    big: bool,
    action: Option<Action>,
    /// tool_use id -> (kind, target, started ms, command)
    pending: HashMap<String, (Kind, String, i64, Option<String>)>,
    msg_id: String,
    msg_out: u64,
    /// input, output, cache write, cache read
    parts: [u64; 4],
    today: Vec<u64>,
    yesterday: Vec<u64>,
    steps: Vec<LocalStep>,
    failures: Vec<LocalFailure>,
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn classify_claude(name: &str, input: &Value, cwd: Option<&Path>) -> (Kind, String, Option<String>) {
    let s = |k: &str| input[k].as_str().unwrap_or("");
    match name {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => (Kind::Edit, rel_path(if s("file_path").is_empty() { s("notebook_path") } else { s("file_path") }, cwd), None),
        "Read" => (Kind::Read, rel_path(s("file_path"), cwd), None),
        "Bash" | "PowerShell" => (Kind::Run, short_command(s("command")), Some(s("command").to_owned())),
        "Grep" | "Glob" => (Kind::Search, clip(s("pattern"), 80), None),
        "WebSearch" => (Kind::Web, clip(s("query"), 80), None),
        "WebFetch" => (Kind::Web, clip(s("url").split('/').nth(2).unwrap_or(""), 80), None),
        "Task" | "Agent" => (Kind::Delegate, clip(s("description"), 80), None),
        _ => {
            let short = name.rsplit("__").next().unwrap_or(name);
            (Kind::Other, short.to_owned(), None)
        }
    }
}

impl ClaudeFile {
    fn new() -> Self {
        ClaudeFile { today: vec![0; BUCKETS], yesterday: vec![0; BUCKETS], ..Default::default() }
    }

    fn add_tokens(&mut self, at: i64, n: u64, day: i64) {
        self.tokens += n;
        if at >= day {
            let i = ((at - day) / BUCKET_S) as usize;
            if i < BUCKETS {
                self.today[i] += n;
            }
        } else if at >= day - 86_400 {
            let i = ((at - day + 86_400) / BUCKET_S) as usize;
            if i < BUCKETS {
                self.yesterday[i] += n;
            }
        }
    }

    fn line(&mut self, v: &Value, day: i64) {
        let Some(at_ms) = v["timestamp"].as_str().and_then(ts_ms) else { return };
        let at = at_ms / 1000;
        if self.first == 0 {
            self.first = at;
        }
        self.last = self.last.max(at);
        if let Some(c) = v["cwd"].as_str() {
            if self.cwd.as_deref() != Some(Path::new(c)) {
                self.cwd = Some(PathBuf::from(c));
            }
        }
        if let Some(b) = v["gitBranch"].as_str().filter(|b| !b.is_empty() && *b != "HEAD") {
            if self.branch.as_deref() != Some(b) {
                self.branch = Some(b.to_owned());
            }
        }
        let m = &v["message"];
        match v["type"].as_str() {
            Some("assistant") => {
                if v["isApiErrorMessage"].as_bool() == Some(true) {
                    let t = text_of(&m["content"]);
                    self.failures.push(LocalFailure { at, key: String::new(), log: clip(t.lines().next().unwrap_or("Chyba API"), 200), resolved: false });
                    return;
                }
                if let Some(model) = m["model"].as_str().filter(|s| !s.starts_with('<')) {
                    if self.model.as_deref() != Some(model) {
                        self.model = Some(model.to_owned());
                    }
                }
                let u = &m["usage"];
                if u.is_object() {
                    let g = |k: &str| u[k].as_u64().unwrap_or(0);
                    let (input, cw, cr, out) = (g("input_tokens"), g("cache_creation_input_tokens"), g("cache_read_input_tokens"), g("output_tokens"));
                    // one message is written as several lines (one per block) repeating its usage
                    let id = m["id"].as_str().unwrap_or("");
                    if !id.is_empty() && id == self.msg_id {
                        if out > self.msg_out {
                            self.add_tokens(at, out - self.msg_out, day);
                            self.parts[1] += out - self.msg_out;
                            self.msg_out = out;
                        }
                    } else {
                        self.msg_id = id.to_owned();
                        self.msg_out = out;
                        self.add_tokens(at, input + cw + out, day);
                        self.parts[0] += input;
                        self.parts[1] += out;
                        self.parts[2] += cw;
                        self.parts[3] += cr;
                    }
                    if v["isSidechain"].as_bool() != Some(true) {
                        let ctx = input + cw + cr;
                        if ctx > SMALL_WINDOW {
                            self.big = true;
                        }
                        if ctx > 0 {
                            self.ctx = Some(ctx);
                        }
                    }
                }
                if let Some(blocks) = m["content"].as_array() {
                    for b in blocks.iter().filter(|b| b["type"] == "tool_use") {
                        let (kind, target, cmd) = classify_claude(b["name"].as_str().unwrap_or(""), &b["input"], self.cwd.as_deref());
                        self.tools += 1;
                        self.tool_times.push(at);
                        if self.tool_times.len() > TOOL_TIMES_MAX {
                            self.tool_times.drain(..self.tool_times.len() - TOOL_TIMES_MAX);
                        }
                        if let Some(id) = b["id"].as_str() {
                            self.pending.insert(id.to_owned(), (kind, target.clone(), at_ms, cmd));
                        }
                        self.action = Some(Action { kind, target, done: false });
                    }
                }
            }
            Some("user") => {
                let Some(blocks) = m["content"].as_array() else { return };
                for b in blocks.iter().filter(|b| b["type"] == "tool_result") {
                    let Some((kind, target, t0, cmd)) = b["tool_use_id"].as_str().and_then(|id| self.pending.remove(id)) else { continue };
                    let failed = b["is_error"].as_bool() == Some(true);
                    let verb = if failed && kind == Kind::Run { "Selhal".to_owned() } else { kind.past().to_owned() };
                    self.steps.push(LocalStep { at_ms, verb, target: target.clone(), state: if failed { StepState::Error } else { StepState::Run }, dur_ms: Some((at_ms - t0).max(0) as u64) });
                    if self.steps.len() > TRACE_MAX {
                        self.steps.remove(0);
                    }
                    if let Some(a) = self.action.as_mut().filter(|a| a.kind == kind && a.target == target) {
                        a.done = true;
                    }
                    if let Some(c) = cmd.filter(|c| build_like(c)) {
                        let key = short_command(&c);
                        if failed {
                            let out = text_of(&b["content"]);
                            let code = out.lines().next().and_then(|l| l.strip_prefix("Exit code ")).and_then(|n| n.trim().parse().ok());
                            self.failures.push(LocalFailure { at, key, log: failure_log(&c, code, &out), resolved: false });
                            if self.failures.len() > 20 {
                                self.failures.remove(0);
                            }
                        } else {
                            for f in self.failures.iter_mut().filter(|f| f.key == key) {
                                f.resolved = true;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Reads what was appended since the last call.
    fn read(&mut self, path: &Path, len: u64, day: i64) {
        if len < self.offset {
            *self = ClaudeFile::new(); // rewritten
        }
        if len == self.offset {
            return;
        }
        let Ok(mut f) = std::fs::File::open(path) else { return };
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut buf = Vec::with_capacity((len - self.offset).min(64 << 20) as usize);
        if f.take(len - self.offset).read_to_end(&mut buf).is_err() {
            return;
        }
        self.offset += buf.len() as u64;
        let mut data = std::mem::take(&mut self.partial);
        data.extend_from_slice(&buf);
        let end = data.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
        self.partial = data[end..].to_vec();
        for raw in data[..end].split(|b| *b == b'\n') {
            let Ok(line) = std::str::from_utf8(raw) else { continue };
            // only these lines carry what is read here; skip the rest without parsing
            let wanted = line.contains("\"type\":\"assistant\"") || line.contains("\"tool_result\"") || (self.cwd.is_none() && line.contains("\"cwd\""));
            if !wanted {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                self.line(&v, day);
            }
        }
    }
}

/// Claude Code session id -> its Claude app session (for the claude:// link), from the tools' session records.
fn claude_hosts() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(dir) = std::fs::read_dir(home().join(".claude").join("sessions")) else { return out };
    for e in dir.flatten() {
        let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { continue };
        if let (Some(sid), Some(host)) = (v["sessionId"].as_str(), crate::sessions::claude_app_id(&v)) {
            out.insert(sid.to_owned(), host);
        }
    }
    out
}

// ---------- scanner ----------

#[derive(Default)]
pub struct Scanner {
    day: i64,
    claude: HashMap<PathBuf, ClaudeFile>,
    /// Codex thread id -> tokens at the last scan, and today's tokens per bucket per project.
    codex_seen: HashMap<String, u64>,
    codex_buckets: HashMap<String, Vec<u64>>,
}

const CODEX_TOOLS: &str = "'commandExecution','fileChange','mcpToolCall','webSearch','dynamicToolCall','collabAgentToolCall'";

fn classify_codex(kind: &str, v: &Value, cwd: Option<&Path>) -> (Kind, String, Option<String>) {
    match kind {
        "commandExecution" => {
            let cmd = v["command"].as_str().unwrap_or("");
            // the app parses simple commands: reading a file, searching
            if let Some(a) = v["commandActions"].as_array().filter(|a| a.len() == 1).and_then(|a| a.first()) {
                match a["type"].as_str() {
                    Some("read") => return (Kind::Read, rel_path(a["path"].as_str().or(a["name"].as_str()).unwrap_or(""), cwd), None),
                    Some("search") => return (Kind::Search, clip(a["query"].as_str().unwrap_or(""), 80), None),
                    Some("listFiles") => return (Kind::Read, rel_path(a["path"].as_str().unwrap_or("."), cwd), None),
                    _ => {}
                }
            }
            (Kind::Run, short_command(cmd), Some(cmd.to_owned()))
        }
        "fileChange" => {
            let ch = v["changes"].as_array().cloned().unwrap_or_default();
            let first = ch.first().and_then(|c| c["path"].as_str()).map(|p| rel_path(p, cwd)).unwrap_or_default();
            let t = if ch.len() > 1 { format!("{first} (+{})", ch.len() - 1) } else { first };
            (Kind::Edit, t, None)
        }
        "webSearch" => (Kind::Web, clip(v["query"].as_str().unwrap_or(""), 80), None),
        "collabAgentToolCall" => (Kind::Delegate, String::new(), None),
        _ => (Kind::Other, v["tool"].as_str().unwrap_or("").to_owned(), None),
    }
}

impl Scanner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn scan(&mut self) -> Day {
        let t = now();
        let day = day_start(t);
        if day != self.day {
            *self = Scanner { day, ..Default::default() };
        }
        let mut d = Day { start: day, ..Default::default() };
        let mut buckets: HashMap<String, Vec<u64>> = HashMap::new();
        let cur = (((t - day) / BUCKET_S) as usize).min(BUCKETS - 1);
        self.scan_claude(&mut d, &mut buckets, cur);
        self.scan_codex(&mut d, &mut buckets, t);
        scan_antigravity(&mut d);
        d.runs.sort_by_key(|r| -r.last);
        d.trace.sort_by_key(|s| -s.at_ms);
        d.trace.truncate(TRACE_MAX);
        d.failures.sort_by_key(|f| -f.at);
        let mut b: Vec<(String, Vec<u64>)> = buckets.into_iter().filter(|(_, v)| v.iter().any(|x| *x > 0)).collect();
        b.sort_by_key(|(_, v)| std::cmp::Reverse(v.iter().sum::<u64>()));
        d.buckets = b;
        d
    }

    fn scan_claude(&mut self, d: &mut Day, buckets: &mut HashMap<String, Vec<u64>>, cur: usize) {
        let day = self.day;
        let since = day - 86_400;
        let root = home().join(".claude").join("projects");
        let Ok(projects) = std::fs::read_dir(&root) else { return };
        let mut hosts: Option<HashMap<String, String>> = None;
        for p in projects.flatten() {
            let Ok(files) = std::fs::read_dir(p.path()) else { continue };
            for f in files.flatten() {
                let path = f.path();
                if path.extension().is_none_or(|x| x != "jsonl") {
                    continue;
                }
                let Ok(meta) = f.metadata() else { continue };
                let mtime = meta.modified().ok().and_then(|m| m.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                if mtime < since {
                    continue;
                }
                let cf = self.claude.entry(path.clone()).or_insert_with(ClaudeFile::new);
                cf.read(&path, meta.len(), day);
                d.claude_today += cf.today.iter().sum::<u64>();
                d.claude_yesterday += cf.yesterday[..=cur].iter().sum::<u64>();
                if cf.last < day || cf.cwd.is_none() {
                    continue;
                }
                let cwd = cf.cwd.clone().unwrap_or_default();
                let project = project_name(&cwd);
                let id = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let b = buckets.entry(project.clone()).or_insert_with(|| vec![0; BUCKETS]);
                for (i, v) in cf.today.iter().enumerate() {
                    b[i] += v;
                }
                let hosts = hosts.get_or_insert_with(claude_hosts);
                let open = hosts.get(&id).cloned().map(Open::ClaudeApp).unwrap_or(Open::Nothing);
                let branch = cf.branch.clone();
                let ctx = cf.ctx.map(|c| c as f64 * 100.0 / if cf.big { BIG_WINDOW } else { SMALL_WINDOW } as f64);
                for s in cf.steps.iter().filter(|s| s.at_ms >= day * 1000) {
                    d.trace.push(Step { at_ms: s.at_ms, agent: Agent::Claude, project: project.clone(), branch: branch.clone(), verb: s.verb.clone(), target: s.target.clone(), state: s.state, dur_ms: s.dur_ms });
                }
                let failed = cf.failures.last().is_some_and(|f| !f.resolved && !f.key.is_empty());
                for x in cf.failures.iter().filter(|x| x.at >= day) {
                    d.failures.push(Failure { at: x.at, agent: Agent::Claude, id: id.clone(), project: project.clone(), branch: branch.clone(), log: x.log.clone(), resolved: x.resolved, open: open.clone() });
                }
                d.runs.push(Run {
                    agent: Agent::Claude,
                    id,
                    project,
                    branch,
                    model: cf.model.as_deref().map(model_label),
                    started: cf.first,
                    last: cf.last,
                    tokens: Some(cf.tokens),
                    parts: Some(cf.parts),
                    tools: Some(cf.tools),
                    tool_times: cf.tool_times.clone(),
                    context: ctx,
                    action: cf.action.clone(),
                    recent: cf.steps.iter().rev().take(3).map(|s| (s.at_ms, if s.target.is_empty() { s.verb.clone() } else { format!("{} {}", s.verb, s.target) })).collect(),
                    failed,
                    open,
                });
            }
        }
    }

    fn scan_codex(&mut self, d: &mut Day, buckets: &mut HashMap<String, Vec<u64>>, t: i64) {
        let day = self.day;
        let dir = std::env::var_os("CODEX_HOME").filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".codex"));
        let Some(state) = open_ro(&dir.join("state_5.sqlite")) else { return };
        let since_ms = day * 1000;
        let threads = state
            .query(&format!(
                "SELECT id, cwd, git_branch, tokens_used, created_at_ms, updated_at_ms, originator, model FROM threads WHERE archived = 0 AND updated_at_ms >= {since_ms} AND source NOT LIKE '{{\"subagent\"%' ORDER BY updated_at_ms DESC LIMIT 60"
            ))
            .unwrap_or_default();
        if threads.is_empty() {
            return;
        }
        let history = open_ro(&dir.join("thread_history_1.sqlite"));
        let mut info: HashMap<String, (String, Option<String>, Option<PathBuf>, Open)> = HashMap::new();
        for r in &threads {
            let Some(id) = r[0].text().filter(|s| !s.is_empty() && s.len() < 80 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')) else { continue };
            let cwd = r[1].text().map(PathBuf::from);
            let project = cwd.as_deref().map(project_name).unwrap_or_default();
            let branch = r[2].text().filter(|b| !b.is_empty()).map(str::to_owned).or_else(|| cwd.as_deref().and_then(git_branch));
            let tokens = r[3].int().unwrap_or(0).max(0) as u64;
            let created = r[4].int().unwrap_or(0) / 1000;
            let updated = r[5].int().unwrap_or(0) / 1000;
            let desktop = r[6].text().is_some_and(|o| o.to_ascii_lowercase().contains("desktop"));
            let open = if desktop { Open::CodexApp(id.to_owned()) } else { Open::Window { exe: "codex", project: project.clone() } };
            // tokens of today: a thread created today counts whole (in the bucket of its last change); later growth
            // goes to the bucket in which it was seen. Older threads count only from their first sight on.
            let prev = self.codex_seen.insert(id.to_owned(), tokens);
            let add = match prev {
                Some(p) => tokens.saturating_sub(p),
                None if created >= day => tokens,
                None => 0,
            };
            if add > 0 {
                let at = if prev.is_some() { t } else { updated };
                let i = (((at - day) / BUCKET_S).max(0) as usize).min(BUCKETS - 1);
                self.codex_buckets.entry(project.clone()).or_insert_with(|| vec![0; BUCKETS])[i] += add;
            }
            let (tools, last_item) = match &history {
                Some(h) => {
                    let n = h.query(&format!("SELECT COUNT(*) FROM thread_items WHERE thread_id = '{id}' AND item_type IN ({CODEX_TOOLS})")).and_then(|r| r.first().and_then(|x| x[0].int())).unwrap_or(0);
                    let times: Vec<i64> = h
                        .query(&format!("SELECT created_at_ms FROM thread_items WHERE thread_id = '{id}' AND item_type IN ({CODEX_TOOLS}) AND created_at_ms >= {} ORDER BY created_at_ms DESC LIMIT {TOOL_TIMES_MAX}", (t - 3600) * 1000))
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|x| x[0].int().map(|v| v / 1000))
                        .collect();
                    let last = h
                        .query(&format!("SELECT item_type, item_json, completed_at_ms FROM thread_items WHERE thread_id = '{id}' AND item_type IN ({CODEX_TOOLS}) ORDER BY created_at_ms DESC LIMIT 1"))
                        .and_then(|r| r.into_iter().next());
                    (Some((n.max(0) as u32, times)), last)
                }
                None => (None, None),
            };
            let action = last_item.and_then(|r| {
                let v: Value = serde_json::from_str(r[1].text()?).ok()?;
                let (kind, target, _) = classify_codex(r[0].text()?, &v, cwd.as_deref());
                Some(Action { kind, target, done: r[2].int().is_some() || v["status"].as_str().is_some_and(|s| s != "inProgress") })
            });
            info.insert(id.to_owned(), (project.clone(), branch.clone(), cwd.clone(), open.clone()));
            d.runs.push(Run {
                agent: Agent::Codex,
                id: id.to_owned(),
                project,
                branch,
                model: r[7].text().filter(|m| !m.is_empty()).map(str::to_owned),
                started: created,
                last: updated,
                tokens: Some(tokens),
                parts: None,
                tools: tools.as_ref().map(|x| x.0),
                tool_times: tools.map(|x| x.1).unwrap_or_default(),
                context: None,
                action,
                recent: Vec::new(),
                failed: false,
                open,
            });
        }
        for (p, v) in &self.codex_buckets {
            let b = buckets.entry(p.clone()).or_insert_with(|| vec![0; BUCKETS]);
            for (i, x) in v.iter().enumerate() {
                b[i] += x;
            }
        }
        let Some(h) = history else { return };
        // latest steps of today
        for r in h
            .query(&format!(
                "SELECT thread_id, item_type, item_json, started_at_ms, completed_at_ms, created_at_ms FROM thread_items WHERE created_at_ms >= {since_ms} AND item_type IN ({CODEX_TOOLS}) ORDER BY created_at_ms DESC LIMIT {TRACE_MAX}"
            ))
            .unwrap_or_default()
        {
            let Some((project, branch, cwd, _)) = r[0].text().and_then(|id| info.get(id)) else { continue };
            let Some(v) = r[2].text().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { continue };
            let kind_s = r[1].text().unwrap_or("");
            let (kind, target, _) = classify_codex(kind_s, &v, cwd.as_deref());
            let failed = v["status"].as_str() == Some("failed") || v["exitCode"].as_i64().is_some_and(|c| c != 0);
            let running = r[4].int().is_none() && v["status"].as_str() == Some("inProgress");
            let dur = v["durationMs"].as_u64().or_else(|| Some((r[4].int()? - r[3].int()?).max(0) as u64));
            d.trace.push(Step {
                at_ms: r[4].int().or(r[5].int()).unwrap_or(0),
                agent: Agent::Codex,
                project: project.clone(),
                branch: branch.clone(),
                verb: if failed && kind == Kind::Run { "Selhal".into() } else if running { kind.now().into() } else { kind.past().into() },
                target,
                state: if failed { StepState::Error } else { StepState::Run },
                dur_ms: if running { None } else { dur },
            });
        }
        // failed builds and tests of today; resolved when the same command later passed in the thread
        for r in h
            .query(&format!(
                "SELECT thread_id, item_json, created_at_ms FROM thread_items WHERE created_at_ms >= {since_ms} AND item_type = 'commandExecution' AND instr(item_json, '\"exitCode\":0,') = 0 AND instr(item_json, '\"exitCode\":null') = 0 ORDER BY created_at_ms DESC LIMIT 40"
            ))
            .unwrap_or_default()
        {
            let Some(id) = r[0].text() else { continue };
            let Some((project, branch, _, open)) = info.get(id) else { continue };
            let Some(v) = r[1].text().and_then(|s| serde_json::from_str::<Value>(s).ok()) else { continue };
            let cmd = v["command"].as_str().unwrap_or("");
            let Some(code) = v["exitCode"].as_i64().filter(|c| *c != 0) else { continue };
            if !build_like(cmd) {
                continue;
            }
            let at_ms = r[2].int().unwrap_or(0);
            let needle = serde_json::to_string(cmd).unwrap_or_default().replace('\'', "''");
            let later = h
                .query(&format!(
                    "SELECT COUNT(*) FROM thread_items WHERE thread_id = '{id}' AND item_type = 'commandExecution' AND created_at_ms > {at_ms} AND instr(item_json, '\"exitCode\":0,') > 0 AND instr(item_json, '{needle}') > 0"
                ))
                .and_then(|x| x.first().and_then(|y| y[0].int()))
                .unwrap_or(0);
            d.failures.push(Failure {
                at: at_ms / 1000,
                agent: Agent::Codex,
                id: id.to_owned(),
                project: project.clone(),
                branch: branch.clone(),
                log: failure_log(cmd, Some(code), v["aggregatedOutput"].as_str().unwrap_or("")),
                resolved: later > 0,
                open: open.clone(),
            });
            if later == 0 {
                if let Some(run) = d.runs.iter_mut().find(|x| x.agent == Agent::Codex && x.id == id) {
                    run.failed = true;
                }
            }
        }
        // turns that ended with an error (API, limits)
        for r in h
            .query(&format!("SELECT thread_id, error_json, completed_at FROM thread_turns WHERE error_json IS NOT NULL AND error_json != 'null' AND started_at >= {} ORDER BY started_at DESC LIMIT 10", day))
            .unwrap_or_default()
        {
            let Some(id) = r[0].text() else { continue };
            let Some((project, branch, _, open)) = info.get(id) else { continue };
            let msg = r[1].text().and_then(|s| serde_json::from_str::<Value>(s).ok()).and_then(|v| v["message"].as_str().map(str::to_owned)).unwrap_or_else(|| "Chyba".into());
            let at = r[2].int().map(|x| if x > 100_000_000_000 { x / 1000 } else { x }).unwrap_or(day);
            d.failures.push(Failure { at, agent: Agent::Codex, id: id.to_owned(), project: project.clone(), branch: branch.clone(), log: clip(&msg, 200), resolved: false, open: open.clone() });
        }
    }
}

fn scan_antigravity(d: &mut Day) {
    let day = d.start;
    for dir in ["antigravity", "antigravity-cli"] {
        let Some(c) = open_ro(&home().join(".gemini").join(dir).join("conversation_summaries.db")) else { continue };
        let rows = c
            .query("SELECT last_modified_time, workspace_uris, last_user_input_time, conversation_id, nesting_depth, killed FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 30")
            .unwrap_or_default();
        for r in rows {
            let Some(modified) = r[0].text().and_then(parse_iso) else { continue };
            if modified < day {
                break;
            }
            // nested conversations are the agent's own helpers; killed ones were discarded
            if r[4].int().unwrap_or(0) > 0 || r[5].int() == Some(1) {
                continue;
            }
            let uris: Vec<String> = r[1].text().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
            let Some(cwd) = uris.iter().find_map(|u| crate::sessions::file_uri_to_path(u)) else { continue };
            let project = project_name(&cwd);
            d.runs.push(Run {
                agent: Agent::Antigravity,
                id: r[3].text().unwrap_or("").to_owned(),
                project: project.clone(),
                branch: git_branch(&cwd),
                model: None,
                started: r[2].text().and_then(parse_iso).unwrap_or(modified).min(modified),
                last: modified,
                tokens: None,
                parts: None,
                tools: None,
                tool_times: Vec::new(),
                context: None,
                action: None,
                recent: Vec::new(),
                failed: false,
                open: Open::Window { exe: if dir == "antigravity" { "antigravity" } else { "agy" }, project },
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(model_label("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_label("claude-fable-5-2-20261201"), "Fable 5.2");
        assert_eq!(model_label("gpt-5.5-codex"), "gpt-5.5-codex");
    }

    #[test]
    fn commands() {
        assert_eq!(short_command("cd /x && npm run build"), "npm run build");
        assert_eq!(short_command("\"C:\\p\\powershell.exe\" -Command 'cargo test -q'"), "cargo test -q");
        assert!(build_like("pnpm run build"));
        assert!(!build_like("git status"));
    }

    #[test]
    fn times() {
        assert_eq!(ts_ms("2026-12-10T10:00:00.250Z").map(|v| v % 1000), Some(250));
        assert_eq!(ts_ms("2026-12-10T10:00:00Z").map(|v| v % 1000), Some(0));
    }
}
