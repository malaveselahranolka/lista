//! CPU / GPU / RAM in the place the user picked (mockup sec. 4): "V liště" = inside the taskbar at its left
//! end, "Nad lištou" = a glass bar above the taskbar aligned to the strip, "V rohu" = a glass card in the
//! top-right corner. The floating ones let the mouse through and never take the focus.

use crate::live::{metric_label, metric_value, spark_window, Sys};
use crate::settings::{self, Place};
use crate::ui::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_MOUSELEAVE: u32 = 0x02A3;
const BAR: usize = 0;
const CORNER: usize = 1;
const TINT: f32 = 0.55;

struct Float {
    hwnd: HWND,
    glass: Rc<Glass>,
    shown: bool,
    epoch: u64,
    size: (i32, i32),
}

thread_local! {
    static FLOATS: RefCell<[Option<Float>; 2]> = const { RefCell::new([None, None]) };
    static TASKBAR: Cell<isize> = const { Cell::new(0) };
    static TASKBAR_HOVER: Cell<bool> = const { Cell::new(false) };
}

fn metrics() -> Vec<usize> {
    let m = settings::get().chooser().metrics;
    (0..3).filter(|i| m[*i]).collect()
}

fn place() -> Place {
    settings::get().chooser().hud()
}

/// The bar above the taskbar is set to show (the alerts move up above it, mockup sec. 3).
pub fn bar_reserved() -> bool {
    place() == Place::Nad
}

fn want(kind: usize) -> bool {
    let p = place();
    match kind {
        BAR => p == Place::Nad && !crate::popup::is_open() && !crate::prehled::covers() && !crate::pill::is_open() && !crate::uvod::is_open(),
        _ => p == Place::Roh && !crate::prehled::covers(),
    }
}

/// Follow the settings and the open surfaces: create, show, hide.
pub fn update() {
    for kind in [BAR, CORNER] {
        let on = want(kind);
        let shown = FLOATS.with(|f| f.borrow()[kind].as_ref().is_some_and(|x| x.shown));
        if on {
            ensure_float(kind);
            layout_float(kind);
            paint_float(kind);
            if !shown {
                show_float(kind);
            }
        } else if shown {
            hide_float(kind);
        }
    }
    taskbar_update(true);
}

/// New samples: repaint what is visible, in place.
pub fn tick() {
    for kind in [BAR, CORNER] {
        if FLOATS.with(|f| f.borrow()[kind].as_ref().is_some_and(|x| x.shown)) {
            paint_float(kind);
        }
    }
    taskbar_update(false);
}

// ---------- floating: bar and corner ----------

fn float_size(kind: usize, n: usize) -> (f32, f32) {
    match kind {
        // padding 0 12, items label + 6 + value 32 + 6 + spark 40, gap 16, height 30
        BAR => (24.0 + n as f32 * 110.0 + n.saturating_sub(1) as f32 * 16.0, 30.0),
        // width 248, padding 12, rows 32
        _ => (248.0, 24.0 + n as f32 * 32.0),
    }
}

extern "system" fn float_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

fn ensure_float(kind: usize) {
    if FLOATS.with(|f| f.borrow()[kind].is_some()) {
        return;
    }
    let class = if kind == BAR { w!("ListaHudBar") } else { w!("ListaHudCorner") };
    let Some(h) = glass_overlay(class, w!("Lišta systém"), Some(float_proc)) else { return };
    match Glass::new(h) {
        Ok(glass) => FLOATS.with(|f| f.borrow_mut()[kind] = Some(Float { hwnd: h, glass: Rc::new(glass), shown: false, epoch: 0, size: (0, 0) })),
        Err(_) => unsafe {
            let _ = DestroyWindow(h);
        },
    }
}

fn scale_of(h: HWND) -> f32 {
    unsafe { GetDpiForWindow(h) as f32 / 96.0 }.max(1.0)
}

fn layout_float(kind: usize) {
    let n = metrics().len();
    let Some(tray) = crate::tray() else { return };
    let s = scale_of(tray);
    let (wd, hd) = float_size(kind, n);
    let (w, h) = ((wd * s).round() as i32, (hd * s).round() as i32);
    let mut tr = RECT::default();
    unsafe {
        let _ = GetWindowRect(tray, &mut tr);
    }
    let (x, y) = if kind == BAR {
        // right edge with the strip, 8 DIP above the taskbar (mockup right 212, bottom 56)
        let right = crate::strip()
            .map(|st| {
                let mut r = RECT::default();
                unsafe {
                    let _ = GetWindowRect(st, &mut r);
                }
                r.right
            })
            .unwrap_or(tr.right - (212.0 * s) as i32);
        (right - w, tr.top - (8.0 * s).round() as i32 - h)
    } else {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let _ = GetMonitorInfoW(MonitorFromWindow(tray, MONITOR_DEFAULTTOPRIMARY), &mut mi);
        }
        (mi.rcWork.right - (16.0 * s).round() as i32 - w, mi.rcWork.top + (16.0 * s).round() as i32)
    };
    FLOATS.with(|f| {
        if let Some(fl) = f.borrow_mut()[kind].as_mut() {
            unsafe {
                let _ = SetWindowPos(fl.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            }
            if fl.size != (w, h) {
                fl.size = (w, h);
                if let Some(g) = Rc::get_mut(&mut fl.glass) {
                    let _ = g.layout(w, h, if kind == BAR { 8.0 } else { 10.0 } * s, TINT);
                }
            }
        }
    });
}

fn paint_float(kind: usize) {
    let list = metrics();
    let sys = crate::live::sys();
    FLOATS.with(|f| {
        let f = f.borrow();
        let Some(fl) = f[kind].as_ref() else { return };
        let s = scale_of(fl.hwnd);
        let (wd, _) = float_size(kind, list.len());
        fl.glass.draw(s, Pointer::default(), |p| {
            if kind == BAR {
                draw_bar(p, &list, &sys);
            } else {
                draw_corner(p, &list, &sys, wd);
            }
        });
    });
}

fn value_text(i: usize, sys: &Sys) -> String {
    metric_value(i, sys).map(fmt_pct).unwrap_or_else(|| "—".into())
}

fn spark(p: &P, i: usize, sys: &Sys, x: f32, y: f32, w: f32, h: f32, hex: u32) {
    let v: Vec<f64> = sys.series[i].iter().copied().collect();
    let (lo, hi) = spark_window(&sys.series[i]);
    p.sparkline(x, y, w, h, &v, lo, hi, hex);
}

fn draw_bar(p: &P, list: &[usize], sys: &Sys) {
    let mut x = 12.0;
    for (k, i) in list.iter().enumerate() {
        if k > 0 {
            x += 16.0;
        }
        let lw = p.text(&metric_label(*i, false, sys), 11.0, 400.0, 14.0, x, 8.0, 40.0, INK3, Align::Left);
        let vx = x + lw.max(20.0) + 6.0;
        p.text(&value_text(*i, sys), 12.0, 600.0, 16.0, vx + 32.0, 7.0, 40.0, INK1, Align::Right);
        spark(p, *i, sys, vx + 32.0 + 6.0, 9.0, 40.0, 12.0, METER);
        x = vx + 32.0 + 6.0 + 40.0;
    }
}

fn draw_corner(p: &P, list: &[usize], sys: &Sys, w: f32) {
    // inset 0 1px rgba(255,255,255,.07) as the other surfaces
    p.hline(10.0, 0.0, w - 20.0, 0.07);
    for (k, i) in list.iter().enumerate() {
        let y = 12.0 + k as f32 * 32.0;
        let label_w = w - 24.0 - 56.0 - 44.0 - 12.0;
        p.text(&metric_label(*i, true, sys), 12.0, 400.0, 16.0, 12.0, y + 8.0, label_w, INK2, Align::Left);
        spark(p, *i, sys, 12.0 + label_w + 6.0, y + 8.0, 56.0, 16.0, METER);
        p.text(&value_text(*i, sys), 13.0, 600.0, 18.0, w - 12.0, y + 7.0, 44.0, INK1, Align::Right);
    }
}

fn hidden(ticket: u64) {
    let kind = (ticket & 1) as usize;
    FLOATS.with(|f| {
        if let Some(fl) = f.borrow().get(kind).and_then(|x| x.as_ref()) {
            if fl.epoch == ticket >> 1 && !fl.shown {
                unsafe {
                    let _ = ShowWindow(fl.hwnd, SW_HIDE);
                }
            }
        }
    });
}

fn motion(kind: usize) -> Motion {
    if kind == BAR {
        HUD_MOTION
    } else {
        FADE_MOTION
    }
}

fn show_float(kind: usize) {
    FLOATS.with(|f| {
        if let Some(fl) = f.borrow_mut()[kind].as_mut() {
            let s = scale_of(fl.hwnd);
            fl.epoch += 1;
            fl.shown = true;
            fl.glass.closed_pose(&motion(kind), s);
            unsafe {
                let _ = ShowWindow(fl.hwnd, SW_SHOWNOACTIVATE);
            }
            fl.glass.animate(true, &motion(kind), s, None);
        }
    });
}

fn hide_float(kind: usize) {
    // the animation may call `hidden` at once (no compositor): FLOATS must not be borrowed then
    let go = FLOATS.with(|f| {
        f.borrow_mut()[kind].as_mut().map(|fl| {
            fl.epoch += 1;
            fl.shown = false;
            (fl.hwnd, fl.glass.clone(), fl.epoch << 1 | kind as u64)
        })
    });
    if let Some((h, g, ticket)) = go {
        g.animate(false, &motion(kind), scale_of(h), Some((hidden, ticket)));
    }
}

// ---------- in the taskbar, left end ----------

fn taskbar_hwnd() -> Option<HWND> {
    let h = HWND(TASKBAR.get() as *mut _);
    (!h.is_invalid() && unsafe { IsWindow(Some(h)) }.as_bool()).then_some(h)
}

extern "system" fn taskbar_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_APPCOMMAND => LRESULT(0),
            WM_MOUSEMOVE => {
                if !TASKBAR_HOVER.replace(true) {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                    paint_taskbar(h);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                TASKBAR_HOVER.set(false);
                paint_taskbar(h);
                LRESULT(0)
            }
            WM_DESTROY => {
                if TASKBAR.get() == h.0 as isize {
                    TASKBAR.set(0);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

fn taskbar_width(n: usize) -> f32 {
    // padding 0 8, items label 26 + 6 + value 31 + 6 + spark 32, gap 14
    16.0 + n as f32 * 101.0 + n.saturating_sub(1) as f32 * 14.0
}

/// Create, move or remove the in-taskbar HUD. `force` repaints even when nothing moved.
pub fn taskbar_update(force: bool) {
    let on = place() == Place::Lista;
    let cur = taskbar_hwnd();
    if !on {
        if let Some(h) = cur {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
        return;
    }
    let Some(tray) = crate::tray() else { return };
    let h = match cur {
        Some(h) => h,
        None => unsafe {
            let Ok(inst) = GetModuleHandleW(None) else { return };
            let wc = WNDCLASSW { lpfnWndProc: Some(taskbar_proc), hInstance: inst.into(), lpszClassName: w!("ListaHudTaskbar"), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
            RegisterClassW(&wc);
            let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE, w!("ListaHudTaskbar"), w!("Lišta systém"), WS_POPUP, 0, 0, 1, 1, None, None, Some(inst.into()), None) else { return };
            TASKBAR.set(h.0 as isize);
            crate::embed(h, tray);
            h
        },
    };
    crate::embed(h, tray);
    let s = scale_of(tray);
    let mut tr = RECT::default();
    unsafe {
        let _ = GetWindowRect(tray, &mut tr);
    }
    let w = (taskbar_width(metrics().len()) * s).round() as i32;
    let ht = tr.bottom - tr.top;
    // The mockup puts it at the taskbar's left end; there Windows has the Start button (left-aligned taskbar) or
    // the Widgets button. So it sits right before the strip, 8 DIP apart, in the taskbar's free middle.
    let x = match crate::strip() {
        Some(st) => {
            let mut sr = RECT::default();
            unsafe {
                let _ = GetWindowRect(st, &mut sr);
            }
            sr.left - tr.left - (8.0 * s).round() as i32 - w
        }
        None => (12.0 * s).round() as i32,
    };
    let mut cur_r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut cur_r);
    }
    let moved = cur_r.left - tr.left != x || cur_r.right - cur_r.left != w || cur_r.bottom - cur_r.top != ht;
    if moved {
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOP), x, 0, w, ht, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }
    // also on every new sample (1 s), so nothing to save by skipping
    let _ = force;
    paint_taskbar(h);
}

fn paint_taskbar(h: HWND) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut r);
    }
    let s = scale_of(h);
    let list = metrics();
    let sys = crate::live::sys();
    let light = crate::taskbar_is_light();
    let (ink1, ink3, meter, hover) = if light { (0x1A1A1A, 0x767676, 0x4A6BD6, 0x000000) } else { (INK1, 0x8A8A8A, METER, 0xFFFFFF) };
    let hovered = TASKBAR_HOVER.get();
    paint_layered(h, r.right, r.bottom, s, true, |p| {
        let hh = r.bottom as f32 / s;
        let top = ((hh - 40.0) / 2.0).max(0.0);
        if hovered {
            p.rrect(0.0, top, r.right as f32 / s, 40.0, 6.0, hover, 0.06);
        }
        let mut x = 8.0;
        let mid = hh / 2.0;
        for (k, i) in list.iter().enumerate() {
            if k > 0 {
                x += 14.0;
            }
            p.text(&metric_label(*i, false, &sys), 11.0, 400.0, 14.0, x, mid - 7.0, 26.0, ink3, Align::Left);
            let vx = x + 26.0 + 6.0;
            p.text(&value_text(*i, &sys), 12.0, 600.0, 16.0, vx + 31.0, mid - 8.0, 40.0, ink1, Align::Right);
            let v: Vec<f64> = sys.series[*i].iter().copied().collect();
            let (lo, hi) = spark_window(&sys.series[*i]);
            p.sparkline(vx + 31.0 + 6.0, mid - 6.0, 32.0, 12.0, &v, lo, hi, meter);
            x = vx + 31.0 + 6.0 + 32.0;
        }
    });
}
