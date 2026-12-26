use crate::{
    instance,
    monitor::{Clipboard, OWN_WRITE_FORMAT, UNICODE_TEXT, register_format},
};
use std::{
    io,
    mem::size_of,
    ptr::{copy_nonoverlapping, null_mut},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::GlobalFree,
    Foundation::{HANDLE, HWND},
    System::{
        DataExchange::{
            EmptyClipboard, GetClipboardData, GetClipboardOwner, GetClipboardSequenceNumber,
            SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
            KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VK_CONTROL, VK_LWIN,
            VK_MENU, VK_RWIN, VK_SHIFT,
        },
        WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy)]
pub struct Target {
    window: isize,
    pid: u32,
}

impl Target {
    fn is_foreground(self) -> bool {
        let window = self.window as HWND;
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        pid != 0 && pid == self.pid && unsafe { GetForegroundWindow() } == window
    }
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

pub fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub(crate) fn copy(text: &str) -> io::Result<WriteMarker> {
    write_plain(text, None)
}

fn clipboard_owner() -> io::Result<HWND> {
    // Reuse the UI HWND: its Win32 message pump remains live when hidden,
    // including when monitoring is disabled. The paste worker need not own a window.
    let owner = instance::own_window();
    if !owner.is_null() {
        return Ok(owner);
    }
    #[cfg(test)]
    if std::env::var("CLIPRUST_ISOLATED_TEST").as_deref() == Ok("1") {
        return test_clipboard_owner();
    }
    Err(io::Error::other(
        "ClipRust clipboard owner is not available",
    ))
}

#[cfg(test)]
fn test_clipboard_owner() -> io::Result<HWND> {
    thread_local! {
        static OWNER: std::cell::Cell<HWND> = const { std::cell::Cell::new(null_mut()) };
    }
    OWNER.with(|slot| {
        let cached = slot.get();
        if !cached.is_null() && unsafe { IsWindow(cached) } != 0 {
            return Ok(cached);
        }
        let owner = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                std::ptr::null(),
            )
        };
        if owner.is_null() {
            return Err(io::Error::last_os_error());
        }
        slot.set(owner);
        Ok(owner)
    })
}

fn write_plain(text: &str, sequence: Option<u32>) -> io::Result<WriteMarker> {
    copy_to(clipboard_owner()?, text, sequence, false)
}

pub(crate) fn repair_wps_echo(owner: HWND, text: &str, sequence: u32) -> io::Result<()> {
    copy_to(owner, text, Some(sequence), true).map(|_| ())
}

// Caller holds OpenClipboard. Reject unknown/private formats and enumeration
// errors rather than losing formatting or an application's privacy flags.
fn only_plain_text() -> bool {
    use windows_sys::Win32::System::DataExchange::{CountClipboardFormats, EnumClipboardFormats};
    let count = unsafe { CountClipboardFormats() };
    if !(1..=4).contains(&count) {
        return false;
    }
    let mut format = 0;
    let mut unicode = false;
    for _ in 0..count {
        format = unsafe { EnumClipboardFormats(format) };
        match format {
            UNICODE_TEXT => unicode = true,
            1 | 7 | 16 => (), // CF_TEXT, CF_OEMTEXT, CF_LOCALE
            _ => return false,
        }
    }
    unicode
}

pub(crate) struct WriteMarker {
    owner: HWND,
    format: u32,
    token: u64,
    sequence: u32,
}

impl WriteMarker {
    fn committed_sequence(&self) -> io::Result<Option<u32>> {
        let _clipboard = Clipboard::open(null_mut())?;
        if clipboard_sequence() != self.sequence || unsafe { GetClipboardOwner() } != self.owner {
            return Ok(None);
        }
        let handle = unsafe { GetClipboardData(self.format) };
        if handle.is_null() || unsafe { GlobalSize(handle) } < size_of::<u64>() {
            return Ok(None);
        }
        let address = unsafe { GlobalLock(handle) }.cast::<[u8; 8]>();
        if address.is_null() {
            return Err(io::Error::last_os_error());
        }
        // The locked clipboard owns the handle; we only read the checked eight bytes.
        let token = u64::from_le_bytes(unsafe { address.read_unaligned() });
        unsafe {
            GlobalUnlock(handle);
        }
        Ok((token == self.token && clipboard_sequence() == self.sequence).then_some(self.sequence))
    }
}

fn copy_to(
    owner: HWND,
    text: &str,
    sequence: Option<u32>,
    repair: bool,
) -> io::Result<WriteMarker> {
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    let format = register_format(OWN_WRITE_FORMAT)?;
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let mut marker = Transfer::new(&token.to_le_bytes())?;
    let mut unicode = Transfer::unicode(text)?;
    let clipboard = Clipboard::open(owner)?;
    if sequence.is_some_and(|n| clipboard_sequence() != n) {
        return Err(io::Error::other("Clipboard changed before plain paste"));
    }
    if repair && !only_plain_text() {
        return Err(io::Error::other("Clipboard contains additional formats"));
    }
    if unsafe { EmptyClipboard() } == 0 {
        return Err(io::Error::last_os_error());
    }
    unicode.publish(UNICODE_TEXT)?;
    marker.publish(format)?;
    // CloseClipboard commits the write and can advance the sequence.
    drop(clipboard);
    Ok(WriteMarker {
        owner,
        format,
        token,
        sequence: clipboard_sequence(),
    })
}

struct Transfer(HANDLE);
impl Transfer {
    fn new(bytes: &[u8]) -> io::Result<Self> {
        Self::allocate(bytes.len(), |address| unsafe {
            copy_nonoverlapping(bytes.as_ptr(), address, bytes.len());
        })
    }

    fn unicode(text: &str) -> io::Result<Self> {
        let units = if text.is_ascii() {
            text.len()
        } else {
            text.encode_utf16().count()
        };
        let bytes = units
            .checked_add(1)
            .and_then(|n| n.checked_mul(size_of::<u16>()))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "Clipboard text too large")
            })?;
        Self::allocate(bytes, |address| {
            let destination = address.cast::<u16>();
            // GlobalLock supplies an aligned buffer sized for this encoding and its NUL.
            for (index, unit) in text.encode_utf16().chain([0]).enumerate() {
                unsafe { destination.add(index).write(unit) };
            }
        })
    }

    fn allocate(bytes: usize, initialize: impl FnOnce(*mut u8)) -> io::Result<Self> {
        let memory = Self(unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) });
        if memory.0.is_null() {
            return Err(io::Error::last_os_error());
        }
        let address = unsafe { GlobalLock(memory.0) }.cast::<u8>();
        if address.is_null() {
            return Err(io::Error::last_os_error());
        }
        initialize(address);
        unsafe { GlobalUnlock(memory.0) };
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

/// Convert the current clipboard to text without changing the foreground window.
pub fn paste_plain(trigger: u16, target: Target, trigger_sequence: u32) {
    crate::diagnostics::event("hotkey_plain_paste");
    // Do not inject Ctrl+V while the user's original Shift/Alt/Win is down.
    let held = || {
        [
            VK_CONTROL,
            VK_SHIFT,
            VK_MENU,
            VK_LWIN,
            VK_RWIN,
            trigger,
            b'V' as u16,
        ]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key)) } < 0)
    };
    let start = Instant::now();
    let mut warned = false;
    while held() && target.is_foreground() {
        let elapsed = start.elapsed();
        if elapsed >= Duration::from_millis(1500) && !warned {
            warned = true;
            tracing::warn!("plain paste waiting for delayed shortcut release");
            crate::diagnostics::event("plain_paste_release_delayed");
        }
        // Brief worker-only grace period for long presses. Never inject while modifiers are held.
        if elapsed >= Duration::from_secs(4) {
            crate::diagnostics::event("plain_paste_release_timeout");
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if !target.is_foreground() {
        crate::diagnostics::event("plain_paste_target_changed");
        return;
    }
    let (text, sequence) = match read_plain_snapshot(trigger_sequence) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => {
            crate::diagnostics::event("plain_paste_clipboard_changed_empty_or_excluded");
            return;
        }
        Err(error) => {
            tracing::debug!(%error, "plain paste could not open clipboard");
            return;
        }
    };
    if !target.is_foreground() {
        crate::diagnostics::event("plain_paste_target_changed");
        return;
    }
    let write = match write_plain(&text, Some(sequence)) {
        Ok(write) => write,
        Err(error) => {
            tracing::debug!(%error, "plain paste clipboard conversion skipped");
            crate::diagnostics::event("plain_paste_conversion_skipped");
            return;
        }
    };
    drop(text);
    // Let the foreground input queue finish consuming the original hotkey releases.
    thread::sleep(Duration::from_millis(50));
    // Verify this exact write after the clipboard transaction has closed.
    let converted_sequence = match write.committed_sequence() {
        Ok(sequence) => sequence,
        Err(error) => {
            tracing::debug!(%error, "plain paste could not verify clipboard write");
            crate::diagnostics::event("plain_paste_clipboard_verification_failed");
            return;
        }
    };
    let event = if !target.is_foreground() {
        "plain_paste_target_changed"
    } else if converted_sequence != Some(clipboard_sequence()) {
        "plain_paste_clipboard_changed_after_conversion"
    } else if held() {
        "plain_paste_modifiers_reengaged"
    } else if send_ctrl_v() {
        "plain_paste_sent"
    } else {
        tracing::warn!("plain paste input injection failed");
        "plain_paste_send_failed"
    };
    crate::diagnostics::event(event);
}
fn read_plain_snapshot(trigger_sequence: u32) -> io::Result<Option<(String, u32)>> {
    let _clipboard = Clipboard::open(null_mut())?;
    if clipboard_sequence() != trigger_sequence || crate::monitor::privacy_excluded()? {
        return Ok(None);
    }
    // Delayed rendering can advance the sequence without a new user copy.
    Ok(crate::monitor::read_text(10 * 1024 * 1024)
        .filter(|text| !text.is_empty())
        .map(|text| (text, clipboard_sequence())))
}

pub(crate) fn paste_to(target: Option<Target>, keep_open: bool, write: &WriteMarker) -> bool {
    let Some(destination) = target else {
        return false;
    };
    let original_pid = destination.pid;
    let target = destination.window as HWND;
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
    let foreground = unsafe { GetForegroundWindow() };
    if foreground != target && foreground != ours {
        return false;
    }
    unsafe {
        if !keep_open {
            ShowWindow(ours, SW_HIDE);
        }
        if foreground == ours {
            SetForegroundWindow(target);
        }
    }
    for _ in 0..8 {
        if unsafe { GetForegroundWindow() } == target {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if unsafe { GetForegroundWindow() } != target {
        if !keep_open {
            instance::reveal_own_window();
        }
        return false;
    }
    // Browser controls may receive their focus restoration after the top-level HWND activates.
    thread::sleep(Duration::from_millis(75));
    // Clipboard verification can wait for another reader. Recheck the destination
    // HWND, its PID and the sequence after the lock has been released.
    let verified = write.committed_sequence();
    if !destination.is_foreground() {
        tracing::warn!(target_pid, "auto-paste canceled after a foreground change");
    } else if !matches!(verified, Ok(Some(sequence)) if sequence == clipboard_sequence()) {
        tracing::warn!(
            target_pid,
            "auto-paste canceled: clipboard changed or unavailable"
        );
    } else if send_ctrl_v() {
        return true;
    }
    if !keep_open {
        instance::reveal_own_window();
    }
    false
}

fn send_ctrl_v() -> bool {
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
        return false;
    }
    true
}

fn key(virtual_key: u16, flags: u32) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(u32::from(virtual_key), MAPVK_VK_TO_VSC) } as u16;
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: if scan == 0 { virtual_key } else { 0 },
                wScan: scan,
                dwFlags: flags | if scan == 0 { 0 } else { KEYEVENTF_SCANCODE },
                ..Default::default()
            },
        },
    }
}
#[cfg(test)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ptr::null;
    use windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable;

    #[test]
    fn unicode_transfer_writes_exact_utf16_and_terminator() {
        for text in ["", "ASCII", "中英 A😀\r\n末", "embedded\0null"] {
            let expected = wide(text);
            let transfer = Transfer::unicode(text).unwrap();
            assert!(unsafe { GlobalSize(transfer.0) } >= expected.len() * size_of::<u16>());
            let address = unsafe { GlobalLock(transfer.0) }.cast::<u16>();
            assert!(!address.is_null());
            let matches =
                unsafe { std::slice::from_raw_parts(address, expected.len()) } == expected;
            unsafe { GlobalUnlock(transfer.0) };
            assert!(matches);
        }
    }

    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn plain_paste_preserves_clipboard_privacy_flags() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let owner = test_clipboard_owner().unwrap();
        for name in [
            "ExcludeClipboardContentFromMonitorProcessing",
            "CanIncludeInClipboardHistory",
        ] {
            copy_external_fixture_text("private fixture").unwrap();
            let format = register_format(name).unwrap();
            {
                let _clipboard = Clipboard::open(owner).unwrap();
                Transfer::new(&[0; 4]).unwrap().publish(format).unwrap();
            }
            let sequence = clipboard_sequence();
            assert!(read_plain_snapshot(sequence).unwrap().is_none());
            assert_eq!(clipboard_sequence(), sequence);
            let _clipboard = Clipboard::open(null_mut()).unwrap();
            assert_ne!(unsafe { IsClipboardFormatAvailable(format) }, 0);
            assert!(crate::monitor::privacy_excluded().unwrap());
            assert_eq!(
                crate::monitor::read_text(1024).as_deref(),
                Some("private fixture")
            );
        }
    }

    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn history_paste_requires_matching_sequence_owner_and_token() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let mut marker = copy("history fixture").unwrap();
        let sequence = clipboard_sequence();
        assert_eq!(marker.committed_sequence().unwrap(), Some(sequence));
        marker.sequence = sequence.wrapping_sub(1);
        assert_eq!(marker.committed_sequence().unwrap(), None);
        marker.sequence = sequence;
        let owner = marker.owner;
        marker.owner = null_mut();
        assert_eq!(marker.committed_sequence().unwrap(), None);
        marker.owner = owner;
        marker.token ^= 1;
        assert_eq!(marker.committed_sequence().unwrap(), None);
        assert_eq!(clipboard_sequence(), sequence);
    }

    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn wps_repair_rejects_rich_private_and_replaced_clipboards() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let owner = test_clipboard_owner().unwrap();
        for name in [
            "HTML Format",
            "Rich Text Format",
            "WPS Spreadsheets 6.0 Format",
            "ExcludeClipboardContentFromMonitorProcessing",
            "CanIncludeInClipboardHistory",
        ] {
            copy_external_fixture_text("sample").unwrap();
            let format = register_format(name).unwrap();
            {
                let _clipboard = Clipboard::open(owner).unwrap();
                Transfer::new(&[0; 4]).unwrap().publish(format).unwrap();
            }
            let sequence = clipboard_sequence();
            assert!(repair_wps_echo(owner, "changed", sequence).is_err());
            assert_eq!(clipboard_sequence(), sequence);
            assert_ne!(unsafe { IsClipboardFormatAvailable(format) }, 0);
        }
        let stale = clipboard_sequence();
        copy_external_fixture_text("new copy").unwrap();
        assert!(repair_wps_echo(owner, "changed", stale).is_err());
        assert_eq!(
            read_plain_snapshot(clipboard_sequence())
                .unwrap()
                .unwrap()
                .0,
            "new copy"
        );
        repair_wps_echo(owner, "1000", clipboard_sequence()).unwrap();
        assert_clipboard("1000");
    }

    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn plain_paste_rejects_clipboard_changed_since_trigger() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        copy("selection when pressed").unwrap();
        let trigger_sequence = unsafe { GetClipboardSequenceNumber() };
        assert_eq!(
            read_plain_snapshot(trigger_sequence).unwrap().unwrap().0,
            "selection when pressed"
        );
        copy("new selection following shortcut").unwrap();
        assert_ne!(unsafe { GetClipboardSequenceNumber() }, trigger_sequence);
        assert!(read_plain_snapshot(trigger_sequence).unwrap().is_none());
    }

    /// Run only in the dedicated validation window station, never the user's clipboard.
    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn isolated_copy_round_trip() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let expected = "第一行 😀\r\nSecond line";
        copy(expected).unwrap();
        assert_clipboard(expected);
    }

    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn rich_clipboard_converts_to_plain_unicode_without_rtf() {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let expected = "Bold 中文 😀\r\nSecond line";
        copy(expected).unwrap();
        let rtf = register_format("Rich Text Format").unwrap();
        {
            let _clipboard = Clipboard::open(null_mut()).unwrap();
            Transfer::new(b"{\\rtf1\\ansi \\b Bold\\b0}\0")
                .unwrap()
                .publish(rtf)
                .unwrap();
            assert_ne!(unsafe { IsClipboardFormatAvailable(rtf) }, 0);
            assert_eq!(crate::monitor::read_text(1024).as_deref(), Some(expected));
        }
        // The shortcut observes the committed RTF write, after the owner closes it.
        let sequence = clipboard_sequence();
        let converted = write_plain(expected, Some(sequence)).unwrap();
        assert_eq!(
            converted.committed_sequence().unwrap(),
            Some(clipboard_sequence()),
            "unchanged clipboard must pass the paste guard after CloseClipboard"
        );
        assert_clipboard(expected);
        assert_eq!(unsafe { IsClipboardFormatAvailable(rtf) }, 0);
        copy("a later ClipRust write with the same owner").unwrap();
        assert_eq!(converted.committed_sequence().unwrap(), None);
        copy_external_fixture_text("a later external write").unwrap();
        assert_eq!(converted.committed_sequence().unwrap(), None);
    }
    #[test]
    #[ignore = "requires the isolated clipboard fixture"]
    fn native_clipboard_reuses_registered_owner() {
        use windows_sys::Win32::System::DataExchange::GetClipboardOwner;
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let owner = test_clipboard_owner().unwrap();
        instance::register_window(owner);
        copy("first write").unwrap();
        assert_eq!(unsafe { GetClipboardOwner() }, owner);
        copy("second write 中文😀").unwrap();
        assert_eq!(unsafe { GetClipboardOwner() }, owner);
        assert_clipboard("second write 中文😀");
        instance::unregister_window(owner);
    }

    #[test]
    #[ignore = "helper child for the isolated clipboard fixture"]
    fn external_copy_child() {
        if let Ok(text) = std::env::var("CLIPRUST_COPY_FIXTURE_TEXT") {
            copy_external_fixture_text(&text).unwrap();
        }
    }
    fn copy_external_fixture_text(text: &str) -> io::Result<()> {
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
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
        let result = (|| {
            let _clipboard = Clipboard::open(owner)?;
            if unsafe { EmptyClipboard() } == 0 {
                return Err(io::Error::last_os_error());
            }
            let units = wide(text);
            let bytes =
                unsafe { std::slice::from_raw_parts(units.as_ptr().cast(), units.len() * 2) };
            Transfer::new(bytes)?.publish(UNICODE_TEXT)
        })();
        unsafe {
            DestroyWindow(owner);
        }
        result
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
