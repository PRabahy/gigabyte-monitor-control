//! Loads signed modules into the PawnIO driver and calls their functions.
//!
//! PawnIO (<https://github.com/namazso/PawnIO>) is a signed driver that runs small signed modules.
//! The official ones used here are bundled in `assets/pawnio`. PawnIO only lets SYSTEM and
//! Administrators open it, so this works only when the app runs elevated.

use std::ffi::CStr;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;

type Open = unsafe extern "system" fn(*mut HANDLE) -> i32;
type Load = unsafe extern "system" fn(HANDLE, *const u8, usize) -> i32;
type Execute = unsafe extern "system" fn(HANDLE, *const u8, *const u64, usize, *mut u64, usize, *mut usize) -> i32;
type Close = unsafe extern "system" fn(HANDLE) -> i32;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A text value from HKEY_LOCAL_MACHINE.
pub fn machine_value(key: &str, name: &str) -> Option<String> {
    let mut buf = [0u16; 520];
    let mut size = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0;
    let n = (size as usize / 2).saturating_sub(1);
    ok.then(|| String::from_utf16_lossy(&buf[..n]))
}

/// One loaded module.
pub struct Module {
    handle: HANDLE,
    execute: Execute,
    close: Close,
}

// Only used from the monitor worker thread.
unsafe impl Send for Module {}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe { (self.close)(self.handle) };
    }
}

impl Module {
    /// Open PawnIO and load `module`. `Err` says why that isn't possible.
    pub fn load(module: &[u8]) -> Result<Self, String> {
        // The install folder comes from PawnIO's uninstall key, as its documentation says. No
        // fallback to environment variables: the app may run elevated, and a user can change those.
        let dir = machine_value(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO", "InstallLocation")
            .ok_or("PawnIO is not installed")?;
        let path = format!(r"{}\PawnIOLib.dll", dir.trim_end_matches('\\'));
        unsafe {
            let lib = LoadLibraryW(wide(&path).as_ptr());
            if lib.is_null() {
                return Err("PawnIO is not installed".into());
            }
            macro_rules! sym {
                ($name:literal, $t:ty) => {
                    GetProcAddress(lib, concat!($name, "\0").as_ptr())
                        .map(|f| std::mem::transmute::<_, $t>(f))
                        .ok_or(concat!("PawnIOLib has no ", $name))?
                };
            }
            let open = sym!("pawnio_open", Open);
            let load = sym!("pawnio_load", Load);
            let execute = sym!("pawnio_execute", Execute);
            let close = sym!("pawnio_close", Close);

            let mut handle: HANDLE = std::ptr::null_mut();
            let hr = open(&mut handle);
            if hr == E_ACCESSDENIED {
                return Err("needs the app to run as administrator".into());
            }
            if hr < 0 {
                return Err(format!("PawnIO open failed ({hr:#010x})"));
            }
            let m = Self { handle, execute, close };
            let hr = load(handle, module.as_ptr(), module.len());
            if hr < 0 {
                return Err(format!("this CPU is not supported ({hr:#010x})"));
            }
            Ok(m)
        }
    }

    /// Call a function of the module that returns `N` values. `None` if it failed.
    pub fn call<const N: usize>(&self, function: &CStr, input: &[u64]) -> Option<[u64; N]> {
        let mut out = [0u64; N];
        let mut n = 0usize;
        let hr = unsafe {
            (self.execute)(
                self.handle,
                function.as_ptr().cast(),
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
                N,
                &mut n,
            )
        };
        (hr >= 0 && n == N).then_some(out)
    }
}

/// A lock that hardware tools share by name, so their accesses to one bus don't interleave.
pub struct BusLock(HANDLE);

// Only used from the monitor worker thread.
unsafe impl Send for BusLock {}

impl Drop for BusLock {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl BusLock {
    pub fn new(name: &str) -> Option<Self> {
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, wide(name).as_ptr()) };
        (!h.is_null()).then_some(Self(h))
    }

    /// Run `f` while holding the lock. `None` if another tool keeps it for over 100 ms.
    pub fn with<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        struct Held(HANDLE);
        impl Drop for Held {
            fn drop(&mut self) {
                unsafe { ReleaseMutex(self.0) };
            }
        }
        let w = unsafe { WaitForSingleObject(self.0, 100) };
        if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
            return None;
        }
        let _held = Held(self.0);
        Some(f())
    }
}
