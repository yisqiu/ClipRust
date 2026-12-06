use std::{
    io, ptr,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
    System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId},
    UI::WindowsAndMessaging::{
        FindWindowW, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindowVisible,
        MB_ICONERROR, MB_ICONWARNING, MessageBoxW, PostMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
        SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
        SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, WM_PAINT,
        WS_EX_NOACTIVATE, WS_EX_TOPMOST,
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
    let wnd = unsafe { FindWindowW(ptr::null(), windows_sys::w!("ClipRust")) };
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
static PINNED: AtomicBool = AtomicBool::new(false);
static DISMISS_OUTSIDE: AtomicBool = AtomicBool::new(true);
static OWNER: AtomicIsize = AtomicIsize::new(0);

pub fn is_passive() -> bool {
    PASSIVE.load(Ordering::Relaxed)
}

pub fn is_pinned() -> bool {
    PINNED.load(Ordering::Relaxed)
}

pub fn set_pinned(pinned: bool) {
    PINNED.store(pinned, Ordering::Relaxed);
    if pinned || !is_passive() {
        let window = own_window();
        if !window.is_null() {
            unsafe {
                SetWindowPos(
                    window,
                    if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST },
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
}

pub fn set_dismiss_outside(enabled: bool) {
    DISMISS_OUTSIDE.store(enabled, Ordering::Relaxed);
}

pub fn dismiss_on_outside_click() -> bool {
    is_passive() && !is_pinned() && DISMISS_OUTSIDE.load(Ordering::Relaxed)
}

pub fn is_own_window_visible() -> bool {
    let hwnd = own_window();
    !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0
}
pub fn post_ui_frame(window: HWND) {
    // Unlike an invalidation, a posted message reaches winit even when
    // the history window is hidden. It does not show or activate it.
    unsafe {
        PostMessageW(window, WM_PAINT, 0, 0);
    }
}

pub fn wake_ui(ctx: &eframe::egui::Context) {
    let window = own_window();
    if !window.is_null() && unsafe { IsWindowVisible(window) } == 0 {
        post_ui_frame(window);
    } else {
        ctx.request_repaint();
    }
}

pub fn hide_own_window() {
    let window = own_window();
    if !window.is_null() {
        unsafe {
            ShowWindowAsync(window, SW_HIDE);
        }
    }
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
            if is_pinned() {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(window);
    }
}

pub fn passive_search_owner() -> Option<isize> {
    if !is_passive() {
        return None;
    }
    let owner = OWNER.load(Ordering::Relaxed);
    let window = own_window();
    (owner != 0
        && !window.is_null()
        && unsafe { IsWindowVisible(window) != 0 && GetForegroundWindow() as isize == owner })
    .then_some(owner)
}

pub fn owns_foreground() -> bool {
    let window = own_window();
    !window.is_null() && unsafe { GetForegroundWindow() == window }
}

pub fn activate_for_search(owner: isize) -> bool {
    if passive_search_owner() != Some(owner) {
        return false;
    }
    activate_for_input();
    if owns_foreground() {
        return true;
    }
    // Only after an explicit keystroke for the visible popup: join input
    // queues just long enough to move focus, and detach before replaying it.
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground as isize != owner {
            return false;
        }
        let from = GetCurrentThreadId();
        let to = GetWindowThreadProcessId(foreground, ptr::null_mut());
        if to != 0 && from != to && AttachThreadInput(from, to, 1) != 0 {
            SetForegroundWindow(own_window());
            AttachThreadInput(from, to, 0);
        }
    }
    owns_foreground()
}

pub fn passive_owner_changed() -> bool {
    let owner = OWNER.load(Ordering::Relaxed);
    let window = own_window();
    is_passive()
        && owner != 0
        && !window.is_null()
        && unsafe {
            let foreground = GetForegroundWindow() as isize;
            IsWindowVisible(window) != 0 && foreground != 0 && foreground != owner
        }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Toggle {
    Show,
    Hide,
    KeepPinned,
}

fn toggle_action(visible: bool, pinned: bool, presented: bool) -> Toggle {
    match (visible, pinned, presented) {
        (false, _, _) | (true, _, false) => Toggle::Show,
        (true, false, true) => Toggle::Hide,
        (true, true, true) => Toggle::KeepPinned,
    }
}

pub fn toggle_from_hotkey() -> Toggle {
    let window = own_window();
    let visible = !window.is_null() && unsafe { IsWindowVisible(window) } != 0;
    // A window can already be visible to Win32 while buried behind another
    // app (for example after closing Settings). Treat that press as a summon.
    let presented = visible
        && unsafe {
            GetForegroundWindow() == window
                || (GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOPMOST as isize) != 0
        };
    let action = toggle_action(visible, is_pinned(), presented);
    match action {
        Toggle::Show => summon_own_window(),
        Toggle::Hide => hide_own_window(),
        Toggle::KeepPinned => {}
    }
    action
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_uses_visibility_not_focus_and_respects_pin() {
        assert_eq!(toggle_action(false, false, false), Toggle::Show);
        assert_eq!(toggle_action(true, false, true), Toggle::Hide);
        assert_eq!(toggle_action(true, true, true), Toggle::KeepPinned);
        assert_eq!(toggle_action(true, false, false), Toggle::Show);
    }
}
