//! Claude Code `PermissionRequest` hook: hands the request to Lišta and prints Lišta's answer.
//!
//! Whatever goes wrong (Lišta not running, no answer in time, a malformed input), it prints nothing and
//! exits 0: Claude Code then asks as usual. It never allows anything on its own.
//!
//! Usage in ~/.claude/settings.json (the user adds it):
//!   "PermissionRequest": [{ "matcher": "", "hooks": [{ "type": "command",
//!       "command": "\"C:\\…\\lista-hook.exe\" --wait 120", "timeout": 130 }] }]

use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
use windows::Win32::System::Pipes::WaitNamedPipeW;

struct Pipe(HANDLE);
unsafe impl Send for Pipe {}
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn connect(name: &str) -> Option<Pipe> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    for attempt in 0..2 {
        // SECURITY_IDENTIFICATION: the pipe's server may identify this client but not act as it
        let h = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0),
                None,
            )
        };
        match h {
            Ok(h) => return Some(Pipe(h)),
            Err(_) if attempt == 0 => unsafe {
                // all instances busy for a moment: wait up to 2 s once
                if !WaitNamedPipeW(PCWSTR(wide.as_ptr()), 2000).as_bool() {
                    return None;
                }
            },
            Err(_) => return None,
        }
    }
    None
}

fn wait_arg() -> u64 {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == "--wait").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()).unwrap_or(120).clamp(5, 590)
}

/// `--debug`: names the step where it gave up, on stderr (never the request itself).
fn step(what: &str) {
    if std::env::args().any(|a| a == "--debug") {
        eprintln!("lista-hook: {what}");
    }
}

fn main() {
    let wait = wait_arg();
    let mut input = Vec::new();
    if std::io::stdin().take(lista::hookpipe::MAX_REQUEST as u64 + 1).read_to_end(&mut input).is_err() || input.len() > lista::hookpipe::MAX_REQUEST {
        step("input missing or too large");
        return;
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&input) else {
        step("input is not JSON");
        return;
    };
    if v["hook_event_name"].as_str() != Some("PermissionRequest") {
        step("not a PermissionRequest");
        return;
    }
    let Some(name) = lista::hookpipe::pipe_name() else {
        step("no user SID");
        return;
    };
    let Some(pipe) = connect(&name) else {
        step("Lišta is not listening");
        return;
    };
    if !lista::hookpipe::server_is_trusted(pipe.0) {
        step("the pipe is not Lišta's");
        return;
    }
    let mut msg = serde_json::to_vec(&v).unwrap_or_default();
    msg.push(b'\n');
    let mut written = 0u32;
    if unsafe { WriteFile(pipe.0, Some(&msg), Some(&mut written), None) }.is_err() || written as usize != msg.len() {
        step("could not send the request");
        return;
    }
    // the answer is read on its own thread, so the wait can end on time even when Lišta says nothing
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let pipe = pipe; // the whole handle wrapper moves here, not just its field
        let mut buf = [0u8; 16];
        let mut got = Vec::new();
        loop {
            let mut n = 0u32;
            if unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut n), None) }.is_err() || n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n as usize]);
            if got.contains(&b'\n') || got.len() > 64 {
                break;
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&got).trim().to_owned());
    });
    let Ok(answer) = rx.recv_timeout(Duration::from_secs(wait)) else {
        step("no answer in time");
        return;
    };
    step(&format!("answer: {answer}"));
    let decision = match answer.as_str() {
        "allow" => serde_json::json!({ "behavior": "allow" }),
        "deny" => serde_json::json!({ "behavior": "deny", "message": "Uživatel to zamítl v Liště." }),
        _ => return,
    };
    let out = serde_json::json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } });
    let mut so = std::io::stdout();
    let _ = writeln!(so, "{out}");
    let _ = so.flush();
}
