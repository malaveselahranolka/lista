//! CPU, GPU and RAM load for the strip and the pop-up's Systém section. Windows' own counters, read-only.
//! CPU comes from the system times between two samples, RAM from the memory status, GPU from the
//! "GPU Engine" performance counters the way Task Manager adds them up: per engine the sum over processes,
//! then the busiest engine.

use std::collections::HashMap;
use windows::core::w;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Performance::*;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Load {
    /// 0–100
    pub cpu: f64,
    /// 0–100; None when the counters are not available (no GPU driver counters, remote session)
    pub gpu: Option<f64>,
    /// 0–100
    pub ram: f64,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
}

pub struct Sampler {
    cpu_last: Option<(u64, u64)>,
    query: PDH_HQUERY,
    gpu: Option<PDH_HCOUNTER>,
}

// The PDH handles are only used from the thread that owns the sampler, one call at a time.
unsafe impl Send for Sampler {}

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

impl Sampler {
    pub fn new() -> Self {
        let mut query = PDH_HQUERY::default();
        let mut gpu = None;
        unsafe {
            if PdhOpenQueryW(None, 0, &mut query) == 0 {
                let mut c = PDH_HCOUNTER::default();
                if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut c) == 0 {
                    gpu = Some(c);
                    // rate counters need a first sample to compare with
                    let _ = PdhCollectQueryData(query);
                }
            }
        }
        let mut s = Sampler { cpu_last: None, query, gpu };
        s.cpu();
        s
    }

    fn cpu(&mut self) -> f64 {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
            return 0.0;
        }
        // kernel time includes idle time
        let (idle, total) = (ft(idle), ft(kernel) + ft(user));
        let pct = match self.cpu_last {
            Some((i0, t0)) if total > t0 => {
                let dt = (total - t0) as f64;
                ((dt - idle.saturating_sub(i0) as f64) / dt * 100.0).clamp(0.0, 100.0)
            }
            _ => 0.0,
        };
        self.cpu_last = Some((idle, total));
        pct
    }

    fn gpu(&mut self) -> Option<f64> {
        let c = self.gpu?;
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut size, mut count) = (0u32, 0u32);
            let r = PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if r != PDH_MORE_DATA || size == 0 {
                return Some(0.0);
            }
            // the buffer holds the items followed by their names; u64 keeps it aligned for the f64 values
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(c, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return None;
            }
            let mut per_engine: HashMap<String, f64> = HashMap::new();
            for item in std::slice::from_raw_parts(items, count as usize) {
                if item.FmtValue.CStatus != 0 {
                    continue;
                }
                let name = item.szName.to_string().unwrap_or_default();
                // "pid_1234_luid_0x0_0x1_phys_0_eng_3_engtype_3D": the engine is everything after the pid
                let engine = name.split_once("_luid_").map(|(_, rest)| rest.to_string()).unwrap_or(name);
                *per_engine.entry(engine).or_default() += item.FmtValue.Anonymous.doubleValue;
            }
            Some(per_engine.values().cloned().fold(0.0, f64::max).clamp(0.0, 100.0))
        }
    }

    pub fn sample(&mut self) -> Load {
        let cpu = self.cpu();
        let gpu = self.gpu();
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let (ram, used, total) = if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() {
            let gb = 1024.0 * 1024.0 * 1024.0;
            let total = m.ullTotalPhys as f64 / gb;
            let used = (m.ullTotalPhys - m.ullAvailPhys) as f64 / gb;
            (if total > 0.0 { used / total * 100.0 } else { 0.0 }, used, total)
        } else {
            (0.0, 0.0, 0.0)
        };
        Load { cpu, gpu, ram, ram_used_gb: used, ram_total_gb: total }
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        if !self.query.0.is_null() {
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
        }
    }
}
