use crate::{
    config::{Config, Result},
    db::Database,
};
use eframe::egui::Context;
use std::{
    io,
    path::Path,
    ptr::{null, null_mut},
    slice,
    sync::mpsc::{self, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    System::{
        DataExchange::{
            AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner,
            GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
            RegisterClipboardFormatW, RemoveClipboardFormatListener,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Threading::{
            GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageW,
        GetWindowThreadProcessId, HWND_MESSAGE, KillTimer, MSG, PostThreadMessageW, SetTimer,
        TranslateMessage, WM_CLIPBOARDUPDATE, WM_QUIT, WM_TIMER,
    },
};

pub(crate) const UNICODE_TEXT: u32 = 13;
pub(crate) const OWN_WRITE_FORMAT: &str = "ClipRust.OwnClipboardWrite";
const RETRY_TIMER: usize = 1;
const RETRY_MS: &[u32] = &[30, 30, 30, 30, 30, 120, 250, 500, 1000];

#[derive(Default)]
struct Retry {
    pending: Option<u32>,
    attempts: usize,
}

impl Retry {
    fn begin(&mut self, current: u32, timer: bool) -> bool {
        if (timer && self.pending.is_none()) || (!timer && self.pending == Some(current)) {
            return false;
        }
        if self.pending.take() != Some(current) {
            self.attempts = 0;
        }
        true
    }

    fn delay(&mut self, sequence: u32) -> Option<u32> {
        let delay = *RETRY_MS.get(self.attempts)?;
        self.pending = Some(sequence);
        self.attempts += 1;
        Some(delay)
    }
}

#[test]
fn busy_retry_is_bounded_and_newer_copies_take_priority() {
    let mut retry = Retry::default();
    assert!(!retry.begin(10, true));
    assert!(retry.begin(10, false));
    assert_eq!(retry.delay(10), Some(30));
    assert!(!retry.begin(10, false));
    assert!(retry.begin(11, false));
    assert_eq!(retry.attempts, 0);
    let mut elapsed = 0;
    let mut first_available = None;
    while let Some(ms) = retry.delay(11) {
        elapsed += ms;
        if elapsed >= 420 && first_available.is_none() {
            first_available = Some(elapsed);
        }
        assert!(retry.begin(11, true));
    }
    assert_eq!(first_available, Some(520));
    assert_eq!(elapsed, 2020);
    assert!(!retry.begin(11, true));
    assert!(retry.begin(12, false));
    assert_eq!(retry.delay(12), Some(30));
}

fn capture_capacity(max_bytes: usize) -> usize {
    // Limit pending text payloads to 8 MiB, or one clip if the limit is higher.
    (8 * 1024 * 1024 / max_bytes.max(1)).clamp(1, 64)
}

struct Formats {
    excluded: u32,
    history: u32,
    own: u32,
    wps_sheet: u32,
}

impl Formats {
    fn new() -> io::Result<Self> {
        Ok(Self {
            excluded: register_format("ExcludeClipboardContentFromMonitorProcessing")?,
            history: register_format("CanIncludeInClipboardHistory")?,
            own: register_format(OWN_WRITE_FORMAT)?,
            wps_sheet: register_format("WPS Spreadsheets 6.0 Format")?,
        })
    }
}

pub fn register_format(name: &str) -> io::Result<u32> {
    let wide = wide(name);
    let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
    if format == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(format)
    }
}

struct Capture {
    text: String,
    source_app: String,
}

// Remember only a digest, never a second copy of the cell data. WPS appends
// a record terminator even when copying a single cell.
struct WpsCopy {
    at: Instant,
    digest: [u8; 32],
}

impl WpsCopy {
    fn new(text: &str, at: Instant) -> Self {
        use sha2::{Digest, Sha256};
        let value = text.strip_suffix("\r\n").unwrap_or(text);
        Self {
            at,
            digest: Sha256::digest(value).into(),
        }
    }

    fn recover<'a>(&self, text: &'a str, now: Instant) -> Option<&'a str> {
        use sha2::{Digest, Sha256};
        if now.duration_since(self.at) > Duration::from_secs(2) {
            return None;
        }
        let (line, value) = text.split_once('\n')?;
        let line = line.strip_suffix('\r').unwrap_or(line);
        let tag = line.strip_prefix('<').unwrap_or(line);
        let rest = tag
            .strip_prefix("table border=0 cellpadding=0 cellspacing=0 width=")?
            .strip_suffix('>')?;
        if !rest.starts_with(|c: char| c.is_ascii_digit())
            || rest.contains(['<', '>', '\r'])
            || value.trim().is_empty()
        {
            return None;
        }
        let cells = value.strip_suffix("\r\n").unwrap_or(value);
        (Sha256::digest(cells)[..] == self.digest).then_some(value)
    }
}

#[cfg(test)]
#[test]
fn wps_echo_requires_one_header_matching_cells_and_fresh_copy() {
    const HEADER: &str = "table border=0 cellpadding=0 cellspacing=0 width=85 style='width:64pt'>";
    let start = Instant::now();
    let copy = WpsCopy::new("1000\r\n", start);
    let sample = format!("{HEADER}\n1000");
    assert_eq!(
        copy.recover(&sample, start + Duration::from_millis(875)),
        Some("1000")
    );
    assert_eq!(
        copy.recover(&sample, start + Duration::from_secs(2)),
        Some("1000")
    );
    assert_eq!(
        copy.recover(&sample, start + Duration::from_millis(2001)),
        None
    );
    for text in [
        "1000",
        HEADER,
        "table\n1000",
        "<table>\n1000",
        &format!("{HEADER}\n1001"),
        &format!("{HEADER}\n1000 "),
        &format!("{HEADER}\n1000\n"),
        &format!("{HEADER}\n\n1000"),
        &format!("{HEADER}<td>\n1000"),
    ] {
        assert_eq!(copy.recover(text, start), None);
    }
    let cells = "甲\t😀\r\n乙\t 42 ";
    let copy = WpsCopy::new(cells, start);
    assert_eq!(
        copy.recover(&format!("<{HEADER}\r\n{cells}"), start),
        Some(cells)
    );
}

pub struct Monitor {
    thread_id: u32,
    listener: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
}

impl Monitor {
    pub fn start(
        config: &Config,
        repaint: Context,
        changes: crate::history::Feed,
    ) -> Result<Option<Self>> {
        if !config.listen_enabled {
            tracing::info!("clipboard listener disabled");
            return Ok(None);
        }
        let database = Database::open(&config.storage_dir)?;
        let max_bytes = config.max_text_kb as usize * 1024;
        let (send, receive) = mpsc::sync_channel::<Capture>(capture_capacity(max_bytes));
        let (ready, status) = mpsc::sync_channel(1);
        let ignore_blank = config.ignore_blank;
        let listener = thread::Builder::new()
            .name("cliprust-listener".into())
            .spawn(move || match Listener::new() {
                Ok(listener) => {
                    let id = unsafe { GetCurrentThreadId() };
                    if ready.send(Ok(id)).is_ok() {
                        listener.run(send, max_bytes, ignore_blank);
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })?;
        let thread_id = match status.recv().map_err(io::Error::other)? {
            Ok(id) => id,
            Err(error) => {
                let _ = listener.join();
                return Err(error.into());
            }
        };
        let mut monitor = Self {
            thread_id,
            listener: Some(listener),
            writer: None,
        };
        monitor.writer = Some(
            thread::Builder::new()
                .name("cliprust-clipboard-writer".into())
                .spawn(move || {
                    for capture in receive {
                        let order = changes.write_order();
                        match database.capture_row(&capture.text, &capture.source_app) {
                            Ok(row) => {
                                let published = changes.captured(row, &capture.text);
                                drop(order);
                                if published {
                                    crate::instance::wake_ui(&repaint);
                                }
                            }
                            Err(error) => {
                                tracing::error!(%error, "clipboard text could not be saved")
                            }
                        }
                    }
                })?,
        );
        tracing::info!("clipboard listener ready");
        Ok(Some(monitor))
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
        // When the listener exits its sender closes; drain already captured records.
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

struct Listener {
    hwnd: HWND,
    formats: Formats,
    initial_sequence: u32,
}

impl Listener {
    fn new() -> io::Result<Self> {
        let formats = Formats::new()?;
        let hwnd = unsafe {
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
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let initial_sequence = unsafe { GetClipboardSequenceNumber() };
        if unsafe { AddClipboardFormatListener(hwnd) } == 0 {
            let error = io::Error::last_os_error();
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(error);
        }
        Ok(Self {
            hwnd,
            formats,
            initial_sequence,
        })
    }

    fn run(&self, sender: SyncSender<Capture>, max_bytes: usize, ignore_blank: bool) {
        let mut sequence = self.initial_sequence;
        let mut retry = Retry::default();
        let mut wps = None;
        let mut message = MSG::default();
        loop {
            let rc = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
            if rc <= 0 {
                if rc < 0 {
                    tracing::error!(error = %io::Error::last_os_error(), "clipboard message loop failed");
                }
                break;
            }
            let timer = message.message == WM_TIMER && message.wParam == RETRY_TIMER;
            if message.hwnd == self.hwnd && (message.message == WM_CLIPBOARDUPDATE || timer) {
                // Never sleep in the message loop. A newer write supersedes the pending one.
                let current = unsafe { GetClipboardSequenceNumber() };
                let pending = retry.pending;
                if !retry.begin(current, timer) {
                    continue;
                }
                if pending.is_some() {
                    unsafe {
                        KillTimer(self.hwnd, RETRY_TIMER);
                    }
                    if pending != Some(current) {
                        wps = None;
                    }
                }
                if current == sequence {
                    continue;
                }
                if unsafe { OpenClipboard(self.hwnd) } == 0 {
                    let error = io::Error::last_os_error();
                    if let Some(delay) = retry.delay(current)
                        && unsafe { SetTimer(self.hwnd, RETRY_TIMER, delay, None) } != 0
                    {
                        continue;
                    }
                    retry.pending = None;
                    wps = None;
                    tracing::warn!(%error, attempts=retry.attempts, "clipboard was busy after retries");
                    continue;
                }
                let clipboard = Clipboard;
                if retry.attempts > 5 {
                    tracing::info!(
                        attempts = retry.attempts,
                        "clipboard lock recovered after extended retry"
                    );
                }
                if let Some(capture) =
                    self.capture(clipboard, &mut sequence, max_bytes, ignore_blank, &mut wps)
                    && sender.send(capture).is_err()
                {
                    break;
                }
            } else {
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }

    fn capture(
        &self,
        clipboard: Clipboard,
        previous: &mut u32,
        max_bytes: usize,
        ignore_blank: bool,
        wps: &mut Option<WpsCopy>,
    ) -> Option<Capture> {
        let active = process_for_window(unsafe { GetForegroundWindow() });
        let sequence = unsafe { GetClipboardSequenceNumber() };
        if sequence == *previous {
            return None;
        }
        *previous = sequence;
        // Only the very next distinct write can be a corrupted echo.
        let prior = wps.take();
        let now = Instant::now();
        let owner = process_for_window(unsafe { GetClipboardOwner() });
        let self_owned = owner == Some(std::process::id());
        if self_owned
            || available(self.formats.own)
            || !available(UNICODE_TEXT)
            || excluded(self.formats.excluded, self.formats.history)
        {
            return None;
        }
        let native_sheet = available(self.formats.wps_sheet);
        let text = read_text(max_bytes);
        // Rendering a delayed format can advance the clipboard sequence.
        *previous = unsafe { GetClipboardSequenceNumber() };
        drop(clipboard);
        let text = text?;
        if text.is_empty() || (ignore_blank && text.trim().is_empty()) {
            return None;
        }
        let writer = owner.and_then(executable_name);
        if native_sheet
            && writer.as_deref().is_some_and(|exe| {
                exe.eq_ignore_ascii_case("et.exe") || exe.eq_ignore_ascii_case("wps.exe")
            })
        {
            *wps = Some(WpsCopy::new(&text, now));
        } else if let Some(value) = prior
            .as_ref()
            .and_then(|p| p.recover(&text, Instant::now()))
        {
            // Recheck sequence and formats under the write lock. Never touch a
            // native/rich copy or send keystrokes. The original is already saved.
            match crate::paste::repair_wps_echo(self.hwnd, value, *previous) {
                Ok(()) => {
                    tracing::info!(writer = ?writer, "repaired WPS plain-text table echo");
                    crate::diagnostics::event("wps_plain_echo_repaired");
                    return None;
                }
                Err(error) => tracing::debug!(%error, "WPS echo left intact"),
            }
        }
        let source_app = writer
            .or_else(|| active.and_then(executable_name))
            .unwrap_or_default();
        Some(Capture { text, source_app })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            RemoveClipboardFormatListener(self.hwnd);
            DestroyWindow(self.hwnd);
        }
    }
}

pub(crate) struct Clipboard;
impl Clipboard {
    pub(crate) fn open(window: HWND) -> io::Result<Self> {
        // One initial attempt and up to five 30 ms retries.
        for attempt in 0..=5 {
            if unsafe { OpenClipboard(window) } != 0 {
                return Ok(Self);
            }
            if attempt < 5 {
                thread::sleep(Duration::from_millis(30));
            }
        }
        Err(io::Error::last_os_error())
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

fn available(format: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

struct ClipboardMemory {
    handle: HANDLE,
    address: *const u8,
    bytes: usize,
}
impl ClipboardMemory {
    fn lock(format: u32) -> Option<Self> {
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return None;
        }
        let bytes = unsafe { GlobalSize(handle) };
        if bytes == 0 {
            return None;
        }
        let address = unsafe { GlobalLock(handle) }.cast::<u8>();
        if address.is_null() {
            return None;
        }
        Some(Self {
            handle,
            address,
            bytes,
        })
    }
}
impl Drop for ClipboardMemory {
    fn drop(&mut self) {
        unsafe {
            GlobalUnlock(self.handle);
        }
    }
}

// Called only while the clipboard is open, before reading or rewriting text.
pub(crate) fn privacy_excluded() -> io::Result<bool> {
    Ok(excluded(
        register_format("ExcludeClipboardContentFromMonitorProcessing")?,
        register_format("CanIncludeInClipboardHistory")?,
    ))
}

fn excluded(exclude: u32, history: u32) -> bool {
    available(exclude) || (available(history) && history_opt_out(history))
}

fn history_opt_out(format: u32) -> bool {
    let Some(memory) = ClipboardMemory::lock(format) else {
        return true;
    };
    if memory.bytes < 4 {
        return true;
    }
    // The Windows clipboard privacy marker is an unaligned little-endian DWORD.
    unsafe { memory.address.cast::<u32>().read_unaligned() == 0 }
}

pub(crate) fn read_text(max_bytes: usize) -> Option<String> {
    let memory = ClipboardMemory::lock(UNICODE_TEXT)?;
    let len = (memory.bytes / 2).min(max_bytes.saturating_add(1));
    let units = unsafe { slice::from_raw_parts(memory.address.cast::<u16>(), len) };
    decode_clipboard_text(units, max_bytes)
}

fn decode_clipboard_text(units: &[u16], max_bytes: usize) -> Option<String> {
    let end = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    if end > max_bytes {
        return None;
    }
    let text = String::from_utf16_lossy(&units[..end]);
    (text.len() <= max_bytes).then_some(text)
}

#[cfg(test)]
#[test]
fn clipboard_text_decodes_without_nul_but_stops_at_terminator_when_present() {
    assert_eq!(decode_clipboard_text(&[65; 1025], 1024), None);
    assert_eq!(capture_capacity(1024), 64);
    assert_eq!(capture_capacity(1024 * 1024), 8);
    assert_eq!(capture_capacity(10 * 1024 * 1024), 1);
    let units: Vec<u16> = "中文😀".encode_utf16().collect();
    assert_eq!(decode_clipboard_text(&units, 10).as_deref(), Some("中文😀"));
    assert_eq!(decode_clipboard_text(&units, 9), None);
    let padded: Vec<u16> = units.into_iter().chain([0, 0xcd, 0xcd]).collect();
    assert_eq!(
        decode_clipboard_text(&padded, 10).as_deref(),
        Some("中文😀")
    );
}

#[cfg(test)]
#[test]
#[ignore = "requires the isolated clipboard fixture"]
fn busy_clipboard_is_captured_once_after_unlock() {
    assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
    let (send, receive) = mpsc::sync_channel(2);
    let (ready, id) = mpsc::channel();
    let (start, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let listener = Listener::new().unwrap();
        ready.send(unsafe { GetCurrentThreadId() }).unwrap();
        wait.recv().unwrap();
        listener.run(send, 1024, true);
    });
    let tid = id.recv().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "paste::tests::external_copy_child"])
        .env("CLIPRUST_COPY_FIXTURE_TEXT", "retry sample")
        .status()
        .unwrap();
    assert!(status.success());
    let lock = Clipboard::open(null_mut()).unwrap();
    start.send(()).unwrap();
    thread::sleep(Duration::from_millis(420));
    drop(lock);
    let result = receive.recv_timeout(Duration::from_secs(3));
    let duplicate = receive.recv_timeout(Duration::from_millis(150));
    unsafe {
        PostThreadMessageW(tid, WM_QUIT, 0, 0);
    }
    worker.join().unwrap();
    assert_eq!(result.unwrap().text, "retry sample");
    assert!(matches!(duplicate, Err(mpsc::RecvTimeoutError::Timeout)));
}

fn process_for_window(window: HWND) -> Option<u32> {
    if window.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
    }
    (pid != 0).then_some(pid)
}

pub(crate) fn executable_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = [0_u16; 1024];
    let mut len = buffer.len() as u32;
    let result = unsafe {
        let result = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        result
    };
    if result == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}
