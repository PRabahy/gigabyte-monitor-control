//! Control Gigabyte monitors (tested: M27Q) over the monitor's own USB hub, the same channel
//! Gigabyte's OSD Sidekick uses: standard DDC/CI frames tunneled through vendor control
//! transfers to a VIA Labs bridge.
//!
//! ```no_run
//! let mut m = gigabyte_monitor_control::Monitor::open_default(None)?;
//! println!("{} F{:02}", m.model()?, m.firmware()?);
//! m.set_vcp_verified(0x10, 80)?; // brightness 80
//! # Ok::<(), gigabyte_monitor_control::Error>(())
//! ```
//!
//! The protocol is documented in `docs/PROTOCOL.md`.

pub mod dashboard;
pub mod ddc;
pub mod features;
pub mod monitor;
pub mod sync;
pub mod usb;
#[cfg(windows)]
mod winusb;

pub use monitor::{BridgeKind, Monitor, Timing};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("USB: {0}")]
    Usb(String),
    #[error(
        "no supported monitor found (looked for USB 2109:8883 / 2109:8886). Is the monitor's USB \
         upstream cable plugged into this computer, and its KVM switched to it?"
    )]
    NoDevice,
    /// Windows only: the bridge is there, but with a driver this crate can't talk to.
    #[error(
        "found the monitor's USB bridge, but its driver is \"{0}\". It needs WinUSB, which comes \
         with Windows, or libusb-win32"
    )]
    WrongDriver(String),
    #[error("bad reply: {0}")]
    Parse(#[from] ddc::ParseError),
    /// Replies kept failing their checksum. Seen on an M27Q whose screen was in power-saving
    /// standby: the bridge still answers, but the scaler's reply bytes come back mangled.
    #[error("replies are corrupt ({0}); the monitor may be in standby, wake the screen and retry")]
    Corrupt(ddc::ParseError),
    #[error("the monitor stayed busy (DDC/CI null replies)")]
    Busy,
    #[error("another program is using the monitor's control channel; try again")]
    InUse,
    #[error("unexpected reply: {0}")]
    Unexpected(String),
    #[error("not supported by this monitor: {0}")]
    Unsupported(String),
    #[error("write not confirmed: wanted {wanted}, the monitor reports {got}")]
    NotConfirmed { wanted: u16, got: u16 },
}
