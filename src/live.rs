//! Live data besides the limits: today's activity of the agents (every 5 s) and the system load (every 1 s),
//! each on its own thread. The UI thread is told through the control window.

use lista::activity::{Day, Scanner};
use lista::system::{Load, Sampler};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const WM_APP_ACTIVITY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 3;
pub const WM_APP_SYS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 4;
/// Samples kept per metric (30 s at 1 Hz, as the mockup).
pub const SAMPLES: usize = 30;

static DAY: Mutex<Option<Arc<Day>>> = Mutex::new(None);

#[derive(Clone, Default)]
pub struct Sys {
    pub cur: Option<Load>,
    /// CPU, GPU, RAM, oldest first.
    pub series: [VecDeque<f64>; 3],
}

static SYS: Mutex<Option<Sys>> = Mutex::new(None);

pub fn day() -> Arc<Day> {
    DAY.lock().unwrap().clone().unwrap_or_default()
}

pub fn sys() -> Sys {
    SYS.lock().unwrap().clone().unwrap_or_default()
}

fn post(msg: u32) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(crate::control()), msg, Default::default(), Default::default());
    }
}

pub fn start() {
    std::thread::spawn(|| {
        let mut sc = Scanner::new();
        loop {
            let d = Arc::new(sc.scan());
            *DAY.lock().unwrap() = Some(d);
            post(WM_APP_ACTIVITY);
            std::thread::sleep(Duration::from_secs(5));
        }
    });
    std::thread::spawn(|| {
        let mut s = Sampler::new();
        loop {
            let l = s.sample();
            {
                let mut g = SYS.lock().unwrap();
                let sys = g.get_or_insert_with(Sys::default);
                for (i, v) in [Some(l.cpu), l.gpu, Some(l.ram)].into_iter().enumerate() {
                    if let Some(v) = v {
                        sys.series[i].push_back(v);
                        while sys.series[i].len() > SAMPLES {
                            sys.series[i].pop_front();
                        }
                    }
                }
                sys.cur = Some(l);
            }
            post(WM_APP_SYS);
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

/// Labels of the three metrics, long form (pop-up, corner): no GPU temperature (Windows gives none to read).
pub fn metric_label(i: usize, long: bool, sys: &Sys) -> String {
    match i {
        0 => "CPU".into(),
        1 => "GPU".into(),
        _ => match sys.cur.filter(|_| long) {
            Some(l) => format!("RAM · {}\u{00A0}GB", l.ram_total_gb.round() as i64),
            None => "RAM".into(),
        },
    }
}

pub fn metric_value(i: usize, sys: &Sys) -> Option<f64> {
    let l = sys.cur?;
    match i {
        0 => Some(l.cpu),
        1 => l.gpu,
        _ => Some(l.ram),
    }
}

/// Sparkline window: the samples' range with some air, at least 20 points tall, inside 0..100.
pub fn spark_window(v: &VecDeque<f64>) -> (f64, f64) {
    let lo = v.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !lo.is_finite() {
        return (0.0, 100.0);
    }
    let mid = (lo + hi) / 2.0;
    let half = ((hi - lo) / 2.0 + 4.0).max(10.0);
    let (mut a, mut b) = (mid - half, mid + half);
    if a < 0.0 {
        b -= a;
        a = 0.0;
    }
    if b > 100.0 {
        a -= b - 100.0;
        b = 100.0;
    }
    (a.max(0.0), b)
}
