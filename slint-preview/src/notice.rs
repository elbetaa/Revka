//! Revka's own notices: a small card that drops in from a corner of the screen you're using (chosen
//! in Settings), stays a few seconds and slides away, with a sound if you want one. Every notice the
//! app gives (clip saved, low battery, updates) comes this way, also over games, where Windows' own
//! notifications are held back. The card never takes focus; it takes clicks only when it has
//! something to open, and never over a game.
//!
//! Nothing runs until the first notice: then one small window and its thread, which sleep between
//! notices.

use serde::{Deserialize, Serialize};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NoticeConf {
    /// 0 top right, 1 top left, 2 bottom right, 3 bottom left.
    pub corner: i32,
    /// 0 off, 1 click, 2 pop, 3 chime, 4 Windows' notification sound, 5 the user's own file.
    pub sound: i32,
    /// 0 to 100.
    pub volume: i32,
    /// A .wav file, for sound 5.
    pub sound_file: String,
}

impl Default for NoticeConf {
    fn default() -> Self {
        Self { corner: 0, sound: 2, volume: 60, sound_file: String::new() }
    }
}

pub const CORNERS: [&str; 4] = ["Top right", "Top left", "Bottom right", "Bottom left"];
pub const SOUNDS: [&str; 6] = ["Off", "Click", "Pop", "Chime", "Windows notification sound", "Your own sound (.wav)"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Something finished (green tick).
    Done,
    /// News (blue).
    Info,
    /// Needs attention (amber).
    Warning,
}

/// What clicking the card opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    None,
    /// The Replay library, new clips only.
    NewClips,
    /// Revka's window.
    Open,
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub kind: Kind,
    pub title: String,
    pub text: String,
    pub action: Action,
}

static CONF: Mutex<Option<NoticeConf>> = Mutex::new(None);
static CLICK: OnceLock<Box<dyn Fn(Action) + Send + Sync>> = OnceLock::new();

pub fn configure(c: &NoticeConf) {
    *CONF.lock().unwrap() = Some(c.clone());
}

fn conf() -> NoticeConf {
    CONF.lock().unwrap().clone().unwrap_or_default()
}

/// What happens when a card with an action is clicked (set once by the window).
pub fn on_click(f: impl Fn(Action) + Send + Sync + 'static) {
    let _ = CLICK.set(Box::new(f));
}

fn clicked(a: Action) {
    if let Some(f) = CLICK.get() {
        f(a);
    }
}

pub fn show(kind: Kind, title: &str, text: &str) {
    show_action(kind, title, text, Action::None);
}

pub fn show_action(kind: Kind, title: &str, text: &str, action: Action) {
    crate::devlog::log("notice", &format!("{kind:?}: {title} | {text}"));
    let n = Notice { kind, title: title.to_string(), text: text.to_string(), action };
    #[cfg(windows)]
    win::push(n);
    #[cfg(not(windows))]
    eprintln!("[notice] {}: {}", n.title, n.text);
}

/// The "Try it" button: a sample notice where it will show, with the sound.
pub fn test() {
    let c = conf();
    show(Kind::Done, "Clip saved", &format!("This is how Revka's notices look, in the {} corner.", CORNERS[c.corner.clamp(0, 3) as usize].to_lowercase()));
}

// ------------------------------------------------------------------ sounds

const RATE: u32 = 44_100;

/// One of the built-in sounds, made here (so they cost no files).
fn synth(which: i32) -> Vec<f32> {
    use std::f32::consts::TAU;
    let len = |s: f32| (s * RATE as f32) as usize;
    match which {
        // Click: a short, bright tick.
        1 => (0..len(0.035))
            .map(|i| {
                let t = i as f32 / RATE as f32;
                (TAU * 2400.0 * t).sin() * (-t / 0.0035).exp() + 0.5 * (TAU * 1200.0 * t).sin() * (-t / 0.006).exp()
            })
            .collect(),
        // Pop: a quick rising blip.
        2 => {
            let mut phase = 0.0f32;
            (0..len(0.10))
                .map(|i| {
                    let t = i as f32 / RATE as f32;
                    let f = 420.0 + 560.0 * (1.0 - (-t / 0.02).exp());
                    phase += TAU * f / RATE as f32;
                    phase.sin() * (1.0 - (-t / 0.002).exp()) * (-t / 0.03).exp()
                })
                .collect()
        }
        // Chime: two soft bell notes.
        _ => (0..len(0.55))
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let note = |f: f32, start: f32| {
                    let u = t - start;
                    if u < 0.0 {
                        return 0.0;
                    }
                    let env = (1.0 - (-u / 0.004).exp()) * (-u / 0.13).exp();
                    ((TAU * f * u).sin() + 0.25 * (TAU * 2.0 * f * u).sin()) * env
                };
                note(1046.5, 0.0) + note(1568.0, 0.09)
            })
            .collect(),
    }
}

/// A .wav file in memory (16-bit mono).
fn wav(samples: &[i16]) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut v = Vec::with_capacity(44 + data as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&RATE.to_le_bytes());
    v.extend_from_slice(&(RATE * 2).to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

/// The user's .wav, its 16-bit samples turned down to the volume (other formats play as they are).
fn own_sound(path: &str, volume: f32) -> Option<Vec<u8>> {
    let mut b = std::fs::read(path).ok().filter(|b| b.len() > 44 && b.len() < 8 * 1024 * 1024 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE")?;
    let (mut pos, mut pcm16) = (12usize, false);
    while pos + 8 <= b.len() {
        let id = [b[pos], b[pos + 1], b[pos + 2], b[pos + 3]];
        let size = u32::from_le_bytes([b[pos + 4], b[pos + 5], b[pos + 6], b[pos + 7]]) as usize;
        let body = pos + 8;
        if &id == b"fmt " && body + 16 <= b.len() {
            pcm16 = u16::from_le_bytes([b[body], b[body + 1]]) == 1 && u16::from_le_bytes([b[body + 14], b[body + 15]]) == 16;
        }
        if &id == b"data" && pcm16 {
            let end = (body + size).min(b.len());
            for s in b[body..end].chunks_exact_mut(2) {
                let v = (i16::from_le_bytes([s[0], s[1]]) as f32 * volume) as i16;
                s.copy_from_slice(&v.to_le_bytes());
            }
            break;
        }
        pos = body + size + (size & 1);
    }
    Some(b)
}

/// Plays the chosen sound (nothing for Off).
pub fn play_sound(c: &NoticeConf) {
    let volume = c.volume.clamp(0, 100) as f32 / 100.0;
    let bytes = match c.sound {
        1..=3 => {
            let s = synth(c.sound);
            let peak = s.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1e-6);
            let k = 0.85 * volume / peak;
            Some(wav(&s.iter().map(|v| (v * k * 32767.0) as i16).collect::<Vec<_>>()))
        }
        5 => own_sound(&c.sound_file, volume),
        _ => None,
    };
    #[cfg(windows)]
    win::play(c.sound, bytes);
    #[cfg(not(windows))]
    let _ = bytes;
}

/// Picks a .wav file (on its own thread; `done` gets the path, or None if cancelled).
pub fn pick_sound(done: impl FnOnce(Option<String>) + Send + 'static) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        let r = win::pick_wav();
        #[cfg(not(windows))]
        let r = None;
        done(r);
    });
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_FLAGS, SND_MEMORY, SND_NODEFAULT};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::*;

    static QUEUE: Mutex<VecDeque<Notice>> = Mutex::new(VecDeque::new());
    static WINDOW: OnceLock<isize> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    /// The sound playing from memory: kept until the next one replaces it.
    static SOUND: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    const WAKE: u32 = WM_APP + 1;
    const TIMER: usize = 1;
    const IN_MS: f32 = 220.0;
    const OUT_MS: f32 = 180.0;

    pub fn push(n: Notice) {
        {
            let mut q = QUEUE.lock().unwrap();
            // The same notice twice in a row (two quick saves) shows once.
            if q.back().is_some_and(|b| b.title == n.title && b.text == n.text) {
                return;
            }
            q.push_back(n);
        }
        STARTED.call_once(|| {
            std::thread::Builder::new().name("notices".into()).spawn(|| unsafe { run() }).ok();
        });
        if let Some(h) = WINDOW.get() {
            unsafe {
                let _ = PostMessageW(Some(HWND(*h as *mut _)), WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn play(which: i32, bytes: Option<Vec<u8>>) {
        unsafe {
            // Stop what's playing before its memory goes.
            let _ = PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0));
            match (which, bytes) {
                (4, _) => {
                    let _ = PlaySoundW(w!("Notification.Default"), None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT);
                }
                (_, Some(b)) => {
                    let mut s = SOUND.lock().unwrap();
                    *s = b;
                    let _ = PlaySoundW(PCWSTR(s.as_ptr() as *const u16), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
                }
                _ => {}
            }
        }
    }

    pub fn pick_wav() -> Option<String> {
        use windows::Win32::System::Com::*;
        use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
        use windows::Win32::UI::Shell::*;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
            let opts = d.GetOptions().ok()?;
            d.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST).ok()?;
            let _ = d.SetTitle(&HSTRING::from("Choose a sound for Revka's notices"));
            let filters = [COMDLG_FILTERSPEC { pszName: w!("Sounds (*.wav)"), pszSpec: w!("*.wav") }];
            let _ = d.SetFileTypes(&filters);
            d.Show(Some(GetForegroundWindow())).ok()?;
            let item = d.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
    }

    // ---------------------------------------------------------------- the window

    enum Phase {
        In,
        Hold(Duration),
        Out,
    }

    struct Showing {
        n: Notice,
        dc: HDC,
        bitmap: HBITMAP,
        old: HGDIOBJ,
        size: SIZE,
        target: POINT,
        /// How far it travels in: up from below the screen's top edge, or down to the bottom one.
        slide: i32,
        phase: Phase,
        since: Instant,
    }

    struct Engines {
        d2d: ID2D1Factory,
        dwrite: IDWriteFactory,
    }

    thread_local! {
        static SHOWING: RefCell<Option<Showing>> = const { RefCell::new(None) };
        static ENGINES: RefCell<Option<Engines>> = const { RefCell::new(None) };
    }

    unsafe fn run() {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let instance = HINSTANCE(module.0);
        let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance, lpszClassName: w!("RevkaNotice"), hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&class);
        let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("RevkaNotice"),
            w!("Revka notice"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(instance),
            None,
        ) else {
            return;
        };
        let _ = WINDOW.set(h.0 as isize);
        let d2d: Result<ID2D1Factory, _> = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None);
        let dwrite: Result<IDWriteFactory, _> = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED);
        if let (Ok(d2d), Ok(dwrite)) = (d2d, dwrite) {
            ENGINES.with(|e| *e.borrow_mut() = Some(Engines { d2d, dwrite }));
        }
        next(h);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WAKE => {
                let busy = SHOWING.with(|s| {
                    let mut s = s.borrow_mut();
                    let Some(sh) = s.as_mut() else { return false };
                    // Another one waits: this one leaves sooner.
                    if let Phase::Hold(d) = sh.phase {
                        let left = d.saturating_sub(sh.since.elapsed());
                        if left > Duration::from_millis(700) {
                            sh.phase = Phase::Hold(sh.since.elapsed() + Duration::from_millis(700));
                        }
                    }
                    true
                });
                if !busy {
                    next(h);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                step(h);
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP => {
                let action = SHOWING.with(|s| {
                    let mut s = s.borrow_mut();
                    let sh = s.as_mut()?;
                    if !matches!(sh.phase, Phase::Out) {
                        sh.phase = Phase::Out;
                        sh.since = Instant::now();
                    }
                    Some(sh.n.action)
                });
                if let Some(a) = action.filter(|a| *a != Action::None) {
                    clicked(a);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }

    /// The screen you're using: the one the window in front is on, and the part of it to use
    /// (all of it under a full-screen game, else the part the taskbar leaves).
    unsafe fn screen() -> (RECT, f32, bool) {
        let fg = GetForegroundWindow();
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let mut r = RECT::default();
        let full = !fg.0.is_null() && GetWindowRect(fg, &mut r).is_ok() && {
            let m = mi.rcMonitor;
            r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (if full { mi.rcMonitor } else { mi.rcWork }, dx.max(96) as f32 / 96.0, full)
    }

    /// Starts the next notice, if any.
    unsafe fn next(h: HWND) {
        let Some(n) = QUEUE.lock().unwrap().pop_front() else {
            let _ = KillTimer(Some(h), TIMER);
            let _ = ShowWindow(h, SW_HIDE);
            return;
        };
        let c = conf();
        let (area, k, full) = screen();
        let Some((dc, bitmap, old, size)) = ENGINES.with(|e| e.borrow().as_ref().and_then(|e| draw(e, &n, k))) else { return };
        let margin = (16.0 * k) as i32;
        let corner = c.corner.clamp(0, 3);
        let x = if corner == 0 || corner == 2 { area.right - size.cx - margin } else { area.left + margin };
        let top = corner < 2;
        let y = if top { area.top + margin } else { area.bottom - size.cy - margin };
        let slide = if top { -(size.cy + margin) } else { size.cy + margin };
        // Clicks only for a notice that opens something, and never over a full-screen game.
        let clickable = n.action != Action::None && !full;
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let ex = if clickable { ex & !(WS_EX_TRANSPARENT.0 as isize) } else { ex | WS_EX_TRANSPARENT.0 as isize };
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex);
        // Longer text stays longer: 3.5 s, up to 7 s.
        let hold = Duration::from_millis((3500 + 35 * (n.title.len() + n.text.len()) as u64).min(7000));
        SHOWING.with(|s| *s.borrow_mut() = Some(Showing { n, dc, bitmap, old, size, target: POINT { x, y }, slide, phase: Phase::In, since: Instant::now() }));
        super::play_sound(&c);
        place(h, slide, 0);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        SetTimer(Some(h), TIMER, 15, None);
        HOLD.with(|x| x.set(hold));
    }

    thread_local! {
        static HOLD: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::from_millis(3500)) };
    }

    /// Moves the card `offset` pixels from its place, at this opacity.
    unsafe fn place(h: HWND, offset: i32, alpha: u8) {
        SHOWING.with(|s| {
            let s = s.borrow();
            let Some(sh) = s.as_ref() else { return };
            let pos = POINT { x: sh.target.x, y: sh.target.y + offset };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(h, None, Some(&pos), Some(&sh.size), Some(sh.dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        });
    }

    /// One frame of the animation.
    unsafe fn step(h: HWND) {
        enum Then {
            Draw(i32, u8),
            Done,
        }
        let then = SHOWING.with(|s| {
            let mut s = s.borrow_mut();
            let Some(sh) = s.as_mut() else { return Then::Done };
            let ms = sh.since.elapsed().as_secs_f32() * 1000.0;
            match sh.phase {
                Phase::In => {
                    let p = (ms / IN_MS).min(1.0);
                    let e = 1.0 - (1.0 - p).powi(3);
                    if p >= 1.0 {
                        sh.phase = Phase::Hold(HOLD.with(|x| x.get()));
                        sh.since = Instant::now();
                    }
                    Then::Draw(((1.0 - e) * sh.slide as f32) as i32, ((p * 2.0).min(1.0) * 255.0) as u8)
                }
                Phase::Hold(d) => {
                    if sh.since.elapsed() >= d {
                        sh.phase = Phase::Out;
                        sh.since = Instant::now();
                    }
                    // Games that take the top spot: stay above them.
                    let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                    Then::Draw(0, 255)
                }
                Phase::Out => {
                    let p = (ms / OUT_MS).min(1.0);
                    if p >= 1.0 {
                        return Then::Done;
                    }
                    Then::Draw((p * p * sh.slide as f32 * 0.6) as i32, ((1.0 - p) * 255.0) as u8)
                }
            }
        });
        match then {
            Then::Draw(offset, alpha) => place(h, offset, alpha),
            Then::Done => {
                let _ = ShowWindow(h, SW_HIDE);
                if let Some(sh) = SHOWING.with(|s| s.borrow_mut().take()) {
                    SelectObject(sh.dc, sh.old);
                    let _ = DeleteObject(sh.bitmap.into());
                    let _ = DeleteDC(sh.dc);
                }
                next(h);
            }
        }
    }

    fn rgb(c: u32, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: ((c >> 16) & 255) as f32 / 255.0, g: ((c >> 8) & 255) as f32 / 255.0, b: (c & 255) as f32 / 255.0, a }
    }

    /// Draws the card into a bitmap of its own (drawn once; the animation only moves it).
    unsafe fn draw(e: &Engines, n: &Notice, k: f32) -> Option<(HDC, HBITMAP, HGDIOBJ, SIZE)> {
        let px = |v: f32| (v * k).round();
        let (width, pad, icon) = (px(340.0), px(14.0), px(30.0));
        let text_x = pad + icon + px(12.0);
        let text_w = width - text_x - pad;
        let tf = e.dwrite.CreateTextFormat(w!("Segoe UI"), None, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px(14.0), w!("en-us")).ok()?;
        let bf = e.dwrite.CreateTextFormat(w!("Segoe UI"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px(12.5), w!("en-us")).ok()?;
        let title: Vec<u16> = n.title.encode_utf16().collect();
        let body: Vec<u16> = n.text.encode_utf16().collect();
        let tl = e.dwrite.CreateTextLayout(&title, &tf, text_w, px(60.0)).ok()?;
        let bl = e.dwrite.CreateTextLayout(&body, &bf, text_w, px(200.0)).ok()?;
        let (mut tm, mut bm) = (DWRITE_TEXT_METRICS::default(), DWRITE_TEXT_METRICS::default());
        let _ = tl.GetMetrics(&mut tm);
        let _ = bl.GetMetrics(&mut bm);
        let body_h = if n.text.is_empty() { 0.0 } else { bm.height.min(px(70.0)) };
        let gap = if n.text.is_empty() { 0.0 } else { px(2.0) };
        let height = (pad * 2.0 + (tm.height + gap + body_h).max(icon)).ceil();
        let size = SIZE { cx: width as i32, cy: height as i32 };

        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: size.cx, biHeight: -size.cy, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bitmap.into());
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        if let Ok(rt) = e.d2d.CreateDCRenderTarget(&props) {
            let rect = RECT { left: 0, top: 0, right: size.cx, bottom: size.cy };
            if rt.BindDC(dc, &rect).is_ok() {
                rt.BeginDraw();
                rt.Clear(Some(&rgb(0, 0.0)));
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let accent = match n.kind {
                    Kind::Done => 0x22c55e,
                    Kind::Info => 0x60a5fa,
                    Kind::Warning => 0xf59e0b,
                };
                let r = px(10.0);
                let card = D2D_RECT_F { left: 0.5, top: 0.5, right: size.cx as f32 - 0.5, bottom: size.cy as f32 - 0.5 };
                if let (Ok(bg), Ok(edge), Ok(white), Ok(grey), Ok(tint), Ok(col)) = (
                    rt.CreateSolidColorBrush(&rgb(0x1c1c1c, 0.97), None),
                    rt.CreateSolidColorBrush(&rgb(0xffffff, 0.10), None),
                    rt.CreateSolidColorBrush(&rgb(0xffffff, 1.0), None),
                    rt.CreateSolidColorBrush(&rgb(0xc8c8c8, 1.0), None),
                    rt.CreateSolidColorBrush(&rgb(accent, 0.18), None),
                    rt.CreateSolidColorBrush(&rgb(accent, 1.0), None),
                ) {
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card, radiusX: r, radiusY: r }, &bg);
                    rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card, radiusX: r, radiusY: r }, &edge, 1.0, None);
                    // The icon: a tinted circle with a tick, an "i" or a "!".
                    let (cx, cy) = (pad + icon / 2.0, pad + icon / 2.0);
                    rt.FillEllipse(&D2D1_ELLIPSE { point: windows_numerics::Vector2 { X: cx, Y: cy }, radiusX: icon / 2.0, radiusY: icon / 2.0 }, &tint);
                    let round = e
                        .d2d
                        .CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES { startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, dashCap: D2D1_CAP_STYLE_ROUND, lineJoin: D2D1_LINE_JOIN_ROUND, miterLimit: 1.0, dashStyle: D2D1_DASH_STYLE_SOLID, dashOffset: 0.0 }, None)
                        .ok();
                    let v = |x: f32, y: f32| windows_numerics::Vector2 { X: cx + px(x), Y: cy + px(y) };
                    let line = |a: windows_numerics::Vector2, b: windows_numerics::Vector2| rt.DrawLine(a, b, &col, px(2.2), round.as_ref());
                    let dot = |y: f32| rt.FillEllipse(&D2D1_ELLIPSE { point: v(0.0, y), radiusX: px(1.5), radiusY: px(1.5) }, &col);
                    match n.kind {
                        Kind::Done => {
                            line(v(-6.0, 0.5), v(-2.0, 4.5));
                            line(v(-2.0, 4.5), v(6.0, -4.0));
                        }
                        Kind::Info => {
                            dot(-5.5);
                            line(v(0.0, -1.5), v(0.0, 6.0));
                        }
                        Kind::Warning => {
                            line(v(0.0, -6.0), v(0.0, 1.5));
                            dot(6.0);
                        }
                    }
                    let ty = pad + ((icon - tm.height - gap - body_h) / 2.0).max(0.0);
                    rt.DrawTextLayout(windows_numerics::Vector2 { X: text_x, Y: ty }, &tl, &white, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    if !n.text.is_empty() {
                        rt.PushAxisAlignedClip(&D2D_RECT_F { left: text_x, top: ty + tm.height + gap, right: text_x + text_w, bottom: ty + tm.height + gap + body_h }, D2D1_ANTIALIAS_MODE_ALIASED);
                        rt.DrawTextLayout(windows_numerics::Vector2 { X: text_x, Y: ty + tm.height + gap }, &bl, &grey, D2D1_DRAW_TEXT_OPTIONS_NONE);
                        rt.PopAxisAlignedClip();
                    }
                }
                let _ = rt.EndDraw(None, None);
            }
        }
        Some((dc, bitmap, old, size))
    }
}
