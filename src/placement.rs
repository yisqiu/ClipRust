use std::mem::size_of;
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::{
        GUITHREADINFO, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
        GetWindowThreadProcessId, IsWindowVisible,
    },
};

pub struct Anchor {
    pub point: POINT,
    caret_top: Option<i32>,
}

pub fn current() -> Option<Anchor> {
    caret().or_else(|| {
        let mut point = POINT::default();
        (unsafe { GetCursorPos(&mut point) } != 0).then_some(Anchor {
            point,
            caret_top: None,
        })
    })
}

fn caret() -> Option<Anchor> {
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() {
        return None;
    }
    let tid = unsafe { GetWindowThreadProcessId(window, std::ptr::null_mut()) };
    let mut focus = window;
    // Classic conhost may expose its caret only through the foreground queue (thread 0).
    for id in [tid, 0] {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(id, &mut gui) } == 0 {
            continue;
        }
        if !gui.hwndFocus.is_null() && unsafe { GetAncestor(gui.hwndFocus, GA_ROOT) } == window {
            focus = gui.hwndFocus;
        }
        if gui.hwndCaret.is_null()
            || unsafe { IsWindowVisible(gui.hwndCaret) } == 0
            || unsafe { GetAncestor(gui.hwndCaret, GA_ROOT) } != window
        {
            continue;
        }
        if let Some(anchor) = system_anchor(gui.hwndCaret, gui.rcCaret)
            && plausible(&anchor, window)
        {
            return Some(anchor);
        }
    }
    accessibility(window, focus)
}

pub fn fit(anchor: Anchor, work: RECT, w: i32, h: i32) -> (i32, i32, i32, i32) {
    let width = w.clamp(1, (work.right - work.left).max(1));
    let height = h.clamp(1, (work.bottom - work.top).max(1));
    let x = anchor
        .point
        .x
        .clamp(work.left, work.right.max(work.left + 1) - width);
    let mut y = anchor.point.y;
    if y + height > work.bottom
        && let Some(top) = anchor.caret_top
        && top - height >= work.top
    {
        y = top - height;
    }
    y = y.clamp(work.top, work.bottom.max(work.top + 1) - height);
    (x, y, width, height)
}

// Behavior reference (independent Rust implementation):
// LingCore/WinShun, src/app/platform/TextCaret.cpp, commit 23241fdfa6e6943f3c851322af8585f1f64bf560.
use std::{
    ptr::null_mut,
    slice,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::LRESULT,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Ole::{
                SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
                SafeArrayUnaccessData,
            },
            Variant::{VARIANT, VT_I4, VariantClear},
        },
        UI::Accessibility::{
            CUIAutomation8, IAccessible, IUIAutomation2, IUIAutomationTextPattern2,
            IUIAutomationTextRange, ObjectFromLresult, TextPatternRangeEndpoint_Start,
            TextUnit_Character, UIA_TextPattern2Id,
        },
    },
    core::{BOOL, Interface},
};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    UI::{
        HiDpi::{
            GetDpiForMonitor, GetDpiForWindow, LogicalToPhysicalPointForPerMonitorDPI,
            MDT_EFFECTIVE_DPI,
        },
        WindowsAndMessaging::{
            GA_ROOT, GetAncestor, GetClassNameW, GetWindowRect, OBJID_CARET, SMTO_ABORTIFHUNG,
            SendMessageTimeoutW, WM_GETOBJECT,
        },
    },
};

static CARET_QUERY_BUSY: AtomicBool = AtomicBool::new(false);

fn client_screen(win: HWND, x: i32, y: i32) -> Option<POINT> {
    let mut dpi = 0_u32;
    let mut dpi_y = 0_u32;
    let own = unsafe { GetDpiForWindow(win) };
    let monitor = unsafe { MonitorFromWindow(win, MONITOR_DEFAULTTONEAREST) };
    let scale = if own != 0
        && unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) } >= 0
    {
        f64::from(dpi) / f64::from(own)
    } else {
        1.0
    };
    let mut point = POINT {
        x: (f64::from(x) * scale).round() as i32,
        y: (f64::from(y) * scale).round() as i32,
    };
    (unsafe { ClientToScreen(win, &mut point) } != 0).then_some(point)
}

fn system_anchor(window: HWND, rect: RECT) -> Option<Anchor> {
    let top = client_screen(window, rect.left, rect.top)?;
    let bottom = client_screen(window, rect.left, rect.bottom)?;
    Some(Anchor {
        point: bottom,
        caret_top: Some(top.y),
    })
}

fn plausible(anchor: &Anchor, window: HWND) -> bool {
    let Some(top) = anchor.caret_top else {
        return false;
    };
    let mut rect = RECT::default();
    let mut mon = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    (unsafe { GetWindowRect(window, &mut rect) != 0 && GetMonitorInfoW(monitor, &mut mon) != 0 })
        && anchor.point.y > top
        && anchor.point.y - top <= (mon.rcWork.bottom - mon.rcWork.top) / 4
        && (rect.left..rect.right).contains(&anchor.point.x)
        && top < rect.bottom
        && anchor.point.y > rect.top
}

fn accessibility(window: HWND, focus: HWND) -> Option<Anchor> {
    if CARET_QUERY_BUSY.swap(true, Ordering::AcqRel) {
        return None;
    }
    let (send, reply) = mpsc::sync_channel(1);
    let (window, focus) = (window as isize, focus as isize);
    let started = thread::Builder::new()
        .name("cliprust-caret".into())
        .spawn(move || {
            let win = window as HWND;
            let focus = focus as HWND;
            let answer = unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                    let result =
                        msaa(focus)
                            .filter(|anchor| plausible(anchor, win))
                            .or_else(|| {
                                (!browser_class(win))
                                    .then(|| uia())
                                    .flatten()
                                    .filter(|anchor| plausible(anchor, win))
                            });
                    CoUninitialize();
                    result
                } else {
                    None
                }
            };
            CARET_QUERY_BUSY.store(false, Ordering::Release);
            let _ = send.send(answer);
        });
    if started.is_err() {
        CARET_QUERY_BUSY.store(false, Ordering::Release);
        return None;
    }
    let answer = reply
        .recv_timeout(Duration::from_millis(140))
        .ok()
        .flatten()?;
    (unsafe { GetForegroundWindow() } as isize == window).then_some(answer)
}

fn browser_class(window: HWND) -> bool {
    let mut name = [0_u16; 64];
    let len =
        unsafe { GetClassNameW(window, name.as_mut_ptr(), name.len() as i32) }.max(0) as usize;
    let class = String::from_utf16_lossy(&name[..len]);
    class.starts_with("Chrome_WidgetWin_") || class == "MozillaWindowClass"
}

unsafe fn msaa(focus: HWND) -> Option<Anchor> {
    unsafe {
        let mut result = 0_usize;
        if SendMessageTimeoutW(
            focus,
            WM_GETOBJECT,
            0,
            OBJID_CARET as isize,
            SMTO_ABORTIFHUNG,
            65,
            &mut result,
        ) == 0
            || result as isize <= 0
        {
            return None;
        }
        let mut raw = null_mut();
        ObjectFromLresult(
            LRESULT(result as isize),
            &IAccessible::IID,
            windows::Win32::Foundation::WPARAM(0),
            &mut raw,
        )
        .ok()?;
        if raw.is_null() {
            return None;
        }
        let acc = IAccessible::from_raw(raw);
        let mut child = VARIANT::default();
        (*child.Anonymous.Anonymous).vt = VT_I4;
        (*child.Anonymous.Anonymous).Anonymous.lVal = 0; // CHILDID_SELF
        if let Ok(mut state) = acc.get_accState(&child) {
            let hidden = state.Anonymous.Anonymous.vt == VT_I4
                && state.Anonymous.Anonymous.Anonymous.lVal & 0x8000 != 0;
            let _ = VariantClear(&mut state);
            if hidden {
                return None;
            }
        }
        let (mut x, mut y, mut width, mut height) = (0, 0, 0, 0);
        acc.accLocation(&mut x, &mut y, &mut width, &mut height, &child)
            .ok()?;
        if height <= 0 {
            return None;
        }
        let mut top = POINT { x, y };
        let mut bottom = POINT {
            x,
            y: y.saturating_add(height),
        };
        for p in [&mut top, &mut bottom] {
            LogicalToPhysicalPointForPerMonitorDPI(focus, p);
        }
        Some(Anchor {
            point: bottom,
            caret_top: Some(top.y),
        })
    }
}

unsafe fn uia() -> Option<Anchor> {
    unsafe {
        let automation: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = automation.SetConnectionTimeout(100);
        let _ = automation.SetTransactionTimeout(100);
        let focused = automation.GetFocusedElement().ok()?;
        let pattern = focused
            .GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
            .ok()?;
        let mut active = BOOL(0);
        let range = pattern.GetCaretRange(&mut active).ok()?;
        if !active.as_bool() {
            return None;
        }
        range_rect(&range, false)
            .or_else(|| {
                let next = range.Clone().ok()?;
                next.ExpandToEnclosingUnit(TextUnit_Character).ok()?;
                range_rect(&next, false)
            })
            .or_else(|| {
                let before = range.Clone().ok()?;
                if before
                    .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1)
                    .ok()?
                    == 0
                {
                    return None;
                }
                range_rect(&before, true)
            })
    }
}

unsafe fn range_rect(range: &IUIAutomationTextRange, right_edge: bool) -> Option<Anchor> {
    unsafe {
        let array = range.GetBoundingRectangles().ok()?;
        if array.is_null() {
            return None;
        }
        let rect = (|| {
            let count = (SafeArrayGetUBound(array, 1).ok()? - SafeArrayGetLBound(array, 1).ok()?
                + 1) as usize;
            if !(4..=4096).contains(&count) {
                return None;
            }
            let mut data = null_mut();
            SafeArrayAccessData(array, &mut data).ok()?;
            let rect = if data.is_null() {
                None
            } else {
                let items = slice::from_raw_parts(data.cast::<f64>(), count);
                let rect = &items[count - 4..];
                if rect.iter().all(|n| n.is_finite() && n.abs() < 100_000.0) && rect[3] > 0.0 {
                    let x = rect[0] + if right_edge { rect[2] } else { 0.0 };
                    Some(Anchor {
                        point: POINT {
                            x: x.round() as i32,
                            y: (rect[1] + rect[3]).round() as i32,
                        },
                        caret_top: Some(rect[1].round() as i32),
                    })
                } else {
                    None
                }
            };
            let _ = SafeArrayUnaccessData(array);
            rect
        })();
        let _ = SafeArrayDestroy(array);
        rect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const WORK: RECT = RECT {
        left: -1200,
        top: -200,
        right: 0,
        bottom: 700,
    };
    #[test]
    fn caret_and_mouse_preserve_exact_anchor_when_they_fit() {
        for caret_top in [Some(130), None] {
            let a = Anchor {
                point: POINT { x: -850, y: 151 },
                caret_top,
            };
            assert_eq!(fit(a, WORK, 480, 440), (-850, 151, 480, 440));
        }
    }

    #[test]
    fn near_work_area_edge_caret_flips_above_and_mouse_clamps() {
        let a = Anchor {
            point: POINT { x: -20, y: 661 },
            caret_top: Some(643),
        };
        assert_eq!(fit(a, WORK, 480, 430), (-480, 213, 480, 430));
        let a = Anchor {
            point: POINT { x: -20, y: 661 },
            caret_top: None,
        };
        assert_eq!(fit(a, WORK, 480, 430), (-480, 270, 480, 430));
    }

    #[test]
    #[ignore = "requires the isolated Windows desktop fixture"]
    fn isolated_native_caret_uses_its_screen_position() {
        use windows_sys::Win32::{
            Graphics::Gdi::ClientToScreen,
            System::Threading::GetCurrentThreadId,
            UI::{
                Input::KeyboardAndMouse::SetFocus,
                WindowsAndMessaging::{
                    CreateCaret, CreateWindowExW, DestroyCaret, DestroyWindow, SetCaretPos,
                    ShowCaret, WS_POPUP, WS_VISIBLE,
                },
            },
        };
        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let class: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
        unsafe {
            let wnd = CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_VISIBLE | WS_POPUP,
                13,
                29,
                220,
                100,
                null_mut(),
                null_mut(),
                null_mut(),
                std::ptr::null(),
            );
            assert!(!wnd.is_null(), "fixture HWND");
            struct Window(HWND);
            impl Drop for Window {
                fn drop(&mut self) {
                    unsafe {
                        DestroyCaret();
                        DestroyWindow(self.0);
                    }
                }
            }
            let _fixture = Window(wnd);
            SetFocus(wnd);
            assert_ne!(CreateCaret(wnd, null_mut(), 2, 17), 0);
            assert_ne!(SetCaretPos(23, 37), 0);
            ShowCaret(wnd);
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            assert_ne!(GetGUIThreadInfo(GetCurrentThreadId(), &mut info), 0);
            assert_eq!(info.hwndCaret, wnd, "fixture owns the Windows caret");
            let anchor = system_anchor(info.hwndCaret, info.rcCaret).unwrap();
            let mut origin = POINT::default();
            assert_ne!(ClientToScreen(wnd, &mut origin), 0);
            assert_eq!(
                (anchor.point.x - origin.x, anchor.point.y - origin.y),
                (23, 54)
            );
            assert_eq!(anchor.caret_top.unwrap() - origin.y, 37);
        }
    }
}
