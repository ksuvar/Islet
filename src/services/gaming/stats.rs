//! System stats for the strip: CPU (GetSystemTimes), GPU (PDH "GPU Engine" counters, the numbers Task
//! Manager shows), RAM (GlobalMemoryStatusEx), network up/down (GetIfTable2) and a temperature where the PC
//! reports one (PDH "Thermal Zone Information"). A `Sampler` exists only while the strip is visible and is
//! sampled by its 1 s timer on the UI thread; dropping it closes the PDH query.

use std::collections::HashMap;
use std::time::Instant;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::System::Performance::*;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::core::w;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    /// Percent busy.
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
    pub ram: Option<f32>,
    /// Bytes per second.
    pub down: Option<f64>,
    pub up: Option<f64>,
    /// Degrees Celsius.
    pub temp: Option<f32>,
}

/// What to sample (unwanted readings cost nothing).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Want {
    pub cpu: bool,
    pub gpu: bool,
    pub ram: bool,
    pub net: bool,
}

struct Pdh {
    q: PDH_HQUERY,
    gpu: Option<PDH_HCOUNTER>,
    temp: Option<PDH_HCOUNTER>,
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.q);
        }
    }
}

#[derive(Default)]
pub struct Sampler {
    cpu: Option<[u64; 3]>,
    net: Option<(u64, u64, Instant)>,
    pdh: Option<Pdh>,
    pdh_for_gpu: bool,
}

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

impl Sampler {
    pub fn sample(&mut self, w: Want) -> Stats {
        let mut s = Stats::default();
        if w.cpu {
            let (mut i, mut k, mut u) = Default::default();
            if unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)) }.is_ok() {
                let cur = [ft(i), ft(k), ft(u)];
                s.cpu = self.cpu.and_then(|p| cpu_busy(p, cur));
                self.cpu = Some(cur);
            }
        } else {
            self.cpu = None;
        }
        if w.ram {
            let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            if unsafe { GlobalMemoryStatusEx(&mut m) }.is_ok() && m.ullTotalPhys > 0 {
                s.ram = Some(100.0 * (m.ullTotalPhys - m.ullAvailPhys) as f32 / m.ullTotalPhys as f32);
            }
        }
        if w.net {
            if let Some((down, up)) = octets() {
                let now = Instant::now();
                if let Some((d0, u0, t0)) = self.net {
                    let secs = (now - t0).as_secs_f64();
                    s.down = rate(d0, down, secs);
                    s.up = rate(u0, up, secs);
                }
                self.net = Some((down, up, now));
            }
        } else {
            self.net = None;
        }
        // The PDH query also carries the temperature (shown next to CPU), so it lives while CPU or GPU shows.
        if (w.gpu || w.cpu) && (self.pdh.is_none() || self.pdh_for_gpu != w.gpu) {
            self.pdh = Pdh::open(w.gpu);
            self.pdh_for_gpu = w.gpu;
        } else if !w.gpu && !w.cpu {
            self.pdh = None;
        }
        if let Some(p) = &self.pdh
            && unsafe { PdhCollectQueryData(p.q) } == 0
        {
            s.gpu = p.gpu.map(|c| gpu_busy(&array(c)));
            s.temp = p.temp.and_then(|c| hottest(&array(c)));
        }
        if !w.gpu {
            s.gpu = None;
        }
        s
    }
}

impl Pdh {
    fn open(gpu: bool) -> Option<Pdh> {
        let mut q = PDH_HQUERY::default();
        if unsafe { PdhOpenQueryW(None, 0, &mut q) } != 0 {
            return None;
        }
        let add = |path| {
            let mut c = PDH_HCOUNTER::default();
            (unsafe { PdhAddEnglishCounterW(q, path, 0, &mut c) } == 0).then_some(c)
        };
        let p = Pdh {
            q,
            gpu: if gpu { add(w!("\\GPU Engine(*)\\Utilization Percentage")) } else { None },
            temp: add(w!("\\Thermal Zone Information(*)\\Temperature")),
        };
        // Rates need two collections; the first one primes the query.
        unsafe { PdhCollectQueryData(q) };
        Some(p)
    }
}

/// (instance name, value) of every instance of a wildcard counter.
fn array(c: PDH_HCOUNTER) -> Vec<(String, f64)> {
    const NOCAP100: u32 = 0x8000;
    let fmt = PDH_FMT(PDH_FMT_DOUBLE.0 | NOCAP100);
    let (mut size, mut n) = (0u32, 0u32);
    unsafe {
        if PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut n, None) != PDH_MORE_DATA || size == 0 {
            return Vec::new();
        }
        // u64 storage keeps the items 8-byte aligned.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if PdhGetFormattedCounterArrayW(c, fmt, &mut size, &mut n, Some(items)) != 0 {
            return Vec::new();
        }
        std::slice::from_raw_parts(items, n as usize)
            .iter()
            // CStatus 0 = valid, 1 = new data.
            .filter(|i| i.FmtValue.CStatus <= 1)
            .map(|i| (i.szName.to_string().unwrap_or_default(), i.FmtValue.Anonymous.doubleValue))
            .collect()
    }
}

/// Total bytes received and sent on connected physical interfaces (no loopback, no filter-layer duplicates).
fn octets() -> Option<(u64, u64)> {
    let mut t: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    unsafe {
        if GetIfTable2(&mut t).is_err() || t.is_null() {
            return None;
        }
        let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
        let (mut d, mut u) = (0u64, 0u64);
        for r in rows {
            let flags = r.InterfaceAndOperStatusFlags._bitfield;
            let hardware = flags & 1 != 0;
            let filter = flags & 2 != 0;
            const LOOPBACK: u32 = 24;
            if hardware && !filter && r.Type != LOOPBACK && r.OperStatus.0 == 1 {
                d = d.wrapping_add(r.InOctets);
                u = u.wrapping_add(r.OutOctets);
            }
        }
        FreeMibTable(t as *const _);
        Some((d, u))
    }
}

/// CPU busy percent between two `[idle, kernel, user]` readings (kernel time includes idle time).
pub fn cpu_busy(prev: [u64; 3], cur: [u64; 3]) -> Option<f32> {
    let d = |i: usize| cur[i].saturating_sub(prev[i]);
    let total = d(1) + d(2);
    (total > 0).then(|| (100.0 * total.saturating_sub(d(0)) as f64 / total as f64) as f32)
}

/// Bytes per second between two counter readings; an adapter going away (counter drop) reads as 0.
pub fn rate(prev: u64, cur: u64, secs: f64) -> Option<f64> {
    (secs > 0.05).then(|| cur.saturating_sub(prev) as f64 / secs)
}

/// GPU busy percent from "GPU Engine" instances ("pid_42_luid_0x0_0x1A2B_phys_0_eng_3_engtype_3D"): per-process
/// shares of each engine add up; the busiest engine is the GPU's load (as Task Manager reports it).
pub fn gpu_busy(items: &[(String, f64)]) -> f32 {
    let mut engines: HashMap<&str, f64> = HashMap::new();
    for (name, v) in items {
        let engine = name.find("luid").map_or(name.as_str(), |i| &name[i..]);
        *engines.entry(engine).or_default() += v;
    }
    engines.values().fold(0.0f64, |a, &b| a.max(b)).clamp(0.0, 100.0) as f32
}

/// Hottest plausible thermal zone in °C ("Temperature" is reported in kelvin).
pub fn hottest(items: &[(String, f64)]) -> Option<f32> {
    items.iter().map(|(_, k)| (k - 273.15) as f32).filter(|c| (1.0..150.0).contains(c)).reduce(f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_from_system_times() {
        // 1000 ticks passed on all cores; 250 of them idle.
        assert_eq!(cpu_busy([0, 0, 0], [250, 600, 400]), Some(75.0));
        assert_eq!(cpu_busy([5, 5, 5], [5, 5, 5]), None);
        assert_eq!(cpu_busy([0, 0, 0], [100, 100, 0]), Some(0.0));
    }

    #[test]
    fn net_rate() {
        assert_eq!(rate(1000, 3000, 2.0), Some(1000.0));
        assert_eq!(rate(3000, 1000, 1.0), Some(0.0), "an adapter left");
        assert_eq!(rate(0, 1, 0.0), None);
    }

    #[test]
    fn gpu_engines_and_temps() {
        let i = |n: &str, v: f64| (n.to_string(), v);
        let items = [
            i("pid_1_luid_0x0_0xA_phys_0_eng_0_engtype_3D", 30.0),
            i("pid_2_luid_0x0_0xA_phys_0_eng_0_engtype_3D", 25.0),
            i("pid_2_luid_0x0_0xA_phys_0_eng_3_engtype_VideoDecode", 40.0),
            i("pid_9_luid_0x0_0xB_phys_0_eng_0_engtype_3D", 10.0),
        ];
        assert_eq!(gpu_busy(&items), 55.0);
        assert_eq!(gpu_busy(&[]), 0.0);
        assert_eq!(gpu_busy(&[i("pid_1_luid_x_eng_0", 70.0), i("pid_2_luid_x_eng_0", 60.0)]), 100.0);
        let t = hottest(&[i("\\_TZ.THM0", 300.15), i("\\_TZ.CPUZ", 341.15), i("bogus", 0.0)]).unwrap();
        assert!((t - 68.0).abs() < 0.01);
        assert_eq!(hottest(&[i("bogus", 0.0)]), None);
    }
}
