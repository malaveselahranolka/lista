//! Takes the user to a session: the chat in the Claude or Codex app through the app's own link,
//! otherwise the window that hosts the agent (a terminal, an editor, Antigravity).
//! Call it while Lišta's own window is in front: Windows lets only the foreground process hand the
//! foreground on.

use crate::sessions::Open;
use std::collections::HashMap;
use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Opens the session. False when nothing could be found to open.
pub fn open(target: &Open) -> bool {
    match target {
        Open::ClaudeApp(id) => link(&format!("claude://code/continue?session={id}")),
        Open::CodexApp(id) => link(&format!("codex://threads/{id}")),
        _ => window_for(target).is_some_and(focus),
    }
}

/// What a click would open, for checks: the app link, or the exe that owns the window. Opens nothing.
pub fn describe(target: &Open) -> String {
    match target {
        Open::ClaudeApp(_) => "odkaz claude://code/continue".into(),
        Open::CodexApp(_) => "odkaz codex://threads".into(),
        _ => match window_for(target) {
            Some(h) => {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
                format!("okno procesu {}", processes().get(&pid).map(|p| p.1.clone()).unwrap_or_default())
            }
            None => "nic k otevření".into(),
        },
    }
}

fn window_for(target: &Open) -> Option<HWND> {
    match target {
        Open::ClaudeApp(_) | Open::CodexApp(_) | Open::Nothing => None,
        Open::Process(pid) => host_window(*pid, &processes(), &windows_by_pid()),
        Open::Window { exe, project } => {
            let wins = windows_by_pid();
            let procs = processes();
            let mut found: Vec<(HWND, String)> = Vec::new();
            for (pid, (_, name)) in &procs {
                if name.eq_ignore_ascii_case(&format!("{exe}.exe")) {
                    if let Some(h) = host_window(*pid, &procs, &wins) {
                        if !found.iter().any(|(x, _)| *x == h) {
                            found.push((h, title(h)));
                        }
                    }
                }
            }
            // several windows: the one showing the project
            let p = project.to_lowercase();
            let pick = found.iter().find(|(_, t)| !p.is_empty() && t.to_lowercase().contains(&p)).or(found.first());
            pick.map(|(h, _)| *h)
        }
    }
}

fn link(url: &str) -> bool {
    unsafe {
        // the app that handles the link may take the foreground from us
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL).0 as isize > 32
    }
}

fn focus(h: HWND) -> bool {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h).as_bool()
    }
}

fn title(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// pid -> (parent pid, exe name)
fn processes() -> HashMap<u32, (u32, String)> {
    let mut out = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            out.insert(e.th32ProcessID, (e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len])));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// The visible top-level application windows, by owning process.
fn windows_by_pid() -> HashMap<u32, Vec<HWND>> {
    extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let map = &mut *(lp.0 as *mut HashMap<u32, Vec<HWND>>);
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            if IsWindowVisible(h).as_bool()
                && GetWindow(h, GW_OWNER).map_or(true, |o| o.0.is_null())
                && ex & WS_EX_TOOLWINDOW.0 == 0
                && cloaked == 0
                && GetWindowTextLengthW(h) > 0
            {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                map.entry(pid).or_default().push(h);
            }
            BOOL(1)
        }
    }
    let mut map: HashMap<u32, Vec<HWND>> = HashMap::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut map as *mut _ as isize));
    }
    map
}

/// The first window owned by the process or one of its ancestors: a CLI agent's terminal or editor.
fn host_window(pid: u32, procs: &HashMap<u32, (u32, String)>, wins: &HashMap<u32, Vec<HWND>>) -> Option<HWND> {
    let mut cur = pid;
    for _ in 0..10 {
        if let Some(h) = wins.get(&cur).and_then(|v| v.first()) {
            return Some(*h);
        }
        let (parent, _) = procs.get(&cur)?;
        if *parent == 0 || *parent == cur {
            return None;
        }
        cur = *parent;
    }
    None
}
