//! The pop-up "Využití AI" above the strip. Sizes, fonts, colours and motion come from the approved
//! mockup (mockupy/index.html, Limity variant). The glass, painter and motion are shared (ui.rs).
//! Shown: running and just-finished sessions, and the limits. A click on a session opens its chat.

use crate::ui::*;
use crate::{refresh_now, Provider, SESSIONS, STATE};
use lista::limits::{LimitError, Window as LimitWindow};
use lista::sessions::{Agent, Session, State};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Instant, SystemTime};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_TICK: usize = 2;

// ---------- geometry (DIP, from the mockup's CSS) ----------
const W: f32 = 380.0;
const MAX_H: f32 = 640.0;
const ABOVE_TASKBAR: f32 = 8.0;
const HEADER_H: f32 = 48.0;
const PAD: f32 = 16.0;
const SEC_HEAD: f32 = 18.0;
const SEC_HEAD_GAP: f32 = 8.0;
const ROW_H: f32 = 56.0;
const ROW_GAP: f32 = 2.0;
const SCROLL_BOTTOM: f32 = 20.0;
/// Pinned footer: 1 px line + 10 + 28 px buttons + 10 (mockup .pop-footer).
const FOOTER_H: f32 = 49.0;
const ID_EDIT: u32 = 1;
const ID_OVERVIEW: u32 = 2;
/// ✕ of row i = base + 2i, ✓ = base + 2i + 1.
const ID_APPROVE_BASE: u32 = 100;

/// Room around the panel inside its window (DIP). None: without a shadow the window is the panel itself
/// (plus the 8 DIP gap below, for the open motion), so it swallows no clicks around the panel. The user found
/// the mockup's shadow (0 18px 48px .45), and even a faint one, to read as a blurred rim over light windows.
const MARGIN: f32 = 0.0;
const RADIUS: f32 = 10.0;
/// Dark tint over the live glass. The mockup has rgba(22,22,25,.8); the user asked twice for more see-through.
const TINT_ALPHA: f32 = 0.55;

static POPUP_RAW: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Hidden,
    Open,
    Closing,
}

thread_local! {
    static GLASS: RefCell<Option<Glass>> = const { RefCell::new(None) };
    static PHASE: Cell<Phase> = const { Cell::new(Phase::Hidden) };
    /// Counts animation starts, so a finished close does not hide a pop-up that was reopened meanwhile.
    static GEN: Cell<u64> = const { Cell::new(0) };
    static CLOSING_SINCE: Cell<Option<Instant>> = const { Cell::new(None) };
    static SCROLL: Cell<f32> = const { Cell::new(0.0) };
    static HOVER_REFRESH: Cell<bool> = const { Cell::new(false) };
    /// Index of the "Běží teď" row under the mouse.
    static HOVER_ROW: Cell<Option<usize>> = const { Cell::new(None) };
    /// Footer buttons: their places from the last paint, the one under the mouse, the one held down.
    static HITS: RefCell<Vec<Hit>> = const { RefCell::new(Vec::new()) };
    /// Per session row as last drawn: the pending request on it and whether it is shown whole.
    static ROW_AP: RefCell<Vec<Option<(u64, bool)>>> = const { RefCell::new(Vec::new()) };
    /// The request under the pressed ✕ / ✓ (a click counts only if the same request is there on release).
    static PRESS_AP: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    static POINTER: Cell<Pointer> = const { Cell::new(Pointer { hover: 0, pressed: 0, focus: 0 }) };
    static REFRESHING: Cell<bool> = const { Cell::new(false) };
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    /// Panel size in physical pixels.
    static PANEL: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

fn hwnd() -> Option<HWND> {
    let h = HWND(POPUP_RAW.load(Ordering::Relaxed) as *mut _);
    (!h.is_invalid()).then_some(h)
}

fn margin_px() -> f32 {
    (MARGIN * SCALE.get()).round()
}


// ---------- texts (Czech) ----------

fn tool_name(idx: usize) -> &'static str {
    ["Claude Code", "Codex", "Antigravity"][idx.min(2)]
}

pub(crate) fn error_text(e: &LimitError, idx: usize) -> String {
    match e {
        LimitError::NotSignedIn => format!("Nepřihlášeno. Přihlas se v {}.", tool_in(idx)),
        LimitError::Expired | LimitError::Rejected(_) => format!("Přihlášení vypršelo. Otevři {} a přihlas se.", tool_name(idx)),
        LimitError::Network => "Služba je nedostupná, zkusím to znovu.".into(),
        LimitError::Http(429) => "Služba chce zpomalit, zkusím to za pár minut.".into(),
        LimitError::Renewing => "Claude Code právě obnovuje přihlášení, zkusím to znovu.".into(),
        LimitError::Http(c) => format!("Služba vrátila chybu {c}, zkusím to znovu."),
        LimitError::Unexpected => "Nečekaná odpověď služby, zkusím to znovu.".into(),
    }
}

fn tool_in(idx: usize) -> &'static str {
    ["Claude Code", "Codexu", "Antigravity"][idx.min(2)]
}

// ---------- layout ----------

struct Model {
    providers: Vec<Provider>,
    sessions: Vec<Session>,
    day: std::sync::Arc<lista::activity::Day>,
    sys: crate::live::Sys,
    /// CPU, GPU, RAM switches of the current look.
    metrics: [bool; 3],
    /// Requests waiting for the user's OK.
    approvals: Vec<crate::approvals::Pending>,
}

fn model() -> Model {
    Model {
        providers: STATE.lock().unwrap().clone(),
        sessions: SESSIONS.lock().unwrap().clone(),
        day: crate::live::day(),
        sys: crate::live::sys(),
        metrics: crate::settings::get().chooser().metrics,
        approvals: crate::approvals::pending(),
    }
}

fn idle_agents(m: &Model) -> Vec<&'static str> {
    [Agent::Claude, Agent::Codex, Agent::Antigravity]
        .into_iter()
        .filter(|a| !m.sessions.iter().any(|s| s.agent == *a))
        .map(|a| match a {
            Agent::Claude => "Claude",
            Agent::Codex => "Codex",
            Agent::Antigravity => "Antigravity",
        })
        .collect()
}

fn block_h(p: &Provider) -> f32 {
    let l = p.last_ok.clone().unwrap_or_default();
    let meters = [l.short.is_some(), l.long.is_some()].iter().filter(|x| **x).count() as f32;
    let meters_h = if meters > 0.0 { meters * 4.0 + (meters - 1.0) * 4.0 + 6.0 } else { 0.0 };
    8.0 + 20.0 + meters_h + 6.0 + 16.0 + 8.0
}

fn sessions_h(m: &Model) -> f32 {
    let n = m.sessions.len() as f32;
    let rows = if n > 0.0 { n * ROW_H + (n - 1.0) * ROW_GAP } else { 0.0 };
    let idle = if idle_agents(m).is_empty() { 0.0 } else { 6.0 + 16.0 };
    PAD + SEC_HEAD + SEC_HEAD_GAP + rows + idle + PAD
}

fn limits_h(m: &Model) -> f32 {
    PAD + SEC_HEAD + SEC_HEAD_GAP + m.providers.iter().map(block_h).sum::<f32>() + PAD
}

/// Section "Systém": hidden when CPU, GPU and RAM are all switched off.
fn system_h(m: &Model) -> f32 {
    if m.metrics.iter().any(|x| *x) {
        1.0 + PAD + SEC_HEAD + 12.0 + 16.0 + 2.0 + 18.0 + PAD
    } else {
        0.0
    }
}

fn content_h(m: &Model) -> f32 {
    sessions_h(m) + 1.0 + limits_h(m) + system_h(m) + SCROLL_BOTTOM
}

// ---------- paint ----------

/// Redraws the text layer of the panel (the glass itself is the compositor's).
fn paint() {
    let (pw, ph) = PANEL.get();
    if pw <= 0 || ph <= 0 {
        return;
    }
    let m = model();
    let s = SCALE.get();
    crate::approvals::frame(crate::approvals::Surface::Popup);
    GLASS.with(|gc| {
        let gc = gc.borrow();
        let Some(glass) = gc.as_ref() else { return };
        let hits = glass.draw(s, POINTER.get(), |p| {
            let tile_px = (16.0 * s).round() as u32;
            let tiles: Vec<Option<ID2D1Bitmap>> = ["claude", "codex", "antigravity"].iter().map(|k| p.g.tile(p.rt, k, tile_px)).collect();
            let h = ph as f32 / s;
            // mockup: inset 0 1px rgba(255,255,255,.07)
            p.hline(RADIUS, 0.0, W - 2.0 * RADIUS, 0.07); // stays off the rounded corners
            draw_header(p, &m);
            p.hline(0.0, HEADER_H, W, 0.03);
            // clips the click targets too: nothing scrolled under the header or footer can be clicked
            p.push_clip(0.0, HEADER_H + 1.0, W, h - FOOTER_H - HEADER_H - 1.0);
            let mut y = HEADER_H + 1.0 - SCROLL.get();
            y = draw_sessions(p, &m, y);
            p.hline(0.0, y, W, 0.03);
            draw_limits(p, &m, y + 1.0, &tiles);
            if system_h(&m) > 0.0 {
                let sy = y + 1.0 + limits_h(&m);
                p.hline(0.0, sy, W, 0.03);
                draw_system(p, &m, sy + 1.0);
            }
            let view = h - HEADER_H - 1.0 - FOOTER_H;
            let total = content_h(&m);
            if total > view + 0.5 {
                let track = view - 8.0;
                let thumb = (track * view / total).max(24.0);
                let top = HEADER_H + 1.0 + 4.0 + (track - thumb) * (SCROLL.get() / (total - view)).clamp(0.0, 1.0);
                p.rrect(W - 7.0, top, 4.0, thumb, 2.0, 0xFFFFFF, 0.20);
            }
            p.pop_clip();
            // footer (mockup .pop-footer): "Upravit lištu" left, "Otevřít přehled" right
            let fy = h - FOOTER_H;
            p.hline(0.0, fy, W, 0.03);
            p.button(ID_EDIT, PAD, fy + 11.0, "Upravit lištu", Btn::Secondary, true, Some("sliders"), false);
            p.button(ID_OVERVIEW, W - PAD, fy + 11.0, "Otevřít přehled", Btn::Primary, true, None, true);
        });
        HITS.with(|h| *h.borrow_mut() = hits);
    });
    crate::approvals::frame_done(crate::approvals::Surface::Popup, PHASE.get() == Phase::Open);
}

fn draw_system(p: &P, m: &Model, top: f32) {
    p.text("Systém", 13.0, 600.0, SEC_HEAD, PAD, top + PAD, 200.0, INK1, Align::Left);
    let gap = 10.0;
    let cw = (W - 2.0 * PAD - 2.0 * gap) / 3.0;
    let y = top + PAD + SEC_HEAD + 12.0;
    for i in 0..3 {
        let x = PAD + i as f32 * (cw + gap);
        p.text(&crate::live::metric_label(i, true, &m.sys), 12.0, 400.0, 16.0, x, y, cw, INK3, Align::Left);
        let v = crate::live::metric_value(i, &m.sys);
        p.text(&v.map(fmt_pct).unwrap_or_else(|| "—".into()), 13.0, 600.0, 18.0, x, y + 18.0, cw - 60.0, INK1, Align::Left);
        let series: Vec<f64> = m.sys.series[i].iter().copied().collect();
        let (lo, hi) = crate::live::spark_window(&m.sys.series[i]);
        p.sparkline(x + cw - 56.0, y + 19.0, 56.0, 16.0, &series, lo, hi, METER);
    }
}

fn draw_header(p: &P, m: &Model) {
    p.text("Využití AI", 16.0, 600.0, 22.0, PAD, 13.0, 200.0, INK1, Align::Left);
    let bx = W - PAD - 32.0;
    if HOVER_REFRESH.get() {
        p.rrect(bx, 8.0, 32.0, 32.0, 16.0, 0xFFFFFF, 0.06);
    }
    p.icon("refresh", bx + 8.0, 16.0, 16.0, INK2);
    let newest = m.providers.iter().filter_map(|x| x.last_ok_at).max();
    let label = if REFRESHING.get() {
        "Aktualizuji…".to_owned()
    } else {
        match newest {
            Some(t) => format!("Aktualizováno {}", ago(SystemTime::now().duration_since(t).map(|d| d.as_secs() as i64).unwrap_or(0))),
            None => "Načítám…".to_owned(),
        }
    };
    p.text(&label, 12.0, 400.0, 16.0, bx - 6.0, 16.0, 200.0, INK3, Align::Right);
}

fn draw_sessions(p: &P, m: &Model, top: f32) -> f32 {
    let t = now_s();
    let working = m.sessions.iter().filter(|s| matches!(s.state, State::Working { .. })).count();
    p.text("Běží teď", 13.0, 600.0, SEC_HEAD, PAD, top + PAD, 200.0, INK1, Align::Left);
    p.text(&format!("{working} aktivní"), 12.0, 400.0, SEC_HEAD, W - PAD, top + PAD, 200.0, INK3, Align::Right);
    let mut y = top + PAD + SEC_HEAD + SEC_HEAD_GAP;
    let mut row_ap: Vec<Option<(u64, bool)>> = Vec::new();
    for (i, s) in m.sessions.iter().enumerate() {
        if i > 0 {
            y += ROW_GAP;
        }
        let done = matches!(s.state, State::Done { .. });
        let ap = m.approvals.iter().find(|a| a.agent == s.agent && !s.id.is_empty() && a.session == s.id);
        // mockup .v1-agent-row: radius 6, hover rgba(255,255,255,.05) on glass
        if HOVER_ROW.get() == Some(i) {
            p.rrect(PAD, y, W - 2.0 * PAD, ROW_H, 6.0, 0xFFFFFF, 0.05);
        }
        let q = P { alpha: if done { 0.7 } else { 1.0 }, ..*p };
        let x0 = PAD + 12.0;
        q.dot(x0, y + ROW_H / 2.0, if ap.is_some() { WARN } else if done { OK } else { RUN }, false);
        // right column: timer + tokens; while it waits for the user, the ✕ / ✓ pair instead
        let right = W - PAD - 12.0;
        let mut right_w: f32 = 0.0;
        if let Some(a) = ap {
            // ✓ only when the whole request fits on the row; otherwise it opens Přehled
            let line = format!("Čeká na tebe — Chce {} {}", a.what.split(' ').next().unwrap_or(""), a.detail);
            let mid_w = (right - 64.0 - (x0 + 18.0)).max(40.0);
            let full = a.complete && q.measure_line(&line, 13.0, 400.0).is_some_and(|lw| lw <= mid_w);
            if q.whole_in_view(y, ROW_H) {
                crate::approvals::seen(crate::approvals::Surface::Popup, a.id);
            }
            row_ap.push(Some((a.id, full)));
            right_w = q.decide_pair_ex(ID_APPROVE_BASE + 2 * i as u32, ID_APPROVE_BASE + 2 * i as u32 + 1, right - 54.0, y + (ROW_H - 24.0) / 2.0, full);
        } else {
            row_ap.push(None);
        }
        if ap.is_some() {
        } else if let State::Working { since } = s.state {
            let txt = clock(t - since);
            let tw = q.text(&txt, 13.0, 500.0, 18.0, right, y + 8.0, 80.0, INK1, Align::Right);
            q.icon("stopwatch", right - tw - 4.0 - 12.0, y + 8.0 + 3.0, 12.0, INK1);
            right_w = right_w.max(tw + 16.0);
        }
        let run = m.day.run(s.agent, &s.id);
        if let Some(n) = s.tokens.or(run.and_then(|r| r.tokens)).filter(|n| *n > 0 && ap.is_none()) {
            right_w = right_w.max(q.text(&tokens(n), 12.0, 400.0, 16.0, right, y + 30.0, 90.0, INK3, Align::Right));
        }
        let mid = x0 + 8.0 + 10.0;
        let mid_w = (right - (if right_w > 0.0 { right_w + 10.0 } else { 0.0 }) - mid).max(40.0);
        let pw = q.text(&s.project, 14.0, 500.0, 20.0, mid, y + 8.0, mid_w, INK1, Align::Left);
        if let Some(b) = &s.branch {
            if pw + 8.0 < mid_w {
                q.text(&format!("· {b}"), 12.0, 400.0, 20.0, mid + pw + 4.0, y + 8.5, mid_w - pw - 4.0, INK3, Align::Left);
            }
        }
        let l2 = match (ap, &s.state) {
            (Some(a), _) => format!("Čeká na tebe — Chce {} {}", a.what.split(' ').next().unwrap_or(""), a.detail),
            (None, st) => match *st {
            // "Co dělá": the session's last tool call ("Upravuje src/tray.rs")
            State::Working { .. } => format!("Pracuje — {}", run.and_then(|r| r.action.as_ref()).map(|a| a.text()).unwrap_or_else(|| s.agent.label().to_owned())),
            State::Done { at } => format!("Hotovo — {}", ago(t - at)),
            },
        };
        q.text(&l2, 13.0, 400.0, 18.0, mid, y + 30.0, mid_w, INK2, Align::Left);
        y += ROW_H;
    }
    ROW_AP.with(|r| {
        if let Ok(mut r) = r.try_borrow_mut() {
            *r = row_ap;
        }
    });
    let idle = idle_agents(m);
    if !idle.is_empty() {
        let x0 = PAD + 12.0;
        p.dot(x0, y + 6.0 + 8.0, STALE, true);
        p.text(&format!("{}: žádná běžící relace", join_cz(&idle)), 12.0, 400.0, 16.0, x0 + 16.0, y + 6.0, W - x0 - 16.0 - PAD, INK3, Align::Left);
        y += 22.0;
    }
    y + PAD
}

fn draw_limits(p: &P, m: &Model, top: f32, tiles: &[Option<ID2D1Bitmap>]) {
    let t = now_s();
    p.text("Limity", 13.0, 600.0, SEC_HEAD, PAD, top + PAD, 200.0, INK1, Align::Left);
    p.text("5h okno · týden", 12.0, 400.0, SEC_HEAD, W - PAD, top + PAD, 200.0, INK3, Align::Right);
    let mut y = top + PAD + SEC_HEAD + SEC_HEAD_GAP;
    for (i, pr) in m.providers.iter().enumerate() {
        let x = PAD + 12.0;
        let right = W - PAD - 12.0;
        let inner_w = right - x;
        let by = y + 8.0;
        // service tile + name
        if let Some(Some(bmp)) = tiles.get(i) {
            let s = p.s;
            let r = D2D_RECT_F { left: x * s, top: (by + 2.0) * s, right: (x + 16.0) * s, bottom: (by + 18.0) * s };
            unsafe { p.rt.DrawBitmap(bmp, Some(&r), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
        }
        p.text(pr.name, 14.0, 500.0, 20.0, x + 16.0 + 7.0, by, 150.0, INK1, Align::Left);

        let l = pr.last_ok.clone().unwrap_or_default();
        let stale = pr.error.is_some() && pr.last_ok.is_some();
        let has_data = pr.last_ok.is_some();
        let vals = [l.short.as_ref().map(|w| w.used_pct), l.long.as_ref().map(|w| w.used_pct)];
        if stale {
            // chip "Data před 2 h"
            let age = pr.last_ok_at.and_then(|a| SystemTime::now().duration_since(a).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            let label = format!("Data {}", ago(age));
            let tw = p.measure(&label, 12.0, 500.0);
            let cw = 8.0 + 12.0 + 4.0 + tw + 8.0;
            p.rrect(right - cw, by - 1.0, cw, 22.0, 11.0, 0xFFFFFF, 0.06);
            p.icon("clock", right - cw + 8.0, by + 4.0, 12.0, INK3);
            p.text(&label, 12.0, 500.0, 20.0, right - 8.0, by, tw + 2.0, INK1, Align::Right);
        } else if has_data {
            // "84 % · 38 %" with a warning icon at 80 % and above
            let txt = |v: Option<f64>| v.map(fmt_pct).unwrap_or_else(|| "—".into());
            let mut rx = right;
            rx -= p.text(&txt(vals[1]), 13.0, 600.0, 20.0, rx, by, 60.0, INK1, Align::Right) + 4.0;
            rx -= p.text("·", 13.0, 600.0, 20.0, rx, by, 10.0, INK3, Align::Right) + 4.0;
            rx -= p.text(&txt(vals[0]), 13.0, 600.0, 20.0, rx, by, 60.0, if vals[0].is_some() { INK1 } else { INK3 }, Align::Right);
            let main = vals[0].or(vals[1]).unwrap_or(0.0);
            if main >= 80.0 {
                p.icon("warn", rx - 4.0 - 12.0, by + 4.0, 12.0, if main >= 95.0 { CRIT } else { WARN });
            }
        }
        let mut cy = by + 20.0;
        if has_data {
            cy += 6.0;
            let mut first = true;
            for v in vals.into_iter().flatten() {
                if !first {
                    cy += 4.0;
                }
                first = false;
                p.meter(x, cy, inner_w, v, if stale { STALE } else { meter_color(v) });
                cy += 4.0;
            }
        }
        cy += 6.0;
        // meta line
        let meta = if let Some(e) = &pr.error {
            if stale {
                let last = vals.iter().map(|v| v.map(fmt_pct).unwrap_or_else(|| "—".into())).collect::<Vec<_>>().join(" · ");
                format!("Naposledy {last}. {}", error_text(e, i))
            } else {
                error_text(e, i)
            }
        } else if has_data {
            let mut parts = Vec::new();
            if let Some(LimitWindow { resets_at: Some(r), .. }) = &l.short {
                parts.push(format!("5h reset {}", in_time(r - t)));
            }
            if let Some(LimitWindow { resets_at: Some(r), .. }) = &l.long {
                parts.push(if l.short.is_some() { format!("týden {}", on_day(*r)) } else { format!("Týdenní reset {}", on_day(*r)) });
            }
            parts.join(" · ")
        } else {
            "Načítám…".into()
        };
        p.text(&meta, 12.0, 400.0, 16.0, x, cy, inner_w, INK3, Align::Left);
        y += block_h(pr);
    }
}

// ---------- window ----------

/// Panel size in physical pixels for the current content, and how much of it scrolls (DIP).
fn layout_size(scale: f32, max_h_px: i32) -> (i32, i32, f32) {
    let m = model();
    let want = HEADER_H + 1.0 + content_h(&m) + FOOTER_H;
    let max_h = (MAX_H * scale).min(max_h_px as f32);
    let h = (want * scale).min(max_h);
    ((W * scale).round() as i32, h.round() as i32, want * scale - h)
}

/// Puts the window (panel plus shadow room) above the strip, right edges aligned. Returns the scroll range.
fn place(popup: HWND, strip: HWND) -> f32 {
    unsafe {
        let scale = GetDpiForWindow(strip) as f32 / 96.0;
        SCALE.set(scale);
        let mut sr = RECT::default();
        let _ = GetWindowRect(strip, &mut sr);
        let mut tr = sr;
        if let Some(tray) = crate::tray() {
            let _ = GetWindowRect(tray, &mut tr);
        }
        let gap = (ABOVE_TASKBAR * scale).round() as i32;
        let m = margin_px() as i32;
        let bottom = tr.top - gap;
        let (w, h, overflow) = layout_size(scale, bottom - (12.0 * scale) as i32);
        let px = (sr.right - w).max(tr.left + (8.0 * scale) as i32);
        let py = bottom - h;
        let _ = SetWindowPos(popup, Some(HWND_TOPMOST), px - m, py - m, w + 2 * m, h + m + gap, SWP_NOACTIVATE);
        PANEL.set((w, h));
        GLASS.with(|gc| {
            if let Some(g) = gc.borrow_mut().as_mut() {
                let _ = g.layout(w, h, RADIUS * scale, TINT_ALPHA);
            }
        });
        overflow / scale
    }
}

/// New activity data: the "Co dělá" lines change; the timer repaints anyway, so only a cheap repaint.
pub fn on_activity() {
    if PHASE.get() == Phase::Open {
        paint();
    }
}

pub fn on_data() {
    REFRESHING.set(false);
    if PHASE.get() != Phase::Open {
        return;
    }
    if let (Some(h), Some(strip)) = (hwnd(), crate::strip()) {
        let max = place(h, strip);
        SCROLL.set(SCROLL.get().clamp(0.0, max.max(0.0)));
        paint();
    }
}

/// Opens (from wherever the panel is now) or closes the panel, as the mockup's flyout (ui::POPUP_MOTION).
fn animate(open: bool) {
    let ticket = GEN.get() + 1;
    GEN.set(ticket);
    GLASS.with(|gc| {
        if let Some(g) = gc.borrow().as_ref() {
            g.animate(open, &POPUP_MOTION, SCALE.get(), Some((closed, ticket)));
        } else if !open {
            closed(ticket);
        }
    });
}

/// The close animation ended: hide the window, unless the pop-up was reopened meanwhile.
fn closed(ticket: u64) {
    if GEN.get() != ticket || PHASE.get() != Phase::Closing {
        return;
    }
    PHASE.set(Phase::Hidden);
    crate::approvals::hidden(crate::approvals::Surface::Popup);
    if let Some(h) = hwnd() {
        unsafe {
            let _ = KillTimer(Some(h), TIMER_TICK);
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

pub fn is_open() -> bool {
    PHASE.get() == Phase::Open
}

pub(crate) fn close() {
    if PHASE.get() != Phase::Open {
        return;
    }
    PHASE.set(Phase::Closing);
    CLOSING_SINCE.set(Some(Instant::now()));
    animate(false);
    crate::hud::update();
    crate::toast::retry_soon();
}

fn open(strip: HWND) {
    let Some(h) = hwnd().or_else(create) else { return };
    let from_hidden = PHASE.get() == Phase::Hidden;
    if from_hidden {
        SCROLL.set(0.0);
        HOVER_REFRESH.set(false);
        HOVER_ROW.set(None);
        POINTER.set(Pointer::default());
    }
    place(h, strip);
    paint();
    if from_hidden {
        // start where the close ends: invisible, 8 px lower, 97 %
        GLASS.with(|gc| {
            if let Some(g) = gc.borrow().as_ref() {
                g.closed_pose(&POPUP_MOTION, SCALE.get());
            }
        });
    }
    PHASE.set(Phase::Open);
    unsafe {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        SetTimer(Some(h), TIMER_TICK, 1000, None);
    }
    animate(true);
    crate::hud::update();
    crate::toast::update();
}

/// Click on the strip: open, or close when open.
pub fn toggle(strip: HWND) {
    match PHASE.get() {
        Phase::Open => close(),
        // The click that took the focus away (and started this close) must not reopen it.
        Phase::Closing if CLOSING_SINCE.get().is_some_and(|t| t.elapsed().as_millis() < 250) => {}
        Phase::Closing | Phase::Hidden => open(strip),
    }
}

fn create() -> Option<HWND> {
    let h = glass_window(w!("ListaPopup"), w!("Využití AI"), Some(popup_proc))?;
    match Glass::new(h) {
        Ok(g) => {
            GLASS.with(|gc| *gc.borrow_mut() = Some(g));
            POPUP_RAW.store(h.0 as isize, Ordering::Relaxed);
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

/// Window pixel -> panel DIP.
fn to_panel(lp: LPARAM) -> (f32, f32) {
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32);
    let m = margin_px();
    let s = SCALE.get();
    ((x - m) / s, (y - m) / s)
}

fn in_panel(x: f32, y: f32) -> bool {
    let (_, ph) = PANEL.get();
    x >= 0.0 && x <= W && y >= 0.0 && y <= ph as f32 / SCALE.get()
}

/// The session row at a panel point; a click there opens that session's chat or window.
/// The request drawn under a ✕ / ✓ button: (id, shown whole).
fn approval_at(btn: u32) -> Option<(u64, bool)> {
    if btn < ID_APPROVE_BASE {
        return None;
    }
    let i = ((btn - ID_APPROVE_BASE) / 2) as usize;
    ROW_AP.with(|r| r.try_borrow().ok().and_then(|r| r.get(i).copied().flatten()))
}

fn row_hit(x: f32, y: f32, m: &Model) -> Option<usize> {
    if y <= HEADER_H + 1.0 || y >= PANEL.get().1 as f32 / SCALE.get() - FOOTER_H || !(PAD..=W - PAD).contains(&x) {
        return None;
    }
    let top = HEADER_H + 1.0 - SCROLL.get() + PAD + SEC_HEAD + SEC_HEAD_GAP;
    if y < top {
        return None;
    }
    let i = ((y - top) / (ROW_H + ROW_GAP)) as usize;
    (i < m.sessions.len() && y - top - i as f32 * (ROW_H + ROW_GAP) <= ROW_H).then_some(i)
}

fn refresh_button_hit(x: f32, y: f32) -> bool {
    let bx = W - PAD - 32.0;
    x >= bx && x <= bx + 32.0 && (8.0..=40.0).contains(&y)
}

extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    close();
                }
                // the default handling gives the activated window the keyboard focus (needed for Esc)
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                close();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_TICK => {
                if PHASE.get() == Phase::Open {
                    paint();
                }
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
                let hit = refresh_button_hit(x, y);
                let row = row_hit(x, y, &model());
                let btn = HITS.with(|h| hit_at(&h.borrow(), x, y));
                let mut ptr = POINTER.get();
                if hit != HOVER_REFRESH.get() || row != HOVER_ROW.get() || btn != ptr.hover {
                    HOVER_REFRESH.set(hit);
                    HOVER_ROW.set(row);
                    ptr.hover = btn;
                    POINTER.set(ptr);
                    paint();
                }
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let ptr = POINTER.replace(Pointer::default());
                if HOVER_REFRESH.replace(false) | HOVER_ROW.replace(None).is_some() | (ptr.hover != 0) {
                    paint();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                // the shadow room around the panel counts as outside
                let (x, y) = to_panel(lp);
                if !in_panel(x, y) {
                    close();
                } else {
                    let btn = HITS.with(|h| hit_at(&h.borrow(), x, y));
                    // a press counts only on a request that has already been there for a moment
                    PRESS_AP.set(approval_at(btn).map(|a| a.0).filter(|id| crate::approvals::ripe(crate::approvals::Surface::Popup, *id)));
                    if btn != 0 {
                        POINTER.set(Pointer { pressed: btn, ..POINTER.get() });
                        paint();
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = to_panel(lp);
                let pressed = POINTER.get().pressed;
                if pressed != 0 {
                    POINTER.set(Pointer { pressed: 0, ..POINTER.get() });
                    paint();
                }
                let btn = HITS.with(|h| hit_at(&h.borrow(), x, y));
                let press_ap = PRESS_AP.take();
                if PHASE.get() == Phase::Open && refresh_button_hit(x, y) {
                    REFRESHING.set(true);
                    refresh_now();
                    paint();
                } else if PHASE.get() == Phase::Open && btn >= ID_APPROVE_BASE && btn == pressed {
                    // answer exactly the request that was under the press, if it is still there, has been
                    // on screen for a moment, and is shown whole (else ✓ opens it in Přehled)
                    let allow = (btn - ID_APPROVE_BASE) % 2 == 1;
                    if let Some((id, full)) = approval_at(btn).filter(|a| Some(a.0) == press_ap && crate::approvals::ripe(crate::approvals::Surface::Popup, a.0)) {
                        if allow && !full {
                            close();
                            crate::prehled::open(crate::prehled::View::Schvaleni);
                        } else {
                            crate::approvals::answer(id, if allow { crate::approvals::Answer::Allow } else { crate::approvals::Answer::Deny });
                        }
                    }
                    paint();
                } else if PHASE.get() == Phase::Open && (btn == ID_EDIT || btn == ID_OVERVIEW) && btn == pressed {
                    // both close the pop-up first, then open Přehled (mockup)
                    close();
                    crate::prehled::open(if btn == ID_EDIT { crate::prehled::View::NaListe } else { crate::prehled::View::Agenti });
                } else if PHASE.get() == Phase::Open && refresh_button_hit(x, y) {
                    REFRESHING.set(true);
                    refresh_now();
                    paint();
                } else if PHASE.get() == Phase::Open {
                    let m = model();
                    if let Some(i) = row_hit(x, y, &m) {
                        // while the pop-up still has the foreground, so the target may take it
                        lista::jump::open(&m.sessions[i].open);
                        close();
                    }
                }
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                // mockup: cursor pointer on the rows and the refresh button
                let pointer = HOVER_ROW.get().is_some() || HOVER_REFRESH.get() || POINTER.get().hover != 0;
                if let Ok(c) = LoadCursorW(None, if pointer { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
                let visible_h = PANEL.get().1 as f32 / SCALE.get();
                let max = (HEADER_H + 1.0 + content_h(&model()) + FOOTER_H - visible_h).max(0.0);
                SCROLL.set((SCROLL.get() - delta / 120.0 * 48.0).clamp(0.0, max));
                paint();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
