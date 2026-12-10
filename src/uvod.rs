//! First-run dialog (mockup sec. 8, .first-run): pick the look. The strip shows the picked look live
//! (with an outline) until "Pokračovat" saves it. Shown only while no look has been saved.

use crate::settings::{self, Style};
use crate::ui::*;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_MOUSELEAVE: u32 = 0x02A3;
const W: f32 = 380.0;
/// Measured in the mockup (content is fixed text).
const H: f32 = 403.0;
/// 56 px over the page bottom of a 48 px taskbar.
const ABOVE_TASKBAR: f32 = 8.0;
const RADIUS: f32 = 10.0;
const TINT_ALPHA: f32 = 0.55;
const ID_LIMITY: u32 = 1;
const ID_PILULKA: u32 = 2;
const ID_CONTINUE: u32 = 3;

static RAW: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static GLASS: RefCell<Option<Glass>> = const { RefCell::new(None) };
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static PTR: Cell<Pointer> = const { Cell::new(Pointer { hover: 0, pressed: 0, focus: 0 }) };
    static HITS: RefCell<Vec<Hit>> = const { RefCell::new(Vec::new()) };
    static SHOWN: Cell<bool> = const { Cell::new(false) };
}

fn hwnd() -> Option<HWND> {
    let raw = RAW.load(Ordering::Relaxed);
    (raw != 0).then_some(HWND(raw as *mut _))
}

fn paint() {
    let s = SCALE.get();
    let picked = settings::preview();
    let hits = GLASS.with(|gc| {
        let gc = gc.borrow();
        let Some(glass) = gc.as_ref() else { return Vec::new() };
        glass.draw(s, PTR.get(), |p| {
            p.hline(RADIUS, 0.0, W - 2.0 * RADIUS, 0.07);
            p.app_mark(20.0, 20.0, 32.0);
            p.text("Vítej v Liště", 16.0, 600.0, 22.0, 64.0, 25.0, 280.0, INK1, Align::Left);
            p.text_wrap("Lišta hlídá tvoje AI agenty a limity přímo v liště Windows. Vyber, jak tam má vypadat.", 13.0, 400.0, 18.0, 20.0, 62.0, 338.0, INK2, false);
            p.text("Vzhled", 12.0, 500.0, 16.0, 20.0, 111.0, 200.0, INK2, Align::Left);
            let mut y = 131.0;
            for (id, st, title, sub) in [
                (ID_LIMITY, Style::Limity, "Limity", "Měřáky limitů přímo na liště. Kliknutím otevřeš agenty, limity a systém."),
                (ID_PILULKA, Style::Pilulka, "Pilulka", "Kapsle s tím, co agent právě dělá. Rozbalí se do karty s detaily."),
            ] {
                y += crate::prehled::style_option(p, id, 20.0, y, 338.0, picked == Some(st), title, sub) + 8.0;
            }
            p.text_wrap("Náhled uvidíš hned dole na liště. Vzhled změníš kdykoli v přehledu v sekci Na liště.", 12.0, 400.0, 16.0, 20.0, 301.0, 338.0, INK3, false);
            if picked.is_some() {
                p.button(ID_CONTINUE, W - 20.0, 349.0, "Pokračovat", Btn::Primary, false, None, true);
            } else {
                // disabled until a look is picked
                let q = P { alpha: 0.4, ..*p };
                q.button(0, W - 20.0, 349.0, "Pokračovat", Btn::Primary, false, None, true);
            }
        })
    });
    HITS.with(|h| *h.borrow_mut() = hits);
}

fn place(h: HWND) {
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
        let (w, hh) = ((W * scale).round() as i32, (H * scale).round() as i32);
        let bottom = tr.top - (ABOVE_TASKBAR * scale).round() as i32;
        let x = (sr.right - w).max(tr.left + (8.0 * scale) as i32);
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), x, bottom - hh, w, hh, SWP_NOACTIVATE);
        GLASS.with(|gc| {
            if let Some(g) = gc.borrow_mut().as_mut() {
                let _ = g.layout(w, hh, RADIUS * scale, TINT_ALPHA);
            }
        });
    }
}

fn create() -> Option<HWND> {
    let h = glass_window(w!("ListaUvod"), w!("Vítej v Liště"), Some(proc_))?;
    match Glass::new(h) {
        Ok(g) => {
            GLASS.with(|gc| *gc.borrow_mut() = Some(g));
            RAW.store(h.0 as isize, Ordering::Relaxed);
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

/// Shows the dialog (first start: no look saved yet).
pub fn show() {
    if settings::get().style.is_some() {
        return;
    }
    let Some(h) = hwnd().or_else(create) else { return };
    place(h);
    paint();
    let first = !SHOWN.replace(true);
    if first {
        GLASS.with(|gc| {
            if let Some(g) = gc.borrow().as_ref() {
                g.closed_pose(&POPUP_MOTION, SCALE.get());
            }
        });
    }
    unsafe {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
    }
    if first {
        GLASS.with(|gc| {
            if let Some(g) = gc.borrow().as_ref() {
                g.animate(true, &POPUP_MOTION, SCALE.get(), None);
            }
        });
    }
    crate::hud::update();
}

/// The dialog is on screen (the HUD over the taskbar steps aside).
pub fn is_open() -> bool {
    hwnd().is_some_and(|h| unsafe { IsWindowVisible(h).as_bool() }) && settings::get().style.is_none()
}

/// A click on the strip before the choice: bring the dialog back to the front.
pub fn focus() {
    show();
}

fn finish(ticket: u64) {
    let _ = ticket;
    if let Some(h) = hwnd() {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
    crate::hud::update();
}

extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp, SCALE.get());
                let id = HITS.with(|h| hit_at(&h.borrow(), x, y));
                let mut ptr = PTR.get();
                if ptr.hover != id {
                    ptr.hover = id;
                    PTR.set(ptr);
                    paint();
                }
                let mut t = windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT>() as u32,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut t);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                if PTR.replace(Pointer::default()) != Pointer::default() {
                    paint();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp, SCALE.get());
                let id = HITS.with(|h| hit_at(&h.borrow(), x, y));
                PTR.set(Pointer { pressed: id, hover: id, focus: 0 });
                paint();
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp, SCALE.get());
                let id = HITS.with(|h| hit_at(&h.borrow(), x, y));
                let pressed = PTR.get().pressed;
                PTR.set(Pointer { pressed: 0, hover: id, focus: 0 });
                if id != 0 && id == pressed {
                    match id {
                        ID_LIMITY => settings::set_preview(Some(Style::Limity)),
                        ID_PILULKA => settings::set_preview(Some(Style::Pilulka)),
                        ID_CONTINUE => {
                            if let Some(st) = settings::preview() {
                                // the dialog closes, then the chosen look stays in the strip (no pop-up opens)
                                GLASS.with(|gc| {
                                    if let Some(g) = gc.borrow().as_ref() {
                                        g.animate(false, &POPUP_MOTION, SCALE.get(), Some((finish, 0)));
                                    }
                                });
                                settings::update(|s| s.style = Some(st));
                                settings::set_preview(None);
                                return LRESULT(0);
                            }
                        }
                        _ => {}
                    }
                }
                paint();
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                if let Ok(c) = LoadCursorW(None, if PTR.get().hover != 0 { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
