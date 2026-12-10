//! Requests of agents waiting for the user's OK (Claude Code's PermissionRequest hook via `lista-hook.exe`).
//! Each request waits on its own thread until the user decides in Lišta, hands it back to the agent's own
//! prompt ("Přepnout"), or the hook gives up. Nothing is ever allowed without a click on "Povolit".

use lista::hookpipe::{pipe_name, OwnerOnly, MAX_REQUEST};
use lista::sessions::Agent;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Instant;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::*;

pub const WM_APP_APPROVALS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 5;

#[derive(Clone, Debug)]
pub struct Pending {
    pub id: u64,
    pub agent: Agent,
    /// The agent's session id (Claude Code session).
    pub session: String,
    pub project: String,
    pub cwd: String,
    pub branch: Option<String>,
    /// What it wants, for the title: "spustit příkaz", "upravit soubor", …
    pub what: &'static str,
    /// The command, file or tool shown in the monospace block: the whole command on one line (line breaks
    /// shown as ⏎), nothing left out.
    pub detail: String,
    /// False when `detail` had to be cut (a very long input): then it is never offered for "Povolit".
    pub complete: bool,
    /// The tool's name (Bash, Edit, …).
    pub tool: String,
    /// Epoch seconds.
    pub at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Deny,
    /// Back to the agent's own prompt.
    Release,
}

/// A decision taken, for the trace and the session rows.
#[derive(Clone, Debug)]
pub struct Decided {
    pub at_ms: i64,
    pub agent: Agent,
    pub session: String,
    pub project: String,
    pub branch: Option<String>,
    pub detail: String,
    pub allow: bool,
}

struct Waiting {
    p: Pending,
    /// The answer, and where to report whether it reached the hook.
    tx: mpsc::Sender<(Answer, mpsc::Sender<bool>)>,
}

/// Connections being served at once; more are turned away.
static LIVE: AtomicUsize = AtomicUsize::new(0);
const MAX_LIVE: usize = 32;

/// Tools whose request is a plain yes or no. Anything else (plan approval, questions) stays with the agent.
fn decidable(tool: &str) -> bool {
    matches!(tool, "Bash" | "PowerShell" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Read" | "WebFetch" | "WebSearch" | "Glob" | "Grep") || tool.starts_with("mcp__")
}

/// The places a request can be answered from. Each keeps its own "on screen since": a request that has
/// been in the card for a minute is still new when it appears in the capsule, under the pointer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Surface {
    Capsule,
    Card,
    Popup,
    Prehled,
}

thread_local! {
    /// Since when each request has been on screen, per surface, without a break (UI thread only).
    static SEEN: RefCell<HashMap<(Surface, u64), Instant>> = RefCell::new(HashMap::new());
    /// What the surface being painted has drawn so far in this paint.
    static FRAME: RefCell<HashMap<Surface, Vec<u64>>> = RefCell::new(HashMap::new());
}

/// A paint of `s` starts; call `seen` for every request it draws whole, then `frame_done`.
pub fn frame(s: Surface) {
    FRAME.with(|f| {
        if let Ok(mut f) = f.try_borrow_mut() {
            f.insert(s, Vec::new());
        }
    });
}

/// The request is on screen whole (its text readable, its buttons in view) in this paint of `s`.
pub fn seen(s: Surface, id: u64) {
    FRAME.with(|f| {
        if let Ok(mut f) = f.try_borrow_mut() {
            f.entry(s).or_default().push(id);
        }
    });
    SEEN.with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            m.entry((s, id)).or_insert_with(Instant::now);
        }
    });
}

/// The paint of `s` is done: a request it no longer drew starts from zero next time. `visible` false (the
/// window is behind others or minimized) forgets everything on it.
pub fn frame_done(s: Surface, visible: bool) {
    let drawn = FRAME.with(|f| f.try_borrow_mut().ok().and_then(|mut f| f.remove(&s))).unwrap_or_default();
    SEEN.with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            m.retain(|(sf, id), _| *sf != s || (visible && drawn.contains(id)));
        }
    });
}

/// `s` went off screen.
pub fn hidden(s: Surface) {
    SEEN.with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            m.retain(|(sf, _), _| *sf != s);
        }
    });
}

/// A click on `s` may answer the request only after it has been on `s` for 700 ms without a break, so a
/// click aimed at something that was there a moment ago does not land on it.
pub fn ripe(s: Surface, id: u64) -> bool {
    SEEN.with(|m| m.try_borrow().ok().and_then(|m| m.get(&(s, id)).map(|t| t.elapsed() >= Duration::from_millis(700))).unwrap_or(false))
}

static PENDING: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());
static DECIDED: Mutex<Vec<Decided>> = Mutex::new(Vec::new());
static NEXT: Mutex<u64> = Mutex::new(1);

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn notify() {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(crate::control()), WM_APP_APPROVALS, Default::default(), Default::default());
    }
}

/// Pending requests, oldest first.
pub fn pending() -> Vec<Pending> {
    PENDING.lock().unwrap().iter().map(|w| w.p.clone()).collect()
}

pub fn decided() -> Vec<Decided> {
    DECIDED.lock().unwrap().clone()
}

/// The pending request of a session, if any.
pub fn for_session(agent: Agent, session: &str) -> Option<Pending> {
    PENDING.lock().unwrap().iter().find(|w| w.p.agent == agent && !session.is_empty() && w.p.session == session).map(|w| w.p.clone())
}

/// The user's answer. Returns true only when it reached the hook; false when the request is gone (the agent
/// stopped waiting) or the answer could not be delivered. "Povolit" on an incomplete request is refused.
pub fn answer(id: u64, a: Answer) -> bool {
    let w = {
        let mut list = PENDING.lock().unwrap();
        let Some(i) = list.iter().position(|w| w.p.id == id) else { return false };
        if a == Answer::Allow && !list[i].p.complete {
            return false;
        }
        list.remove(i)
    };
    let (ack_tx, ack_rx) = mpsc::channel();
    let sent = w.tx.send((a, ack_tx)).is_ok() && ack_rx.recv_timeout(Duration::from_millis(800)).unwrap_or(false);
    if sent && a != Answer::Release {
        let mut d = DECIDED.lock().unwrap();
        d.push(Decided { at_ms: now_ms(), agent: w.p.agent, session: w.p.session.clone(), project: w.p.project.clone(), branch: w.p.branch.clone(), detail: w.p.detail.clone(), allow: a == Answer::Allow });
        if d.len() > 30 {
            d.remove(0);
        }
    }
    notify();
    sent
}

/// Characters that are not drawn as themselves in one line of text (or break it, or turn it around):
/// control characters, line and paragraph separators, invisible format characters.
fn hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(c as u32,
            0x00AD | 0x034F | 0x061C | 0x115F | 0x1160 | 0x17B4 | 0x17B5 | 0x180B..=0x180F | 0x200B..=0x200F
            | 0x2028..=0x202E | 0x2060..=0x206F | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFFB
            | 0x0600..=0x0605 | 0x06DD | 0x070F | 0x0890 | 0x0891 | 0x08E2 | 0x110BD | 0x110CD
            | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0000..=0xE0FFF)
}

/// The whole command on one line: line breaks become " ⏎ ", tabs spaces, hidden characters visible marks. Capped at 2000 characters
/// (then marked as cut); returns (text, complete).
fn one_line(t: &str) -> (String, bool) {
    // every character that would not show as itself (a lone CR, line separators, bidi overrides,
    // zero-width marks...) becomes a visible mark, so what is drawn is everything that runs
    let lines = t.replace("\r\n", "\n");
    let lines = lines.trim_matches([' ', '\n', '\t']);
    let mut flat = String::with_capacity(lines.len());
    for (i, l) in lines.split('\n').map(|l| l.trim_end_matches([' ', '\t'])).enumerate() {
        if i > 0 {
            flat.push_str(" \u{23CE} ");
        }
        for c in l.chars() {
            match c {
                '\t' => flat.push(' '),
                c if (c as u32) < 0x20 => flat.push(char::from_u32(0x2400 + c as u32).unwrap_or('\u{FFFD}')),
                '\u{7F}' => flat.push('\u{2421}'),
                c if hidden_char(c) => flat.push_str(&format!("\u{27E8}U+{:04X}\u{27E9}", c as u32)),
                c => flat.push(c),
            }
        }
    }
    let n = flat.chars().count();
    if n <= 2000 {
        (flat, true)
    } else {
        (format!("{}… (zkráceno)", flat.chars().take(2000).collect::<String>()), false)
    }
}

fn describe(tool: &str, input: &serde_json::Value, cwd: &str) -> (&'static str, String, bool) {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_owned();
    let rel = |p: String| {
        let base = std::path::Path::new(cwd);
        std::path::Path::new(&p).strip_prefix(base).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or(p)
    };
    let (what, text) = match tool {
        "Bash" | "PowerShell" => ("spustit příkaz", s("command")),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ("upravit soubor", rel(if s("file_path").is_empty() { s("notebook_path") } else { s("file_path") })),
        "Read" => ("číst soubor", rel(s("file_path"))),
        "WebFetch" => ("otevřít web", s("url")),
        "WebSearch" => ("hledat na webu", s("query")),
        "Glob" | "Grep" => ("hledat v souborech", s("pattern")),
        _ => ("použít nástroj", format!("{tool} {}", serde_json::to_string(input).unwrap_or_default())),
    };
    let (detail, complete) = one_line(&text);
    (what, detail, complete)
}

struct Pipe(HANDLE);
unsafe impl Send for Pipe {}
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            let _ = DisconnectNamedPipe(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Writes the answer line; true when the hook could take all of it.
fn reply(pipe: &Pipe, text: &str) -> bool {
    let line = format!("{text}\n");
    let mut n = 0u32;
    unsafe { WriteFile(pipe.0, Some(line.as_bytes()), Some(&mut n), None).is_ok() && n as usize == line.len() && FlushFileBuffers(pipe.0).is_ok() }
}

/// Reads one request line; None on anything odd, or when nothing comes within 5 s (a client that
/// connects and stays silent must not hold a thread).
fn read_request(pipe: &Pipe) -> Option<serde_json::Value> {
    let mut got = Vec::new();
    let mut buf = [0u8; 8192];
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        loop {
            let mut avail = 0u32;
            unsafe { PeekNamedPipe(pipe.0, None, 0, None, Some(&mut avail), None).ok()? };
            if avail > 0 {
                break;
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        let mut n = 0u32;
        unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut n), None).ok()? };
        if n == 0 {
            return None;
        }
        got.extend_from_slice(&buf[..n as usize]);
        if let Some(i) = got.iter().position(|b| *b == b'\n') {
            got.truncate(i);
            break;
        }
        if got.len() > MAX_REQUEST {
            return None;
        }
    }
    serde_json::from_slice(&got).ok()
}

/// Is the hook still connected? (It disconnects when the agent gives up waiting.)
fn alive(pipe: &Pipe) -> bool {
    let mut avail = 0u32;
    unsafe { PeekNamedPipe(pipe.0, None, 0, None, Some(&mut avail), None).is_ok() }
}

fn serve(pipe: Pipe) {
    let Some(v) = read_request(&pipe) else { return };
    if v["hook_event_name"].as_str() != Some("PermissionRequest") {
        return;
    }
    // switched off: hand it straight back, the agent asks as usual
    if !crate::settings::get().alerts.approve {
        reply(&pipe, "none");
        return;
    }
    let cwd = v["cwd"].as_str().unwrap_or("").to_owned();
    let tool = v["tool_name"].as_str().unwrap_or("").to_owned();
    if !decidable(&tool) {
        reply(&pipe, "none");
        return;
    }
    let (what, detail, complete) = describe(&tool, &v["tool_input"], &cwd);
    let project = std::path::Path::new(&cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| cwd.clone());
    let id = {
        let mut n = NEXT.lock().unwrap();
        *n += 1;
        *n
    };
    let (tx, rx) = mpsc::channel();
    let p = Pending {
        id,
        agent: Agent::Claude,
        session: v["session_id"].as_str().unwrap_or("").chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(64).collect(),
        branch: lista::sessions::git_branch(std::path::Path::new(&cwd)),
        project,
        cwd,
        what,
        detail,
        complete,
        tool,
        at: now_ms() / 1000,
    };
    PENDING.lock().unwrap().push(Waiting { p, tx });
    notify();
    let answer = loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(a) => break Some(a),
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !alive(&pipe) {
                    break None;
                }
            }
        }
    };
    match answer {
        Some((a, ack)) => {
            let word = match a {
                Answer::Allow => "allow",
                Answer::Deny => "deny",
                Answer::Release => "none",
            };
            let _ = ack.send(reply(&pipe, word));
        }
        None => {
            // the agent stopped waiting (answered in its own window, or timed out)
            let mut list = PENDING.lock().unwrap();
            let before = list.len();
            list.retain(|w| w.p.id != id);
            if list.len() != before {
                drop(list);
                notify();
            }
        }
    }
}

/// Starts listening. Without the pipe (another Lišta owns it) nothing happens: the hooks then talk to that one.
pub fn start() {
    std::thread::spawn(|| {
        let Some(name) = pipe_name() else { return };
        let Some(sec) = OwnerOnly::new() else { return };
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut first = true;
        loop {
            let open = PIPE_ACCESS_DUPLEX.0 | if first { windows::Win32::Storage::FileSystem::FILE_FLAG_FIRST_PIPE_INSTANCE.0 } else { 0 };
            let h = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(open),
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    4096,
                    65536,
                    0,
                    Some(&sec.attrs),
                )
            };
            if h.is_invalid() {
                if first {
                    return; // someone else holds the name: do not serve it
                }
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            first = false;
            let pipe = Pipe(h);
            let connected = unsafe { ConnectNamedPipe(pipe.0, None) }.is_ok() || windows::core::Error::from_thread().code() == ERROR_PIPE_CONNECTED.to_hresult();
            // a cap on connections served at once; past it (or if no thread can start) the pipe just closes
            if connected && LIVE.fetch_add(1, Ordering::SeqCst) < MAX_LIVE {
                let started = std::thread::Builder::new().spawn(move || {
                    serve(pipe);
                    LIVE.fetch_sub(1, Ordering::SeqCst);
                });
                if started.is_err() {
                    LIVE.fetch_sub(1, Ordering::SeqCst);
                }
            } else if connected {
                LIVE.fetch_sub(1, Ordering::SeqCst);
            }
        }
    });
}
