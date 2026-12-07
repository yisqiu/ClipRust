use crate::instance;
use std::{
    cell::Cell,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT,
            HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsIconic, IsWindowVisible, IsZoomed, KillTimer,
            MA_NOACTIVATE, STYLESTRUCT, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOZORDER, SetTimer,
            SetWindowPos, WINDOWPOS, WM_CANCELMODE, WM_CAPTURECHANGED, WM_LBUTTONUP,
            WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN,
            WM_NCRBUTTONUP, WM_SHOWWINDOW, WM_SIZE, WM_STYLECHANGING, WM_TIMER, WM_WINDOWPOSCHANGED,
            WM_WINDOWPOSCHANGING, WS_EX_NOACTIVATE,
        },
    },
};

static HAS_TITLE_BAR: AtomicBool = AtomicBool::new(false);
const SUBCLASS_ID: usize = 0x4352;
thread_local! { static DRAG: Cell<Option<Drag>> = const { Cell::new(None) }; }

mod working_set {
    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::HWND,
        System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize},
        UI::WindowsAndMessaging::{IsWindowVisible, KillTimer, SetTimer},
    };

    pub const TIMER: usize = 0x435257;
    #[derive(Clone, Copy)]
    enum State {
        Shown,
        Waiting(Instant),
        Finished,
    }
    thread_local! { static STATE: Cell<State> = const { Cell::new(State::Shown) }; }

    fn arm(hwnd: HWND, deadline: Instant) {
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000);
        if unsafe { SetTimer(hwnd, TIMER, ms.clamp(1, u128::from(u32::MAX)) as u32, None) } != 0 {
            STATE.set(State::Waiting(deadline));
        }
    }

    pub fn hidden(hwnd: HWND) {
        if matches!(STATE.get(), State::Shown) {
            arm(hwnd, Instant::now() + Duration::from_secs(30));
        }
    }

    pub fn shown(hwnd: HWND) {
        if matches!(STATE.replace(State::Shown), State::Waiting(_)) {
            unsafe {
                KillTimer(hwnd, TIMER);
            }
        }
    }

    pub fn elapsed(hwnd: HWND) {
        let State::Waiting(deadline) = STATE.get() else {
            return;
        };
        unsafe {
            KillTimer(hwnd, TIMER);
        }
        if unsafe { IsWindowVisible(hwnd) } != 0 {
            STATE.set(State::Shown);
        } else if Instant::now() < deadline {
            STATE.set(State::Shown);
            arm(hwnd, deadline);
        } else {
            STATE.set(State::Finished);
            let ok =
                unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) }
                    != 0;
            if ok {
                crate::diagnostics::event("working_set_trimmed");
            } else {
                tracing::warn!(error = %std::io::Error::last_os_error(), "working set trim failed");
            }
        }
    }
}

thread_local! {
    static RESTORE_WIDTH: Cell<Option<(i32, u32)>> = const { Cell::new(None) };
}

fn width_target(left: i32, current: i32, requested: i32, work: RECT) -> (i32, i32) {
    let width = requested.max(1).min((work.right - work.left).max(1));
    (
        left.min(work.right - width).max(work.left),
        if current > 0 { width } else { 1 },
    )
}

pub fn toggle_width(hwnd: HWND) {
    if hwnd.is_null() || unsafe { IsZoomed(hwnd) } != 0 {
        return;
    }
    let mut rect = RECT::default();
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if monitor.is_null()
        || unsafe {
            GetWindowRect(hwnd, &mut rect) == 0 || GetMonitorInfoW(monitor, &mut info) == 0
        }
    {
        return;
    }
    let original = RESTORE_WIDTH.get();
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let width = rect.right - rect.left;
    let requested = original.map_or_else(
        || width.saturating_mul(2),
        |(prior, prior_dpi)| {
            ((i64::from(prior) * i64::from(dpi) + i64::from(prior_dpi) / 2) / i64::from(prior_dpi))
                as i32
        },
    );
    let (left, target) = width_target(rect.left, width, requested, info.rcWork);
    if unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            left,
            rect.top,
            target,
            rect.bottom - rect.top,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    } != 0
    {
        RESTORE_WIDTH.set(if original.is_some() {
            None
        } else {
            Some((width, dpi))
        });
    }
}

const PAINT_TIMER: usize = 0x435250;
thread_local! {
    static PAINT_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub fn schedule_repaint(deadline: Option<Instant>) {
    let hwnd = instance::own_window();
    if hwnd.is_null() || PAINT_DEADLINE.get() == deadline {
        return;
    }
    clear_timer(hwnd);
    if let Some(deadline) = deadline {
        let millis = deadline
            .saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000);
        if unsafe {
            SetTimer(
                hwnd,
                PAINT_TIMER,
                millis.clamp(1, u128::from(u32::MAX)) as u32,
                None,
            )
        } != 0
        {
            PAINT_DEADLINE.set(Some(deadline));
        }
    }
}

fn clear_timer(hwnd: HWND) {
    if PAINT_DEADLINE.take().is_some() {
        unsafe {
            KillTimer(hwnd, PAINT_TIMER);
        }
    }
}

#[derive(Clone, Copy)]
struct Drag {
    hit: u32,
    start: POINT,
    rect: RECT,
    dpi: i32,
}

pub fn set_title_bar(show: bool) {
    HAS_TITLE_BAR.store(show, Ordering::Relaxed);
}

pub fn install(show_title_bar: bool) -> bool {
    set_title_bar(show_title_bar);
    let window = instance::own_window();
    let installed = !window.is_null()
        && unsafe { SetWindowSubclass(window, Some(resize_proc), SUBCLASS_ID, 0) != 0 };
    if installed {
        instance::register_window(window);
        sync_input_hooks(window);
    }
    installed
}

fn sync_input_hooks(hwnd: HWND) {
    crate::hotkey::window_visibility_changed(unsafe {
        IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0
    });
}

fn point(l: LPARAM) -> POINT {
    POINT {
        x: (l as u16 as i16) as i32,
        y: ((l as usize >> 16) as u16 as i16) as i32,
    }
}

unsafe extern "system" fn resize_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if msg >= 0xc000 && msg == instance::wake_message() {
        crate::hotkey::summon_from_instance();
        return 0;
    }
    match msg {
        WM_TIMER if w == working_set::TIMER => {
            working_set::elapsed(hwnd);
            return 0;
        }
        WM_SHOWWINDOW if w != 0 => working_set::shown(hwnd),
        WM_WINDOWPOSCHANGED
            if l != 0
                && unsafe {
                    (*(l as *const WINDOWPOS)).flags
                        & windows_sys::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW
                        != 0
                } =>
        {
            working_set::shown(hwnd)
        }
        WM_TIMER if w == PAINT_TIMER => {
            if let Some(deadline) = PAINT_DEADLINE.get() {
                clear_timer(hwnd);
                if unsafe { IsWindowVisible(hwnd) } != 0 {
                    if Instant::now() < deadline {
                        // WM_TIMER is tick-based and can arrive early relative to QPC.
                        schedule_repaint(Some(deadline));
                    } else {
                        instance::post_ui_frame(hwnd);
                    }
                }
            }
            return 0;
        }
        WM_SHOWWINDOW if w == 0 => {
            working_set::hidden(hwnd);
            clear_timer(hwnd);
            // Windows may suppress a normal invalidation on a hidden HWND.
            // Deliver one final event so eframe leaves its redraw Poll state.
            instance::post_ui_frame(hwnd);
        }
        WM_WINDOWPOSCHANGED
            if l != 0 && unsafe { (*(l as *const WINDOWPOS)).flags & SWP_HIDEWINDOW != 0 } =>
        {
            working_set::hidden(hwnd);
            clear_timer(hwnd);
            instance::post_ui_frame(hwnd);
        }
        WM_NCRBUTTONUP if w == HTCAPTION as WPARAM => {
            toggle_width(hwnd);
            return 0;
        }
        WM_MOUSEACTIVATE if instance::is_passive() => return MA_NOACTIVATE as LRESULT,
        WM_STYLECHANGING if instance::is_passive() && w as i32 == GWL_EXSTYLE && l != 0 => {
            // winit reapplies its base styles on visibility changes.
            unsafe {
                (*(l as *mut STYLESTRUCT)).styleNew |= WS_EX_NOACTIVATE;
            }
            return 0;
        }
        WM_WINDOWPOSCHANGING if instance::is_passive() && l != 0 => unsafe {
            (*(l as *mut WINDOWPOS)).flags |= SWP_NOACTIVATE;
        },
        WM_NCHITTEST | WM_NCLBUTTONDOWN
            if !HAS_TITLE_BAR.load(Ordering::Relaxed) && unsafe { IsZoomed(hwnd) } == 0 =>
        {
            let at = point(l);
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
                if let Some(hit) = resize_hit(rect, at, (12 * dpi + 95) / 96) {
                    if msg == WM_NCHITTEST {
                        return hit as LRESULT;
                    }
                    if w == hit as WPARAM {
                        // Keep the resize in the client event loop, independent of the
                        // system modal sizing loop and winit's window frame policy.
                        unsafe {
                            SetCapture(hwnd);
                        }
                        if unsafe { GetCapture() } == hwnd {
                            DRAG.set(Some(Drag {
                                hit,
                                start: at,
                                rect,
                                dpi,
                            }));
                            return 0;
                        }
                    }
                }
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONUP if DRAG.get().is_some() => {
            if let Some(drag) = DRAG.get() {
                let mut at = point(l);
                if unsafe { ClientToScreen(hwnd, &mut at) } != 0 {
                    let r = drag.bounds(at);
                    unsafe {
                        SetWindowPos(
                            hwnd,
                            std::ptr::null_mut(),
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                            SWP_NOACTIVATE | SWP_NOZORDER,
                        );
                    }
                }
            }
            if msg == WM_LBUTTONUP {
                DRAG.set(None);
                unsafe {
                    ReleaseCapture();
                }
            }
            return 0;
        }
        WM_CAPTURECHANGED => DRAG.set(None),
        WM_CANCELMODE | WM_NCDESTROY => {
            if DRAG.replace(None).is_some() && unsafe { GetCapture() } == hwnd {
                unsafe {
                    ReleaseCapture();
                }
            }
            if msg == WM_NCDESTROY {
                working_set::shown(hwnd);
                clear_timer(hwnd);
                unsafe {
                    RemoveWindowSubclass(hwnd, Some(resize_proc), SUBCLASS_ID);
                }
            }
        }
        _ => {}
    }
    let result = unsafe { DefSubclassProc(hwnd, msg, w, l) };
    match msg {
        WM_NCDESTROY => {
            instance::unregister_window(hwnd);
            crate::hotkey::window_visibility_changed(false);
        }
        WM_SHOWWINDOW | WM_SIZE => sync_input_hooks(hwnd),
        WM_WINDOWPOSCHANGED if l != 0 && unsafe {
            (*(l as *const WINDOWPOS)).flags
                & (SWP_HIDEWINDOW | windows_sys::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW)
                != 0
        } => sync_input_hooks(hwnd),
        _ => {}
    }
    result
}

fn resize_hit(r: RECT, p: POINT, grip: i32) -> Option<u32> {
    if !(r.left..r.right).contains(&p.x) || !(r.top..r.bottom).contains(&p.y) {
        return None;
    }
    let h = if p.x - r.left < grip {
        -1
    } else if r.right - p.x <= grip {
        1
    } else {
        0
    };
    let v = if p.y - r.top < grip {
        -1
    } else if r.bottom - p.y <= grip {
        1
    } else {
        0
    };
    match (h, v) {
        (-1, -1) => Some(HTTOPLEFT),
        (0, -1) => Some(HTTOP),
        (1, -1) => Some(HTTOPRIGHT),
        (-1, 0) => Some(HTLEFT),
        (1, 0) => Some(HTRIGHT),
        (-1, 1) => Some(HTBOTTOMLEFT),
        (0, 1) => Some(HTBOTTOM),
        (1, 1) => Some(HTBOTTOMRIGHT),
        _ => None,
    }
}

impl Drag {
    fn bounds(self, at: POINT) -> RECT {
        let mut r = self.rect;
        let dx = at.x - self.start.x;
        let dy = at.y - self.start.y;
        let min_w = 320 * self.dpi / 96;
        let min_h = 300 * self.dpi / 96;
        match self.hit {
            HTLEFT | HTTOPLEFT | HTBOTTOMLEFT => r.left = (r.left + dx).min(r.right - min_w),
            HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT => r.right = (r.right + dx).max(r.left + min_w),
            _ => {}
        }
        match self.hit {
            HTTOP | HTTOPLEFT | HTTOPRIGHT => r.top = (r.top + dy).min(r.bottom - min_h),
            HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT => {
                r.bottom = (r.bottom + dy).max(r.top + min_h)
            }
            _ => {}
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASES: [(i32, i32, u32, i32, i32); 8] = [
        (5, 5, HTTOPLEFT, -1, -1),
        (200, 5, HTTOP, 0, -1),
        (395, 5, HTTOPRIGHT, 1, -1),
        (5, 200, HTLEFT, -1, 0),
        (395, 200, HTRIGHT, 1, 0),
        (5, 395, HTBOTTOMLEFT, -1, 1),
        (200, 395, HTBOTTOM, 0, 1),
        (395, 395, HTBOTTOMRIGHT, 1, 1),
    ];

    #[test]
    fn all_eight_handles_resize_only_the_dragged_sides() {
        let r = RECT {
            left: -500,
            top: -500,
            right: -100,
            bottom: -100,
        };
        for (x, y, hit, h, v) in CASES {
            let start = POINT {
                x: r.left + x,
                y: r.top + y,
            };
            assert_eq!(resize_hit(r, start, 12), Some(hit));
            let out = Drag {
                hit,
                start,
                rect: r,
                dpi: 96,
            }
            .bounds(POINT {
                x: start.x + 40 * h,
                y: start.y + 35 * v,
            });
            assert_eq!(
                (out.left, out.top, out.right, out.bottom),
                (
                    r.left - if h < 0 { 40 } else { 0 },
                    r.top - if v < 0 { 35 } else { 0 },
                    r.right + if h > 0 { 40 } else { 0 },
                    r.bottom + if v > 0 { 35 } else { 0 },
                )
            );
        }
        assert_eq!(resize_hit(r, POINT { x: -300, y: -300 }, 12), None);
    }

    #[test]
    #[ignore = "requires the isolated Windows desktop fixture"]
    fn eight_native_drags_change_actual_window_rect() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, WS_POPUP,
        };

        fn pack(x: i32, y: i32) -> LPARAM {
            ((x as u16 as u32) | ((y as u16 as u32) << 16)) as LPARAM
        }

        assert_eq!(std::env::var("CLIPRUST_ISOLATED_TEST").as_deref(), Ok("1"));
        let class: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                WS_POPUP,
                50,
                50,
                400,
                400,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!hwnd.is_null());
            set_title_bar(false);
            assert_ne!(
                SetWindowSubclass(hwnd, Some(resize_proc), SUBCLASS_ID, 0),
                0
            );
            assert_eq!(
                SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0),
                MA_NOACTIVATE as LRESULT
            );
            let mut styles = STYLESTRUCT::default();
            SendMessageW(
                hwnd,
                WM_STYLECHANGING,
                GWL_EXSTYLE as WPARAM,
                &mut styles as *mut _ as LPARAM,
            );
            assert_ne!(styles.styleNew & WS_EX_NOACTIVATE, 0);
            for (x, y, hit, h, v) in CASES {
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    50,
                    50,
                    400,
                    400,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
                let down = pack(50 + x, 50 + y);
                assert_eq!(SendMessageW(hwnd, WM_NCHITTEST, 0, down), hit as LRESULT);
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, hit as WPARAM, down);
                assert_eq!(GetCapture(), hwnd);
                SendMessageW(hwnd, WM_MOUSEMOVE, 1, pack(x + 40 * h, y + 35 * v));
                let mut actual = RECT::default();
                assert_ne!(GetWindowRect(hwnd, &mut actual), 0);
                assert_eq!(actual.right - actual.left, 400 + 40 * h.abs());
                assert_eq!(actual.bottom - actual.top, 400 + 35 * v.abs());
                let end = pack(50 + x + 40 * h - actual.left, 50 + y + 35 * v - actual.top);
                SendMessageW(hwnd, WM_LBUTTONUP, 0, end);
                assert!(GetCapture().is_null());
                SendMessageW(hwnd, WM_MOUSEMOVE, 0, pack(x + 100 * h, y + 100 * v));
                let mut released = RECT::default();
                assert_ne!(GetWindowRect(hwnd, &mut released), 0);
                assert_eq!(
                    (released.left, released.top, released.right, released.bottom),
                    (actual.left, actual.top, actual.right, actual.bottom)
                );
            }
            DestroyWindow(hwnd);
        }
    }
}
