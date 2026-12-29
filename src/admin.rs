use crate::{diagnostics, instance, paste};
use std::{
    io,
    mem::size_of,
    os::windows::ffi::OsStrExt,
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE, SetEvent,
        WaitForSingleObject,
    },
    UI::{
        Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_CLOSE},
    },
};

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn handle(h: HANDLE) -> io::Result<Owned> {
    if h.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(Owned(h))
    }
}

const SWITCH: &str = "--admin-restart=";
fn name(pid: u32) -> Vec<u16> {
    format!("Local\\ClipRust.AdminReady.{pid}")
        .encode_utf16()
        .chain([0])
        .collect()
}
fn parent(arg: &str) -> Option<u32> {
    arg.strip_prefix(SWITCH)?
        .parse::<u32>()
        .ok()
        .filter(|p| *p != 0)
}

// The child can only acknowledge a handoff and wait for exit. No clipboard,
// keystrokes, executable path or target window are accepted as arguments.
pub fn accept() -> io::Result<()> {
    let Some(arg) = std::env::args_os().nth(1) else {
        return Ok(());
    };
    let Some(pid) = parent(&arg.to_string_lossy()) else {
        return Ok(());
    };
    if !paste::is_admin() {
        return Err(io::Error::other("ClipRust 未获得管理员权限"));
    }
    let old = handle(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) })?;
    let ready = handle(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name(pid).as_ptr()) })?;
    if unsafe { SetEvent(ready.0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { WaitForSingleObject(old.0, 15000) } != WAIT_OBJECT_0 {
        return Err(io::Error::other("原 ClipRust 实例尚未退出"));
    }
    Ok(())
}

fn launch() -> io::Result<()> {
    let pid = std::process::id();
    let ready = handle(unsafe { CreateEventW(null_mut(), 1, 0, name(pid).as_ptr()) })?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Err(io::Error::other("已有切换请求"));
    }
    let exe = std::env::current_exe()?;
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let args: Vec<u16> = format!("{SWITCH}{pid}").encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        hwnd: instance::own_window(),
        lpVerb: windows_sys::w!("runas"),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { WaitForSingleObject(ready.0, 10000) } != WAIT_OBJECT_0 {
        return Err(io::Error::other("管理员实例未就绪，保留普通模式"));
    }
    let window = instance::own_window();
    if window.is_null() || unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
        return Err(io::Error::other("无法关闭原实例"));
    }
    Ok(())
}

pub fn request() {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if paste::is_admin() || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    diagnostics::event("admin_restart_requested");
    if std::thread::Builder::new()
        .name("cliprust-consent".into())
        .spawn(|| match launch() {
            Ok(()) => diagnostics::event("admin_restart_handoff"),
            Err(e) => {
                diagnostics::event(&format!(
                    "admin_restart_aborted code={:?}",
                    e.raw_os_error()
                ));
                BUSY.store(false, Ordering::Release);
                if e.raw_os_error() != Some(1223) {
                    instance::show_error(&e.to_string());
                }
            }
        })
        .is_err()
    {
        BUSY.store(false, Ordering::Release);
        instance::show_error("无法启动授权线程");
    }
}

#[test]
fn only_accept_fixed_restart_argument() {
    assert_eq!(parent("--admin-restart=1256"), Some(1256));
    for arg in [
        "--admin-restart=0",
        "--admin-restart=3 arg",
        "--admin-restart=-3",
        "other",
    ] {
        assert_eq!(parent(arg), None);
    }
}
#[test]
fn confirmation_is_required_before_handoff() {
    let id = std::process::id();
    let ready = handle(unsafe { CreateEventW(null_mut(), 1, 0, name(id).as_ptr()) }).unwrap();
    assert_ne!(unsafe { WaitForSingleObject(ready.0, 0) }, WAIT_OBJECT_0);
    let ack = handle(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name(id).as_ptr()) }).unwrap();
    assert_ne!(unsafe { SetEvent(ack.0) }, 0);
    assert_eq!(unsafe { WaitForSingleObject(ready.0, 20) }, WAIT_OBJECT_0);
}
