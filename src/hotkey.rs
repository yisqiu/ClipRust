use crate::{instance, paste};
use eframe::egui::Context;
use std::{
    io,
    ptr::null_mut,
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
            UnregisterHotKey,
        },
        WindowsAndMessaging::{
            GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY,
            WM_QUIT,
        },
    },
};

const CHANGE: u32 = WM_APP + 17;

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
                let mut current: [Option<(Shortcut, i32)>; 2] = [None; 2];
                while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
                    match msg.message {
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
                            let action = if instance::toggle_from_hotkey() {
                                Invocation::Show(target)
                            } else {
                                crate::diagnostics::event("window_hidden_hotkey");
                                Invocation::Hide
                            };
                            let _ = activations.send(action);
                            ctx.request_repaint();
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
