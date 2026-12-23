//! The in-game overlay: a small see-through window that stays on top and lets clicks pass through.
//! Drawn on the CPU with Direct2D and DirectWrite (Windows' own text engine) at the screen's real
//! pixel size, so it stays sharp and the graphics card stays free for the game.
//!
//! Ctrl+Shift+O shows or hides it from anywhere.

pub mod config;
pub mod frames;
#[cfg(windows)]
pub mod etw;

use crate::hw::Snapshot;
use crate::sensors::Stats;
use crate::tools::network;
use config::{Metric, OverlayConf};
#[cfg(windows)]
use config::Corner;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub struct Sources {
    pub stats: Arc<Mutex<Stats>>,
    pub hw: Arc<Mutex<Snapshot>>,
    pub frames: Arc<frames::Frames>,
    pub ping: network::Shared,
    pub pinging: Arc<AtomicBool>,
    pub conf: Arc<Mutex<OverlayConf>>,
}

static SOURCES: OnceLock<Sources> = OnceLock::new();
/// The user's switch (also flipped by the hotkey).
static WANTED: AtomicBool = AtomicBool::new(false);
/// Whether it's on screen now (switch, and a game in front when that's asked for).
static SHOWN: AtomicBool = AtomicBool::new(false);
static GAME: Mutex<Option<String>> = Mutex::new(None);
/// The game's own window, once it has been in front while Game Boost has the game (kept while you
/// switch away): (process, window handle, Game Boost's name for the game). For Replay.
static GAME_FRONT: Mutex<Option<(u32, isize, String)>> = Mutex::new(None);

/// How long one redraw of the overlay takes on this PC (a running average, in microseconds; 0 =
/// not drawn yet). For the "What this costs" lines on the Overlay page.
static DRAW_US: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The overlay as last drawn, for replay clips: where on screen, its size, and its pixels
/// (premultiplied BGRA, top row first). None while it's hidden or kept out of clips.
pub struct ClipPicture {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}
/// The replay test's "overlay" check: shown whatever the settings, for the test's 10 s.
pub static SHOW_FOR_TEST: AtomicBool = AtomicBool::new(false);
/// A recording is drawing the overlay into its clips: only then is each picture copied for it.
pub static FOR_CLIPS_WANTED: AtomicBool = AtomicBool::new(false);
static FOR_CLIPS: Mutex<(u64, Option<Arc<ClipPicture>>)> = Mutex::new((0, None));

/// The overlay for replay clips and a number that changes whenever it does.
pub fn for_clips() -> (u64, Option<Arc<ClipPicture>>) {
    FOR_CLIPS.lock().unwrap().clone()
}

fn set_for_clips(p: Option<ClipPicture>) {
    let mut f = FOR_CLIPS.lock().unwrap();
    if p.is_none() && f.1.is_none() {
        return;
    }
    *f = (f.0 + 1, p.map(Arc::new));
}

pub fn draw_ms() -> Option<f32> {
    let us = DRAW_US.load(Ordering::Relaxed);
    (us > 0).then_some(us as f32 / 1000.0)
}

pub fn game_window() -> Option<(u32, isize, String)> {
    GAME_FRONT.lock().unwrap().clone()
}

pub fn start(s: Sources) {
    network::start(s.ping.clone(), s.pinging.clone());
    let _ = SOURCES.set(s);
    #[cfg(windows)]
    std::thread::spawn(|| unsafe { win::run() });
}

pub fn set_visible(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
}

/// The user's switch, which the hotkey can change.
pub fn is_wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

pub fn is_visible() -> bool {
    SHOWN.load(Ordering::Relaxed)
}

pub fn frames() -> Option<Arc<frames::Frames>> {
    SOURCES.get().map(|s| s.frames.clone())
}

/// The program in front whose frames are counted, if any.
pub fn game() -> Option<String> {
    GAME.lock().unwrap().clone()
}

/// One line of the overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub label: String,
    pub value: String,
    pub color: u32,
    /// A graph of frame times instead of text.
    pub graph: Option<Vec<f32>>,
}

/// The lines to show now, worked out from the readings.
pub fn rows(conf: &OverlayConf) -> Vec<Row> {
    let Some(s) = SOURCES.get() else { return Vec::new() };
    let st = s.stats.lock().unwrap().clone();
    let hw = s.hw.lock().unwrap().clone();
    let fr = s.frames.stats();
    let pings = s.ping.lock().unwrap().results.clone();
    let ps = network::stats(&pings);
    let u = |unit: &str| if conf.show_units { unit.to_string() } else { String::new() };
    let dash = || "—".to_string();
    let mut out = Vec::new();
    for it in conf.items.iter().filter(|i| i.enabled) {
        let (value, number): (String, Option<f32>) = match it.metric {
            Metric::Fps => (fr.as_ref().map_or_else(dash, |f| format!("{:.0}", f.fps)), None),
            Metric::FrameTime => (fr.as_ref().map_or_else(dash, |f| format!("{:.1}{}", f.frame_ms, u(" ms"))), None),
            Metric::OnePercentLow => (fr.as_ref().map_or_else(dash, |f| format!("{:.0}", f.low1)), None),
            Metric::PointOnePercentLow => (fr.as_ref().map_or_else(dash, |f| format!("{:.0}", f.low01)), None),
            Metric::LongestFrame => (fr.as_ref().map_or_else(dash, |f| format!("{:.1}{}", f.longest_ms, u(" ms"))), fr.as_ref().map(|f| f.longest_ms)),
            Metric::Api => (fr.as_ref().and_then(|f| f.api.clone()).unwrap_or_else(dash), None),
            Metric::FrameTimeGraph => {
                if let Some(f) = &fr {
                    out.push(Row { label: it.label.clone(), value: String::new(), color: conf.graph_color, graph: Some(f.recent.clone()) });
                }
                continue;
            }
            Metric::GpuLoad => (st.gpu_load.map_or_else(dash, |v| format!("{v:.0}{}", u(" %"))), st.gpu_load),
            Metric::GpuTemperature => (st.gpu_temp.map_or_else(dash, |v| format!("{v}{}", u(" °C"))), st.gpu_temp.map(|v| v as f32)),
            Metric::Vram => match (st.vram_used_gb, st.vram_total_gb) {
                (Some(a), Some(b)) => (format!("{a:.1}{}", u(&format!(" / {b:.0} GB"))), Some((a * 100.0 / b.max(0.1)) as f32)),
                _ => (dash(), None),
            },
            Metric::CpuLoad => (format!("{:.0}{}", st.cpu_load, u(" %")), Some(st.cpu_load)),
            Metric::CpuTemperature => (hw.cpu_c.map_or_else(dash, |v| format!("{v:.0}{}", u(" °C"))), hw.cpu_c),
            Metric::CpuPower => (hw.cpu_w.map_or_else(dash, |v| format!("{v:.0}{}", u(" W"))), hw.cpu_w),
            Metric::RamUsed => (format!("{:.1}{}", st.ram_used_gb, u(" GB")), None),
            Metric::RamPercent => {
                let p = st.ram_used_gb * 100.0 / st.ram_total_gb.max(0.1);
                (format!("{p:.0}{}", u(" %")), Some(p as f32))
            }
            Metric::Ping => match &ps {
                Some(p) if p.loss < 100.0 => (format!("{:.0}{}", p.avg, u(" ms")), Some(p.avg)),
                _ => (dash(), None),
            },
            Metric::PacketLoss => (ps.as_ref().map_or_else(dash, |p| format!("{:.0}{}", p.loss, u(" %"))), ps.as_ref().map(|p| p.loss)),
            Metric::GameName => (game().unwrap_or_else(dash), None),
            Metric::Clock => (clock(), None),
        };
        let warn = matches!((it.warn_above, number), (Some(w), Some(n)) if n > w);
        let color = if warn {
            conf.warn_color
        } else if matches!(it.metric, Metric::Fps) {
            conf.fps_color
        } else {
            it.color.unwrap_or(conf.value_color)
        };
        out.push(Row { label: it.label.clone(), value, color, graph: None });
    }
    out
}

fn clock() -> String {
    #[cfg(windows)]
    unsafe {
        let t = windows::Win32::System::SystemInformation::GetLocalTime();
        format!("{:02}:{:02}", t.wHour, t.wMinute)
    }
    #[cfg(not(windows))]
    {
        "12:00".into()
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::core::w;
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::GetDpiForMonitor;
    use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};
    use windows::Win32::UI::WindowsAndMessaging::*;

    const TIMER: usize = 1;
    const HOTKEY: i32 = 1;

    struct Engines {
        d2d: ID2D1Factory,
        dwrite: IDWriteFactory,
    }

    thread_local! {
        static ENGINES: std::cell::RefCell<Option<Engines>> = const { std::cell::RefCell::new(None) };
        static LAST_MS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        /// The timer's current interval: as fast as the chosen update rate while the overlay shows, else 250 ms.
        static TIMER_MS: std::cell::Cell<u32> = const { std::cell::Cell::new(250) };
        /// The crosshair's own window, and what it last drew (so it's drawn only when something changes).
        static CROSS: std::cell::Cell<Option<HWND>> = const { std::cell::Cell::new(None) };
        static CROSS_DRAWN: std::cell::RefCell<Option<(config::Crosshair, RECT, u32)>> = const { std::cell::RefCell::new(None) };
        /// Kept out of screen captures (only for the replay test, which draws the overlay itself).
        static EXCLUDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    pub unsafe fn run() {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let instance = HINSTANCE(module.0);
        let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance, lpszClassName: w!("RevkaOverlay2"), ..Default::default() };
        RegisterClassW(&class);
        let Ok(h) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("RevkaOverlay2"),
            w!("Revka overlay"),
            WS_POPUP,
            16,
            16,
            10,
            10,
            None,
            None,
            Some(instance),
            None,
        ) else {
            return;
        };
        // The crosshair: another see-through, click-through window.
        let cross_class = WNDCLASSW { lpfnWndProc: Some(cross_proc), hInstance: instance, lpszClassName: w!("RevkaCrosshair"), ..Default::default() };
        RegisterClassW(&cross_class);
        if let Ok(c) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("RevkaCrosshair"),
            w!("Revka crosshair"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(instance),
            None,
        ) {
            CROSS.with(|x| x.set(Some(c)));
        }
        let d2d: Result<ID2D1Factory, _> = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None);
        let dwrite: Result<IDWriteFactory, _> = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED);
        if let (Ok(d2d), Ok(dwrite)) = (d2d, dwrite) {
            ENGINES.with(|e| *e.borrow_mut() = Some(Engines { d2d, dwrite }));
        }
        // Ctrl+Shift+O from anywhere.
        let _ = RegisterHotKey(Some(h), HOTKEY, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 'O' as u32);
        SetTimer(Some(h), TIMER, 250, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe extern "system" fn cross_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        DefWindowProcW(h, msg, wp, lp)
    }

    unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_HOTKEY if wp.0 as i32 == HOTKEY => {
                WANTED.store(!WANTED.load(Ordering::Relaxed), Ordering::Relaxed);
                tick(h, true);
                LRESULT(0)
            }
            WM_TIMER => {
                tick(h, false);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }

    /// The program in front: its process id, name, and whether its window covers the whole screen.
    unsafe fn foreground() -> Option<(u32, String, bool)> {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let name = process_name(pid)?;
        if ["explorer", "ShellExperienceHost", "StartMenuExperienceHost", "SearchHost", "LockApp", "TextInputHost"].iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            return None;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(fg, &mut r);
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let m = mi.rcMonitor;
        let full = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        Some((pid, name, full))
    }

    unsafe fn process_name(pid: u32) -> Option<String> {
        use windows::Win32::System::Threading::*;
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(path.rsplit('\\').next().unwrap_or(&path).trim_end_matches(".exe").to_string())
    }

    unsafe fn tick(h: HWND, force: bool) {
        let Some(s) = SOURCES.get() else { return };
        let conf = s.conf.lock().unwrap().clone();
        // Follow the program in front for FPS.
        let fg = foreground();
        // Note each change of the program in front (for overlay.log).
        thread_local! { static LAST_FG: std::cell::RefCell<Option<(u32, bool)>> = const { std::cell::RefCell::new(None) }; }
        let now_fg = fg.as_ref().map(|(p, _, f)| (*p, *f));
        if LAST_FG.with(|l| *l.borrow() != now_fg) {
            LAST_FG.with(|l| *l.borrow_mut() = now_fg);
            let raw = GetForegroundWindow();
            let mut rpid = 0u32;
            GetWindowThreadProcessId(raw, Some(&mut rpid));
            frames::log(&format!("in front: {:?} (window of process {rpid})", fg.as_ref().map(|(p, n, f)| format!("{p} {n} full-screen={f}"))));
        }
        // A game is in front: full screen, and the game Game Boost found (or one of its own
        // processes, like FiveM's GTAProcess). Full-screen video in a browser or a clip app isn't.
        let game_pid = crate::boost::GAME_PID.load(Ordering::Relaxed);
        thread_local! { static GAME_NAME: std::cell::RefCell<(u32, String)> = const { std::cell::RefCell::new((0, String::new())) }; }
        let game_stem = GAME_NAME.with(|g| {
            let mut g = g.borrow_mut();
            if g.0 != game_pid {
                *g = (game_pid, if game_pid == 0 { String::new() } else { process_name(game_pid).unwrap_or_default() });
            }
            g.1.split(['_', '.', ' ', '-']).next().unwrap_or("").to_ascii_lowercase()
        });
        // The game's own programs: the one Game Boost found, one named like it (FiveM's
        // FiveM_GTAProcess) or another program in its install folder (the game a
        // "start_protected_game" opens), but not anti-cheat starters and the like.
        thread_local! { static SAME_GAME: std::cell::RefCell<(u32, u32, bool)> = const { std::cell::RefCell::new((0, 0, false)) }; }
        let is_game = |pid: u32, name: &str| -> bool {
            if game_pid == 0 {
                return false;
            }
            if pid == game_pid {
                return true;
            }
            SAME_GAME.with(|c| {
                let mut c = c.borrow_mut();
                if c.0 == game_pid && c.1 == pid {
                    return c.2;
                }
                let exe = crate::boost::win::exe_path(pid).unwrap_or_default();
                let folder = crate::boost::game_folder();
                let same = !crate::boost::detect::starter(&exe)
                    && ((!game_stem.is_empty() && name.split(['_', '.', ' ', '-']).next().unwrap_or("").eq_ignore_ascii_case(&game_stem))
                        || (folder.len() > 3 && exe.to_ascii_lowercase().starts_with(&folder)));
                *c = (game_pid, pid, same);
                same
            })
        };
        let gaming = fg.as_ref().is_some_and(|(pid, name, full)| *full && is_game(*pid, name));
        // The game in front (full screen or not), e.g. FiveM's GTAProcess while Game Boost found FiveM.
        let game_in_front = fg.as_ref().filter(|(pid, name, _)| is_game(*pid, name));
        {
            let mut gf = GAME_FRONT.lock().unwrap();
            if game_pid == 0 {
                *gf = None;
            } else if let Some((pid, _, _)) = game_in_front.filter(|_| {
                // Splash and loading windows (an anti-cheat's "Loading…") aren't the game's window.
                let mut r = RECT::default();
                let _ = GetClientRect(GetForegroundWindow(), &mut r);
                r.right - r.left >= 800 && r.bottom - r.top >= 500
            }) {
                let hwnd = GetForegroundWindow().0 as isize;
                let label = GAME_NAME.with(|g| g.borrow().1.clone());
                let label = label.split(['_', '.']).next().unwrap_or(&label).to_string();
                if gf.as_ref().map(|g| (g.0, g.1)) != Some((*pid, hwnd)) {
                    *gf = Some((*pid, hwnd, label));
                }
            } else if gf.as_ref().is_some_and(|g| !IsWindow(Some(HWND(g.1 as *mut _))).as_bool()) {
                *gf = None;
            }
        }
        // Frames come from the process that draws the game: the one in front while it's the game
        // (FiveM draws in GTAProcess, not in the FiveM process Game Boost found), and the same one
        // while you're in another window.
        let boosted = crate::boost::GAME_PID.load(Ordering::Relaxed);
        if let Some((pid, name, _)) = game_in_front {
            if s.frames.tracked() != Some(*pid) {
                s.frames.track(Some(*pid));
            }
            *GAME.lock().unwrap() = Some(GAME_NAME.with(|g| g.borrow().1.clone()).split(['_', '.']).next().map(str::to_string).filter(|n| !n.is_empty()).unwrap_or_else(|| name.clone()));
        } else if boosted != 0 {
            let drawer = GAME_FRONT.lock().unwrap().as_ref().map(|g| g.0).unwrap_or(boosted);
            if s.frames.tracked() != Some(drawer) {
                s.frames.track(Some(drawer));
            }
        } else if let Some((pid, name, _)) = &fg {
            s.frames.track(Some(*pid));
            *GAME.lock().unwrap() = Some(name.clone());
        }
        let wanted = WANTED.load(Ordering::Relaxed);
        // A game whose own settings turn the overlay off.
        let game_off = crate::boost::OVERLAY_OFF.load(Ordering::Relaxed);
        let show = (wanted && !game_off && (!conf.only_while_gaming || gaming)) || super::SHOW_FOR_TEST.load(Ordering::Relaxed);
        let test = super::SHOW_FOR_TEST.load(Ordering::Relaxed);
        if EXCLUDED.with(|e| e.replace(test)) != test {
            let _ = SetWindowDisplayAffinity(h, if test { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
        }
        // Ping only when a ping line is on screen.
        let ping_line = conf.items.iter().any(|i| i.enabled && matches!(i.metric, Metric::Ping | Metric::PacketLoss));
        if show && ping_line {
            let mut p = s.ping.lock().unwrap();
            p.follow_game = conf.ping_game;
            if p.target != conf.ping_host {
                p.target = conf.ping_host.clone();
                p.results.clear();
            }
        }
        s.pinging.store(show && ping_line, Ordering::Relaxed);
        crosshair(&conf.crosshair, gaming);
        let want = if show { conf.update_ms.clamp(16, 250) } else { 250 };
        if TIMER_MS.with(|t| t.replace(want)) != want {
            SetTimer(Some(h), TIMER, want, None);
        }
        if !show {
            if SHOWN.swap(false, Ordering::Relaxed) {
                let _ = ShowWindow(h, SW_HIDE);
            }
            super::set_for_clips(None);
            return;
        }
        // Drawn at the chosen rate (a little slack, as the timer is never exact; Live draws on every tick).
        let now = windows::Win32::System::SystemInformation::GetTickCount();
        let every = conf.update_ms.max(16);
        if !force && every > 16 && now.wrapping_sub(LAST_MS.with(|l| l.get())) + 20 < every {
            return;
        }
        LAST_MS.with(|l| l.set(now));
        let t0 = std::time::Instant::now();
        render(h, &conf);
        let us = t0.elapsed().as_micros().min(1_000_000) as u32;
        let old = DRAW_US.load(Ordering::Relaxed);
        DRAW_US.store(if old == 0 { us.max(1) } else { (old * 9 + us) / 10 }.max(1), Ordering::Relaxed);
        if !SHOWN.swap(true, Ordering::Relaxed) {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        // Games that take the top spot: put the overlay back above them.
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn rgb(c: u32, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: ((c >> 16) & 255) as f32 / 255.0, g: ((c >> 8) & 255) as f32 / 255.0, b: (c & 255) as f32 / 255.0, a }
    }

    unsafe fn text_width(dw: &IDWriteFactory, fmt: &IDWriteTextFormat, s: &str) -> f32 {
        let w = wide(s);
        let Ok(layout) = dw.CreateTextLayout(&w, fmt, 10000.0, 1000.0) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = layout.GetMetrics(&mut m);
        m.widthIncludingTrailingWhitespace
    }

    unsafe fn render(h: HWND, conf: &OverlayConf) {
        ENGINES.with(|e| {
            let e = e.borrow();
            let Some(e) = e.as_ref() else { return };
            draw(h, e, conf);
        });
    }

    unsafe fn draw(h: HWND, e: &Engines, conf: &OverlayConf) {
        let rows = rows(conf);
        if rows.is_empty() {
            return;
        }
        // The primary screen: its pixels and scaling.
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let k = dx.max(96) as f32 / 96.0 * conf.scale.clamp(0.5, 3.0);
        let px = |v: f32| (v * k).round();
        let value_size = px(conf.font_size);
        let label_size = px(conf.font_size * 0.87);
        let (pad, gap, line_gap) = (px(conf.padding), px(14.0), px(3.0));
        let weight = if conf.bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        let Ok(vf) = e.dwrite.CreateTextFormat(w!("Segoe UI"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, value_size, w!("en-us")) else { return };
        let Ok(lf) = e.dwrite.CreateTextFormat(w!("Segoe UI"), None, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, label_size, w!("en-us")) else { return };
        let line_h = (value_size * 1.33).round();
        let (graph_w, graph_h) = (px(180.0), px(40.0));

        // Measure.
        let widths: Vec<(f32, f32)> = rows.iter().map(|r| (text_width(&e.dwrite, &lf, &r.label).ceil(), text_width(&e.dwrite, &vf, &r.value).ceil())).collect();
        let (width, height) = if conf.horizontal {
            let w: f32 = rows.iter().zip(&widths).map(|(r, (l, v))| if r.graph.is_some() { graph_w } else { l + if *l > 0.0 { px(6.0) } else { 0.0 } + v }).sum::<f32>() + gap * (rows.len() as f32 - 1.0);
            let hh = if rows.iter().any(|r| r.graph.is_some()) { graph_h.max(line_h) } else { line_h };
            (pad * 2.0 + w, pad * 2.0 + hh)
        } else {
            let lw = widths.iter().map(|w| w.0).fold(0.0, f32::max);
            let vw = widths.iter().map(|w| w.1).fold(0.0, f32::max).max(px(60.0));
            let inner = (lw + gap + vw).max(graph_w);
            let hh: f32 = rows.iter().map(|r| if r.graph.is_some() { graph_h } else { line_h }).sum::<f32>() + line_gap * (rows.len() as f32 - 1.0);
            (pad * 2.0 + inner, pad * 2.0 + hh)
        };
        let (width, height) = (width.ceil() as i32, height.ceil() as i32);

        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            return;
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
            let rect = RECT { left: 0, top: 0, right: width, bottom: height };
            if rt.BindDC(dc, &rect).is_ok() {
                rt.BeginDraw();
                rt.Clear(Some(&rgb(0, 0.0)));
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let brush = |c: u32, a: f32| rt.CreateSolidColorBrush(&rgb(c, a), None).ok();
                if let (Some(bg), Some(label), Some(shadow)) = (brush(conf.background, conf.background_opacity.clamp(0.0, 1.0)), brush(conf.label_color, 1.0), brush(0, 0.85)) {
                    let r = px(conf.corner_radius);
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 0.0, top: 0.0, right: width as f32, bottom: height as f32 }, radiusX: r, radiusY: r }, &bg);
                    let text = |s: &str, fmt: &IDWriteTextFormat, x: f32, y: f32, w: f32, b: &ID2D1SolidColorBrush| {
                        let t = wide(s);
                        if conf.outline {
                            for (ox, oy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                                rt.DrawText(&t, fmt, &D2D_RECT_F { left: x + ox, top: y + oy, right: x + w + 2.0 + ox, bottom: y + line_h + oy }, &shadow, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                            }
                        }
                        rt.DrawText(&t, fmt, &D2D_RECT_F { left: x, top: y, right: x + w + 2.0, bottom: y + line_h }, b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    };
                    let graph = |data: &[f32], x: f32, y: f32, color: u32| {
                        let Some(b) = brush(color, 1.0) else { return };
                        let max = data.iter().copied().fold(16.7f32, f32::max) * 1.15;
                        let n = data.len().max(2) as f32;
                        let mut prev: Option<windows_numerics::Vector2> = None;
                        for (i, v) in data.iter().enumerate() {
                            let p = windows_numerics::Vector2 { X: x + i as f32 * graph_w / (n - 1.0), Y: y + graph_h - (v / max).min(1.0) * graph_h };
                            if let Some(q) = prev {
                                let _ = rt.DrawLine(q, p, &b, px(1.3), None);
                            }
                            prev = Some(p);
                        }
                    };
                    let drop = ((value_size - label_size) * 0.95).round();
                    if conf.horizontal {
                        let mut x = pad;
                        for (row, (lw, vw)) in rows.iter().zip(&widths) {
                            if let Some(g) = &row.graph {
                                graph(g, x, pad, row.color);
                                x += graph_w + gap;
                                continue;
                            }
                            if *lw > 0.0 {
                                text(&row.label, &lf, x, pad + drop, *lw, &label);
                                x += lw + px(6.0);
                            }
                            if let Some(b) = brush(row.color, 1.0) {
                                text(&row.value, &vf, x, pad, *vw, &b);
                            }
                            x += vw + gap;
                        }
                    } else {
                        let mut y = pad;
                        for (row, (lw, vw)) in rows.iter().zip(&widths) {
                            if let Some(g) = &row.graph {
                                graph(g, pad, y, row.color);
                                y += graph_h + line_gap;
                                continue;
                            }
                            text(&row.label, &lf, pad, y + drop, *lw, &label);
                            if let Some(b) = brush(row.color, 1.0) {
                                text(&row.value, &vf, width as f32 - pad - vw, y, *vw, &b);
                            }
                            y += line_h + line_gap;
                        }
                    }
                }
                let _ = rt.EndDraw(None, None);
            }
        }

        // Where on screen: the chosen corner, moved in by the offsets.
        let m = mi.rcMonitor;
        let (ox, oy) = (px(conf.offset_x as f32) as i32, px(conf.offset_y as f32) as i32);
        let x = match conf.corner {
            Corner::TopLeft | Corner::BottomLeft => m.left + ox,
            // Centred: the side distance moves it right of the middle.
            Corner::TopCenter | Corner::BottomCenter => m.left + (m.right - m.left - width) / 2 + ox,
            _ => m.right - width - ox,
        };
        let y = match conf.corner {
            Corner::TopLeft | Corner::TopRight | Corner::TopCenter => m.top + oy,
            _ => m.bottom - height - oy,
        };
        let pos = POINT { x, y };
        let size = SIZE { cx: width, cy: height };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(h, Some(screen), Some(&pos), Some(&size), Some(dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        // A copy for replay clips (a few hundred KB at most), when they should have it.
        super::set_for_clips((conf.in_replay && super::FOR_CLIPS_WANTED.load(std::sync::atomic::Ordering::Relaxed) && !bits.is_null()).then(|| super::ClipPicture { x, y, w: width as u32, h: height as u32, bgra: std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize).to_vec() }));
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }

    /// Shows the crosshair in the middle of the game's screen while a full-screen program is in front.
    unsafe fn crosshair(ch: &config::Crosshair, gaming: bool) {
        let Some(h) = CROSS.with(|c| c.get()) else { return };
        if !ch.on || !gaming {
            if IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_HIDE);
            }
            return;
        }
        let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let key = (ch.clone(), mi.rcMonitor, dx);
        let same = CROSS_DRAWN.with(|d| d.borrow().as_ref() == Some(&key));
        if !same {
            ENGINES.with(|e| {
                if let Some(e) = e.borrow().as_ref() {
                    draw_cross(h, e, ch, mi.rcMonitor, dx.max(96) as f32 / 96.0);
                }
            });
            CROSS_DRAWN.with(|d| *d.borrow_mut() = Some(key));
        }
        if !IsWindowVisible(h).as_bool() {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        }
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }

    unsafe fn draw_cross(h: HWND, e: &Engines, ch: &config::Crosshair, m: RECT, k: f32) {
        let px = |v: f32| (v * k).round().max(0.0);
        let (size, thick, gap) = (px(ch.size).max(1.0), px(ch.thickness).max(1.0), px(ch.gap));
        let o = if ch.outline { px(1.0).max(1.0) } else { 0.0 };
        let dim = (2.0 * (size + gap + thick + o) + 4.0).ceil() as i32;
        let dim = dim + (dim + thick as i32) % 2; // keep odd thicknesses centred on a pixel
        let c = dim as f32 / 2.0;

        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: dim, biHeight: -dim, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            return;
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
            let rect = RECT { left: 0, top: 0, right: dim, bottom: dim };
            if rt.BindDC(dc, &rect).is_ok() {
                rt.BeginDraw();
                rt.Clear(Some(&rgb(0, 0.0)));
                let alpha = ch.opacity.clamp(0.1, 1.0);
                if let (Ok(fill), Ok(edge)) = (rt.CreateSolidColorBrush(&rgb(ch.color, alpha), None), rt.CreateSolidColorBrush(&rgb(0, 0.9 * alpha), None)) {
                    let r = |l: f32, t: f32, w: f32, hh: f32| D2D_RECT_F { left: l, top: t, right: l + w, bottom: t + hh };
                    let half = thick / 2.0;
                    // The four arms, left, right, top, bottom.
                    let arms = [
                        r(c - gap - size, c - half, size, thick),
                        r(c + gap, c - half, size, thick),
                        r(c - half, c - gap - size, thick, size),
                        r(c - half, c + gap, thick, size),
                    ];
                    let grow = |q: &D2D_RECT_F| D2D_RECT_F { left: q.left - o, top: q.top - o, right: q.right + o, bottom: q.bottom + o };
                    let dot = r(c - half, c - half, thick, thick);
                    rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
                    if ch.style == 0 || ch.style == 3 {
                        if o > 0.0 {
                            for a in &arms {
                                rt.FillRectangle(&grow(a), &edge);
                            }
                        }
                        for a in &arms {
                            rt.FillRectangle(a, &fill);
                        }
                    }
                    if ch.style == 1 || ch.style == 3 {
                        let d = if ch.style == 1 { r(c - thick.max(px(2.0)), c - thick.max(px(2.0)), 2.0 * thick.max(px(2.0)), 2.0 * thick.max(px(2.0))) } else { dot };
                        if o > 0.0 {
                            rt.FillRectangle(&grow(&d), &edge);
                        }
                        rt.FillRectangle(&d, &fill);
                    }
                    if ch.style == 2 {
                        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        let ring = D2D1_ELLIPSE { point: windows_numerics::Vector2 { X: c, Y: c }, radiusX: size, radiusY: size };
                        if o > 0.0 {
                            rt.DrawEllipse(&ring, &edge, thick + 2.0 * o, None);
                        }
                        rt.DrawEllipse(&ring, &fill, thick, None);
                    }
                }
                let _ = rt.EndDraw(None, None);
            }
        }
        let pos = POINT { x: (m.left + m.right) / 2 - dim / 2, y: (m.top + m.bottom) / 2 - dim / 2 };
        let size = SIZE { cx: dim, cy: dim };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(h, Some(screen), Some(&pos), Some(&size), Some(dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
    }
}
