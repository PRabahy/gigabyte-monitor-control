//! Named monitor settings, with the codes, value names and safety classes found so far.
//!
//! Value ranges are not hard-coded: the monitor reports a maximum with every read, and callers
//! should check against that. Names and notes reflect an M27Q (firmware F08, Novatek build);
//! other models differ. See `docs/PROTOCOL.md` §5 and §9.

/// How a setting is addressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// Standard MCCS VCP code.
    Vcp(u8),
    /// Gigabyte manufacturer code `E0 <sub>`.
    E0(u8),
}

/// What can go wrong when writing the setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Safety {
    /// Reversible and harmless.
    Safe,
    /// Visible disruption (e.g. the screen goes blank), but the USB control channel stays.
    Disruptive,
    /// Moves the monitor's USB hub, including this control channel, to another computer.
    /// Cannot be undone from this host.
    ControlLoss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadWrite,
    ReadOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct Feature {
    pub name: &'static str,
    pub code: Code,
    pub description: &'static str,
    /// Named values; any number up to the monitor-reported maximum is also accepted.
    pub values: &'static [(u16, &'static str)],
    pub access: Access,
    pub safety: Safety,
}

const OFF_ON: &[(u16, &str)] = &[(0, "off"), (1, "on")];
const INPUTS: &[(u16, &str)] = &[(0, "hdmi1"), (1, "hdmi2"), (2, "dp")];

macro_rules! f {
    ($name:expr, $code:expr, $desc:expr) => {
        f!($name, $code, $desc, &[], Access::ReadWrite, Safety::Safe)
    };
    ($name:expr, $code:expr, $desc:expr, $values:expr) => {
        f!($name, $code, $desc, $values, Access::ReadWrite, Safety::Safe)
    };
    ($name:expr, $code:expr, $desc:expr, $values:expr, $access:expr, $safety:expr) => {
        Feature { name: $name, code: $code, description: $desc, values: $values, access: $access, safety: $safety }
    };
}

use Code::{E0, Vcp};

pub static FEATURES: &[Feature] = &[
    f!("brightness", Vcp(0x10), "Brightness"),
    f!("contrast", Vcp(0x12), "Contrast"),
    f!("volume", Vcp(0x62), "Speaker / headphone volume"),
    f!("black-eq", E0(0x02), "Black Equalizer"),
    f!("color-temp", E0(0x03), "Color temperature preset", &[(0, "cool"), (1, "normal"), (2, "warm"), (3, "user")]),
    f!("red", E0(0x04), "User color: red"),
    f!("green", E0(0x05), "User color: green"),
    f!("blue", E0(0x06), "User color: blue"),
    f!("gamma", E0(0x07), "Gamma preset", &[(0, "off"), (1, "gamma1"), (2, "gamma2"), (3, "gamma3"), (4, "gamma4"), (5, "gamma5")]),
    f!("vibrance", E0(0x08), "Color vibrance"),
    f!("overdrive", E0(0x09), "Overdrive level (M27Q: 0-2)"),
    f!("aim-stabilizer", E0(0x0A), "Aim Stabilizer (backlight strobing); turns FreeSync off", OFF_ON),
    f!("low-blue-light", E0(0x0B), "Low Blue Light"),
    f!("freesync", E0(0x0C), "FreeSync / Adaptive-Sync", OFF_ON),
    f!("super-resolution", E0(0x0D), "Super Resolution"),
    f!("pip-mode", E0(0x0E), "Picture-in-picture / picture-by-picture", &[(0, "off"), (1, "pip"), (2, "pbp")]),
    f!("pip-source", E0(0x0F), "PIP/PBP source", INPUTS),
    f!("audio-switch", E0(0x13), "PIP/PBP audio source swap", OFF_ON),
    f!("pip-size", E0(0x14), "PIP window size", &[(0, "large"), (1, "medium"), (2, "small")]),
    f!("pip-location", E0(0x15), "PIP window position", &[(0, "top-left"), (1, "top-right"), (2, "bottom-left"), (3, "bottom-right")]),
    f!("dashboard", E0(0x18), "Dashboard overlay", OFF_ON),
    f!("dashboard-location", E0(0x19), "Dashboard position", &[(0, "up"), (1, "down")]),
    f!("refresh-overlay", E0(0x22), "Refresh-rate overlay", OFF_ON),
    f!("timer", E0(0x23), "Game timer mode", &[(0, "off"), (1, "up"), (2, "down")]),
    f!("counter", E0(0x28), "Counter overlay", OFF_ON),
    f!("picture-mode", E0(0x2C), "Picture mode (5 = sRGB inferred; M27Q reports max 10)",
        &[(0, "standard"), (1, "fps"), (2, "rts-rpg"), (3, "movie"), (4, "reader"), (5, "srgb")]),
    f!("input", E0(0x2D), "Video input (the screen blanks while switching)", INPUTS, Access::ReadWrite, Safety::Disruptive),
    f!("audio-input", E0(0x2E), "Audio input", &[(0, "hdmi-dp"), (1, "usb"), (2, "auto")]),
    f!("osd-transparency", E0(0x2F), "OSD transparency step"),
    f!("crosshair", E0(0x37), "Crosshair style (0 = off)"),
    f!("firmware", E0(0x38), "Firmware version (8 = F08)", &[], Access::ReadOnly, Safety::Safe),
    f!("hdr", E0(0x53), "HDR active", OFF_ON, Access::ReadOnly, Safety::Safe),
    f!("kvm", E0(0x69), "KVM: active USB upstream. Switching hands the USB hub (and this control \
        channel) to the other computer", &[(0, "usb-b"), (1, "usb-c")], Access::ReadWrite, Safety::ControlLoss),
    f!("kvm-enabled", E0(0x6A), "KVM enabled", OFF_ON, Access::ReadOnly, Safety::Safe),
    f!("kvm-usb-b-input", E0(0x6B), "Video input paired with the USB-B upstream", INPUTS),
    f!("kvm-usb-c-input", E0(0x6C), "Video input paired with the USB-C upstream", INPUTS),
];

/// Settings the monitor's own menu greys out while it is in HDR mode (`hdr` = 1, which happens
/// when the PC sends HDR). The monitor still accepts writes to them and reads the new value back;
/// whether that changes the picture during HDR is unchecked, so tools should treat them as locked.
///
/// Contrast, black equalizer, low blue light, color vibrance and gamma were seen greyed out on an
/// M27Q (F08); Aim Stabilizer and the PIP/PBP settings are the ones OSD Sidekick disables in HDR.
pub const HDR_LOCKED: &[&str] = &[
    "contrast",
    "black-eq",
    "low-blue-light",
    "vibrance",
    "gamma",
    "aim-stabilizer",
    "pip-mode",
    "pip-source",
    "pip-size",
    "pip-location",
    "audio-switch",
];

/// Whether the monitor locks this setting while it is in HDR mode. See [`HDR_LOCKED`].
pub fn locked_by_hdr(name: &str) -> bool {
    HDR_LOCKED.contains(&name)
}

/// Sub-commands that are never read or written by this crate: firmware-update entry (`54`),
/// crosshair bitmap upload (`36`), unexplained handshakes (`49`, `52`, `64`), multi-byte or
/// action commands (`26`, `2A`, `4C`, `5F`–`63`).
pub const E0_NEVER_TOUCH: &[u8] = &[0x26, 0x2A, 0x36, 0x49, 0x4C, 0x52, 0x54, 0x5F, 0x60, 0x61, 0x62, 0x63, 0x64];

pub fn find(name: &str) -> Option<&'static Feature> {
    FEATURES.iter().find(|f| f.name.eq_ignore_ascii_case(name))
}

impl Feature {
    /// Parse a user-supplied value: a value name, a decimal number or a `0x` hex number.
    pub fn parse_value(&self, s: &str) -> Option<u16> {
        if let Some(&(v, _)) = self.values.iter().find(|(_, n)| n.eq_ignore_ascii_case(s)) {
            return Some(v);
        }
        match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(h) => u16::from_str_radix(h, 16).ok(),
            None => s.parse().ok(),
        }
    }

    /// Name of a value, if it has one.
    pub fn value_name(&self, v: u16) -> Option<&'static str> {
        self.values.iter().find(|(n, _)| *n == v).map(|(_, name)| *name)
    }

    pub fn code_label(&self) -> String {
        match self.code {
            Code::Vcp(c) => format!("VCP {c:02X}"),
            Code::E0(s) => format!("E0 {s:02X}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_codes_are_not_forbidden() {
        for (i, a) in FEATURES.iter().enumerate() {
            for b in &FEATURES[i + 1..] {
                assert_ne!(a.name, b.name);
                assert_ne!(a.code, b.code, "{} and {}", a.name, b.name);
            }
            if let Code::E0(s) = a.code {
                assert!(!E0_NEVER_TOUCH.contains(&s), "{} uses a forbidden sub", a.name);
            }
        }
    }

    #[test]
    fn hdr_locked_settings_exist() {
        for name in HDR_LOCKED {
            let f = find(name).unwrap_or_else(|| panic!("{name} is not a feature"));
            assert_eq!(f.access, Access::ReadWrite, "{name}");
        }
        assert!(locked_by_hdr("contrast"));
        assert!(!locked_by_hdr("brightness"));
    }

    #[test]
    fn parses_values() {
        let input = find("input").unwrap();
        assert_eq!(input.parse_value("DP"), Some(2));
        assert_eq!(input.parse_value("1"), Some(1));
        assert_eq!(input.parse_value("0x02"), Some(2));
        assert_eq!(input.parse_value("vga"), None);
        assert_eq!(find("KVM").unwrap().safety, Safety::ControlLoss);
    }
}
