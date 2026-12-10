#![allow(dead_code)]
//! What every glass window of Lišta shares: the live blurred glass (Windows.UI.Composition host
//! backdrop cut by an anti-aliased mask, under a dark tint), the compositor-run open and close motion,
//! the Direct2D painter with the mockup's controls, Czech text formatting and hit testing.
//! All of it lives on the UI thread (thread-locals); the text and shapes are drawn on one shared software
//! (WARP) device to keep memory low.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{h, implement, w, Interface, GUID, HSTRING, PCWSTR};
use windows::Foundation::{IPropertyValue, Size, TypedEventHandler};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl};
use windows::Graphics::SizeInt32;
use windows::System::DispatcherQueueController;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::*;
use windows::Win32::System::WinRT::Composition::*;
use windows::Win32::System::WinRT::Graphics::Direct2D::{GRAPHICS_EFFECT_PROPERTY_MAPPING, IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl};
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::{Matrix3x2, Vector2, Vector3};

include!(concat!(env!("OUT_DIR"), "/tiles.rs"));

// ---------- colours (mockup tokens, glass values) ----------

pub fn rgb(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: ((hex >> 16) & 255) as f32 / 255.0, g: ((hex >> 8) & 255) as f32 / 255.0, b: (hex & 255) as f32 / 255.0, a }
}
pub const INK1: u32 = 0xFCFCFC;
pub const INK2: u32 = 0xD2D2D2; // mockup A8A8A8, lighter at the user's request so it reads over light windows
pub const INK3: u32 = 0xBABABA; // mockup 8A8A8A, same reason
pub const TRACK: u32 = 0x2A2A2A;
pub const METER: u32 = 0x8FB0F0;
pub const WARN: u32 = 0xF6A911;
pub const CRIT: u32 = 0xD4433A;
pub const RUN: u32 = 0x8BAEFB;
pub const OK: u32 = 0x1AB117;
pub const LIVE: u32 = 0x53A87D;
pub const STALE: u32 = 0x6E6E6E;
pub const LINE: u32 = 0x262626;
pub const LINE_SOFT: u32 = 0x1F1F1F;
pub const LINE_STRONG: u32 = 0x333333;
pub const BG2: u32 = 0x111111;
pub const BG3: u32 = 0x222222;
pub const GLYPH: u32 = 0xB8B8BD;
/// Project colours (chart, Projekty, table squares), in order.
pub const SERIES: [u32; 4] = [0x8BAEFB, 0xD2E5FB, 0x36A89F, 0x4A6BD6];

pub fn meter_color(pct: f64) -> u32 {
    if pct >= 95.0 {
        CRIT
    } else if pct >= 80.0 {
        WARN
    } else {
        METER
    }
}

// ---------- texts (Czech) ----------

pub fn now_s() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn fmt_pct(p: f64) -> String {
    format!("{}\u{00A0}%", p.round() as i64)
}

pub fn ago(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("před {s}\u{00A0}s")
    } else if s < 3600 {
        format!("před {}\u{00A0}min", s / 60)
    } else if s < 86_400 {
        format!("před {}\u{00A0}h", s / 3600)
    } else {
        format!("před {}\u{00A0}d", s / 86_400)
    }
}

/// Running time: "4:05", "1:02:09".
pub fn clock(secs: i64) -> String {
    let s = secs.max(0);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A finished duration: "26 min", "1 h 06 min", "40 s".
pub fn duration(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s}\u{00A0}s")
    } else if s < 3600 {
        format!("{}\u{00A0}min", s / 60)
    } else {
        format!("{}\u{00A0}h {:02}\u{00A0}min", s / 3600, s % 3600 / 60)
    }
}

/// "184,2k", "1,21 M".
pub fn tok(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{}\u{00A0}M", format!("{:.2}", n as f64 / 1e6).replace('.', ","))
    } else {
        format!("{}k", format!("{:.1}", n as f64 / 1e3).replace('.', ","))
    }
}

/// Totals: "3,56 M", "892k".
pub fn tok_total(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{}\u{00A0}M", format!("{:.2}", n as f64 / 1e6).replace('.', ","))
    } else {
        format!("{}k", (n as f64 / 1e3).round() as u64)
    }
}

/// Popup row: "184,2k tok.", "1,21 M tok."
pub fn tokens(n: u64) -> String {
    format!("{} tok.", tok(n))
}

pub fn in_time(secs: i64) -> String {
    let s = secs.max(0);
    let (h, m) = (s / 3600, s % 3600 / 60);
    if h > 0 {
        format!("za {h}\u{00A0}h {m:02}\u{00A0}min")
    } else {
        format!("za {m}\u{00A0}min")
    }
}

/// Local time parts of an epoch: (weekday 0 = Sunday, day, month 1-12, year, hour, minute, second).
pub fn local(epoch: i64) -> Option<(u16, u16, u16, u16, u16, u16, u16)> {
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ft_val = (epoch.max(0) as u64 + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ft_val as u32, dwHighDateTime: (ft_val >> 32) as u32 };
    let mut utc = Default::default();
    let mut l = windows::Win32::Foundation::SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut l).is_err() {
            return None;
        }
    }
    Some((l.wDayOfWeek, l.wDay, l.wMonth, l.wYear, l.wHour, l.wMinute, l.wSecond))
}

/// "v pondělí 14:32" for a moment within a week, local time.
pub fn on_day(epoch: i64) -> String {
    let Some((wd, _, _, _, h, m, _)) = local(epoch) else { return String::new() };
    let day = ["v neděli", "v pondělí", "v úterý", "ve středu", "ve čtvrtek", "v pátek", "v sobotu"][wd as usize % 7];
    format!("{day} {h}:{m:02}")
}

pub fn hm(epoch: i64) -> String {
    local(epoch).map(|(_, _, _, _, h, m, _)| format!("{h}:{m:02}")).unwrap_or_default()
}

pub fn hms(epoch: i64) -> String {
    local(epoch).map(|(_, _, _, _, h, m, s)| format!("{h:02}:{m:02}:{s:02}")).unwrap_or_default()
}

/// "9. prosince"
pub fn day_month(epoch: i64) -> String {
    const M: [&str; 12] = ["ledna", "února", "března", "dubna", "května", "června", "července", "srpna", "září", "října", "listopadu", "prosince"];
    local(epoch).map(|(_, d, mo, ..)| format!("{d}. {}", M[(mo as usize).clamp(1, 12) - 1])).unwrap_or_default()
}

/// Local midnight of today, as epoch seconds.
pub fn today_start() -> i64 {
    let t = now_s();
    let Some((_, _, _, _, h, m, s)) = local(t) else { return t - t % 86_400 };
    t - (h as i64 * 3600 + m as i64 * 60 + s as i64)
}

pub fn join_cz(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [a] => (*a).to_owned(),
        _ => format!("{} a {}", items[..items.len() - 1].join(", "), items[items.len() - 1]),
    }
}

/// Czech plural: 1 -> one, 2-4 -> few, else many.
pub fn plural<'a>(n: usize, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    match n {
        1 => one,
        2..=4 => few,
        _ => many,
    }
}

pub fn relace_count(n: usize) -> String {
    format!("{n} {}", plural(n, "relace", "relace", "relací"))
}

pub fn active_text(n: usize) -> String {
    format!("{n} {}", plural(n, "aktivní agent", "aktivní agenti", "aktivních agentů"))
}

pub fn waiting_text(n: usize) -> String {
    format!("{n} {}", plural(n, "čeká", "čekají", "čeká"))
}

// ---------- system state ----------

pub fn glass_allowed() -> bool {
    let mut v: u32 = 1;
    let mut sz = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut sz),
        )
    };
    let transparency = r != ERROR_SUCCESS || v != 0;
    let mut ps = SYSTEM_POWER_STATUS::default();
    let saver = unsafe { GetSystemPowerStatus(&mut ps).is_ok() } && ps.SystemStatusFlag == 1;
    transparency && !saver
}

/// "Show animations in Windows" off: fade only, as the mockup's reduced-motion rules.
pub fn reduced_motion() -> bool {
    let mut on: i32 = 1;
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut i32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    on == 0
}

// ---------- shared graphics ----------

pub struct Gfx {
    pub factory: ID2D1Factory1,
    pub dw: IDWriteFactory6,
    fonts: IDWriteFontCollection2,
    pub round: ID2D1StrokeStyle,
    brush: RefCell<Option<ID2D1SolidColorBrush>>,
    tiles: RefCell<Vec<Option<ID2D1Bitmap>>>,
    paths: RefCell<HashMap<&'static str, ID2D1PathGeometry>>,
}

impl Gfx {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory6 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fonts = dw.GetSystemFontCollection(false, DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC)?;
            let round = factory.cast::<ID2D1Factory>()?.CreateStrokeStyle(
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
            Ok(Gfx {
                factory,
                dw,
                fonts,
                round,
                brush: RefCell::new(None),
                tiles: RefCell::new(vec![None; TILES.len()]),
                paths: RefCell::new(HashMap::new()),
            })
        }
    }

    /// Service tile ("claude", "codex", "antigravity") pre-rendered from the mockup, nearest size at or above `px`.
    pub fn tile(&self, rt: &ID2D1RenderTarget, key: &str, px: u32) -> Option<ID2D1Bitmap> {
        let best = TILES.iter().enumerate().filter(|(_, t)| t.0 == key).min_by_key(|(_, t)| if t.1 >= px { t.1 - px } else { 1000 + px - t.1 })?.0;
        let mut tiles = self.tiles.borrow_mut();
        if tiles[best].is_none() {
            let (_, size, data) = TILES[best];
            let bp = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            tiles[best] = unsafe { rt.CreateBitmap(D2D_SIZE_U { width: size, height: size }, Some(data.as_ptr() as *const _), size * 4, &bp).ok() };
        }
        tiles[best].clone()
    }

    fn path(&self, d: &'static str) -> Option<ID2D1PathGeometry> {
        if let Some(g) = self.paths.borrow().get(d) {
            return Some(g.clone());
        }
        let g = svg_path(&self.factory, d)?;
        self.paths.borrow_mut().insert(d, g.clone());
        Some(g)
    }
}

/// One per UI thread: the dispatcher queue the compositor needs, the compositor and the drawing device.
pub struct Shared {
    _dq: DispatcherQueueController,
    pub comp: Compositor,
    device: CompositionGraphicsDevice,
    pub gfx: Gfx,
}

thread_local! {
    static SHARED: RefCell<Option<Rc<Shared>>> = const { RefCell::new(None) };
    static INSTANT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with surfaces opening and closing at once (keyboard shortcut: the mockup's is-instant).
pub fn instantly(f: impl FnOnce()) {
    INSTANT.set(true);
    f();
    INSTANT.set(false);
}

pub fn shared() -> Option<Rc<Shared>> {
    SHARED.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_none() {
            *s = make_shared().ok().map(Rc::new);
        }
        s.clone()
    })
}

fn make_shared() -> windows::core::Result<Shared> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dq = CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })?;
        let comp = Compositor::new()?;
        let gfx = Gfx::new()?;
        let mut dev = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)?;
        let dxgi: IDXGIDevice = dev.ok_or_else(|| windows::core::Error::from(E_FAIL))?.cast()?;
        let d2d = gfx.factory.CreateDevice(&dxgi)?;
        let device = comp.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&d2d)?;
        Ok(Shared { _dq: dq, comp, device, gfx })
    }
}

// ---------- glass ----------

/// The open and close motion of a surface (mockup data-state transitions).
#[derive(Clone, Copy)]
pub struct Motion {
    pub fade_ms: i64,
    pub spring_ms: i64,
    pub close_ms: i64,
    /// Closed pose: this many DIP lower and at this scale (origin bottom-right).
    pub dy: f32,
    pub scale: f32,
}

/// The pop-up's motion, shortened at the user's request (mockup 160 ms fade, 520 ms spring).
pub const POPUP_MOTION: Motion = Motion { fade_ms: 120, spring_ms: 320, close_ms: 170, dy: 8.0, scale: 0.97 };
/// Toasts and the limit alert: translateY(8px) only.
pub const TOAST_MOTION: Motion = Motion { fade_ms: 120, spring_ms: 320, close_ms: 170, dy: 8.0, scale: 1.0 };
/// Přehled: translateY(12px) scale(.98).
pub const DRAWER_MOTION: Motion = Motion { fade_ms: 120, spring_ms: 320, close_ms: 170, dy: 12.0, scale: 0.98 };
/// The bar above the taskbar: translateY(4px).
pub const HUD_MOTION: Motion = Motion { fade_ms: 120, spring_ms: 320, close_ms: 170, dy: 4.0, scale: 1.0 };
/// The corner HUD: fade only.
pub const FADE_MOTION: Motion = Motion { fade_ms: 160, spring_ms: 160, close_ms: 170, dy: 0.0, scale: 1.0 };

/// The mockup's --spring, linear() points: (progress, value).
const SPRING: [(f32, f32); 11] = [
    (0.05, 0.081),
    (0.10, 0.243),
    (0.20, 0.562),
    (0.30, 0.774),
    (0.40, 0.890),
    (0.50, 0.949),
    (0.60, 0.977),
    (0.70, 0.990),
    (0.80, 0.995),
    (0.90, 0.998),
    (1.00, 1.0),
];

/// The spring's progress at t in 0..1 (same curve as the surfaces).
pub fn spring_at(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < SPRING[0].0 {
        return SPRING[0].1 * t / SPRING[0].0;
    }
    for w in SPRING.windows(2) {
        let ((t0, v0), (t1, v1)) = (w[0], w[1]);
        if t <= t1 {
            return v0 + (v1 - v0) * ((t - t0) / (t1 - t0).max(1e-6));
        }
    }
    1.0
}

fn ms(v: i64) -> windows::Foundation::TimeSpan {
    windows::Foundation::TimeSpan { duration: v * 10_000 }
}

/// The visual tree of one surface: panel (animated) = live backdrop cut by a smooth rounded mask, tint,
/// text, hairline. No shadow (it read as a blurred rim over light windows) and no geometric clip (not
/// anti-aliased).
pub struct Glass {
    _target: DesktopWindowTarget,
    pub panel: ContainerVisual,
    backdrop: SpriteVisual,
    mask: CompositionDrawingSurface,
    tint: CompositionColorBrush,
    tint_shape: ShapeVisual,
    tint_geo: CompositionRoundedRectangleGeometry,
    content: SpriteVisual,
    border: ShapeVisual,
    border_geo: CompositionRoundedRectangleGeometry,
    surface: CompositionDrawingSurface,
    size: (i32, i32),
    radius: f32,
}

impl Glass {
    pub fn new(hwnd: HWND) -> windows::core::Result<Self> {
        let sh = shared().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let comp = &sh.comp;
        unsafe {
            let target = comp.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?;
            let root = comp.CreateContainerVisual()?;
            root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
            target.SetRoot(&root)?;
            let panel = comp.CreateContainerVisual()?;
            panel.SetOpacity(0.0)?;
            root.Children()?.InsertAtTop(&panel)?;
            let new_surface = || sh.device.CreateDrawingSurface(Size { Width: 1.0, Height: 1.0 }, DirectXPixelFormat::B8G8R8A8UIntNormalized, DirectXAlphaMode::Premultiplied);
            let top_left = |surf: &CompositionDrawingSurface| -> windows::core::Result<CompositionSurfaceBrush> {
                let b = comp.CreateSurfaceBrushWithSurface(surf)?;
                b.SetStretch(CompositionStretch::None)?;
                b.SetHorizontalAlignmentRatio(0.0)?;
                b.SetVerticalAlignmentRatio(0.0)?;
                Ok(b)
            };
            // A mask brush refuses a backdrop as its source, so the cut goes through the AlphaMask effect.
            let mask = new_surface()?;
            // Over a white window the fixed tint left the glass mid grey and the grey text hard to read: a tone
            // curve first pulls bright backdrops down to about half and leaves dark ones as they were.
            let effect = |tame: bool| -> IGraphicsEffect { AlphaMask { name: std::sync::Mutex::new(HSTRING::new()), sources: [h!("backdrop").clone(), h!("mask").clone()], tame }.into() };
            let factory = comp.CreateEffectFactory(&effect(true)).or_else(|e| {
                crate::dbg(&format!("glass tone curve refused ({e}), plain glass"));
                comp.CreateEffectFactory(&effect(false))
            })?;
            let masked = factory.CreateBrush()?;
            masked.SetSourceParameter(h!("backdrop"), &comp.CreateHostBackdropBrush()?)?;
            masked.SetSourceParameter(h!("mask"), &top_left(&mask)?)?;
            let backdrop = comp.CreateSpriteVisual()?;
            backdrop.SetBrush(&masked)?;
            panel.Children()?.InsertAtTop(&backdrop)?;

            let tint = comp.CreateColorBrush()?;
            let tint_geo = comp.CreateRoundedRectangleGeometry()?;
            let fill = comp.CreateSpriteShapeWithGeometry(&tint_geo)?;
            fill.SetFillBrush(&tint)?;
            let tint_shape = comp.CreateShapeVisual()?;
            tint_shape.Shapes()?.Append(&fill)?;
            panel.Children()?.InsertAtTop(&tint_shape)?;

            let surface = new_surface()?;
            let content = comp.CreateSpriteVisual()?;
            content.SetBrush(&top_left(&surface)?)?;
            panel.Children()?.InsertAtTop(&content)?;

            // hairline, mockup rgba(255,255,255,.09)
            let border_geo = comp.CreateRoundedRectangleGeometry()?;
            let line = comp.CreateSpriteShapeWithGeometry(&border_geo)?;
            line.SetStrokeBrush(&comp.CreateColorBrushWithColor(Color { A: 23, R: 255, G: 255, B: 255 })?)?;
            line.SetStrokeThickness(1.0)?;
            let border = comp.CreateShapeVisual()?;
            border.Shapes()?.Append(&line)?;
            panel.Children()?.InsertAtTop(&border)?;

            Ok(Glass { _target: target, panel, backdrop, mask, tint, tint_shape, tint_geo, content, border, border_geo, surface, size: (0, 0), radius: -1.0 })
        }
    }

    /// Sizes everything for a panel of w x h physical pixels with corner radius `r` px. `tint` is the
    /// alpha of the dark tint over the glass; without transparency (setting off, energy saver) the panel is solid.
    pub fn layout(&mut self, w: i32, h: i32, r: f32, tint: f32) -> windows::core::Result<()> {
        let size = Vector2 { x: w as f32, y: h as f32 };
        self.panel.SetSize(size)?;
        self.panel.SetCenterPoint(Vector3 { x: size.x, y: size.y, z: 0.0 })?;
        self.backdrop.SetSize(size)?;
        self.tint_shape.SetSize(size)?;
        self.tint_geo.SetSize(size)?;
        self.tint_geo.SetCornerRadius(Vector2 { x: r, y: r })?;
        self.content.SetSize(size)?;
        self.border.SetSize(size)?;
        self.border_geo.SetOffset(Vector2 { x: 0.5, y: 0.5 })?;
        self.border_geo.SetSize(Vector2 { x: size.x - 1.0, y: size.y - 1.0 })?;
        self.border_geo.SetCornerRadius(Vector2 { x: r - 0.5, y: r - 0.5 })?;
        let a = if glass_allowed() { (tint * 255.0).round() as u8 } else { 255 };
        self.tint.SetColor(Color { A: a, R: 22, G: 22, B: 25 })?;
        if self.size != (w, h) || self.radius != r {
            let px = SizeInt32 { Width: w.max(1), Height: h.max(1) };
            if self.size != (w, h) {
                self.surface.Resize(px)?;
                self.mask.Resize(px)?;
            }
            self.size = (w, h);
            self.radius = r;
            self.draw_mask(w as f32, h as f32, r)?;
        }
        Ok(())
    }

    fn draw_mask(&self, w: f32, h: f32, r: f32) -> windows::core::Result<()> {
        unsafe {
            let si = self.mask.cast::<ICompositionDrawingSurfaceInterop>()?;
            let mut off = POINT::default();
            let dc: ID2D1DeviceContext = si.BeginDraw(None, &mut off)?;
            dc.SetDpi(96.0, 96.0);
            dc.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
            dc.Clear(Some(&rgb(0, 0.0)));
            if let Ok(white) = dc.CreateSolidColorBrush(&rgb(0xFFFFFF, 1.0), None) {
                dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, radiusX: r, radiusY: r }, &white);
            }
            si.EndDraw()
        }
    }

    /// Redraws the text layer. `f` paints in DIP; the returned hits are in DIP too.
    pub fn draw(&self, scale: f32, state: Pointer, f: impl FnOnce(&P)) -> Vec<Hit> {
        let Some(sh) = shared() else { return Vec::new() };
        let g = &sh.gfx;
        let frame = Frame { hits: RefCell::new(Vec::new()), clips: RefCell::new(Vec::new()), state };
        let Ok(si) = self.surface.cast::<ICompositionDrawingSurfaceInterop>() else { return Vec::new() };
        let mut off = POINT::default();
        let Ok(dc) = (unsafe { si.BeginDraw::<ID2D1DeviceContext>(None, &mut off) }) else { return Vec::new() };
        if let Ok(rt) = dc.cast::<ID2D1RenderTarget>() {
            unsafe {
                rt.SetDpi(96.0, 96.0);
                rt.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                rt.Clear(Some(&rgb(0, 0.0)));
            }
            let br = {
                let mut b = g.brush.borrow_mut();
                if b.is_none() {
                    *b = unsafe { rt.CreateSolidColorBrush(&rgb(INK1, 1.0), None).ok() };
                }
                b.clone()
            };
            if let Some(br) = br {
                let p = P { g, rt: &rt, br: &br, s: scale, alpha: 1.0, fr: &frame, origin: (off.x as f32, off.y as f32) };
                f(&p);
            }
        }
        unsafe {
            let _ = si.EndDraw();
        }
        frame.hits.into_inner()
    }

    /// Puts the panel in its closed pose (where a close ends), ready to open.
    pub fn closed_pose(&self, m: &Motion, scale: f32) {
        let reduced = reduced_motion();
        let _ = self.panel.SetOpacity(0.0);
        let k = if reduced { 1.0 } else { m.scale };
        let _ = self.panel.SetScale(Vector3 { x: k, y: k, z: 1.0 });
        let _ = self.panel.SetOffset(Vector3 { x: 0.0, y: if reduced { 0.0 } else { m.dy * scale }, z: 0.0 });
    }

    /// Shown at rest without motion (keyboard shortcut, style switch: the mockup's is-instant).
    pub fn open_pose(&self) {
        let _ = self.panel.SetOpacity(1.0);
        let _ = self.panel.SetScale(Vector3 { x: 1.0, y: 1.0, z: 1.0 });
        let _ = self.panel.SetOffset(Vector3 { x: 0.0, y: 0.0, z: 0.0 });
    }

    /// Open (from wherever the panel is) or close: opacity ease-out + the closed pose -> rest on the spring;
    /// close back along the same path, ease-out. Reduced motion: opacity only, 150 ms ease.
    /// `done(ticket)` runs when a close has finished.
    pub fn animate(&self, open: bool, m: &Motion, scale: f32, done: Option<(fn(u64), u64)>) {
        if INSTANT.get() {
            for prop in [h!("Opacity"), h!("Scale"), h!("Offset")] {
                let _ = self.panel.StopAnimation(prop);
            }
            if open {
                self.open_pose();
            } else {
                let _ = self.panel.SetOpacity(0.0);
                if let Some((f, t)) = done {
                    f(t);
                }
            }
            return;
        }
        let Some(sh) = shared() else {
            if let Some((f, t)) = done {
                f(t);
            }
            return;
        };
        let comp = &sh.comp;
        let run = || -> windows::core::Result<()> {
            let away = m.dy * scale;
            let reduced = reduced_motion();
            let batch = comp.CreateScopedBatch(CompositionBatchTypes::Animation)?;
            let ease_out = comp.CreateCubicBezierEasingFunction(Vector2 { x: 0.23, y: 1.0 }, Vector2 { x: 0.32, y: 1.0 })?;
            let fade = comp.CreateScalarKeyFrameAnimation()?;
            if reduced {
                let ease = comp.CreateCubicBezierEasingFunction(Vector2 { x: 0.25, y: 0.1 }, Vector2 { x: 0.25, y: 1.0 })?;
                self.panel.SetScale(Vector3 { x: 1.0, y: 1.0, z: 1.0 })?;
                self.panel.SetOffset(Vector3 { x: 0.0, y: 0.0, z: 0.0 })?;
                fade.InsertKeyFrameWithEasingFunction(1.0, if open { 1.0 } else { 0.0 }, &ease)?;
                fade.SetDuration(ms(150))?;
            } else if open {
                fade.InsertKeyFrameWithEasingFunction(1.0, 1.0, &ease_out)?;
                fade.SetDuration(ms(m.fade_ms))?;
                let linear = comp.CreateLinearEasingFunction()?;
                let sc = comp.CreateVector3KeyFrameAnimation()?;
                let off = comp.CreateVector3KeyFrameAnimation()?;
                for (t, v) in SPRING {
                    sc.InsertExpressionKeyFrameWithEasingFunction(t, &HSTRING::from(format!("Lerp(this.StartingValue, Vector3(1, 1, 1), {v})")), &linear)?;
                    off.InsertExpressionKeyFrameWithEasingFunction(t, &HSTRING::from(format!("Lerp(this.StartingValue, Vector3(0, 0, 0), {v})")), &linear)?;
                }
                sc.SetDuration(ms(m.spring_ms))?;
                off.SetDuration(ms(m.spring_ms))?;
                self.panel.StartAnimation(h!("Scale"), &sc)?;
                self.panel.StartAnimation(h!("Offset"), &off)?;
            } else {
                fade.InsertKeyFrameWithEasingFunction(1.0, 0.0, &ease_out)?;
                fade.SetDuration(ms(m.close_ms))?;
                let sc = comp.CreateVector3KeyFrameAnimation()?;
                sc.InsertKeyFrameWithEasingFunction(1.0, Vector3 { x: m.scale, y: m.scale, z: 1.0 }, &ease_out)?;
                sc.SetDuration(ms(m.close_ms))?;
                let off = comp.CreateVector3KeyFrameAnimation()?;
                off.InsertKeyFrameWithEasingFunction(1.0, Vector3 { x: 0.0, y: away, z: 0.0 }, &ease_out)?;
                off.SetDuration(ms(m.close_ms))?;
                self.panel.StartAnimation(h!("Scale"), &sc)?;
                self.panel.StartAnimation(h!("Offset"), &off)?;
            }
            self.panel.StartAnimation(h!("Opacity"), &fade)?;
            batch.End()?;
            if let Some((f, t)) = done.filter(|_| !open) {
                batch.Completed(&TypedEventHandler::new(move |_, _| {
                    f(t);
                    Ok(())
                }))?;
            }
            Ok(())
        };
        if run().is_err() && !open {
            if let Some((f, t)) = done {
                f(t);
            }
        }
    }
}

/// Direct2D's AlphaMask effect described for the compositor: input 0 is the image, input 1 the mask.
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct AlphaMask {
    name: std::sync::Mutex<HSTRING>,
    /// Names of the inputs; the brush fills them with SetSourceParameter.
    sources: [HSTRING; 2],
    /// Input 0 goes through TameHighlights first.
    tame: bool,
}

impl IGraphicsEffect_Impl for AlphaMask_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(self.name.lock().map(|n| n.clone()).unwrap_or_default())
    }
    fn SetName(&self, name: &HSTRING) -> windows::core::Result<()> {
        if let Ok(mut n) = self.name.lock() {
            *n = name.clone();
        }
        Ok(())
    }
}

impl IGraphicsEffectSource_Impl for AlphaMask_Impl {}

impl IGraphicsEffectD2D1Interop_Impl for AlphaMask_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_D2D1AlphaMask)
    }
    fn GetNamedPropertyMapping(&self, _name: &PCWSTR, _index: *mut u32, _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING) -> windows::core::Result<()> {
        Err(E_INVALIDARG.into())
    }
    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }
    fn GetProperty(&self, _index: u32) -> windows::core::Result<IPropertyValue> {
        Err(E_INVALIDARG.into())
    }
    fn GetSource(&self, index: u32) -> windows::core::Result<IGraphicsEffectSource> {
        if index == 0 && self.tame {
            return Ok(TameHighlights { name: std::sync::Mutex::new(HSTRING::new()), source: self.sources[0].clone() }.into());
        }
        let name = self.sources.get(index as usize).ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
        CompositionEffectSourceParameter::Create(name)?.cast()
    }
    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(self.sources.len() as u32)
    }
}

/// Direct2D's GammaTransfer on red, green and blue: out = 0.4 x in^0.65. Dark stays put (the curve crosses
/// itself at about 0.07), white comes out at 0.4. Alpha is left alone.
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct TameHighlights {
    name: std::sync::Mutex<HSTRING>,
    source: HSTRING,
}

const TAME_AMPLITUDE: f32 = 0.4;
const TAME_EXPONENT: f32 = 0.65;

impl IGraphicsEffect_Impl for TameHighlights_Impl {
    fn Name(&self) -> windows::core::Result<HSTRING> {
        Ok(self.name.lock().map(|n| n.clone()).unwrap_or_default())
    }
    fn SetName(&self, name: &HSTRING) -> windows::core::Result<()> {
        if let Ok(mut n) = self.name.lock() {
            *n = name.clone();
        }
        Ok(())
    }
}

impl IGraphicsEffectSource_Impl for TameHighlights_Impl {}

impl IGraphicsEffectD2D1Interop_Impl for TameHighlights_Impl {
    fn GetEffectId(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_D2D1GammaTransfer)
    }
    fn GetNamedPropertyMapping(&self, _name: &PCWSTR, _index: *mut u32, _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING) -> windows::core::Result<()> {
        Err(E_INVALIDARG.into())
    }
    fn GetPropertyCount(&self) -> windows::core::Result<u32> {
        // per channel (R, G, B, A): amplitude, exponent, offset, disable; then clamp output
        Ok(17)
    }
    fn GetProperty(&self, index: u32) -> windows::core::Result<IPropertyValue> {
        use windows::Foundation::PropertyValue;
        let v = match (index / 4, index % 4) {
            (4, _) => PropertyValue::CreateBoolean(true)?,
            (3, 3) => PropertyValue::CreateBoolean(true)?,
            (3, 0) | (3, 1) => PropertyValue::CreateSingle(1.0)?,
            (_, 0) => PropertyValue::CreateSingle(TAME_AMPLITUDE)?,
            (_, 1) => PropertyValue::CreateSingle(TAME_EXPONENT)?,
            (_, 2) => PropertyValue::CreateSingle(0.0)?,
            _ => PropertyValue::CreateBoolean(false)?,
        };
        v.cast()
    }
    fn GetSource(&self, index: u32) -> windows::core::Result<IGraphicsEffectSource> {
        if index != 0 {
            return Err(E_INVALIDARG.into());
        }
        CompositionEffectSourceParameter::Create(&self.source)?.cast()
    }
    fn GetSourceCount(&self) -> windows::core::Result<u32> {
        Ok(1)
    }
}

/// A glass window the mouse goes through and that never takes the focus (HUDs).
pub fn glass_overlay(class: PCWSTR, title: PCWSTR, proc: WNDPROC) -> Option<HWND> {
    let h = glass_window(class, title, proc)?;
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0;
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex as isize);
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
    }
    Some(h)
}

/// The app mark (`P::app_mark`'s geometry) as a `px`-square icon, for a taskbar button.
pub fn mark_icon(px: i32) -> Option<HICON> {
    use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS};
    let n = px.max(1) as usize;
    let k = px as f32 / 512.0;
    let inside = |x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32| {
        if x < l || x > r || y < t || y > b {
            return false;
        }
        let (cx, cy) = (x.clamp(l + rad, r - rad), y.clamp(t + rad, b - rad));
        (x - cx).powi(2) + (y - cy).powi(2) <= rad * rad
    };
    const SS: usize = 4;
    let mut bgra = vec![0u8; n * n * 4];
    for j in 0..n {
        for i in 0..n {
            let (mut cov, mut acc) = (0.0f32, [0.0f32; 3]);
            for sj in 0..SS {
                for si in 0..SS {
                    let x = (i as f32 + (si as f32 + 0.5) / SS as f32) / k;
                    let y = (j as f32 + (sj as f32 + 0.5) / SS as f32) / k;
                    if !inside(x, y, 0.0, 0.0, 512.0, 512.0, 116.0) {
                        continue;
                    }
                    // white -> #C9C9CE along the diagonal, then the three bars in #141416
                    let t = ((x + y) / 1024.0).clamp(0.0, 1.0);
                    let mut c = [255.0 + (201.0 - 255.0) * t, 255.0 + (201.0 - 255.0) * t, 255.0 + (206.0 - 255.0) * t];
                    for (bx, by, bw, bh, a) in [(136.0, 96.0, 104.0, 320.0, 0.28), (136.0, 200.0, 104.0, 216.0, 1.0), (136.0, 312.0, 248.0, 104.0, 1.0)] {
                        if inside(x, y, bx, by, bx + bw, by + bh, 52.0) {
                            for (v, bar) in c.iter_mut().zip([0x14 as f32, 0x14 as f32, 0x16 as f32]) {
                                *v = *v * (1.0 - a) + bar * a;
                            }
                        }
                    }
                    cov += 1.0;
                    for (s, v) in acc.iter_mut().zip(c) {
                        *s += v;
                    }
                }
            }
            if cov > 0.0 {
                let o = (j * n + i) * 4;
                // straight (not premultiplied) alpha, as icons take it
                bgra[o] = (acc[2] / cov).round() as u8;
                bgra[o + 1] = (acc[1] / cov).round() as u8;
                bgra[o + 2] = (acc[0] / cov).round() as u8;
                bgra[o + 3] = (cov / (SS * SS) as f32 * 255.0).round() as u8;
            }
        }
    }
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: px, biHeight: -px, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        let mask = CreateBitmap(px, px, 1, 1, None);
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// A borderless, non-activating-by-default glass window (no taskbar button, topmost, no DWM frame).
pub fn glass_window(class: PCWSTR, title: PCWSTR, proc: WNDPROC) -> Option<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSW { lpfnWndProc: proc, hInstance: inst.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW).ok()?, ..Default::default() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP, class, title, WS_POPUP, 0, 0, 1, 1, None, None, Some(inst.into()), None).ok()?;
        let on: i32 = 1;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as *const _, 4);
        let corner = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const _, 4);
        let no_border: u32 = 0xFFFF_FFFE;
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &no_border as *const _ as *const _, 4);
        Some(h)
    }
}

// ---------- hit testing ----------

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Pointer {
    pub hover: u32,
    pub pressed: u32,
    pub focus: u32,
}

#[derive(Clone, Copy)]
pub struct Hit {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Topmost target under a point (DIP), 0 for none.
/// Width of one line of Segoe UI Variable text in DIP (to size a window before it paints).
pub fn text_width(t: &str, size: f32, weight: f32) -> f32 {
    let Some(sh) = shared() else { return 0.0 };
    let g = &sh.gfx;
    let axes = [
        DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT, value: weight },
        DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_OPTICAL_SIZE, value: size },
    ];
    unsafe {
        let Ok(coll) = g.fonts.cast::<IDWriteFontCollection>() else { return 0.0 };
        let Ok(f) = g.dw.CreateTextFormat(w!("Segoe UI Variable"), &coll, &axes, size, w!("cs-CZ")) else { return 0.0 };
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let wide: Vec<u16> = t.encode_utf16().collect();
        let Ok(l) = g.dw.CreateTextLayout(&wide, &f, 4000.0, 40.0) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = l.GetMetrics(&mut m);
        m.widthIncludingTrailingWhitespace
    }
}

pub fn hit_at(hits: &[Hit], x: f32, y: f32) -> u32 {
    hits.iter().rev().find(|h| x >= h.x && x < h.x + h.w && y >= h.y && y < h.y + h.h).map(|h| h.id).unwrap_or(0)
}

pub fn lparam_xy(lp: LPARAM, scale: f32) -> (f32, f32) {
    (((lp.0 & 0xFFFF) as i16 as f32) / scale, (((lp.0 >> 16) & 0xFFFF) as i16 as f32) / scale)
}

pub struct Frame {
    hits: RefCell<Vec<Hit>>,
    clips: RefCell<Vec<[f32; 4]>>,
    pub state: Pointer,
}

impl Frame {
    pub fn new(state: Pointer) -> Frame {
        Frame { hits: RefCell::new(Vec::new()), clips: RefCell::new(Vec::new()), state }
    }
}

thread_local! {
    static DC_RT: RefCell<Option<ID2D1DCRenderTarget>> = const { RefCell::new(None) };
}

/// Draws a layered window (taskbar parts) in software: `f` paints in DIP on a transparent w x h bitmap.
/// Fully transparent pixels get alpha 1 when `solid`, so the whole box takes the mouse.
pub fn paint_layered(hwnd: HWND, w: i32, h: i32, scale: f32, solid: bool, f: impl FnOnce(&P)) {
    let all = (0.0, 0.0, w as f32 / scale, h as f32 / scale);
    paint_layered_ex(hwnd, w, h, scale, solid.then_some(all), Pointer::default(), f);
}

/// As `paint_layered`, with the pointer state for hover / press and the click targets returned (DIP).
/// Only the `solid` box (DIP x, y, w, h) takes the mouse where nothing is drawn.
pub fn paint_layered_ex(hwnd: HWND, w: i32, h: i32, scale: f32, solid: Option<(f32, f32, f32, f32)>, ptr: Pointer, f: impl FnOnce(&P)) -> Vec<Hit> {
    use windows::Win32::Graphics::Gdi::*;
    let Some(sh) = shared() else { return Vec::new() };
    let g = &sh.gfx;
    if w <= 0 || h <= 0 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let rt = DC_RT.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            *c = unsafe { g.factory.CreateDCRenderTarget(&props).ok() };
        }
        c.clone()
    });
    let Some(rt) = rt else { return hits };
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem, bmp.into());
            let mut ok = false;
            if rt.BindDC(mem, &RECT { left: 0, top: 0, right: w, bottom: h }).is_ok() {
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                rt.BeginDraw();
                rt.Clear(Some(&rgb(0, 0.0)));
                if let Ok(rt0) = rt.cast::<ID2D1RenderTarget>() {
                    if let Ok(br) = rt0.CreateSolidColorBrush(&rgb(INK1, 1.0), None) {
                        let frame = Frame::new(ptr);
                        let p = P { g, rt: &rt0, br: &br, s: scale, alpha: 1.0, fr: &frame, origin: (0.0, 0.0) };
                        f(&p);
                        hits = frame.hits.into_inner();
                    }
                }
                ok = rt.EndDraw(None, None).is_ok();
            }
            if ok {
                if let Some((sx, sy, sw, sh)) = solid {
                    let px = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
                    let (x0, y0) = (((sx * scale) as i32).clamp(0, w), ((sy * scale) as i32).clamp(0, h));
                    let (x1, y1) = ((((sx + sw) * scale).ceil() as i32).clamp(0, w), (((sy + sh) * scale).ceil() as i32).clamp(0, h));
                    for row in y0..y1 {
                        for v in &mut px[(row * w + x0) as usize..(row * w + x1) as usize] {
                            if *v >> 24 == 0 {
                                *v = 0x0100_0000;
                            }
                        }
                    }
                }
                let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
                let _ = UpdateLayeredWindow(hwnd, None, None, Some(&SIZE { cx: w, cy: h }), Some(mem), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
            } else {
                DC_RT.with(|c| *c.borrow_mut() = None);
            }
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
    hits
}

// ---------- painter ----------

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Btn {
    Primary,
    Secondary,
}

/// Draws in DIP; multiplies by the scale itself.
#[derive(Clone, Copy)]
pub struct P<'a> {
    pub g: &'a Gfx,
    pub rt: &'a ID2D1RenderTarget,
    pub br: &'a ID2D1SolidColorBrush,
    pub s: f32,
    pub alpha: f32,
    pub fr: &'a Frame,
    pub origin: (f32, f32),
}

impl P<'_> {
    pub fn color(&self, hex: u32, a: f32) {
        unsafe { self.br.SetColor(&rgb(hex, a * self.alpha)) };
    }

    pub fn hover(&self, id: u32) -> bool {
        id != 0 && self.fr.state.hover == id
    }

    pub fn pressed(&self, id: u32) -> bool {
        id != 0 && self.fr.state.pressed == id && self.fr.state.hover == id
    }

    /// Registers a click target (clipped to the current clip).
    pub fn hit(&self, id: u32, x: f32, y: f32, w: f32, h: f32) {
        let (mut x0, mut y0, mut x1, mut y1) = (x, y, x + w, y + h);
        if let Some(c) = self.fr.clips.borrow().last() {
            x0 = x0.max(c[0]);
            y0 = y0.max(c[1]);
            x1 = x1.min(c[2]);
            y1 = y1.min(c[3]);
        }
        if x1 > x0 && y1 > y0 {
            self.fr.hits.borrow_mut().push(Hit { id, x: x0, y: y0, w: x1 - x0, h: y1 - y0 });
        }
    }

    /// Whether the band y..y+h lies whole inside the current clip: a request counts as on screen only then.
    pub fn whole_in_view(&self, y: f32, h: f32) -> bool {
        self.fr.clips.borrow().last().map_or(true, |c| y >= c[1] - 0.5 && y + h <= c[3] + 0.5)
    }

    pub fn push_clip(&self, x: f32, y: f32, w: f32, h: f32) {
        let s = self.s;
        unsafe { self.rt.PushAxisAlignedClip(&D2D_RECT_F { left: x * s, top: y * s, right: (x + w) * s, bottom: (y + h) * s }, D2D1_ANTIALIAS_MODE_ALIASED) };
        self.fr.clips.borrow_mut().push([x, y, x + w, y + h]);
    }

    pub fn pop_clip(&self) {
        unsafe { self.rt.PopAxisAlignedClip() };
        self.fr.clips.borrow_mut().pop();
    }

    pub fn format(&self, size: f32, weight: f32) -> Option<IDWriteTextFormat3> {
        let axes = [
            DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT, value: weight },
            DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_OPTICAL_SIZE, value: size },
        ];
        unsafe {
            let coll: IDWriteFontCollection = self.g.fonts.cast().ok()?;
            let f = self.g.dw.CreateTextFormat(w!("Segoe UI Variable"), &coll, &axes, size * self.s, w!("cs-CZ")).ok()?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER).ok()?;
            Some(f)
        }
    }

    fn mono_format(&self, size: f32) -> Option<IDWriteTextFormat> {
        unsafe {
            for fam in [w!("Cascadia Mono"), w!("Consolas")] {
                let Ok(dw) = self.g.dw.cast::<IDWriteFactory>() else { return None };
                if let Ok(f) = dw.CreateTextFormat(fam, None, DWRITE_FONT_WEIGHT(350), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * self.s, w!("cs-CZ")) {
                    let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                    let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                    return Some(f);
                }
            }
            None
        }
    }

    fn trimmed(&self, f: &IDWriteTextFormat, text: &str, max_w: f32, lh: f32) -> Option<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let l = self.g.dw.CreateTextLayout(&wide, f, max_w.max(1.0) * self.s, lh * self.s).ok()?;
            let sign = self.g.dw.CreateEllipsisTrimmingSign(f).ok()?;
            l.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &sign).ok()?;
            Some(l)
        }
    }

    pub fn layout(&self, text: &str, size: f32, weight: f32, max_w: f32, lh: f32) -> Option<IDWriteTextLayout> {
        let f = self.format(size, weight)?;
        self.trimmed(&f.cast().ok()?, text, max_w, lh)
    }

    pub fn width(&self, l: &IDWriteTextLayout) -> f32 {
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = l.GetMetrics(&mut m);
        }
        m.widthIncludingTrailingWhitespace / self.s
    }

    fn put(&self, l: &IDWriteTextLayout, x: f32, y: f32, max_w: f32, hex: u32, align: Align) -> f32 {
        let w = self.width(l).min(max_w);
        let left = match align {
            Align::Left => x,
            Align::Right => x - w,
            Align::Center => x - w / 2.0,
        };
        self.color(hex, 1.0);
        unsafe { self.rt.DrawTextLayout(Vector2 { x: left * self.s, y: y * self.s }, l, self.br, D2D1_DRAW_TEXT_OPTIONS_CLIP) };
        w
    }

    /// Text in a line box of height `lh` starting at (x, y). Right alignment ends at x, centre centres on x.
    /// Returns the drawn width.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, t: &str, size: f32, weight: f32, lh: f32, x: f32, y: f32, max_w: f32, hex: u32, align: Align) -> f32 {
        let Some(l) = self.layout(t, size, weight, max_w, lh) else { return 0.0 };
        self.put(&l, x, y, max_w, hex, align)
    }

    /// Monospace (commands, logs): Cascadia Mono 350.
    #[allow(clippy::too_many_arguments)]
    pub fn mono(&self, t: &str, size: f32, lh: f32, x: f32, y: f32, max_w: f32, hex: u32) -> f32 {
        let Some(f) = self.mono_format(size) else { return 0.0 };
        let Some(l) = self.trimmed(&f, t, max_w, lh) else { return 0.0 };
        self.put(&l, x, y, max_w, hex, Align::Left)
    }

    /// Wrapped text (several lines of height `lh`); returns the height used. `mono` for logs.
    #[allow(clippy::too_many_arguments)]
    pub fn text_wrap(&self, t: &str, size: f32, weight: f32, lh: f32, x: f32, y: f32, max_w: f32, hex: u32, mono: bool) -> f32 {
        let f: Option<IDWriteTextFormat> = if mono { self.mono_format(size) } else { self.format(size, weight).and_then(|f| f.cast().ok()) };
        let Some(f) = f else { return 0.0 };
        let wide: Vec<u16> = t.encode_utf16().collect();
        unsafe {
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            let _ = f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, lh * self.s, lh * 0.8 * self.s);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let Ok(l) = self.g.dw.CreateTextLayout(&wide, &f, max_w * self.s, 10_000.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = l.GetMetrics(&mut m);
            self.color(hex, 1.0);
            self.rt.DrawTextLayout(Vector2 { x: x * self.s, y: y * self.s }, &l, self.br, D2D1_DRAW_TEXT_OPTIONS_NONE);
            m.height / self.s
        }
    }

    pub fn measure(&self, t: &str, size: f32, weight: f32) -> f32 {
        self.layout(t, size, weight, 2000.0, 40.0).map(|l| self.width(&l)).unwrap_or(0.0)
    }

    /// Width of `t` when it lays out as exactly one line; None when DirectWrite fails or breaks it (a
    /// request is offered for "Povolit" only when all of it is on that one line).
    pub fn measure_line(&self, t: &str, size: f32, weight: f32) -> Option<f32> {
        let l = self.layout(t, size, weight, 1_000_000.0, 40.0)?;
        let mut m = DWRITE_TEXT_METRICS::default();
        unsafe { l.GetMetrics(&mut m).ok()? };
        (m.lineCount <= 1).then_some(m.widthIncludingTrailingWhitespace / self.s)
    }

    /// Whether `t` fits whole on one monospace line of `max_w` (a request is offered for "Povolit" only then).
    pub fn mono_fits(&self, t: &str, size: f32, max_w: f32) -> bool {
        let Some(f) = self.mono_format(size) else { return false };
        let wide: Vec<u16> = t.encode_utf16().collect();
        unsafe {
            let Ok(l) = self.g.dw.CreateTextLayout(&wide, &f, 1_000_000.0, 100.0) else { return false };
            let mut m = DWRITE_TEXT_METRICS::default();
            if l.GetMetrics(&mut m).is_err() || m.lineCount > 1 {
                return false;
            }
            m.widthIncludingTrailingWhitespace / self.s <= max_w + 0.5
        }
    }

    /// Height of `t` wrapped in monospace at `max_w`, without drawing it.
    pub fn mono_wrap_height(&self, t: &str, size: f32, lh: f32, max_w: f32) -> f32 {
        let Some(f) = self.mono_format(size) else { return lh };
        let wide: Vec<u16> = t.encode_utf16().collect();
        unsafe {
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            let _ = f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, lh * self.s, lh * 0.8 * self.s);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let Ok(l) = self.g.dw.CreateTextLayout(&wide, &f, max_w * self.s, 100_000.0) else { return lh };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = l.GetMetrics(&mut m);
            m.height / self.s
        }
    }

    pub fn rrect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, hex: u32, a: f32) {
        self.color(hex, a);
        let s = self.s;
        unsafe {
            self.rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x * s, top: y * s, right: (x + w) * s, bottom: (y + h) * s }, radiusX: r * s, radiusY: r * s },
                self.br,
            )
        };
    }

    /// A 1 px (physical) outline inside the box.
    #[allow(clippy::too_many_arguments)]
    pub fn rrect_line(&self, x: f32, y: f32, w: f32, h: f32, r: f32, hex: u32, a: f32) {
        self.color(hex, a);
        let s = self.s;
        let i = 0.5;
        unsafe {
            self.rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: (x * s).round() + i, top: (y * s).round() + i, right: ((x + w) * s).round() - i, bottom: ((y + h) * s).round() - i },
                    radiusX: (r * s - i).max(0.0),
                    radiusY: (r * s - i).max(0.0),
                },
                self.br,
                1.0,
                None,
            )
        };
    }

    /// A faint white line, so it reads the same over any glass (dividers: +5 over the dark tint, as the mockup).
    pub fn hline(&self, x: f32, y: f32, w: f32, a: f32) {
        self.hline_c(x, y, w, 0xFFFFFF, a);
    }

    pub fn hline_c(&self, x: f32, y: f32, w: f32, hex: u32, a: f32) {
        self.color(hex, a);
        let s = self.s;
        let yy = (y * s).floor() + 0.5;
        unsafe { self.rt.DrawLine(Vector2 { x: x * s, y: yy }, Vector2 { x: (x + w) * s, y: yy }, self.br, 1.0, None) };
    }

    pub fn vline(&self, x: f32, y: f32, h: f32, hex: u32, a: f32) {
        self.color(hex, a);
        let s = self.s;
        let xx = (x * s).floor() + 0.5;
        unsafe { self.rt.DrawLine(Vector2 { x: xx, y: y * s }, Vector2 { x: xx, y: (y + h) * s }, self.br, 1.0, None) };
    }

    pub fn meter(&self, x: f32, y: f32, w: f32, pct: f64, fill: u32) {
        self.meter_h(x, y, w, 4.0, pct, fill);
    }

    pub fn meter_h(&self, x: f32, y: f32, w: f32, h: f32, pct: f64, fill: u32) {
        self.rrect(x, y, w, h, h / 2.0, TRACK, 1.0);
        let fw = w * (pct as f32 / 100.0).clamp(0.0, 1.0);
        if fw > 0.0 {
            self.rrect(x, y, fw.max(h), h, h / 2.0, fill, 1.0);
        }
    }

    /// 8 px status dot (hollow = stale ring), left edge at x.
    pub fn dot(&self, x: f32, cy: f32, hex: u32, hollow: bool) {
        self.dot_d(x, cy, 8.0, hex, hollow);
    }

    pub fn dot_d(&self, x: f32, cy: f32, d: f32, hex: u32, hollow: bool) {
        let s = self.s;
        let r = d / 2.0;
        self.color(hex, 1.0);
        let e = D2D1_ELLIPSE { point: Vector2 { x: (x + r) * s, y: cy * s }, radiusX: r * s, radiusY: r * s };
        unsafe {
            if hollow {
                let e2 = D2D1_ELLIPSE { radiusX: (r - 0.75) * s, radiusY: (r - 0.75) * s, ..e };
                self.rt.DrawEllipse(&e2, self.br, 1.5 * s, None);
            } else {
                self.rt.FillEllipse(&e, self.br);
            }
        }
    }

    /// A circle of diameter `d` drawn as a ring `w` wide on the inside (CSS inset box-shadow).
    pub fn ring(&self, x: f32, cy: f32, d: f32, w: f32, hex: u32) {
        let s = self.s;
        let r = d / 2.0;
        self.color(hex, 1.0);
        let e = D2D1_ELLIPSE { point: Vector2 { x: (x + r) * s, y: cy * s }, radiusX: (r - w / 2.0) * s, radiusY: (r - w / 2.0) * s };
        unsafe { self.rt.DrawEllipse(&e, self.br, w * s, None) };
    }

    /// Service tile (square `size`, from the mockup).
    pub fn tile(&self, key: &str, x: f32, y: f32, size: f32) {
        let s = self.s;
        if let Some(bmp) = self.g.tile(self.rt, key, (size * s).round() as u32) {
            let r = D2D_RECT_F { left: x * s, top: y * s, right: (x + size) * s, bottom: (y + size) * s };
            unsafe { self.rt.DrawBitmap(&bmp, Some(&r), self.alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
        }
    }

    /// The Lišta app mark: rounded square white -> #C9C9CE with three dark bars (mockup lg-lista).
    pub fn app_mark(&self, x: f32, y: f32, size: f32) {
        let s = self.s;
        let k = size / 512.0;
        let px = |v: f32| v * k * s;
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: rgb(0xFFFFFF, self.alpha) }, D2D1_GRADIENT_STOP { position: 1.0, color: rgb(0xC9C9CE, self.alpha) }];
            if let Ok(coll) = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { x: x * s, y: y * s }, endPoint: Vector2 { x: (x + size) * s, y: (y + size) * s } };
                if let Ok(g) = self.rt.CreateLinearGradientBrush(&props, None, &coll) {
                    let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x * s, top: y * s, right: (x + size) * s, bottom: (y + size) * s }, radiusX: px(116.0), radiusY: px(116.0) };
                    self.rt.FillRoundedRectangle(&rr, &g);
                }
            }
        }
        let bar = |bx: f32, by: f32, bw: f32, bh: f32, a: f32| {
            self.color(0x141416, a);
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: x * s + px(bx), top: y * s + px(by), right: x * s + px(bx + bw), bottom: y * s + px(by + bh) },
                radiusX: px(52.0),
                radiusY: px(52.0),
            };
            unsafe { self.rt.FillRoundedRectangle(&rr, self.br) };
        };
        bar(136.0, 96.0, 104.0, 320.0, 0.28);
        bar(136.0, 200.0, 104.0, 216.0, 1.0);
        bar(136.0, 312.0, 248.0, 104.0, 1.0);
    }

    /// Sparkline: values mapped from [lo, hi] onto the box, 2 px #8FB0F0, round caps.
    #[allow(clippy::too_many_arguments)]
    pub fn sparkline(&self, x: f32, y: f32, w: f32, h: f32, vals: &[f64], lo: f64, hi: f64, hex: u32) {
        if vals.len() < 2 {
            return;
        }
        let s = self.s;
        let span = (hi - lo).max(1e-6);
        let pt = |i: usize, v: f64| {
            let px = x + 1.0 + (w - 2.0) * i as f32 / (vals.len() - 1) as f32;
            let py = y + (h - 1.5) - ((v.clamp(lo, hi) - lo) / span) as f32 * (h - 3.0);
            Vector2 { x: px * s, y: py * s }
        };
        unsafe {
            let Ok(geo) = self.g.factory.CreatePathGeometry() else { return };
            let Ok(sink) = geo.Open() else { return };
            sink.BeginFigure(pt(0, vals[0]), D2D1_FIGURE_BEGIN_HOLLOW);
            for (i, v) in vals.iter().enumerate().skip(1) {
                sink.AddLine(pt(i, *v));
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            self.color(hex, 1.0);
            self.rt.DrawGeometry(&geo, self.br, 2.0 * s, &self.g.round);
        }
    }

    /// Area sparkline for Projekty: fill at 14 % under a 1.5 px line.
    #[allow(clippy::too_many_arguments)]
    pub fn area(&self, x: f32, y: f32, w: f32, h: f32, vals: &[f64], max: f64, hex: u32) {
        if vals.len() < 2 {
            return;
        }
        let s = self.s;
        let max = max.max(1e-6);
        let pt = |i: usize, v: f64| {
            let px = x + w * i as f32 / (vals.len() - 1) as f32;
            let py = y + h - (v / max).clamp(0.0, 1.0) as f32 * (h - 1.0);
            Vector2 { x: px * s, y: py * s }
        };
        unsafe {
            if let Ok(geo) = self.g.factory.CreatePathGeometry() {
                if let Ok(sink) = geo.Open() {
                    sink.BeginFigure(Vector2 { x: x * s, y: (y + h) * s }, D2D1_FIGURE_BEGIN_FILLED);
                    for (i, v) in vals.iter().enumerate() {
                        sink.AddLine(pt(i, *v));
                    }
                    sink.AddLine(Vector2 { x: (x + w) * s, y: (y + h) * s });
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    let _ = sink.Close();
                    self.color(hex, 0.14);
                    self.rt.FillGeometry(&geo, self.br, None);
                }
            }
            if let Ok(geo) = self.g.factory.CreatePathGeometry() {
                if let Ok(sink) = geo.Open() {
                    sink.BeginFigure(pt(0, vals[0]), D2D1_FIGURE_BEGIN_HOLLOW);
                    for (i, v) in vals.iter().enumerate().skip(1) {
                        sink.AddLine(pt(i, *v));
                    }
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    let _ = sink.Close();
                    self.color(hex, 1.0);
                    self.rt.DrawGeometry(&geo, self.br, 1.5 * s, &self.g.round);
                }
            }
        }
    }

    /// Stroke icons from the mockup (16-unit viewBox, round caps).
    pub fn icon(&self, name: &str, x: f32, y: f32, size: f32, hex: u32) {
        let k = size / 16.0 * self.s;
        let pt = |a: f32, b: f32| Vector2 { x: x * self.s + a * k, y: y * self.s + b * k };
        let sw = 1.5 * k;
        self.color(hex, 1.0);
        let line = |a: (f32, f32), b: (f32, f32)| unsafe { self.rt.DrawLine(pt(a.0, a.1), pt(b.0, b.1), self.br, sw, &self.g.round) };
        let circle = |cx: f32, cy: f32, r: f32| unsafe {
            self.rt.DrawEllipse(&D2D1_ELLIPSE { point: pt(cx, cy), radiusX: r * k, radiusY: r * k }, self.br, sw, &self.g.round)
        };
        // The first four are drawn as they were when the pop-up was approved.
        match name {
            "stopwatch" => {
                circle(8.0, 9.0, 5.0);
                line((8.0, 6.5), (8.0, 9.0));
                line((8.0, 9.0), (9.6, 10.0));
                line((6.2, 2.0), (9.8, 2.0));
                line((12.2, 4.8), (13.2, 3.8));
            }
            "clock" => {
                circle(8.0, 8.0, 6.0);
                line((8.0, 4.8), (8.0, 8.0));
                line((8.0, 8.0), (10.2, 9.4));
            }
            "warn" => {
                line((8.0, 2.2), (14.2, 13.0));
                line((14.2, 13.0), (1.8, 13.0));
                line((1.8, 13.0), (8.0, 2.2));
                line((8.0, 6.5), (8.0, 9.5));
                unsafe { self.rt.FillEllipse(&D2D1_ELLIPSE { point: pt(8.0, 11.4), radiusX: 0.85 * k, radiusY: 0.85 * k }, self.br) };
            }
            "refresh" => unsafe {
                if let Ok(geo) = self.g.factory.CreatePathGeometry() {
                    if let Ok(sink) = geo.Open() {
                        sink.BeginFigure(pt(13.5, 8.0), D2D1_FIGURE_BEGIN_HOLLOW);
                        sink.AddArc(&D2D1_ARC_SEGMENT {
                            point: pt(12.1, 4.35),
                            size: D2D_SIZE_F { width: 5.5 * k, height: 5.5 * k },
                            rotationAngle: 0.0,
                            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                            arcSize: D2D1_ARC_SIZE_LARGE,
                        });
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        self.rt.DrawGeometry(&geo, self.br, sw, &self.g.round);
                    }
                }
                line((13.5, 2.5), (13.5, 5.3));
                line((13.5, 5.3), (10.7, 5.3));
            },
            _ => self.icon_def(name, x, y, size, hex),
        }
    }

    fn icon_def(&self, name: &str, x: f32, y: f32, size: f32, hex: u32) {
        let Some((sw, prims)) = icon_prims(name) else { return };
        let k = size / 16.0 * self.s;
        let mut old = Matrix3x2::default();
        unsafe {
            self.rt.GetTransform(&mut old);
            let m = Matrix3x2 { m11: k, m12: 0.0, m21: 0.0, m22: k, m31: x * self.s, m32: y * self.s } * old;
            self.rt.SetTransform(&m);
        }
        for p in prims {
            match *p {
                Prim::Path(d) => {
                    if let Some(g) = self.g.path(d) {
                        self.color(hex, 1.0);
                        unsafe { self.rt.DrawGeometry(&g, self.br, sw, &self.g.round) };
                    }
                }
                Prim::Circle(cx, cy, r, fill) => {
                    let e = D2D1_ELLIPSE { point: Vector2 { x: cx, y: cy }, radiusX: r, radiusY: r };
                    unsafe {
                        match fill {
                            Fill::Solid => {
                                self.color(hex, 1.0);
                                self.rt.FillEllipse(&e, self.br);
                            }
                            Fill::Bg => {
                                self.color(0x181818, 1.0);
                                self.rt.FillEllipse(&e, self.br);
                                self.color(hex, 1.0);
                                self.rt.DrawEllipse(&e, self.br, sw, &self.g.round);
                            }
                            Fill::Stroke => {
                                self.color(hex, 1.0);
                                self.rt.DrawEllipse(&e, self.br, sw, &self.g.round);
                            }
                        }
                    }
                }
                Prim::Rect(rx, ry, rw, rh, rr) => {
                    self.color(hex, 1.0);
                    let r = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: rx, top: ry, right: rx + rw, bottom: ry + rh }, radiusX: rr, radiusY: rr };
                    unsafe { self.rt.DrawRoundedRectangle(&r, self.br, sw, &self.g.round) };
                }
            }
        }
        unsafe { self.rt.SetTransform(&old) };
    }

    // ----- controls (mockup .btn, .icon-btn, .switch, .seg, checkbox, chip, kbd) -----

    /// Pill button, `sm` = 28 high / 12 px text, else 32 / 13 px. Right edge at x when `right`.
    /// Returns its width.
    #[allow(clippy::too_many_arguments)]
    pub fn button(&self, id: u32, x: f32, y: f32, label: &str, kind: Btn, sm: bool, icon: Option<&str>, right: bool) -> f32 {
        let (h, pad, size, lh) = if sm { (28.0, 10.0, 12.0, 16.0) } else { (32.0, 14.0, 13.0, 18.0) };
        let tw = self.measure(label, size, 500.0);
        let iw = if icon.is_some() { 14.0 + 6.0 } else { 0.0 };
        let w = (pad * 2.0 + iw + tw).ceil();
        let x = if right { x - w } else { x };
        let hover = self.hover(id);
        let pressed = self.pressed(id);
        let q = self.scaled_at(pressed, x + w / 2.0, y + h / 2.0, 0.97);
        match kind {
            Btn::Primary => {
                q.rrect(x, y + 1.0, w, h, h / 2.0, 0x000000, 0.25);
                q.rrect(x, y, w, h, h / 2.0, 0xFFFFFF, if hover { 0.99 } else { 0.92 });
                q.hline_c(x + h / 2.0, y + 0.5, w - h, 0xFFFFFF, 0.6);
            }
            Btn::Secondary => {
                q.rrect(x, y, w, h, h / 2.0, 0xFFFFFF, if pressed { 0.05 } else if hover { 0.13 } else { 0.08 });
                q.rrect_line(x, y, w, h, h / 2.0, 0xFFFFFF, 0.07);
                q.hline_c(x + h / 2.0, y + 1.0, w - h, 0xFFFFFF, 0.12);
            }
        }
        let ink = if kind == Btn::Primary { 0x0F0F0F } else { INK1 };
        let mut tx = x + pad;
        if let Some(i) = icon {
            q.icon(i, tx, y + (h - 14.0) / 2.0, 14.0, ink);
            tx += iw;
        }
        q.text(label, size, 500.0, lh, tx, y + (h - lh) / 2.0, tw + 2.0, ink, Align::Left);
        q.restore();
        self.hit(id, x, y, w, h);
        w
    }

    /// Round icon button (32 or 24), icon in INK2, hover fill + INK1.
    pub fn icon_button(&self, id: u32, x: f32, y: f32, size: f32, icon: &str, icon_size: f32) {
        let hover = self.hover(id);
        let q = self.scaled_at(self.pressed(id), x + size / 2.0, y + size / 2.0, 0.95);
        if hover {
            q.rrect(x, y, size, size, size / 2.0, 0xFFFFFF, 0.08);
        }
        q.icon(icon, x + (size - icon_size) / 2.0, y + (size - icon_size) / 2.0, icon_size, if hover { INK1 } else { INK2 });
        q.restore();
        self.hit(id, x, y, size, size);
    }

    /// ✕ / ✓ pair (mockup .appr-pair): two 24 px outlined buttons, gap 6; ✓ turns green on hover. Width 54.
    pub fn decide_pair(&self, deny: u32, allow: u32, x: f32, y: f32) -> f32 {
        self.decide_pair_ex(deny, allow, x, y, true)
    }

    /// ✕ and ✓; when `can_allow` is false (the request is not shown whole) the second button opens it in
    /// Přehled instead (clipboard icon, no green).
    pub fn decide_pair_ex(&self, deny: u32, allow: u32, x: f32, y: f32, can_allow: bool) -> f32 {
        for (i, id) in [deny, allow].into_iter().enumerate() {
            let bx = x + i as f32 * 30.0;
            let ok = i == 1 && can_allow;
            let hover = self.hover(id);
            let q = self.scaled_at(self.pressed(id), bx + 12.0, y + 12.0, 0.96);
            if hover {
                if ok {
                    q.rrect(bx, y, 24.0, 24.0, 6.0, OK, 0.18);
                } else {
                    q.rrect(bx, y, 24.0, 24.0, 6.0, 0xFFFFFF, 0.05);
                }
            }
            q.rrect_line(bx + 0.5, y + 0.5, 23.0, 23.0, 6.0, if hover && ok { OK } else { LINE_STRONG }, 1.0);
            let ink = match (hover, ok) {
                (true, true) => OK,
                (true, false) => INK1,
                _ => INK2,
            };
            q.icon(if ok { "check" } else if i == 1 { "nav-schvaleni" } else { "close" }, bx + 5.0, y + 5.0, 14.0, ink);
            q.restore();
            self.hit(id, bx, y, 24.0, 24.0);
        }
        54.0
    }

    /// 32 x 18 switch.
    pub fn switch(&self, x: f32, y: f32, on: bool, disabled: bool) {
        let q = P { alpha: if disabled { self.alpha * 0.5 } else { self.alpha }, ..*self };
        if on {
            q.rrect(x, y, 32.0, 18.0, 9.0, 0x8BAEFB, 1.0);
        } else {
            q.rrect(x, y, 32.0, 18.0, 9.0, 0xFFFFFF, 0.16);
        }
        let kx = if on { x + 16.0 } else { x + 2.0 };
        q.rrect(kx, y + 3.0, 14.0, 14.0, 7.0, 0x000000, 0.25);
        q.rrect(kx, y + 2.0, 14.0, 14.0, 7.0, 0xFCFCFC, 1.0);
    }

    /// Segmented control: equal columns, glass thumb on the checked one. Ids are id_base + index.
    #[allow(clippy::too_many_arguments)]
    pub fn segmented(&self, id_base: u32, x: f32, y: f32, w: f32, labels: &[&str], checked: usize, disabled: bool) {
        let q = P { alpha: if disabled { self.alpha * 0.5 } else { self.alpha }, ..*self };
        let h = 32.0;
        q.rrect(x, y, w, h, h / 2.0, 0x000000, 0.22);
        q.rrect_line(x, y, w, h, h / 2.0, 0xFFFFFF, 0.06);
        let cw = (w - 4.0) / labels.len() as f32;
        for (i, l) in labels.iter().enumerate() {
            let cx = x + 2.0 + cw * i as f32;
            if i == checked {
                q.rrect(cx, y + 3.0, cw, h - 4.0, (h - 4.0) / 2.0, 0x000000, 0.3);
                q.rrect(cx, y + 2.0, cw, h - 4.0, (h - 4.0) / 2.0, 0xFFFFFF, 0.13);
                q.rrect_line(cx, y + 2.0, cw, h - 4.0, (h - 4.0) / 2.0, 0xFFFFFF, 0.07);
            }
            let id = id_base + i as u32;
            let ink = if i == checked || (!disabled && self.hover(id)) { INK1 } else { INK2 };
            q.text(l, 12.0, 500.0, 16.0, cx + cw / 2.0, y + 8.0, cw - 4.0, ink, Align::Center);
            if !disabled {
                self.hit(id, cx, y, cw, h);
            }
        }
    }

    /// 16 px checkbox: 0 off, 1 on, 2 partial.
    pub fn checkbox(&self, id: u32, x: f32, y: f32, state: u8) {
        if state == 0 {
            self.rrect(x, y, 16.0, 16.0, 4.0, BG2, 1.0);
            self.rrect_line(x, y, 16.0, 16.0, 4.0, LINE_STRONG, 1.0);
        } else {
            self.rrect(x, y, 16.0, 16.0, 4.0, 0x8BAEFB, 1.0);
            if state == 1 {
                self.icon("check", x + 1.0, y + 1.0, 14.0, 0x0F0F0F);
            } else {
                self.rrect(x + 4.0, y + 7.25, 8.0, 1.5, 0.75, 0x0F0F0F, 1.0);
            }
        }
        if id != 0 {
            self.hit(id, x - 6.0, y - 6.0, 28.0, 28.0);
        }
    }

    /// Chip: 24 high, #222, 12/16 500. Returns its width.
    pub fn chip(&self, x: f32, y: f32, label: &str) -> f32 {
        let tw = self.measure(label, 12.0, 500.0);
        let w = tw + 16.0;
        self.rrect(x, y, w, 24.0, 4.0, BG3, 1.0);
        self.text(label, 12.0, 500.0, 16.0, x + 8.0, y + 4.0, tw + 2.0, INK1, Align::Left);
        w
    }

    /// Keyboard key chip. Returns its width.
    pub fn kbd(&self, x: f32, y: f32, label: &str) -> f32 {
        let tw = self.measure(label, 11.0, 500.0);
        let w = (tw + 10.0).max(20.0);
        self.rrect(x, y, w, 20.0, 5.0, LINE_STRONG, 1.0);
        self.rrect(x + 1.0, y + 1.0, w - 2.0, 17.0, 4.0, BG2, 1.0);
        self.text(label, 11.0, 500.0, 16.0, x + w / 2.0, y + 1.5, w, INK1, Align::Center);
        w
    }

    /// Bars glyph (tool activity): bars 3 px wide on a 5 px pitch, 14 high.
    pub fn bars(&self, x: f32, y: f32, heights: &[f32]) {
        for (i, h) in heights.iter().enumerate() {
            let h = h.clamp(1.0, 14.0);
            self.rrect(x + i as f32 * 5.0, y + 14.0 - h, 3.0, h, 1.0, GLYPH, 1.0);
        }
    }

    /// A copy of the painter whose drawing is scaled about (cx, cy) while `on` (press feedback).
    fn scaled_at(&self, on: bool, cx: f32, cy: f32, k: f32) -> Scoped<'_> {
        let mut old = Matrix3x2::default();
        unsafe { self.rt.GetTransform(&mut old) };
        if on {
            let s = self.s;
            let m = Matrix3x2 { m11: k, m12: 0.0, m21: 0.0, m22: k, m31: cx * s * (1.0 - k), m32: cy * s * (1.0 - k) } * old;
            unsafe { self.rt.SetTransform(&m) };
        }
        Scoped { p: *self, old }
    }

    /// Physical offset of the surface in its atlas (for code that sets its own transforms).
    pub fn origin(&self) -> (f32, f32) {
        self.origin
    }
}

struct Scoped<'a> {
    p: P<'a>,
    old: Matrix3x2,
}

impl<'a> std::ops::Deref for Scoped<'a> {
    type Target = P<'a>;
    fn deref(&self) -> &P<'a> {
        &self.p
    }
}

impl Scoped<'_> {
    fn restore(self) {
        unsafe { self.p.rt.SetTransform(&self.old) };
    }
}

// ---------- icons ----------

#[derive(Clone, Copy)]
enum Fill {
    Stroke,
    Solid,
    /// Filled with the surface colour, then stroked (the sliders' knobs).
    Bg,
}

#[derive(Clone, Copy)]
enum Prim {
    Path(&'static str),
    Circle(f32, f32, f32, Fill),
    Rect(f32, f32, f32, f32, f32),
}

/// The mockup's 16-unit icons (ico.* and the Přehled nav), as stroke width + primitives.
fn icon_prims(name: &str) -> Option<(f32, &'static [Prim])> {
    use Prim::*;
    Some(match name {
        "crit" => (1.5, &[Circle(8.0, 8.0, 6.0, Fill::Stroke), Path("M8 5v3.5"), Circle(8.0, 10.8, 0.6, Fill::Solid)]),
        "close" => (1.5, &[Path("M4 4l8 8M12 4l-8 8")]),
        "check" => (1.75, &[Path("M3.8 8.4l2.7 2.7 5.7-6")]),
        "chevron" => (1.5, &[Path("M4 6l4 4 4-4")]),
        "chevron-up" => (1.5, &[Path("M4 10l4-4 4 4")]),
        "search" => (1.5, &[Circle(7.0, 7.0, 4.5, Fill::Stroke), Path("M10.5 10.5 14 14")]),
        "kebab" => (1.5, &[Circle(3.5, 8.0, 1.2, Fill::Solid), Circle(8.0, 8.0, 1.2, Fill::Solid), Circle(12.5, 8.0, 1.2, Fill::Solid)]),
        "sort" => (1.5, &[Path("M5.5 3.5v9M3 6l2.5-2.5L8 6"), Path("M10.5 12.5v-9M8 10l2.5 2.5L13 10")]),
        "sliders" => (
            1.5,
            &[Path("M2.5 4.5h11M2.5 8h11M2.5 11.5h11"), Circle(5.5, 4.5, 1.3, Fill::Bg), Circle(10.5, 8.0, 1.3, Fill::Bg), Circle(6.5, 11.5, 1.3, Fill::Bg)],
        ),
        "gauge" => (1.5, &[Path("M3 11.5a6 6 0 1 1 10 0"), Path("M8 9l2.6-2.8"), Circle(8.0, 9.5, 1.0, Fill::Solid)]),
        "export" => (1.5, &[Path("M8 10V2.5M5.2 5.2 8 2.4l2.8 2.8"), Path("M3 10.5v2.2a.8.8 0 0 0 .8.8h8.4a.8.8 0 0 0 .8-.8v-2.2")]),
        "nav-agenti" => (1.5, &[Rect(2.5, 2.5, 11.0, 3.0, 1.0), Rect(2.5, 6.5, 11.0, 3.0, 1.0), Rect(2.5, 10.5, 11.0, 3.0, 1.0)]),
        "nav-zivy" => (1.5, &[Path("M1.5 8h3l1.5-4 3 8 1.5-4h4")]),
        "nav-schvaleni" => (1.5, &[Rect(4.5, 1.5, 9.0, 11.0, 1.5), Path("M2.5 4.5v8a2 2 0 0 0 2 2h6"), Path("M6.8 7.2l1.6 1.6 2.8-3")]),
        "nav-chyby" => (
            1.5,
            &[
                Path("M2 5V3.5A1.5 1.5 0 0 1 3.5 2H5M11 2h1.5A1.5 1.5 0 0 1 14 3.5V5M14 11v1.5a1.5 1.5 0 0 1-1.5 1.5H11M5 14H3.5A1.5 1.5 0 0 1 2 12.5V11"),
                Path("M8 5.2v3.3"),
                Circle(8.0, 10.8, 0.6, Fill::Solid),
            ],
        ),
        "nav-projekty" => (1.5, &[Path("M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6l1.4 1.5h5A1.5 1.5 0 0 1 14 6v5.5a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5v-7Z")]),
        "nav-upozorneni" => (1.5, &[Path("M4 11V7a4 4 0 0 1 8 0v4l1 1.5H3L4 11Z"), Path("M6.6 14a1.6 1.6 0 0 0 2.8 0")]),
        _ => return None,
    })
}

/// SVG path data (M L H V C S Q A Z, absolute and relative) -> Direct2D geometry in the path's own units.
fn svg_path(factory: &ID2D1Factory1, d: &str) -> Option<ID2D1PathGeometry> {
    let toks = svg_tokens(d);
    let geo = unsafe { factory.CreatePathGeometry().ok()? };
    let sink = unsafe { geo.Open().ok()? };
    let mut i = 0;
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let mut last_ctrl: Option<(f32, f32)> = None;
    let mut open = false;
    let mut cmd = 'M';
    let pt = |x: f32, y: f32| Vector2 { x, y };
    let num = |i: &mut usize| -> Option<f32> {
        match toks.get(*i) {
            Some(Tok::Num(v)) => {
                *i += 1;
                Some(*v)
            }
            _ => None,
        }
    };
    unsafe {
        while i < toks.len() {
            if let Tok::Cmd(c) = toks[i] {
                cmd = c;
                i += 1;
                if c == 'Z' || c == 'z' {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        open = false;
                    }
                    cx = sx;
                    cy = sy;
                    last_ctrl = None;
                    continue;
                }
            }
            let rel = cmd.is_ascii_lowercase();
            let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
            match cmd.to_ascii_uppercase() {
                'M' => {
                    let (x, y) = (num(&mut i)? + ox, num(&mut i)? + oy);
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    sink.BeginFigure(pt(x, y), D2D1_FIGURE_BEGIN_HOLLOW);
                    open = true;
                    (cx, cy, sx, sy) = (x, y, x, y);
                    // further pairs are line-tos
                    cmd = if rel { 'l' } else { 'L' };
                    last_ctrl = None;
                }
                'L' => {
                    let (x, y) = (num(&mut i)? + ox, num(&mut i)? + oy);
                    sink.AddLine(pt(x, y));
                    (cx, cy) = (x, y);
                    last_ctrl = None;
                }
                'H' => {
                    let x = num(&mut i)? + ox;
                    sink.AddLine(pt(x, cy));
                    cx = x;
                    last_ctrl = None;
                }
                'V' => {
                    let y = num(&mut i)? + oy;
                    sink.AddLine(pt(cx, y));
                    cy = y;
                    last_ctrl = None;
                }
                'C' => {
                    let (x1, y1, x2, y2, x, y) = (num(&mut i)? + ox, num(&mut i)? + oy, num(&mut i)? + ox, num(&mut i)? + oy, num(&mut i)? + ox, num(&mut i)? + oy);
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: pt(x1, y1), point2: pt(x2, y2), point3: pt(x, y) });
                    (cx, cy) = (x, y);
                    last_ctrl = Some((x2, y2));
                }
                'S' => {
                    let (x2, y2, x, y) = (num(&mut i)? + ox, num(&mut i)? + oy, num(&mut i)? + ox, num(&mut i)? + oy);
                    let (x1, y1) = last_ctrl.map(|(lx, ly)| (2.0 * cx - lx, 2.0 * cy - ly)).unwrap_or((cx, cy));
                    sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: pt(x1, y1), point2: pt(x2, y2), point3: pt(x, y) });
                    (cx, cy) = (x, y);
                    last_ctrl = Some((x2, y2));
                }
                'Q' => {
                    let (x1, y1, x, y) = (num(&mut i)? + ox, num(&mut i)? + oy, num(&mut i)? + ox, num(&mut i)? + oy);
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: pt(x1, y1), point2: pt(x, y) });
                    (cx, cy) = (x, y);
                    last_ctrl = None;
                }
                'A' => {
                    let (rx, ry, rot) = (num(&mut i)?, num(&mut i)?, num(&mut i)?);
                    let (large, sweep) = (num(&mut i)?, num(&mut i)?);
                    let (x, y) = (num(&mut i)? + ox, num(&mut i)? + oy);
                    sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: pt(x, y),
                        size: D2D_SIZE_F { width: rx.abs(), height: ry.abs() },
                        rotationAngle: rot,
                        sweepDirection: if sweep != 0.0 { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE },
                        arcSize: if large != 0.0 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                    });
                    (cx, cy) = (x, y);
                    last_ctrl = None;
                }
                _ => return None,
            }
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close().ok()?;
    }
    geo.cast().ok()
}

#[derive(Clone, Copy)]
enum Tok {
    Cmd(char),
    Num(f32),
}

fn svg_tokens(d: &str) -> Vec<Tok> {
    let b = d.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut arc_field = 0; // position within an arc's 7 numbers (flags are single digits)
    let mut in_arc = false;
    while i < b.len() {
        let c = b[i] as char;
        if c.is_ascii_alphabetic() {
            out.push(Tok::Cmd(c));
            in_arc = c == 'A' || c == 'a';
            arc_field = 0;
            i += 1;
        } else if c == '-' || c == '.' || c.is_ascii_digit() {
            if in_arc && (arc_field == 3 || arc_field == 4) {
                out.push(Tok::Num(if c == '1' { 1.0 } else { 0.0 }));
                i += 1;
            } else {
                let start = i;
                i += 1;
                let mut dot = c == '.';
                while i < b.len() {
                    let ch = b[i] as char;
                    if ch.is_ascii_digit() {
                        i += 1;
                    } else if ch == '.' && !dot {
                        dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                out.push(Tok::Num(d[start..i].parse().unwrap_or(0.0)));
            }
            if in_arc {
                arc_field = (arc_field + 1) % 7;
            }
        } else {
            i += 1;
        }
    }
    out
}
