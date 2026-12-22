//! Minimal USB control-transfer access to the monitor's bridge device.
//!
//! * Windows: through whichever driver the bridge has. That is Windows' own WinUSB (see
//!   `winusb.rs`), or libusb-win32 (`libusb0.sys`) where Gigabyte's OSD Sidekick installed it. The
//!   latter is used directly via `DeviceIoControl`, so Sidekick keeps working. See
//!   `docs/PROTOCOL.md` §10.
//! * Other platforms: libusb-1.0 via `rusb`.

use std::time::Duration;

use crate::Error;

/// USB IDs of known bridge devices.
pub const VIA_VID: u16 = 0x2109;
pub const VIA_PID_8883: u16 = 0x8883;
pub const VIA_PID_8886: u16 = 0x8886;

/// A USB device found during enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Backend-specific path (`\\.\libusb0-0006` or `\\?\usb#vid_2109&...` on Windows,
    /// `bus:address` elsewhere).
    pub path: String,
    pub vid: u16,
    pub pid: u16,
}

/// Vendor control transfers on endpoint 0.
pub trait UsbControl {
    /// Host→device transfer. Returns the number of bytes sent.
    fn control_out(
        &mut self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
        timeout: Duration,
    ) -> Result<usize, Error>;

    /// Device→host transfer into `buf`. Returns the number of bytes received.
    fn control_in(
        &mut self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, Error>;

    /// Called after each exchange with the monitor, so a driver that serves one program at a time
    /// can let others in. The next transfer opens the device again.
    fn release(&mut self) {}
}

/// List devices with one of the given `(vid, pid)` pairs.
pub fn enumerate(ids: &[(u16, u16)]) -> Result<Vec<DeviceInfo>, Error> {
    backend::enumerate(ids)
}

/// Open a device returned by [`enumerate`].
pub fn open(info: &DeviceInfo) -> Result<Box<dyn UsbControl>, Error> {
    backend::open(info)
}

#[cfg(windows)]
mod backend {
    //! Picks the driver, and the libusb-win32 one (`\\.\libusb0-NNNN` + DeviceIoControl).
    use super::*;
    use crate::winusb::{self, WinUsbDevice};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const IOCTL_GET_DESCRIPTOR: u32 = 0x0022_2024;
    const IOCTL_VENDOR_WRITE: u32 = 0x0022_2030;
    const IOCTL_VENDOR_READ: u32 = 0x0022_2034;
    const LIBUSB0: &str = r"\\.\libusb0-";
    const MAX_DEVICES: u32 = 255;
    const HEADER_LEN: usize = 24;

    pub struct Libusb0Device {
        handle: HANDLE,
    }

    // The handle is only used through &mut self.
    unsafe impl Send for Libusb0Device {}

    impl Drop for Libusb0Device {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.handle) };
        }
    }

    fn device_path(n: u32) -> String {
        format!("{LIBUSB0}{n:04}")
    }

    fn open_path(path: &str) -> Option<Libusb0Device> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE).then_some(Libusb0Device { handle })
    }

    /// Six little-endian u32 fields, as libusb0.dll builds them.
    fn header(fields: [u32; 6]) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        for (i, f) in fields.iter().enumerate() {
            h[i * 4..i * 4 + 4].copy_from_slice(&f.to_le_bytes());
        }
        h
    }

    impl Libusb0Device {
        fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize, Error> {
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    self.handle,
                    code,
                    input.as_ptr().cast(),
                    input.len() as u32,
                    if output.is_empty() { null_mut() } else { output.as_mut_ptr().cast() },
                    output.len() as u32,
                    &mut returned,
                    null_mut(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                return Err(Error::Usb(format!("DeviceIoControl {code:#x} failed (Win32 error {err})")));
            }
            Ok(returned as usize)
        }

        fn device_descriptor(&self) -> Result<[u8; 18], Error> {
            // desc_type 1 (device), index 0, language 0, recipient 0 (device)
            let h = header([1000, 1, 0, 0, 0, 0]);
            let mut d = [0u8; 18];
            let n = self.ioctl(IOCTL_GET_DESCRIPTOR, &h, &mut d)?;
            if n < 12 {
                return Err(Error::Usb(format!("short device descriptor ({n} bytes)")));
            }
            Ok(d)
        }

        fn vendor_header(request_type: u8, request: u8, value: u16, index: u16, timeout: Duration) -> [u8; HEADER_LEN] {
            header([
                timeout.as_millis().min(u32::MAX as u128) as u32,
                ((request_type >> 5) & 3) as u32,
                (request_type & 0x1F) as u32,
                request as u32,
                value as u32,
                index as u32,
            ])
        }
    }

    impl UsbControl for Libusb0Device {
        fn control_out(
            &mut self,
            request_type: u8,
            request: u8,
            value: u16,
            index: u16,
            data: &[u8],
            timeout: Duration,
        ) -> Result<usize, Error> {
            let mut input = Self::vendor_header(request_type, request, value, index, timeout).to_vec();
            input.extend_from_slice(data);
            self.ioctl(IOCTL_VENDOR_WRITE, &input, &mut [])?;
            Ok(data.len())
        }

        fn control_in(
            &mut self,
            request_type: u8,
            request: u8,
            value: u16,
            index: u16,
            buf: &mut [u8],
            timeout: Duration,
        ) -> Result<usize, Error> {
            let h = Self::vendor_header(request_type, request, value, index, timeout);
            self.ioctl(IOCTL_VENDOR_READ, &h, buf)
        }
    }

    pub fn enumerate(ids: &[(u16, u16)]) -> Result<Vec<DeviceInfo>, Error> {
        let mut found = libusb0_devices(ids);
        let (usable, others): (Vec<_>, Vec<_>) = winusb::find(ids).into_iter().partition(|d| d.usable());
        found.extend(usable.into_iter().map(|d| d.info));
        match others.into_iter().next() {
            Some(other) if found.is_empty() => Err(Error::WrongDriver(other.service.unwrap_or("none".into()))),
            _ => Ok(found),
        }
    }

    fn libusb0_devices(ids: &[(u16, u16)]) -> Vec<DeviceInfo> {
        let mut found = Vec::new();
        for n in 1..=MAX_DEVICES {
            let path = device_path(n);
            let Some(dev) = open_path(&path) else { continue };
            let Ok(d) = dev.device_descriptor() else { continue };
            let vid = u16::from_le_bytes([d[8], d[9]]);
            let pid = u16::from_le_bytes([d[10], d[11]]);
            if ids.contains(&(vid, pid)) {
                found.push(DeviceInfo { path, vid, pid });
            }
        }
        found
    }

    pub fn open(info: &DeviceInfo) -> Result<Box<dyn UsbControl>, Error> {
        if !info.path.starts_with(LIBUSB0) {
            return Ok(Box::new(WinUsbDevice::new(&info.path)));
        }
        open_path(&info.path)
            .map(|d| Box::new(d) as Box<dyn UsbControl>)
            .ok_or_else(|| Error::Usb(format!("cannot open {}", info.path)))
    }
}

#[cfg(not(windows))]
mod backend {
    //! libusb-1.0 via rusb. Untested so far: needs read/write access to the device node
    //! (e.g. a udev rule for 2109:8883).
    use super::*;

    struct RusbDevice(rusb::DeviceHandle<rusb::GlobalContext>);

    fn usb_err(e: rusb::Error) -> Error {
        Error::Usb(e.to_string())
    }

    impl UsbControl for RusbDevice {
        fn control_out(
            &mut self,
            request_type: u8,
            request: u8,
            value: u16,
            index: u16,
            data: &[u8],
            timeout: Duration,
        ) -> Result<usize, Error> {
            self.0.write_control(request_type, request, value, index, data, timeout).map_err(usb_err)
        }

        fn control_in(
            &mut self,
            request_type: u8,
            request: u8,
            value: u16,
            index: u16,
            buf: &mut [u8],
            timeout: Duration,
        ) -> Result<usize, Error> {
            self.0.read_control(request_type, request, value, index, buf, timeout).map_err(usb_err)
        }
    }

    pub fn enumerate(ids: &[(u16, u16)]) -> Result<Vec<DeviceInfo>, Error> {
        let mut found = Vec::new();
        for dev in rusb::devices().map_err(usb_err)?.iter() {
            let Ok(d) = dev.device_descriptor() else { continue };
            if ids.contains(&(d.vendor_id(), d.product_id())) {
                found.push(DeviceInfo {
                    path: format!("{:03}:{:03}", dev.bus_number(), dev.address()),
                    vid: d.vendor_id(),
                    pid: d.product_id(),
                });
            }
        }
        Ok(found)
    }

    pub fn open(info: &DeviceInfo) -> Result<Box<dyn UsbControl>, Error> {
        for dev in rusb::devices().map_err(usb_err)?.iter() {
            if format!("{:03}:{:03}", dev.bus_number(), dev.address()) == info.path {
                return Ok(Box::new(RusbDevice(dev.open().map_err(usb_err)?)));
            }
        }
        Err(Error::Usb(format!("device {} not found", info.path)))
    }
}
