//! Windows' own display settings for the monitor: HDR and refresh rate.
//!
//! These are the same switches as Settings → System → Display: "Use HDR" and "Choose a refresh
//! rate". They change what the PC sends, not the monitor's settings. When Windows sends HDR, the
//! monitor enters its HDR mode, which locks several picture settings.

/// Windows' HDR state for one display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdrState {
    /// The display and GPU can do HDR.
    pub supported: bool,
    /// Windows is sending HDR.
    pub on: bool,
}

/// The display's refresh rate and the ones Windows offers at its current resolution, in whole Hz.
///
/// Actual rates are often fractional (this M27Q's "144 Hz" is 143.856 Hz, "120 Hz" 119.879 Hz)
/// and Windows lists some twice (119 and 120), so rates are rounded and near-duplicates merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refresh {
    pub current: u32,
    /// Ascending.
    pub available: Vec<u32>,
}

/// Which of Windows' displays is the monitor, given each one's name and whether it is a Gigabyte.
///
/// With a model name (`M27Q`, or `M27Q_1` for some builds), only a display of that name will do;
/// without one, the only Gigabyte display. Never anything else: if the monitor is showing another
/// computer, this PC's remaining display must be left alone. `None` also when two would match.
fn pick(displays: &[(&str, bool)], model: Option<&str>) -> Option<usize> {
    let only = |test: &dyn Fn(&str) -> bool| {
        let mut it = displays.iter().enumerate().filter(|(_, (n, gigabyte))| *gigabyte && test(n)).map(|(i, _)| i);
        it.next().filter(|_| it.next().is_none())
    };
    let Some(model) = model.map(|m| m.trim().to_ascii_lowercase()).filter(|m| !m.is_empty()) else {
        return only(&|_| true);
    };
    let base = model.split('_').next().unwrap_or(&model);
    only(&|n| n.trim().eq_ignore_ascii_case(base)).or_else(|| only(&|n| n.to_ascii_lowercase().contains(base)))
}

/// Sort, dedupe, and drop a rate when the next whole number is also listed (59 next to 60 is
/// the 59.94 Hz version of the same mode).
pub fn merge_rates(mut rates: Vec<u32>) -> Vec<u32> {
    rates.sort_unstable();
    rates.dedup();
    let all = rates.clone();
    rates.retain(|r| !all.contains(&(r + 1)));
    rates
}

#[cfg(test)]
mod tests {
    use super::pick;

    #[test]
    fn picks_only_the_monitor_itself() {
        let both = [("DELL U2720Q", false), ("M27Q", true)];
        assert_eq!(pick(&both, Some("M27Q")), Some(1));
        assert_eq!(pick(&both, Some("M27Q_1")), Some(1));
        assert_eq!(pick(&both, None), Some(1));
        // The monitor shows another computer: leave the other displays alone.
        assert_eq!(pick(&[("DELL U2720Q", false)], Some("M27Q")), None);
        assert_eq!(pick(&[("DELL U2720Q", false)], None), None);
        assert_eq!(pick(&[("M32U", true)], Some("M27Q")), None);
        // Exact names win; two of the same can't be told apart.
        assert_eq!(pick(&[("M27Q X", true), ("M27Q", true)], Some("M27Q")), Some(1));
        assert_eq!(pick(&[("M27Q", true), ("M27Q", true)], Some("M27Q")), None);
        assert_eq!(pick(&[("Gigabyte M27Q", true)], Some("M27Q")), Some(0));
    }

    #[test]
    fn merges_fractional_duplicates() {
        assert_eq!(super::merge_rates(vec![144, 60, 59, 120, 119, 60]), vec![60, 120, 144]);
        assert_eq!(super::merge_rates(vec![165, 75, 144]), vec![75, 144, 165]);
    }
}

#[cfg(windows)]
pub use imp::{hdr, refresh, set_hdr, set_refresh};

#[cfg(not(windows))]
mod stub {
    use super::*;
    pub fn hdr(_model: Option<&str>) -> Option<HdrState> {
        None
    }
    pub fn set_hdr(_model: Option<&str>, _on: bool) -> Result<(), String> {
        Err("Windows only".into())
    }
    pub fn refresh(_model: Option<&str>) -> Option<Refresh> {
        None
    }
    pub fn set_refresh(_model: Option<&str>, _hz: u32) -> Result<(), String> {
        Err("Windows only".into())
    }
}
#[cfg(not(windows))]
pub use stub::*;

#[cfg(windows)]
mod imp {
    use super::{HdrState, Refresh};
    use windows_sys::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
        DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    use windows_sys::Win32::Foundation::LUID;
    use windows_sys::Win32::Graphics::Gdi::{
        CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_RESTART, DISP_CHANGE_SUCCESSFUL,
        DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
        EnumDisplaySettingsW,
    };

    /// Gigabyte's EDID maker code, "GBT" (five bits a letter), in the byte order Windows uses.
    const GBT: u16 = ((7u16 << 10) | (2 << 5) | 20).swap_bytes();

    struct Target {
        adapter: LUID,
        id: u32,
        name: String,
        /// Made by Gigabyte, going by its EDID.
        gigabyte: bool,
        /// GDI device name of the source driving it, like `\\.\DISPLAY1`, NUL-terminated.
        gdi: Vec<u16>,
        hdr: HdrState,
        /// The exact refresh rate, in Hz.
        rate: Option<f64>,
    }

    fn header(kind: i32, size: usize, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
        DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: kind, size: size as u32, adapterId: adapter, id }
    }

    fn until_nul(s: &[u16]) -> &[u16] {
        &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
    }

    /// All active display targets with their names, GDI devices and HDR state.
    fn targets() -> Vec<Target> {
        let mut out = Vec::new();
        unsafe {
            let (mut np, mut nm) = (0u32, 0u32);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 {
                return out;
            }
            let mut paths = vec![std::mem::zeroed::<DISPLAYCONFIG_PATH_INFO>(); np as usize];
            let mut modes = vec![std::mem::zeroed::<DISPLAYCONFIG_MODE_INFO>(); nm as usize];
            if QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut np,
                paths.as_mut_ptr(),
                &mut nm,
                modes.as_mut_ptr(),
                std::ptr::null_mut(),
            ) != 0
            {
                return out;
            }
            for p in &paths[..np as usize] {
                let (adapter, id) = (p.targetInfo.adapterId, p.targetInfo.id);
                let mut t = Target {
                    adapter,
                    id,
                    name: String::new(),
                    gigabyte: false,
                    gdi: Vec::new(),
                    hdr: HdrState { supported: false, on: false },
                    rate: None,
                };
                let rr = p.targetInfo.refreshRate;
                if rr.Denominator != 0 && rr.Numerator != 0 {
                    t.rate = Some(rr.Numerator as f64 / rr.Denominator as f64);
                }
                let mut name: DISPLAYCONFIG_TARGET_DEVICE_NAME = std::mem::zeroed();
                name.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, size_of_val(&name), adapter, id);
                if DisplayConfigGetDeviceInfo(&mut name.header) == 0 {
                    t.name = String::from_utf16_lossy(until_nul(&name.monitorFriendlyDeviceName));
                    t.gigabyte = name.edidManufactureId == GBT;
                }
                let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
                src.header = header(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size_of_val(&src),
                    p.sourceInfo.adapterId,
                    p.sourceInfo.id,
                );
                if DisplayConfigGetDeviceInfo(&mut src.header) == 0 {
                    t.gdi = until_nul(&src.viewGdiDeviceName).iter().copied().chain([0]).collect();
                }
                let mut color: DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO = std::mem::zeroed();
                color.header =
                    header(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, size_of_val(&color), adapter, id);
                if DisplayConfigGetDeviceInfo(&mut color.header) == 0 {
                    let v = color.Anonymous.value;
                    t.hdr = HdrState { supported: v & 1 != 0, on: v & 2 != 0 };
                }
                out.push(t);
            }
        }
        out
    }

    /// The monitor's display among Windows' active ones (see [`super::pick`]).
    fn find(model: Option<&str>) -> Option<Target> {
        let mut all = targets();
        let names: Vec<(&str, bool)> = all.iter().map(|t| (t.name.as_str(), t.gigabyte)).collect();
        let i = super::pick(&names, model)?;
        Some(all.swap_remove(i))
    }

    /// Windows' HDR state for the monitor, or `None` if its display can't be found.
    pub fn hdr(model: Option<&str>) -> Option<HdrState> {
        find(model).map(|t| t.hdr)
    }

    /// Turn Windows' HDR on or off for the monitor. Takes a moment while the display re-syncs.
    pub fn set_hdr(model: Option<&str>, on: bool) -> Result<(), String> {
        let t = find(model).ok_or("couldn't find the monitor among Windows' displays")?;
        if !t.hdr.supported {
            return Err(format!("Windows says {} can't do HDR", t.name));
        }
        unsafe {
            let mut s: DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE = std::mem::zeroed();
            s.header = header(DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, size_of_val(&s), t.adapter, t.id);
            s.Anonymous.value = on as u32;
            match DisplayConfigSetDeviceInfo(&s.header) {
                0 => Ok(()),
                e => Err(format!("Windows refused to switch HDR (error {e})")),
            }
        }
    }

    fn current_mode(gdi: &[u16]) -> Option<DEVMODEW> {
        if gdi.is_empty() {
            return None; // Windows didn't name the device; there is no string to pass on
        }
        unsafe {
            let mut dm: DEVMODEW = std::mem::zeroed();
            dm.dmSize = size_of::<DEVMODEW>() as u16;
            (EnumDisplaySettingsW(gdi.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) != 0).then_some(dm)
        }
    }

    /// The monitor's refresh rate and the rates Windows offers at its current resolution.
    pub fn refresh(model: Option<&str>) -> Option<Refresh> {
        let t = find(model)?;
        let cur = current_mode(&t.gdi)?;
        let mut available = Vec::new();
        unsafe {
            let mut dm: DEVMODEW = std::mem::zeroed();
            dm.dmSize = size_of::<DEVMODEW>() as u16;
            let mut i = 0;
            while EnumDisplaySettingsW(t.gdi.as_ptr(), i, &mut dm) != 0 {
                if dm.dmPelsWidth == cur.dmPelsWidth
                    && dm.dmPelsHeight == cur.dmPelsHeight
                    && dm.dmBitsPerPel == cur.dmBitsPerPel
                    && dm.dmDisplayFrequency > 1
                {
                    available.push(dm.dmDisplayFrequency);
                }
                i += 1;
            }
        }
        let current = t.rate.map_or(cur.dmDisplayFrequency, |r| r.round() as u32);
        available.push(current);
        Some(Refresh { current, available: super::merge_rates(available) })
    }

    /// Change the monitor's refresh rate, keeping its resolution, and save it as Windows'
    /// setting. Takes a moment while the display re-syncs.
    pub fn set_refresh(model: Option<&str>, hz: u32) -> Result<(), String> {
        let t = find(model).ok_or("couldn't find the monitor among Windows' displays")?;
        let mut dm = current_mode(&t.gdi).ok_or("couldn't read the display's current mode")?;
        dm.dmDisplayFrequency = hz;
        dm.dmFields = DM_DISPLAYFREQUENCY | DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL;
        let r = unsafe {
            ChangeDisplaySettingsExW(t.gdi.as_ptr(), &dm, std::ptr::null_mut(), CDS_UPDATEREGISTRY, std::ptr::null())
        };
        match r {
            DISP_CHANGE_SUCCESSFUL => Ok(()),
            DISP_CHANGE_RESTART => Err("Windows needs a restart to apply that refresh rate".into()),
            e => Err(format!("Windows refused {hz} Hz (error {e})")),
        }
    }
}
