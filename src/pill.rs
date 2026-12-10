//! Pilulka (mockup variant 2): the capsule in the taskbar strip and the card it opens.
//! The capsule paints into the strip window: main.rs hands it the strip's mouse and timer messages while
//! this look is on. The card is its own glass window that grows out of the capsule's corner.
//! Sizes, fonts and colours come from the mockup's CSS (.v2-capsule, .v2-card).

use crate::approvals::{self, Answer, Pending};
use crate::settings::{self, Style};
use crate::ui::*;
use crate::{Provider, SESSIONS, STATE};
use lista::activity::{Day, Run};
use lista::limits::Window as LimitWindow;
use lista::sessions::{Open, Session, State};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_MOUSELEAVE: u32 = 0x02A3;

// ---------- capsule (DIP, mockup .v2-capsule) ----------
const CAP_H: f32 = 36.0;
/// Fixed width of the default combination (agents + Claude only); otherwise the content's width.
const CAP_W: f32 = 336.0;
/// Width while it asks for an approval (.v2-capsule.is-popup).
const CAP_ASK_W: f32 = 388.0;
const TEXT_MAX: f32 = 150.0;
/// First-run preview: a 2 px outline 3 px around the strip.
pub const RING: f32 = 5.0;
const ANCHOR: f32 = 40.0;
/// How long a decision stays in the capsule before it folds back (mockup 1200 ms).
const RESULT_MS: u32 = 1200;

const C_TRIGGER: u32 = 1;
const C_OPEN: u32 = 2;
const C_DENY: u32 = 3;
const C_ALLOW: u32 = 4;

pub const TIMER_TICK: usize = 41;
pub const TIMER_FOLD: usize = 42;

/// Series colours of the token breakdown (mockup --s1 … --s4).
const SERIES: [u32; 4] = [0x8BAEFB, 0xD2E5FB, 0x36A89F, 0x4A6BD6];
const PARTS: [&str; 4] = ["Vstup", "Výstup", "Zápis do cache", "Čtení z cache"];

/// The request the capsule asks about.
#[derive(Clone)]
struct Ask {
    p: Pending,
    /// Some(allowed) once answered: shown for RESULT_MS, then the capsule folds back.
    result: Option<bool>,
}

thread_local! {
    static CAP_PTR: Cell<Pointer> = const { Cell::new(Pointer { hover: 0, pressed: 0, focus: 0 }) };
    static CAP_HITS: RefCell<Vec<Hit>> = const { RefCell::new(Vec::new()) };
    static CAP_TRACKING: Cell<bool> = const { Cell::new(false) };
    /// The request shown when the button went down (a click counts only on that same request).
    static CAP_PRESS_AP: Cell<Option<u64>> = const { Cell::new(None) };
    static ASK: RefCell<Option<Ask>> = const { RefCell::new(None) };
    /// Whether "Povolit" was offered for the shown request (complete and shown whole).
    static ASK_FULL: Cell<bool> = const { Cell::new(false) };
    /// Requests the capsule no longer asks about (the card or Přehled was opened over them).
    static DISMISSED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static TICKING: Cell<bool> = const { Cell::new(false) };
    /// The strip window the capsule's timers were set on.
    static TIMER_HWND: Cell<isize> = const { Cell::new(0) };
}

/// The strip shows the capsule (or, before the first choice, the bare app mark).
pub fn on_strip() -> bool {
    let s = settings::get();
    s.undecided() || s.style() == Style::Pilulka
}

fn ring_of(s: &settings::Settings) -> f32 {
    if s.style.is_none() && settings::preview().is_some() {
        RING
    } else {
        0.0
    }
}

/// Room around the strip for the first-run preview outline (DIP).
pub fn preview_ring() -> f32 {
    ring_of(&settings::get())
}

fn asking() -> Option<Ask> {
    ASK.with(|a| a.try_borrow().ok().and_then(|a| a.clone()))
}

// ---------- capsule content ----------

struct Shown {
    name: String,
    action: String,
    since: Option<i64>,
}

enum Item {
    Bars,
    Text { name: String, action: String, idle: bool },
    Timer(String),
    Chip(String),
    Div,
    Limit { label: &'static str, val: String, warn: Option<u32>, stale: bool },
}

/// The session the capsule follows: the running one with the latest activity, else the latest finished.
fn shown_session(sessions: &[Session], day: &Day) -> Option<Shown> {
    let last = |s: &Session| day.run(s.agent, &s.id).map(|r| r.last).unwrap_or(0);
    let pick = sessions.iter().filter(|s| matches!(s.state, State::Working { .. })).max_by_key(|s| last(s)).or_else(|| {
        sessions.iter().filter(|s| matches!(s.state, State::Done { .. })).max_by_key(|s| match s.state {
            State::Done { at } => at,
            _ => 0,
        })
    })?;
    let run = day.run(pick.agent, &pick.id);
    let (action, since) = match pick.state {
        State::Working { since } => (run.and_then(|r| r.action.as_ref()).map(|a| a.text()).unwrap_or_else(|| "Pracuje".into()), Some(since)),
        State::Done { .. } => ("Hotovo".into(), None),
    };
    Some(Shown { name: pick.project.clone(), action, since })
}

fn main_pct(p: &Provider) -> Option<f64> {
    let l = p.last_ok.as_ref()?;
    l.short.as_ref().or(l.long.as_ref()).map(|w| w.used_pct)
}

fn items(s: &settings::Settings) -> Vec<Item> {
    let c = s.chooser();
    let mut v = Vec::new();
    if c.agents {
        let sessions = SESSIONS.lock().unwrap().clone();
        let day = crate::live::day();
        match shown_session(&sessions, &day) {
            Some(sh) => {
                v.push(Item::Bars);
                v.push(Item::Text { name: sh.name, action: format!(" {}", sh.action), idle: false });
                if let Some(t) = sh.since {
                    v.push(Item::Timer(clock(now_s() - t)));
                }
            }
            None => {
                v.push(Item::Bars);
                v.push(Item::Text { name: String::new(), action: "Nic neběží".into(), idle: true });
            }
        }
        let waiting = approvals::pending().len();
        if waiting > 0 {
            v.push(Item::Chip(waiting_text(waiting)));
        }
    }
    let provs = STATE.lock().unwrap().clone();
    for (i, p) in provs.iter().enumerate().filter(|(i, _)| c.services.get(*i).copied().unwrap_or(false)) {
        if !v.is_empty() {
            v.push(Item::Div);
        }
        let pct = main_pct(p);
        let stale = p.error.is_some();
        let warn = pct.filter(|x| *x >= 80.0 && !stale).map(|x| if x >= 95.0 { CRIT } else { WARN });
        let _ = i;
        v.push(Item::Limit { label: p.name, val: pct.map(fmt_pct).unwrap_or_else(|| "—".into()), warn, stale });
    }
    v
}

fn item_w(it: &Item) -> f32 {
    match it {
        Item::Bars => 18.0,
        Item::Text { name, action, .. } => (text_width(name, 13.0, 600.0) + text_width(action, 12.0, 400.0)).min(TEXT_MAX),
        Item::Timer(t) => text_width(t, 12.0, 500.0),
        Item::Chip(t) => 8.0 + 6.0 + 5.0 + text_width(t, 12.0, 500.0) + 8.0,
        Item::Div => 1.0,
        Item::Limit { label, val, warn, .. } => text_width(label, 11.0, 400.0).max(text_width(val, 12.0, 600.0) + if warn.is_some() { 12.0 } else { 0.0 }),
    }
}

fn default_combo(s: &settings::Settings) -> bool {
    let c = s.chooser();
    c.agents && c.services == [true, false, false]
}

/// Capsule width (DIP) for what it shows now.
fn capsule_width(s: &settings::Settings, its: &[Item]) -> f32 {
    if asking().is_some() {
        return CAP_ASK_W;
    }
    if its.is_empty() {
        return ANCHOR;
    }
    if default_combo(s) {
        return CAP_W;
    }
    let content: f32 = its.iter().map(item_w).sum::<f32>() + 10.0 * (its.len() - 1) as f32;
    (2.0 + 12.0 + content + 8.0).ceil()
}

/// Width of the strip window (DIP).
pub fn strip_width() -> f32 {
    let s = settings::get();
    if s.undecided() {
        return ANCHOR;
    }
    capsule_width(&s, &items(&s)) + 2.0 * ring_of(&s)
}

// ---------- capsule painting ----------

/// Paints the strip while it shows the capsule (main.rs `render`).
pub fn paint_strip(hwnd: HWND, w: i32, h: i32, scale: f32) {
    if TIMER_HWND.get() != hwnd.0 as isize {
        // the strip window was made again (Explorer restarted): its timers went with the old one
        TIMER_HWND.set(hwnd.0 as isize);
        TICKING.set(false);
        if asking().is_some_and(|a| a.result.is_some()) {
            unsafe {
                SetTimer(Some(hwnd), TIMER_FOLD, RESULT_MS, None);
            }
        }
    }
    approvals::frame(approvals::Surface::Capsule);
    let s = settings::get();
    let (wd, hd) = (w as f32 / scale, h as f32 / scale);
    let ptr = CAP_PTR.get();
    let mut tick = false;
    let hits = if s.undecided() {
        // before the first choice: the inert 40 x 40 anchor with the app mark
        let (x0, y0) = (((wd - ANCHOR) / 2.0).round(), ((hd - ANCHOR) / 2.0).round());
        paint_layered_ex(hwnd, w, h, scale, Some((x0, y0, ANCHOR, ANCHOR)), ptr, |p| {
            if p.hover(C_TRIGGER) {
                p.rrect(x0, y0, ANCHOR, ANCHOR, 6.0, 0xFFFFFF, 0.06);
            }
            p.app_mark(x0 + 12.0, y0 + 12.0, 16.0);
            p.hit(C_TRIGGER, x0, y0, ANCHOR, ANCHOR);
        })
    } else {
        let ring = ring_of(&s);
        let its = items(&s);
        let cw = capsule_width(&s, &its);
        let (x0, top) = (ring, ((hd - CAP_H) / 2.0).round());
        let ask = asking();
        tick = ask.is_none() && its.iter().any(|i| matches!(i, Item::Timer(_)));
        paint_layered_ex(hwnd, w, h, scale, Some((x0, top, cw, CAP_H)), ptr, |p| {
            if ring > 0.0 {
                // first-run preview outline (#8FB0F0, 2 px, 3 px away)
                for k in [3.5_f32, 4.5] {
                    p.rrect_line(x0 - k, top - k, cw + 2.0 * k, CAP_H + 2.0 * k, CAP_H / 2.0 + k, METER, 1.0);
                }
            }
            if its.is_empty() && ask.is_none() {
                // nothing switched on: the anchor (mockup renderAnchorStrip)
                let y0 = ((hd - ANCHOR) / 2.0).round();
                if p.hover(C_TRIGGER) {
                    p.rrect(x0, y0, ANCHOR, ANCHOR, 6.0, 0xFFFFFF, 0.06);
                }
                p.app_mark(x0 + 12.0, y0 + 12.0, 16.0);
                p.hit(C_TRIGGER, x0, y0, ANCHOR, ANCHOR);
                return;
            }
            let hover = p.hover(C_TRIGGER) || p.hover(C_OPEN) || p.hover(C_DENY) || p.hover(C_ALLOW);
            p.rrect(x0, top, cw, CAP_H, CAP_H / 2.0, 0x0A0A0C, 0.55);
            if hover {
                p.rrect_line(x0 + 0.5, top + 0.5, cw - 1.0, CAP_H - 1.0, CAP_H / 2.0 - 0.5, LINE_STRONG, 1.0);
            } else {
                p.rrect_line(x0 + 0.5, top + 0.5, cw - 1.0, CAP_H - 1.0, CAP_H / 2.0 - 0.5, 0xFFFFFF, 0.10);
            }
            p.hline_c(x0 + CAP_H / 2.0, top + 1.0, cw - CAP_H, 0xFFFFFF, 0.07);
            match &ask {
                Some(a) => draw_ask(p, a, x0, top, cw),
                None => draw_items(p, &s, &its, x0, top, cw),
            }
        })
    };
    approvals::frame_done(approvals::Surface::Capsule, true);
    CAP_HITS.with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            *c = hits;
        }
    });
    if tick != TICKING.get() {
        TICKING.set(tick);
        unsafe {
            if tick {
                SetTimer(Some(hwnd), TIMER_TICK, 1000, None);
            } else {
                let _ = KillTimer(Some(hwnd), TIMER_TICK);
            }
        }
    }
}

fn draw_items(p: &P, s: &settings::Settings, its: &[Item], x0: f32, top: f32, cw: f32) {
    let mid = top + CAP_H / 2.0;
    let fixed = default_combo(s);
    let widths: Vec<f32> = its.iter().map(item_w).collect();
    let others: f32 = its.iter().zip(&widths).filter(|(i, _)| !matches!(i, Item::Text { .. })).map(|(_, w)| *w).sum();
    let room = cw - 2.0 - 12.0 - 8.0 - others - 10.0 * (its.len().saturating_sub(1)) as f32;
    let mut x = x0 + 1.0 + 12.0;
    for (it, w) in its.iter().zip(&widths) {
        let w = match it {
            // flex: 1 up to 150 px in the fixed capsule; its own width otherwise
            Item::Text { .. } if fixed => room.clamp(0.0, TEXT_MAX),
            Item::Text { .. } => w.min(room.max(0.0)),
            _ => *w,
        };
        match it {
            Item::Bars => p.bars(x, mid - 7.0, &[6.0, 8.0, 10.0, 12.0]),
            Item::Text { name, action, idle } => {
                let nw = if name.is_empty() { 0.0 } else { p.text(name, 13.0, 600.0, 16.0, x, mid - 8.0, w, INK1, Align::Left) };
                if nw < w - 4.0 {
                    p.text(action, 12.0, 400.0, 16.0, x + nw, mid - 8.0 + 0.5, w - nw, if *idle { INK3 } else { INK2 }, Align::Left);
                }
            }
            Item::Timer(t) => {
                p.text(t, 12.0, 500.0, 16.0, x, mid - 8.0, w + 2.0, INK1, Align::Left);
            }
            Item::Chip(t) => {
                p.rrect(x, mid - 12.0, w, 24.0, 4.0, BG3, 1.0);
                p.dot_d(x + 8.0, mid, 6.0, WARN, false);
                p.text(t, 12.0, 500.0, 16.0, x + 8.0 + 6.0 + 5.0, mid - 8.0, w, INK1, Align::Left);
            }
            Item::Div => p.vline(x, mid - 8.0, 16.0, TRACK, 1.0),
            Item::Limit { label, val, warn, stale } => {
                let right = x + w;
                p.text(label, 11.0, 400.0, 12.0, right, mid - 13.0, w + 2.0, INK3, Align::Right);
                let vw = p.text(val, 12.0, 600.0, 14.0, right, mid - 1.0, w + 2.0, if *stale { INK3 } else { INK1 }, Align::Right);
                if let Some(c) = warn {
                    p.icon("warn", right - vw - 2.0 - 10.0, mid + 1.0, 10.0, *c);
                }
            }
        }
        x += w + 10.0;
    }
    p.hit(C_TRIGGER, x0, top, cw, CAP_H);
}

/// "muj-web chce spustit" + " npm run migrate".
fn ask_text(a: &Pending) -> (String, String) {
    let verb = a.what.split(' ').next().unwrap_or("");
    (format!("{} chce {verb}", a.project), format!(" {}", a.detail))
}

/// The capsule asks (mockup .v2-capsule-popup): dot, request, ✕ (deny) and "Povolit". "Povolit" only when
/// the whole request is shown; otherwise "Celý příkaz" opens it in Přehled.
fn draw_ask(p: &P, a: &Ask, x0: f32, top: f32, cw: f32) {
    let mid = top + CAP_H / 2.0;
    let x = x0 + 1.0 + 12.0;
    match a.result {
        Some(allow) => {
            p.dot(x, mid, if allow { RUN } else { WARN }, false);
            let text = if allow { format!("Povoleno — {} pokračuje", a.p.project) } else { format!("Zamítnuto — {} čeká na pokyn", a.p.project) };
            p.text(&text, 13.0, 400.0, 16.0, x + 8.0 + 8.0, mid - 8.0, cw - 2.0 - 12.0 - 16.0 - 12.0, INK2, Align::Left);
        }
        None => {
            approvals::seen(approvals::Surface::Capsule, a.p.id);
            let (title, sub) = ask_text(&a.p);
            let right = x0 + cw - 1.0 - 4.0;
            let copy_x = x + 8.0 + 8.0;
            let room = |btn: &str| right - (p.measure(btn, 12.0, 500.0) + 20.0).ceil() - 8.0 - 24.0 - 8.0 - copy_x;
            // all of it on one line (a hidden line break or a failed measure means it is not)
            let need = p.measure_line(&title, 13.0, 600.0).zip(p.measure_line(&sub, 12.0, 400.0)).map(|(a, b)| a + b);
            let full = a.p.complete && need.is_some_and(|n| n <= room("Povolit"));
            ASK_FULL.set(full);
            let label = if full { "Povolit" } else { "Celý příkaz" };
            let copy_w = room(label);
            if p.hover(C_OPEN) {
                p.rrect(x0 + 1.0, top + 1.0, copy_w + copy_x - x0, CAP_H - 2.0, CAP_H / 2.0 - 1.0, 0xFFFFFF, 0.04);
            }
            p.dot(x, mid, WARN, false);
            let tw = p.text(&title, 13.0, 600.0, 16.0, copy_x, mid - 8.0, copy_w, INK1, Align::Left);
            if tw < copy_w - 4.0 {
                p.text(&sub, 12.0, 400.0, 16.0, copy_x + tw, mid - 8.0 + 0.5, copy_w - tw, INK2, Align::Left);
            }
            p.hit(C_OPEN, x0, top, copy_x + copy_w - x0, CAP_H);
            // ✕: .appr-btn, 24 px, 1 px line, radius 6
            let bw = p.button(C_ALLOW, right, mid - 14.0, label, Btn::Primary, true, None, true);
            let dx = right - bw - 8.0 - 24.0;
            let hover = p.hover(C_DENY);
            if hover {
                p.rrect(dx, mid - 12.0, 24.0, 24.0, 6.0, 0xFFFFFF, 0.05);
            }
            p.rrect_line(dx + 0.5, mid - 12.0 + 0.5, 23.0, 23.0, 6.0, LINE_STRONG, 1.0);
            p.icon("close", dx + 5.0, mid - 7.0, 14.0, if hover { INK1 } else { INK2 });
            p.hit(C_DENY, dx, mid - 12.0, 24.0, 24.0);
        }
    }
}

// ---------- capsule input ----------

fn cap_hit(lp: LPARAM, hwnd: HWND) -> u32 {
    let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    let (x, y) = lparam_xy(lp, scale);
    CAP_HITS.with(|h| h.try_borrow().map(|h| hit_at(&h, x, y)).unwrap_or(0))
}

/// The strip's mouse and timer messages while it shows the capsule. None: not handled here.
pub fn strip_msg(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                if !CAP_TRACKING.replace(true) {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
                let id = cap_hit(lp, hwnd);
                let mut ptr = CAP_PTR.get();
                if ptr.hover != id {
                    ptr.hover = id;
                    CAP_PTR.set(ptr);
                    crate::render_strip();
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                CAP_TRACKING.set(false);
                CAP_PTR.set(Pointer::default());
                crate::render_strip();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let id = cap_hit(lp, hwnd);
                CAP_PTR.set(Pointer { pressed: id, hover: id, focus: 0 });
                // a press counts only on a request the capsule has shown for a moment already
                CAP_PRESS_AP.set(asking().filter(|a| a.result.is_none() && approvals::ripe(approvals::Surface::Capsule, a.p.id)).map(|a| a.p.id));
                crate::render_strip();
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let id = cap_hit(lp, hwnd);
                let pressed = CAP_PTR.get().pressed;
                CAP_PTR.set(Pointer { pressed: 0, hover: id, focus: 0 });
                let press_ap = CAP_PRESS_AP.take();
                crate::render_strip();
                if id == 0 || id != pressed {
                    return Some(LRESULT(0));
                }
                match id {
                    C_TRIGGER => crate::toggle_main(),
                    C_OPEN | C_DENY | C_ALLOW => {
                        // exactly the request that was under the press, still asked about, on screen for a moment
                        let Some(a) = asking().filter(|a| a.result.is_none() && Some(a.p.id) == press_ap && approvals::ripe(approvals::Surface::Capsule, a.p.id)) else {
                            return Some(LRESULT(0));
                        };
                        if id == C_OPEN {
                            dismiss_ask();
                            // a request whose session the card does not list opens where it is shown
                            match row_key_of(&a.p) {
                                key if key.is_empty() => crate::prehled::open(crate::prehled::View::Schvaleni),
                                key => open_at(Some(key)),
                            }
                        } else if id == C_ALLOW && !ASK_FULL.get() {
                            dismiss_ask();
                            crate::prehled::open(crate::prehled::View::Schvaleni);
                        } else {
                            let allow = id == C_ALLOW;
                            let delivered = approvals::answer(a.p.id, if allow { Answer::Allow } else { Answer::Deny });
                            let shown = ASK.with(|s| {
                                let Ok(mut s) = s.try_borrow_mut() else { return false };
                                match s.as_mut() {
                                    Some(x) if x.p.id == a.p.id && delivered => {
                                        x.result = Some(allow);
                                        true
                                    }
                                    _ => {
                                        *s = None;
                                        false
                                    }
                                }
                            });
                            if shown {
                                SetTimer(Some(hwnd), TIMER_FOLD, RESULT_MS, None);
                            }
                            crate::strip_changed();
                        }
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_TICK => {
                // the timer text may change the capsule's width (9:59 -> 10:00)
                crate::strip_changed();
                Some(LRESULT(0))
            }
            WM_TIMER if wp.0 == TIMER_FOLD => {
                let _ = KillTimer(Some(hwnd), TIMER_FOLD);
                ASK.with(|s| {
                    if let Ok(mut s) = s.try_borrow_mut() {
                        if s.as_ref().is_some_and(|x| x.result.is_some()) {
                            *s = None;
                        }
                    }
                });
                update();
                crate::strip_changed();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

fn dismiss_ask() {
    let id = ASK.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.take()).filter(|a| a.result.is_none()).map(|a| a.p.id));
    if let Some(id) = id {
        DISMISSED.with(|d| d.borrow_mut().push(id));
    }
    crate::strip_changed();
}

/// Follows the pending requests: the capsule asks about the next one when nothing covers it.
pub fn update() {
    let s = settings::get();
    let allowed = !s.undecided() && s.style() == Style::Pilulka && s.chooser().agents && s.alerts.approve && !is_open() && !crate::prehled::covers();
    let pending = approvals::pending();
    DISMISSED.with(|d| d.borrow_mut().retain(|id| pending.iter().any(|p| p.id == *id)));
    let dismissed = DISMISSED.with(|d| d.borrow().clone());
    let changed = ASK.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return false };
        let mut changed = false;
        // let go of a request that is gone, or while something covers the capsule; covered is not
        // dismissed: the capsule asks again (from a fresh 700 ms) once nothing covers it
        if a.as_ref().is_some_and(|x| x.result.is_none() && (!allowed || !pending.iter().any(|q| q.id == x.p.id))) {
            *a = None;
            changed = true;
        }
        // and go straight on to the next one
        if a.is_none() && allowed {
            if let Some(p) = pending.iter().find(|q| !dismissed.contains(&q.id)) {
                *a = Some(Ask { p: p.clone(), result: None });
                changed = true;
            }
        }
        changed
    });
    if changed {
        crate::strip_changed();
    }
}

// ---------- card (DIP, mockup .v2-card) ----------

const W: f32 = 440.0;
const H_MAX: f32 = 640.0;
/// The card's bottom sits 50 px over the page bottom of a 48 px taskbar.
const ABOVE_TASKBAR: f32 = 2.0;
const RADIUS: f32 = 10.0;
const TINT_ALPHA: f32 = 0.55;
const HEAD_H: f32 = 52.0;
const ROW_H: f32 = 52.0;
const FOOT_H: f32 = 49.0;
/// Limity block: 10 + 18 + 6 + grid (2 x 25 + 6) + 6 + line 16 + 10.
const LIM_H: f32 = 122.0;
/// Grows out of the capsule's corner (the panel scales about its bottom right).
const CARD_MOTION: Motion = Motion { fade_ms: 120, spring_ms: 520, close_ms: 260, dy: 8.0, scale: 0.9 };
const ACC_MS: f32 = 320.0;

const K_CLOSE: u32 = 1;
const K_EDIT: u32 = 2;
const K_OVERVIEW: u32 = 3;
const K_ROW: u32 = 100;
const K_SWITCH: u32 = 300;
/// ✕ of row i = K_AP + 2i, ✓ = K_AP + 2i + 1.
const K_AP: u32 = 500;
const TIMER_CARD_TICK: usize = 2;
const TIMER_ANIM: usize = 3;

static CARD_RAW: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    Open,
    Closing,
}

thread_local! {
    static GLASS: RefCell<Option<Glass>> = const { RefCell::new(None) };
    static PHASE: Cell<Phase> = const { Cell::new(Phase::Hidden) };
    static GEN: Cell<u64> = const { Cell::new(0) };
    static CLOSING_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static PANEL: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    static PTR: Cell<Pointer> = const { Cell::new(Pointer { hover: 0, pressed: 0, focus: 0 }) };
    static HITS: RefCell<Vec<Hit>> = const { RefCell::new(Vec::new()) };
    static SCROLL: Cell<f32> = const { Cell::new(0.0) };
    static CONTENT_H: Cell<f32> = const { Cell::new(0.0) };
    /// The open accordion row.
    static OPEN_KEY: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Accordion motion: start, row opening, row closing.
    static ANIM: RefCell<Option<(Instant, Option<String>, Option<String>)>> = const { RefCell::new(None) };
    /// Per row as last drawn: key, what opens it, the request on it and whether that is shown whole.
    static ROWS: RefCell<Vec<(String, Open, Option<(u64, bool)>)>> = const { RefCell::new(Vec::new()) };
    static PRESS_AP: Cell<Option<u64>> = const { Cell::new(None) };
}

fn hwnd() -> Option<HWND> {
    let raw = CARD_RAW.load(Ordering::Relaxed);
    (raw != 0).then_some(HWND(raw as *mut _))
}

/// Keys of the rows: the tool and its session id; sessions without an id (Antigravity) by project and order.
fn row_keys(list: &[Session]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in list {
        let base = format!("{}:{}:{}", s.agent.label(), s.id, s.project);
        let n = out.iter().filter(|k| k.split('#').next() == Some(base.as_str())).count();
        out.push(format!("{base}#{n}"));
    }
    out
}

fn row_key_of(p: &Pending) -> String {
    let list = SESSIONS.lock().unwrap().clone();
    list.iter().position(|s| s.agent == p.agent && !s.id.is_empty() && s.id == p.session).map(|i| row_keys(&list)[i].clone()).unwrap_or_default()
}

struct Model {
    providers: Vec<Provider>,
    sessions: Vec<Session>,
    day: Arc<Day>,
    approvals: Vec<Pending>,
}

fn model() -> Model {
    Model { providers: STATE.lock().unwrap().clone(), sessions: SESSIONS.lock().unwrap().clone(), day: crate::live::day(), approvals: approvals::pending() }
}

fn pending_of<'a>(m: &'a Model, s: &Session) -> Option<&'a Pending> {
    m.approvals.iter().find(|a| a.agent == s.agent && !s.id.is_empty() && a.session == s.id)
}

/// 0..1 of the accordion row `key` (1 = open).
fn openness(key: &str) -> f32 {
    let open = OPEN_KEY.with(|k| k.borrow().as_deref() == Some(key));
    let anim = ANIM.with(|a| a.borrow().clone());
    match anim {
        Some((t0, opening, closing)) => {
            let t = (t0.elapsed().as_millis() as f32 / ACC_MS).min(1.0);
            let k = if reduced_motion() { 1.0 } else { spring_at(t) };
            if opening.as_deref() == Some(key) {
                k
            } else if closing.as_deref() == Some(key) {
                1.0 - k
            } else if open {
                1.0
            } else {
                0.0
            }
        }
        None => {
            if open {
                1.0
            } else {
                0.0
            }
        }
    }
}

/// Tokens of a session: the four parts when known (Claude), else the total.
fn token_total(run: &Run) -> Option<u64> {
    match run.parts {
        Some(p) => Some(p.iter().sum()),
        None => run.tokens,
    }
}

fn can_open(o: &Open) -> bool {
    !matches!(o, Open::Nothing)
}

/// Height of a row's detail card (without its 4 px bottom margin).
fn detail_h(run: Option<&Run>, s: &Session) -> f32 {
    let mut kids: Vec<f32> = Vec::new();
    if let Some(r) = run {
        if token_total(r).is_some_and(|n| n > 0) {
            kids.push(18.0);
            if r.parts.is_some() {
                kids.push(8.0);
                kids.push(36.0);
            }
        }
        if r.context.is_some() {
            kids.push(25.0);
        }
        let n = r.recent.len() as f32;
        if n > 0.0 {
            kids.push(n * 16.0 + (n - 1.0) * 2.0);
        }
    }
    kids.push(if can_open(&s.open) { 28.0 } else { 16.0 });
    16.0 + kids.iter().sum::<f32>() + 5.0 * (kids.len() - 1) as f32
}

fn draw_detail(p: &P, x: f32, y: f32, w: f32, run: Option<&Run>, s: &Session, waiting: bool, i: usize) {
    let h = detail_h(run, s);
    // .card on glass: rgba(255,255,255,.035) + 1 px rgba(255,255,255,.06), radius 4
    p.rrect(x, y, w, h, 4.0, 0xFFFFFF, 0.035);
    p.rrect_line(x + 0.5, y + 0.5, w - 1.0, h - 1.0, 4.0, 0xFFFFFF, 0.06);
    let (ix, iw) = (x + 12.0, w - 24.0);
    let mut cy = y + 8.0;
    let t = now_s();
    if let Some(r) = run {
        if let Some(total) = token_total(r).filter(|n| *n > 0) {
            p.text(&format!("Tokeny {}", tok(total)), 13.0, 600.0, 18.0, ix, cy, iw, INK1, Align::Left);
            let end = if r.last > r.started { r.last } else { t };
            let mins = (end - r.started) as f64 / 60.0;
            if mins >= 1.0 {
                p.text(&format!("{}/min", tok((total as f64 / mins) as u64)), 12.0, 400.0, 18.0, ix + iw, cy, 120.0, INK3, Align::Right);
            }
            cy += 18.0 + 5.0;
            if let Some(parts) = r.parts {
                // segmented bar: 8 px, radius 4, 2 px gaps on #181818
                p.rrect(ix, cy, iw, 8.0, 4.0, 0x181818, 1.0);
                let shown: Vec<(usize, u64)> = parts.iter().copied().enumerate().filter(|(_, n)| *n > 0).collect();
                let gaps = 2.0 * (shown.len().saturating_sub(1)) as f32;
                let mut sx = ix;
                for (k, (pi, n)) in shown.iter().enumerate() {
                    let sw = (iw - gaps) * (*n as f32 / total as f32);
                    let (first, last) = (k == 0, k + 1 == shown.len());
                    let c = SERIES[*pi];
                    if first || last {
                        p.rrect(sx, cy, sw, 8.0, (sw / 2.0).min(4.0), c, 1.0);
                        if !(first && last) && sw > 8.0 {
                            // square the inner end
                            if first {
                                p.rrect(sx + sw / 2.0, cy, sw / 2.0, 8.0, 0.0, c, 1.0);
                            } else {
                                p.rrect(sx, cy, sw / 2.0, 8.0, 0.0, c, 1.0);
                            }
                        }
                    } else {
                        p.rrect(sx, cy, sw, 8.0, 0.0, c, 1.0);
                    }
                    sx += sw + 2.0;
                }
                cy += 8.0 + 5.0;
                let colw = (iw - 12.0) / 2.0;
                for (k, n) in parts.iter().enumerate() {
                    let lx = ix + (k % 2) as f32 * (colw + 12.0);
                    let ly = cy + (k / 2) as f32 * 20.0;
                    p.rrect(lx, ly + 4.0, 8.0, 8.0, 2.0, SERIES[k], 1.0);
                    p.text(PARTS[k], 12.0, 400.0, 16.0, lx + 14.0, ly, colw - 70.0, INK2, Align::Left);
                    p.text(&tok(*n), 12.0, 600.0, 16.0, lx + colw, ly, 70.0, INK1, Align::Right);
                }
                cy += 36.0 + 5.0;
            }
        }
        if let Some(c) = r.context {
            p.text(&format!("Kontext {}", fmt_pct(c)), 12.0, 400.0, 16.0, ix, cy, iw, INK2, Align::Left);
            p.meter_h(ix, cy + 20.0, 48.0, 5.0, c, meter_color(c));
            cy += 25.0 + 5.0;
        }
        if !r.recent.is_empty() {
            for (at_ms, text) in &r.recent {
                let when = (t - at_ms / 1000).max(0);
                let tw = p.text(&if when < 60 { "teď".to_owned() } else { ago(when) }, 12.0, 400.0, 16.0, ix + iw, cy, 100.0, INK3, Align::Right);
                p.text(text, 12.0, 400.0, 16.0, ix, cy, iw - tw - 8.0, INK2, Align::Left);
                cy += 18.0;
            }
            cy += 5.0 - 2.0;
        }
    }
    // footer row: branch · model · běží od 14:20, and the way into its window
    let mut meta: Vec<String> = Vec::new();
    if let Some(b) = &s.branch {
        meta.push(b.clone());
    }
    if let Some(m) = run.and_then(|r| r.model.clone()) {
        meta.push(m);
    }
    if let Some(r) = run {
        meta.push(format!("běží od {}", hm(r.started)));
    }
    let bh = if can_open(&s.open) { 28.0 } else { 16.0 };
    let mut bw = 0.0;
    if can_open(&s.open) {
        bw = p.button(K_SWITCH + i as u32, ix + iw, cy, "Přepnout do okna", if waiting { Btn::Primary } else { Btn::Secondary }, true, None, true);
    }
    p.text(&meta.join(" · "), 12.0, 400.0, 16.0, ix, cy + (bh - 16.0) / 2.0, iw - bw - 8.0, INK3, Align::Left);
}

fn paint() {
    let (pw, ph) = PANEL.get();
    if pw <= 0 || ph <= 0 {
        return;
    }
    let m = model();
    let s = SCALE.get();
    let t = now_s();
    let h = ph as f32 / s;
    let mut rows: Vec<(String, Open, Option<(u64, bool)>)> = Vec::new();
    let mut content_h = 0.0;
    approvals::frame(approvals::Surface::Card);
    let hits = GLASS.with(|gc| {
        let gc = gc.borrow();
        let Some(glass) = gc.as_ref() else { return Vec::new() };
        glass.draw(s, PTR.get(), |p| {
            p.hline(RADIUS, 0.0, W - 2.0 * RADIUS, 0.07);
            // header: "Agenti" + "4 aktivní · 1 hotovo", close
            let active = m.sessions.iter().filter(|x| matches!(x.state, State::Working { .. })).count();
            let done = m.sessions.iter().filter(|x| matches!(x.state, State::Done { .. })).count();
            let tw = p.text("Agenti", 16.0, 600.0, 22.0, 16.0, 15.0, 200.0, INK1, Align::Left);
            p.text(&format!("{active} aktivní · {done} hotovo"), 12.0, 400.0, 16.0, 16.0 + tw + 8.0, 19.5, 240.0, INK3, Align::Left);
            p.icon_button(K_CLOSE, W - 16.0 - 32.0, 10.0, 32.0, "close", 16.0);

            let view_top = HEAD_H;
            let view_h = h - HEAD_H - LIM_H - FOOT_H;
            p.push_clip(0.0, view_top, W, view_h);
            let mut y = view_top - SCROLL.get();
            let keys = row_keys(&m.sessions);
            for (i, ses) in m.sessions.iter().enumerate() {
                let key = keys[i].clone();
                let run = m.day.run(ses.agent, &ses.id);
                let ap = pending_of(&m, ses);
                let done = matches!(ses.state, State::Done { .. });
                let q = P { alpha: if done { 0.7 } else { 1.0 }, ..*p };
                let rid = K_ROW + i as u32;
                // the row first: the ✕ / ✓ drawn on it are found before it
                p.hit(rid, 8.0, y, W - 16.0, ROW_H);
                if p.hover(rid) {
                    p.rrect(8.0, y, W - 16.0, ROW_H, 8.0, 0xFFFFFF, 0.05);
                }
                q.dot(18.0, y + ROW_H / 2.0, if ap.is_some() { WARN } else if done { OK } else { RUN }, false);
                let chev_x = W - 8.0 - 10.0 - 16.0;
                let k = openness(&key);
                q.icon(if k > 0.5 { "chevron-up" } else { "chevron" }, chev_x, y + 18.0, 16.0, INK2);
                let right = chev_x - 10.0;
                let mid_x = 36.0;
                let mut ap_entry = None;
                let right_w = if let Some(a) = ap {
                    let l2 = format!("Chce {} {}", a.what.split(' ').next().unwrap_or(""), a.detail);
                    let mid_w = right - 54.0 - 10.0 - mid_x;
                    let full = a.complete && q.measure_line(&l2, 13.0, 400.0).is_some_and(|lw| lw <= mid_w);
                    // only a row that is whole in the list counts as shown (not one half scrolled away)
                    if p.whole_in_view(y, ROW_H) {
                        approvals::seen(approvals::Surface::Card, a.id);
                    }
                    ap_entry = Some((a.id, full));
                    q.decide_pair_ex(K_AP + 2 * i as u32, K_AP + 2 * i as u32 + 1, right - 54.0, y + ROW_H / 2.0 - 12.0, full)
                } else if let State::Working { since } = ses.state {
                    let tw = q.text(&clock(t - since), 13.0, 500.0, 18.0, right, y + 17.0, 80.0, INK1, Align::Right);
                    q.icon("stopwatch", right - tw - 4.0 - 12.0, y + 20.0, 12.0, INK1);
                    tw + 16.0
                } else {
                    0.0
                };
                let mid_w = (right - if right_w > 0.0 { right_w + 10.0 } else { 0.0 } - mid_x).max(40.0);
                let pw = q.text(&ses.project, 14.0, 500.0, 20.0, mid_x, y + 6.5, mid_w, INK1, Align::Left);
                let model_name = run.and_then(|r| r.model.clone()).unwrap_or_else(|| ses.agent.label().to_owned());
                if pw + 12.0 < mid_w {
                    q.text(&model_name, 12.0, 400.0, 20.0, mid_x + pw + 6.0, y + 7.0, mid_w - pw - 6.0, INK3, Align::Left);
                }
                let l2 = match (ap, &ses.state) {
                    (Some(a), _) => format!("Chce {} {}", a.what.split(' ').next().unwrap_or(""), a.detail),
                    (None, State::Working { .. }) => format!("Pracuje — {}", run.and_then(|r| r.action.as_ref()).map(|a| a.text()).unwrap_or_else(|| ses.agent.label().to_owned())),
                    (None, State::Done { at }) => format!("Hotovo — {}", ago(t - *at)),
                };
                q.text(&l2, 13.0, 400.0, 18.0, mid_x, y + 6.5 + 21.0, mid_w, INK2, Align::Left);
                y += ROW_H;
                if k > 0.0 {
                    let dh = detail_h(run, ses) + 4.0;
                    let shown_h = (dh * k).round();
                    p.push_clip(0.0, y.max(view_top), W, (shown_h - (view_top - y).max(0.0)).max(0.0).min(view_h));
                    let fade = P { alpha: k.min(1.0), ..*p };
                    draw_detail(&fade, 16.0, y, W - 32.0, run, ses, ap.is_some(), i);
                    p.pop_clip();
                    y += shown_h;
                }
                rows.push((key, ses.open.clone(), ap_entry));
            }
            // services with no session: "Codex a Antigravity: žádná běžící relace"
            let idle: Vec<&str> = [("Claude", 0usize), ("Codex", 1), ("Antigravity", 2)]
                .iter()
                .filter(|(_, k)| !m.sessions.iter().any(|x| x.agent.provider() == *k))
                .map(|(n, _)| *n)
                .collect();
            if !idle.is_empty() {
                p.dot(28.0, y + 16.0, STALE, true);
                p.text(&format!("{}: žádná běžící relace", join_cz(&idle)), 12.0, 400.0, 16.0, 44.0, y + 8.0, W - 44.0 - 20.0, INK3, Align::Left);
                y += 32.0;
            }
            content_h = y + SCROLL.get() - view_top;
            if content_h > view_h + 0.5 {
                let track = view_h - 8.0;
                let thumb = (track * view_h / content_h).max(24.0);
                let top = view_top + 4.0 + (track - thumb) * (SCROLL.get() / (content_h - view_h)).clamp(0.0, 1.0);
                p.rrect(W - 7.0, top, 4.0, thumb, 2.0, 0xFFFFFF, 0.20);
            }
            p.pop_clip();

            draw_limits(p, &m, h - FOOT_H - LIM_H);

            let fy = h - FOOT_H;
            p.hline(0.0, fy, W, 0.05);
            p.button(K_EDIT, 16.0, fy + 11.0, "Upravit lištu", Btn::Secondary, true, Some("sliders"), false);
            p.button(K_OVERVIEW, W - 16.0, fy + 11.0, "Otevřít přehled", Btn::Primary, true, None, true);
        })
    });
    HITS.with(|x| *x.borrow_mut() = hits);
    approvals::frame_done(approvals::Surface::Card, PHASE.get() == Phase::Open);
    ROWS.with(|r| {
        if let Ok(mut r) = r.try_borrow_mut() {
            *r = rows;
        }
    });
    CONTENT_H.set(content_h);
}

/// Limity (mockup .v2-limits): Claude and Codex as 5h + týden in a 2 x 2 grid, the rest on one line.
fn draw_limits(p: &P, m: &Model, top: f32) {
    p.hline(0.0, top, W, 0.05);
    p.text("Limity", 13.0, 600.0, 18.0, 16.0, top + 10.0, 200.0, INK1, Align::Left);
    let colw = (W - 32.0 - 12.0) / 2.0;
    let mut y = top + 10.0 + 18.0 + 6.0;
    for (row, pr) in m.providers.iter().take(2).enumerate() {
        let l = pr.last_ok.clone().unwrap_or_default();
        let stale = pr.error.is_some();
        for (col, (win, lbl)) in [(l.short.as_ref(), "5h"), (l.long.as_ref(), "týden")].into_iter().enumerate() {
            let x = 16.0 + col as f32 * (colw + 12.0);
            let iy = y + row as f32 * 31.0;
            p.text(&format!("{} {lbl}", pr.name), 12.0, 400.0, 18.0, x, iy, colw - 70.0, INK3, Align::Left);
            let v = win.map(|w: &LimitWindow| w.used_pct);
            let vw = p.text(&v.map(fmt_pct).unwrap_or_else(|| "—".into()), 13.0, 600.0, 18.0, x + colw, iy, 70.0, if v.is_some() && !stale { INK1 } else { INK3 }, Align::Right);
            if let Some(pct) = v.filter(|x| *x >= 80.0 && !stale) {
                p.icon("warn", x + colw - vw - 4.0 - 12.0, iy + 3.0, 12.0, if pct >= 95.0 { CRIT } else { WARN });
            }
            p.meter(x, iy + 22.0, colw, v.unwrap_or(0.0), if stale { STALE } else { meter_color(v.unwrap_or(0.0)) });
        }
    }
    y += 2.0 * 25.0 + 6.0 + 6.0;
    let mut x = 16.0;
    for pr in m.providers.iter().skip(2) {
        let key = match pr.name {
            "Antigravity" => "antigravity",
            "Codex" => "codex",
            _ => "claude",
        };
        p.tile(key, x, y + 1.0, 14.0);
        let v = main_pct(pr);
        let tw = p.text(&format!("{} {}", pr.name, v.map(fmt_pct).unwrap_or_else(|| "—".into())), 12.0, 400.0, 16.0, x + 20.0, y, 200.0, INK2, Align::Left);
        x += 20.0 + tw + 12.0;
    }
}

// ---------- card window ----------

fn place(card: HWND) {
    let Some(strip) = crate::strip() else { return };
    unsafe {
        let scale = GetDpiForWindow(strip) as f32 / 96.0;
        SCALE.set(scale);
        let mut sr = RECT::default();
        let _ = GetWindowRect(strip, &mut sr);
        let mut tr = sr;
        if let Some(tray) = crate::tray() {
            let _ = GetWindowRect(tray, &mut tr);
        }
        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut RECT as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let gap = (ABOVE_TASKBAR * scale).round() as i32;
        let bottom = tr.top - gap;
        let w = (W * scale).round() as i32;
        let h = ((H_MAX * scale).round() as i32).min(bottom - wa.top - (8.0 * scale) as i32).max((300.0 * scale) as i32);
        let right = sr.right - (preview_ring() * scale).round() as i32;
        let px = (right - w).max(tr.left + (8.0 * scale) as i32);
        let _ = SetWindowPos(card, Some(HWND_TOPMOST), px, bottom - h, w, h + gap, SWP_NOACTIVATE);
        PANEL.set((w, h));
        GLASS.with(|gc| {
            if let Some(g) = gc.borrow_mut().as_mut() {
                let _ = g.layout(w, h, RADIUS * scale, TINT_ALPHA);
            }
        });
    }
}

fn create() -> Option<HWND> {
    let h = glass_window(w!("ListaKarta"), w!("Agenti"), Some(card_proc))?;
    match Glass::new(h) {
        Ok(g) => {
            GLASS.with(|gc| *gc.borrow_mut() = Some(g));
            CARD_RAW.store(h.0 as isize, Ordering::Relaxed);
            Some(h)
        }
        Err(_) => {
            unsafe {
                let _ = DestroyWindow(h);
            }
            None
        }
    }
}

pub fn is_open() -> bool {
    PHASE.get() == Phase::Open
}

/// Click on the capsule: open the card, or close it.
pub fn toggle() {
    match PHASE.get() {
        Phase::Open => close(),
        // the click that took the focus away (and started this close) must not reopen it
        Phase::Closing if CLOSING_SINCE.get().is_some_and(|t| t.elapsed().as_millis() < 250) => {}
        Phase::Closing | Phase::Hidden => open_at(None),
    }
}

/// Opens the card with the row `key` open (None: the first running session, as the mockup).
pub fn open_at(key: Option<String>) {
    let Some(h) = hwnd().or_else(create) else { return };
    let from_hidden = PHASE.get() == Phase::Hidden;
    let sessions = SESSIONS.lock().unwrap().clone();
    let keys = row_keys(&sessions);
    let key = key.filter(|k| !k.is_empty()).or_else(|| sessions.iter().position(|s| matches!(s.state, State::Working { .. })).map(|i| keys[i].clone()));
    OPEN_KEY.with(|k| *k.borrow_mut() = key);
    ANIM.with(|a| *a.borrow_mut() = None);
    if from_hidden {
        SCROLL.set(0.0);
        PTR.set(Pointer::default());
    }
    crate::popup::close();
    place(h);
    paint();
    if from_hidden {
        GLASS.with(|gc| {
            if let Some(g) = gc.borrow().as_ref() {
                g.closed_pose(&CARD_MOTION, SCALE.get());
            }
        });
    }
    PHASE.set(Phase::Open);
    unsafe {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        SetTimer(Some(h), TIMER_CARD_TICK, 1000, None);
    }
    animate(true);
    // the capsule's question and the alerts step aside while the card is open
    update();
    crate::hud::update();
    crate::toast::update();
}

pub fn close() {
    if PHASE.get() != Phase::Open {
        return;
    }
    PHASE.set(Phase::Closing);
    CLOSING_SINCE.set(Some(Instant::now()));
    approvals::hidden(approvals::Surface::Card);
    animate(false);
    crate::hud::update();
    crate::toast::retry_soon();
    update();
}

fn animate(open: bool) {
    let ticket = GEN.get() + 1;
    GEN.set(ticket);
    GLASS.with(|gc| {
        if let Some(g) = gc.borrow().as_ref() {
            g.animate(open, &CARD_MOTION, SCALE.get(), Some((closed, ticket)));
        } else if !open {
            closed(ticket);
        }
    });
}

fn closed(ticket: u64) {
    if GEN.get() != ticket || PHASE.get() != Phase::Closing {
        return;
    }
    PHASE.set(Phase::Hidden);
    if let Some(h) = hwnd() {
        unsafe {
            let _ = KillTimer(Some(h), TIMER_CARD_TICK);
            let _ = KillTimer(Some(h), TIMER_ANIM);
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// New data or activity: repaint the open card.
pub fn refresh() {
    if PHASE.get() == Phase::Open {
        paint();
    }
}

fn toggle_row(key: String) {
    let prev = OPEN_KEY.with(|k| k.borrow().clone());
    let (opening, closing) = if prev.as_deref() == Some(key.as_str()) { (None, Some(key)) } else { (Some(key), prev) };
    OPEN_KEY.with(|k| *k.borrow_mut() = opening.clone());
    ANIM.with(|a| *a.borrow_mut() = Some((Instant::now(), opening, closing)));
    if let Some(h) = hwnd() {
        unsafe {
            SetTimer(Some(h), TIMER_ANIM, 16, None);
        }
    }
    paint();
}

fn to_panel(lp: LPARAM) -> (f32, f32) {
    lparam_xy(lp, SCALE.get())
}

fn hit(x: f32, y: f32) -> u32 {
    HITS.with(|h| h.try_borrow().map(|h| hit_at(&h, x, y)).unwrap_or(0))
}

fn row_of(id: u32, base: u32) -> Option<(String, Open, Option<(u64, bool)>)> {
    let i = id.checked_sub(base)? as usize;
    ROWS.with(|r| r.try_borrow().ok().and_then(|r| r.get(i).cloned()))
}

fn approval_at(id: u32) -> Option<(u64, bool)> {
    if !(K_AP..K_AP + 400).contains(&id) {
        return None;
    }
    row_of(K_AP + (id - K_AP) / 2, K_AP).and_then(|r| r.2)
}

extern "system" fn card_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    close();
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                close();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_CARD_TICK => {
                if PHASE.get() == Phase::Open {
                    paint();
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_ANIM => {
                let done = ANIM.with(|a| a.borrow().as_ref().is_none_or(|(t0, _, _)| t0.elapsed().as_millis() as f32 >= ACC_MS));
                if done {
                    ANIM.with(|a| *a.borrow_mut() = None);
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                }
                paint();
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let (x, y) = to_panel(lp);
                let id = hit(x, y);
                let mut ptr = PTR.get();
                if ptr.hover != id {
                    ptr.hover = id;
                    PTR.set(ptr);
                    paint();
                }
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                if PTR.replace(Pointer::default()) != Pointer::default() {
                    paint();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = to_panel(lp);
                if y > PANEL.get().1 as f32 / SCALE.get() {
                    // the gap under the card counts as outside
                    close();
                    return LRESULT(0);
                }
                let id = hit(x, y);
                PRESS_AP.set(approval_at(id).map(|a| a.0).filter(|ap| approvals::ripe(approvals::Surface::Card, *ap)));
                PTR.set(Pointer { pressed: id, hover: id, focus: 0 });
                paint();
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = to_panel(lp);
                let id = hit(x, y);
                let pressed = PTR.get().pressed;
                PTR.set(Pointer { pressed: 0, hover: id, focus: 0 });
                let press_ap = PRESS_AP.take();
                paint();
                if id == 0 || id != pressed || PHASE.get() != Phase::Open {
                    return LRESULT(0);
                }
                match id {
                    K_CLOSE => close(),
                    K_EDIT | K_OVERVIEW => {
                        close();
                        crate::prehled::open(if id == K_EDIT { crate::prehled::View::NaListe } else { crate::prehled::View::Agenti });
                    }
                    _ if (K_AP..K_AP + 400).contains(&id) => {
                        let allow = (id - K_AP) % 2 == 1;
                        if let Some((ap, full)) = approval_at(id).filter(|a| Some(a.0) == press_ap && approvals::ripe(approvals::Surface::Card, a.0)) {
                            if allow && !full {
                                close();
                                crate::prehled::open(crate::prehled::View::Schvaleni);
                            } else {
                                approvals::answer(ap, if allow { Answer::Allow } else { Answer::Deny });
                            }
                        }
                        paint();
                    }
                    _ if (K_SWITCH..K_AP).contains(&id) => {
                        if let Some((_, open, _)) = row_of(id, K_SWITCH) {
                            // while the card still has the foreground, so the target may take it
                            lista::jump::open(&open);
                            close();
                        }
                    }
                    _ if (K_ROW..K_SWITCH).contains(&id) => {
                        if let Some((key, _, _)) = row_of(id, K_ROW) {
                            toggle_row(key);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                if let Ok(c) = LoadCursorW(None, if PTR.get().hover != 0 { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
                let view_h = PANEL.get().1 as f32 / SCALE.get() - HEAD_H - LIM_H - FOOT_H;
                let max = (CONTENT_H.get() - view_h).max(0.0);
                SCROLL.set((SCROLL.get() - delta / 120.0 * 48.0).clamp(0.0, max));
                paint();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
