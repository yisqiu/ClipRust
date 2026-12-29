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
            VK_MENU, VK_RETURN, VK_RWIN, VK_SHIFT,
        },
        WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy)]
pub struct Target {
    window: isize,
    focus: isize,
    pid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteWarning {
    Elevated,
    AccessDenied,
}

fn elevated(pid: u32) -> io::Result<bool> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // Query only, without attaching to the target or changing either token.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut token = null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let err = io::Error::last_os_error();
        CloseHandle(process);
        if opened == 0 {
            return Err(err);
        }
        let mut value = TOKEN_ELEVATION::default();
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut value).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let err = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            Err(err)
        } else {
            Ok(value.TokenIsElevated != 0)
        }
    }
}

fn classify(own: Option<bool>, remote: io::Result<bool>) -> Option<PasteWarning> {
    match (own, remote) {
        (Some(false), Ok(true)) => Some(PasteWarning::Elevated),
        (Some(false), Err(e)) if e.kind() == io::ErrorKind::PermissionDenied => {
            Some(PasteWarning::AccessDenied)
        }
        _ => None,
    }
}

#[test]
fn permission_warnings_distinguish_denial_from_elevation() {
    let own = elevated(std::process::id()).unwrap();
    assert_eq!(classify(Some(own), Ok(own)), None);
    assert_eq!(
        classify(Some(false), Ok(true)),
        Some(PasteWarning::Elevated)
    );
    assert_eq!(
        classify(Some(false), Err(io::Error::from_raw_os_error(5))),
        Some(PasteWarning::AccessDenied)
    );
    assert_eq!(
        classify(Some(false), Err(io::Error::from_raw_os_error(87))),
        None
    );
    assert_eq!(classify(Some(true), Ok(false)), None);
}

fn own_elevation() -> Option<bool> {
    static OWN: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *OWN.get_or_init(|| elevated(std::process::id()).ok())
}
pub fn is_admin() -> bool {
    own_elevation() == Some(true)
}

impl Target {
    pub fn warning(self) -> Option<PasteWarning> {
        let own = own_elevation();
        let warning = classify(own, elevated(self.pid));
        if let Some(kind) = warning {
            crate::diagnostics::event(&format!(
                "paste_permission pid={} warning={kind:?}",
                self.pid
            ));
        }
        warning
    }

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
        focus: focus_for(window),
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
    owner: isize,
    format: u32,
    token: u64,
    sequence: u32,
}

impl WriteMarker {
    fn committed_sequence(&self) -> io::Result<Option<u32>> {
        let _clipboard = Clipboard::open(null_mut())?;
        if clipboard_sequence() != self.sequence
            || unsafe { GetClipboardOwner() } as isize != self.owner
        {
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
        owner: owner as isize,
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

// Store only handles and timing, never clipboard text or window titles.
fn focus_for(window: HWND) -> isize {
    let mut g = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(0, &mut g) } != 0 && g.hwndActive == window {
        g.hwndFocus as isize
    } else {
        0
    }
}

pub struct HistoryJob {
    target: Target,
    write: WriteMarker,
    started: Instant,
    ours: isize,
    trigger: &'static str,
    pinned: bool,
}

impl HistoryJob {
    pub fn begin(
        target: Option<Target>,
        pinned: bool,
        write: WriteMarker,
        trigger: &'static str,
    ) -> Option<Self> {
        let Some(target) = target else {
            crate::diagnostics::event(&format!("history_paste trigger={trigger} result=no_target"));
            return None;
        };
        let ours = instance::own_window();
        let foreground = unsafe { GetForegroundWindow() };
        let hwnd = target.window as HWND;
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        let reason = if ours.is_null() || pid == 0 || pid != target.pid || pid == std::process::id()
        {
            "invalid_target"
        } else if foreground != ours && foreground != hwnd {
            "foreground_changed"
        } else {
            "begin"
        };
        crate::diagnostics::event(&format!(
            "history_paste trigger={trigger} pid={} pinned={pinned} focus_known={} result={reason}",
            target.pid,
            target.focus != 0
        ));
        if reason != "begin" {
            return None;
        }
        let started = Instant::now();
        unsafe {
            if !pinned {
                ShowWindow(ours, SW_HIDE);
            }
            // Restore the target's own input queue; never attach to another process.
            if foreground == ours
                && (GetForegroundWindow() == ours || GetForegroundWindow().is_null())
            {
                SetForegroundWindow(hwnd);
            }
        }
        Some(Self {
            target,
            write,
            started,
            ours: ours as isize,
            trigger,
            pinned,
        })
    }

    fn sample(&self) -> Sample {
        let front = unsafe { GetForegroundWindow() };
        let active = self.target.is_foreground();
        let held = [
            VK_CONTROL,
            VK_SHIFT,
            VK_MENU,
            VK_LWIN,
            VK_RWIN,
            b'V' as u16,
            VK_RETURN,
        ]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(key as i32) } < 0);
        Sample {
            active,
            other: !front.is_null()
                && front as isize != self.ours
                && front as isize != self.target.window,
            focus: focus_for(self.target.window as HWND),
            held,
            current: self.write.sequence == clipboard_sequence()
                && (self.pinned || !instance::is_own_window_visible()),
        }
    }

    pub fn run(self) {
        let mut sent = 0;
        let mut error = 0;
        let app = crate::monitor::executable_name(self.target.pid).unwrap_or_default();
        let profile = Profile::for_app(&app);
        let mut gate = Gate {
            profile,
            ..Default::default()
        };
        let reason = loop {
            let sample = self.sample();
            match gate.check(
                self.target.focus,
                sample,
                self.started.elapsed().as_millis(),
            ) {
                Step::Stop(why) => break why,
                Step::Wait => {
                    thread::sleep(Duration::from_millis(10));
                    continue;
                }
                Step::Ready => {}
            }
            // OpenClipboard may wait. Validate again after releasing it. No blind retries.
            match self.write.committed_sequence() {
                Ok(Some(_)) => (),
                Ok(None) => break "clipboard_replaced",
                Err(_) => break "clipboard_busy",
            }
            match gate.check(
                self.target.focus,
                self.sample(),
                self.started.elapsed().as_millis(),
            ) {
                Step::Stop(why) => break why,
                Step::Wait => continue,
                Step::Ready => {}
            }
            (sent, error) = inject_ctrl_v();
            break if sent == 4 {
                "input_sent"
            } else {
                "send_failed"
            };
        };

        crate::diagnostics::event(&format!(
            "history_paste trigger={} pid={} app={app:?} profile={profile:?} elapsed_ms={} waited_keys={} waited_focus={} sent={sent}/4 win32={error} result={reason}",
            self.trigger,
            self.target.pid,
            self.started.elapsed().as_millis(),
            gate.keys,
            gate.focus
        ));
    }
}

#[derive(Clone, Copy)]
struct Sample {
    active: bool,
    other: bool,
    focus: isize,
    held: bool,
    current: bool,
}
// Keep a single Ctrl+V for supported terminals, including CC Desk Tunnel.
// Wait for the renderer/editor to settle; never retry an unacknowledged paste.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Profile {
    #[default]
    Standard,
    Terminal,
    Browser,
    Wps,
}
impl Profile {
    fn for_app(app: &str) -> Self {
        match app.to_ascii_lowercase().as_str() {
            "cc desk tunnel.exe" | "windowsterminal.exe" | "conhost.exe" | "wezterm-gui.exe" => {
                Self::Terminal
            }
            "chrome.exe" | "msedge.exe" | "firefox.exe" => Self::Browser,
            "et.exe" | "wps.exe" | "wpp.exe" => Self::Wps,
            _ => Self::Standard,
        }
    }
    fn settle_ms(self) -> u128 {
        match self {
            Self::Standard => 30,
            Self::Browser => 50,
            Self::Wps => 80,
            Self::Terminal => 90,
        }
    }
}

#[derive(Default)]
struct Gate {
    profile: Profile,
    stable: Option<(isize, u128)>,
    keys: bool,
    focus: bool,
}
#[derive(Debug, PartialEq)]
enum Step {
    Stop(&'static str),
    Wait,
    Ready,
}
impl Gate {
    fn check(&mut self, original: isize, s: Sample, ms: u128) -> Step {
        if !s.current {
            return Step::Stop("clipboard_changed_or_reopened");
        }
        if s.other {
            return Step::Stop("foreground_changed");
        }
        let wrong_focus = !s.active || s.focus == 0 || (original != 0 && original != s.focus);
        self.keys |= s.held;
        self.focus |= wrong_focus;
        if ms >= 1500 {
            return Step::Stop(if s.held {
                "modifiers_timeout"
            } else {
                "target_timeout"
            });
        }
        if wrong_focus || s.held {
            self.stable = None;
            if wrong_focus && ms >= 600 {
                return Step::Stop(if !s.active {
                    "foreground_timeout"
                } else {
                    "focus_timeout"
                });
            }
            return Step::Wait;
        }
        match self.stable {
            Some((f, t)) if f == s.focus && ms >= t + self.profile.settle_ms() => Step::Ready,
            Some((f, _)) if f == s.focus => Step::Wait,
            _ => {
                self.stable = Some((s.focus, ms));
                Step::Wait
            }
        }
    }
}
#[cfg(test)]
mod guard_tests {
    use super::*;
    const OK: Sample = Sample {
        active: true,
        other: false,
        focus: 21,
        held: false,
        current: true,
    };
    #[test]
    fn target_specific_waits_recheck_focus_and_clipboard() {
        for (app, delay) in [
            ("CC Desk Tunnel.exe", 90),
            ("WindowsTerminal.exe", 90),
            ("Chrome.exe", 50),
            ("ET.EXE", 80),
            ("unknown", 30),
        ] {
            let mut g = Gate {
                profile: Profile::for_app(app),
                ..Default::default()
            };
            assert_eq!(g.check(21, OK, 0), Step::Wait);
            assert_eq!(g.check(21, OK, delay - 1), Step::Wait);
            assert_eq!(g.check(21, OK, delay), Step::Ready);
            assert_eq!(
                g.check(21, Sample { other: true, ..OK }, delay + 1),
                Step::Stop("foreground_changed")
            );
            assert_eq!(
                g.check(
                    21,
                    Sample {
                        current: false,
                        ..OK
                    },
                    delay + 2
                ),
                Step::Stop("clipboard_changed_or_reopened")
            );
        }
    }
    #[test]
    fn slow_focus_and_held_modifiers_delay_injection() {
        let mut g = Gate::default();
        assert_eq!(
            g.check(
                21,
                Sample {
                    active: false,
                    ..OK
                },
                125
            ),
            Step::Wait
        );
        assert_eq!(g.check(21, Sample { focus: 0, ..OK }, 160), Step::Wait);
        assert_eq!(g.check(21, Sample { held: true, ..OK }, 230), Step::Wait);
        assert_eq!(g.check(21, OK, 270), Step::Wait);
        assert_eq!(g.check(21, OK, 300), Step::Ready);
        assert!(g.keys && g.focus);
    }
    #[test]
    fn changed_target_and_clipboard_cancel_even_when_ready() {
        for (s, reason) in [
            (Sample { other: true, ..OK }, "foreground_changed"),
            (
                Sample {
                    current: false,
                    ..OK
                },
                "clipboard_changed_or_reopened",
            ),
        ] {
            let mut g = Gate::default();
            g.check(21, OK, 0);
            assert_eq!(g.check(21, OK, 40), Step::Ready);
            assert_eq!(g.check(21, s, 41), Step::Stop(reason));
        }
    }
    #[test]
    fn no_paste_into_wrong_edit_or_with_stuck_keys() {
        let mut g = Gate::default();
        assert_eq!(g.check(22, OK, 600), Step::Stop("focus_timeout"));
        assert_eq!(
            g.check(21, Sample { held: true, ..OK }, 1500),
            Step::Stop("modifiers_timeout")
        );
        assert_eq!(
            g.check(
                21,
                Sample {
                    active: false,
                    ..OK
                },
                610
            ),
            Step::Stop("foreground_timeout")
        );
    }
    #[test]
    fn dynamic_focus_must_stabilize() {
        let mut g = Gate::default();
        assert_eq!(g.check(0, OK, 0), Step::Wait);
        let changed = Sample { focus: 22, ..OK };
        assert_eq!(g.check(0, changed, 40), Step::Wait);
        assert_eq!(g.check(0, changed, 65), Step::Wait);
        assert_eq!(g.check(0, changed, 71), Step::Ready);
    }
}

fn send_ctrl_v() -> bool {
    inject_ctrl_v().0 == 4
}
fn inject_ctrl_v() -> (u32, i32) {
    let keys = [
        key(VK_CONTROL, 0),
        key(b'V' as u16, 0),
        key(b'V' as u16, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32) };
    if sent != keys.len() as u32 {
        let err = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or_default();
        if sent != 0 {
            unsafe {
                SendInput(
                    1,
                    &key(VK_CONTROL, KEYEVENTF_KEYUP),
                    size_of::<INPUT>() as i32,
                );
            }
        }
        return (sent, err);
    }
    (sent, 0)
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
        marker.owner = 0;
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
