//! One running copy per login session, plus the one thing it remembers between runs.
//!
//! The first copy owns a named event. Starting the app again signals that event, which opens the
//! running copy's panel, and exits.

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
mod imp {
    pub fn claim(_open_existing: bool) -> bool {
        true
    }
    pub fn on_open_request(_f: impl Fn() + Send + 'static) {}
    pub fn release() {}
    pub fn remember_dashboard() {}
    pub fn take_dashboard() -> bool {
        false
    }
}
#[cfg(not(windows))]
pub use imp::*;

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    use gigabyte_monitor_control::sync::with_shared_security;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventExW, EVENT_MODIFY_STATE, INFINITE, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

    /// Development builds don't count as the installed copy.
    const NAME: &str = if cfg!(debug_assertions) { "Gigabyte Monitor Control (dev)" } else { "Gigabyte Monitor Control" };

    static EVENT: AtomicIsize = AtomicIsize::new(0);
    static RELEASED: AtomicBool = AtomicBool::new(false);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Become the running copy. `false` means there is one already (now asked to open its panel,
    /// if `open_existing`) and this process should exit.
    pub fn claim(open_existing: bool) -> bool {
        let name = wide(&format!(r"Local\{NAME}"));
        let access = SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE;
        let (event, exists) = with_shared_security(|sa| unsafe {
            let e = CreateEventExW(sa, name.as_ptr(), 0, access); // auto-reset, not signaled
            (e, GetLastError() == ERROR_ALREADY_EXISTS)
        });
        if event.is_null() {
            return true; // can't tell; better two copies than none
        }
        if exists {
            unsafe {
                if open_existing {
                    AllowSetForegroundWindow(ASFW_ANY); // so its panel can take the focus
                    SetEvent(event);
                }
                CloseHandle(event);
            }
            return false;
        }
        EVENT.store(event as isize, Ordering::SeqCst);
        true
    }

    /// Call `f` whenever another start of the app asks this copy to open.
    pub fn on_open_request(f: impl Fn() + Send + 'static) {
        let event = EVENT.load(Ordering::SeqCst);
        if event == 0 {
            return;
        }
        std::thread::spawn(move || {
            loop {
                let failed = unsafe { WaitForSingleObject(event as HANDLE, INFINITE) } != 0;
                if failed || RELEASED.load(Ordering::SeqCst) {
                    unsafe { CloseHandle(event as HANDLE) };
                    return;
                }
                f();
            }
        });
    }

    /// Stop being the running copy, so a new start works while this one finishes quitting.
    pub fn release() {
        RELEASED.store(true, Ordering::SeqCst);
        let event = EVENT.swap(0, Ordering::SeqCst);
        if event != 0 {
            unsafe { SetEvent(event as HANDLE) };
        }
    }

    const RESUME: &str = "ResumeDashboard";

    fn key() -> Vec<u16> {
        wide(&format!(r"Software\{NAME}"))
    }

    /// Note that quitting turned the dashboard off, so the next start turns it back on.
    pub fn remember_dashboard() {
        let one = 1u32;
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key().as_ptr(),
                wide(RESUME).as_ptr(),
                REG_DWORD,
                (&one as *const u32).cast(),
                size_of::<u32>() as u32,
            );
        }
    }

    /// Whether the last quit left that note. Clears it.
    pub fn take_dashboard() -> bool {
        let (mut v, mut size) = (0u32, size_of::<u32>() as u32);
        unsafe {
            let found = RegGetValueW(
                HKEY_CURRENT_USER,
                key().as_ptr(),
                wide(RESUME).as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut v as *mut u32).cast(),
                &mut size,
            ) == 0;
            if found {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, key().as_ptr(), wide(RESUME).as_ptr());
            }
            found && v == 1
        }
    }
}
