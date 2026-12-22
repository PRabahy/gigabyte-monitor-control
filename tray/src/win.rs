//! Window placement for the flyout. Done with Win32 directly so it also works while eframe
//! considers the window hidden.

#[derive(Clone, Copy, Debug)]
pub struct Hwnd(isize);

#[cfg(windows)]
mod imp {
    use super::Hwnd;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, HWND_TOPMOST, IsWindowVisible, SPI_GETWORKAREA, SW_HIDE, SW_SHOW,
        SWP_NOACTIVATE, SetForegroundWindow, SetWindowPos, ShowWindow,
        SystemParametersInfoW,
    };

    fn h(w: Hwnd) -> *mut c_void {
        w.0 as *mut c_void
    }

    pub fn from_handle(handle: &impl raw_window_handle::HasWindowHandle) -> Option<Hwnd> {
        match handle.window_handle().ok()?.as_raw() {
            raw_window_handle::RawWindowHandle::Win32(w) => Some(Hwnd(w.hwnd.get())),
            _ => None,
        }
    }

    /// Round the corners like other Windows 11 flyouts (no effect on Windows 10).
    pub fn round_corners(w: Hwnd) {
        let pref = DWMWCP_ROUND;
        unsafe {
            DwmSetWindowAttribute(
                h(w),
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&pref as *const i32).cast(),
                size_of::<i32>() as u32,
            );
        }
    }

    /// Move the window to the bottom-right corner of the work area (above the taskbar).
    pub fn place(w: Hwnd) {
        unsafe {
            let mut win = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let mut work = win;
            GetWindowRect(h(w), &mut win);
            SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
            let margin = 12;
            let width = win.right - win.left;
            // On a small screen, stay inside the work area; the panel scrolls.
            let height = (win.bottom - win.top).min(work.bottom - work.top - 2 * margin);
            let (x, y) = (work.right - width - margin, work.bottom - height - margin);
            SetWindowPos(h(w), HWND_TOPMOST, x, y, width, height, SWP_NOACTIVATE);
        }
    }

    pub fn show(w: Hwnd) {
        place(w);
        unsafe {
            ShowWindow(h(w), SW_SHOW);
            SetForegroundWindow(h(w));
        }
    }

    pub fn hide(w: Hwnd) {
        unsafe { ShowWindow(h(w), SW_HIDE) };
    }

    pub fn is_visible(w: Hwnd) -> bool {
        unsafe { IsWindowVisible(h(w)) != 0 }
    }
}

#[cfg(not(windows))]
mod imp {
    //! Not ported yet: the window just stays where the window manager puts it.
    use super::Hwnd;
    pub fn from_handle(_: &impl raw_window_handle::HasWindowHandle) -> Option<Hwnd> {
        None
    }
    pub fn round_corners(_: Hwnd) {}
    pub fn place(_: Hwnd) {}
    pub fn show(_: Hwnd) {}
    pub fn hide(_: Hwnd) {}
    pub fn is_visible(_: Hwnd) -> bool {
        true
    }
}

pub use imp::*;
