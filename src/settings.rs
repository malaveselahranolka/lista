//! The user's settings (mockup app state): look of the strip, what each look shows, alerts, the shortcut.
//! Stored in %APPDATA%\Lista\settings.json; every change applies at once and is saved at once.

use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Limity,
    Pilulka,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Off,
    Lista,
    Nad,
    Roh,
}

impl Place {
    pub const ALL: [Place; 4] = [Place::Off, Place::Lista, Place::Nad, Place::Roh];
    pub const LABELS: [&'static str; 4] = ["Vypnuto", "V liště", "Nad lištou", "V rohu"];
    fn key(self) -> &'static str {
        ["off", "lista", "nad", "roh"][self as usize]
    }
    fn from_key(s: &str) -> Option<Place> {
        Place::ALL.into_iter().find(|p| p.key() == s)
    }
}

/// What one look shows (each look remembers its own).
#[derive(Clone, Debug, PartialEq)]
pub struct Chooser {
    /// Claude, Codex, Antigravity.
    pub services: [bool; 3],
    pub agents: bool,
    /// CPU, GPU, RAM.
    pub metrics: [bool; 3],
    pub place: Place,
}

impl Chooser {
    /// Where the system values show; off when no metric is on.
    pub fn hud(&self) -> Place {
        if self.metrics.iter().any(|m| *m) {
            self.place
        } else {
            Place::Off
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alerts {
    /// 70, 80 or 90.
    pub threshold: u8,
    pub eta: bool,
    pub weekly: bool,
    pub approve: bool,
    pub waiting: bool,
    pub error: bool,
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// None until the first-run choice.
    pub style: Option<Style>,
    pub limity: Chooser,
    pub pilulka: Chooser,
    pub alerts: Alerts,
    pub shortcut: bool,
    /// Native-only options (not in the mockup): meters in the services' colours, start with Windows.
    pub brand_colors: bool,
    pub autostart: bool,
    /// Where the user left the Přehled window (screen pixels, top left); None = above the strip.
    pub prehled_pos: Option<(i32, i32)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            style: None,
            limity: Chooser { services: [true; 3], agents: true, metrics: [true; 3], place: Place::Roh },
            pilulka: Chooser { services: [true, false, false], agents: true, metrics: [true; 3], place: Place::Nad },
            alerts: Alerts { threshold: 80, eta: true, weekly: true, approve: true, waiting: true, error: true, done: false },
            shortcut: true,
            brand_colors: false,
            autostart: true,
            prehled_pos: None,
        }
    }
}

/// The look tried in the first-run dialog (0 none, 1 Limity, 2 Pilulka): shown, never saved.
static PREVIEW: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_preview(s: Option<Style>) {
    PREVIEW.store(match s { None => 0, Some(Style::Limity) => 1, Some(Style::Pilulka) => 2 }, std::sync::atomic::Ordering::Relaxed);
    crate::settings_changed();
}

pub fn preview() -> Option<Style> {
    match PREVIEW.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(Style::Limity),
        2 => Some(Style::Pilulka),
        _ => None,
    }
}

impl Settings {
    /// The look on screen: the one being tried in the first-run dialog, else the saved one.
    pub fn style(&self) -> Style {
        preview().or(self.style).unwrap_or(Style::Limity)
    }
    /// No look chosen yet and none being tried: the strip shows only the app mark.
    pub fn undecided(&self) -> bool {
        self.style.is_none() && preview().is_none()
    }
    pub fn chooser(&self) -> &Chooser {
        match self.style() {
            Style::Limity => &self.limity,
            Style::Pilulka => &self.pilulka,
        }
    }
    pub fn chooser_mut(&mut self) -> &mut Chooser {
        match self.style() {
            Style::Limity => &mut self.limity,
            Style::Pilulka => &mut self.pilulka,
        }
    }
}

static SETTINGS: Mutex<Option<Settings>> = Mutex::new(None);

pub fn path() -> Option<std::path::PathBuf> {
    // tests run against their own file, never the user's
    if let Some(p) = std::env::var_os("LISTA_SETTINGS") {
        return Some(std::path::PathBuf::from(p));
    }
    std::env::var_os("APPDATA").map(|d| std::path::PathBuf::from(d).join("Lista").join("settings.json"))
}

fn chooser_from(v: &serde_json::Value, d: &Chooser) -> Chooser {
    let b = |k: &str, def: bool| v[k].as_bool().unwrap_or(def);
    Chooser {
        services: [b("claude", d.services[0]), b("codex", d.services[1]), b("antigravity", d.services[2])],
        agents: b("agents", d.agents),
        metrics: [b("cpu", d.metrics[0]), b("gpu", d.metrics[1]), b("ram", d.metrics[2])],
        place: v["place"].as_str().and_then(Place::from_key).unwrap_or(d.place),
    }
}

fn chooser_json(c: &Chooser) -> serde_json::Value {
    serde_json::json!({
        "claude": c.services[0], "codex": c.services[1], "antigravity": c.services[2], "agents": c.agents,
        "cpu": c.metrics[0], "gpu": c.metrics[1], "ram": c.metrics[2], "place": c.place.key(),
    })
}

pub fn load() {
    let file = path().and_then(|p| std::fs::read_to_string(p).ok());
    let v = file.as_deref().and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
    let d = Settings::default();
    let s = match &v {
        None => d,
        Some(v) => {
            let mut limity = chooser_from(&v["chooser"]["limity"], &d.limity);
            // settings of the first version: one switch for the badge, Limity was the only look
            if v["chooser"].is_null() {
                if let Some(a) = v["agents"].as_bool() {
                    limity.agents = a;
                }
            }
            let a = &v["alerts"];
            let ab = |k: &str, def: bool| a[k].as_bool().unwrap_or(def);
            Settings {
                style: match v["style"].as_str() {
                    Some("limity") => Some(Style::Limity),
                    Some("pilulka") => Some(Style::Pilulka),
                    // an install from before the look choice existed already uses Limity: no first-run dialog
                    _ if v["style"].is_null() && v.get("style").is_none() => Some(Style::Limity),
                    _ => None,
                },
                pilulka: chooser_from(&v["chooser"]["pilulka"], &d.pilulka),
                limity,
                alerts: Alerts {
                    threshold: a["threshold"].as_u64().map(|t| t as u8).filter(|t| [70, 80, 90].contains(t)).unwrap_or(d.alerts.threshold),
                    eta: ab("eta", d.alerts.eta),
                    weekly: ab("weekly", d.alerts.weekly),
                    approve: ab("approve", d.alerts.approve),
                    waiting: ab("waiting", d.alerts.waiting),
                    error: ab("error", d.alerts.error),
                    done: ab("done", d.alerts.done),
                },
                shortcut: v["shortcut"].as_bool().unwrap_or(d.shortcut),
                brand_colors: v["brand_colors"].as_bool().unwrap_or(d.brand_colors),
                autostart: v["autostart"].as_bool().unwrap_or(d.autostart),
                prehled_pos: v["prehled_pos"].as_array().and_then(|a| Some((a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32))),
            }
        }
    };
    *SETTINGS.lock().unwrap() = Some(s);
}

fn save(s: &Settings) {
    let Some(p) = path() else { return };
    let v = serde_json::json!({
        "style": match s.style { None => serde_json::Value::Null, Some(Style::Limity) => "limity".into(), Some(Style::Pilulka) => "pilulka".into() },
        "chooser": { "limity": chooser_json(&s.limity), "pilulka": chooser_json(&s.pilulka) },
        "alerts": { "threshold": s.alerts.threshold, "eta": s.alerts.eta, "weekly": s.alerts.weekly, "approve": s.alerts.approve,
                    "waiting": s.alerts.waiting, "error": s.alerts.error, "done": s.alerts.done },
        "shortcut": s.shortcut,
        "brand_colors": s.brand_colors,
        "autostart": s.autostart,
        "prehled_pos": s.prehled_pos.map(|(x, y)| serde_json::json!([x, y])),
        // kept for the first version's reader
        "agents": s.limity.agents,
    });
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn get() -> Settings {
    SETTINGS.lock().unwrap().clone().unwrap_or_default()
}

/// Changes and saves something no surface draws (the Přehled position): no broadcast.
pub fn update_quiet(f: impl FnOnce(&mut Settings)) {
    let s = {
        let mut g = SETTINGS.lock().unwrap();
        let s = g.get_or_insert_with(Settings::default);
        let before = s.clone();
        f(s);
        if *s == before {
            return;
        }
        s.clone()
    };
    save(&s);
}

/// Changes the settings, saves them and tells every surface to follow.
pub fn update(f: impl FnOnce(&mut Settings)) {
    let s = {
        let mut g = SETTINGS.lock().unwrap();
        let s = g.get_or_insert_with(Settings::default);
        let before = s.clone();
        f(s);
        if *s == before {
            return;
        }
        s.clone()
    };
    save(&s);
    crate::settings_changed();
}
