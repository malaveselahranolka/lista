//! Toasts above the strip (mockup sec. 3 and 6.3): an agent asks for approval, a limit is running out.
//! Both stand in the strip's column; the limit alert stacks above the approval toast. They never take
//! the focus and never show over the open pop-up or Přehled.

use crate::approvals::{self, Answer, Pending};
use crate::ui::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::collections::VecDeque;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_MOUSELEAVE: u32 = 0x02A3;
const W: f32 = 320.0;
const PX: f32 = 14.0;
const PY: f32 = 12.0;
const TINT: f32 = 0.55;
const APPROVAL: usize = 0;
const LIMIT: usize = 1;

const ID_CLOSE: u32 = 1;
const ID_ALLOW: u32 = 2;
const ID_DENY: u32 = 3;
const ID_SWITCH: u32 = 4;
const ID_LIMITS: u32 = 5;
const ID_DISMISS: u32 = 6;

const TIMER_HIDE: usize = 1;
const TIMER_TICK: usize = 2;
/// The limit alert waits this long after start, so it never jumps at the user while Lišta starts.
const ARM_MS: u32 = 6000;
const LIMIT_SHOW_MS: u32 = 8000;
const RESULT_MS: u32 = 1200;

#[derive(Clone)]
enum Content {
    None,
    Approval { p: Pending, result: Option<bool> },
    Limit { prov: usize, name: &'static str, weekly: bool, pct: f64, eta: Option<(i64, i64)>, resets_at: Option<i64> },
}

struct Toast {
    hwnd: HWND,
    glass: Rc<Glass>,
    shown: bool,
    epoch: u64,
    size: (i32, i32),
    hits: Vec<Hit>,
    ptr: Pointer,
    hovered: bool,
    content: Content,
    /// When it appeared: clicks in the first moments are ignored, so a click meant for the window under it
    /// cannot answer a request by accident.
    shown_at: std::time::Instant,
}

const CLICK_GUARD_MS: u128 = 700;

thread_local! {
    static TOASTS: RefCell<[Option<Toast>; 2]> = const { RefCell::new([None, None]) };
    /// Approvals whose toast the user closed (they stay pending, in the pop-up and Přehled).
    static DISMISSED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    /// Limit windows already announced: (service, weekly, reset time).
    static ALERTED: RefCell<Vec<(usize, bool, i64)>> = const { RefCell::new(Vec::new()) };
    static ARMED: Cell<bool> = const { Cell::new(false) };
    /// The limit alert was asked for from Upozornění: it stays over Přehled.
    static FORCED: Cell<bool> = const { Cell::new(false) };
    /// The request on the approval toast is shown whole (else "Povolit" becomes "Celý příkaz").
    static FULL: Cell<bool> = const { Cell::new(false) };
    static LIMIT_HWND: Cell<isize> = const { Cell::new(0) };
    /// Recent 5h-window readings per service, for the "at this pace" estimate.
    static HISTORY: RefCell<[VecDeque<(i64, f64)>; 3]> = RefCell::new([VecDeque::new(), VecDeque::new(), VecDeque::new()]);
}

fn now() -> i64 {
    now_s()
}

// ---------- when ----------

extern "system" fn arm_proc(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    ARMED.set(true);
    update();
}

extern "system" fn retry_proc(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    update();
}

/// At start: arms the limit alert.
pub fn start() {
    unsafe {
        SetTimer(None, 0, ARM_MS, Some(arm_proc));
    }
}

/// A panel closed: try again a moment later (mockup `retry()`, 400 ms).
pub fn retry_soon() {
    unsafe {
        SetTimer(None, 0, 400, Some(retry_proc));
    }
}

/// New limit data: remember the reading, then see whether an alert is due.
pub fn on_data() {
    let t = now();
    let state = crate::STATE.lock().unwrap().clone();
    HISTORY.with(|h| {
        let mut h = h.borrow_mut();
        for (i, p) in state.iter().enumerate().take(3) {
            if let Some(w) = p.last_ok.as_ref().and_then(|l| l.short.as_ref()) {
                let q = &mut h[i];
                if q.back().is_none_or(|(bt, _)| t - bt >= 30) {
                    q.push_back((t, w.used_pct));
                }
                while q.front().is_some_and(|(ft, _)| t - ft > 40 * 60) {
                    q.pop_front();
                }
            }
        }
    });
    update();
}

fn busy() -> bool {
    crate::popup::is_open() || crate::prehled::covers() || crate::pill::is_open()
}

/// Pilulka asks in the capsule itself (mockup sec. 6.4): no approval toast there. Same conditions as
/// pill::update, so a request is never left without a place to answer it.
fn capsule_asks() -> bool {
    let s = crate::settings::get();
    s.style.is_some() && s.style() == crate::settings::Style::Pilulka && s.chooser().agents
}

/// Minutes left at the pace of the last 30 minutes, with the clock time; None when it does not run out
/// before the reset, or the pace is not known yet.
pub(crate) fn eta(prov: usize, pct: f64, resets_at: Option<i64>) -> Option<(i64, i64)> {
    let t = now();
    let (t0, p0) = HISTORY.with(|h| h.borrow()[prov].iter().find(|(ht, _)| t - ht <= 30 * 60 + 60).copied())?;
    let span = (t - t0) as f64;
    if span < 10.0 * 60.0 || pct <= p0 {
        return None;
    }
    let secs = ((100.0 - pct).max(0.0) / ((pct - p0) / span)).round() as i64;
    let at = t + secs;
    if resets_at.is_some_and(|r| at >= r) {
        return None;
    }
    Some((secs, at))
}

fn due_limit() -> Option<Content> {
    let st = crate::settings::get();
    // LISTA_TEST_THRESHOLD: for trying the alert out without waiting for a real limit
    let threshold = std::env::var("LISTA_TEST_THRESHOLD").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(st.alerts.threshold as f64);
    let services = st.chooser().services;
    let state = crate::STATE.lock().unwrap().clone();
    for (i, p) in state.iter().enumerate().take(3) {
        if !services[i] {
            continue;
        }
        let Some(l) = p.last_ok.as_ref() else { continue };
        for (weekly, w) in [(false, l.short.as_ref()), (true, l.long.as_ref())] {
            if weekly && !st.alerts.weekly {
                continue;
            }
            let Some(w) = w else { continue };
            if w.used_pct < threshold {
                continue;
            }
            let reset = w.resets_at.unwrap_or(0);
            // a window's reset time drifts by seconds between readings: within half an hour it is the same window
            let seen = ALERTED.with(|a| a.borrow().iter().any(|(ai, aw, ar)| *ai == i && *aw == weekly && (ar - reset).abs() < 1800));
            if seen {
                continue;
            }
            let eta = if weekly || !st.alerts.eta { None } else { eta(i, w.used_pct, w.resets_at) };
            return Some(Content::Limit { prov: i, name: p.name, weekly, pct: w.used_pct, eta, resets_at: w.resets_at });
        }
    }
    None
}

/// "Vyzkoušet upozornění": the alert now, for the fullest window (threshold, once-per-window and the
/// open Přehled do not matter). Without any reading yet, a sample for Claude.
pub fn test_alert() {
    if shown(LIMIT) {
        return;
    }
    let state = crate::STATE.lock().unwrap().clone();
    let mut best: Option<(f64, Content)> = None;
    for (i, p) in state.iter().enumerate().take(3) {
        let Some(l) = p.last_ok.as_ref() else { continue };
        for (weekly, w) in [(false, l.short.as_ref()), (true, l.long.as_ref())] {
            let Some(w) = w else { continue };
            if best.as_ref().is_none_or(|b| w.used_pct > b.0) {
                let eta = if weekly { None } else { eta(i, w.used_pct, w.resets_at) };
                best = Some((w.used_pct, Content::Limit { prov: i, name: p.name, weekly, pct: w.used_pct, eta, resets_at: w.resets_at }));
            }
        }
    }
    let c = best.map(|b| b.1).unwrap_or(Content::Limit { prov: 0, name: "Claude", weekly: false, pct: 80.0, eta: None, resets_at: None });
    FORCED.set(true);
    show(LIMIT, c);
}

fn next_approval() -> Option<Pending> {
    if !crate::settings::get().alerts.approve {
        return None;
    }
    let pending = approvals::pending();
    // forget closed requests that are no longer waiting
    let dismissed = DISMISSED.with(|d| {
        let mut d = d.borrow_mut();
        d.retain(|id| pending.iter().any(|p| p.id == *id));
        d.clone()
    });
    pending.into_iter().find(|p| !dismissed.contains(&p.id))
}

fn shown(kind: usize) -> bool {
    TOASTS.with(|t| t.try_borrow().is_ok_and(|t| t[kind].as_ref().is_some_and(|x| x.shown)))
}

fn content(kind: usize) -> Content {
    TOASTS.with(|t| t.try_borrow().ok().and_then(|t| t[kind].as_ref().map(|x| x.content.clone())).unwrap_or(Content::None))
}

/// Follows approvals, limits, settings and the open panels.
pub fn update() {
    let busy = busy();
    // approval toast
    match content(APPROVAL) {
        Content::Approval { p, result } if shown(APPROVAL) => {
            if capsule_asks() && result.is_none() {
                hide(APPROVAL);
            } else if busy {
                // opening the pop-up or the card dismisses it (the request stays pending there); Přehled in
                // front only hides it for the while (Alt+Tab passes through Přehled)
                if result.is_none() && (crate::popup::is_open() || crate::pill::is_open()) {
                    DISMISSED.with(|d| d.borrow_mut().push(p.id));
                }
                hide(APPROVAL);
            } else if result.is_none() && !approvals::pending().iter().any(|x| x.id == p.id) {
                // answered elsewhere, or the agent stopped waiting
                hide(APPROVAL);
            }
        }
        _ => {
            if !busy && !shown(APPROVAL) && !capsule_asks() {
                if let Some(p) = next_approval() {
                    show(APPROVAL, Content::Approval { p, result: None });
                }
            }
        }
    }
    if shown(APPROVAL) {
        place(APPROVAL);
    }
    // limit alert
    if shown(LIMIT) {
        if busy && !FORCED.get() {
            hide(LIMIT);
        } else {
            place(LIMIT);
        }
    } else if !busy && ARMED.get() {
        if let Some(c) = due_limit() {
            if let Content::Limit { prov, weekly, resets_at, .. } = &c {
                ALERTED.with(|a| a.borrow_mut().push((*prov, *weekly, resets_at.unwrap_or(0))));
            }
            show(LIMIT, c);
        }
    }
}

// ---------- windows ----------
// Rule: no window call (SetWindowPos, ShowWindow, …) and no animation with a callback while TOASTS is
// borrowed. Those send messages back to toast_proc at once, and a second borrow would end the app.

/// The toast, borrowed for a moment; None while it is borrowed already (a re-entered window procedure).
fn with_toast<R>(kind: usize, f: impl FnOnce(&mut Toast) -> R) -> Option<R> {
    TOASTS.with(|t| t.try_borrow_mut().ok().and_then(|mut t| t[kind].as_mut().map(f)))
}

extern "system" fn toast_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let kind = if LIMIT_HWND.get() == h.0 as isize { LIMIT } else { APPROVAL };
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                windows::Win32::Graphics::Gdi::BeginPaint(h, &mut ps);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(h, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_TIMER if wp.0 == TIMER_HIDE => {
                let _ = KillTimer(Some(h), TIMER_HIDE);
                hide(kind);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_TICK => {
                if shown(kind) {
                    paint(kind);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp, scale_of(h));
                let r = with_toast(kind, |ts| {
                    let hit = hit_at(&ts.hits, x, y);
                    let changed = hit != ts.ptr.hover;
                    ts.ptr.hover = hit;
                    let first = !ts.hovered;
                    ts.hovered = true;
                    (changed, first)
                });
                let (changed, first) = r.unwrap_or((false, false));
                if first {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                    // the alert waits while the pointer is over it
                    if kind == LIMIT {
                        let _ = KillTimer(Some(h), TIMER_HIDE);
                    }
                }
                if changed {
                    paint(kind);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with_toast(kind, |ts| {
                    ts.hovered = false;
                    ts.ptr = Pointer::default();
                });
                if kind == LIMIT && shown(LIMIT) {
                    SetTimer(Some(h), TIMER_HIDE, LIMIT_SHOW_MS, None);
                }
                paint(kind);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp, scale_of(h));
                // a press in the first 700 ms does not count (it was aimed at what was there before)
                let r = with_toast(kind, |ts| {
                    ts.ptr.pressed = if ts.shown_at.elapsed().as_millis() >= CLICK_GUARD_MS { hit_at(&ts.hits, x, y) } else { 0 };
                    (ts.ptr.pressed, ts.hits.len())
                });
                crate::dbg(&format!("toast down kind={kind} at {x:.0},{y:.0} -> {r:?}"));
                paint(kind);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp, scale_of(h));
                let action = with_toast(kind, |ts| {
                    let hit = hit_at(&ts.hits, x, y);
                    let settled = ts.shown_at.elapsed().as_millis() >= CLICK_GUARD_MS;
                    let a = if hit != 0 && hit == ts.ptr.pressed && ts.shown && settled { hit } else { 0 };
                    ts.ptr.pressed = 0;
                    a
                })
                .unwrap_or(0);
                crate::dbg(&format!("toast up kind={kind} at {x:.0},{y:.0} -> action {action}"));
                paint(kind);
                if action != 0 {
                    act(kind, action);
                }
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                let on = with_toast(kind, |ts| ts.ptr.hover != 0).unwrap_or(false);
                if let Ok(c) = LoadCursorW(None, if on { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

fn act(kind: usize, id: u32) {
    match (content(kind), id) {
        (Content::Approval { p, result: None }, ID_ALLOW) if !FULL.get() => {
            // not shown whole: open it in Přehled, where the whole command is visible
            DISMISSED.with(|d| d.borrow_mut().push(p.id));
            hide(APPROVAL);
            crate::prehled::open(crate::prehled::View::Schvaleni);
        }
        (Content::Approval { p, result: None }, ID_ALLOW | ID_DENY) => {
            let allow = id == ID_ALLOW;
            if approvals::answer(p.id, if allow { Answer::Allow } else { Answer::Deny }) {
                set_content(APPROVAL, Content::Approval { p, result: Some(allow) });
                paint(APPROVAL);
                if let Some(h) = hwnd(APPROVAL) {
                    unsafe {
                        SetTimer(Some(h), TIMER_HIDE, RESULT_MS, None);
                    }
                }
            } else {
                hide(APPROVAL);
            }
        }
        (Content::Approval { p, result: None }, ID_SWITCH) => {
            // back to the agent: it asks in its own window, Lišta steps aside
            approvals::answer(p.id, Answer::Release);
            hide(APPROVAL);
            let target = crate::SESSIONS.lock().unwrap().iter().find(|s| s.agent == p.agent && s.id == p.session).map(|s| s.open.clone());
            if let Some(open) = target {
                lista::jump::open(&open);
            }
        }
        (Content::Approval { p, result: None }, ID_CLOSE) => {
            DISMISSED.with(|d| d.borrow_mut().push(p.id));
            hide(APPROVAL);
        }
        (Content::Limit { .. }, ID_LIMITS) => {
            hide(LIMIT);
            crate::prehled::open(crate::prehled::View::Limity);
        }
        (Content::Limit { .. }, ID_DISMISS) => hide(LIMIT),
        _ => {}
    }
}

fn hwnd(kind: usize) -> Option<HWND> {
    with_toast(kind, |ts| ts.hwnd)
}

fn set_content(kind: usize, c: Content) {
    with_toast(kind, |ts| ts.content = c);
}

fn scale_of(h: HWND) -> f32 {
    unsafe { GetDpiForWindow(h) as f32 / 96.0 }.max(1.0)
}

fn ensure(kind: usize) -> bool {
    match TOASTS.with(|t| t.try_borrow().map(|t| t[kind].is_some())) {
        Ok(true) => return true,
        Ok(false) => {}
        Err(_) => return false,
    }
    let class = if kind == LIMIT { w!("ListaLimitAlert") } else { w!("ListaApprovalToast") };
    let title = if kind == LIMIT { w!("Lišta: limit") } else { w!("Lišta: schválení") };
    let Some(h) = glass_window(class, title, Some(toast_proc)) else { return false };
    if kind == LIMIT {
        LIMIT_HWND.set(h.0 as isize);
    }
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 | WS_EX_NOACTIVATE.0;
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex as isize);
    }
    match Glass::new(h) {
        Ok(glass) => {
            let toast = Toast { hwnd: h, glass: Rc::new(glass), shown: false, epoch: 0, size: (0, 0), hits: Vec::new(), ptr: Pointer::default(), hovered: false, content: Content::None, shown_at: std::time::Instant::now() };
            TOASTS.with(|t| t.borrow_mut()[kind] = Some(toast));
            true
        }
        Err(_) => unsafe {
            let _ = DestroyWindow(h);
            false
        },
    }
}

fn height(c: &Content) -> f32 {
    match c {
        // head 24, title 8+18+6, command 36, actions 10+28
        Content::Approval { .. } => PY + 24.0 + 8.0 + 18.0 + 6.0 + 36.0 + 10.0 + 28.0 + PY,
        // head 18, title 8+18+6, meter 2+4, body 8+lines, actions 10+28
        Content::Limit { eta, .. } => PY + 18.0 + 8.0 + 18.0 + 6.0 + 6.0 + 8.0 + if eta.is_some() { 32.0 } else { 16.0 } + 10.0 + 28.0 + PY,
        Content::None => 0.0,
    }
}

fn place(kind: usize) {
    let Some(tray) = crate::tray() else { return };
    let Some((h, c, size)) = with_toast(kind, |ts| (ts.hwnd, ts.content.clone(), ts.size)) else { return };
    let s = scale_of(tray);
    let mut tr = RECT::default();
    unsafe {
        let _ = GetWindowRect(tray, &mut tr);
    }
    let right = crate::strip()
        .map(|st| {
            let mut r = RECT::default();
            unsafe {
                let _ = GetWindowRect(st, &mut r);
            }
            r.right
        })
        .unwrap_or(tr.right - (212.0 * s) as i32);
    // bottom 56 px, or 94 above the "Nad lištou" bar
    let mut bottom = tr.top - (8.0 * s).round() as i32 - if crate::hud::bar_reserved() { (38.0 * s).round() as i32 } else { 0 };
    if kind == LIMIT && shown(APPROVAL) {
        let ah = with_toast(APPROVAL, |ts| ts.size.1).unwrap_or(0);
        bottom -= ah + (8.0 * s).round() as i32;
    }
    let (w, ht) = ((W * s).round() as i32, (height(&c) * s).round() as i32);
    unsafe {
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), right - w, bottom - ht, w, ht, SWP_NOACTIVATE);
    }
    if size != (w, ht) {
        with_toast(kind, |ts| {
            ts.size = (w, ht);
            if let Some(g) = Rc::get_mut(&mut ts.glass) {
                let _ = g.layout(w, ht, 10.0 * s, TINT);
            }
        });
    }
}

fn paint(kind: usize) {
    with_toast(kind, |ts| {
        let s = scale_of(ts.hwnd);
        let c = ts.content.clone();
        ts.hits = ts.glass.draw(s, ts.ptr, |p| match &c {
            Content::Approval { p: a, result } => draw_approval(p, a, *result),
            Content::Limit { prov, name, weekly, pct, eta, resets_at } => draw_limit(p, *prov, name, *weekly, *pct, *eta, *resets_at),
            Content::None => {}
        });
    });
}

fn show(kind: usize, c: Content) {
    if !ensure(kind) {
        return;
    }
    with_toast(kind, |ts| {
        ts.content = c;
        ts.epoch += 1;
        ts.shown = true;
        ts.shown_at = std::time::Instant::now();
        ts.hovered = false;
        ts.ptr = Pointer::default();
    });
    place(kind);
    paint(kind);
    let Some((h, g)) = with_toast(kind, |ts| (ts.hwnd, ts.glass.clone())) else { return };
    let s = scale_of(h);
    g.closed_pose(&TOAST_MOTION, s);
    unsafe {
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        SetTimer(Some(h), TIMER_TICK, 5000, None);
        if kind == LIMIT {
            SetTimer(Some(h), TIMER_HIDE, LIMIT_SHOW_MS, None);
        }
    }
    g.animate(true, &TOAST_MOTION, s, None);
    if kind == APPROVAL && shown(LIMIT) {
        place(LIMIT);
    }
}

fn hidden(ticket: u64) {
    let kind = (ticket & 1) as usize;
    let h = with_toast(kind, |ts| {
        (ts.epoch == ticket >> 1 && !ts.shown).then(|| {
            ts.content = Content::None;
            ts.hwnd
        })
    })
    .flatten();
    if let Some(h) = h {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
        // the next request in line
        if kind == APPROVAL {
            update();
        }
    }
}

fn hide(kind: usize) {
    let go = with_toast(kind, |ts| {
        ts.shown.then(|| {
            ts.epoch += 1;
            ts.shown = false;
            (ts.hwnd, ts.glass.clone(), ts.epoch << 1 | kind as u64)
        })
    })
    .flatten();
    let Some((h, g, ticket)) = go else { return };
    unsafe {
        let _ = KillTimer(Some(h), TIMER_HIDE);
        let _ = KillTimer(Some(h), TIMER_TICK);
    }
    if kind == LIMIT {
        FORCED.set(false);
    }
    g.animate(false, &TOAST_MOTION, scale_of(h), Some((hidden, ticket)));
    if kind == APPROVAL && shown(LIMIT) {
        place(LIMIT);
    }
}

// ---------- drawing ----------

fn tile_key(agent: lista::sessions::Agent) -> &'static str {
    match agent {
        lista::sessions::Agent::Claude => "claude",
        lista::sessions::Agent::Codex => "codex",
        lista::sessions::Agent::Antigravity => "antigravity",
    }
}

fn agent_name(agent: lista::sessions::Agent) -> &'static str {
    match agent {
        lista::sessions::Agent::Claude => "Claude",
        lista::sessions::Agent::Codex => "Codex",
        lista::sessions::Agent::Antigravity => "Antigravity",
    }
}

fn when(at: i64) -> String {
    let age = now() - at;
    if age < 60 {
        "teď".into()
    } else {
        ago(age)
    }
}

fn head(p: &P, tile: &str, name: &str, when: &str, top: f32) {
    p.tile(tile, PX, top + 1.0, 16.0);
    let nw = p.text(name, 13.0, 600.0, 18.0, PX + 16.0 + 8.0, top, 160.0, INK1, Align::Left);
    p.text(when, 12.0, 400.0, 16.0, PX + 16.0 + 8.0 + nw + 6.0, top + 1.0, 100.0, INK3, Align::Left);
}

fn draw_approval(p: &P, a: &Pending, result: Option<bool>) {
    p.hline(10.0, 0.0, W - 20.0, 0.07);
    head(p, tile_key(a.agent), agent_name(a.agent), &when(a.at), PY + 3.0);
    p.icon_button(ID_CLOSE, W - PX - 24.0 + 4.0, PY, 24.0, "close", 14.0);
    let mut y = PY + 24.0 + 8.0;
    p.text(&format!("{} chce {}", a.project, a.what), 13.0, 500.0, 18.0, PX, y, W - 2.0 * PX, INK1, Align::Left);
    y += 18.0 + 6.0;
    p.rrect(PX, y, W - 2.0 * PX, 36.0, 6.0, 0x000000, 0.35);
    p.rrect_line(PX, y, W - 2.0 * PX, 36.0, 6.0, LINE, 1.0);
    p.mono(&a.detail, 13.0, 18.0, PX + 10.0, y + 9.0, W - 2.0 * PX - 20.0, INK1);
    let full = a.complete && p.mono_fits(&a.detail, 13.0, W - 2.0 * PX - 20.0);
    FULL.set(full);
    y += 36.0 + 10.0;
    match result {
        None => {
            let mut x = PX;
            x += p.button(ID_ALLOW, x, y, if full { "Povolit" } else { "Celý příkaz" }, Btn::Primary, true, None, false) + 8.0;
            x += p.button(ID_DENY, x, y, "Zamítnout", Btn::Secondary, true, None, false) + 8.0;
            p.button(ID_SWITCH, x, y, "Přepnout", Btn::Secondary, true, None, false);
        }
        Some(allow) => {
            p.dot(PX, y + 14.0, if allow { RUN } else { WARN }, false);
            let text = if allow { format!("Povoleno — {} pokračuje", a.project) } else { format!("Zamítnuto — {} čeká na pokyn", a.project) };
            p.text(&text, 13.0, 400.0, 18.0, PX + 8.0 + 8.0, y + 5.0, W - 2.0 * PX - 16.0, INK2, Align::Left);
        }
    }
}

fn limit_minutes(secs: i64) -> String {
    let m = (secs + 59) / 60;
    if m < 60 {
        format!("~{m}\u{00A0}min")
    } else {
        format!("~{}\u{00A0}h {:02}\u{00A0}min", m / 60, m % 60)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_limit(p: &P, prov: usize, name: &str, weekly: bool, pct: f64, eta: Option<(i64, i64)>, resets_at: Option<i64>) {
    p.hline(10.0, 0.0, W - 20.0, 0.07);
    head(p, ["claude", "codex", "antigravity"][prov.min(2)], name, "teď", PY);
    let mut y = PY + 18.0 + 8.0;
    let what = if weekly { "Týdenní okno je na " } else { "5h okno je na " };
    p.text(&format!("{what}{}", fmt_pct(pct)), 13.0, 500.0, 18.0, PX, y, W - 2.0 * PX, INK1, Align::Left);
    y += 18.0 + 6.0 + 2.0;
    p.meter(PX, y, W - 2.0 * PX, pct, meter_color(pct));
    y += 4.0 + 8.0;
    if let Some((secs, at)) = eta {
        p.text(&format!("Při tomhle tempu dojde za {}, v\u{00A0}{}.", limit_minutes(secs), hm(at)), 12.0, 400.0, 16.0, PX, y, W - 2.0 * PX, INK2, Align::Left);
        y += 16.0;
    }
    let reset = match resets_at {
        Some(r) if weekly => format!("Reset {}.", on_day(r)),
        Some(r) => format!("Reset {}.", in_time(r - now())),
        None => String::new(),
    };
    p.text(&reset, 12.0, 400.0, 16.0, PX, y, W - 2.0 * PX, INK2, Align::Left);
    y += 16.0 + 10.0;
    let x = PX + p.button(ID_LIMITS, PX, y, "Zobrazit limity", Btn::Primary, true, None, false) + 8.0;
    p.button(ID_DISMISS, x, y, "Zavřít", Btn::Secondary, true, None, false);
}
