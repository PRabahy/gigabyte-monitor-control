//! The bridge through WinUSB, the driver that comes with Windows.
//!
//! The bridge is a USB "Billboard" device. Windows' own `winusb.inf` covers that class, so without
//! Gigabyte's software Windows uses WinUSB for it, with nothing to install.
//!
//! WinUSB lets one program at a time open a device. The device is therefore opened for one
//! exchange only, under the lock all users of this crate share, and closed again right after
//! ([`UsbControl::release`]).

use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_PropertyW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW,
    CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows_sys::Win32::Devices::Properties::{DEVPKEY_Device_InstanceId, DEVPKEY_Device_Service};
use windows_sys::Win32::Devices::Usb::{
    GUID_DEVINTERFACE_USB_DEVICE, PIPE_TRANSFER_TIMEOUT, WINUSB_INTERFACE_HANDLE, WINUSB_SETUP_PACKET,
    WinUsb_ControlTransfer, WinUsb_Free, WinUsb_Initialize, WinUsb_SetPipePolicy,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::Error;
use crate::usb::{DeviceInfo, UsbControl};

/// How long to wait for a program that has the device open without holding our lock.
const OPEN_TIMEOUT: Duration = Duration::from_secs(1);

/// A connected USB device, whatever its driver.
pub struct Found {
    pub info: DeviceInfo,
    /// Name of its driver's service; `None` when it has no driver.
    pub service: Option<String>,
}

impl Found {
    pub fn usable(&self) -> bool {
        self.service.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("WinUSB"))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `vid` and `pid` from `\\?\usb#vid_2109&pid_8883#...`.
fn ids(path: &str) -> Option<(u16, u16)> {
    let field = |name: &str| {
        let at = path.find(name)? + name.len();
        u16::from_str_radix(path.get(at..at + 4)?, 16).ok()
    };
    Some((field("vid_")?, field("pid_")?))
}

/// Connected devices with one of the given `(vid, pid)` pairs. Doesn't open them.
pub fn find(wanted: &[(u16, u16)]) -> Vec<Found> {
    let mut found = Vec::new();
    for path in interfaces() {
        let path = path.to_ascii_lowercase();
        if let Some((vid, pid)) = ids(&path)
            && wanted.contains(&(vid, pid))
        {
            let service = service(&path);
            found.push(Found { info: DeviceInfo { path, vid, pid }, service });
        }
    }
    found
}

/// Paths of all connected USB devices. (The hub driver registers these, for any device driver.)
fn interfaces() -> Vec<String> {
    let guid = &GUID_DEVINTERFACE_USB_DEVICE;
    loop {
        let mut len = 0;
        let mut list;
        let r = unsafe {
            if CM_Get_Device_Interface_List_SizeW(&mut len, guid, null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
                return Vec::new();
            }
            list = vec![0u16; len as usize];
            CM_Get_Device_Interface_ListW(guid, null(), list.as_mut_ptr(), len, CM_GET_DEVICE_INTERFACE_LIST_PRESENT)
        };
        match r {
            CR_SUCCESS => return list.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect(),
            CR_BUFFER_SMALL => {} // a device was plugged in meanwhile
            _ => return Vec::new(),
        }
    }
}

fn service(path: &str) -> Option<String> {
    let mut buf = [0u16; 512];
    let text = |buf: &[u16]| {
        let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        (end > 0).then(|| String::from_utf16_lossy(&buf[..end]))
    };
    unsafe {
        let (mut kind, mut size) = (0, size_of_val(&buf) as u32);
        let r = CM_Get_Device_Interface_PropertyW(
            wide(path).as_ptr(),
            &DEVPKEY_Device_InstanceId,
            &mut kind,
            buf.as_mut_ptr().cast(),
            &mut size,
            0,
        );
        if r != CR_SUCCESS {
            return None;
        }
        let mut node = 0;
        if CM_Locate_DevNodeW(&mut node, buf.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return None;
        }
        let mut size = size_of_val(&buf) as u32;
        buf.fill(0);
        let r = CM_Get_DevNode_PropertyW(node, &DEVPKEY_Device_Service, &mut kind, buf.as_mut_ptr().cast(), &mut size, 0);
        (r == CR_SUCCESS).then(|| text(&buf)).flatten()
    }
}

/// An open device.
struct Session {
    file: HANDLE,
    usb: WINUSB_INTERFACE_HANDLE,
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            WinUsb_Free(self.usb);
            CloseHandle(self.file);
        }
    }
}

fn failed(what: &str) -> Error {
    Error::Usb(format!("{what} failed (Win32 error {})", unsafe { GetLastError() }))
}

impl Session {
    fn open(path: &str) -> Result<Self, Error> {
        let name = wide(path);
        let start = Instant::now();
        loop {
            unsafe {
                let file = CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED, // WinUSB insists
                    null_mut(),
                );
                if file != INVALID_HANDLE_VALUE {
                    let mut usb = null_mut();
                    if WinUsb_Initialize(file, &mut usb) == 0 {
                        let e = failed("WinUsb_Initialize");
                        CloseHandle(file);
                        return Err(e);
                    }
                    return Ok(Self { file, usb });
                }
                if !matches!(GetLastError(), ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION) {
                    return Err(failed("opening the monitor's USB device"));
                }
            }
            if start.elapsed() >= OPEN_TIMEOUT {
                return Err(Error::InUse);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// One control transfer. The buffer is only written to for device→host requests.
    fn transfer(&self, setup: WINUSB_SETUP_PACKET, buf: *mut u8, timeout: Duration) -> Result<usize, Error> {
        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        let mut done = 0;
        unsafe {
            WinUsb_SetPipePolicy(self.usb, 0, PIPE_TRANSFER_TIMEOUT, 4, (&raw const ms).cast());
            if WinUsb_ControlTransfer(self.usb, setup, buf, setup.Length as u32, &mut done, null()) == 0 {
                return Err(failed("USB control transfer"));
            }
        }
        Ok(done as usize)
    }
}

/// The bridge. Not open until the first transfer.
pub struct WinUsbDevice {
    path: String,
    session: Option<Session>,
}

// The handles are only used through &mut self.
unsafe impl Send for WinUsbDevice {}

impl WinUsbDevice {
    pub fn new(path: &str) -> Self {
        Self { path: path.into(), session: None }
    }

    fn session(&mut self) -> Result<&Session, Error> {
        if self.session.is_none() {
            self.session = Some(Session::open(&self.path)?);
        }
        Ok(self.session.as_ref().expect("just opened"))
    }
}

fn setup(request_type: u8, request: u8, value: u16, index: u16, len: usize) -> Result<WINUSB_SETUP_PACKET, Error> {
    let length = u16::try_from(len).map_err(|_| Error::Usb(format!("transfer too long ({len} bytes)")))?;
    Ok(WINUSB_SETUP_PACKET { RequestType: request_type, Request: request, Value: value, Index: index, Length: length })
}

impl UsbControl for WinUsbDevice {
    fn control_out(
        &mut self,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
        timeout: Duration,
    ) -> Result<usize, Error> {
        let setup = setup(request_type & !0x80, request, value, index, data.len())?;
        self.session()?.transfer(setup, data.as_ptr().cast_mut(), timeout)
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
        let setup = setup(request_type | 0x80, request, value, index, buf.len())?;
        self.session()?.transfer(setup, buf.as_mut_ptr(), timeout)
    }

    fn release(&mut self) {
        self.session = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_ids_from_a_path() {
        let path = r"\\?\usb#vid_2109&pid_8883#0000000000000001#{a5dcbf10-6530-11d2-901f-00c04fb951ed}";
        assert_eq!(ids(path), Some((0x2109, 0x8883)));
        assert_eq!(ids(r"\\?\usb#root_hub30#5&1#{a5dcbf10-6530-11d2-901f-00c04fb951ed}"), None);
        assert_eq!(ids(r"\\?\usb#vid_21"), None);
    }
}
