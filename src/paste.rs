use crate::{
    instance,
    monitor::{Clipboard, OWN_WRITE_FORMAT, UNICODE_TEXT, register_format},
};
use std::{
    io,
    mem::size_of,
    ptr::{copy_nonoverlapping, null, null_mut},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::GlobalFree,
    Foundation::{HANDLE, HWND},
    System::{
        DataExchange::{EmptyClipboard, SetClipboardData},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
    },
    UI::{
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_CONTROL,
        },
        WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy)]
pub struct Target {
    window: isize,
    pid: u32,
}

pub fn previous_window() -> Option<Target> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
    }
    (pid != 0 && pid != std::process::id()).then_some(Target {
        window: window as isize,
        pid,
    })
}

pub fn copy(text: &str) -> io::Result<()> {
    // A real owner HWND is required for EmptyClipboard + SetClipboardData.
    let owner = unsafe {
        CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null(),
        )
    };
    if owner.is_null() {
        return Err(io::Error::last_os_error());
    }
    let result = copy_to(owner, text);
    unsafe {
        DestroyWindow(owner);
    }
    result
}

fn copy_to(owner: HWND, text: &str) -> io::Result<()> {
    let format = register_format(OWN_WRITE_FORMAT)?;
    let text = wide(text);
    let mut marker = Transfer::new(&1_u32.to_le_bytes())?;
    let mut unicode =
        Transfer::new(unsafe { std::slice::from_raw_parts(text.as_ptr().cast(), text.len() * 2) })?;
    let _clipboard = Clipboard::open(owner)?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    marker.publish(format)?;
    unicode.publish(UNICODE_TEXT)
}

struct Transfer(HANDLE);
impl Transfer {
    fn new(bytes: &[u8]) -> io::Result<Self> {
        let memory = Self(unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) });
        if memory.0.is_null() {
            return Err(io::Error::last_os_error());
        }
        let address = unsafe { GlobalLock(memory.0) }.cast::<u8>();
        if address.is_null() {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            copy_nonoverlapping(bytes.as_ptr(), address, bytes.len());
            GlobalUnlock(memory.0);
        }
        Ok(memory)
    }
    fn publish(&mut self, format: u32) -> io::Result<()> {
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        self.0 = null_mut();
        Ok(())
    }
}
impl Drop for Transfer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}

pub fn paste_to(target: Option<Target>) -> bool {
    let Some(target) = target else { return false };
    let original_pid = target.pid;
    let target = target.window as HWND;
    let ours = instance::own_window();
    let mut target_pid = 0;
    unsafe {
        GetWindowThreadProcessId(target, &mut target_pid);
    }
    if ours.is_null()
        || target_pid == 0
        || target_pid != original_pid
        || target_pid == std::process::id()
    {
        return false;
    }
    unsafe {
        ShowWindow(ours, SW_HIDE);
        SetForegroundWindow(target);
    }
    for _ in 0..8 {
        if unsafe { GetForegroundWindow() } == target {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if unsafe { GetForegroundWindow() } != target {
        unsafe {
            ShowWindow(ours, SW_SHOW);
        }
        return false;
    }
    // Browser controls may receive their focus restoration after the top-level HWND activates.
    thread::sleep(Duration::from_millis(75));
    if unsafe { GetForegroundWindow() } != target {
        tracing::warn!(target_pid, "auto-paste canceled after a foreground change");
        unsafe {
            ShowWindow(ours, SW_SHOW);
        }
        return false;
    }
    let keys = [
        key(VK_CONTROL, 0),
        key(b'V' as u16, 0),
        key(b'V' as u16, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32) };
    if sent != keys.len() as u32 {
        if sent != 0 {
            unsafe {
                SendInput(
                    1,
                    &key(VK_CONTROL, KEYEVENTF_KEYUP),
                    size_of::<INPUT>() as i32,
                );
            }
        }
        unsafe {
            ShowWindow(ours, SW_SHOW);
        }
        return false;
    }
    true
}

fn key(virtual_key: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: virtual_key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows_sys::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};

    /// Run only in the dedicated validation window station, never the user's clipboard.
    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn isolated_copy_round_trip() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let expected = "第一行 😀\r\nSecond line";
        copy(expected).unwrap();
        assert_clipboard(expected);
    }

    pub fn assert_clipboard(expected: &str) {
        let result = Clipboard::open(null_mut()).unwrap();
        let marker = register_format(OWN_WRITE_FORMAT).unwrap();
        assert_ne!(unsafe { IsClipboardFormatAvailable(marker) }, 0);
        let handle = unsafe { GetClipboardData(UNICODE_TEXT) };
        assert!(!handle.is_null());
        let ptr = unsafe { GlobalLock(handle) }.cast::<u16>();
        assert!(!ptr.is_null());
        let read = unsafe { std::slice::from_raw_parts(ptr, expected.encode_utf16().count() + 1) };
        assert_eq!(read, wide(expected));
        unsafe {
            GlobalUnlock(handle);
        }
        drop(result);
    }
}
