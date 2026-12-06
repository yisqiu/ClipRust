use crate::instance;
use std::{
    io,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND,
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
    },
    UI::Shell::{
        BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
        SHGetPathFromIDListW,
    },
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const NAME: &str = "ClipRust";

pub fn set_autostart(enable: bool) -> io::Result<()> {
    let run = wide(RUN);
    let name = wide(NAME);
    let result = if enable {
        let exe = std::env::current_exe()?;
        let value: Vec<u16> = std::iter::once(u16::from(b'"'))
            .chain(exe.as_os_str().encode_wide())
            .chain([u16::from(b'"'), 0])
            .collect();
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                run.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, run.as_ptr(), name.as_ptr()) }
    };
    if result == 0 || (!enable && result == ERROR_FILE_NOT_FOUND) {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

pub fn browse_folder(label: &str) -> Option<PathBuf> {
    let label = wide(label);
    let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    let mut display = [0_u16; 260];
    let info = BROWSEINFOW {
        hwndOwner: instance::own_window(),
        pidlRoot: null_mut(),
        pszDisplayName: display.as_mut_ptr(),
        lpszTitle: label.as_ptr(),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_EDITBOX | if hr >= 0 { BIF_NEWDIALOGSTYLE } else { 0 },
        lpfn: None,
        lParam: 0,
        iImage: 0,
    };
    let folder = unsafe { SHBrowseForFolderW(&info) };
    let mut path = [0_u16; 260];
    let saved =
        !folder.is_null() && unsafe { SHGetPathFromIDListW(folder, path.as_mut_ptr()) } != 0;
    if !folder.is_null() {
        unsafe {
            CoTaskMemFree(folder.cast());
        }
    }
    if hr >= 0 {
        unsafe {
            CoUninitialize();
        }
    }
    saved.then(|| {
        PathBuf::from(String::from_utf16_lossy(
            &path[..path.iter().position(|&x| x == 0).unwrap_or(path.len())],
        ))
    })
}
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
