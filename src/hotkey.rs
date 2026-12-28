use crate::{instance, paste};
use eframe::egui::Context;
use std::{
    io,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
            KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
            MOD_WIN, RegisterHotKey, SendInput, UnregisterHotKey, VK_CONTROL, VK_LWIN, VK_MENU,
            VK_RWIN,
        },
        WindowsAndMessaging::{
            CallNextHookEx, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetForegroundWindow,
            GetMessageW, HC_ACTION, HHOOK, IsWindowVisible, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG,
            MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_APP,
            WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_QUIT,
            WM_RBUTTONDOWN, WindowFromPoint,
        },
    },
};

const CHANGE: u32 = WM_APP + 17;
const OUTSIDE_CLICK: u32 = WM_APP + 18;

const FOREGROUND_CHANGED: u32 = WM_APP + 19;

const TYPE_TO_SEARCH: u32 = WM_APP + 20;
const UPDATE_INPUT_HOOKS: u32 = WM_APP + 21;
const SUMMON_INSTANCE: u32 = WM_APP + 22;
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);

pub fn window_visibility_changed(visible: bool) {
    let tid = HOOK_THREAD.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            PostThreadMessageW(tid, UPDATE_INPUT_HOOKS, usize::from(visible), 0);
        }
    }
}

pub fn summon_from_instance() {
    let tid = HOOK_THREAD.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            PostThreadMessageW(tid, SUMMON_INSTANCE, 0, 0);
        }
    }
}

static SEARCH_ARMED: AtomicBool = AtomicBool::new(false);

pub fn arm_search(armed: bool) {
    SEARCH_ARMED.store(armed, Ordering::Relaxed);
}

#[derive(Clone, Copy)]
pub struct SearchKey {
    pub owner: isize,
    vk: u16,
    scan: u16,
    extended: bool,
}

impl SearchKey {
    pub fn replay(self, to_cliprust: bool) {
        let matches_target = if to_cliprust {
            instance::owns_foreground()
        } else {
            unsafe { GetForegroundWindow() as isize == self.owner }
        };
        if !matches_target {
            return;
        }
        let flags = if self.scan != 0 {
            KEYEVENTF_SCANCODE
        } else {
            0
        } | if self.extended {
            KEYEVENTF_EXTENDEDKEY
        } else {
            0
        };
        let input = [flags, flags | KEYEVENTF_KEYUP].map(|dw_flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: if self.scan == 0 { self.vk } else { 0 },
                    wScan: self.scan,
                    dwFlags: dw_flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        unsafe {
            SendInput(2, input.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }
}

fn is_search_character(vk: u32) -> bool {
    matches!(vk, 0x30..=0x39 | 0x41..=0x5a | 0x60..=0x69 | 0xba..=0xc0 | 0xdb..=0xde | 0xe2)
}

// While the summoned popup is visibly waiting for input, hand off only
// the opening printable key. All other input and modified shortcuts pass.
unsafe extern "system" fn type_to_search(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && w as u32 == WM_KEYDOWN
        && l != 0
        && SEARCH_ARMED.load(Ordering::Relaxed)
    {
        let event = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        if is_search_character(event.vkCode)
            && ![VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
                .into_iter()
                .any(|key| unsafe { GetAsyncKeyState(i32::from(key)) < 0 })
            && let Some(owner) = instance::passive_search_owner()
        {
            arm_search(false);
            let key = event.vkCode | (event.scanCode << 8) | ((event.flags & LLKHF_EXTENDED) << 24);
            if unsafe {
                PostThreadMessageW(GetCurrentThreadId(), TYPE_TO_SEARCH, key as usize, owner)
            } != 0
            {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if instance::dismiss_on_outside_click() && instance::passive_owner_changed() {
        unsafe {
            PostThreadMessageW(GetCurrentThreadId(), FOREGROUND_CHANGED, 0, 0);
        }
    }
}

/// Observe button-down only to dismiss this popup. Never consume or store input.
unsafe extern "system" fn outside_click(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if w as u32 == WM_MOUSEMOVE {
        return unsafe { CallNextHookEx(null_mut(), code, w, l) };
    }
    if code == HC_ACTION as i32
        && l != 0
        && matches!(w as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN)
        && instance::dismiss_on_outside_click()
    {
        let hwnd = instance::own_window();
        if !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0 {
            let point = unsafe { (*(l as *const MSLLHOOKSTRUCT)).pt };
            let hit = unsafe { WindowFromPoint(point) };
            if hit != hwnd && unsafe { GetAncestor(hit, GA_ROOT) } != hwnd {
                unsafe {
                    PostThreadMessageW(GetCurrentThreadId(), OUTSIDE_CLICK, 0, 0);
                }
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Shortcut {
    modifiers: u32,
    key: u32,
}

impl Shortcut {
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts: Vec<_> = text.split('+').map(str::trim).collect();
        let key = parts.pop()?.to_ascii_uppercase();
        let key = if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
            u32::from(key.as_bytes()[0])
        } else {
            let f = key.strip_prefix('F')?.parse::<u32>().ok()?;
            if !(1..=24).contains(&f) {
                return None;
            }
            0x6f + f
        };
        let mut modifiers = 0;
        for part in parts {
            let next = match &*part.to_ascii_lowercase() {
                "alt" => MOD_ALT,
                "ctrl" => MOD_CONTROL,
                "shift" => MOD_SHIFT,
                "win" => MOD_WIN,
                _ => return None,
            };
            if modifiers & next != 0 {
                return None;
            }
            modifiers |= next;
        }
        // Both paste paths inject Ctrl+V. Registering it would intercept our own paste.
        (modifiers != 0 && !(modifiers == MOD_CONTROL && key == u32::from(b'V')))
            .then_some(Self { modifiers, key })
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    Show = 0,
    PlainPaste = 1,
}

pub enum Invocation {
    Show(Option<paste::Target>),
    Hide,
    Search(SearchKey),
}
enum PasteJob {
    History(paste::HistoryJob),
    Plain(u16, paste::Target, u32),
    Event(&'static str),
}

#[derive(Default)]
struct InputHooks {
    foreground: HWINEVENTHOOK,
    mouse: HHOOK,
    keyboard: HHOOK,
    visible: bool,
}

impl InputHooks {
    fn set_visible(&mut self, visible: bool, events: &Sender<PasteJob>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            let module = unsafe { GetModuleHandleW(null_mut()) };
            self.foreground = unsafe {
                SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    null_mut(),
                    Some(foreground_changed),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            };
            if self.foreground.is_null() {
                tracing::warn!(error = %io::Error::last_os_error(), "foreground observer unavailable");
            }
            self.mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(outside_click), module, 0) };
            if self.mouse.is_null() {
                tracing::warn!(error = %io::Error::last_os_error(), "outside click observer unavailable");
            }
            self.keyboard =
                unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(type_to_search), module, 0) };
            if self.keyboard.is_null() {
                tracing::warn!(error = %io::Error::last_os_error(), "type-to-search observer unavailable");
            }
            let _ = events.send(PasteJob::Event(
                if self.mouse.is_null() || self.keyboard.is_null() || self.foreground.is_null() {
                    "input_hooks_install_failed"
                } else {
                    "input_hooks_installed"
                },
            ));
        } else {
            arm_search(false);
            let mut removed = true;
            let foreground = std::mem::replace(&mut self.foreground, null_mut());
            if !foreground.is_null() && unsafe { UnhookWinEvent(foreground) } == 0 {
                tracing::warn!(error = %io::Error::last_os_error(), "foreground observer removal failed");
                removed = false;
            }
            for hook in [&mut self.keyboard, &mut self.mouse] {
                let handle = std::mem::replace(hook, null_mut());
                if !handle.is_null() && unsafe { UnhookWindowsHookEx(handle) } == 0 {
                    tracing::warn!(error = %io::Error::last_os_error(), "input hook removal failed");
                    removed = false;
                }
            }
            let _ = events.send(PasteJob::Event(if removed {
                "input_hooks_removed"
            } else {
                "input_hooks_remove_failed"
            }));
        }
    }
}

type Change = (Action, Option<Shortcut>, SyncSender<io::Result<()>>);

pub struct Hotkeys {
    paste: Sender<PasteJob>,
    tid: u32,
    commands: Sender<Change>,
    activated: Receiver<Invocation>,
    thread: Option<JoinHandle<()>>,
    paste_thread: Option<JoinHandle<()>>,
}
impl Hotkeys {
    pub fn submit(&self, job: paste::HistoryJob) -> bool {
        self.paste.send(PasteJob::History(job)).is_ok()
    }
    pub fn start(ctx: Context) -> io::Result<Self> {
        let (commands, command_rx) = mpsc::channel::<Change>();
        let (activations, activated) = mpsc::channel();
        let (ready, ready_rx) = mpsc::sync_channel(1);
        let (paste_tx, paste_rx) = mpsc::channel();
        let paste = paste_tx.clone();
        let paste_thread =
            thread::Builder::new()
                .name("cliprust-paste".into())
                .spawn(move || {
                    while let Ok(job) = paste_rx.recv() {
                        match job {
                            PasteJob::History(job) => job.run(),
                            PasteJob::Plain(trigger, target, sequence) => {
                                paste::paste_plain(trigger, target, sequence)
                            }
                            PasteJob::Event(event) => crate::diagnostics::event(event),
                        }
                    }
                })?;
        let thread = thread::Builder::new()
            .name("cliprust-hotkey".into())
            .spawn(move || {
                let mut msg = MSG::default();
                unsafe {
                    PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                }
                let tid = unsafe { GetCurrentThreadId() };
                HOOK_THREAD.store(tid, Ordering::Release);
                if ready.send(tid).is_err() {
                    HOOK_THREAD.store(0, Ordering::Release);
                    return;
                }
                let mut input_hooks = InputHooks::default();
                let mut current: [Option<(Shortcut, i32)>; 2] = [None; 2];
                while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
                    match msg.message {
                        UPDATE_INPUT_HOOKS => input_hooks.set_visible(msg.wParam != 0, &paste_tx),
                        SUMMON_INSTANCE => {
                            let target = paste::previous_window();
                            instance::summon_own_window();
                            let _ =
                                paste_tx.send(PasteJob::Event("window_summoned_second_instance"));
                            let _ = activations.send(Invocation::Show(target));
                            instance::wake_ui(&ctx);
                        }
                        OUTSIDE_CLICK if instance::dismiss_on_outside_click() => {
                            instance::hide_own_window();
                            let _ = paste_tx.send(PasteJob::Event("window_hidden_outside_click"));
                            let _ = activations.send(Invocation::Hide);
                            crate::instance::wake_ui(&ctx);
                        }
                        FOREGROUND_CHANGED
                            if instance::dismiss_on_outside_click()
                                && instance::passive_owner_changed() =>
                        {
                            instance::hide_own_window();
                            let _ =
                                paste_tx.send(PasteJob::Event("window_hidden_foreground_changed"));
                            let _ = activations.send(Invocation::Hide);
                            crate::instance::wake_ui(&ctx);
                        }
                        TYPE_TO_SEARCH => {
                            let packed = msg.wParam as u32;
                            let key = SearchKey {
                                owner: msg.lParam,
                                vk: (packed & 0xff) as u16,
                                scan: ((packed >> 8) & 0xffff) as u16,
                                extended: packed >> 24 != 0,
                            };
                            if activations.send(Invocation::Search(key)).is_ok() {
                                crate::instance::wake_ui(&ctx);
                            }
                        }
                        CHANGE => {
                            // The sole caller waits for its reply. Earlier requests can only
                            // be abandoned ones whose PostThreadMessageW failed.
                            if let Some((action, want, reply)) = command_rx.try_iter().last() {
                                let result = replace(
                                    &mut current[action as usize],
                                    want,
                                    1 + 2 * action as i32,
                                );
                                let _ = reply.send(result);
                            }
                        }
                        WM_HOTKEY
                            if current[Action::Show as usize]
                                .is_some_and(|(_, id)| id == msg.wParam as i32) =>
                        {
                            let _ = paste_tx.send(PasteJob::Event("hotkey_show"));
                            let target = paste::previous_window();
                            let invocation = match instance::toggle_from_hotkey() {
                                instance::Toggle::Show => {
                                    let _ =
                                        paste_tx.send(PasteJob::Event("window_summoned_hotkey"));
                                    Invocation::Show(target)
                                }
                                instance::Toggle::Hide => {
                                    let _ = paste_tx.send(PasteJob::Event("window_hidden_hotkey"));
                                    Invocation::Hide
                                }
                                instance::Toggle::KeepPinned => continue,
                            };
                            let _ = activations.send(invocation);
                            crate::instance::wake_ui(&ctx);
                        }
                        WM_HOTKEY => {
                            if let Some((key, id)) = current[Action::PlainPaste as usize]
                                && id == msg.wParam as i32
                                && let Some(target) = paste::previous_window()
                            {
                                let sequence = paste::clipboard_sequence();
                                if sequence != 0 {
                                    let _ = paste_tx.send(PasteJob::Plain(
                                        key.key as u16,
                                        target,
                                        sequence,
                                    ));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                HOOK_THREAD.store(0, Ordering::Release);
                input_hooks.set_visible(false, &paste_tx);
                for (_, id) in current.into_iter().flatten() {
                    unsafe {
                        UnregisterHotKey(null_mut(), id);
                    }
                }
            })?;
        let tid = ready_rx.recv().map_err(io::Error::other)?;
        Ok(Self {
            tid,
            commands,
            activated,
            thread: Some(thread),
            paste,
            paste_thread: Some(paste_thread),
        })
    }
    pub fn configure(&self, action: Action, shortcut: Option<Shortcut>) -> io::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send((action, shortcut, reply))
            .map_err(io::Error::other)?;
        if unsafe { PostThreadMessageW(self.tid, CHANGE, 0, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        response.recv().map_err(io::Error::other)?
    }
    pub fn next_invocation(&self) -> Option<Invocation> {
        self.activated.try_recv().ok()
    }
}
impl Drop for Hotkeys {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            unsafe {
                PostThreadMessageW(self.tid, WM_QUIT, 0, 0);
            }
            let _ = thread.join();
        }
        // Closing the hotkey thread closes the work queue. Never wait for a held key on UI exit.
        drop(self.paste_thread.take());
    }
}

fn replace(
    current: &mut Option<(Shortcut, i32)>,
    wanted: Option<Shortcut>,
    first_id: i32,
) -> io::Result<()> {
    if current.map(|(key, _)| key) == wanted {
        return Ok(());
    }
    let old = *current;
    let next = if let Some(key) = wanted {
        let id = if old.is_some_and(|(_, id)| id == first_id) {
            first_id + 1
        } else {
            first_id
        };
        if unsafe { RegisterHotKey(null_mut(), id, key.modifiers | MOD_NOREPEAT, key.key) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Some((key, id))
    } else {
        None
    };
    if let Some((_, id)) = old {
        unsafe {
            UnregisterHotKey(null_mut(), id);
        }
    }
    *current = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_invocations_are_read_in_order_without_dropping_tail_or_head() {
        let (tx, activated) = mpsc::channel();
        let hotkeys = Hotkeys {
            tid: 0,
            commands: mpsc::channel().0,
            activated,
            thread: None,
            paste: mpsc::channel().0,
            paste_thread: None,
        };
        tx.send(Invocation::Show(None)).unwrap();
        tx.send(Invocation::Search(SearchKey {
            owner: 10,
            vk: 65,
            scan: 30,
            extended: false,
        }))
        .unwrap();
        tx.send(Invocation::Hide).unwrap();

        assert!(matches!(
            hotkeys.next_invocation(),
            Some(Invocation::Show(None))
        ));
        assert!(matches!(hotkeys.next_invocation(), Some(Invocation::Search(key)) if key.vk == 65));
        assert!(matches!(hotkeys.next_invocation(), Some(Invocation::Hide)));
        assert!(hotkeys.next_invocation().is_none());
    }

    #[test]
    fn shortcut_parser_checks_modifiers_and_function_range() {
        assert_eq!(
            Shortcut::parse("Alt+v"),
            Some(Shortcut {
                modifiers: MOD_ALT,
                key: u32::from(b'V')
            })
        );
        assert_eq!(
            Shortcut::parse("Ctrl+Shift+F24"),
            Some(Shortcut {
                modifiers: MOD_CONTROL | MOD_SHIFT,
                key: 0x87
            })
        );
        for bad in [
            "V",
            "Ctrl+v",
            "Ctrl+Ctrl+A",
            "Meta+F3",
            "Alt+F25",
            "Alt+",
            "Alt+开",
        ] {
            assert!(Shortcut::parse(bad).is_none(), "{bad}");
        }
    }
}
