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
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
            NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
        },
        WindowsAndMessaging::*,
    },
};

const NIN_KEYSELECT: u32 = NIN_SELECT + 1;
const TRAY_EVENT: u32 = WM_APP + 31;
const TRAY_REFRESH: u32 = WM_APP + 32;
const UID: u32 = 1;
const SHOW: usize = 1;
const PAUSE: usize = 2;
const SETTINGS: usize = 3;
const EXIT: usize = 4;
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
                let owner = match TrayWindow::new() {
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
        let taskbar = unsafe { FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()) };
        let dpi = if taskbar.is_null() {
            96
        } else {
            unsafe { GetDpiForWindow(taskbar) }
        };
        let size = if dpi > 96 { 32 } else { 16 };
        // Resource #1 contains real 16px and 32px images; Windows selects the matching entry.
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
            let error = io::Error::last_os_error();
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(error);
        }
        let tray = Self { hwnd, icon };
        tray.install();
        Ok(tray)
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
    fn install(&self) {
        let mut data = self.data();
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
            tracing::warn!(error=%io::Error::last_os_error(),"notification area icon unavailable");
            return;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    }
    fn run(&self, send: Sender<Action>, state: &MenuState, ctx: &Context, running: SharedConfig) {
        let mut message = MSG::default();
        while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
            match message.message {
                TRAY_REFRESH => self.install(),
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
                "退出",
            ]
        };
        for (id, label) in [SHOW, PAUSE, SETTINGS, EXIT].into_iter().zip(labels) {
            if id == EXIT {
                unsafe {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                }
            }
            unsafe {
                AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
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
            Shell_NotifyIconW(NIM_DELETE, &self.data());
            DestroyIcon(self.icon);
            DestroyWindow(self.hwnd);
        }
    }
}
unsafe extern "system" fn window_proc(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg != 0 && TASKBAR_CREATED.get().copied() == Some(msg) {
        unsafe {
            PostMessageW(window, TRAY_REFRESH, 0, 0);
        }
    }
    unsafe { DefWindowProcW(window, msg, w, l) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
