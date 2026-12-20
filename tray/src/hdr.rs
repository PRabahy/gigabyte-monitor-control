//! Windows' "Use HDR" switch for the monitor, through the display configuration API.
//!
//! This is the same switch as Settings → System → Display → Use HDR (or Win+Alt+B). When Windows
//! sends HDR, the monitor enters its HDR mode, which locks several picture settings.

/// Windows' HDR state for one display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HdrState {
    /// The display and GPU can do HDR.
    pub supported: bool,
    /// Windows is sending HDR.
    pub on: bool,
}

#[cfg(windows)]
pub use imp::{get, set};

#[cfg(not(windows))]
pub fn get(_model: Option<&str>) -> Option<HdrState> {
    None
}

#[cfg(not(windows))]
pub fn set(_model: Option<&str>, _on: bool) -> Result<(), String> {
    Err("HDR switching is Windows only so far".into())
}

#[cfg(windows)]
mod imp {
    use super::HdrState;
    use windows_sys::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE,
        DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
        DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    use windows_sys::Win32::Foundation::LUID;

    struct Target {
        adapter: LUID,
        id: u32,
        name: String,
        state: HdrState,
    }

    fn header(kind: i32, size: usize, t: &Target) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
        DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: kind, size: size as u32, adapterId: t.adapter, id: t.id }
    }

    /// All active display targets with their names and HDR state.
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
                let mut t = Target {
                    adapter: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                    name: String::new(),
                    state: HdrState { supported: false, on: false },
                };
                let mut name: DISPLAYCONFIG_TARGET_DEVICE_NAME = std::mem::zeroed();
                name.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, size_of_val(&name), &t);
                if DisplayConfigGetDeviceInfo(&mut name.header) == 0 {
                    let n = &name.monitorFriendlyDeviceName;
                    let len = n.iter().position(|&c| c == 0).unwrap_or(n.len());
                    t.name = String::from_utf16_lossy(&n[..len]);
                }
                let mut color: DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO = std::mem::zeroed();
                color.header = header(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, size_of_val(&color), &t);
                if DisplayConfigGetDeviceInfo(&mut color.header) == 0 {
                    let v = color.Anonymous.value;
                    t.state = HdrState { supported: v & 1 != 0, on: v & 2 != 0 };
                }
                out.push(t);
            }
        }
        out
    }

    /// The monitor's display: the one Windows names like the monitor's model, else the only
    /// HDR-capable one.
    fn find(model: Option<&str>) -> Option<Target> {
        let mut all = targets();
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty())
            && let Some(i) = all.iter().position(|t| t.name.trim().eq_ignore_ascii_case(m))
        {
            return Some(all.swap_remove(i));
        }
        let mut capable = all.into_iter().filter(|t| t.state.supported);
        match (capable.next(), capable.next()) {
            (Some(t), None) => Some(t),
            _ => None,
        }
    }

    /// Windows' HDR state for the monitor, or `None` if its display can't be found.
    pub fn get(model: Option<&str>) -> Option<HdrState> {
        find(model).map(|t| t.state)
    }

    /// Turn Windows' HDR on or off for the monitor. Takes a moment while the display re-syncs.
    pub fn set(model: Option<&str>, on: bool) -> Result<(), String> {
        let t = find(model).ok_or("couldn't find the monitor among Windows' displays")?;
        if !t.state.supported {
            return Err(format!("Windows says {} can't do HDR", t.name));
        }
        unsafe {
            let mut s: DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE = std::mem::zeroed();
            s.header = header(DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, size_of_val(&s), &t);
            s.Anonymous.value = on as u32;
            match DisplayConfigSetDeviceInfo(&s.header) {
                0 => Ok(()),
                e => Err(format!("Windows refused to switch HDR (error {e})")),
            }
        }
    }
}
