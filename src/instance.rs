use std::{
    io, ptr,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
    System::Threading::CreateMutexW,
    UI::WindowsAndMessaging::{
        FindWindowW, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindowVisible,
        MB_ICONERROR, MB_ICONWARNING, MessageBoxW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow,
        SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, WS_EX_NOACTIVATE,
    },
};

pub const TITLE: &str = "ClipRust";
const MUTEX: &str = "Local\\ClipRust.Desktop.5FD66292";

pub struct Instance(HANDLE);

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> {
        let name = wide(MUTEX);
        // The handle lifetime keeps the named kernel object alive. No thread owns the mutex.
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        let code = unsafe { GetLastError() };
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let instance = Self(handle);
        if code == ERROR_ALREADY_EXISTS {
            let title = wide(TITLE);
            for _ in 0..100 {
                let window = unsafe { FindWindowW(ptr::null(), title.as_ptr()) };
                if !window.is_null() {
                    // The existing window applies its own non-activating policy.
                    unsafe {
                        ShowWindowAsync(window, SW_SHOWNOACTIVATE);
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Ok(None)
        } else {
            Ok(Some(instance))
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub fn show_error(message: &str) {
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            wide(message).as_ptr(),
            wide(TITLE).as_ptr(),
            MB_ICONERROR,
        );
    }
}

pub fn show_warning(message: &str) {
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            wide(message).as_ptr(),
            wide(TITLE).as_ptr(),
            MB_ICONWARNING,
        );
    }
}

pub fn own_window() -> HWND {
    let wnd = unsafe { FindWindowW(ptr::null(), wide(TITLE).as_ptr()) };
    let mut pid = 0;
    if !wnd.is_null() {
        unsafe {
            GetWindowThreadProcessId(wnd, &mut pid);
        }
    }
    if pid == std::process::id() {
        wnd
    } else {
        ptr::null_mut()
    }
}

static PASSIVE: AtomicBool = AtomicBool::new(true);
static OWNER: AtomicIsize = AtomicIsize::new(0);

pub fn is_passive() -> bool {
    PASSIVE.load(Ordering::Relaxed)
}

pub(crate) fn set_no_activate(window: HWND, passive: bool) {
    unsafe {
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE as isize;
        SetWindowLongPtrW(
            window,
            GWL_EXSTYLE,
            if passive { style | flag } else { style & !flag },
        );
    }
}

pub fn activate_for_input() {
    let window = own_window();
    if window.is_null() {
        return;
    }
    PASSIVE.store(false, Ordering::Relaxed);
    set_no_activate(window, false);
    unsafe {
        SetWindowPos(
            window,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(window);
    }
}

pub fn passive_owner_changed() -> bool {
    let owner = OWNER.load(Ordering::Relaxed);
    let window = own_window();
    is_passive()
        && owner != 0
        && !window.is_null()
        && unsafe { IsWindowVisible(window) != 0 && GetForegroundWindow() as isize != owner }
}

pub fn toggle_from_hotkey() -> bool {
    let window = own_window();
    let foreground = unsafe { GetForegroundWindow() } as isize;
    if !window.is_null()
        && is_passive()
        && foreground != 0
        && OWNER.load(Ordering::Relaxed) == foreground
        && unsafe { IsWindowVisible(window) } != 0
    {
        unsafe {
            ShowWindowAsync(window, SW_HIDE);
        }
        return false;
    }
    summon_own_window();
    true
}

pub fn reveal_own_window() {
    let window = own_window();
    if !window.is_null() {
        PASSIVE.store(true, Ordering::Relaxed);
        set_no_activate(window, true);
        unsafe {
            if IsIconic(window) != 0 {
                ShowWindowAsync(window, SW_SHOWNOACTIVATE);
            }
            SetWindowPos(
                window,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
            );
        }
    }
}
pub fn summon_own_window() {
    let window = own_window();
    if window.is_null() {
        return;
    }
    let foreground = unsafe { GetForegroundWindow() };
    OWNER.store(
        if foreground == window {
            0
        } else {
            foreground as isize
        },
        Ordering::Relaxed,
    );
    unsafe {
        let anchor = crate::placement::current();
        let mut bounds = RECT::default();
        if let Some(anchor) = anchor
            && GetWindowRect(window, &mut bounds) != 0
        {
            let monitor = MonitorFromPoint(anchor.point, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0 {
                let (x, y, width, height) = crate::placement::fit(
                    anchor,
                    info.rcWork,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                );
                SetWindowPos(
                    window,
                    HWND_TOPMOST,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                );
            }
        }
    }
    reveal_own_window();
}
