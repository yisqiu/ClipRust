use crate::{
    config::{Config, Language},
    instance, paste,
    runtime::SharedConfig,
};
use eframe::egui::Context;
use std::{
    io,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromRect},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        HiDpi::{GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI},
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
            NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
        },
        WindowsAndMessaging::*,
    },
};

const NIN_KEYSELECT: u32 = NIN_SELECT + 1;
const TRAY_EVENT: u32 = WM_APP + 31;
const TRAY_REFRESH: u32 = WM_APP + 32;
const TRAY_DPI: u32 = WM_APP + 33;
const RETRY_TIMER: usize = 0x435254;
const RETRY_INTERVAL_MS: u32 = 2_000;
const RETRY_LIMIT: u8 = 30;
const UID: u32 = 1;
const SHOW: usize = 1;
const PAUSE: usize = 2;
const SETTINGS: usize = 3;
const EXIT: usize = 4;
const ADMIN: usize = 5;
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

pub enum Action {
    Show(Option<paste::Target>),
    MonitorChanged(bool),
    Settings,
    Quit,
}

struct MenuState {
    listening: AtomicBool,
    english: AtomicBool,
}

pub struct Tray {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    actions: Receiver<Action>,
    state: Arc<MenuState>,
}

impl Tray {
    pub fn start(config: &Config, ctx: Context, running: SharedConfig) -> io::Result<Self> {
        let state = Arc::new(MenuState {
            listening: AtomicBool::new(config.listen_enabled),
            english: AtomicBool::new(config.language == Language::English),
        });
        let state_thread = Arc::clone(&state);
        let (send, actions) = mpsc::channel();
        let (ready, result) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("cliprust-tray".into())
            .spawn(move || {
                let mut owner = match TrayWindow::new() {
                    Ok(owner) => owner,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                if ready.send(Ok(unsafe { GetCurrentThreadId() })).is_ok() {
                    owner.run(send, &state_thread, &ctx, running);
                }
            })?;
        let thread_id = match result.recv().map_err(io::Error::other)? {
            Ok(id) => id,
            Err(error) => {
                let _ = thread.join();
                return Err(error);
            }
        };
        Ok(Self {
            thread_id,
            thread: Some(thread),
            actions,
            state,
        })
    }
    pub fn actions(&self) -> Vec<Action> {
        self.actions.try_iter().collect()
    }
    pub fn sync(&self, config: &Config) {
        self.state
            .listening
            .store(config.listen_enabled, Ordering::Relaxed);
        self.state
            .english
            .store(config.language == Language::English, Ordering::Relaxed);
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct TrayWindow {
    hwnd: HWND,
    icon: HICON,
    icon_size: i32,
    retries_left: u8,
    installed: bool,
}

impl TrayWindow {
    fn new() -> io::Result<Self> {
        let class = wide("ClipRust.TrayMessageWindow");
        let module = unsafe { GetModuleHandleW(null()) };
        let created = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
        let _ = TASKBAR_CREATED.set(created);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                module,
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            hwnd,
            icon: null_mut(),
            icon_size: 0,
            retries_left: 0,
            installed: false,
        })
    }
    fn data(&self) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: TRAY_EVENT,
            hIcon: self.icon,
            ..Default::default()
        };
        let title = wide("ClipRust");
        data.szTip[..title.len()].copy_from_slice(&title);
        data
    }
    fn tray_dpi(&self) -> u32 {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: UID,
            ..Default::default()
        };
        let mut rect = RECT::default();
        if unsafe { Shell_NotifyIconGetRect(&id, &mut rect) } == 0 {
            let monitor = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
            let (mut x, mut y) = (0, 0);
            if !monitor.is_null()
                && unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } == 0
                && x > 0
            {
                return x;
            }
        }
        let taskbar = unsafe { FindWindowW(windows_sys::w!("Shell_TrayWnd"), null()) };
        let dpi = unsafe {
            GetDpiForWindow(if taskbar.is_null() {
                self.hwnd
            } else {
                taskbar
            })
        };
        if dpi == 0 { 96 } else { dpi }
    }

    fn reload_icon(&mut self) -> io::Result<bool> {
        let dpi = self.tray_dpi();
        let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.max(16);
        if self.icon_size == size {
            return Ok(false);
        }
        // Load the nearest embedded resource size to the tray's small-icon metric.
        let module = unsafe { GetModuleHandleW(null()) };
        let icon = unsafe {
            LoadImageW(
                module,
                std::ptr::without_provenance(1),
                IMAGE_ICON,
                size,
                size,
                0,
            )
        };
        if icon.is_null() {
            return Err(io::Error::last_os_error());
        }
        let old = std::mem::replace(&mut self.icon, icon);
        if !old.is_null() {
            unsafe {
                DestroyIcon(old);
            }
        }
        self.icon_size = size;
        tracing::info!(dpi, size, "notification area icon size updated");
        Ok(true)
    }

    fn install(&mut self) -> bool {
        if let Err(error) = self.reload_icon() {
            tracing::warn!(%error, "could not reload notification area icon");
            if self.icon.is_null() {
                return false;
            }
        }
        let mut data = self.data();
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
            return false;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
        self.installed = true;
        self.retries_left = 0;
        unsafe {
            KillTimer(self.hwnd, RETRY_TIMER);
        }
        crate::diagnostics::event("tray_icon_ready");
        true
    }

    fn restart_install(&mut self) {
        self.installed = false;
        self.retries_left = 0;
        unsafe {
            KillTimer(self.hwnd, RETRY_TIMER);
        }
        if !self.install() {
            if unsafe { SetTimer(self.hwnd, RETRY_TIMER, RETRY_INTERVAL_MS, None) } != 0 {
                self.retries_left = RETRY_LIMIT;
                crate::diagnostics::event("tray_icon_retry_scheduled");
            } else {
                tracing::warn!(error = %io::Error::last_os_error(), "could not schedule tray retry");
            }
        }
    }

    fn tick_retry(&mut self) {
        if self.retries_left == 0 {
            return;
        }
        self.retries_left -= 1;
        if !self.install() && self.retries_left == 0 {
            unsafe {
                KillTimer(self.hwnd, RETRY_TIMER);
            }
            tracing::warn!("notification area icon unavailable after 30 retries");
            crate::diagnostics::event("tray_icon_retry_exhausted");
        }
    }

    fn refresh_dpi(&mut self) {
        match self.reload_icon() {
            Ok(true) if self.installed => {
                if unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data()) } == 0 {
                    self.restart_install();
                }
            }
            Err(error) => tracing::warn!(%error, "could not refresh tray icon for DPI change"),
            _ => {}
        }
    }

    fn run(
        &mut self,
        send: Sender<Action>,
        state: &MenuState,
        ctx: &Context,
        running: SharedConfig,
    ) {
        // The rendezvous in Tray::start has already returned. A slow or
        // starting shell must not delay application and hotkey startup.
        self.restart_install();
        let mut message = MSG::default();
        while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
            match message.message {
                TRAY_REFRESH if message.hwnd == self.hwnd => {
                    crate::diagnostics::event("tray_taskbar_created");
                    self.restart_install();
                }
                TRAY_DPI if message.hwnd == self.hwnd => self.refresh_dpi(),
                WM_TIMER if message.hwnd == self.hwnd && message.wParam == RETRY_TIMER => {
                    self.tick_retry();
                }
                TRAY_EVENT => {
                    let code = message.lParam as u32 & 0xffff;
                    let selection = match code {
                        WM_CONTEXTMENU | WM_RBUTTONUP => self.menu(state),
                        NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP => SHOW,
                        _ => 0,
                    };
                    let command = match selection {
                        SHOW => {
                            let target = paste::previous_window();
                            instance::summon_own_window();
                            Action::Show(target)
                        }
                        PAUSE => match running
                            .lock()
                            .expect("config mutex poisoned")
                            .toggle_monitor(ctx)
                        {
                            Ok(listening) => {
                                state.listening.store(listening, Ordering::Relaxed);
                                Action::MonitorChanged(listening)
                            }
                            Err(error) => {
                                tracing::error!(%error,"could not toggle the clipboard listener");
                                continue;
                            }
                        },
                        SETTINGS => {
                            instance::summon_own_window();
                            Action::Settings
                        }
                        ADMIN => {
                            crate::admin::request();
                            continue;
                        }
                        EXIT => {
                            crate::diagnostics::event("tray_exit_requested");
                            Action::Quit
                        }
                        _ => continue,
                    };
                    if send.send(command).is_err() {
                        break;
                    }
                    crate::instance::wake_ui(ctx);
                    if selection == EXIT {
                        let window = instance::own_window();
                        if !window.is_null() {
                            unsafe {
                                PostMessageW(window, WM_CLOSE, 0, 0);
                            }
                        }
                    }
                }
                _ => unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
    }
    fn menu(&self, state: &MenuState) -> usize {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return 0;
        }
        let english = state.english.load(Ordering::Relaxed);
        let listening = state.listening.load(Ordering::Relaxed);
        let labels = if english {
            [
                "Show",
                if listening {
                    "Pause monitoring"
                } else {
                    "Resume monitoring"
                },
                "Settings",
                if paste::is_admin() {
                    "Administrator mode active"
                } else {
                    "Restart as administrator…"
                },
                "Exit",
            ]
        } else {
            [
                "显示",
                if listening {
                    "暂停监听"
                } else {
                    "恢复监听"
                },
                "设置",
                if paste::is_admin() {
                    "管理员模式已开启"
                } else {
                    "重启为管理员模式…"
                },
                "退出",
            ]
        };
        for (id, label) in [SHOW, PAUSE, SETTINGS, ADMIN, EXIT].into_iter().zip(labels) {
            if id == EXIT {
                unsafe {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
            }
            unsafe {
                AppendMenuW(
                    menu,
                    if id == ADMIN && paste::is_admin() {
                        MF_GRAYED
                    } else {
                        MF_STRING
                    },
                    id,
                    wide(label).as_ptr(),
                );
            }
        }
        let mut point = POINT::default();
        unsafe {
            GetCursorPos(&mut point);
            SetForegroundWindow(self.hwnd);
            let selected = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                self.hwnd,
                null(),
            );
            PostMessageW(self.hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            selected as usize
        }
    }
}
impl Drop for TrayWindow {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.hwnd, RETRY_TIMER);
            Shell_NotifyIconW(NIM_DELETE, &self.data());
            if !self.icon.is_null() {
                DestroyIcon(self.icon);
            }
            DestroyWindow(self.hwnd);
        }
    }
}
fn session_ending(msg: u32, confirmed: WPARAM) -> bool {
    msg == WM_ENDSESSION && confirmed != 0
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if session_ending(msg, w) {
        // The shell can terminate us immediately after this callback returns.
        crate::diagnostics::finish("exit_windows_session");
        return 0;
    }
    if msg != 0 && TASKBAR_CREATED.get().copied() == Some(msg) {
        unsafe {
            PostMessageW(window, TRAY_REFRESH, 0, 0);
        }
    } else if matches!(msg, WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE) {
        unsafe {
            PostMessageW(window, TRAY_DPI, 0, 0);
        }
    }
    unsafe { DefWindowProcW(window, msg, w, l) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_queries_and_canceled_logoffs_keep_session_active() {
        assert!(!session_ending(WM_QUERYENDSESSION, 1));
        assert!(!session_ending(WM_ENDSESSION, 0));
        assert!(session_ending(WM_ENDSESSION, 1));
    }
}
