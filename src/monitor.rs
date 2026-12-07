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
    sync::mpsc::{self, Sender},
    thread::{self, JoinHandle},
    time::Duration,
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
        GetWindowThreadProcessId, HWND_MESSAGE, MSG, PostThreadMessageW, TranslateMessage,
        WM_CLIPBOARDUPDATE, WM_QUIT,
    },
};

pub(crate) const UNICODE_TEXT: u32 = 13;
pub(crate) const OWN_WRITE_FORMAT: &str = "ClipRust.OwnClipboardWrite";

struct Formats {
    excluded: u32,
    history: u32,
    own: u32,
}

impl Formats {
    fn new() -> io::Result<Self> {
        Ok(Self {
            excluded: register_format("ExcludeClipboardContentFromMonitorProcessing")?,
            history: register_format("CanIncludeInClipboardHistory")?,
            own: register_format(OWN_WRITE_FORMAT)?,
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
        let (send, receive) = mpsc::channel::<Capture>();
        let (ready, status) = mpsc::sync_channel(1);
        let max_bytes = config.max_text_kb as usize * 1024;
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
        if unsafe { AddClipboardFormatListener(hwnd) } == 0 {
            let error = io::Error::last_os_error();
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(error);
        }
        Ok(Self { hwnd, formats })
    }

    fn run(&self, sender: Sender<Capture>, max_bytes: usize, ignore_blank: bool) {
        let mut sequence = unsafe { GetClipboardSequenceNumber() };
        let mut message = MSG::default();
        loop {
            let rc = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
            if rc <= 0 {
                if rc < 0 {
                    tracing::error!(error = %io::Error::last_os_error(), "clipboard message loop failed");
                }
                break;
            }
            if message.hwnd == self.hwnd && message.message == WM_CLIPBOARDUPDATE {
                if let Some(capture) = self.capture(&mut sequence, max_bytes, ignore_blank)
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

    fn capture(&self, previous: &mut u32, max_bytes: usize, ignore_blank: bool) -> Option<Capture> {
        if unsafe { GetClipboardSequenceNumber() } == *previous {
            return None;
        }
        let active = process_for_window(unsafe { GetForegroundWindow() });
        let clipboard = match Clipboard::open(self.hwnd) {
            Ok(clipboard) => clipboard,
            Err(error) => {
                tracing::warn!(%error, "clipboard was busy after retries");
                return None;
            }
        };
        let sequence = unsafe { GetClipboardSequenceNumber() };
        if sequence == *previous {
            return None;
        }
        *previous = sequence;
        let owner = process_for_window(unsafe { GetClipboardOwner() });
        let self_owned = owner == Some(std::process::id());
        let hidden = available(self.formats.excluded)
            || available(self.formats.own)
            || (available(self.formats.history) && history_opt_out(self.formats.history));
        if self_owned || hidden || !available(UNICODE_TEXT) {
            return None;
        }
        let text = read_text(max_bytes);
        // Rendering a delayed format can advance the clipboard sequence.
        *previous = unsafe { GetClipboardSequenceNumber() };
        drop(clipboard);
        let text = text?;
        if text.is_empty() || (ignore_blank && text.trim().is_empty()) {
            return None;
        }
        let source_app = active
            .and_then(executable_name)
            .or_else(|| owner.and_then(executable_name))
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
    let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..end]);
    (text.len() <= max_bytes).then_some(text)
}

#[cfg(test)]
#[test]
fn clipboard_text_decodes_without_nul_but_stops_at_terminator_when_present() {
    let units: Vec<u16> = "中文😀".encode_utf16().collect();
    assert_eq!(decode_clipboard_text(&units, 10).as_deref(), Some("中文😀"));
    assert_eq!(decode_clipboard_text(&units, 9), None);
    let padded: Vec<u16> = units.into_iter().chain([0, 0xcd, 0xcd]).collect();
    assert_eq!(decode_clipboard_text(&padded, 10).as_deref(), Some("中文😀"));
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

fn executable_name(pid: u32) -> Option<String> {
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
