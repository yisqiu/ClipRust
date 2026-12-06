use crate::{instance, paste};
use eframe::egui::Context;
use std::{
    io,
    ptr::null_mut,
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
            UnregisterHotKey,
        },
        WindowsAndMessaging::{
            CallNextHookEx, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetMessageW, HC_ACTION,
            IsWindowVisible, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
            SetWindowsHookExW, UnhookWindowsHookEx, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_APP,
            WM_HOTKEY, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_QUIT, WM_RBUTTONDOWN, WindowFromPoint,
        },
    },
};

const CHANGE: u32 = WM_APP + 17;
const OUTSIDE_CLICK: u32 = WM_APP + 18;

const FOREGROUND_CHANGED: u32 = WM_APP + 19;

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
        (modifiers != 0).then_some(Self { modifiers, key })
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
}
type Change = (Action, Option<Shortcut>, SyncSender<io::Result<()>>);

pub struct Hotkeys {
    tid: u32,
    commands: Sender<Change>,
    activated: Receiver<Invocation>,
    thread: Option<JoinHandle<()>>,
}
impl Hotkeys {
    pub fn start(ctx: Context) -> io::Result<Self> {
        let (commands, command_rx) = mpsc::channel::<Change>();
        let (activations, activated) = mpsc::channel();
        let (ready, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("cliprust-hotkey".into())
            .spawn(move || {
                let mut msg = MSG::default();
                unsafe {
                    PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                }
                if ready.send(unsafe { GetCurrentThreadId() }).is_err() {
                    return;
                }
                let mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(outside_click), GetModuleHandleW(null_mut()), 0) };
                if mouse_hook.is_null() {
                    tracing::warn!(error = %io::Error::last_os_error(), "outside click observer unavailable");
                }
                let foreground_hook = unsafe { SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, null_mut(),
                    Some(foreground_changed), 0, 0, WINEVENT_OUTOFCONTEXT,
                ) };
                if foreground_hook.is_null() {
                    tracing::warn!(error = %io::Error::last_os_error(), "foreground observer unavailable");
                }
                let mut current: [Option<(Shortcut, i32)>; 2] = [None; 2];
                while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
                    match msg.message {
                        OUTSIDE_CLICK if instance::dismiss_on_outside_click() => {
                            instance::hide_own_window();
                            crate::diagnostics::event("window_hidden_outside_click");
                            let _ = activations.send(Invocation::Hide);
                            crate::instance::wake_ui(&ctx);
                        }
                        FOREGROUND_CHANGED if instance::dismiss_on_outside_click()
                            && instance::passive_owner_changed() =>
                        {
                            instance::hide_own_window();
                            crate::diagnostics::event("window_hidden_foreground_changed");
                            let _ = activations.send(Invocation::Hide);
                            crate::instance::wake_ui(&ctx);
                        }
                        CHANGE => {
                            if let Ok((action, want, reply)) = command_rx.try_recv() {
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
                            crate::diagnostics::event("hotkey_show");
                            let target = paste::previous_window();
                            let invocation = match instance::toggle_from_hotkey() {
                                instance::Toggle::Show => {
                                    crate::diagnostics::event("window_summoned_hotkey");
                                    Invocation::Show(target)
                                }
                                instance::Toggle::Hide => {
                                    crate::diagnostics::event("window_hidden_hotkey");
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
                            {
                                crate::diagnostics::event("hotkey_plain_paste");
                                paste::paste_plain(key.key as u16);
                            }
                        }
                        _ => {}
                    }
                }
                if !foreground_hook.is_null() {
                    unsafe { UnhookWinEvent(foreground_hook); }
                }
                if !mouse_hook.is_null() {
                    unsafe { UnhookWindowsHookEx(mouse_hook); }
                }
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
    pub fn invocation(&self) -> Option<Invocation> {
        self.activated.try_iter().last()
    }
}
impl Drop for Hotkeys {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.tid, WM_QUIT, 0, 0);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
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
        for bad in ["V", "Ctrl+Ctrl+A", "Meta+F3", "Alt+F25", "Alt+", "Alt+开"] {
            assert!(Shortcut::parse(bad).is_none(), "{bad}");
        }
    }
}
