//! Lišta: usage limits of Claude Code, Codex and Antigravity, drawn inside the Windows taskbar.
//!
//! Taskbar embedding follows CodeZeno/Claude-Code-Usage-Monitor (MIT, Copyright (C) 2026 Code Zeno Pty Ltd):
//! a layered tool window re-parented into `Shell_TrayWnd`, anchored left of the notification area.
#![windows_subsystem = "windows"]

mod approvals;
mod hud;
mod live;
mod pill;
mod popup;
mod prehled;
mod settings;
mod toast;
mod ui;
mod uvod;

use lista::limits::{self, LimitError, Limits, Window as LimitWindow};
use lista::sessions::{self, Session};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

const WM_MOUSELEAVE: u32 = 0x02A3;

const WM_APP_DATA: u32 = WM_APP + 1;
const TIMER_WATCH: usize = 1;
/// Ctrl+Alt+L (settings.shortcut) on the control window.
const HOTKEY_ID: i32 = 1;
/// Puts the hotkey back after an AltGr+L went through to the app as a character.
const TIMER_HOTKEY_BACK: usize = 7;
const CMD_REFRESH: usize = 10;
const CMD_QUIT: usize = 11;
const CMD_BRAND: usize = 12;
const CMD_AGENTS: usize = 13;
const CMD_AUTOSTART: usize = 14;
const CMD_OVERVIEW: usize = 15;

// ---------- settings ----------

const WM_APP_SETTINGS: u32 = WM_APP + 2;

/// Every surface follows a settings change (called from settings::update, on any thread).
pub(crate) fn settings_changed() {
    unsafe {
        let _ = PostMessageW(Some(control()), WM_APP_SETTINGS, WPARAM(0), LPARAM(0));
    }
}

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("Lista");

/// Registers (or removes) this exe in the user's startup list. Called at every start, so the entry
/// follows the exe if it moves.
fn apply_autostart() {
    unsafe {
        if settings::get().autostart {
            let Ok(exe) = std::env::current_exe() else { return };
            let cmd: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain(std::iter::once(0)).collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, REG_SZ.0, Some(cmd.as_ptr() as *const _), (cmd.len() * 2) as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

/// Last good limits on disk, so a restart shows them at once and does not ask the services again too soon
/// (Claude answers 429 to frequent asking).
fn cache_path() -> Option<std::path::PathBuf> {
    settings::path().map(|p| p.with_file_name("limits.json"))
}

fn epoch(t: std::time::SystemTime) -> i64 {
    t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// After a 429, when a service may be asked again (epoch s); kept across restarts.
static RETRY_AT: Mutex<[i64; 3]> = Mutex::new([0; 3]);

fn load_cache(st: &mut [Provider]) {
    let Some(v) = cache_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
    let win = |w: &serde_json::Value| w["used_pct"].as_f64().map(|used_pct| LimitWindow { used_pct, resets_at: w["resets_at"].as_i64() });
    for (i, p) in st.iter_mut().enumerate() {
        let e = &v[p.name];
        RETRY_AT.lock().unwrap()[i] = e["retry_at"].as_i64().unwrap_or(0);
        let Some(at) = e["at"].as_i64().filter(|a| *a > 0) else { continue };
        let at = std::time::UNIX_EPOCH + Duration::from_secs(at as u64);
        if at > std::time::SystemTime::now() {
            continue;
        }
        p.last_ok = Some(Limits { short: win(&e["short"]), long: win(&e["long"]) });
        p.last_ok_at = Some(at);
    }
}

fn save_cache() {
    let Some(path) = cache_path() else { return };
    let win = |w: &Option<LimitWindow>| match w {
        Some(w) => serde_json::json!({ "used_pct": w.used_pct, "resets_at": w.resets_at }),
        None => serde_json::Value::Null,
    };
    let retry = *RETRY_AT.lock().unwrap();
    let mut out = serde_json::Map::new();
    for (i, p) in STATE.lock().unwrap().iter().enumerate() {
        let mut e = serde_json::json!({ "retry_at": retry[i] });
        if let (Some(l), Some(at)) = (&p.last_ok, p.last_ok_at) {
            e["at"] = epoch(at).into();
            e["short"] = win(&l.short);
            e["long"] = win(&l.long);
        }
        out.insert(p.name.into(), e);
    }
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, serde_json::Value::Object(out).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// How often a service is asked while all is well. Claude's usage service answers 429 to a second question
/// from the same sign-in within about a minute (seen 2026-12-10, with "Retry-After: 0"), and the Claude app
/// and restarts ask too: Claude every 2 min, the others every minute.
fn poll_every(idx: usize) -> Duration {
    Duration::from_secs(if idx == 0 { 120 } else { 60 })
}
/// Never ask one service twice within this, not even on a manual refresh.
const MIN_GAP: Duration = Duration::from_secs(65);
/// The longest wait: sign-in problems, and the ceiling for backing off.
const SLOWEST: Duration = Duration::from_secs(15 * 60);
/// First wait after a 429 ("ask less often"), doubling up to LIMITED_CAP.
const FIRST_LIMITED: Duration = Duration::from_secs(2 * 60);
const LIMITED_CAP: Duration = Duration::from_secs(5 * 60);
/// During a 429 the last values stay on screen as current until they are this old.
const LIMITED_SHOWS_FOR: Duration = Duration::from_secs(10 * 60);
const FIRST_RETRY: Duration = Duration::from_secs(30);
const SIGN_IN_CHECK: Duration = Duration::from_secs(30);

// ---------- shared state ----------

#[derive(Clone, Default)]
pub(crate) struct Provider {
    pub name: &'static str,
    /// Service colour for the optional "Barvy podle služby" look.
    pub brand: u32,
    pub last_ok: Option<Limits>,
    pub last_ok_at: Option<std::time::SystemTime>,
    pub error: Option<LimitError>,
}

pub(crate) static STATE: Mutex<Vec<Provider>> = Mutex::new(Vec::new());
/// Sessions running now or finished a moment ago, refreshed every few seconds.
pub(crate) static SESSIONS: Mutex<Vec<Session>> = Mutex::new(Vec::new());
const SESSIONS_EVERY: Duration = Duration::from_secs(4);
/// Hidden top-level window: owns timers and system broadcasts, which an embedded child never receives.
static CONTROL_RAW: AtomicIsize = AtomicIsize::new(0);
/// The strip inside the taskbar; 0 while Explorer has none for us.
static STRIP_RAW: AtomicIsize = AtomicIsize::new(0);
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static REFRESH: Mutex<Vec<mpsc::Sender<()>>> = Mutex::new(Vec::new());

/// With LISTA_DEBUG set: one line into %TEMP%\lista-debug.log (click tracing for tests; no content).
pub(crate) fn dbg(msg: &str) {
    if std::env::var_os("LISTA_DEBUG").is_none() {
        return;
    }
    let path = std::env::temp_dir().join("lista-debug.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "{} {msg}", ui::now_s());
    }
}

pub(crate) fn control() -> HWND {
    HWND(CONTROL_RAW.load(Ordering::Relaxed) as *mut _)
}

pub(crate) fn strip() -> Option<HWND> {
    let h = HWND(STRIP_RAW.load(Ordering::Relaxed) as *mut _);
    (!h.is_invalid() && unsafe { IsWindow(Some(h)) }.as_bool()).then_some(h)
}

fn fetch(idx: usize, agent: &ureq::Agent) -> Result<Limits, LimitError> {
    match idx {
        0 => limits::claude(agent),
        1 => limits::codex(agent),
        _ => limits::antigravity(agent),
    }
}

/// One loop per service, so one failing service never makes the others poll more often.
/// All well: `poll_every`. Temporary failure: 30 s, doubling up to 15 min. 429: 2 min, doubling up to 5 min.
/// Sign-in problem: wait until the sign-in file changes (checked every 30 s), else 15 min.
/// A manual refresh asks at once, but never sooner than MIN_GAP after the last question.
fn provider_loop(idx: usize, rx: mpsc::Receiver<()>) {
    use std::time::{Instant, SystemTime};
    let agent = limits::agent();
    let every = poll_every(idx);
    let mut fails = 0u32;
    let mut limits_hit = 0u32;
    // Values from the last run: their age stands in for the last question, so a restart does not ask too soon.
    let cached_age = STATE.lock().unwrap()[idx].last_ok_at.and_then(|t| SystemTime::now().duration_since(t).ok());
    let mut last_ask = cached_age.and_then(|a| Instant::now().checked_sub(a));
    let fresh_for = cached_age.filter(|a| *a < every).map(|a| every - a);
    let now = epoch(SystemTime::now());
    let paused_for = Some(RETRY_AT.lock().unwrap()[idx] - now).filter(|s| *s > 0).map(|s| Duration::from_secs((s as u64).min(LIMITED_CAP.as_secs())));
    let mut wait = fresh_for.max(paused_for).unwrap_or(Duration::ZERO);
    // Sign-in problem of Claude or Codex: the sign-in file as it was, to notice a fresh sign-in
    // (also one that creates the file).
    let mut sign_in = None;
    loop {
        let mut deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let step = if sign_in.is_some() { left.min(SIGN_IN_CHECK) } else { left };
            match rx.recv_timeout(step) {
                Ok(()) => {
                    let earliest = last_ask.map_or_else(Instant::now, |t| t + MIN_GAP);
                    deadline = deadline.min(earliest);
                    if earliest > Instant::now() {
                        // asked a moment ago: the pop-up stops "Aktualizuji…" and the next question follows soon
                        unsafe {
                            let _ = PostMessageW(Some(control()), WM_APP_DATA, WPARAM(0), LPARAM(0));
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if sign_in.as_ref().is_some_and(|s| limits::credential_signature(idx) != *s) {
                        break;
                    }
                }
            }
        }
        last_ask = Some(Instant::now());
        let r = fetch(idx, &agent);
        let ok = r.is_ok();
        let limited = matches!(r, Err(LimitError::Http(429)));
        limits_hit = if limited { limits_hit + 1 } else { 0 };
        let limited_wait = (FIRST_LIMITED * 2u32.saturating_pow(limits_hit.saturating_sub(1))).min(LIMITED_CAP);
        if ok || limited {
            RETRY_AT.lock().unwrap()[idx] = if limited { epoch(SystemTime::now()) + limited_wait.as_secs() as i64 } else { 0 };
        }
        sign_in = None;
        wait = match &r {
            Ok(_) => {
                fails = 0;
                every
            }
            Err(e) if e.is_auth() => {
                fails = 0;
                if idx < 2 {
                    sign_in = Some(limits::credential_signature(idx));
                }
                SLOWEST
            }
            Err(LimitError::Http(429)) => limited_wait,
            Err(_) => {
                fails += 1;
                (FIRST_RETRY * 2u32.saturating_pow(fails - 1)).min(SLOWEST)
            }
        };
        {
            let mut st = STATE.lock().unwrap();
            let p = &mut st[idx];
            // "Ask less often" with values of the last few minutes: they stay on screen as current.
            let recent = p.last_ok_at.and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|a| a < LIMITED_SHOWS_FOR);
            match r {
                Ok(l) => {
                    p.last_ok = Some(l);
                    p.last_ok_at = Some(SystemTime::now());
                    p.error = None;
                }
                Err(LimitError::Http(429)) if recent => p.error = None,
                Err(e) => p.error = Some(e),
            }
        }
        if ok || limited {
            save_cache();
        }
        unsafe {
            let _ = PostMessageW(Some(control()), WM_APP_DATA, WPARAM(0), LPARAM(0));
        }
    }
}

/// Reads the tools' session records; tells the UI only when something changed.
fn sessions_loop() {
    loop {
        let now = sessions::all();
        let changed = {
            let mut cur = SESSIONS.lock().unwrap();
            let changed = *cur != now;
            *cur = now;
            changed
        };
        if changed {
            unsafe {
                let _ = PostMessageW(Some(control()), WM_APP_DATA, WPARAM(0), LPARAM(0));
            }
        }
        std::thread::sleep(SESSIONS_EVERY);
    }
}

pub(crate) fn refresh_now() {
    for tx in REFRESH.lock().unwrap().iter() {
        let _ = tx.send(());
    }
}

// ---------- look ----------

#[derive(Clone, Copy)]
struct Palette {
    ink1: D2D1_COLOR_F,
    ink2: D2D1_COLOR_F,
    ink3: D2D1_COLOR_F,
    track: D2D1_COLOR_F,
    meter: D2D1_COLOR_F,
    warn: D2D1_COLOR_F,
    crit: D2D1_COLOR_F,
    hover: D2D1_COLOR_F,
    pressed: D2D1_COLOR_F,
    run: D2D1_COLOR_F,
    stale: D2D1_COLOR_F,
}

fn rgb(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: ((hex >> 16) & 255) as f32 / 255.0, g: ((hex >> 8) & 255) as f32 / 255.0, b: (hex & 255) as f32 / 255.0, a }
}

pub(crate) fn taskbar_is_light() -> bool {
    let mut v: u32 = 0;
    let mut sz = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut sz),
        )
    };
    r == ERROR_SUCCESS && v == 1
}

fn palette() -> Palette {
    // Values from the mockup (mockupy/index.html :root). Only the dark look is designed;
    // the light one keeps the text readable on a light taskbar.
    if taskbar_is_light() {
        Palette {
            ink1: rgb(0x1A1A1A, 1.0),
            ink2: rgb(0x5C5C5C, 1.0),
            ink3: rgb(0x767676, 1.0),
            track: rgb(0x000000, 0.12),
            meter: rgb(0x4A6BD6, 1.0),
            warn: rgb(0xB87400, 1.0),
            crit: rgb(0xC4372E, 1.0),
            hover: rgb(0x000000, 0.05),
            pressed: rgb(0x000000, 0.03),
            run: rgb(0x4A6BD6, 1.0),
            stale: rgb(0x8A8A8A, 1.0),
        }
    } else {
        Palette {
            ink1: rgb(0xFCFCFC, 1.0),
            ink2: rgb(0xA8A8A8, 1.0),
            ink3: rgb(0x8A8A8A, 1.0),
            track: rgb(0x2A2A2A, 1.0),
            meter: rgb(0x8FB0F0, 1.0),
            warn: rgb(0xF6A911, 1.0),
            crit: rgb(0xD4433A, 1.0),
            hover: rgb(0xFFFFFF, 0.06),
            pressed: rgb(0xFFFFFF, 0.04),
            run: rgb(0x8BAEFB, 1.0),
            stale: rgb(0x6E6E6E, 1.0),
        }
    }
}

// Strip geometry in device-independent pixels (mockup .v1-strip / .v1-cell).
const PAD: f32 = 8.0;
const CELL_W: f32 = 92.0;
const CELL_GAP: f32 = 10.0;
const STRIP_H: f32 = 40.0;
const CONTENT_H: f32 = 26.0; // 16 text row + 2 + 3 bar + 2 + 3 bar
const BADGE_W: f32 = 40.0; // mockup .v1-live-badge: 40 x 28, dot 8 + gap 6 + count 12/600
const BADGE_H: f32 = 28.0;

/// The services shown in the strip (switches "Služby" of the current look).
fn shown_services() -> Vec<usize> {
    let c = settings::get().chooser().clone();
    (0..3).filter(|i| c.services[*i]).collect()
}

fn strip_width_dip(n: usize) -> f32 {
    if pill::on_strip() {
        return pill::strip_width();
    }
    let mut w = 2.0 * pill::preview_ring() + PAD * 2.0 + n as f32 * CELL_W + n.saturating_sub(1) as f32 * CELL_GAP;
    if settings::get().chooser().agents {
        w += BADGE_W + if n > 0 { CELL_GAP } else { 0.0 };
    }
    w
}

/// Running agents (the mockup counts running and waiting; Lišta does not see waiting yet).
fn active_agents() -> usize {
    SESSIONS.lock().unwrap().iter().filter(|s| matches!(s.state, sessions::State::Working { .. })).count()
}

struct Gfx {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    scale: f32,
    name_fmt: IDWriteTextFormat,
    val_fmt: IDWriteTextFormat,
    round: ID2D1StrokeStyle,
}

thread_local! {
    static GFX: RefCell<Option<Gfx>> = const { RefCell::new(None) };
    static HOVER: Cell<bool> = const { Cell::new(false) };
    static PRESSED: Cell<bool> = const { Cell::new(false) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

fn text_format(dw: &IDWriteFactory, size: f32, weight: DWRITE_FONT_WEIGHT, trailing: bool) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let f = dw.CreateTextFormat(w!("Segoe UI Variable Small"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("cs-CZ"))?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        f.SetTextAlignment(if trailing { DWRITE_TEXT_ALIGNMENT_TRAILING } else { DWRITE_TEXT_ALIGNMENT_LEADING })?;
        Ok(f)
    }
}

fn make_gfx(scale: f32) -> windows::core::Result<Gfx> {
    unsafe {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, // a 400 px strip needs no GPU driver in memory
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = d2d.CreateDCRenderTarget(&props)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let name_fmt = text_format(&dw, 11.0 * scale, DWRITE_FONT_WEIGHT(500), false)?;
        let val_fmt = text_format(&dw, 12.0 * scale, DWRITE_FONT_WEIGHT_SEMI_BOLD, true)?;
        let round = d2d.CreateStrokeStyle(
            &D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            },
            None,
        )?;
        Ok(Gfx { d2d, dw, rt, scale, name_fmt, val_fmt, round })
    }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

fn fmt_pct(p: f64) -> String {
    format!("{}\u{00A0}%", p.round() as i64)
}

/// Draw the whole strip into a premultiplied BGRA bitmap and hand it to the layered window.
/// Repaints the strip as it is (hover changes and the like).
pub(crate) fn render_strip() {
    if let Some(h) = strip() {
        render(h);
    }
}

/// What the strip shows changed (its width may too): place and repaint it.
pub(crate) fn strip_changed() {
    ensure_strip(true);
}

thread_local! {
    static HOTKEY_ON: Cell<bool> = const { Cell::new(false) };
}

/// Registers Ctrl+Alt+L while the setting is on (mockup "Klávesová zkratka").
fn sync_hotkey() {
    let want = settings::get().shortcut;
    if want == HOTKEY_ON.get() {
        return;
    }
    unsafe {
        if want {
            // MOD_NOREPEAT: holding the keys toggles once
            let ok = RegisterHotKey(Some(control()), HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'L' as u32).is_ok();
            if !ok {
                dbg("Ctrl+Alt+L is taken by another app");
            }
            HOTKEY_ON.set(ok);
        } else {
            let _ = UnregisterHotKey(Some(control()), HOTKEY_ID);
            HOTKEY_ON.set(false);
        }
    }
}

/// AltGr is Ctrl+Alt on Windows: AltGr+L (right Alt, no left Alt) on a layout that types a character
/// there (Czech: Ł) is typing, not the shortcut.
fn altgr_types_l() -> bool {
    unsafe {
        let down = |vk: VIRTUAL_KEY| GetAsyncKeyState(vk.0 as i32) < 0;
        if !down(VK_RMENU) || down(VK_LMENU) {
            return false;
        }
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let hkl = GetKeyboardLayout(thread);
        let mut keys = [0u8; 256];
        for vk in [VK_CONTROL, VK_LCONTROL, VK_MENU, VK_RMENU] {
            keys[vk.0 as usize] = 0x80;
        }
        let mut buf = [0u16; 4];
        // flag 4: leave the keyboard state (dead keys) as it is
        ToUnicodeEx('L' as u32, MapVirtualKeyExW('L' as u32, MAPVK_VK_TO_VSC, Some(hkl)), &keys, &mut buf, 4, Some(hkl)) > 0
    }
}

/// Lets the AltGr+L the hotkey caught reach the app: off, send the key again, back on a moment later.
fn retype_l() {
    unsafe {
        let _ = UnregisterHotKey(Some(control()), HOTKEY_ID);
        HOTKEY_ON.set(false);
        let key = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY('L' as u16), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
        };
        SendInput(&[key(false), key(true)], std::mem::size_of::<INPUT>() as i32);
        SetTimer(Some(control()), TIMER_HOTKEY_BACK, 80, None);
    }
}

/// The main pop-up of the current look: the Limity flyout or the Pilulka card (strip click, Ctrl+Alt+L).
pub(crate) fn toggle_main() {
    let s = settings::get();
    if s.style.is_none() {
        uvod::focus();
    } else if s.style() == settings::Style::Pilulka {
        pill::toggle();
    } else if let Some(h) = strip() {
        popup::toggle(h);
    }
}

fn render(hwnd: HWND) {
    let state = STATE.lock().unwrap().clone();
    let Some(size) = client_size(hwnd) else { return };
    let (w, h) = (size.cx, size.cy);
    if w <= 0 || h <= 0 {
        return;
    }
    let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    if pill::on_strip() {
        pill::paint_strip(hwnd, w, h, scale);
        return;
    }
    GFX.with(|g| {
        let mut g = g.borrow_mut();
        if g.as_ref().map_or(true, |x| (x.scale - scale).abs() > 0.01) {
            *g = make_gfx(scale).ok();
        }
        let Some(gfx) = g.as_ref() else { return };
        if draw(gfx, hwnd, w, h, &state).is_err() {
            *g = None; // device lost or similar: rebuild on the next paint
        }
    });
}

fn draw(gfx: &Gfx, hwnd: HWND, w: i32, h: i32, state: &[Provider]) -> windows::core::Result<()> {
    let pal = palette();
    let s = gfx.scale;
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(mem, bmp.into());

        let result = (|| -> windows::core::Result<()> {
            gfx.rt.BindDC(mem, &RECT { left: 0, top: 0, right: w, bottom: h })?;
            gfx.rt.BeginDraw();
            gfx.rt.Clear(Some(&rgb(0, 0.0)));
            let brush = gfx.rt.CreateSolidColorBrush(&pal.ink1, None)?;
            let hf = h as f32;
            let wf = w as f32;

            // hover / pressed background (mockup: radius 6, 40 px tall)
            let bg_top = ((hf - STRIP_H * s) / 2.0).max(0.0);
            // first-run preview: the strip box inside a 2 px outline (#8FB0F0)
            let ring = (pill::preview_ring() * s).round();
            let bg = if PRESSED.get() { Some(pal.pressed) } else if HOVER.get() { Some(pal.hover) } else { None };
            if let Some(c) = bg {
                brush.SetColor(&c);
                gfx.rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: rect(ring, bg_top, wf - ring, (bg_top + STRIP_H * s).min(hf)), radiusX: 6.0 * s, radiusY: 6.0 * s },
                    &brush,
                );
            }
            if ring > 0.0 {
                brush.SetColor(&rgb(0x8FB0F0, 1.0));
                let (t0, b0) = ((bg_top - 3.0 * s).max(1.0 * s), (bg_top + STRIP_H * s + 3.0 * s).min(hf - 1.0 * s));
                gfx.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(1.0 * s, t0, wf - 1.0 * s, b0), radiusX: 8.0 * s, radiusY: 8.0 * s }, &brush, 2.0 * s, None);
            }

            let top = ((hf - CONTENT_H * s) / 2.0).round();
            let shown = shown_services();
            for (i, p) in shown.iter().filter_map(|k| state.get(*k)).enumerate() {
                let x0 = ring + ((PAD + i as f32 * (CELL_W + CELL_GAP)) * s).round();
                let x1 = x0 + CELL_W * s;
                draw_cell(gfx, &brush, &pal, p, x0, x1, top)?;
            }
            if settings::get().chooser().agents {
                let n = shown.len();
                let bx = ring + ((PAD + n as f32 * (CELL_W + CELL_GAP)) * s).round();
                draw_badge(gfx, &brush, &pal, active_agents(), bx, hf / 2.0)?;
            }
            gfx.rt.EndDraw(None, None)
        })();

        if result.is_ok() {
            // Fully transparent pixels would let clicks fall through to the taskbar.
            let px = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
            for p in px.iter_mut() {
                if *p >> 24 == 0 {
                    *p = 0x0100_0000;
                }
            }
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let sz = SIZE { cx: w, cy: h };
            let src = POINT { x: 0, y: 0 };
            let _ = UpdateLayeredWindow(hwnd, None, None, Some(&sz), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}

fn meter_color(pal: &Palette, p: &Provider, pct: f64) -> D2D1_COLOR_F {
    // Warning colours win over the service colour: they carry the state.
    if pct >= 95.0 {
        pal.crit
    } else if pct >= 80.0 {
        pal.warn
    } else if settings::get().brand_colors {
        rgb(p.brand, 1.0)
    } else {
        pal.meter
    }
}

fn draw_cell(gfx: &Gfx, brush: &ID2D1SolidColorBrush, pal: &Palette, p: &Provider, x0: f32, x1: f32, top: f32) -> windows::core::Result<()> {
    let s = gfx.scale;
    let rt = &gfx.rt;
    let stale = p.error.is_some();
    unsafe {
        // name
        brush.SetColor(&pal.ink2);
        let name: Vec<u16> = p.name.encode_utf16().collect();
        rt.DrawText(&name, &gfx.name_fmt, &rect(x0, top, x1, top + 16.0 * s), brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);

        let l = p.last_ok.clone().unwrap_or_default();
        let main = l.short.as_ref().or(l.long.as_ref()).map(|w| w.used_pct);
        let text = main.map(fmt_pct).unwrap_or_else(|| "—".into());
        let wide: Vec<u16> = text.encode_utf16().collect();
        brush.SetColor(if stale { &pal.ink3 } else { &pal.ink1 });
        let layout = gfx.dw.CreateTextLayout(&wide, &gfx.val_fmt, CELL_W * s, 16.0 * s)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut m)?;
        rt.DrawTextLayout(Vector2 { x: x0, y: top }, &layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);

        // warning triangle left of the value at 80 % and above (mockup ico.warn, 10 px, gap 2)
        if let Some(pct) = main.filter(|v| *v >= 80.0 && !stale) {
            let size = 10.0 * s;
            let right = x1 - m.width - 2.0 * s;
            let ix = right - size;
            let iy = top + (16.0 * s - size) / 2.0;
            let k = size / 16.0;
            let pt = |x: f32, y: f32| Vector2 { x: ix + x * k, y: iy + y * k };
            brush.SetColor(&if pct >= 95.0 { pal.crit } else { pal.warn });
            let sw = 1.5 * k;
            rt.DrawLine(pt(8.0, 2.2), pt(14.2, 13.0), brush, sw, &gfx.round);
            rt.DrawLine(pt(14.2, 13.0), pt(1.8, 13.0), brush, sw, &gfx.round);
            rt.DrawLine(pt(1.8, 13.0), pt(8.0, 2.2), brush, sw, &gfx.round);
            rt.DrawLine(pt(8.0, 6.5), pt(8.0, 9.5), brush, sw, &gfx.round);
            rt.FillEllipse(&D2D1_ELLIPSE { point: pt(8.0, 11.4), radiusX: 0.6 * k * 1.4, radiusY: 0.6 * k * 1.4 }, brush);
        }

        // meters: 5 h on top, week below; a window the service does not report stays empty space
        for (row, win) in [l.short.as_ref(), l.long.as_ref()].into_iter().enumerate() {
            let Some(LimitWindow { used_pct, .. }) = win else { continue };
            let y = top + (18.0 + row as f32 * 5.0) * s;
            let bh = (3.0 * s).round().max(2.0);
            let r = bh / 2.0;
            brush.SetColor(&pal.track);
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(x0, y, x1, y + bh), radiusX: r, radiusY: r }, brush);
            let fw = (x1 - x0) * (*used_pct as f32 / 100.0).clamp(0.0, 1.0);
            if fw > 0.0 {
                brush.SetColor(&if stale { pal.ink3 } else { meter_color(pal, p, *used_pct) });
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(x0, y, x0 + fw.max(bh), y + bh), radiusX: r, radiusY: r }, brush);
            }
        }
    }
    Ok(())
}

/// Dot and count of running agents, centred in a 40 x 28 box. With none running the dot is an empty ring,
/// as the pop-up's "žádná běžící relace" line.
fn draw_badge(gfx: &Gfx, brush: &ID2D1SolidColorBrush, pal: &Palette, n: usize, x0: f32, mid: f32) -> windows::core::Result<()> {
    let s = gfx.scale;
    let rt = &gfx.rt;
    unsafe {
        let text: Vec<u16> = n.to_string().encode_utf16().collect();
        let box_w = BADGE_W * s;
        let layout = gfx.dw.CreateTextLayout(&text, &gfx.val_fmt, box_w, BADGE_H * s)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut m)?;
        let dot = 8.0 * s;
        let content = dot + 6.0 * s + m.width;
        let start = x0 + (box_w - content) / 2.0;
        let c = Vector2 { x: start + dot / 2.0, y: mid };
        if !approvals::pending().is_empty() {
            // someone waits for the user's OK: amber (mockup sec. 6.6)
            brush.SetColor(&D2D1_COLOR_F { r: 246.0 / 255.0, g: 169.0 / 255.0, b: 17.0 / 255.0, a: 1.0 });
            rt.FillEllipse(&D2D1_ELLIPSE { point: c, radiusX: dot / 2.0, radiusY: dot / 2.0 }, brush);
        } else if n > 0 {
            brush.SetColor(&pal.run);
            rt.FillEllipse(&D2D1_ELLIPSE { point: c, radiusX: dot / 2.0, radiusY: dot / 2.0 }, brush);
        } else {
            brush.SetColor(&pal.stale);
            let sw = 1.5 * s;
            rt.DrawEllipse(&D2D1_ELLIPSE { point: c, radiusX: (dot - sw) / 2.0, radiusY: (dot - sw) / 2.0 }, brush, sw, None);
        }
        // val_fmt is right-aligned: place the layout so the text ends at the content's right edge
        brush.SetColor(&pal.ink1);
        rt.DrawTextLayout(Vector2 { x: start + content - box_w, y: mid - BADGE_H * s / 2.0 }, &layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
    }
    Ok(())
}

// ---------- taskbar placement ----------

pub(crate) fn tray() -> Option<HWND> {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok() }
}

fn client_size(hwnd: HWND) -> Option<SIZE> {
    let mut r = RECT::default();
    unsafe { GetClientRect(hwnd, &mut r).ok()? };
    Some(SIZE { cx: r.right - r.left, cy: r.bottom - r.top })
}

/// Target rectangle in taskbar client coordinates: right edge at the notification area, full taskbar height.
fn target_rect(tray: HWND, hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut tr = RECT::default();
        GetWindowRect(tray, &mut tr).ok()?;
        let scale = GetDpiForWindow(tray) as f32 / 96.0;
        let width = (strip_width_dip(shown_services().len()) * scale).round() as i32;
        let mut right = tr.right - (300.0 * scale) as i32;
        if let Ok(notify) = FindWindowExW(Some(tray), None, w!("TrayNotifyWnd"), PCWSTR::null()) {
            let mut nr = RECT::default();
            if GetWindowRect(notify, &mut nr).is_ok() && nr.left > tr.left {
                right = nr.left;
            }
        }
        let mut pts = [POINT { x: right - width, y: tr.top }, POINT { x: right, y: tr.bottom }];
        MapWindowPoints(None, Some(tray), &mut pts);
        let _ = hwnd;
        Some(RECT { left: pts[0].x, top: pts[0].y, right: pts[1].x, bottom: pts[1].y })
    }
}

pub(crate) fn embed(hwnd: HWND, tray: HWND) {
    unsafe {
        if GetParent(hwnd).ok() == Some(tray) {
            return;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let style = (style & !WS_POPUP.0) | WS_CHILD.0 | WS_CLIPSIBLINGS.0;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
        let ex = (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & !WS_EX_TOPMOST.0) | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
        if SetParent(hwnd, Some(tray)).is_ok() {
            // Windows 11: a layered child stays under the taskbar's composition visual until the flag is toggled.
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_LAYERED.0) as isize);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as isize);
        }
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Re-attach after an Explorer restart and follow the notification area when it moves.
fn place(hwnd: HWND, force_render: bool) {
    let Some(tray) = tray() else { return };
    embed(hwnd, tray);
    let Some(t) = target_rect(tray, hwnd) else { return };
    let mut cur = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut cur);
        let mut pts = [POINT { x: cur.left, y: cur.top }, POINT { x: cur.right, y: cur.bottom }];
        MapWindowPoints(None, Some(tray), &mut pts);
        let moved = pts[0].x != t.left || pts[0].y != t.top || pts[1].x != t.right || pts[1].y != t.bottom;
        if moved {
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), t.left, t.top, t.right - t.left, t.bottom - t.top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        if moved || force_render {
            render(hwnd);
        }
    }
}

// ---------- window ----------

fn quit() {
    QUITTING.store(true, Ordering::Relaxed);
    // A renewal of Claude Code's sign-in that already asked the service must reach its file first.
    limits::wait_for_renewal(Duration::from_secs(5));
    unsafe {
        match strip() {
            Some(h) => {
                let _ = DestroyWindow(h);
            }
            None => PostQuitMessage(0),
        }
    }
}

fn context_menu(_strip: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, CMD_OVERVIEW, w!("Otevřít přehled"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_REFRESH, w!("Obnovit teď"));
        let st = settings::get();
        let brand = if st.brand_colors { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | brand, CMD_BRAND, w!("Barvy podle služby"));
        let agents = if st.chooser().agents { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | agents, CMD_AGENTS, w!("Běžící agenti"));
        let auto = if st.autostart { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | auto, CMD_AUTOSTART, w!("Spouštět s Windows"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Ukončit Lištu"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // The hidden top-level window owns the menu: a child inside Explorer cannot take the foreground,
        // and without it the menu would not close on an outside click.
        let owner = control();
        let _ = SetForegroundWindow(owner);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, owner, None);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            CMD_OVERVIEW => {
                popup::close();
                prehled::open(prehled::View::Agenti);
            }
            CMD_REFRESH => refresh_now(),
            CMD_BRAND => settings::update(|s| s.brand_colors = !s.brand_colors),
            CMD_AGENTS => settings::update(|s| {
                let c = s.chooser_mut();
                c.agents = !c.agents;
            }),
            CMD_AUTOSTART => settings::update(|s| s.autostart = !s.autostart),
            CMD_QUIT => quit(),
            _ => {}
        }
    }
}

fn create_strip() -> Option<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            w!("ListaStrip"),
            w!("Lišta"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .ok()?;
        STRIP_RAW.store(h.0 as isize, Ordering::Relaxed);
        place(h, true);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        Some(h)
    }
}

/// Keep the strip alive: create it when missing (first start, Explorer restart), else follow the taskbar.
fn ensure_strip(force_render: bool) {
    if QUITTING.load(Ordering::Relaxed) || tray().is_none() {
        return;
    }
    match strip() {
        Some(h) => place(h, force_render),
        None => {
            create_strip();
        }
    }
}

extern "system" fn control_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg != 0 && msg == TASKBAR_CREATED.get() {
            // Explorer restarted. Our old strip went with its taskbar or is orphaned: start over.
            if let Some(h) = strip() {
                let _ = DestroyWindow(h);
            }
            ensure_strip(true);
            hud::update();
            return LRESULT(0);
        }
        match msg {
            WM_APP_DATA => {
                ensure_strip(true);
                popup::on_data();
                pill::refresh();
                toast::on_data();
                prehled::refresh();
                LRESULT(0)
            }
            live::WM_APP_ACTIVITY => {
                popup::on_activity();
                pill::refresh();
                prehled::refresh();
                LRESULT(0)
            }
            approvals::WM_APP_APPROVALS => {
                pill::update();
                ensure_strip(true);
                popup::on_activity();
                pill::refresh();
                toast::update();
                prehled::refresh();
                LRESULT(0)
            }
            prehled::WM_APP_OVERVIEW => {
                popup::close();
                prehled::open_index(wp.0);
                LRESULT(0)
            }
            live::WM_APP_SYS => {
                hud::tick();
                LRESULT(0)
            }
            WM_APP_SETTINGS => {
                apply_autostart();
                sync_hotkey();
                // a new look closes the other look's pop-up
                if settings::get().style() == settings::Style::Pilulka {
                    popup::close();
                } else {
                    pill::close();
                }
                pill::update();
                ensure_strip(true);
                popup::on_data();
                pill::refresh();
                hud::update();
                toast::update();
                prehled::refresh();
                LRESULT(0)
            }
            WM_HOTKEY if wp.0 as i32 == HOTKEY_ID => {
                if altgr_types_l() {
                    retype_l();
                } else {
                    // keyboard actions repeat often: the pop-up comes and goes without motion
                    ui::instantly(toggle_main);
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_HOTKEY_BACK => {
                let _ = KillTimer(Some(hwnd), TIMER_HOTKEY_BACK);
                sync_hotkey();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_WATCH => {
                ensure_strip(false);
                hud::taskbar_update(false);
                LRESULT(0)
            }
            WM_ENDSESSION => {
                // Windows signs out or shuts down: let a running renewal of Claude Code's sign-in save first.
                if wp.0 != 0 {
                    limits::wait_for_renewal(Duration::from_secs(5));
                }
                LRESULT(0)
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_THEMECHANGED => {
                ensure_strip(true);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            // A child of Explorer must answer these itself: DefWindowProc would forward them to the taskbar.
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_APPCOMMAND => LRESULT(0),
            _ if pill::on_strip() && pill::strip_msg(hwnd, msg, wp, lp).is_some() => LRESULT(0),
            WM_MOUSEMOVE => {
                if !HOVER.get() {
                    HOVER.set(true);
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                    render(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                HOVER.set(false);
                PRESSED.set(false);
                render(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                PRESSED.set(true);
                render(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                PRESSED.set(false);
                render(hwnd);
                toggle_main();
                LRESULT(0)
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                context_menu(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                if STRIP_RAW.load(Ordering::Relaxed) == hwnd.0 as isize {
                    STRIP_RAW.store(0, Ordering::Relaxed);
                }
                HOVER.set(false);
                PRESSED.set(false);
                // Destroyed with Explorer's taskbar: the control window brings it back. Quit only on request.
                if QUITTING.load(Ordering::Relaxed) {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn main() -> windows::core::Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _mutex = CreateMutexW(None, true, w!("Local\\Lista-single-instance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(());
        }

        settings::load();
        apply_autostart();
        // Claude orange, Codex blue, Antigravity turquoise
        *STATE.lock().unwrap() = [("Claude", 0xE07B53), ("Codex", 0x5B8DEF), ("Antigravity", 0x2EC4B6)]
            .into_iter()
            .map(|(name, brand)| Provider { name, brand, ..Default::default() })
            .collect();
        load_cache(&mut STATE.lock().unwrap());

        let inst = GetModuleHandleW(None)?;
        let cursor = LoadCursorW(None, IDC_ARROW)?;
        for (class, proc_) in [(w!("ListaStrip"), Some(wndproc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT)), (w!("ListaControl"), Some(control_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT))] {
            let wc = WNDCLASSW { lpfnWndProc: proc_, hInstance: inst.into(), lpszClassName: class, hCursor: cursor, ..Default::default() };
            RegisterClassW(&wc);
        }
        TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));

        // Never shown and never embedded, so it survives Explorer restarts and receives broadcasts.
        let ctl = CreateWindowExW(WS_EX_TOOLWINDOW, w!("ListaControl"), w!("Lišta"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst.into()), None)?;
        CONTROL_RAW.store(ctl.0 as isize, Ordering::Relaxed);
        SetTimer(Some(ctl), TIMER_WATCH, 2000, None);
        sync_hotkey();
        ensure_strip(true);
        hud::update();
        // first start: no look saved yet
        if settings::get().style.is_none() {
            uvod::show();
        }

        std::thread::spawn(sessions_loop);
        live::start();
        approvals::start();
        toast::start();
        for idx in 0..3 {
            let (tx, rx) = mpsc::channel();
            REFRESH.lock().unwrap().push(tx);
            std::thread::spawn(move || provider_loop(idx, rx));
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}
