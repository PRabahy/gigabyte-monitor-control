//! PC stats for the monitor's Dashboard.
//!
//! * CPU usage and clock: Windows performance counters (the figures Task Manager shows).
//! * GPU temperature, clock, fan and usage: the Windows graphics kernel, which is also where Task
//!   Manager gets them. (NVIDIA's own library, NVML, takes some 20 MB of memory.)
//! * CPU temperature: AMD Ryzen through the PawnIO driver, when installed and the app runs as
//!   administrator (see `cputemp`).
//! * CPU fan: some Gigabyte motherboards, through PawnIO as well (see `cpufan`).

use gigabyte_monitor_control::dashboard::Stat;

/// The stats this machine can provide, decided once at startup.
pub struct Sensors {
    #[cfg(windows)]
    pdh: Option<imp::Pdh>,
    #[cfg(windows)]
    gpu: Option<imp::Gpu>,
    #[cfg(windows)]
    cpu_temp: Option<crate::cputemp::CpuTemp>,
    #[cfg(windows)]
    cpu_fan: Option<crate::cpufan::CpuFan>,
    /// Why CPU temperature or fan speed is unavailable, for the UI.
    pub note: Option<String>,
}

impl Sensors {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            let cpu_temp = crate::cputemp::CpuTemp::open();
            let cpu_fan = crate::cpufan::CpuFan::open();
            let note = note(cpu_temp.as_ref().err(), cpu_fan.as_ref().err());
            Self { pdh: imp::Pdh::new(), gpu: imp::Gpu::new(), cpu_temp: cpu_temp.ok(), cpu_fan: cpu_fan.ok(), note }
        }
        #[cfg(not(windows))]
        {
            Self { note: note(Some(&"Windows only so far".into()), None) }
        }
    }

    /// Stats this machine can report.
    pub fn available(&self) -> Vec<Stat> {
        let mut v = Vec::new();
        #[cfg(windows)]
        {
            if self.pdh.is_some() {
                v.extend([Stat::CpuClock, Stat::CpuUsage]);
            }
            if self.cpu_temp.is_some() {
                v.push(Stat::CpuTemp);
            }
            if self.cpu_fan.is_some() {
                v.push(Stat::CpuFan);
            }
            if self.gpu.is_some() {
                v.extend([Stat::GpuTemp, Stat::GpuClock, Stat::GpuFan, Stat::GpuUsage]);
            }
        }
        v
    }

    /// Current readings for [`Sensors::available`]; `None` for a reading that failed this time.
    pub fn sample(&mut self) -> Vec<(Stat, Option<i32>)> {
        let mut out = Vec::new();
        #[cfg(windows)]
        {
            if let Some(p) = self.pdh.as_mut() {
                let (usage, clock) = p.sample();
                out.push((Stat::CpuClock, clock));
                out.push((Stat::CpuUsage, usage));
            }
            if let Some(t) = self.cpu_temp.as_ref() {
                out.push((Stat::CpuTemp, t.read().map(|c| c.round() as i32)));
            }
            if let Some(f) = self.cpu_fan.as_ref() {
                out.push((Stat::CpuFan, f.read()));
            }
            if let Some(g) = self.gpu.as_mut() {
                let r = g.sample();
                out.push((Stat::GpuTemp, r.temperature));
                out.push((Stat::GpuClock, r.clock));
                out.push((Stat::GpuFan, r.fan_rpm));
                out.push((Stat::GpuUsage, r.usage));
            }
        }
        out
    }
}

/// One text for what is missing and why.
fn note(temperature: Option<&String>, fan: Option<&String>) -> Option<String> {
    match (temperature, fan) {
        (Some(t), Some(f)) if t == f => Some(format!("CPU temperature and fan: {t}")),
        (Some(t), Some(f)) => Some(format!("CPU temperature: {t}\nCPU fan: {f}")),
        (Some(t), None) => Some(format!("CPU temperature: {t}")),
        (None, Some(f)) => Some(format!("CPU fan: {f}")),
        (None, None) => None,
    }
}

#[cfg(windows)]
mod imp {
    use std::time::Instant;
    use windows_sys::Wdk::Graphics::Direct3D::*;
    use windows_sys::Win32::Foundation::LUID;
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
        PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// CPU usage and effective clock from performance counters.
    pub struct Pdh {
        query: PDH_HQUERY,
        utility: PDH_HCOUNTER,
        frequency: PDH_HCOUNTER,
        performance: PDH_HCOUNTER,
    }

    // Only used from the monitor worker thread.
    unsafe impl Send for Pdh {}

    impl Drop for Pdh {
        fn drop(&mut self) {
            unsafe { PdhCloseQuery(self.query) }; // and its counters
        }
    }

    impl Pdh {
        pub fn new() -> Option<Self> {
            unsafe {
                let mut query = std::ptr::null_mut();
                if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                    return None;
                }
                let add = |path: &str| {
                    let mut c = std::ptr::null_mut();
                    (PdhAddEnglishCounterW(query, wide(path).as_ptr(), 0, &mut c) == 0).then_some(c)
                };
                let p = Self {
                    // "% Processor Utility" is what Task Manager shows as CPU usage.
                    utility: add(r"\Processor Information(_Total)\% Processor Utility")?,
                    frequency: add(r"\Processor Information(_Total)\Processor Frequency")?,
                    performance: add(r"\Processor Information(_Total)\% Processor Performance")?,
                    query,
                };
                // Rate counters need two samples; take the first now.
                PdhCollectQueryData(query);
                Some(p)
            }
        }

        fn value(c: PDH_HCOUNTER) -> Option<f64> {
            unsafe {
                let mut v = PDH_FMT_COUNTERVALUE::default();
                (PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut v) == 0
                    && v.CStatus == 0)
                    .then_some(v.Anonymous.doubleValue)
            }
        }

        /// (usage %, clock MHz)
        pub fn sample(&mut self) -> (Option<i32>, Option<i32>) {
            unsafe { PdhCollectQueryData(self.query) };
            let usage = Self::value(self.utility).map(|u| u.clamp(0.0, 100.0).round() as i32);
            // Effective clock = base frequency × performance %, as Task Manager computes "Speed".
            let clock = match (Self::value(self.frequency), Self::value(self.performance)) {
                (Some(f), Some(p)) => Some((f * p / 100.0).round() as i32),
                _ => None,
            };
            (usage, clock)
        }
    }

    #[derive(Default)]
    pub struct GpuReadings {
        /// °C
        pub temperature: Option<i32>,
        /// MHz
        pub clock: Option<i32>,
        pub fan_rpm: Option<i32>,
        /// %
        pub usage: Option<i32>,
    }

    /// The graphics card with the most memory of its own, among those that report a temperature.
    pub struct Gpu {
        adapter: Adapter,
        /// When each engine's running time was last read, and what it was (in 100 ns).
        busy: Option<(Instant, Vec<i64>)>,
    }

    struct Adapter {
        handle: u32,
        luid: LUID,
    }

    impl Drop for Adapter {
        fn drop(&mut self) {
            unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.handle }) };
        }
    }

    impl Adapter {
        fn all() -> Vec<Self> {
            let mut infos = [D3DKMT_ADAPTERINFO::default(); 32];
            let mut e = D3DKMT_ENUMADAPTERS2 { NumAdapters: infos.len() as u32, pAdapters: infos.as_mut_ptr() };
            if unsafe { D3DKMTEnumAdapters2(&mut e) } != 0 {
                return Vec::new();
            }
            let found = infos.iter().take(e.NumAdapters as usize);
            found.map(|a| Self { handle: a.hAdapter, luid: a.AdapterLuid }).collect()
        }

        /// # Safety
        /// `T` must be the plain structure that belongs to `kind`.
        unsafe fn query<T>(&self, kind: KMTQUERYADAPTERINFOTYPE) -> Option<T> {
            unsafe {
                let mut out: T = std::mem::zeroed();
                let mut q = D3DKMT_QUERYADAPTERINFO {
                    hAdapter: self.handle,
                    Type: kind,
                    pPrivateDriverData: (&raw mut out).cast(),
                    PrivateDriverDataSize: size_of::<T>() as u32,
                };
                (D3DKMTQueryAdapterInfo(&mut q) == 0).then_some(out)
            }
        }

        /// Temperature (in tenths of a degree) and fan. 0 degrees: the driver doesn't say.
        fn state(&self) -> Option<D3DKMT_ADAPTER_PERFDATA> {
            unsafe { self.query::<D3DKMT_ADAPTER_PERFDATA>(KMTQAITYPE_ADAPTERPERFDATA) }.filter(|s| s.Temperature > 0)
        }

        /// Clock of the first engine, the 3D one, in Hz.
        fn clock(&self) -> Option<u64> {
            unsafe { self.query::<D3DKMT_NODE_PERFDATA>(KMTQAITYPE_NODEPERFDATA) }.map(|n| n.Frequency)
        }

        fn own_memory(&self) -> u64 {
            unsafe { self.query::<D3DKMT_SEGMENTSIZEINFO>(KMTQAITYPE_GETSEGMENTSIZE) }
                .map_or(0, |s| s.DedicatedVideoMemorySize)
        }

        /// How long each engine (3D, copy, video, ...) has been busy so far, in 100 ns.
        fn busy(&self) -> Option<Vec<i64>> {
            let query = |kind, node| unsafe {
                let mut q = D3DKMT_QUERYSTATISTICS { Type: kind, AdapterLuid: self.luid, ..Default::default() };
                q.Anonymous.QueryNode.NodeId = node;
                (D3DKMTQueryStatistics(&q) == 0).then_some(q.QueryResult)
            };
            let engines = unsafe { query(D3DKMT_QUERYSTATISTICS_ADAPTER, 0)?.AdapterInformation.NodeCount };
            (0..engines)
                .map(|n| Some(unsafe { query(D3DKMT_QUERYSTATISTICS_NODE, n)?.NodeInformation.GlobalInformation.RunningTime }))
                .collect()
        }
    }

    impl Gpu {
        pub fn new() -> Option<Self> {
            let adapter = Adapter::all().into_iter().filter(|a| a.state().is_some()).max_by_key(Adapter::own_memory)?;
            let busy = adapter.busy().map(|b| (Instant::now(), b));
            Some(Self { adapter, busy })
        }

        pub fn sample(&mut self) -> GpuReadings {
            let Some(state) = self.adapter.state() else {
                // The driver was updated or restarted: find the card again for the next reading.
                if let Some(g) = Self::new() {
                    *self = g;
                }
                return GpuReadings::default();
            };
            let now = self.adapter.busy().map(|b| (Instant::now(), b));
            let usage = match (&self.busy, &now) {
                (Some((t0, before)), Some((t1, after))) => usage(before, after, t1.duration_since(*t0).as_nanos() / 100),
                _ => None,
            };
            self.busy = now;
            GpuReadings {
                temperature: Some((state.Temperature as i32 + 5) / 10),
                clock: self.adapter.clock().map(|hz| (hz / 1_000_000) as i32),
                fan_rpm: Some(state.FanRPM as i32),
                usage,
            }
        }
    }

    /// Usage in %, as Task Manager shows it: that of the busiest engine.
    fn usage(before: &[i64], after: &[i64], elapsed: u128) -> Option<i32> {
        if elapsed == 0 || before.len() != after.len() {
            return None;
        }
        let most = before.iter().zip(after).map(|(b, a)| a - b).max()?;
        Some((most as f64 / elapsed as f64 * 100.0).round().clamp(0.0, 100.0) as i32)
    }

    #[cfg(test)]
    mod tests {
        use super::usage;

        #[test]
        fn usage_is_that_of_the_busiest_engine() {
            assert_eq!(usage(&[100, 50, 0], &[350, 60, 0], 1000), Some(25));
            assert_eq!(usage(&[0], &[1100], 1000), Some(100)); // timing jitter
            assert_eq!(usage(&[500], &[0], 1000), Some(0)); // counters restarted
            assert_eq!(usage(&[1, 2], &[1], 1000), None);
            assert_eq!(usage(&[1], &[2], 0), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::note;

    #[test]
    fn says_what_is_missing_once_per_reason() {
        let (a, b) = ("PawnIO is not installed".to_string(), "not supported".to_string());
        assert_eq!(note(None, None), None);
        assert_eq!(note(Some(&a), Some(&a)).unwrap(), "CPU temperature and fan: PawnIO is not installed");
        assert_eq!(note(Some(&a), Some(&b)).unwrap(), "CPU temperature: PawnIO is not installed\nCPU fan: not supported");
        assert_eq!(note(None, Some(&b)).unwrap(), "CPU fan: not supported");
    }
}
