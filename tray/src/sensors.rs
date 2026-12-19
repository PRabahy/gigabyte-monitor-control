//! PC stats for the monitor's Dashboard.
//!
//! * CPU usage and clock: Windows performance counters (the figures Task Manager shows).
//! * GPU temperature, clock, fan and usage: NVIDIA's NVML (`nvml.dll`, installed with the
//!   driver), loaded at runtime so the app still starts without an NVIDIA card.
//! * CPU temperature: AMD Ryzen through the PawnIO driver, when installed and the app runs as
//!   administrator (see `cputemp`).
//! * CPU fan: not read yet (it sits on the motherboard's Super I/O chip).

use gigabyte_monitor_control::dashboard::Stat;

/// The stats this machine can provide, decided once at startup.
pub struct Sensors {
    #[cfg(windows)]
    pdh: Option<imp::Pdh>,
    #[cfg(windows)]
    nvml: Option<imp::Nvml>,
    #[cfg(windows)]
    cpu_temp: Option<crate::cputemp::CpuTemp>,
    /// Why CPU temperature is unavailable, for the UI.
    pub cpu_temp_note: Option<String>,
}

impl Sensors {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            let (cpu_temp, cpu_temp_note) = match crate::cputemp::CpuTemp::open() {
                Ok(t) => (Some(t), None),
                Err(why) => (None, Some(why)),
            };
            Self { pdh: imp::Pdh::new(), nvml: imp::Nvml::new(), cpu_temp, cpu_temp_note }
        }
        #[cfg(not(windows))]
        {
            Self { cpu_temp_note: Some("CPU temperature: Windows only so far".into()) }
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
            if self.nvml.is_some() {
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
            if let Some(n) = self.nvml.as_ref() {
                out.push((Stat::GpuTemp, n.temperature()));
                out.push((Stat::GpuClock, n.clock()));
                out.push((Stat::GpuFan, n.fan_rpm()));
                out.push((Stat::GpuUsage, n.usage()));
            }
        }
        out
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
        PdhCollectQueryData, PdhGetFormattedCounterValue, PdhOpenQueryW,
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

    type Device = *mut c_void;
    const NVML_SUCCESS: i32 = 0;

    #[repr(C)]
    struct FanSpeedInfo {
        version: u32,
        fan: u32,
        speed: u32,
    }

    #[repr(C)]
    struct Utilization {
        gpu: u32,
        memory: u32,
    }

    /// The first NVIDIA GPU, through NVML.
    pub struct Nvml {
        device: Device,
        get_temperature: unsafe extern "system" fn(Device, u32, *mut u32) -> i32,
        get_clock: unsafe extern "system" fn(Device, u32, *mut u32) -> i32,
        get_utilization: unsafe extern "system" fn(Device, *mut Utilization) -> i32,
        get_fan_rpm: Option<unsafe extern "system" fn(Device, *mut FanSpeedInfo) -> i32>,
    }

    unsafe impl Send for Nvml {}

    impl Nvml {
        pub fn new() -> Option<Self> {
            unsafe {
                // Only from System32, where the NVIDIA driver installs it: never from PATH, since
                // the app may run as administrator.
                let lib = LoadLibraryExW(
                    wide("nvml.dll").as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if lib.is_null() {
                    return None;
                }
                macro_rules! sym {
                    ($name:literal) => {
                        GetProcAddress(lib, concat!($name, "\0").as_ptr()).map(|f| std::mem::transmute(f))
                    };
                }
                let init: unsafe extern "system" fn() -> i32 = sym!("nvmlInit_v2")?;
                let by_index: unsafe extern "system" fn(u32, *mut Device) -> i32 =
                    sym!("nvmlDeviceGetHandleByIndex_v2")?;
                if init() != NVML_SUCCESS {
                    return None;
                }
                let mut device = std::ptr::null_mut();
                if by_index(0, &mut device) != NVML_SUCCESS {
                    return None;
                }
                Some(Self {
                    device,
                    get_temperature: sym!("nvmlDeviceGetTemperature")?,
                    get_clock: sym!("nvmlDeviceGetClockInfo")?,
                    get_utilization: sym!("nvmlDeviceGetUtilizationRates")?,
                    get_fan_rpm: sym!("nvmlDeviceGetFanSpeedRPM"),
                })
            }
        }

        fn read(&self, f: unsafe extern "system" fn(Device, u32, *mut u32) -> i32, arg: u32) -> Option<i32> {
            let mut v = 0u32;
            (unsafe { f(self.device, arg, &mut v) } == NVML_SUCCESS).then_some(v as i32)
        }

        /// °C (NVML_TEMPERATURE_GPU).
        pub fn temperature(&self) -> Option<i32> {
            self.read(self.get_temperature, 0)
        }

        /// Graphics clock, MHz (NVML_CLOCK_GRAPHICS).
        pub fn clock(&self) -> Option<i32> {
            self.read(self.get_clock, 0)
        }

        pub fn usage(&self) -> Option<i32> {
            let mut u = Utilization { gpu: 0, memory: 0 };
            (unsafe { (self.get_utilization)(self.device, &mut u) } == NVML_SUCCESS).then_some(u.gpu as i32)
        }

        /// First fan's speed in RPM (needs a recent driver).
        pub fn fan_rpm(&self) -> Option<i32> {
            let f = self.get_fan_rpm?;
            let mut info = FanSpeedInfo {
                // NVML_STRUCT_VERSION(FanSpeedInfo, 1)
                version: size_of::<FanSpeedInfo>() as u32 | (1 << 24),
                fan: 0,
                speed: 0,
            };
            (unsafe { f(self.device, &mut info) } == NVML_SUCCESS).then_some(info.speed as i32)
        }
    }
}
