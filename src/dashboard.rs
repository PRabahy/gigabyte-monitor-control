//! The monitor's OSD Dashboard: an overlay that shows figures the host pushes to it.
//!
//! The monitor measures nothing itself. Turn the overlay on with the `dashboard` setting
//! (`E0 18`), then push a value for each stat about once a second. See `docs/PROTOCOL.md` §6.

use crate::ddc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stat {
    MouseDpi,
    CpuTemp,
    CpuClock,
    CpuFan,
    CpuUsage,
    GpuTemp,
    GpuClock,
    GpuFan,
    GpuUsage,
}

impl Stat {
    pub const ALL: [Stat; 9] = [
        Stat::CpuTemp,
        Stat::CpuClock,
        Stat::CpuFan,
        Stat::CpuUsage,
        Stat::GpuTemp,
        Stat::GpuClock,
        Stat::GpuFan,
        Stat::GpuUsage,
        Stat::MouseDpi,
    ];

    /// `E0` sub-command that carries the value.
    pub fn value_sub(self) -> u8 {
        match self {
            Stat::CpuTemp => 0x1A,
            Stat::CpuClock => 0x1B,
            Stat::CpuFan => 0x1C,
            Stat::CpuUsage => 0x1D,
            Stat::GpuTemp => 0x1E,
            Stat::GpuClock => 0x1F,
            Stat::GpuFan => 0x20,
            Stat::GpuUsage => 0x21,
            Stat::MouseDpi => 0x4A,
        }
    }

    /// `E0` sub-command that marks the value as unavailable.
    pub fn unavailable_sub(self) -> u8 {
        match self {
            Stat::MouseDpi => 0x55,
            Stat::CpuTemp => 0x56,
            Stat::CpuClock => 0x57,
            Stat::CpuFan => 0x58,
            Stat::CpuUsage => 0x59,
            Stat::GpuTemp => 0x5A,
            Stat::GpuClock => 0x5B,
            Stat::GpuFan => 0x5C,
            Stat::GpuUsage => 0x5D,
        }
    }

    /// `E0` setting (0/1) that shows or hides this item on the overlay.
    pub fn visibility_sub(self) -> u8 {
        match self {
            Stat::MouseDpi => 0x40,
            Stat::CpuTemp => 0x41,
            Stat::CpuClock => 0x42,
            Stat::CpuFan => 0x43,
            Stat::CpuUsage => 0x44,
            Stat::GpuTemp => 0x45,
            Stat::GpuClock => 0x46,
            Stat::GpuFan => 0x47,
            Stat::GpuUsage => 0x48,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Stat::MouseDpi => "Mouse DPI",
            Stat::CpuTemp => "CPU temperature",
            Stat::CpuClock => "CPU clock",
            Stat::CpuFan => "CPU fan",
            Stat::CpuUsage => "CPU usage",
            Stat::GpuTemp => "GPU temperature",
            Stat::GpuClock => "GPU clock",
            Stat::GpuFan => "GPU fan",
            Stat::GpuUsage => "GPU usage",
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            Stat::MouseDpi => "DPI",
            Stat::CpuTemp | Stat::GpuTemp => "°C",
            Stat::CpuClock | Stat::GpuClock => "MHz",
            Stat::CpuFan | Stat::GpuFan => "RPM",
            Stat::CpuUsage | Stat::GpuUsage => "%",
        }
    }
}

/// Largest magnitude the three base-100 digits can carry.
pub const MAX_VALUE: i32 = 99 * 10000 + 99 * 100 + 99;

/// Frame that pushes `value` for `stat`, or marks it unavailable when `value` is `None`.
/// Values beyond ±[`MAX_VALUE`] are clamped.
pub fn push_frame(stat: Stat, value: Option<i32>) -> Vec<u8> {
    match value {
        Some(v) => {
            let m = v.unsigned_abs().min(MAX_VALUE as u32);
            let digits = [(m / 10000) as u8, (m / 100 % 100) as u8, (m % 100) as u8, (v < 0) as u8];
            ddc::set_e0_bytes(stat.value_sub(), &digits)
        }
        None => ddc::set_e0_bytes(stat.unavailable_sub(), &[0, 0, 1, 1]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    #[test]
    fn encodes_values_in_base_100_digits() {
        // 4321 MHz = 0·10000 + 43·100 + 21
        assert_eq!(push_frame(Stat::CpuClock, Some(4321)), hex("6E 51 87 03 E0 1B 00 2B 15 00"));
        assert_eq!(push_frame(Stat::GpuUsage, Some(7)), hex("6E 51 87 03 E0 21 00 00 07 00"));
        assert_eq!(push_frame(Stat::GpuFan, Some(12345)), hex("6E 51 87 03 E0 20 01 17 2D 00"));
        assert_eq!(push_frame(Stat::CpuTemp, Some(-5)), hex("6E 51 87 03 E0 1A 00 00 05 01"));
        assert_eq!(push_frame(Stat::CpuFan, Some(5_000_000)), hex("6E 51 87 03 E0 1C 63 63 63 00"));
    }

    #[test]
    fn encodes_unavailable() {
        assert_eq!(push_frame(Stat::GpuTemp, None), hex("6E 51 87 03 E0 5A 00 00 01 01"));
        assert_eq!(push_frame(Stat::MouseDpi, None), hex("6E 51 87 03 E0 55 00 00 01 01"));
    }

    #[test]
    fn subs_are_distinct_and_never_forbidden() {
        let mut all = Vec::new();
        for s in Stat::ALL {
            all.extend([s.value_sub(), s.unavailable_sub(), s.visibility_sub()]);
        }
        let n = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), n);
        assert!(all.iter().all(|s| !crate::features::E0_NEVER_TOUCH.contains(s)));
    }
}
