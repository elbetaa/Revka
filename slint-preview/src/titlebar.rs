//! Revka's own title bar on Windows. The real window frame stays (so resizing, the shadow, Snap
//! and dragging work as usual); only the caption is taken away, and Revka draws that row itself.
//! Windows is told which parts of the row are for dragging and which spot is the maximise button
//! (so hovering it still shows Windows 11's Snap layouts).

use crate::AppWindow;

/// The caption row's height and each caption button's size, in logical pixels (match app.slint).
pub const ROW: f32 = 44.0;
pub const BUTTON_W: f32 = 46.0;
pub const BUTTON_H: f32 = 32.0;
/// The top bar's clickable parts: the groups (from x = TABS_X) and, left of the caption buttons,
/// the update button, readings and Settings. The rest of the bar moves the window.
pub const TABS_X: f32 = 140.0;
pub const TABS_W: f32 = 400.0;
pub const RIGHT_W: f32 = 480.0;

#[cfg(windows)]
mod imp {
    use super::*;
    use slint::ComponentHandle;
    use std::cell::{Cell, RefCell};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::*;

    thread_local! {
        static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) };
        static ATTACHED: Cell<isize> = const { Cell::new(0) };
        static HOVER: Cell<bool> = const { Cell::new(false) };
    }

    fn hwnd_of(ui: &AppWindow) -> Option<HWND> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let h = ui.window().window_handle();
        let h = h.window_handle().ok()?;
        match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(HWND(w.hwnd.get() as *mut _)),
            _ => None,
        }
    }

    /// Takes the caption over (once the window exists; safe to call again).
    pub fn attach(ui: &AppWindow) {
        let Some(hwnd) = hwnd_of(ui) else { return };
        if ATTACHED.with(|a| a.get()) == hwnd.0 as isize {
            return;
        }
        UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
        unsafe {
            if !SetWindowSubclass(hwnd, Some(proc), 1, 0).as_bool() {
                return;
            }
            ATTACHED.with(|a| a.set(hwnd.0 as isize));
            // Makes Windows ask for the frame again, without the caption.
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            ui.set_custom_titlebar(true);
            ui.set_win_maximized(IsZoomed(hwnd).as_bool());
        }
    }

    /// Tells the window (on its own thread, after the current message) what changed.
    fn update(f: impl FnOnce(&AppWindow) + Send + 'static) {
        if let Some(w) = UI.with(|u| u.borrow().clone()) {
            let _ = w.upgrade_in_event_loop(move |ui| f(&ui));
        }
    }

    fn set_hover(on: bool) {
        if HOVER.with(|h| h.replace(on)) != on {
            update(move |ui| ui.set_win_max_hover(on));
        }
    }

    unsafe fn scale(hwnd: HWND) -> f32 {
        GetDpiForWindow(hwnd).max(96) as f32 / 96.0
    }

    /// The frame's thickness at this window's scaling (what hangs off-screen when maximised).
    unsafe fn frame(hwnd: HWND) -> (i32, i32) {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        (GetSystemMetricsForDpi(SM_CXFRAME, dpi) + pad, GetSystemMetricsForDpi(SM_CYFRAME, dpi) + pad)
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
        match msg {
            // The client area takes the caption's place; the sides and bottom keep their frame.
            WM_NCCALCSIZE if wp.0 != 0 => {
                let p = lp.0 as *mut NCCALCSIZE_PARAMS;
                let top = (*p).rgrc[0].top;
                let r = DefSubclassProc(hwnd, msg, wp, lp);
                (*p).rgrc[0].top = top;
                if IsZoomed(hwnd).as_bool() {
                    // Maximised windows hang over the screen's edge by the frame's thickness.
                    (*p).rgrc[0].top += frame(hwnd).1;
                }
                r
            }
            WM_NCHITTEST => {
                let r = DefSubclassProc(hwnd, msg, wp, lp);
                if r.0 as u32 != HTCLIENT {
                    return r;
                }
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = ScreenToClient(hwnd, &mut pt);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let k = scale(hwnd);
                let maximized = IsZoomed(hwnd).as_bool();
                // The top edge has no frame of its own now: resizing from it is done here.
                if !maximized {
                    let band = frame(hwnd).1;
                    if pt.y < band {
                        return LRESULT(if pt.x < band * 2 { HTTOPLEFT } else if pt.x > rc.right - band * 2 { HTTOPRIGHT } else { HTTOP } as isize);
                    }
                }
                let row = (ROW * k) as i32;
                if pt.y >= row {
                    return r;
                }
                let (bw, bh) = ((BUTTON_W * k) as i32, (BUTTON_H * k) as i32);
                if pt.y < bh && pt.x >= rc.right - bw * 3 {
                    // Minimise and close are Revka's own buttons; maximise is Windows' (for Snap layouts).
                    let i = (rc.right - pt.x) / bw;
                    return LRESULT(if i == 1 { HTMAXBUTTON } else { HTCLIENT } as isize);
                }
                let x = pt.x as f32 / k;
                let right = (rc.right - bw * 3) as f32 / k;
                if (x >= TABS_X && x < TABS_X + TABS_W) || (x >= right - RIGHT_W && x < right) {
                    return r;
                }
                LRESULT(HTCAPTION as isize)
            }
            WM_NCMOUSEMOVE => {
                let over = wp.0 as u32 == HTMAXBUTTON;
                set_hover(over);
                if over {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
                DefSubclassProc(hwnd, msg, wp, lp)
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
                set_hover(false);
                DefSubclassProc(hwnd, msg, wp, lp)
            }
            // The maximise button: pressed here, so Windows doesn't draw its old button over Revka's.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wp.0 as u32 == HTMAXBUTTON => LRESULT(0),
            WM_NCLBUTTONUP if wp.0 as u32 == HTMAXBUTTON => {
                let _ = ShowWindow(hwnd, if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                LRESULT(0)
            }
            WM_SIZE => {
                let max = wp.0 as u32 == SIZE_MAXIMIZED;
                update(move |ui| ui.set_win_maximized(max));
                DefSubclassProc(hwnd, msg, wp, lp)
            }
            WM_ACTIVATE => {
                let active = (wp.0 & 0xFFFF) as u32 != WA_INACTIVE;
                update(move |ui| ui.set_win_active(active));
                DefSubclassProc(hwnd, msg, wp, lp)
            }
            _ => DefSubclassProc(hwnd, msg, wp, lp),
        }
    }

    pub fn minimize(ui: &AppWindow) {
        ui.window().set_minimized(true);
    }

    pub fn toggle_maximize(ui: &AppWindow) {
        if let Some(h) = hwnd_of(ui) {
            unsafe {
                let _ = ShowWindow(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
            }
        }
    }

    /// The same as Windows' own close button (so "keep running in the tray" applies).
    pub fn close(ui: &AppWindow) {
        if let Some(h) = hwnd_of(ui) {
            unsafe {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    use slint::ComponentHandle;
    pub fn attach(ui: &AppWindow) {
        // GAMEKIT_DEMO_TITLEBAR draws the row off Windows, to look at it.
        if std::env::var_os("GAMEKIT_DEMO_TITLEBAR").is_some() {
            ui.set_custom_titlebar(true);
        }
    }
    pub fn minimize(ui: &AppWindow) {
        ui.window().set_minimized(true);
    }
    pub fn toggle_maximize(ui: &AppWindow) {
        let m = !ui.window().is_maximized();
        ui.window().set_maximized(m);
        ui.set_win_maximized(m);
    }
    pub fn close(_ui: &AppWindow) {}
}

pub use imp::{attach, close, minimize, toggle_maximize};
