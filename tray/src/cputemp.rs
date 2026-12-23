//! AMD Ryzen (Zen, family 17h–1Ah) CPU temperature through the PawnIO driver.
//!
//! We load the official `AMDFamily17` module (bundled in `assets/pawnio`) and call its
//! `ioctl_read_smn` to read the SMU temperature register, the same one Linux's `k10temp` reads.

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
    use crate::pawnio::{BusLock, Module};

    static MODULE: &[u8] = include_bytes!("../assets/pawnio/AMDFamily17.bin");

    pub struct CpuTemp {
        module: Module,
        /// Shared with other hardware tools so SMN index/data accesses don't interleave.
        pci: Option<BusLock>,
        offset: f32,
    }

    impl CpuTemp {
        /// Open PawnIO and load the AMD module. `Err` says why CPU temperature is unavailable.
        pub fn open() -> Result<Self, String> {
            let brand = cpu_brand();
            if !brand.starts_with("AMD") {
                return Err("only AMD Ryzen is supported so far".into());
            }
            let t = Self {
                module: Module::load(MODULE)?,
                pci: BusLock::new(r"Global\Access_PCI"),
                offset: tctl_offset(&brand),
            };
            // Prove it works now rather than at the first dashboard round.
            t.read().ok_or("the read failed")?;
            Ok(t)
        }

        fn read_smn(&self, addr: u32) -> Option<u32> {
            let read = || self.module.call(c"ioctl_read_smn", &[addr as u64]).map(|[v]| v as u32);
            match &self.pci {
                Some(lock) => lock.with(read).flatten(), // `None` if someone else holds the bus: skip this round
                None => read(),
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
