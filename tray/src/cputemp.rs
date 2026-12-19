//! AMD Ryzen (Zen, family 17h–1Ah) CPU temperature through the PawnIO driver.
//!
//! PawnIO (<https://github.com/namazso/PawnIO>) is a signed driver that runs small signed modules.
//! We load the official `AMDFamily17` module (bundled in `assets/pawnio`) and call its
//! `ioctl_read_smn` to read the SMU temperature register, the same one Linux's `k10temp` reads.
//!
//! PawnIO only lets SYSTEM and Administrators open it, so this works only when the app runs
//! elevated. Otherwise [`CpuTemp::open`] explains why it is unavailable.

/// SMN address of THM_TCON_CUR_TMP.
pub const ZEN_REPORTED_TEMP_CTRL: u32 = 0x0005_9800;

/// Decode THM_TCON_CUR_TMP into Tctl in °C.
///
/// Bits 31:21 hold the temperature in 1/8 °C. When the "range select" bit 19 is set, or both
/// "TJ select" bits 17:16 are set, the reading is offset by +49 °C.
pub fn decode_tctl(reg: u32) -> f32 {
    let mut t = (reg >> 21) as f32 * 0.125;
    if reg & (1 << 19) != 0 || reg & (0b11 << 16) == (0b11 << 16) {
        t -= 49.0;
    }
    t
}

/// Some early Ryzen models report Tctl = Tdie + offset (to drive fan curves harder).
/// Returns the offset in °C to subtract, by CPU brand string.
pub fn tctl_offset(brand: &str) -> f32 {
    const OFFSETS: &[(&str, f32)] = &[
        ("AMD Ryzen 5 1600X", 20.0),
        ("AMD Ryzen 7 1700X", 20.0),
        ("AMD Ryzen 7 1800X", 20.0),
        ("AMD Ryzen 7 2700X", 10.0),
        ("AMD Ryzen Threadripper 19", 27.0),
        ("AMD Ryzen Threadripper 29", 27.0),
    ];
    OFFSETS.iter().find(|(p, _)| brand.trim().starts_with(p)).map_or(0.0, |(_, o)| *o)
}

/// The CPU brand string from CPUID leaves 0x8000_0002..4.
#[cfg(target_arch = "x86_64")]
pub fn cpu_brand() -> String {
    use std::arch::x86_64::__cpuid;
    let mut bytes = Vec::with_capacity(48);
    for leaf in 0x8000_0002u32..=0x8000_0004 {
        let r = __cpuid(leaf);
        for reg in [r.eax, r.ebx, r.ecx, r.edx] {
            bytes.extend_from_slice(&reg.to_le_bytes());
        }
    }
    String::from_utf8_lossy(&bytes).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string()
}

#[cfg(not(target_arch = "x86_64"))]
pub fn cpu_brand() -> String {
    String::new()
}

#[cfg(windows)]
pub use imp::CpuTemp;

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

    static MODULE: &[u8] = include_bytes!("../assets/pawnio/AMDFamily17.bin");
    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

    type Open = unsafe extern "system" fn(*mut HANDLE) -> i32;
    type Load = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
    type Execute =
        unsafe extern "system" fn(HANDLE, *const u8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
    type Close = unsafe extern "system" fn(HANDLE) -> i32;

    pub struct CpuTemp {
        handle: HANDLE,
        execute: Execute,
        close: Close,
        /// Shared with other hardware tools so SMN index/data accesses don't interleave.
        pci_mutex: HANDLE,
        offset: f32,
    }

    // Only used from the monitor worker thread.
    unsafe impl Send for CpuTemp {}

    impl Drop for CpuTemp {
        fn drop(&mut self) {
            unsafe {
                (self.close)(self.handle);
                if !self.pci_mutex.is_null() {
                    CloseHandle(self.pci_mutex);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// PawnIO's install folder, from its uninstall key as its documentation says. No fallback to
    /// environment variables: the app may run elevated, and a user can change those.
    fn install_dir() -> Option<String> {
        let mut buf = [0u16; 520];
        let mut size = (buf.len() * 2) as u32;
        let ok = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO").as_ptr(),
                wide("InstallLocation").as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        } == 0;
        if !ok {
            return None;
        }
        let n = (size as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    impl CpuTemp {
        /// Open PawnIO and load the AMD module. `Err` says why CPU temperature is unavailable.
        pub fn open() -> Result<Self, String> {
            let brand = cpu_brand();
            if !brand.starts_with("AMD") {
                return Err("CPU temperature: only AMD Ryzen is supported so far".into());
            }
            let dir = install_dir().ok_or("CPU temperature: PawnIO is not installed")?;
            let path = format!(r"{}\PawnIOLib.dll", dir.trim_end_matches('\\'));
            unsafe {
                let lib = LoadLibraryW(wide(&path).as_ptr());
                if lib.is_null() {
                    return Err("CPU temperature: PawnIO is not installed".into());
                }
                macro_rules! sym {
                    ($name:literal, $t:ty) => {
                        GetProcAddress(lib, concat!($name, "\0").as_ptr())
                            .map(|f| std::mem::transmute::<_, $t>(f))
                            .ok_or(concat!("CPU temperature: PawnIOLib has no ", $name))?
                    };
                }
                let open = sym!("pawnio_open", Open);
                let load = sym!("pawnio_load", Load);
                let execute = sym!("pawnio_execute", Execute);
                let close = sym!("pawnio_close", Close);

                let mut handle: HANDLE = std::ptr::null_mut();
                let hr = open(&mut handle);
                if hr == E_ACCESSDENIED {
                    return Err("CPU temperature: needs the app to run as administrator".into());
                }
                if hr < 0 {
                    return Err(format!("CPU temperature: PawnIO open failed ({hr:#010x})"));
                }
                let hr = load(handle, MODULE.as_ptr(), MODULE.len());
                if hr < 0 {
                    close(handle);
                    return Err(format!("CPU temperature: this CPU is not supported ({hr:#010x})"));
                }
                let pci_mutex = CreateMutexW(std::ptr::null(), 0, wide(r"Global\Access_PCI").as_ptr());
                let t = Self { handle, execute, close, pci_mutex, offset: tctl_offset(&brand) };
                // Prove it works now rather than at the first dashboard round.
                t.read().ok_or("CPU temperature: the read failed")?;
                Ok(t)
            }
        }

        fn read_smn(&self, addr: u32) -> Option<u32> {
            let input = [addr as u64];
            let mut out = [0u64; 1];
            let mut n = 0usize;
            unsafe {
                let locked = if self.pci_mutex.is_null() {
                    false
                } else {
                    let w = WaitForSingleObject(self.pci_mutex, 100);
                    if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
                        return None; // someone else holds the PCI bus; skip this round
                    }
                    true
                };
                let hr = (self.execute)(
                    self.handle,
                    c"ioctl_read_smn".as_ptr().cast(),
                    input.as_ptr(),
                    1,
                    out.as_mut_ptr(),
                    1,
                    &mut n,
                );
                if locked {
                    ReleaseMutex(self.pci_mutex);
                }
                (hr >= 0 && n == 1).then_some(out[0] as u32)
            }
        }

        /// CPU temperature (Tdie) in °C.
        pub fn read(&self) -> Option<f32> {
            self.read_smn(ZEN_REPORTED_TEMP_CTRL).map(|r| decode_tctl(r) - self.offset)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_temperature_register() {
        // 45.5 °C = 364 eighths, no range offset
        assert_eq!(decode_tctl(364 << 21), 45.5);
        // same raw value with the +49 °C range bit set
        assert_eq!(decode_tctl((364 << 21) | (1 << 19)), -3.5);
        assert_eq!(decode_tctl(((49 + 60) * 8) << 21 | (0b11 << 16)), 60.0);
        // other low bits don't matter
        assert_eq!(decode_tctl((400 << 21) | 0x7FF), 50.0);
    }

    #[test]
    fn applies_known_tctl_offsets() {
        assert_eq!(tctl_offset("AMD Ryzen 7 2700X Eight-Core Processor"), 10.0);
        assert_eq!(tctl_offset("AMD Ryzen 5 2600 Six-Core Processor"), 0.0);
        assert_eq!(tctl_offset("AMD Ryzen Threadripper 1950X 16-Core Processor"), 27.0);
        assert_eq!(tctl_offset("AMD Ryzen 9 7950X 16-Core Processor"), 0.0);
    }
}
