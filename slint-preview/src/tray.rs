//! The icon in the notification area: Revka keeps running there when its window is closed.
//! Click it to open Revka; right-click for a menu. Also shows Windows' pop-up notes (low batteries).

pub enum Event {
    Open,
    /// The user clicked a pop-up note.
    NoteClicked,
    Overlay,
    Quit,
}

#[cfg(windows)]
mod imp {
    use super::Event;
    use std::sync::{Mutex, OnceLock};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const CALLBACK: u32 = WM_APP + 1;
    const NOTE: u32 = WM_APP + 2;
    /// Another copy of Revka was started: open this one's window instead.
    const SHOW: u32 = WM_APP + 3;
    const ID_OPEN: usize = 1;
    const ID_OVERLAY: usize = 2;
    const ID_QUIT: usize = 3;

    struct State {
        on_event: Box<dyn Fn(Event) + Send>,
        overlay_on: Box<dyn Fn() -> bool + Send>,
        icon: isize,
        /// Title, text, and whether it's a warning.
        note: Option<(String, String, bool)>,
    }

    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    static HWND_: OnceLock<isize> = OnceLock::new();
    static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

    fn wide<const N: usize>(s: &str) -> [u16; N] {
        let mut out = [0u16; N];
        for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
            out[i] = c;
        }
        out
    }

    /// A Windows icon from a PNG (straight alpha).
    fn icon_from_png(bytes: &[u8]) -> Option<HICON> {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        if info.color_type != png::ColorType::Rgba {
            return None;
        }
        let (w, h) = (info.width as i32, info.height as i32);
        unsafe {
            let bmi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
            let dc = GetDC(None);
            let mut bits = std::ptr::null_mut();
            let color = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            ReleaseDC(None, dc);
            let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            for (i, c) in buf[..(w * h * 4) as usize].chunks_exact(4).enumerate() {
                px[i * 4] = c[2];
                px[i * 4 + 1] = c[1];
                px[i * 4 + 2] = c[0];
                px[i * 4 + 3] = c[3];
            }
            let mask = CreateBitmap(w, h, 1, 1, None);
            let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
            let icon = CreateIconIndirect(&ii).ok();
            let _ = DeleteObject(color.into());
            let _ = DeleteObject(mask.into());
            icon
        }
    }

    fn data(hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
    }

    unsafe fn add(hwnd: HWND) {
        let icon = STATE.get().map(|s| s.lock().unwrap().icon).unwrap_or(0);
        let mut d = data(hwnd);
        d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        d.uCallbackMessage = CALLBACK;
        d.hIcon = HICON(icon as *mut _);
        d.szTip = wide("Revka");
        let _ = Shell_NotifyIconW(NIM_ADD, &d);
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
    }

    fn send(e: Event) {
        if let Some(s) = STATE.get() {
            (s.lock().unwrap().on_event)(e);
        }
    }

    unsafe fn menu(hwnd: HWND) {
        let Ok(m) = CreatePopupMenu() else { return };
        let overlay = STATE.get().is_some_and(|s| (s.lock().unwrap().overlay_on)());
        let _ = AppendMenuW(m, MF_STRING | MF_DEFAULT, ID_OPEN, w!("Open Revka"));
        let _ = AppendMenuW(m, MF_STRING | if overlay { MF_CHECKED } else { MF_UNCHECKED }, ID_OVERLAY, w!("Overlay\tCtrl+Shift+O"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, ID_QUIT, w!("Quit Revka"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Without this the menu doesn't close when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(m);
        match id {
            ID_OPEN => send(Event::Open),
            ID_OVERLAY => send(Event::Overlay),
            ID_QUIT => send(Event::Quit),
            _ => {}
        }
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if Some(&msg) == TASKBAR_CREATED.get() {
            // Explorer restarted: put the icon back.
            add(hwnd);
            return LRESULT(0);
        }
        match msg {
            CALLBACK => {
                let event = (lp.0 & 0xFFFF) as u32;
                match event {
                    WM_LBUTTONUP | 0x400 | 0x401 => send(Event::Open), // click, NIN_SELECT, NIN_KEYSELECT
                    0x405 => send(Event::NoteClicked),                   // NIN_BALLOONUSERCLICK
                    WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            NOTE => {
                let note = STATE.get().and_then(|s| s.lock().unwrap().note.take());
                if let Some((title, text, warn)) = note {
                    let mut d = data(hwnd);
                    d.uFlags = NIF_INFO;
                    d.szInfoTitle = wide(&title);
                    d.szInfo = wide(&text);
                    d.dwInfoFlags = if warn { NIIF_WARNING } else { NIIF_INFO };
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
                }
                LRESULT(0)
            }
            SHOW => {
                send(Event::Open);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }

    pub fn start(on_event: Box<dyn Fn(Event) + Send>, overlay_on: Box<dyn Fn() -> bool + Send>) {
        std::thread::spawn(move || unsafe {
            let icon = icon_from_png(include_bytes!("../res/icon/gamekit-16.png"))
                .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
                .map_or(0, |i| i.0 as isize);
            let _ = STATE.set(Mutex::new(State { on_event, overlay_on, icon, note: None }));
            let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            let Ok(inst) = GetModuleHandleW(None) else { return };
            let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: w!("RevkaTray"), ..Default::default() };
            RegisterClassW(&class);
            let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("RevkaTray"), w!("Revka tray"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst.into()), None) else { return };
            let _ = HWND_.set(hwnd.0 as isize);
            add(hwnd);
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        });
    }

    /// A warning (like a low battery), as one of Revka's own notices.
    pub fn notify(title: &str, text: &str) {
        crate::notice::show(crate::notice::Kind::Warning, title, text);
    }

    /// News (an update), as one of Revka's own notices.
    pub fn inform(title: &str, text: &str) {
        crate::notice::show(crate::notice::Kind::Info, title, text);
    }

    /// A Windows balloon from the tray icon (no longer used: Revka's own notices replaced them).
    #[allow(dead_code)]
    fn note(title: &str, text: &str, warn: bool) {
        let (Some(s), Some(h)) = (STATE.get(), HWND_.get()) else { return };
        s.lock().unwrap().note = Some((title.to_string(), text.to_string(), warn));
        unsafe {
            let _ = PostMessageW(Some(HWND(*h as *mut _)), NOTE, WPARAM(0), LPARAM(0));
        }
    }

    /// When another copy is already running, asks it to open its window and returns true (this copy then quits).
    pub fn already_running() -> bool {
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        unsafe {
            let Ok(m) = CreateMutexW(None, false, w!("Local\\Revka.Running")) else { return false };
            if GetLastError() != ERROR_ALREADY_EXISTS {
                // Kept open for as long as Revka runs.
                std::mem::forget(m);
                return false;
            }
            if let Ok(h) = FindWindowW(w!("RevkaTray"), PCWSTR::null()) {
                let _ = PostMessageW(Some(h), SHOW, WPARAM(0), LPARAM(0));
            }
            true
        }
    }

    /// Takes the icon away (Revka is closing).
    pub fn remove() {
        if let Some(h) = HWND_.get() {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data(HWND(*h as *mut _)));
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Event;
    pub fn start(_on_event: Box<dyn Fn(Event) + Send>, _overlay_on: Box<dyn Fn() -> bool + Send>) {}
    pub fn notify(title: &str, text: &str) {
        crate::notice::show(crate::notice::Kind::Warning, title, text);
    }
    pub fn inform(title: &str, text: &str) {
        crate::notice::show(crate::notice::Kind::Info, title, text);
    }
    pub fn remove() {}
    pub fn already_running() -> bool {
        false
    }
}

pub use imp::{already_running, inform, notify, remove, start};
