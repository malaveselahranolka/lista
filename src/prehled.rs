//! Přehled (mockup sec. 1 and 2): the dashboard window above the strip. Sidebar with eight views:
//! Agenti (tiles, chart, sessions table), Živý průběh, Ke schválení, Chyby, Projekty, Upozornění,
//! Limity and Na liště (the strip chooser). Everything is drawn on one glass surface.

use crate::approvals::{self, Answer, Pending};
use crate::settings::{self, Place, Style};
use crate::ui::*;
use lista::activity::{Day, StepState};
use lista::sessions::{Agent, Open, Session, State};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_BACK, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Agenti,
    Zivy,
    Schvaleni,
    Chyby,
    Projekty,
    Upozorneni,
    Limity,
    NaListe,
}

const VIEWS: [(View, &str, &str); 8] = [
    (View::Agenti, "Agenti", "nav-agenti"),
    (View::Zivy, "Živý průběh", "nav-zivy"),
    (View::Schvaleni, "Ke schválení", "nav-schvaleni"),
    (View::Chyby, "Chyby", "nav-chyby"),
    (View::Projekty, "Projekty", "nav-projekty"),
    (View::Upozorneni, "Upozornění", "nav-upozorneni"),
    (View::Limity, "Limity", "gauge"),
    (View::NaListe, "Na liště", "sliders"),
];

/// Opens Přehled on view `wparam` (0–7); the control window forwards it. Lets a script show any view.
pub const WM_APP_OVERVIEW: u32 = WM_APP + 9;
/// Posted from WM_ACTIVATE: the surfaces re-check `covers()` once the foreground has really moved.
const WM_APP_FOCUS: u32 = WM_APP + 31;

pub fn open_index(i: usize) {
    open(VIEWS[i.min(VIEWS.len() - 1)].0);
}

const W: f32 = 1196.0;
const SIDE: f32 = 200.0;
const MX: f32 = SIDE + 20.0;
const MW: f32 = W - MX - 20.0;
const VY: f32 = 16.0 + 52.0 + 12.0;
const TINT: f32 = 0.70;
const TIMER_TICK: usize = 1;

// click targets
const ID_CLOSE: u32 = 1;
const ID_PAUSE: u32 = 2;
const ID_NAV: u32 = 10;
const ID_SEARCH: u32 = 30;
const ID_FILTER: u32 = 31;
const ID_CSV: u32 = 32;
const ID_SORT: u32 = 33;
const ID_HEAD_CHECK: u32 = 34;
const ID_CHART_MENU: u32 = 35;
const ID_KPI_MENU: u32 = 40;
const ID_KPI_RESTORE: u32 = 44;
const ID_FILTER_ROW: u32 = 50;
const ID_MENU_ITEM: u32 = 60;
const ID_CHART_COL: u32 = 200;
/// Table row i: base + 8i (+0 row, +1 checkbox, +2 ✕, +3 ✓, +5 kebab).
const ID_ROW: u32 = 1000;
const ID_APPROVAL: u32 = 3000;
const ID_FAILURE: u32 = 4000;
const ID_PROJECT: u32 = 5000;
const ID_THRESHOLD: u32 = 6000;
const ID_ALERT: u32 = 6010;
const ID_TEST_ALERT: u32 = 6020;
const ID_STYLE: u32 = 7000;
const ID_SERVICE: u32 = 7010;
const ID_AGENTS: u32 = 7013;
const ID_METRIC: u32 = 7014;
const ID_PLACE: u32 = 7020;
const ID_SHORTCUT: u32 = 7030;

const AGENTS: [(Agent, &str, &str); 3] = [(Agent::Claude, "Claude Code", "claude"), (Agent::Codex, "Codex", "codex"), (Agent::Antigravity, "Antigravity", "antigravity")];

fn agent_index(a: Agent) -> usize {
    AGENTS.iter().position(|x| x.0 == a).unwrap_or(0)
}

#[derive(Clone, Copy)]
enum Menu {
    Tile(usize, f32, f32),
    Legend(f32, f32),
    Row(usize, f32, f32),
}

#[derive(Clone)]
struct Ui {
    view: View,
    scroll: f32,
    table_scroll: f32,
    ptr: Pointer,
    search: String,
    search_focus: bool,
    filter_open: bool,
    agents_on: [bool; 3],
    /// 0 as listed, 1 most tokens first, 2 fewest first.
    sort: u8,
    ticked: Vec<String>,
    hidden_rows: Vec<String>,
    hidden_tiles: [bool; 4],
    legend: bool,
    menu: Option<Menu>,
    /// A button showing a result for a moment: (id, since, label).
    flash: Option<(u32, Instant, String)>,
    paused: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Ui {
            view: View::Agenti,
            scroll: 0.0,
            table_scroll: 0.0,
            ptr: Pointer::default(),
            search: String::new(),
            search_focus: false,
            filter_open: false,
            agents_on: [true; 3],
            sort: 0,
            ticked: Vec::new(),
            hidden_rows: Vec::new(),
            hidden_tiles: [false; 4],
            legend: true,
            menu: None,
            flash: None,
            paused: false,
        }
    }
}

/// What the last paint laid out, for the clicks.
#[derive(Default)]
struct Out {
    /// Per table row: key, where a click goes, and the pending request on it (id, shown whole).
    rows: Vec<(String, Open, Option<(u64, bool)>)>,
    content_h: f32,
    view_h: f32,
    table: [f32; 4],
    table_content_h: f32,
    approvals: Vec<(u64, bool)>,
    failures: Vec<(Open, String)>,
    projects: Vec<String>,
}

struct St {
    hwnd: HWND,
    glass: Rc<Glass>,
    shown: bool,
    epoch: u64,
    size: (i32, i32),
    scale: f32,
    h: f32,
    ui: Ui,
    hits: Vec<Hit>,
    out: Out,
    frozen: Option<Rc<Data>>,
    /// The request under the pressed button; a click answers it only if it is still the one there.
    press_ap: Option<u64>,
}

/// The request drawn under a ✕ / ✓ / Povolit / Zamítnout target: (id, shown whole).
fn ap_for_hit(out: &Out, id: u32) -> Option<(u64, bool)> {
    if (ID_ROW..ID_APPROVAL).contains(&id) && matches!((id - ID_ROW) % 8, 2 | 3) {
        out.rows.get(((id - ID_ROW) / 8) as usize).and_then(|r| r.2)
    } else if (ID_APPROVAL..ID_FAILURE).contains(&id) {
        out.approvals.get(((id - ID_APPROVAL) / 2) as usize).copied()
    } else {
        None
    }
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
}

/// The state, borrowed for a moment; None while borrowed already. Never call a window function
/// (SetWindowPos, ShowWindow, …) inside: it re-enters the window procedure.
fn with_st<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.as_mut().map(f)))
}

// ---------- data ----------

struct Data {
    now: i64,
    sessions: Vec<Session>,
    day: Arc<Day>,
    pending: Vec<Pending>,
    decided: Vec<approvals::Decided>,
    providers: Vec<crate::Provider>,
}

fn fresh() -> Rc<Data> {
    Rc::new(Data {
        now: now_s(),
        sessions: crate::SESSIONS.lock().unwrap().clone(),
        day: crate::live::day(),
        pending: approvals::pending(),
        decided: approvals::decided(),
        providers: crate::STATE.lock().unwrap().clone(),
    })
}

struct Row {
    key: String,
    agent: Agent,
    project: String,
    branch: Option<String>,
    model: Option<String>,
    /// 0 working, 1 waiting for the user, 2 done, 3 failed.
    status: u8,
    tools: Option<u32>,
    glyph: Vec<f32>,
    context: Option<f64>,
    tokens: Option<u64>,
    action: String,
    pending: Option<Pending>,
    running: Option<i64>,
    dur: i64,
    open: Open,
    last: i64,
}

fn row_key(a: Agent, id: &str, project: &str) -> String {
    format!("{a:?}|{id}|{project}")
}

/// Tool calls of the 20 minutes before `end` in five 4-minute bars, 2–14 px.
fn glyph(times: &[i64], end: i64) -> Vec<f32> {
    let mut c = [0u32; 5];
    for t in times {
        let age = end - t;
        if (0..1200).contains(&age) {
            c[4 - (age / 240) as usize] += 1;
        }
    }
    let m = c.iter().copied().max().unwrap_or(0);
    c.iter().map(|v| if m == 0 { 2.0 } else { 2.0 + 12.0 * *v as f32 / m as f32 }).collect()
}

fn all_rows(d: &Data) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    for r in &d.day.runs {
        let same = |a: Agent, id: &str| a == r.agent && !r.id.is_empty() && id == r.id;
        let s = d.sessions.iter().find(|s| same(s.agent, &s.id));
        let pending = d.pending.iter().find(|a| same(a.agent, &a.session)).cloned();
        let running = s.and_then(|s| match s.state {
            State::Working { since } => Some(since),
            State::Done { .. } => None,
        });
        let status = if pending.is_some() {
            1
        } else if running.is_some() {
            0
        } else if r.failed {
            3
        } else {
            2
        };
        let end = if status <= 1 { d.now } else { r.last };
        let action = match status {
            1 => pending.as_ref().map(|a| a.detail.clone()).unwrap_or_default(),
            0 => r.action.as_ref().map(|a| a.text()).unwrap_or_default(),
            3 => format!("Chyba {}", ago(d.now - r.last)),
            _ => format!("Hotovo {}", ago(d.now - r.last)),
        };
        let open = match (&r.open, s) {
            (Open::Nothing, Some(s)) => s.open.clone(),
            (o, _) => o.clone(),
        };
        out.push(Row {
            key: row_key(r.agent, &r.id, &r.project),
            agent: r.agent,
            project: r.project.clone(),
            branch: r.branch.clone(),
            model: r.model.clone(),
            status,
            tools: r.tools,
            glyph: glyph(&r.tool_times, end),
            context: r.context,
            tokens: r.tokens.or(s.and_then(|s| s.tokens)),
            action,
            pending,
            running,
            dur: (r.last - r.started).max(0),
            open,
            last: r.last,
        });
    }
    for s in &d.sessions {
        if out.iter().any(|row| row.agent == s.agent && row.key == row_key(s.agent, &s.id, &s.project)) {
            continue;
        }
        if !s.id.is_empty() && d.day.runs.iter().any(|r| r.agent == s.agent && r.id == s.id) {
            continue;
        }
        let (running, last) = match s.state {
            State::Working { since } => (Some(since), d.now),
            State::Done { at } => (None, at),
        };
        let pending = d.pending.iter().find(|a| a.agent == s.agent && !s.id.is_empty() && a.session == s.id).cloned();
        out.push(Row {
            key: row_key(s.agent, &s.id, &s.project),
            agent: s.agent,
            project: s.project.clone(),
            branch: s.branch.clone(),
            model: None,
            status: if pending.is_some() { 1 } else if running.is_some() { 0 } else { 2 },
            tools: None,
            glyph: vec![2.0; 5],
            context: None,
            tokens: s.tokens,
            action: match (&pending, running) {
                (Some(a), _) => a.detail.clone(),
                (None, Some(_)) => String::new(),
                (None, None) => format!("Hotovo {}", ago(d.now - last)),
            },
            pending,
            running,
            dur: running.map(|t| d.now - t).unwrap_or(0),
            open: s.open.clone(),
            last,
        });
    }
    // running and waiting first, then the most recent
    out.sort_by(|a, b| (a.status >= 2).cmp(&(b.status >= 2)).then(b.last.cmp(&a.last)));
    out
}

fn visible_rows(d: &Data, ui: &Ui) -> Vec<Row> {
    let q = ui.search.trim().to_lowercase();
    let mut rows: Vec<Row> = all_rows(d)
        .into_iter()
        .filter(|r| ui.agents_on[agent_index(r.agent)] && !ui.hidden_rows.contains(&r.key) && (q.is_empty() || r.project.to_lowercase().contains(&q)))
        .collect();
    match ui.sort {
        1 => rows.sort_by(|a, b| b.tokens.unwrap_or(0).cmp(&a.tokens.unwrap_or(0))),
        2 => rows.sort_by(|a, b| a.tokens.unwrap_or(0).cmp(&b.tokens.unwrap_or(0))),
        _ => {}
    }
    rows
}

/// Chart and table colours: the four projects with the most tokens today, the rest grey.
fn project_color(d: &Data, project: &str) -> u32 {
    d.day.buckets.iter().take(4).position(|(p, _)| p == project).map(|i| SERIES[i]).unwrap_or(0x8A8A8A)
}

fn status_look(s: u8) -> (u32, &'static str) {
    match s {
        0 => (RUN, "Pracuje"),
        1 => (WARN, "Čeká na tebe"),
        3 => (CRIT, "Chyba"),
        _ => (OK, "Hotovo"),
    }
}

// ---------- window ----------

fn scale_of(h: HWND) -> f32 {
    unsafe { GetDpiForWindow(h) as f32 / 96.0 }.max(1.0)
}

pub fn is_open() -> bool {
    with_st(|s| s.shown).unwrap_or(false)
}

/// Přehled is open and in front: the pop-ups and alerts step aside. Behind other windows it covers nothing.
pub fn covers() -> bool {
    with_st(|s| s.shown && unsafe { GetForegroundWindow() } == s.hwnd).unwrap_or(false)
}

/// Its own window: a taskbar button with the app mark, Alt+Tab, not always on top, moved by its header.
fn make_standalone(h: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, (ex & !((WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize)) | WS_EX_APPWINDOW.0 as isize);
        // minimize from the taskbar button; the system menu gives the button's "Zavřít okno"
        let st = GetWindowLongPtrW(h, GWL_STYLE);
        SetWindowLongPtrW(h, GWL_STYLE, st | (WS_MINIMIZEBOX.0 | WS_SYSMENU.0) as isize);
        let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        for (which, px) in [(1usize, 32), (0usize, 16)] {
            if let Some(icon) = mark_icon(px) {
                SendMessageW(h, WM_SETICON, Some(WPARAM(which)), Some(LPARAM(icon.0 as isize)));
            }
        }
    }
}

/// The header band (both columns, above the views) moves the window, except where a control sits.
const DRAG_H: f32 = VY;

fn ensure() -> bool {
    match ST.with(|c| c.try_borrow().map(|c| c.is_some())) {
        Ok(true) => return true,
        Ok(false) => {}
        Err(_) => return false,
    }
    let Some(h) = glass_window(w!("ListaPrehled"), w!("Lišta – přehled"), Some(proc)) else { return false };
    make_standalone(h);
    match Glass::new(h) {
        Ok(g) => {
            let st = St { hwnd: h, glass: Rc::new(g), shown: false, epoch: 0, size: (0, 0), scale: 1.0, h: 760.0, ui: Ui::default(), hits: Vec::new(), out: Out::default(), frozen: None, press_ap: None };
            ST.with(|c| *c.borrow_mut() = Some(st));
            true
        }
        Err(_) => unsafe {
            let _ = DestroyWindow(h);
            false
        },
    }
}

/// Opens Přehled on a view (or switches the view when it is open).
pub fn open(v: View) {
    if !ensure() {
        return;
    }
    let was = is_open();
    with_st(|s| {
        if !was {
            s.ui.ptr = Pointer::default();
            s.ui.search_focus = false;
            s.ui.table_scroll = 0.0;
        }
        s.ui.view = v;
        s.ui.scroll = 0.0;
        s.ui.menu = None;
        s.ui.filter_open = false;
        s.shown = true;
        s.epoch += 1;
    });
    place();
    paint();
    let Some((h, g, sc)) = with_st(|s| (s.hwnd, s.glass.clone(), s.scale)) else { return };
    if !was {
        g.closed_pose(&DRAWER_MOTION, sc);
    }
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        if GetForegroundWindow() != h {
            // Windows refused the focus (another app holds it): at least come up in front of it
            let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, f);
            let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, f);
        }
        let _ = SetFocus(Some(h));
        SetTimer(Some(h), TIMER_TICK, 1000, None);
    }
    if !was {
        g.animate(true, &DRAWER_MOTION, sc, None);
    }
    crate::hud::update();
    crate::toast::update();
    crate::pill::update();
}

pub(crate) fn close() {
    approvals::hidden(approvals::Surface::Prehled);
    let go = with_st(|s| {
        s.shown.then(|| {
            s.shown = false;
            s.epoch += 1;
            s.ui.menu = None;
            s.ui.filter_open = false;
            (s.hwnd, s.glass.clone(), s.epoch, s.scale)
        })
    })
    .flatten();
    let Some((h, g, epoch, sc)) = go else { return };
    unsafe {
        let _ = KillTimer(Some(h), TIMER_TICK);
    }
    g.animate(false, &DRAWER_MOTION, sc, Some((closed, epoch)));
    crate::hud::update();
    crate::toast::retry_soon();
    crate::pill::update();
}

fn closed(ticket: u64) {
    if let Some(h) = with_st(|s| (!s.shown && s.epoch == ticket).then_some(s.hwnd)).flatten() {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// New data, settings or decisions: repaint (unless paused).
pub fn refresh() {
    if is_open() {
        paint();
    }
}

fn place() {
    let Some(tray) = crate::tray() else { return };
    let Some((h, size)) = with_st(|s| (s.hwnd, s.size)) else { return };
    let s = scale_of(tray);
    let mut tr = RECT::default();
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetWindowRect(tray, &mut tr);
        let _ = GetMonitorInfoW(MonitorFromWindow(tray, MONITOR_DEFAULTTOPRIMARY), &mut mi);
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
    let bottom = tr.top - (8.0 * s).round() as i32;
    // height min(760, screen - 72): 56 below (taskbar + 8), 16 above
    let mut s = s;
    let mut hd = (760.0f32).min((bottom - mi.rcMonitor.top) as f32 / s - 16.0).max(400.0);
    let (mut w, mut ht) = ((W * s).round() as i32, (hd * s).round() as i32);
    let mut x = (right - w).max(mi.rcWork.left + (8.0 * s) as i32);
    let mut y = bottom - ht;
    // where the user moved it, kept inside that monitor's work area
    if let Some((px, py)) = settings::get().prehled_pos {
        let mut wm = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut dx, mut dy) = (96u32, 96u32);
        unsafe {
            let mon = MonitorFromPoint(POINT { x: px + 40, y: py + 20 }, MONITOR_DEFAULTTONEAREST);
            let _ = GetMonitorInfoW(mon, &mut wm);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        }
        let wa = wm.rcWork;
        s = (dx as f32 / 96.0).max(1.0);
        hd = (760.0f32).min((wa.bottom - wa.top) as f32 / s - 16.0).max(400.0);
        (w, ht) = ((W * s).round() as i32, (hd * s).round() as i32);
        x = px.clamp(wa.left, (wa.right - w).max(wa.left));
        y = py.clamp(wa.top, (wa.bottom - ht).max(wa.top));
    }
    unsafe {
        let _ = SetWindowPos(h, None, x, y, w, ht, SWP_NOACTIVATE | SWP_NOZORDER);
    }
    with_st(|st| {
        st.scale = s;
        st.h = hd;
        if size != (w, ht) {
            st.size = (w, ht);
            if let Some(g) = Rc::get_mut(&mut st.glass) {
                let _ = g.layout(w, ht, 10.0 * s, TINT);
            }
        }
    });
}

fn paint() {
    let Some((glass, ui, scale, h, frozen)) = with_st(|s| (s.glass.clone(), s.ui.clone(), s.scale, s.h, s.frozen.clone())) else { return };
    let data = frozen.unwrap_or_else(fresh);
    let mut out = Out::default();
    approvals::frame(approvals::Surface::Prehled);
    let hits = glass.draw(scale, ui.ptr, |p| draw(p, &ui, &data, h, &mut out));
    // a request counts as shown only while Přehled is in front (not behind other windows, not minimized)
    approvals::frame_done(approvals::Surface::Prehled, covers());
    with_st(|s| {
        s.hits = hits;
        s.out = out;
    });
}

extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ACTIVATE => {
                // its own window now: it stays open behind others; the pop-ups and alerts follow its focus
                let r = DefWindowProcW(h, msg, wp, lp);
                let _ = PostMessageW(Some(h), WM_APP_FOCUS, WPARAM(0), LPARAM(0));
                r
            }
            WM_APP_FOCUS => {
                paint();
                crate::hud::update();
                crate::toast::retry_soon();
                crate::pill::update();
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => {
                // a click that brings Přehled to the front does only that: under it may be "Povolit" for a
                // request the user could not see (the header still drags at once)
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT && GetForegroundWindow() != h {
                    LRESULT(MA_ACTIVATEANDEAT as isize)
                } else {
                    DefWindowProcW(h, msg, wp, lp)
                }
            }
            WM_NCHITTEST => {
                let r = DefWindowProcW(h, msg, wp, lp);
                if r.0 != HTCLIENT as isize {
                    return r;
                }
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = ScreenToClient(h, &mut pt);
                let sc = scale_of(h);
                let (x, y) = (pt.x as f32 / sc, pt.y as f32 / sc);
                let on_control = with_st(|s| hit_at(&s.hits, x, y) != 0).unwrap_or(true);
                if y < DRAG_H && !on_control {
                    LRESULT(HTCAPTION as isize)
                } else {
                    r
                }
            }
            WM_NCMOUSEMOVE => {
                // the pointer left a control for the header band
                if with_st(|s| std::mem::take(&mut s.ui.ptr.hover) != 0).unwrap_or(false) {
                    paint();
                }
                DefWindowProcW(h, msg, wp, lp)
            }
            WM_EXITSIZEMOVE => {
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                settings::update_quiet(|s| s.prehled_pos = Some((r.left, r.top)));
                LRESULT(0)
            }
            WM_DPICHANGED => {
                // moved onto a monitor with another scale: lay it out again there
                let r = *(lp.0 as *const RECT);
                settings::update_quiet(|s| s.prehled_pos = Some((r.left, r.top)));
                place();
                paint();
                LRESULT(0)
            }
            WM_CLOSE => {
                // the taskbar button's "Zavřít okno": hide like ✕, the window lives on
                close();
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(h, &mut ps);
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_TIMER if wp.0 == TIMER_TICK => {
                if with_st(|s| s.shown && !s.ui.paused).unwrap_or(false) {
                    paint();
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let sc = scale_of(h);
                let (x, y) = lparam_xy(lp, sc);
                let changed = with_st(|s| {
                    let hit = hit_at(&s.hits, x, y);
                    let c = hit != s.ui.ptr.hover;
                    s.ui.ptr.hover = hit;
                    c
                })
                .unwrap_or(false);
                if changed {
                    paint();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp, scale_of(h));
                with_st(|s| {
                    let hit = hit_at(&s.hits, x, y);
                    s.ui.ptr.pressed = hit;
                    s.press_ap = ap_for_hit(&s.out, hit).map(|a| a.0).filter(|ap| approvals::ripe(approvals::Surface::Prehled, *ap));
                });
                paint();
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp, scale_of(h));
                let id = with_st(|s| {
                    let hit = hit_at(&s.hits, x, y);
                    let mut a = if hit != 0 && hit == s.ui.ptr.pressed { hit } else { 0 };
                    // a decision button counts only for the request that was under the press, shown for a moment
                    if let Some((ap, _)) = ap_for_hit(&s.out, a) {
                        if s.press_ap != Some(ap) || !approvals::ripe(approvals::Surface::Prehled, ap) {
                            a = 0;
                        }
                    }
                    s.ui.ptr.pressed = 0;
                    s.press_ap = None;
                    a
                })
                .unwrap_or(0);
                click(id, x, y);
                paint();
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                let hover = with_st(|s| s.ui.ptr.hover).unwrap_or(0);
                let cur = if hover == ID_SEARCH {
                    IDC_IBEAM
                } else if hover != 0 && !(ID_CHART_COL..ID_CHART_COL + 100).contains(&hover) {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(c) = LoadCursorW(None, cur) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0 * 48.0;
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(h, &mut pt);
                let sc = scale_of(h);
                let (x, y) = (pt.x as f32 / sc, pt.y as f32 / sc);
                with_st(|s| {
                    let o = &s.out;
                    let t = o.table;
                    if s.ui.view == View::Agenti {
                        if x >= t[0] && x <= t[0] + t[2] && y >= t[1] && y <= t[1] + t[3] {
                            s.ui.table_scroll = (s.ui.table_scroll - delta).clamp(0.0, (o.table_content_h - t[3]).max(0.0));
                        }
                    } else {
                        s.ui.scroll = (s.ui.scroll - delta).clamp(0.0, (o.content_h - o.view_h).max(0.0));
                    }
                    s.ui.menu = None;
                });
                paint();
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                // layered: menu, filter, then the window
                let inner = with_st(|s| {
                    if s.ui.menu.is_some() {
                        s.ui.menu = None;
                        true
                    } else if s.ui.filter_open {
                        s.ui.filter_open = false;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
                if inner {
                    paint();
                } else {
                    close();
                }
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 as u16 == VK_BACK.0 => {
                if with_st(|s| s.ui.search_focus && s.ui.search.pop().is_some()).unwrap_or(false) {
                    with_st(|s| s.ui.table_scroll = 0.0);
                    paint();
                }
                LRESULT(0)
            }
            WM_CHAR => {
                let c = char::from_u32(wp.0 as u32).filter(|c| !c.is_control());
                if let Some(c) = c {
                    let typed = with_st(|s| {
                        if s.ui.search_focus && s.ui.search.chars().count() < 60 {
                            s.ui.search.push(c);
                            s.ui.table_scroll = 0.0;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                    if typed {
                        paint();
                    }
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

// ---------- clicks ----------

fn click(id: u32, x: f32, y: f32) {
    let Some((ui, out_rows, approvals_ids, failures, projects, target)) = with_st(|s| {
        // a click anywhere takes the focus from the search box, and closes an open menu
        let ui = s.ui.clone();
        if id != ID_SEARCH {
            s.ui.search_focus = false;
        }
        (ui, s.out.rows.clone(), s.out.approvals.clone(), s.out.failures.clone(), s.out.projects.clone(), ap_for_hit(&s.out, id))
    }) else {
        return;
    };
    if let Some(m) = ui.menu {
        with_st(|s| s.ui.menu = None);
        if id == ID_MENU_ITEM {
            menu_action(m, &out_rows);
        }
        return;
    }
    if ui.filter_open && id != ID_FILTER && !(ID_FILTER_ROW..ID_FILTER_ROW + 3).contains(&id) {
        with_st(|s| s.ui.filter_open = false);
        return;
    }
    match id {
        0 => {}
        ID_CLOSE => close(),
        ID_PAUSE => {
            let frozen = if ui.paused { None } else { Some(fresh()) };
            with_st(|s| {
                s.ui.paused = !s.ui.paused;
                s.frozen = frozen;
            });
        }
        _ if (ID_NAV..ID_NAV + 8).contains(&id) => {
            with_st(|s| {
                s.ui.view = VIEWS[(id - ID_NAV) as usize].0;
                s.ui.scroll = 0.0;
                s.ui.filter_open = false;
            });
        }
        ID_SEARCH => {
            with_st(|s| s.ui.search_focus = true);
        }
        ID_FILTER => {
            with_st(|s| s.ui.filter_open = !s.ui.filter_open);
        }
        _ if (ID_FILTER_ROW..ID_FILTER_ROW + 3).contains(&id) => {
            with_st(|s| {
                let i = (id - ID_FILTER_ROW) as usize;
                s.ui.agents_on[i] = !s.ui.agents_on[i];
            });
        }
        ID_CSV => {
            let d = fresh();
            let rows = visible_rows(&d, &ui);
            let label = match export_csv(&rows, &ui.ticked, d.now) {
                Some(name) => format!("Uloženo: {name}"),
                None => "Nejde uložit".to_owned(),
            };
            with_st(|s| s.ui.flash = Some((ID_CSV, Instant::now(), label)));
        }
        ID_SORT => {
            with_st(|s| s.ui.sort = (s.ui.sort + 1) % 3);
        }
        ID_HEAD_CHECK => {
            let keys: Vec<String> = out_rows.iter().map(|r| r.0.clone()).collect();
            with_st(|s| {
                if keys.iter().all(|k| s.ui.ticked.contains(k)) {
                    s.ui.ticked.retain(|k| !keys.contains(k));
                } else {
                    for k in keys {
                        if !s.ui.ticked.contains(&k) {
                            s.ui.ticked.push(k);
                        }
                    }
                }
            });
        }
        ID_CHART_MENU => {
            with_st(|s| s.ui.menu = Some(Menu::Legend(x, y)));
        }
        _ if (ID_KPI_MENU..ID_KPI_MENU + 4).contains(&id) => {
            with_st(|s| s.ui.menu = Some(Menu::Tile((id - ID_KPI_MENU) as usize, x, y)));
        }
        _ if (ID_KPI_RESTORE..ID_KPI_RESTORE + 4).contains(&id) => {
            with_st(|s| s.ui.hidden_tiles[(id - ID_KPI_RESTORE) as usize] = false);
        }
        _ if (ID_ROW..ID_APPROVAL).contains(&id) => {
            let i = ((id - ID_ROW) / 8) as usize;
            let k = (id - ID_ROW) % 8;
            let Some((key, open, pending)) = out_rows.get(i).cloned() else { return };
            match k {
                0 => {
                    // straight into that chat; Přehled steps aside
                    if !matches!(open, Open::Nothing) {
                        lista::jump::open(&open);
                        close();
                    }
                }
                1 => {
                    with_st(|s| {
                        if let Some(j) = s.ui.ticked.iter().position(|t| *t == key) {
                            s.ui.ticked.remove(j);
                        } else {
                            s.ui.ticked.push(key);
                        }
                    });
                }
                2 | 3 => {
                    let _ = pending;
                    match target {
                        // not shown whole on the row: open the whole request
                        Some((_, false)) if k == 3 => {
                            with_st(|s| {
                                s.ui.view = View::Schvaleni;
                                s.ui.scroll = 0.0;
                            });
                        }
                        Some((pid, _)) => {
                            approvals::answer(pid, if k == 3 { Answer::Allow } else { Answer::Deny });
                        }
                        None => {}
                    }
                }
                5 => {
                    with_st(|s| s.ui.menu = Some(Menu::Row(i, x, y)));
                }
                _ => {}
            }
        }
        _ if (ID_APPROVAL..ID_FAILURE).contains(&id) => {
            let _ = approvals_ids;
            if let Some((pid, complete)) = target {
                let allow = (id - ID_APPROVAL) % 2 == 0;
                if complete || !allow {
                    approvals::answer(pid, if allow { Answer::Allow } else { Answer::Deny });
                }
            }
        }
        _ if (ID_FAILURE..ID_PROJECT).contains(&id) => {
            let i = ((id - ID_FAILURE) / 2) as usize;
            let Some((open, log)) = failures.get(i).cloned() else { return };
            if (id - ID_FAILURE) % 2 == 0 {
                lista::jump::open(&open);
                close();
            } else {
                let ok = copy_text(&log);
                with_st(|s| s.ui.flash = Some((id, Instant::now(), if ok { "Zkopírováno" } else { "Nejde zkopírovat" }.to_owned())));
            }
        }
        _ if (ID_PROJECT..ID_THRESHOLD).contains(&id) => {
            if let Some(name) = projects.get((id - ID_PROJECT) as usize).cloned() {
                with_st(|s| {
                    s.ui.view = View::Agenti;
                    s.ui.search = name;
                    s.ui.search_focus = true;
                    s.ui.table_scroll = 0.0;
                });
            }
        }
        _ if (ID_THRESHOLD..ID_THRESHOLD + 3).contains(&id) => {
            let t = [70u8, 80, 90][(id - ID_THRESHOLD) as usize];
            settings::update(|s| s.alerts.threshold = t);
        }
        _ if (ID_ALERT..ID_ALERT + 6).contains(&id) => {
            settings::update(|s| {
                let a = &mut s.alerts;
                let v = [&mut a.eta, &mut a.weekly, &mut a.approve, &mut a.waiting, &mut a.error, &mut a.done];
                if let Some(b) = v.into_iter().nth((id - ID_ALERT) as usize) {
                    *b = !*b;
                }
            });
        }
        ID_TEST_ALERT => crate::toast::test_alert(),
        _ if (ID_STYLE..ID_STYLE + 2).contains(&id) => {
            let style = if id == ID_STYLE { Style::Limity } else { Style::Pilulka };
            settings::update(|s| s.style = Some(style));
        }
        _ if (ID_SERVICE..ID_SERVICE + 3).contains(&id) => {
            settings::update(|s| {
                let c = s.chooser_mut();
                let i = (id - ID_SERVICE) as usize;
                c.services[i] = !c.services[i];
            });
        }
        ID_AGENTS => settings::update(|s| {
            let c = s.chooser_mut();
            c.agents = !c.agents;
        }),
        _ if (ID_METRIC..ID_METRIC + 3).contains(&id) => {
            settings::update(|s| {
                let c = s.chooser_mut();
                let i = (id - ID_METRIC) as usize;
                c.metrics[i] = !c.metrics[i];
            });
        }
        _ if (ID_PLACE..ID_PLACE + 4).contains(&id) => {
            let p = [Place::Off, Place::Lista, Place::Nad, Place::Roh][(id - ID_PLACE) as usize];
            settings::update(|s| s.chooser_mut().place = p);
        }
        ID_SHORTCUT => settings::update(|s| s.shortcut = !s.shortcut),
        _ => {}
    }
}

fn menu_action(m: Menu, rows: &[(String, Open, Option<(u64, bool)>)]) {
    match m {
        Menu::Tile(i, ..) => {
            with_st(|s| s.ui.hidden_tiles[i] = true);
        }
        Menu::Legend(..) => {
            with_st(|s| s.ui.legend = !s.ui.legend);
        }
        Menu::Row(i, ..) => {
            if let Some(key) = rows.get(i).map(|r| r.0.clone()) {
                with_st(|s| {
                    s.ui.ticked.retain(|k| *k != key);
                    s.ui.hidden_rows.push(key);
                });
            }
        }
    }
}

fn csv_cell(v: &str) -> String {
    format!("\"{}\"", v.replace('"', "\"\""))
}

/// Ticked rows, or all shown rows, into Stažené soubory as relace-YYYY-MM-DD.csv. Returns the file name.
fn export_csv(rows: &[Row], ticked: &[String], now: i64) -> Option<String> {
    let chosen: Vec<&Row> = if rows.iter().any(|r| ticked.contains(&r.key)) { rows.iter().filter(|r| ticked.contains(&r.key)).collect() } else { rows.iter().collect() };
    let mut text = String::from("\u{FEFF}Projekt,Větev,Agent,Model,Stav,Nástroje,Kontext,Tokeny,Co dělá,Běží");
    for r in chosen {
        let cells = [
            r.project.clone(),
            r.branch.clone().unwrap_or_default(),
            AGENTS[agent_index(r.agent)].1.to_owned(),
            r.model.as_deref().map(lista::activity::model_label).unwrap_or_default(),
            status_look(r.status).1.to_owned(),
            r.tools.map(|t| t.to_string()).unwrap_or_default(),
            r.context.map(|c| format!("{} %", c.round() as i64)).unwrap_or_default(),
            r.tokens.map(tok).unwrap_or_default().replace('\u{00A0}', " "),
            r.action.clone(),
            match r.running {
                Some(t) => clock(now - t),
                None => duration(r.dur).replace('\u{00A0}', " "),
            },
        ];
        text.push('\n');
        text.push_str(&cells.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(","));
    }
    let (_, d, mo, y, ..) = local(now)?;
    let dir = std::path::PathBuf::from(std::env::var_os("USERPROFILE")?).join("Downloads");
    let base = format!("relace-{y:04}-{mo:02}-{d:02}");
    let mut path = dir.join(format!("{base}.csv"));
    let mut n = 2;
    while path.exists() && n < 100 {
        path = dir.join(format!("{base} ({n}).csv"));
        n += 1;
    }
    std::fs::write(&path, text).ok()?;
    path.file_name().map(|f| f.to_string_lossy().into_owned())
}

fn copy_text(t: &str) -> bool {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    let wide: Vec<u16> = t.encode_utf16().chain(Some(0)).collect();
    let Some(h) = with_st(|s| s.hwnd) else { return false };
    unsafe {
        if OpenClipboard(Some(h)).is_err() {
            return false;
        }
        let mut ok = false;
        if EmptyClipboard().is_ok() {
            if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
                let dst = GlobalLock(mem) as *mut u16;
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                    let _ = GlobalUnlock(mem);
                    // CF_UNICODETEXT; the clipboard owns the memory from here
                    ok = SetClipboardData(13, Some(HANDLE(mem.0))).is_ok();
                }
            }
        }
        let _ = CloseClipboard();
        ok
    }
}

// ---------- drawing ----------

fn card(p: &P, x: f32, y: f32, w: f32, h: f32) {
    p.rrect(x, y, w, h, 4.0, 0x000000, 0.2);
    p.rrect_line(x, y, w, h, 4.0, 0xFFFFFF, 0.06);
}

fn flash_label(ui: &Ui, id: u32, normal: &str) -> String {
    match &ui.flash {
        Some((fid, at, l)) if *fid == id && at.elapsed().as_millis() < 2000 => l.clone(),
        _ => normal.to_owned(),
    }
}

fn draw(p: &P, ui: &Ui, d: &Data, h: f32, out: &mut Out) {
    p.hline(10.0, 0.0, W - 20.0, 0.07);
    draw_sidebar(p, ui, d, h);
    draw_header(p, ui, d);
    let bottom = h - 16.0;
    if ui.view == View::Agenti {
        draw_agenti(p, ui, d, VY, bottom, out);
    } else {
        p.push_clip(SIDE + 1.0, VY, W - SIDE - 1.0, bottom - VY);
        let y0 = VY - ui.scroll;
        out.content_h = match ui.view {
            View::Zivy => draw_zivy(p, d, y0),
            View::Schvaleni => draw_schvaleni(p, d, y0, out),
            View::Chyby => draw_chyby(p, ui, d, y0, out),
            View::Projekty => draw_projekty(p, d, y0, out),
            View::Upozorneni => draw_upozorneni(p, y0),
            View::Limity => draw_limity(p, d, y0),
            View::NaListe => draw_naliste(p, y0),
            View::Agenti => 0.0,
        };
        p.pop_clip();
        out.view_h = bottom - VY;
        out.content_h += 20.0;
        scrollbar(p, W - 14.0, VY, bottom - VY, ui.scroll, out.content_h, out.view_h);
    }
    if let Some(m) = ui.menu {
        draw_menu(p, ui, m);
    }
}

fn draw_sidebar(p: &P, ui: &Ui, d: &Data, h: f32) {
    p.vline(SIDE, 0.0, h, LINE_SOFT, 1.0);
    p.app_mark(12.0, 22.0, 28.0);
    p.text("Lišta", 13.0, 600.0, 16.0, 48.0, 20.0, SIDE - 56.0, INK1, Align::Left);
    let n = d.providers.iter().filter(|x| x.last_ok.is_some() || x.error.as_ref().is_some_and(|e| !matches!(e, lista::limits::LimitError::NotSignedIn))).count();
    let services = format!("{n} {}", plural(n, "připojená služba", "připojené služby", "připojených služeb"));
    p.text(&services, 12.0, 400.0, 16.0, 48.0, 36.0, SIDE - 56.0, INK3, Align::Left);
    let mut y = 12.0 + 48.0 + 12.0;
    for (i, (v, label, icon)) in VIEWS.iter().enumerate() {
        let iy = if *v == View::NaListe {
            let iy = h - 12.0 - 32.0;
            p.hline_c(0.0, iy - 8.0, SIDE, LINE, 1.0);
            iy
        } else {
            let iy = y;
            y += 34.0;
            iy
        };
        let id = ID_NAV + i as u32;
        let active = ui.view == *v;
        if active {
            p.rrect(0.0, iy, SIDE, 32.0, 0.0, 0xFFFFFF, 0.08);
            // linear-gradient(90deg, rgba(255,255,255,.10), transparent 64px)
            for k in 0..8 {
                p.rrect(k as f32 * 8.0, iy, 8.0, 32.0, 0.0, 0xFFFFFF, 0.10 * (1.0 - (k as f32 + 0.5) / 8.0));
            }
            p.rrect(0.0, iy, 3.0, 32.0, 0.0, INK1, 1.0);
        } else if p.hover(id) {
            p.rrect(0.0, iy, SIDE, 32.0, 0.0, 0xFFFFFF, 0.05);
        }
        let ink = if active { INK1 } else { INK2 };
        p.icon(icon, 22.0, iy + 8.0, 16.0, ink);
        p.text(label, 13.0, 500.0, 18.0, 46.0, iy + 7.0, SIDE - 54.0, ink, Align::Left);
        p.hit(id, 0.0, iy, SIDE, 32.0);
    }
}

fn draw_header(p: &P, ui: &Ui, d: &Data) {
    let (label, sub) = match ui.view {
        View::Agenti => ("Agenti", format!("Živý přehled všech relací · dnes {}", day_month(d.now))),
        View::Zivy => ("Živý průběh", "Co agenti právě dělají, krok po kroku".into()),
        View::Schvaleni => ("Ke schválení", "Agenti čekají, až jim povolíš akci".into()),
        View::Chyby => ("Chyby", "Co dnes selhalo".into()),
        View::Projekty => ("Projekty", "Tokeny a relace podle projektu · dnes".into()),
        View::Upozorneni => ("Upozornění", "Kdy a na co tě Lišta upozorní".into()),
        View::Limity => ("Limity", "Využití podle služby".into()),
        View::NaListe => ("Na liště", "Co uvidíš v liště Windows".into()),
    };
    p.text(label, 20.0, 600.0, 26.0, MX, 16.0, 520.0, INK1, Align::Left);
    p.text(&sub, 13.0, 400.0, 18.0, MX, 44.0, 560.0, INK3, Align::Left);
    let cx = W - 20.0 - 32.0;
    p.icon_button(ID_CLOSE, cx, 26.0, 32.0, "close", 16.0);
    let bw = p.button(ID_PAUSE, cx - 8.0, 26.0, if ui.paused { "Obnovit" } else { "Pozastavit" }, Btn::Secondary, false, None, true);
    let pill = if ui.paused { "Pozastaveno" } else { "Živě" };
    let tw = p.measure(pill, 13.0, 500.0);
    let pw = 12.0 + 8.0 + 8.0 + tw + 12.0;
    let px = cx - 8.0 - bw - 8.0 - pw;
    p.rrect(px, 26.0, pw, 32.0, 16.0, 0xFFFFFF, 0.08);
    p.rrect_line(px, 26.0, pw, 32.0, 16.0, 0xFFFFFF, 0.08);
    p.dot(px + 12.0, 42.0, if ui.paused { STALE } else { LIVE }, ui.paused);
    p.text(pill, 13.0, 500.0, 18.0, px + 28.0, 33.0, tw + 4.0, INK1, Align::Left);
}

fn draw_menu(p: &P, ui: &Ui, m: Menu) {
    let (label, x, y) = match m {
        Menu::Tile(_, x, y) => ("Skrýt dlaždici", x, y),
        Menu::Legend(x, y) => (if ui.legend { "Skrýt legendu" } else { "Zobrazit legendu" }, x, y),
        Menu::Row(_, x, y) => ("Skrýt relaci", x, y),
    };
    let (mw, mh) = (168.0, 44.0);
    let mx = (x - mw + 12.0).clamp(SIDE + 4.0, W - mw - 4.0);
    let my = y + 14.0;
    p.rrect(mx, my + 2.0, mw, mh, 6.0, 0x000000, 0.35);
    p.rrect(mx, my, mw, mh, 6.0, 0x1E1E1E, 0.98);
    p.rrect_line(mx, my, mw, mh, 6.0, 0xFFFFFF, 0.1);
    if p.hover(ID_MENU_ITEM) {
        p.rrect(mx + 6.0, my + 6.0, mw - 12.0, 32.0, 4.0, 0xFFFFFF, 0.06);
    }
    p.text(label, 13.0, 400.0, 18.0, mx + 16.0, my + 13.0, mw - 24.0, INK1, Align::Left);
    p.hit(ID_MENU_ITEM, mx + 6.0, my + 6.0, mw - 12.0, 32.0);
}

// ----- Agenti -----

struct Kpi {
    label: String,
    dot: u32,
    value: String,
    unit: &'static str,
    foot: String,
    warn: bool,
}

fn pct_dot(p: f64) -> u32 {
    if p >= 95.0 {
        CRIT
    } else if p >= 80.0 {
        WARN
    } else {
        RUN
    }
}

fn kpis(d: &Data) -> [Kpi; 4] {
    let lim = |i: usize| d.providers.get(i).and_then(|p| p.last_ok.clone());
    let claude = lim(0);
    let codex = lim(1);
    let pct = |w: Option<&lista::limits::Window>| w.map(|w| (w.used_pct.round() as i64).to_string()).unwrap_or_else(|| "—".into());
    // 1: Claude 5h
    let short = claude.as_ref().and_then(|l| l.short.clone());
    let (foot1, warn1) = match &short {
        Some(w) => match crate::toast::eta(0, w.used_pct, w.resets_at) {
            Some((secs, _)) => (format!("Dojde za {}", eta_text(secs)), true),
            None => (w.resets_at.map(|r| format!("Reset {}", in_time(r - d.now))).unwrap_or_default(), false),
        },
        None => ("5h okno teď neběží".into(), false),
    };
    let k1 = Kpi { label: "Claude · 5h okno".into(), dot: short.as_ref().map(|w| pct_dot(w.used_pct)).unwrap_or(STALE), value: pct(short.as_ref()), unit: if short.is_some() { "%" } else { "" }, foot: foot1, warn: warn1 };
    // 2: Claude week
    let long = claude.as_ref().and_then(|l| l.long.clone());
    let k2 = Kpi {
        label: "Claude · týden".into(),
        dot: long.as_ref().map(|w| pct_dot(w.used_pct)).unwrap_or(STALE),
        value: pct(long.as_ref()),
        unit: if long.is_some() { "%" } else { "" },
        foot: long.as_ref().and_then(|w| w.resets_at).map(|r| format!("Reset {}", on_day(r))).unwrap_or_default(),
        warn: false,
    };
    // 3: Codex week
    let cl = codex.as_ref().and_then(|l| l.long.clone());
    let cs = codex.as_ref().and_then(|l| l.short.clone());
    let k3 = Kpi {
        label: "Codex · týden".into(),
        dot: cl.as_ref().map(|w| pct_dot(w.used_pct)).unwrap_or(STALE),
        value: pct(cl.as_ref()),
        unit: if cl.is_some() { "%" } else { "" },
        foot: cs.map(|w| format!("5h okno {}", fmt_pct(w.used_pct))).unwrap_or_default(),
        warn: false,
    };
    // 4: tokens today
    let total: u64 = d.day.buckets.iter().map(|(_, b)| b.iter().sum::<u64>()).sum();
    let t = tok_total(total);
    let (value, unit) = match t.split_once('\u{00A0}') {
        Some((v, u)) => (v.to_owned(), if u == "M" { "M" } else { "k" }),
        None => (t.trim_end_matches('k').to_owned(), "k"),
    };
    let foot4 = if d.day.claude_yesterday > 0 {
        let ch = (d.day.claude_today as f64 / d.day.claude_yesterday as f64 - 1.0) * 100.0;
        format!("{}{}\u{00A0}% proti včerejšku", if ch >= 0.0 { "+" } else { "−" }, ch.abs().round() as i64)
    } else {
        String::new()
    };
    let k4 = Kpi { label: "Tokeny dnes".into(), dot: SERIES[0], value, unit, foot: foot4, warn: false };
    [k1, k2, k3, k4]
}

fn eta_text(secs: i64) -> String {
    let m = (secs + 59) / 60;
    if m < 60 {
        format!("~{m}\u{00A0}min")
    } else {
        format!("~{}\u{00A0}h {:02}\u{00A0}min", m / 60, m % 60)
    }
}

fn draw_kpi(p: &P, i: usize, k: &Kpi, x: f32, y: f32, w: f32, h: f32, hidden: bool) {
    if hidden {
        p.rrect_line(x, y, w, h, 4.0, LINE, 1.0);
        p.text(&format!("{} skryto", k.label), 12.0, 400.0, 16.0, x + w / 2.0, y + h / 2.0 - 22.0, w - 24.0, INK3, Align::Center);
        let bw = p.measure("Vrátit", 12.0, 500.0) + 20.0;
        p.button(ID_KPI_RESTORE + i as u32, x + (w - bw) / 2.0, y + h / 2.0, "Vrátit", Btn::Secondary, true, None, false);
        return;
    }
    card(p, x, y, w, h);
    p.dot_d(x + 16.0, y + 14.0 + 9.0, 10.0, k.dot, false);
    p.text(&k.label, 13.0, 400.0, 18.0, x + 16.0 + 10.0 + 8.0, y + 14.0, w - 80.0, INK2, Align::Left);
    p.icon_button(ID_KPI_MENU + i as u32, x + w - 16.0 - 20.0, y + 11.0, 24.0, "kebab", 14.0);
    let vw = p.text(&k.value, 26.0, 300.0, 30.0, x + 16.0, y + 14.0 + 18.0 + 3.0, w - 40.0, INK1, Align::Left);
    if !k.unit.is_empty() {
        p.text(&format!("\u{202F}{}", k.unit), 11.0, 400.0, 14.0, x + 16.0 + vw, y + 14.0 + 18.0 + 3.0 + 13.0, 30.0, INK3, Align::Left);
    }
    let fy = y + h - 14.0 - 16.0;
    let mut fx = x + 16.0;
    if k.warn {
        p.icon("warn", fx, fy + 2.0, 12.0, WARN);
        fx += 12.0 + 5.0;
    }
    p.text(&k.foot, 12.0, 400.0, 16.0, fx, fy, w - (fx - x) - 16.0, INK1, Align::Left);
}

/// Series of the chart: up to four projects, or three and "ostatní".
fn chart_series(day: &Day) -> Vec<(String, u32, Vec<u64>)> {
    let b = &day.buckets;
    let mut out: Vec<(String, u32, Vec<u64>)> = Vec::new();
    let keep = if b.len() > 4 { 3 } else { b.len() };
    for (i, (name, v)) in b.iter().take(keep).enumerate() {
        out.push((name.clone(), SERIES[i], v.clone()));
    }
    if b.len() > 4 {
        let mut rest = vec![0u64; lista::activity::BUCKETS];
        for (_, v) in b.iter().skip(3) {
            for (k, x) in v.iter().enumerate() {
                if k < rest.len() {
                    rest[k] += x;
                }
            }
        }
        out.push(("ostatní".into(), SERIES[3], rest));
    }
    out
}

fn tick_label(v: f64) -> String {
    if v <= 0.0 {
        "0".into()
    } else if v >= 1e6 {
        let s = format!("{:.1}", v / 1e6).replace('.', ",");
        format!("{}\u{00A0}M", s.trim_end_matches(",0"))
    } else {
        format!("{}k", (v / 1e3).round() as i64)
    }
}

fn draw_chart(p: &P, ui: &Ui, d: &Data, x: f32, y: f32, w: f32, h: f32) {
    card(p, x, y, w, h);
    p.text("Tokeny dnes", 14.0, 500.0, 20.0, x + 16.0, y + 14.0, 200.0, INK1, Align::Left);
    p.icon_button(ID_CHART_MENU, x + w - 16.0 - 20.0, y + 11.0, 24.0, "kebab", 14.0);
    let series = chart_series(&d.day);
    let now_idx = (((d.now - d.day.start) / lista::activity::BUCKET_S).max(0) as usize).min(lista::activity::BUCKETS - 1);
    let first = now_idx.saturating_sub(26);
    let n = 27usize;
    let col_sum = |k: usize| series.iter().map(|s| s.2.get(k).copied().unwrap_or(0)).sum::<u64>();
    let max = (first..first + n).map(col_sum).max().unwrap_or(0) as f64;
    let nice = [30e3, 60e3, 90e3, 150e3, 300e3, 600e3, 900e3, 1.5e6, 3e6, 6e6, 9e6, 15e6, 30e6, 60e6];
    let top = nice.iter().copied().find(|v| *v >= max).unwrap_or(max.max(1.0));
    // plot: y axis 40 + 8, rows 154 + 4 + 16
    let py = y + 14.0 + 20.0 + 8.0;
    let plot_h = 154.0;
    let px = x + 16.0 + 40.0 + 8.0;
    let pw = w - 32.0 - 48.0;
    for k in 0..4 {
        let gy = py + plot_h - plot_h * k as f32 / 3.0;
        p.hline_c(px, gy, pw, BG3, 1.0);
        p.text(&tick_label(top * k as f64 / 3.0), 11.0, 400.0, 11.0, px - 8.0, gy - 6.0, 40.0, INK3, Align::Right);
    }
    let cw = pw / n as f32;
    for c in 0..n {
        let k = first + c;
        let cx = px + c as f32 * cw;
        let id = ID_CHART_COL + c as u32;
        if p.hover(id) {
            p.rrect(cx, py, cw, plot_h, 2.0, 0xFFFFFF, 0.05);
        }
        let mut yb = py + plot_h;
        let segs: Vec<(u32, u64)> = series.iter().map(|s| (s.1, s.2.get(k).copied().unwrap_or(0))).filter(|(_, v)| *v > 0).collect();
        for (j, (color, v)) in segs.iter().enumerate() {
            let sh = ((*v as f64 / top) as f32 * (plot_h - segs.len() as f32)).round().max(2.0);
            let top_seg = j + 1 == segs.len();
            p.rrect(cx + (cw - 12.0) / 2.0, yb - sh, 12.0, sh, if top_seg { 2.0 } else { 0.0 }, *color, 1.0);
            if top_seg && sh > 2.0 {
                p.rrect(cx + (cw - 12.0) / 2.0, yb - sh + 2.0, 12.0, sh - 2.0, 0.0, *color, 1.0);
            }
            yb -= sh + 1.0;
        }
        let t = d.day.start + k as i64 * lista::activity::BUCKET_S;
        if local(t).is_some_and(|(.., h, m, _)| m == 0 && h % 2 == 0) {
            p.text(&hm2(t), 11.0, 400.0, 14.0, cx + cw / 2.0, py + plot_h + 4.0, 60.0, INK3, Align::Center);
        }
        p.hit(id, cx, py, cw, plot_h);
    }
    // legend
    if ui.legend {
        let ly = y + h - 14.0 - 16.0;
        let total: u64 = series.iter().map(|s| s.2.iter().sum::<u64>()).sum();
        let mut lx = x + 16.0;
        lx += p.text("Celkem", 12.0, 400.0, 16.0, lx, ly, 80.0, INK3, Align::Left) + 6.0;
        lx += p.text(&tok_total(total), 12.0, 600.0, 16.0, lx, ly, 80.0, INK1, Align::Left) + 16.0;
        for (name, color, v) in &series {
            let val = tok_total(v.iter().sum());
            let need = 14.0 + p.measure(name, 12.0, 400.0).min(120.0) + 6.0 + p.measure(&val, 12.0, 600.0);
            if lx + need > x + w - 16.0 {
                break;
            }
            p.rrect(lx, ly + 4.0, 8.0, 8.0, 2.0, *color, 1.0);
            lx += 8.0 + 6.0;
            lx += p.text(name, 12.0, 400.0, 16.0, lx, ly, 120.0, INK2, Align::Left) + 6.0;
            lx += p.text(&val, 12.0, 600.0, 16.0, lx, ly, 80.0, INK1, Align::Left) + 14.0;
        }
    }
    // tooltip of the hovered column
    let hov = ui.ptr.hover;
    if (ID_CHART_COL..ID_CHART_COL + n as u32).contains(&hov) {
        let c = (hov - ID_CHART_COL) as usize;
        let k = first + c;
        let tw = 184.0;
        let th = 8.0 + 16.0 + 4.0 + series.len() as f32 * 20.0 + 5.0 + 16.0 + 8.0;
        let cx = px + c as f32 * cw;
        let tx = if cx + cw + 8.0 + tw > x + w - 8.0 { cx - 8.0 - tw } else { cx + cw + 8.0 };
        let ty = y + 28.0;
        p.rrect(tx, ty + 2.0, tw, th, 4.0, 0x000000, 0.35);
        p.rrect(tx, ty, tw, th, 4.0, 0x1E1E1E, 0.98);
        p.rrect_line(tx, ty, tw, th, 4.0, 0xFFFFFF, 0.1);
        let t = d.day.start + k as i64 * lista::activity::BUCKET_S;
        p.text(&hm2(t), 12.0, 400.0, 16.0, tx + 10.0, ty + 8.0, tw - 20.0, INK2, Align::Left);
        let mut ry = ty + 8.0 + 16.0 + 4.0;
        for (name, color, v) in &series {
            p.rrect(tx + 10.0, ry + 3.0, 10.0, 10.0, 2.0, *color, 1.0);
            p.text(name, 12.0, 400.0, 16.0, tx + 26.0, ry, tw - 90.0, INK2, Align::Left);
            let val = v.get(k).copied().unwrap_or(0);
            p.text(&if val == 0 { "0".into() } else { tok(val) }, 12.0, 600.0, 16.0, tx + tw - 10.0, ry, 70.0, INK1, Align::Right);
            ry += 20.0;
        }
        p.hline(tx + 10.0, ry, tw - 20.0, 0.1);
        ry += 5.0;
        p.text("Celkem", 12.0, 400.0, 16.0, tx + 10.0, ry, 80.0, INK2, Align::Left);
        let sum = col_sum(k);
        p.text(&if sum == 0 { "0".into() } else { tok(sum) }, 12.0, 600.0, 16.0, tx + tw - 10.0, ry, 80.0, INK1, Align::Right);
    }
}

/// "08:00"
fn hm2(epoch: i64) -> String {
    local(epoch).map(|(_, _, _, _, h, m, _)| format!("{h:02}:{m:02}")).unwrap_or_default()
}

const COLS: [f32; 10] = [32.0, 158.0, 116.0, 106.0, 68.0, 84.0, 72.0, 0.0, 78.0, 88.0];

fn col_x(i: usize, x0: f32, w: f32) -> (f32, f32) {
    let fixed: f32 = COLS.iter().sum();
    let flex = (w - fixed).max(80.0);
    let mut x = x0;
    for (k, c) in COLS.iter().enumerate() {
        let cw = if *c == 0.0 { flex } else { *c };
        if k == i {
            return (x, cw);
        }
        x += cw;
    }
    (x, 0.0)
}

fn draw_agenti(p: &P, ui: &Ui, d: &Data, top: f32, bottom: f32, out: &mut Out) {
    let lw = ((MW - 12.0) / 2.15).floor();
    let tw = (lw - 12.0) / 2.0;
    let th = (268.0 - 12.0) / 2.0;
    let k = kpis(d);
    for (i, kp) in k.iter().enumerate() {
        let x = MX + (i % 2) as f32 * (tw + 12.0);
        let y = top + (i / 2) as f32 * (th + 12.0);
        draw_kpi(p, i, kp, x, y, tw, th, ui.hidden_tiles[i]);
    }
    let chart_x = MX + lw + 12.0;
    draw_chart(p, ui, d, chart_x, top, MX + MW - chart_x, 268.0);

    // feed header
    let fy = top + 268.0 + 16.0;
    let rows = visible_rows(d, ui);
    let hw = p.text("Relace dnes", 14.0, 600.0, 20.0, MX, fy + 8.0, 200.0, INK1, Align::Left);
    p.chip(MX + hw + 8.0, fy + 6.0, &relace_count(rows.len()));
    let n_ticked = rows.iter().filter(|r| ui.ticked.contains(&r.key)).count();
    let csv_label = flash_label(ui, ID_CSV, &if n_ticked > 0 { format!("Exportovat CSV ({n_ticked})") } else { "Exportovat CSV".into() });
    let right = MX + MW;
    let cw = p.button(ID_CSV, right, fy + 2.0, &csv_label, Btn::Secondary, false, Some("export"), true);
    let fx = right - cw - 8.0;
    let fw = p.button(ID_FILTER, fx, fy + 2.0, "Filtr", Btn::Secondary, false, Some("sliders"), true);
    let sx = fx - fw - 8.0 - 220.0;
    // search box
    p.rrect(sx, fy, 220.0, 36.0, 4.0, BG2, 1.0);
    p.rrect_line(sx, fy, 220.0, 36.0, 4.0, if ui.search_focus { METER } else { LINE }, if ui.search_focus { 0.8 } else { 1.0 });
    p.icon("search", sx + 10.0, fy + 11.0, 14.0, INK3);
    if ui.search.is_empty() {
        p.text("Hledat projekt", 13.0, 400.0, 18.0, sx + 30.0, fy + 9.0, 180.0, INK3, Align::Left);
        if ui.search_focus {
            p.vline(sx + 30.0, fy + 9.0, 18.0, INK1, 1.0);
        }
    } else {
        let w = p.text(&ui.search, 13.0, 400.0, 18.0, sx + 30.0, fy + 9.0, 180.0, INK1, Align::Left);
        if ui.search_focus {
            p.vline(sx + 30.0 + w.min(180.0) + 1.0, fy + 9.0, 18.0, INK1, 1.0);
        }
    }
    p.hit(ID_SEARCH, sx, fy, 220.0, 36.0);

    // table
    let ty = fy + 36.0 + 8.0;
    let th = (bottom - ty).max(80.0);
    draw_table(p, ui, d, &rows, MX, ty, MW, th, out);

    if ui.filter_open {
        let pw = 180.0;
        let px = fx - pw;
        let py = fy + 36.0 + 4.0;
        let ph = 6.0 + 3.0 * 32.0 + 6.0;
        p.rrect(px, py + 2.0, pw, ph, 4.0, 0x000000, 0.35);
        p.rrect(px, py, pw, ph, 4.0, 0x1E1E1E, 0.98);
        p.rrect_line(px, py, pw, ph, 4.0, 0xFFFFFF, 0.1);
        for (i, (_, name, tile)) in AGENTS.iter().enumerate() {
            let ry = py + 6.0 + i as f32 * 32.0;
            let id = ID_FILTER_ROW + i as u32;
            if p.hover(id) {
                p.rrect(px + 6.0, ry, pw - 12.0, 32.0, 4.0, 0xFFFFFF, 0.06);
            }
            p.checkbox(0, px + 14.0, ry + 8.0, ui.agents_on[i] as u8);
            p.tile(tile, px + 14.0 + 16.0 + 8.0, ry + 8.0, 16.0);
            p.text(name, 13.0, 400.0, 18.0, px + 14.0 + 16.0 + 8.0 + 16.0 + 8.0, ry + 7.0, pw - 80.0, INK1, Align::Left);
            p.hit(id, px + 6.0, ry, pw - 12.0, 32.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_table(p: &P, ui: &Ui, d: &Data, rows: &[Row], x: f32, y: f32, w: f32, h: f32, out: &mut Out) {
    card(p, x, y, w, h);
    // header
    p.push_clip(x, y, w, h);
    p.rrect(x, y, w, 36.0, 4.0, 0x1A1A1D, 0.82);
    p.hline_c(x, y + 36.0, w, LINE, 1.0);
    let heads = ["", "Projekt", "Agent", "Stav", "Nástroje", "Kontext", "Tokeny", "Co dělá", "Běží", ""];
    for (i, hd) in heads.iter().enumerate() {
        let (cx, cw) = col_x(i, x, w);
        match i {
            0 => {
                let keys: Vec<&String> = rows.iter().map(|r| &r.key).collect();
                let n = keys.iter().filter(|k| ui.ticked.contains(k)).count();
                let state = if n == 0 { 0 } else if n == keys.len() { 1 } else { 2 };
                p.checkbox(ID_HEAD_CHECK, cx + 8.0, y + 10.0, state);
            }
            4 => {
                p.text(hd, 12.0, 400.0, 16.0, cx + cw - 8.0, y + 10.0, cw - 16.0, INK3, Align::Right);
            }
            6 => {
                let ink = if p.hover(ID_SORT) || ui.sort != 0 { INK1 } else { INK3 };
                let tw = p.measure(hd, 12.0, 400.0);
                p.text(hd, 12.0, 400.0, 16.0, cx + cw - 8.0 - 16.0, y + 10.0, cw, ink, Align::Right);
                p.icon("sort", cx + cw - 8.0 - 12.0, y + 12.0, 12.0, ink);
                p.hit(ID_SORT, cx + cw - 8.0 - 16.0 - tw - 4.0, y + 4.0, tw + 24.0, 28.0);
            }
            _ => {
                p.text(hd, 12.0, 400.0, 16.0, cx + 8.0, y + 10.0, cw - 16.0, INK3, Align::Left);
            }
        }
    }
    p.pop_clip();
    // body
    let by = y + 37.0;
    let bh = h - 37.0;
    out.table = [x, by, w, bh];
    out.table_content_h = rows.len() as f32 * 44.0 + 20.0;
    let (_, act_w) = col_x(7, x, w);
    out.rows = rows
        .iter()
        .map(|r| (r.key.clone(), r.open.clone(), r.pending.as_ref().map(|a| (a.id, a.complete && p.mono_fits(&a.detail, 12.0, act_w - 16.0)))))
        .collect();
    p.push_clip(x, by, w, bh);
    if rows.is_empty() {
        let msg = if !ui.search.trim().is_empty() {
            format!("Nic nenalezeno pro „{}“.", ui.search.trim())
        } else if d.day.runs.is_empty() && d.sessions.is_empty() {
            "Dnes zatím žádné relace.".into()
        } else {
            "Žádná relace neodpovídá filtru.".into()
        };
        p.text(&msg, 13.0, 400.0, 18.0, x + w / 2.0, by + 16.0, w - 24.0, INK3, Align::Center);
    }
    let first = (ui.table_scroll / 44.0).floor() as usize;
    for (i, r) in rows.iter().enumerate().skip(first) {
        let ry = by + i as f32 * 44.0 - ui.table_scroll;
        if ry > by + bh {
            break;
        }
        let base = ID_ROW + 8 * i as u32;
        let hovered = (base..base + 8).contains(&ui.ptr.hover);
        let ticked = ui.ticked.contains(&r.key);
        p.hit(base, x, ry, w, 44.0);
        if ticked {
            p.rrect(x, ry, w, 44.0, 0.0, 0xFFFFFF, 0.07);
        } else if hovered {
            p.rrect(x, ry, w, 44.0, 0.0, 0xFFFFFF, 0.05);
        }
        if i + 1 < rows.len() {
            p.hline_c(x, ry + 44.0, w, LINE_SOFT, 1.0);
        }
        let ty = ry + 14.0;
        // 1 checkbox
        let (cx, _) = col_x(0, x, w);
        p.checkbox(base + 1, cx + 8.0, ry + 14.0, ticked as u8);
        // 2 project
        let (cx, cw) = col_x(1, x, w);
        p.rrect(cx + 8.0, ry + 18.0, 8.0, 8.0, 2.0, project_color(d, &r.project), 1.0);
        let pw = p.text(&r.project, 12.0, 500.0, 16.0, cx + 22.0, ty, cw - 30.0, INK1, Align::Left);
        if let Some(b) = &r.branch {
            if pw + 30.0 < cw - 8.0 {
                p.text(&format!("· {b}"), 12.0, 400.0, 16.0, cx + 22.0 + pw + 4.0, ty, cw - 30.0 - pw - 4.0, INK3, Align::Left);
            }
        }
        // 3 agent
        let (cx, cw) = col_x(2, x, w);
        let ai = agent_index(r.agent);
        p.tile(AGENTS[ai].2, cx + 8.0, ry + 12.0, 20.0);
        p.text(AGENTS[ai].1, 12.0, 400.0, 16.0, cx + 36.0, ty, cw - 44.0, INK2, Align::Left);
        // 4 status
        let (cx, cw) = col_x(3, x, w);
        let (dot, label) = status_look(r.status);
        p.dot(cx + 8.0, ry + 22.0, dot, false);
        p.text(label, 12.0, 400.0, 16.0, cx + 22.0, ty, cw - 30.0, INK2, Align::Left);
        // 5 tools
        let (cx, cw) = col_x(4, x, w);
        if let Some(t) = r.tools {
            let tw = p.text(&t.to_string(), 12.0, 400.0, 16.0, cx + cw - 8.0, ty, 40.0, INK1, Align::Right).max(14.0);
            let gw = r.glyph.len() as f32 * 5.0 - 2.0;
            p.bars(cx + cw - 8.0 - tw - 6.0 - gw, ry + 15.0, &r.glyph);
        }
        // 6 context
        let (cx, _) = col_x(5, x, w);
        if let Some(c) = r.context {
            p.meter_h(cx + 8.0, ry + 20.0, 30.0, 5.0, c, meter_color(c));
            p.text(&fmt_pct(c), 12.0, 400.0, 16.0, cx + 8.0 + 30.0 + 6.0, ty, 40.0, INK1, Align::Left);
        }
        // 7 tokens
        let (cx, cw) = col_x(6, x, w);
        if let Some(t) = r.tokens.filter(|t| *t > 0) {
            p.text(&tok(t), 12.0, 500.0, 16.0, cx + cw - 8.0, ty, cw - 16.0, INK1, Align::Right);
        }
        // 8 what it does
        let (cx, cw) = col_x(7, x, w);
        if let Some(a) = &r.pending {
            p.mono(&a.detail, 12.0, 16.0, cx + 8.0, ty, cw - 16.0, INK1);
        } else {
            p.text(&r.action, 12.0, 400.0, 16.0, cx + 8.0, ty, cw - 16.0, INK2, Align::Left);
        }
        // 9 time
        let (cx, cw) = col_x(8, x, w);
        let t = match r.running {
            Some(since) => clock(d.now - since),
            None => duration(r.dur),
        };
        p.text(&t, 12.0, 400.0, 16.0, cx + 8.0, ty, cw - 16.0, INK2, Align::Left);
        // 10 actions
        let (cx, cw) = col_x(9, x, w);
        if let Some((pid, full)) = out.rows.get(i).and_then(|r| r.2) {
            if p.whole_in_view(ry, 44.0) {
                approvals::seen(approvals::Surface::Prehled, pid);
            }
            p.decide_pair_ex(base + 2, base + 3, cx + cw - 8.0 - 54.0, ry + 10.0, full);
        } else {
            p.icon_button(base + 5, cx + cw - 8.0 - 24.0, ry + 10.0, 24.0, "kebab", 14.0);
        }
    }
    scrollbar(p, x + w - 12.0, by + 2.0, bh - 4.0, ui.table_scroll, out.table_content_h, bh);
    p.pop_clip();
}

/// Overlay thumb (10 px, rgba(255,255,255,.18)) when the content is taller than the view.
fn scrollbar(p: &P, x: f32, y: f32, h: f32, scroll: f32, content: f32, view: f32) {
    if content <= view + 0.5 {
        return;
    }
    let th = (h * view / content).max(24.0);
    let ty = y + (h - th) * (scroll / (content - view)).clamp(0.0, 1.0);
    p.rrect(x + 3.0, ty, 6.0, th, 3.0, 0xFFFFFF, 0.18);
}

// ----- Živý průběh -----

fn short_dur(ms: u64) -> String {
    if ms < 60_000 {
        format!("{}\u{00A0}s", format!("{:.1}", ms as f64 / 1000.0).replace('.', ","))
    } else {
        duration((ms / 1000) as i64)
    }
}

fn draw_zivy(p: &P, d: &Data, y0: f32) -> f32 {
    struct Line {
        at_ms: i64,
        agent: Agent,
        project: String,
        branch: Option<String>,
        verb: String,
        target: String,
        dot: (u32, bool),
        dur: String,
    }
    let mut lines: Vec<Line> = d
        .day
        .trace
        .iter()
        .map(|s| Line {
            at_ms: s.at_ms,
            agent: s.agent,
            project: s.project.clone(),
            branch: s.branch.clone(),
            verb: s.verb.clone(),
            target: s.target.clone(),
            dot: match s.state {
                StepState::Run => (RUN, false),
                StepState::Wait => (WARN, false),
                StepState::Done => (OK, false),
                StepState::Stale => (STALE, true),
                StepState::Error => (CRIT, false),
            },
            dur: match s.state {
                StepState::Wait => "čeká".into(),
                _ => s.dur_ms.map(short_dur).unwrap_or_else(|| "—".into()),
            },
        })
        .collect();
    for a in &d.pending {
        lines.push(Line { at_ms: a.at * 1000, agent: a.agent, project: a.project.clone(), branch: a.branch.clone(), verb: format!("Chce {}", a.what.split(' ').next().unwrap_or("")), target: a.detail.clone(), dot: (WARN, false), dur: "čeká".into() });
    }
    for x in &d.decided {
        lines.push(Line { at_ms: x.at_ms, agent: x.agent, project: x.project.clone(), branch: x.branch.clone(), verb: if x.allow { "Povoleno" } else { "Zamítnuto" }.into(), target: x.detail.clone(), dot: if x.allow { (OK, false) } else { (STALE, true) }, dur: "—".into() });
    }
    lines.sort_by(|a, b| b.at_ms.cmp(&a.at_ms));
    lines.truncate(30);
    let h = 8.0 + lines.len().max(1) as f32 * 36.0;
    card(p, MX, y0, MW, h);
    if lines.is_empty() {
        p.text("Dnes zatím žádné kroky.", 13.0, 400.0, 18.0, MX + MW / 2.0, y0 + 13.0, MW - 24.0, INK3, Align::Center);
    }
    for (i, l) in lines.iter().enumerate() {
        let y = y0 + 4.0 + i as f32 * 36.0;
        if i + 1 < lines.len() {
            p.hline_c(MX, y + 36.0, MW, LINE, 1.0);
        }
        let ty = y + 9.0;
        let mut x = MX + 14.0;
        p.text(&hms(l.at_ms / 1000), 12.0, 400.0, 16.0, x, ty + 1.0, 64.0, INK3, Align::Left);
        x += 64.0 + 10.0;
        p.tile(AGENTS[agent_index(l.agent)].2, x, y + 8.0, 20.0);
        x += 20.0 + 10.0;
        let pw = p.text(&l.project, 13.0, 500.0, 18.0, x, ty, 170.0, INK1, Align::Left);
        if let Some(b) = &l.branch {
            if pw + 20.0 < 170.0 {
                p.text(&format!(" · {b}"), 13.0, 400.0, 18.0, x + pw, ty, 170.0 - pw, INK3, Align::Left);
            }
        }
        x += 170.0 + 10.0;
        let flex = MX + MW - 14.0 - 88.0 - 10.0 - x;
        p.dot(x, y + 18.0, l.dot.0, l.dot.1);
        let vw = p.text(&l.verb, 13.0, 500.0, 18.0, x + 14.0, ty, flex - 14.0, INK1, Align::Left);
        p.text(&l.target, 13.0, 400.0, 18.0, x + 14.0 + vw + 6.0, ty, (flex - 14.0 - vw - 6.0).max(10.0), INK2, Align::Left);
        p.text(&l.dur, 12.0, 400.0, 16.0, MX + MW - 14.0, ty + 1.0, 88.0, INK3, Align::Right);
    }
    h
}

// ----- Ke schválení -----

fn empty_card(p: &P, y: f32, w: f32, title: &str, text: &str) -> f32 {
    let h = 32.0 + 36.0 + 6.0 + 20.0 + 6.0 + 36.0 + 32.0;
    card(p, MX, y, w, h);
    let cx = MX + w / 2.0;
    p.dot_d(cx - 18.0, y + 32.0 + 18.0, 36.0, OK, false);
    p.dot_d(cx - 18.0, y + 32.0 + 18.0, 36.0, 0x111111, false);
    p.rrect(cx - 18.0, y + 32.0, 36.0, 36.0, 18.0, OK, 0.12);
    p.icon("check", cx - 10.0, y + 32.0 + 8.0, 20.0, OK);
    p.text(title, 14.0, 600.0, 20.0, cx, y + 32.0 + 36.0 + 6.0, w - 48.0, INK1, Align::Center);
    let tw = 360.0f32.min(w - 48.0);
    for (i, l) in wrap_lines(p, text, 13.0, 400.0, tw).iter().enumerate() {
        p.text(l, 13.0, 400.0, 18.0, cx, y + 32.0 + 36.0 + 6.0 + 20.0 + 6.0 + i as f32 * 18.0, tw, INK3, Align::Center);
    }
    h
}

/// Greedy word wrap (NBSPs keep their words together).
fn wrap_lines(p: &P, text: &str, size: f32, weight: f32, max_w: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split(' ') {
        let next = if cur.is_empty() { word.to_owned() } else { format!("{cur} {word}") };
        if !cur.is_empty() && p.measure(&next, size, weight) > max_w {
            lines.push(std::mem::replace(&mut cur, word.to_owned()));
        } else {
            cur = next;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn draw_schvaleni(p: &P, d: &Data, y0: f32, out: &mut Out) -> f32 {
    let w = 760.0f32.min(MW);
    if d.pending.is_empty() {
        return empty_card(p, y0, w, "Nic nečeká na schválení", "Když agent bude chtít něco spustit, objeví se to tady i\u{00A0}v\u{00A0}upozornění.");
    }
    let mut y = y0;
    for (i, a) in d.pending.iter().enumerate() {
        // the whole command, wrapped: here it can always be read before "Povolit"
        let cmd_h = p.mono_wrap_height(&a.detail, 13.0, 18.0, w - 82.0).max(18.0) + 18.0;
        let h = 16.0 + 20.0 + 2.0 + 16.0 + 10.0 + cmd_h + 6.0 + 16.0 + 12.0 + 28.0 + 16.0;
        card(p, MX, y, w, h);
        let x = MX + 16.0;
        let ai = agent_index(a.agent);
        p.tile(AGENTS[ai].2, x, y + 16.0, 20.0);
        let pw = p.text(&a.project, 14.0, 500.0, 20.0, x + 30.0, y + 16.0, w - 200.0, INK1, Align::Left);
        if let Some(b) = &a.branch {
            p.text(&format!(" · {b}"), 12.0, 400.0, 16.0, x + 30.0 + pw, y + 18.0, w - 240.0 - pw, INK3, Align::Left);
        }
        let wait = format!("čeká {}", clock(d.now - a.at));
        let ww = p.text(&wait, 12.0, 400.0, 16.0, MX + w - 16.0, y + 18.0, 100.0, INK3, Align::Right);
        p.icon("stopwatch", MX + w - 16.0 - ww - 4.0 - 12.0, y + 20.0, 12.0, INK3);
        let model = d.day.run(a.agent, &a.session).and_then(|r| r.model.as_deref()).map(lista::activity::model_label);
        let who = match model {
            Some(m) => format!("{} · {m} chce {}", AGENTS[ai].1, a.what),
            None => format!("{} chce {}", AGENTS[ai].1, a.what),
        };
        let mut cy = y + 16.0 + 20.0 + 2.0;
        p.text(&who, 12.0, 400.0, 16.0, x + 30.0, cy, w - 62.0, INK3, Align::Left);
        cy += 16.0 + 10.0;
        p.rrect(x + 30.0, cy, w - 62.0, cmd_h, 6.0, 0x000000, 0.35);
        p.rrect_line(x + 30.0, cy, w - 62.0, cmd_h, 6.0, LINE, 1.0);
        p.text_wrap(&a.detail, 13.0, 350.0, 18.0, x + 40.0, cy + 9.0, w - 82.0, INK1, true);
        cy += cmd_h + 6.0;
        p.text(&format!("Ve složce {}", a.cwd), 12.0, 400.0, 16.0, x + 30.0, cy, w - 62.0, INK3, Align::Left);
        cy += 16.0 + 12.0;
        let id = ID_APPROVAL + 2 * i as u32;
        if p.whole_in_view(y, h) {
            approvals::seen(approvals::Surface::Prehled, a.id);
        }
        let mut bx = x + 30.0;
        if a.complete {
            bx += p.button(id, bx, cy, "Povolit", Btn::Primary, true, None, false) + 8.0;
        } else {
            p.text("Příkaz je příliš dlouhý na schválení tady, rozhodni v okně agenta.", 12.0, 400.0, 16.0, bx + p.measure("Zamítnout", 12.0, 500.0) + 20.0 + 8.0, cy + 6.0, w - 200.0, INK3, Align::Left);
        }
        p.button(id + 1, bx, cy, "Zamítnout", Btn::Secondary, true, None, false);
        out.approvals.push((a.id, a.complete));
        y += h + 12.0;
    }
    y - 12.0 - y0
}

// ----- Chyby -----

fn draw_chyby(p: &P, ui: &Ui, d: &Data, y0: f32, out: &mut Out) -> f32 {
    let w = 760.0f32.min(MW);
    if d.day.failures.is_empty() {
        return empty_card(p, y0, w, "Dnes nic neselhalo", "Když spadne build nebo testy, uvidíš tady výpis chyby.");
    }
    let mut y = y0;
    for (i, f) in d.day.failures.iter().enumerate() {
        let lines: Vec<&str> = f.log.lines().filter(|l| !l.trim().is_empty()).take(6).collect();
        let log_h = 16.0 + lines.len().max(1) as f32 * 18.0;
        let h = 16.0 + 20.0 + 4.0 + 18.0 + 10.0 + log_h + 12.0 + 28.0 + 16.0;
        card(p, MX, y, w, h);
        let x = MX + 16.0;
        let ai = agent_index(f.agent);
        p.tile(AGENTS[ai].2, x, y + 16.0, 20.0);
        let pw = p.text(&f.project, 14.0, 500.0, 20.0, x + 30.0, y + 16.0, w - 260.0, INK1, Align::Left);
        if let Some(b) = &f.branch {
            p.text(&format!(" · {b}"), 12.0, 400.0, 16.0, x + 30.0 + pw, y + 18.0, w - 300.0 - pw, INK3, Align::Left);
        }
        p.text(&format!("{} · {}", AGENTS[ai].1, hm2(f.at)), 12.0, 400.0, 16.0, MX + w - 16.0, y + 18.0, 200.0, INK3, Align::Right);
        let mut cy = y + 16.0 + 20.0 + 4.0;
        let (dot, hollow, text, ink) = if f.resolved { (STALE, true, "Vyřešeno v dalším kroku", INK3) } else { (CRIT, false, "Relace skončila chybou", INK2) };
        p.dot(x + 30.0, cy + 9.0, dot, hollow);
        p.text(text, 13.0, 400.0, 18.0, x + 30.0 + 14.0, cy, w - 90.0, ink, Align::Left);
        cy += 18.0 + 10.0;
        let (bg, ba, edge) = if f.resolved { (0xFFFFFF, 0.03, LINE_STRONG) } else { (CRIT, 0.08, CRIT) };
        p.rrect(x + 30.0, cy, w - 62.0, log_h, 6.0, bg, ba);
        p.rrect(x + 30.0, cy, 2.0, log_h, 0.0, edge, 1.0);
        for (k, l) in lines.iter().enumerate() {
            p.mono(l, 13.0, 18.0, x + 40.0, cy + 8.0 + k as f32 * 18.0, w - 82.0, INK1);
        }
        cy += log_h + 12.0;
        let id = ID_FAILURE + 2 * i as u32;
        let mut bx = x + 30.0;
        if !f.resolved {
            bx += p.button(id, bx, cy, "Přepnout do okna", Btn::Secondary, true, None, false) + 8.0;
        }
        p.button(id + 1, bx, cy, &flash_label(ui, id + 1, "Zkopírovat chybu"), Btn::Secondary, true, None, false);
        out.failures.push((f.open.clone(), f.log.clone()));
        y += h + 12.0;
    }
    y - 12.0 - y0
}

// ----- Projekty -----

fn draw_projekty(p: &P, d: &Data, y0: f32, out: &mut Out) -> f32 {
    let rows = all_rows(d);
    let mut names: Vec<String> = d.day.buckets.iter().map(|(n, _)| n.clone()).collect();
    for r in &rows {
        if !names.contains(&r.project) {
            names.push(r.project.clone());
        }
    }
    if names.is_empty() {
        return empty_card(p, y0, 760.0f32.min(MW), "Dnes zatím žádné projekty", "Jakmile agent začne pracovat, uvidíš tu tokeny a relace podle projektu.");
    }
    let now_idx = (((d.now - d.day.start) / lista::activity::BUCKET_S).max(0) as usize).min(lista::activity::BUCKETS - 1);
    let first = now_idx.saturating_sub(26);
    let cw = (MW - 12.0) / 2.0;
    let ch = 16.0 + 20.0 + 10.0 + 28.0 + 10.0 + 40.0 + 10.0 + 16.0 + 16.0;
    for (i, name) in names.iter().enumerate() {
        let x = MX + (i % 2) as f32 * (cw + 12.0);
        let y = y0 + (i / 2) as f32 * (ch + 12.0);
        let id = ID_PROJECT + i as u32;
        let q = if p.pressed(id) { P { alpha: p.alpha * 0.92, ..*p } } else { *p };
        card(&q, x, y, cw, ch);
        if q.hover(id) {
            q.rrect(x, y, cw, ch, 4.0, 0xFFFFFF, 0.05);
        }
        let color = project_color(d, name);
        q.rrect(x + 16.0, y + 21.0, 10.0, 10.0, 3.0, color, 1.0);
        q.text(name, 14.0, 500.0, 20.0, x + 34.0, y + 16.0, cw - 140.0, INK1, Align::Left);
        // agents used here, most used first
        let mut used: Vec<(usize, usize)> = Vec::new();
        for r in rows.iter().filter(|r| r.project == *name) {
            let ai = agent_index(r.agent);
            match used.iter_mut().find(|u| u.0 == ai) {
                Some(u) => u.1 += 1,
                None => used.push((ai, 1)),
            }
        }
        used.sort_by(|a, b| b.1.cmp(&a.1));
        for (k, (ai, _)) in used.iter().enumerate() {
            q.tile(AGENTS[*ai].2, x + cw - 16.0 - 16.0 - k as f32 * 22.0, y + 18.0, 16.0);
        }
        let vals: Vec<u64> = d.day.buckets.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap_or_default();
        let total: u64 = vals.iter().sum();
        let mut cy = y + 16.0 + 20.0 + 10.0;
        let vw = q.text(&if total == 0 { "0".to_owned() } else { tok_total(total) }, 22.0, 600.0, 28.0, x + 16.0, cy, 200.0, INK1, Align::Left);
        q.text("tokenů dnes", 12.0, 400.0, 16.0, x + 16.0 + vw + 6.0, cy + 9.0, 120.0, INK3, Align::Left);
        cy += 28.0 + 10.0;
        let window: Vec<f64> = (first..first + 27).map(|k| vals.get(k).copied().unwrap_or(0) as f64).collect();
        let max = window.iter().copied().fold(0.0, f64::max).max(1.0);
        q.area(x + 16.0, cy, cw - 32.0, 40.0, &window, max * 1.1, color);
        cy += 40.0 + 10.0;
        let here: Vec<&Row> = rows.iter().filter(|r| r.project == *name).collect();
        let running = here.iter().filter(|r| r.status == 0).count();
        let waiting = here.iter().filter(|r| r.status == 1).count();
        let mut foot = relace_count(here.len());
        if running > 0 {
            foot.push_str(&format!(" · {running} {}", plural(running, "běží", "běží", "běží")));
        }
        if waiting > 0 {
            foot.push_str(&format!(" · {}", waiting_text(waiting)));
        }
        q.text(&foot, 12.0, 400.0, 16.0, x + 16.0, cy, cw - 140.0, INK2, Align::Left);
        if running + waiting > 0 {
            q.text("Naposledy teď", 12.0, 400.0, 16.0, x + cw - 16.0, cy, 120.0, INK3, Align::Right);
        }
        q.hit(id, x, y, cw, ch);
        out.projects.push(name.clone());
    }
    let n = names.len().div_ceil(2);
    n as f32 * (ch + 12.0) - 12.0
}

// ----- settings rows -----

fn group(p: &P, label: &str, x: f32, y: &mut f32) {
    *y += 12.0;
    p.text(label, 12.0, 500.0, 16.0, x, *y, 400.0, INK2, Align::Left);
    *y += 16.0 + 4.0;
}

#[allow(clippy::too_many_arguments)]
fn switch_row(p: &P, id: u32, x: f32, y: &mut f32, w: f32, label: &str, sub: Option<&str>, on: bool, tile: Option<&str>) {
    let h = if sub.is_some() { 52.0 } else { 36.0 };
    let mut lx = x;
    if let Some(t) = tile {
        p.tile(t, x, *y + (h - 16.0) / 2.0, 16.0);
        lx += 16.0 + 8.0;
    }
    match sub {
        Some(s) => {
            p.text(label, 13.0, 400.0, 18.0, lx, *y + 8.0, w - 60.0, INK1, Align::Left);
            p.text(s, 12.0, 400.0, 16.0, lx, *y + 8.0 + 18.0, w - 60.0, INK3, Align::Left);
        }
        None => {
            p.text(label, 13.0, 400.0, 18.0, lx, *y + 9.0, w - 60.0, INK1, Align::Left);
        }
    }
    p.switch(x + w - 32.0, *y + (h - 18.0) / 2.0, on, false);
    p.hit(id, x, *y, w, h);
    *y += h;
}

fn draw_upozorneni(p: &P, y0: f32) -> f32 {
    let s = settings::get();
    let a = &s.alerts;
    let (x, w) = (MX, 480.0);
    let mut y = y0 - 12.0;
    group(p, "Limity", x, &mut y);
    p.text("Upozornit, když limit dosáhne", 13.0, 400.0, 18.0, x, y + 9.0, w - 200.0, INK1, Align::Left);
    let checked = [70u8, 80, 90].iter().position(|t| *t == a.threshold).unwrap_or(1);
    p.segmented(ID_THRESHOLD, x + w - 180.0, y + 2.0, 180.0, &["70\u{00A0}%", "80\u{00A0}%", "90\u{00A0}%"], checked, false);
    y += 36.0;
    switch_row(p, ID_ALERT, x, &mut y, w, "Ukázat odhad, kdy limit dojde", Some("Podle tempa za posledních 30 minut"), a.eta, None);
    switch_row(p, ID_ALERT + 1, x, &mut y, w, "Hlídat i týdenní limit", None, a.weekly, None);
    group(p, "Agenti", x, &mut y);
    switch_row(p, ID_ALERT + 2, x, &mut y, w, "Agent chce schválit akci", Some("Povolíš nebo zamítneš přímo z upozornění"), a.approve, None);
    switch_row(p, ID_ALERT + 3, x, &mut y, w, "Agent čeká na odpověď", Some("Když čeká déle než 1 minutu"), a.waiting, None);
    switch_row(p, ID_ALERT + 4, x, &mut y, w, "Relace skončila chybou", None, a.error, None);
    switch_row(p, ID_ALERT + 5, x, &mut y, w, "Relace doběhla", None, a.done, None);
    y += 16.0;
    p.button(ID_TEST_ALERT, x, y, "Vyzkoušet upozornění", Btn::Secondary, false, None, false);
    y += 32.0;
    y - y0
}

/// One look option (mockup .style-opt): 1 px line, 12 px padding, radio 16, title 13/600, text 12/16.
/// Returns its height.
#[allow(clippy::too_many_arguments)]
pub(crate) fn style_option(p: &P, id: u32, x: f32, y: f32, w: f32, on: bool, title: &str, sub: &str) -> f32 {
    let sub_lines = wrap_lines(p, sub, 12.0, 400.0, w - 70.0);
    let h = 13.0 + 18.0 + sub_lines.len() as f32 * 16.0 + 13.0;
    p.rrect(x, y, w, h, 10.0, if on { 0xFFFFFF } else { 0x000000 }, if on { 0.08 } else { 0.22 });
    p.rrect_line(x, y, w, h, 10.0, 0xFFFFFF, if on { 0.28 } else { 0.06 });
    if !on && p.hover(id) {
        p.rrect(x, y, w, h, 10.0, 0xFFFFFF, 0.04);
    }
    // .style-radio: 1.5 px ring in ink-3; checked: a 5 px ring in ink-1
    if on {
        p.ring(x + 14.0, y + 13.0 + 9.0, 16.0, 5.0, INK1);
    } else {
        p.dot_d(x + 14.0, y + 13.0 + 9.0, 16.0, INK3, true);
    }
    p.text(title, 13.0, 600.0, 18.0, x + 14.0 + 16.0 + 12.0, y + 13.0, w - 70.0, INK1, Align::Left);
    for (k, l) in sub_lines.iter().enumerate() {
        p.text(l, 12.0, 400.0, 16.0, x + 14.0 + 16.0 + 12.0, y + 13.0 + 18.0 + k as f32 * 16.0, w - 70.0, INK2, Align::Left);
    }
    p.hit(id, x, y, w, h);
    h
}

fn draw_naliste(p: &P, y0: f32) -> f32 {
    let s = settings::get();
    let c = s.chooser().clone();
    let (x, w) = (MX, 420.0);
    let mut y = y0;
    p.text("Vyber, co uvidíš v liště a kde budou systémové údaje.", 12.0, 400.0, 16.0, x, y, w, INK3, Align::Left);
    y += 16.0;
    group(p, "Vzhled", x, &mut y);
    let opts = [
        (Style::Limity, "Limity", "Měřáky limitů přímo na liště. Kliknutím otevřeš agenty, limity a systém."),
        (Style::Pilulka, "Pilulka", "Kapsle s tím, co agent právě dělá. Rozbalí se do karty s detaily."),
    ];
    for (i, (st, title, sub)) in opts.iter().enumerate() {
        let on = s.style() == *st;
        y += style_option(p, ID_STYLE + i as u32, x, y, w, on, title, sub) + 8.0;
    }
    y -= 8.0;
    group(p, "Služby", x, &mut y);
    for (i, (name, tile)) in [("Claude", "claude"), ("Codex", "codex"), ("Antigravity", "antigravity")].iter().enumerate() {
        switch_row(p, ID_SERVICE + i as u32, x, &mut y, w, name, None, c.services[i], Some(tile));
    }
    group(p, "Agenti", x, &mut y);
    switch_row(p, ID_AGENTS, x, &mut y, w, "Běžící agenti", Some("Kdo běží a kdo čeká na tebe"), c.agents, None);
    group(p, "Systém", x, &mut y);
    for (i, name) in ["CPU", "GPU", "RAM"].iter().enumerate() {
        switch_row(p, ID_METRIC + i as u32, x, &mut y, w, name, None, c.metrics[i], None);
    }
    let none = !c.metrics.iter().any(|m| *m);
    group(p, "Kde zobrazit", x, &mut y);
    let place = [Place::Off, Place::Lista, Place::Nad, Place::Roh].iter().position(|pl| *pl == c.place).unwrap_or(3);
    p.segmented(ID_PLACE, x, y, w, &["Vypnuto", "V liště", "Nad lištou", "V rohu"], place, none);
    y += 32.0;
    group(p, "Klávesová zkratka", x, &mut y);
    let h = 52.0;
    p.text("Otevřít pop-up", 13.0, 400.0, 18.0, x, y + 8.0, w - 60.0, INK1, Align::Left);
    let mut kx = x;
    for (k, key) in ["Ctrl", "Alt", "L"].iter().enumerate() {
        if k > 0 {
            kx += p.text("+", 12.0, 400.0, 16.0, kx + 4.0, y + 8.0 + 20.0, 12.0, INK3, Align::Left) + 8.0;
        }
        kx += p.kbd(kx, y + 8.0 + 18.0, key);
    }
    p.switch(x + w - 32.0, y + (h - 18.0) / 2.0, s.shortcut, false);
    p.hit(ID_SHORTCUT, x, y, w, h);
    y += h;
    y - y0
}

// ----- Limity -----

fn draw_limity(p: &P, d: &Data, y0: f32) -> f32 {
    let cw = (MW - 12.0) / 2.0;
    let ch = 16.0 + 20.0 + 8.0 + 4.0 + 4.0 + 4.0 + 8.0 + 16.0 + 16.0;
    for (i, pr) in d.providers.iter().enumerate().take(3) {
        let x = MX + (i % 2) as f32 * (cw + 12.0);
        let y = y0 + (i / 2) as f32 * (ch + 12.0);
        card(p, x, y, cw, ch);
        p.tile(AGENTS[i].2, x + 16.0, y + 18.0, 16.0);
        p.text(pr.name, 14.0, 500.0, 20.0, x + 16.0 + 16.0 + 8.0, y + 16.0, cw - 200.0, INK1, Align::Left);
        let Some(l) = pr.last_ok.as_ref() else {
            let e = pr.error.as_ref().map(|e| crate::popup::error_text(e, i)).unwrap_or_else(|| "Načítám…".into());
            p.text(&e, 12.0, 400.0, 16.0, x + 16.0, y + 16.0 + 20.0 + 8.0, cw - 32.0, INK3, Align::Left);
            continue;
        };
        let pct = |w: &Option<lista::limits::Window>| w.as_ref().map(|w| fmt_pct(w.used_pct)).unwrap_or_else(|| "—".into());
        let week = pct(&l.long);
        let five = pct(&l.short);
        let ww = p.text(&week, 13.0, 600.0, 18.0, x + cw - 16.0, y + 17.0, 80.0, INK1, Align::Right);
        let sw = p.text("·", 13.0, 600.0, 18.0, x + cw - 16.0 - ww - 6.0, y + 17.0, 20.0, INK3, Align::Right);
        let fw = p.text(&five, 13.0, 600.0, 18.0, x + cw - 16.0 - ww - 6.0 - sw - 6.0, y + 17.0, 80.0, INK1, Align::Right);
        if l.short.as_ref().is_some_and(|w| w.used_pct >= 80.0) {
            p.icon("warn", x + cw - 16.0 - ww - 6.0 - sw - 6.0 - fw - 4.0 - 12.0, y + 20.0, 12.0, WARN);
        }
        let mut my = y + 16.0 + 20.0 + 8.0;
        for w in [&l.short, &l.long] {
            let v = w.as_ref().map(|w| w.used_pct).unwrap_or(0.0);
            p.meter(x + 16.0, my, cw - 32.0, v, meter_color(v));
            my += 4.0 + 4.0;
        }
        my += 4.0;
        let reset5 = l.short.as_ref().and_then(|w| w.resets_at).map(|r| format!("5h reset {}", in_time(r - d.now)));
        let week_at = l.long.as_ref().and_then(|w| w.resets_at).map(|r| format!("týden {}", on_day(r)));
        let eta = l.short.as_ref().and_then(|w| crate::toast::eta(i, w.used_pct, w.resets_at));
        let (line, ink) = match eta {
            Some((secs, _)) => (format!("Dojde za {}{}", eta_text(secs), reset5.map(|r| format!(" · {r}")).unwrap_or_default()), INK2),
            None => ([reset5, week_at].into_iter().flatten().collect::<Vec<_>>().join(" · "), INK3),
        };
        p.text(&line, 12.0, 400.0, 16.0, x + 16.0, my, cw - 32.0, ink, Align::Left);
    }
    let n = d.providers.len().min(3).div_ceil(2);
    n as f32 * (ch + 12.0) - 12.0
}
