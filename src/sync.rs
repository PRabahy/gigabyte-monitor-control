//! A lock shared by every program that uses this crate on the same monitor.
//!
//! A reply to a Gigabyte `E0` get does not say which setting it is for, so when two programs
//! interleave their requests each silently gets the other's answers. Every exchange with the
//! monitor is therefore done under a named system-wide mutex. (OSD Sidekick doesn't know about it.)
//!
//! Windows only so far; elsewhere the lock does nothing.

use std::time::Duration;

use crate::Error;

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
pub struct BusLock;
#[cfg(not(windows))]
pub struct BusGuard;

#[cfg(not(windows))]
impl BusLock {
    pub fn new(_name: &str) -> Result<Self, Error> {
        Ok(Self)
    }
    pub fn acquire(&self, _timeout: Duration) -> Result<BusGuard, Error> {
        Ok(BusGuard)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::marker::PhantomData;
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Threading::{
        CreateMutexExW, MUTEX_MODIFY_STATE, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Run `f` with security attributes that let every signed-in user, elevated or not, use a
    /// named mutex or event (wait for it and release/signal it), but not change its permissions.
    /// Without this, an object created by the elevated tray app is closed to normal programs.
    #[doc(hidden)]
    pub fn with_shared_security<R>(f: impl FnOnce(*const SECURITY_ATTRIBUTES) -> R) -> R {
        // 0x100003: SYNCHRONIZE | the "modify state" bits of mutexes (1) and events (2).
        let sddl = wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x100003;;;AU)S:(ML;;NW;;;ME)");
        unsafe {
            let mut sd = std::ptr::null_mut();
            let ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            ) != 0;
            let sa = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            let r = f(if ok { &sa } else { std::ptr::null() });
            if ok {
                LocalFree(sd);
            }
            r
        }
    }

    struct Handle(HANDLE);
    // A mutex handle may be used from any thread; ownership is per thread (see `BusGuard`).
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub struct BusLock(Arc<Handle>);

    /// Held while this thread talks to the monitor. A thread may hold several at once.
    pub struct BusGuard {
        handle: Arc<Handle>,
        /// The thread that took the mutex must release it.
        _not_send: PhantomData<*const ()>,
    }

    impl BusLock {
        /// Open (or create) the lock called `name`.
        pub fn new(name: &str) -> Result<Self, Error> {
            let name = wide(&format!(r"Global\gigabyte-monitor-control-{name}"));
            // Ask only for the rights that are granted to everyone.
            let access = SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE;
            let (h, e) = with_shared_security(|sa| unsafe {
                let h = CreateMutexExW(sa, name.as_ptr(), 0, access);
                (h, GetLastError())
            });
            if h.is_null() {
                return Err(Error::Usb(format!("cannot open the monitor lock (Win32 error {e})")));
            }
            Ok(Self(Arc::new(Handle(h))))
        }

        pub fn acquire(&self, timeout: Duration) -> Result<BusGuard, Error> {
            let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
            // "Abandoned" means the last holder died; the lock is ours and the next request
            // simply replaces whatever it had left unread.
            match unsafe { WaitForSingleObject(self.0.0, ms) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => {
                    Ok(BusGuard { handle: self.0.clone(), _not_send: PhantomData })
                }
                _ => Err(Error::InUse),
            }
        }
    }

    impl Drop for BusGuard {
        fn drop(&mut self) {
            unsafe { ReleaseMutex(self.handle.0) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn shared_permissions_are_built() {
            // A mistake in the SDDL would silently fall back to the default permissions, and the
            // elevated tray app would lock normal programs out.
            with_shared_security(|sa| assert!(!sa.is_null()));
        }

        #[test]
        fn only_one_holder_at_a_time() {
            let name = format!("test-{}", std::process::id());
            let a = BusLock::new(&name).unwrap();
            let b = BusLock::new(&name).unwrap();
            let short = Duration::from_millis(50);
            let held = a.acquire(short).unwrap();
            let b = std::thread::spawn(move || {
                assert!(matches!(b.acquire(short), Err(Error::InUse)));
                b
            })
            .join()
            .unwrap();
            drop(held);
            std::thread::spawn(move || assert!(b.acquire(short).is_ok())).join().unwrap();
        }
    }
}
