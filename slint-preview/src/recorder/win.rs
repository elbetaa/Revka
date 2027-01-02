//! The Windows side of instant replay. Four threads while a game runs:
//! - capture: Windows' game capture of the game's window into a texture, converted to NV12 by the
//!   GPU's video processor into samples from Media Foundation's pool (no copies to the CPU);
//! - sound: the PC's sound (WASAPI loopback), kept gap-free with silence when nothing plays;
//! - encoder: H.264/H.265 + AAC. One hardware encoder for the whole session; its output goes to a
//!   new MP4 in the cache folder every few seconds, at a key frame, so they join without
//!   re-encoding (and the graphics card's encoder is never closed and opened again);
//! - the watcher (the caller): starts and stops with the game, keeps only what a clip needs and
//!   joins the newest files into a clip when asked.
//! After SnapForge's recorder (MIT, Zheer Khalid).

use super::*;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use windows::core::{Interface, HSTRING};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;

const HNS: i64 = 10_000_000;

/// The session records AV1 on the graphics card: sizes in multiples of 16 (see quality::av1_size).
static AV1_SIZE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// COM objects moved between threads (Media Foundation and D3D11 objects are free-threaded).
struct SendCom<T>(T);
unsafe impl<T> Send for SendCom<T> {}

fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// Waits on a precise timer of its own (one wake-up per wait), without changing Windows' timer for
/// every program as timeBeginPeriod(1) did. Older Windows without such timers: a plain sleep.
pub(super) struct Pacer(Option<windows::Win32::Foundation::HANDLE>);
unsafe impl Send for Pacer {}
impl Pacer {
    pub(super) fn new() -> Pacer {
        use windows::Win32::System::Threading::{CreateWaitableTimerExW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};
        Pacer(unsafe { CreateWaitableTimerExW(None, windows::core::PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.ok())
    }
    /// Waits this long (100 ns units).
    pub(super) fn wait(&self, hns: i64) {
        use windows::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject};
        let hns = hns.clamp(1, HNS);
        match self.0 {
            Some(h) => unsafe {
                if SetWaitableTimer(h, &-hns, 0, None, None, false).is_ok() {
                    WaitForSingleObject(h, (hns / 10_000) as u32 + 50);
                } else {
                    std::thread::sleep(Duration::from_nanos(hns as u64 * 100));
                }
            },
            None => std::thread::sleep(Duration::from_nanos(hns as u64 * 100)),
        }
    }
}
impl Drop for Pacer {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
}

pub(super) fn now(t0: Instant) -> i64 {
    (t0.elapsed().as_nanos() / 100) as i64
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

// ------------------------------------------------------------------ watcher

pub fn run_forever() {
    com();
    hotkey_thread();
    test_if_asked();
    let mut session: Option<Session> = None;
    let mut failed: Option<(isize, Instant)> = None;
    let mut cleaned = false;
    let mut game_test: Option<GameTest> = None;
    let mut compressor: Option<(JoinHandle<()>, Arc<AtomicBool>, bool)> = None;
    let mut idle_since = Instant::now();
    let mut was_gaming = false;
    // Settings that need a fresh start: the last ones seen and when they last changed, so ticking
    // several boxes in a row restarts the recording once, after the clicking stops.
    let mut last_conf: Option<ReplayConf> = None;
    let mut changed_at = Instant::now();
    loop {
        let c = conf();
        if last_conf.as_ref().is_none_or(|l| l.needs_restart(&c)) {
            changed_at = Instant::now();
            last_conf = Some(c.clone());
        }
        let settled = changed_at.elapsed() >= Duration::from_millis(1500);
        let boosted = crate::boost::GAME_PID.load(Ordering::Relaxed) != 0;
        // The game's own window, once it has been in front (FiveM: GTAProcess, not the launcher).
        let target = if boosted { crate::overlay::game_window() } else { None };
        if !cleaned {
            clean_cache(&c.cache_path(), None);
            cleaned = true;
        }
        let want = c.enabled && target.is_some();
        // Another game or window, or settings that need a fresh start.
        if let Some(s) = &session {
            let crashed = s.error.lock().unwrap().clone();
            let same = target.as_ref().is_some_and(|t| t.1 == s.hwnd);
            if !want || !same || (settled && s.conf.needs_restart(&c)) || crashed.is_some() || s.grown.load(Ordering::Relaxed) {
                let s = session.take().unwrap();
                if s.grown.load(Ordering::Relaxed) {
                    log("the game is now bigger than the recording: starting again at its new size");
                }
                if let Some(e) = crashed {
                    log(&format!("stopped after an error: {e}"));
                    failed = Some((s.hwnd, Instant::now()));
                    set_status(|st| st.error = Some(e));
                }
                s.stop();
            }
        }
        if let (None, true, Some((pid, hwnd, name))) = (&session, want, &target) {
            if failed.map_or(true, |(h, t)| h != *hwnd || t.elapsed() > Duration::from_secs(30)) {
                match Session::start(*pid, *hwnd, name, &c) {
                    Ok(s) => {
                        session = Some(s);
                        failed = None;
                        set_status(|st| st.error = None);
                    }
                    Err(e) => {
                        log(&format!("couldn't start: {e}"));
                        failed = Some((*hwnd, Instant::now()));
                        set_status(|st| st.error = Some(e));
                    }
                }
            }
        }
        let key = c.key_name();
        set_status(|st| {
            st.running = session.is_some();
            st.text = match &session {
                _ if !c.enabled => "Instant replay is off. Turn it on in Settings.".into(),
                Some(s) => format!("Recording the last {} of {}. {key} saves a clip.", length_words(c.seconds), s.game),
                None if failed.is_some() => "Couldn't start recording this game.".into(),
                None if boosted => "Waiting for the game's window to come to the front".into(),
                None => "Waiting for a game".into(),
            };
        });
        if TEST_NOW.swap(false, Ordering::Relaxed) {
            match &session {
                // A game is recording: test that recording.
                Some(s) => {
                    *TEST_LOG.lock().unwrap() = Some(Vec::new());
                    log(&format!("test: Revka {}, while recording {}", env!("CARGO_PKG_VERSION"), s.game));
                    set_status(|st| st.test = format!("Go back to {} and play: the test saves the last 10 seconds in 15 seconds…", s.game));
                    game_test = Some(GameTest { start: Instant::now(), counts0: (s.counts[0].load(Ordering::Relaxed), s.counts[1].load(Ordering::Relaxed)), clip_before: status().last_clip, saving: false });
                }
                None => user_test(&c),
            }
        }
        let mut test_over = false;
        if let Some(t) = &mut game_test {
            match &session {
                // The game closed (or recording stopped) during the test.
                None => {
                    let lines = vec!["The recording stopped during the test (the game closed, or Replay was turned off).".to_string()];
                    report(&c, "a game", &lines, 0, 0, 0, t.start.elapsed().as_secs_f64(), None);
                    test_over = true;
                }
                // 15 s, so there's time to go back to the game; the clip is the last 10.
                Some(s) if !t.saving && t.start.elapsed() >= Duration::from_secs(15) => {
                    set_status(|st| st.test = "Saving the test clip…".into());
                    let mut ten = c.clone();
                    ten.seconds = 10;
                    s.save(&ten);
                    t.saving = true;
                }
                Some(s) if t.saving && !s.saving.load(Ordering::Relaxed) && t.start.elapsed() >= Duration::from_millis(15_500) => {
                    let sent = s.counts[0].load(Ordering::Relaxed) - t.counts0.0;
                    let skipped = s.counts[1].load(Ordering::Relaxed) - t.counts0.1;
                    let clip = status().last_clip.filter(|p| Some(p) != t.clip_before.as_ref());
                    let what = s.game.clone();
                    report(&c, &what, &[], sent, skipped, s.fps, 15.0, clip);
                    test_over = true;
                }
                _ => {}
            }
        }
        if test_over {
            game_test = None;
        }
        if SAVE_NOW.swap(false, Ordering::Relaxed) {
            match &session {
                Some(s) => s.save(&c),
                None => crate::notice::show(crate::notice::Kind::Info, "Nothing to save", "Instant replay records only while a game runs."),
            }
        }
        if let Some(s) = &session {
            s.trim(c.seconds);
        }
        // Making clips smaller: once no game has been running for 20 s; stopped when one starts.
        let gaming = boosted || session.is_some();
        if gaming {
            idle_since = Instant::now();
        }
        if let Some((h, stop, asked)) = &compressor {
            // Asked for now (one clip, or "Make them smaller now"): carries on during a game.
            if !asked && (gaming || !c.compress) {
                stop.store(true, Ordering::Relaxed);
            }
            if h.is_finished() {
                compressor = None;
            }
        }
        // After a game: new clips are asked about once (Review / make them smaller).
        if was_gaming && !gaming {
            let n = super::queue().len();
            if c.compress && c.compress_mode == 0 && n > 0 {
                super::REVIEW_NOTE.store(true, Ordering::Relaxed);
                crate::notice::show_action(
                    crate::notice::Kind::Info,
                    &format!("{n} new clip{}", if n == 1 { "" } else { "s" }),
                    "Click to look at them in the Library: trim or delete what you don't need, then make them smaller.",
                    crate::notice::Action::NewClips,
                );
            }
        }
        was_gaming = gaming;
        let allowed = c.compress_mode == 1 || super::COMPRESS_GO.load(Ordering::Relaxed);
        // "Make them smaller now": straight away, also while a game runs (at low priority).
        let now = super::COMPRESS_NOW.load(Ordering::Relaxed);
        let one = !super::ASKED.lock().unwrap().is_empty();
        let whole = c.compress && (now || (allowed && !gaming && idle_since.elapsed() > Duration::from_secs(20))) && !super::queue().is_empty();
        if compressor.is_none() && (one || whole) {
            set_status(|s| {
                s.compressing = true;
                s.compress_progress = 0.0;
            });
            let stop = Arc::new(AtomicBool::new(false));
            let (st, conf) = (stop.clone(), c.clone());
            if let Ok(h) = std::thread::Builder::new().name("compress".into()).spawn(move || compress_queue(&conf, &st, whole)) {
                compressor = Some((h, stop, one || now));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn length_words(s: u32) -> String {
    match (s / 60, s % 60) {
        (0, s) => format!("{s} seconds"),
        (1, 0) => "minute".into(),
        (m, 0) => format!("{m} minutes"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// Development check: a replaytest.flag next to the exe records the screen for 14 s, saves the
/// last 10 s as shots\replay-test.mp4 and writes replay.log there; then removes the flag.
fn test_if_asked() {
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) else { return };
    let flag = dir.join("replaytest.flag");
    if !flag.exists() {
        return;
    }
    // "vfr" in the flag: record at a variable frame rate (only the frames that changed).
    let words = std::fs::read_to_string(&flag).unwrap_or_default();
    let vfr = words.contains("vfr");
    // "focus": the out-of-focus picture from 6 to 8 s (the middle of the 6 s clip); pictures from across the clip in shots\focus-test.png.
    let focus = words.contains("focus");
    FOCUS_TEST.store(focus, Ordering::Relaxed);
    // "overlay": the overlay shown and drawn into the screen recording.
    let ov_test = words.contains("overlay");
    OVERLAY_TEST.store(ov_test, Ordering::Relaxed);
    // "nopaint": the same without Revka drawing it in (the overlay window is kept out of the test's
    // capture, so the clip should then have no overlay).
    NO_PAINT.store(words.contains("nopaint"), Ordering::Relaxed);
    crate::overlay::SHOW_FOR_TEST.store(ov_test, Ordering::Relaxed);
    let _ = std::fs::remove_file(&flag);
    // "pictures <clip>": six pictures from across that clip in shots\clip-pictures.png, nothing else.
    if let Some(clip) = words.trim().strip_prefix("pictures ") {
        let out = dir.join("shots");
        let _ = std::fs::create_dir_all(&out);
        *LOG_TO.lock().unwrap() = Some(out.join("replay.log"));
        focus_strip(Path::new(clip.trim()), &out.join("clip-pictures.png"));
        return;
    }
    // "player <clip>": the player check alone (see player_test), on that clip.
    if let Some(clip) = words.trim().strip_prefix("player ") {
        let out = dir.join("shots");
        let _ = std::fs::create_dir_all(&out);
        *LOG_TO.lock().unwrap() = Some(out.join("replay.log"));
        player_test(Path::new(clip.trim()));
        return;
    }
    // "sweep": every resolution, frame rate, codec and encoder in turn (see sweep()).
    if words.contains("sweep") {
        sweep(&dir, words.contains("av1"));
        return;
    }
    let out = dir.join("shots");
    let _ = std::fs::create_dir_all(&out);
    *LOG_TO.lock().unwrap() = Some(out.join("replay.log"));
    log(&format!("test: cards {:?}, codecs {:?}, H.265 playable {}", adapters(), gpu_codecs(), hevc_playable()));
    // The same test as Settings' "Run test", with sound in separate tracks and the microphone.
    let mut c = conf();
    c.save_dir = out.display().to_string();
    c.cache_dir = out.join("cache").display().to_string();
    c.audio = true;
    // "memory": the cache kept in memory instead of files.
    c.cache_in_memory = words.contains("memory");
    if vfr {
        c.cfr = false;
    }
    c.sound_mode = 0;
    c.separate_tracks = true;
    for key in ["all", "mic"] {
        let mut src = c.source(key);
        src.on = true;
        match c.sources.iter_mut().find(|x| x.key == key) {
            Some(x) => *x = src,
            None => c.sources.push(src),
        }
    }
    // A 6 s clip from 10 s of recording (checks the trimming), then made smaller.
    c.seconds = 6;
    // "separate": sound kept in separate tracks too (and a trim with the mix made again from them).
    let separate = words.contains("separate");
    c.separate_tracks = separate;
    user_test(&c);
    crate::overlay::SHOW_FOR_TEST.store(false, Ordering::Relaxed);
    log(&format!("test: {}", status().test));
    if let Some(p) = status().last_clip {
        log(&format!("test: clip {:.2} s, {} bytes", super::library::duration(&p).unwrap_or(0.0), std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0)));
        if focus || ov_test {
            focus_strip(&p, &out.join("focus-test.png"));
        }
        let t = out.join("trim-test.mp4");
        let _ = std::fs::remove_file(&t);
        let r = trim(&p, &t, 2.0, 5.0, None, false);
        log(&format!("test: trim 2–5 s: {r:?}, {:.2} s", super::library::duration(&t).unwrap_or(0.0)));
        if separate {
            let t = out.join("remix-test.mp4");
            let _ = std::fs::remove_file(&t);
            let r = trim(&p, &t, 0.0, 6.0, Some(&[1.0, 0.5]), false);
            log(&format!("test: trim with the mix made again: {r:?}, {:.2} s", super::library::duration(&t).unwrap_or(0.0)));
            player_test(&p);
        }
        for level in [0u32, 1] {
            let o = super::compress::clip(&p, level, true, None, &|| false, &|_| {});
            log(&format!("test: compress level {level}: {}", match o {
                super::compress::Outcome::Smaller(a, b) => format!("{a} → {b} bytes, {:.2} s", super::library::duration(&p).unwrap_or(0.0)),
                super::compress::Outcome::Kept => "kept as it is".into(),
                super::compress::Outcome::Stopped => "stopped".into(),
                super::compress::Outcome::Failed(e) => format!("failed: {e}"),
            }));
        }
    }
}

/// Records the screen for 10 s with each of a set of settings and checks every clip: its picture's
/// frames, length and size against its sound. Results in shots\sweep-<computer>.txt.
fn sweep(dir: &Path, av1_only: bool) {
    let out = dir.join("shots").join("sweep");
    let _ = std::fs::create_dir_all(&out);
    let pc = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "pc".into());
    let report = dir.join("shots").join(format!("sweep-{pc}.txt"));
    *LOG_TO.lock().unwrap() = Some(dir.join("shots").join(format!("sweep-{pc}.log")));
    let mut lines = vec![format!("Revka {} on {pc}: cards {:?}, graphics card codecs (H.264, H.265, AV1) {:?}", env!("CARGO_PKG_VERSION"), adapters(), gpu_codecs())];
    let write = |lines: &[String]| {
        let _ = std::fs::write(&report, lines.join("\r\n"));
    };
    write(&lines);
    let codecs = gpu_codecs();
    // (height, fps, Mbps, codec, constant frame rate, processor's encoder)
    let sets: [(u32, u32, u32, u32, bool, bool); 14] = [
        (720, 30, 5, 0, true, false),
        (1080, 60, 10, 0, true, false),
        (1080, 60, 20, 1, true, false),
        (1440, 60, 30, 1, true, false),
        (2160, 60, 50, 1, true, false),
        (0, 120, 30, 1, true, false),
        (1080, 144, 100, 1, true, false),
        (1080, 120, 30, 0, false, false),
        (1080, 120, 30, 1, false, false),
        (1080, 60, 20, 2, true, false),
        (1080, 120, 30, 2, false, false),
        (720, 30, 5, 0, true, true),
        (1080, 60, 10, 0, true, true),
        (1080, 60, 15, 1, false, false),
    ];
    // "sweep av1": only the AV1 sizes (and H.265 at 1080p to compare).
    let av1_sets: [(u32, u32, u32, u32, bool, bool); 5] = [(1080, 60, 20, 2, true, false), (1080, 120, 30, 2, false, false), (720, 30, 5, 2, true, false), (0, 60, 20, 2, true, false), (1080, 60, 20, 1, true, false)];
    let sets: &[(u32, u32, u32, u32, bool, bool)] = if av1_only { &av1_sets } else { &sets };
    for (n, &(height, fps, mbps, codec, cfr, cpu)) in sets.iter().enumerate() {
        let what = format!("{}. {} {fps} fps {mbps} Mbps {} {} {}", n + 1, if height == 0 { "game size".to_string() } else { format!("{height}p") }, ["H.264", "H.265", "AV1"][codec as usize], if cfr { "constant" } else { "variable" }, if cpu { "processor" } else { "graphics card" });
        if !cpu && !codecs[codec as usize] {
            lines.push(format!("{what}: skipped (this graphics card can't encode it)"));
            write(&lines);
            continue;
        }
        let mut c = conf();
        c.save_dir = out.display().to_string();
        c.cache_dir = out.join("cache").display().to_string();
        c.enabled = true;
        c.audio = true;
        c.sound_mode = 0;
        c.separate_tracks = false;
        c.preset = super::quality::CUSTOM;
        c.height = height;
        c.fps = fps;
        c.mbps = mbps;
        c.codec = codec;
        c.cfr = cfr;
        c.cpu_encoder = cpu;
        c.seconds = 8;
        let before = status().last_clip;
        log(&format!("sweep: {what}"));
        let result = Session::start(std::process::id(), 0, "Revka sweep", &c);
        let line = match result {
            Err(e) => format!("{what}: FAILED to start: {e}"),
            Ok(s) => {
                std::thread::sleep(Duration::from_secs(10));
                s.save(&c);
                let t = Instant::now();
                std::thread::sleep(Duration::from_millis(300));
                while s.saving.load(Ordering::Relaxed) && t.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(200));
                }
                let err = s.error.lock().unwrap().clone();
                let (sent, skipped) = (s.counts[0].load(Ordering::Relaxed), s.counts[1].load(Ordering::Relaxed));
                s.stop();
                match status().last_clip.filter(|p| Some(p) != before.as_ref()) {
                    None => format!("{what}: FAILED, no clip ({})", err.unwrap_or_else(|| "no error given".into())),
                    Some(p) => {
                        let (frames, vsecs, w, h, asecs) = clip_check(&p);
                        let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                        let ok = frames > 0 && (vsecs - asecs).abs() < 0.6 && vsecs > 5.0;
                        let rate = if vsecs > 0.0 { frames as f64 / vsecs } else { 0.0 };
                        format!("{what}: {} picture {frames} frames {vsecs:.2} s ({rate:.0} fps) {w}x{h}, sound {asecs:.2} s, {:.1} MB, capture sent {sent} skipped {skipped}{}", if ok { "OK" } else { "PROBLEM" }, bytes as f64 / 1e6, err.map(|e| format!(", error: {e}")).unwrap_or_default())
                    }
                }
            }
        };
        log(&format!("sweep: {line}"));
        lines.push(line);
        write(&lines);
        std::thread::sleep(Duration::from_secs(1));
    }
    lines.push("Done.".into());
    write(&lines);
}

/// A clip's picture (frames, seconds, size) and sound (seconds), read the way players read it.
fn clip_check(p: &Path) -> (u32, f64, u32, u32, f64) {
    unsafe {
        let Ok(r) = MFCreateSourceReaderFromURL(&HSTRING::from(p.as_os_str()), None) else { return (0, 0.0, 0, 0, 0.0) };
        const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
        const FIRST_AUDIO: u32 = 0xFFFF_FFFD;
        let (mut w, mut h) = (0, 0);
        if let Ok(t) = r.GetNativeMediaType(FIRST_VIDEO, 0) {
            if let Ok(fs) = t.GetUINT64(&MF_MT_FRAME_SIZE) {
                (w, h) = ((fs >> 32) as u32, fs as u32);
            }
            // The picture as shown (H.265 is stored as 1088 lines with 1080 shown).
            let mut area = [0u8; 16];
            if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok() {
                let cx = i32::from_le_bytes(area[8..12].try_into().unwrap());
                let cy = i32::from_le_bytes(area[12..16].try_into().unwrap());
                if cx > 0 && cy > 0 && cx as u32 <= w && cy as u32 <= h {
                    (w, h) = (cx as u32, cy as u32);
                }
            }
        }
        drop(r);
        // A reader per stream, each from the start.
        let span = |stream: u32| -> (u32, f64) {
            let Ok(r) = MFCreateSourceReaderFromURL(&HSTRING::from(p.as_os_str()), None) else { return (0, 0.0) };
            let _ = r.SetStreamSelection(0xFFFF_FFFE, false);
            let _ = r.SetStreamSelection(stream, true);
            let (mut n, mut first, mut last) = (0u32, None, 0i64);
            loop {
                let (mut flags, mut ts) = (0u32, 0i64);
                let mut sample: Option<IMFSample> = None;
                if r.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).is_err() {
                    break;
                }
                if let Some(s) = sample {
                    n += 1;
                    first.get_or_insert(ts);
                    last = ts + s.GetSampleDuration().unwrap_or(0);
                }
                if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                    break;
                }
            }
            (n, (last - first.unwrap_or(0)) as f64 / 1e7)
        };
        let (frames, vsecs) = span(FIRST_VIDEO);
        let (_, asecs) = span(FIRST_AUDIO);
        (frames, vsecs, w, h, asecs)
    }
}

/// The test in Settings: records the screen for 10 s with the user's settings, saves a clip in
/// "Revka test" and writes a report next to it to send when something's wrong.
fn user_test(c: &ReplayConf) {
    *TEST_LOG.lock().unwrap() = Some(Vec::new());
    set_status(|s| s.test = "Recording your screen for 10 seconds…".into());
    log(&format!("test: Revka {}", env!("CARGO_PKG_VERSION")));
    let started = Instant::now();
    let result = Session::start(std::process::id(), 0, "Revka test", c);
    let mut lines: Vec<String> = Vec::new();
    let (mut sent, mut skipped, mut fps) = (0u64, 0u64, 0u32);
    let clip_before = status().last_clip;
    match result {
        Ok(s) => {
            std::thread::sleep(Duration::from_secs(10));
            set_status(|st| st.test = "Saving the test clip…".into());
            s.save(c);
            let t = Instant::now();
            std::thread::sleep(Duration::from_millis(300));
            while s.saving.load(Ordering::Relaxed) && t.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(200));
            }
            sent = s.counts[0].load(Ordering::Relaxed);
            skipped = s.counts[1].load(Ordering::Relaxed);
            fps = s.fps;
            s.stop();
        }
        Err(e) => lines.push(format!("The recording didn't start: {e}")),
    }
    let secs = started.elapsed().as_secs_f64().min(10.5);
    let clip = status().last_clip.filter(|p| Some(p) != clip_before.as_ref());
    report(c, "your screen", &lines, sent, skipped, fps, secs, clip);
}

/// A test while a game records: the same recording goes on, and after 10 s its last 10 s are
/// saved as a clip and the report is written.
struct GameTest {
    start: Instant,
    counts0: (u64, u64),
    clip_before: Option<PathBuf>,
    saving: bool,
}

/// Writes the test's report next to its clip and says where.
#[allow(clippy::too_many_arguments)]
fn report(c: &ReplayConf, what: &str, lines: &[String], sent: u64, skipped: u64, fps: u32, secs: f64, clip: Option<PathBuf>) {
    let (h, f, m) = super::quality::settings(c);
    let mut r = String::new();
    use std::fmt::Write;
    let _ = writeln!(r, "Revka recording test ({what}), {}", super::stamp());
    let _ = writeln!(r, "Revka {} on {}", env!("CARGO_PKG_VERSION"), sysinfo::System::long_os_version().unwrap_or_default());
    let _ = writeln!(r, "Graphics cards: {:?}", adapters());
    let _ = writeln!(r, "Card can record [H.264, H.265, AV1]: {:?}; Windows plays H.265: {}", gpu_codecs(), hevc_playable());
    let _ = writeln!(r, "Screen: {:?}", super::quality::screen());
    let _ = writeln!(r);
    let _ = writeln!(r, "Settings: preset {}, {}p (0 = screen), {f} fps, {m} Mbps, {}, {}, {}", c.preset, h, super::quality::CODECS[c.codec.min(2) as usize], if c.cpu_encoder { "CPU encoder" } else { "graphics card encoder" }, if c.cfr { "constant frame rate" } else { "variable frame rate" });
    let _ = writeln!(r, "Card choice: {}", if c.adapter.is_empty() { "Auto" } else { &c.adapter });
    let _ = writeln!(r, "Sound: {}, separate tracks {}, sources: {}", if c.audio { "on" } else { "off" }, if c.separate_tracks { "on" } else { "off" }, c.recorded_sources().iter().map(|s| format!("{} {}%", s.name, s.volume)).collect::<Vec<_>>().join(", "));
    let _ = writeln!(r, "Microphone: {}, push to talk {}, mono {}, noise gate {}", if c.mic_device.is_empty() { "Windows default" } else { &c.mic_device }, c.ptt, c.mic_mono, c.noise_gate);
    let _ = writeln!(r, "Folders: cache {}, save {}", c.cache_path().display(), c.save_path().display());
    let _ = writeln!(r);
    if fps > 0 {
        let wanted = (fps as f64 * secs) as u64;
        let _ = writeln!(r, "Frames: {sent} recorded in about {secs:.0} s ({:.0} a second; {}), {skipped} skipped because the encoder was behind.", sent as f64 / secs, if c.cfr { format!("{wanted} expected at constant frame rate") } else { "variable frame rate: fewer is normal when the screen doesn't change".into() });
    }
    match &clip {
        Some(p) => {
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(r, "Clip: {} ({}, {:.1} s)", p.display(), super::library::size_text(size), super::library::duration(p).unwrap_or(0.0));
        }
        None => {
            let _ = writeln!(r, "Clip: none was saved.");
        }
    }
    for l in lines {
        let _ = writeln!(r, "{l}");
    }
    let _ = writeln!(r);
    let _ = writeln!(r, "Log:");
    for l in TEST_LOG.lock().unwrap().take().unwrap_or_default() {
        let _ = writeln!(r, "  {l}");
    }
    // Next to the clip (the game's folder), or in "Revka test".
    let dir = clip.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_else(|| c.save_path().join("Revka test"));
    let _ = std::fs::create_dir_all(&dir);
    let report = dir.join(format!("Revka test report {}.txt", super::stamp()));
    let ok = std::fs::write(&report, r).is_ok();
    set_status(|s| {
        s.test = if !ok {
            "Couldn't write the report.".into()
        } else if clip.is_some() {
            format!("Done. The report is in {} (with the test clip). Send it if something's wrong.", dir.display())
        } else {
            format!("The test didn't save a clip. The report is in {}: please send it.", dir.display())
        };
        s.test_report = ok.then_some(report.clone());
    });
}

/// Makes the clips waiting in the queue smaller, one at a time, at low priority.
/// Makes clips smaller: the ones asked for one at a time first, then (`whole`) the new clips.
fn compress_queue(c: &ReplayConf, stop: &AtomicBool, whole: bool) {
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut list = if whole { super::queue() } else { Vec::new() };
    let (mut saved, mut done, mut kept, mut i) = (0u64, 0usize, 0usize, 0usize);
    let mut last: Option<(String, u64, u64)> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let asked = {
            let mut a = super::ASKED.lock().unwrap();
            (!a.is_empty()).then(|| a.remove(0))
        };
        let (p, level) = match asked {
            Some(x) => x,
            None if !list.is_empty() => (list.remove(0), c.compress_level),
            None => break,
        };
        if !p.exists() {
            super::queue_remove(&p);
            continue;
        }
        let total = i + 1 + list.len() + super::ASKED.lock().unwrap().len();
        let name = p.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        set_status(|s| {
            s.compress = format!("Making clips smaller: {name} ({} of {total})…", i + 1);
            s.compress_progress = i as f32 / total as f32;
        });
        let dest = (!c.compressed_dir.is_empty()).then(|| {
            // The same game folder under the chosen folder.
            let save = c.save_path();
            let game = p.parent().filter(|d| *d != save.as_path()).and_then(|d| d.file_name()).map(|n| n.to_os_string());
            let mut d = PathBuf::from(&c.compressed_dir);
            if let Some(g) = game {
                d.push(g);
            }
            d
        });
        let target = dest.as_ref().map_or(p.clone(), |d| d.join(p.file_name().unwrap_or_default()));
        let along = |f: f32| set_status(|s| s.compress_progress = (i as f32 + f) / total as f32);
        match super::compress::clip(&p, level, c.keep_originals, dest.as_deref(), &|| stop.load(Ordering::Relaxed), &along) {
            super::compress::Outcome::Smaller(a, b) => {
                saved += a.saturating_sub(b);
                done += 1;
                last = Some((name.clone(), a, b));
                log(&format!("compress: {} {} → {}", p.display(), a, b));
                super::queue_remove(&p);
                super::library::mark_smaller(&target);
                // The Library shows the new size.
                set_status(|s| s.compress_done += 1);
            }
            super::compress::Outcome::Kept => {
                // Already about as small as it gets: marked, so it isn't offered again.
                kept += 1;
                super::queue_remove(&p);
                super::library::mark_smaller(&p);
                set_status(|s| s.compress_done += 1);
            }
            super::compress::Outcome::Stopped => {
                if !whole {
                    super::make_smaller(&p, level);
                }
                break;
            }
            super::compress::Outcome::Failed(e) => {
                log(&format!("compress: {} failed: {e}", p.display()));
                super::queue_remove(&p);
                set_status(|s| s.error = Some(format!("Couldn't make {name} smaller: {e}")));
            }
        }
        i += 1;
    }
    let left = if whole { super::queue().len() } else { 0 };
    if whole && left == 0 {
        super::COMPRESS_GO.store(false, Ordering::Relaxed);
    }
    super::COMPRESS_NOW.store(false, Ordering::Relaxed);
    let msg = match (done, left) {
        (0, 0) if kept > 0 => "Already small: making it smaller again wouldn't save much.".into(),
        (0, 0) => String::new(),
        (0, n) => format!("{n} clip{} to make smaller when no game is running.", if n == 1 { "" } else { "s" }),
        (1, 0) => match &last {
            Some((name, a, b)) => format!("Made {name} smaller: {} → {}.", super::library::size_text(*a), super::library::size_text(*b)),
            None => "Made 1 clip smaller.".into(),
        },
        (d, 0) => format!("Made {d} clips smaller, saving {}.", super::library::size_text(saved)),
        (d, n) => format!("Made {d} smaller (saved {}); {n} more when no game is running.", super::library::size_text(saved)),
    };
    if done > 0 || (kept > 0 && !whole) {
        crate::notice::show(crate::notice::Kind::Done, if done > 0 { "Made smaller" } else { "Already small" }, &msg);
    }
    set_status(|s| {
        s.compressing = false;
        s.compress_done += 1;
        s.compress = msg;
    });
}

/// The save key, registered for this thread; re-registered when the choice changes.
fn hotkey_thread() {
    std::thread::Builder::new()
        .name("replay-key".into())
        .spawn(|| unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let mut current: Option<(u32, u32)> = None;
            loop {
                let c = conf();
                let k = c.key();
                let paused = KEY_PAUSED.load(Ordering::Relaxed);
                // Only while instant replay is on: otherwise the key stays free for other apps.
                let want = if paused || !c.enabled { (0, 0) } else { (k.0, k.1) };
                if current != Some(want) {
                    if current.is_some_and(|c| c.1 != 0) {
                        let _ = UnregisterHotKey(None, 1);
                    }
                    current = Some(want);
                    let (m, vk) = want;
                    if vk == 0 {
                        continue;
                    }
                    let mut mods = MOD_NOREPEAT;
                    if m & 1 != 0 {
                        mods |= MOD_ALT;
                    }
                    if m & 2 != 0 {
                        mods |= MOD_CONTROL;
                    }
                    if m & 4 != 0 {
                        mods |= MOD_SHIFT;
                    }
                    if m & 8 != 0 {
                        mods |= MOD_WIN;
                    }
                    if RegisterHotKey(None, 1, mods, vk).is_err() {
                        log(&format!("save key {} is taken", c.key_name()));
                        set_status(|s| s.error = Some(format!("Another program already uses {}. Choose another save key.", c.key_name())));
                    } else {
                        set_status(|s| {
                            if s.error.as_deref().is_some_and(|e| e.starts_with("Another program already uses")) {
                                s.error = None;
                            }
                        });
                    }
                }
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_HOTKEY {
                        save_now();
                    }
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        })
        .ok();
}

/// Deletes the cache files this recorder made (all of them, or one game's).
fn clean_cache(dir: &Path, pid: Option<u32>) {
    let Ok(list) = std::fs::read_dir(dir) else { return };
    let prefix = match pid {
        Some(p) => format!("gk-replay-{p}-"),
        None => "gk-replay-".into(),
    };
    for e in list.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with(&prefix) && n.ends_with(".mp4") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ------------------------------------------------------------------ a recording session

#[derive(Clone)]
struct Seg {
    path: PathBuf,
    /// Kept in memory instead of at `path`.
    mem: Option<super::memfile::MemFile>,
    /// When it starts and ends, on the session's clock (100 ns units).
    start: i64,
    end: i64,
    /// Where its sound starts (from `start`) and how much went in (100 ns units), for the join:
    /// a piece's sound decodes as starting at 0 and is padded to whole AAC frames at its end.
    /// None for a clip already saved (trimmed as it is).
    sound: Option<(i64, i64)>,
}

impl Seg {
    /// A reader on the piece, in memory or on the disk.
    unsafe fn reader(&self) -> windows::core::Result<IMFSourceReader> {
        match &self.mem {
            Some(m) => MFCreateSourceReaderFromByteStream(&MFCreateMFByteStreamOnStream(&m.stream())?, None),
            None => MFCreateSourceReaderFromURL(&HSTRING::from(self.path.as_os_str()), None),
        }
    }
}

pub(super) enum Msg {
    Video(SendCom<IMFSample>, i64),
    /// Start time and interleaved 16-bit stereo samples.
    Audio(i64, Vec<Vec<i16>>),
    /// Close the current file now; answers when it's on disk.
    Cut(std::sync::mpsc::SyncSender<()>),
    Stop,
}

/// Windows' video system, started for a recording and shut down after it, so its threads and the
/// encoder's parts don't stay loaded between games.
pub(super) struct MediaFoundation;
impl MediaFoundation {
    pub(super) fn start() -> MediaFoundation {
        unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        }
        MediaFoundation
    }
}
impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

struct Session {
    pid: u32,
    hwnd: isize,
    conf: ReplayConf,
    game: String,
    t0: Instant,
    stop: Arc<AtomicBool>,
    tx: Sender<Msg>,
    segs: Arc<Mutex<VecDeque<Seg>>>,
    error: Arc<Mutex<Option<String>>>,
    saving: Arc<AtomicBool>,
    /// Frames sent to the encoder, and frames skipped because it was behind.
    counts: Arc<[std::sync::atomic::AtomicU64; 2]>,
    fps: u32,
    /// The test leaves the cache files to look at.
    keep_cache: AtomicBool,
    /// The game became bigger than this recording: start again at its new size.
    grown: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    /// Last: shut down after everything else has gone.
    _mf: MediaFoundation,
}

impl Session {
    fn start(pid: u32, hwnd: isize, game: &str, c: &ReplayConf) -> Result<Session, String> {
        let mf = MediaFoundation::start();
        // A codec this graphics card can't record (H.265 is the default) falls back to H.264.
        let mut c = c.clone();
        if !c.cpu_encoder && c.codec > 0 && !card_codecs(&c.adapter)[c.codec.min(2) as usize] {
            log(&format!("this graphics card can't record {}: H.264 instead", super::quality::CODECS[c.codec.min(2) as usize]));
            c.codec = 0;
        }
        let c = &c;
        let cache = c.cache_path();
        std::fs::create_dir_all(&cache).map_err(|e| format!("Couldn't use the cache folder: {e}"))?;
        clean_cache(&cache, Some(pid));
        AV1_SIZE.store(c.codec == 2 && !c.cpu_encoder, Ordering::Relaxed);
        let t0 = Instant::now();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel::<Msg>();
        let inflight = Arc::new(AtomicUsize::new(0));
        let error = Arc::new(Mutex::new(None));
        let (height, fps, mbps) = super::quality::settings(c);
        let fps = fps.clamp(10, 144);
        let (adapter, cfr) = (c.adapter.clone(), c.cfr);

        // Capture first: it decides the size and shares the GPU with the encoder.
        let (itx, irx) = sync_channel(1);
        let counts: Arc<[std::sync::atomic::AtomicU64; 2]> = Arc::new(Default::default());
        let grown = Arc::new(AtomicBool::new(false));
        let cap = {
            let (stop, tx, inflight, counts, grown) = (stop.clone(), tx.clone(), inflight.clone(), counts.clone(), grown.clone());
            std::thread::Builder::new().name("replay-capture".into()).spawn(move || capture_thread(hwnd, fps, height, adapter, cfr, t0, tx, inflight, stop, itx, counts, grown)).map_err(|e| e.to_string())?
        };
        let (w, h, devmgr) = match irx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                stop.store(true, Ordering::Relaxed);
                return Err(e);
            }
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                return Err("The capture didn't start.".into());
            }
        };
        let mut threads = vec![cap];
        // Sound: the chosen sources, mixed into one track (and one each, if asked).
        let mut tracks = 0usize;
        {
            let (atx, arx) = sync_channel(1);
            let (stop, tx, conf) = (stop.clone(), tx.clone(), c.clone());
            if let Ok(t) = std::thread::Builder::new().name("replay-mixer".into()).spawn(move || super::sound::run(t0, tx, stop, atx, conf, pid)) {
                threads.push(t);
                tracks = arx.recv_timeout(Duration::from_secs(5)).unwrap_or(0);
            }
        }
        let rate = (tracks > 0).then_some(super::sound::RATE);
        let segs = Arc::new(Mutex::new(VecDeque::new()));
        let bitrate = mbps.clamp(1, 200) * 1_000_000;
        let enc = EncCfg { w, h, fps, bitrate, rate, tracks, dir: cache, pid, devmgr, codec: c.codec.min(2), cpu: c.cpu_encoder, memory: c.cache_in_memory, vfr: !c.cfr };
        {
            let (segs, inflight, error) = (segs.clone(), inflight.clone(), error.clone());
            threads.push(std::thread::Builder::new().name("replay-encoder".into()).spawn(move || encoder_thread(enc, rx, segs, inflight, error)).map_err(|e| e.to_string())?);
        }
        let game = if game.is_empty() { "the game".to_string() } else { game.to_string() };
        log(&format!("recording {game}: {w}x{h} at {fps} fps ({}), {} kbit/s, {} on the {}, sound {}", if c.cfr { "constant" } else { "variable" }, bitrate / 1000, super::quality::CODECS[c.codec.min(2) as usize], if c.cpu_encoder { "CPU" } else { "graphics card" }, if rate.is_some() { format!("on, {tracks} track(s)") } else { "off".into() }));
        Ok(Session { pid, hwnd, conf: c.clone(), game, t0, stop, tx, segs, error, saving: Arc::new(AtomicBool::new(false)), counts, fps, keep_cache: AtomicBool::new(false), grown, threads, _mf: mf })
    }

    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Msg::Stop);
        for t in self.threads {
            let _ = t.join();
        }
        // Let a clip being saved finish before its files go.
        let start = Instant::now();
        while self.saving.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if !self.keep_cache.load(Ordering::Relaxed) {
            clean_cache(&self.conf.cache_path(), Some(self.pid));
        }
    }

    /// Deletes cache files older than a clip needs.
    fn trim(&self, seconds: u32) {
        if self.saving.load(Ordering::Relaxed) {
            return;
        }
        let keep_from = now(self.t0) - (seconds as i64 + 2 * SEGMENT_SECS as i64) * HNS;
        let mut segs = self.segs.lock().unwrap();
        while segs.front().is_some_and(|s| s.end < keep_from) {
            if let Some(s) = segs.pop_front() {
                if s.mem.is_none() {
                    let _ = std::fs::remove_file(&s.path);
                }
            }
        }
    }

    fn save(&self, c: &ReplayConf) {
        if self.saving.swap(true, Ordering::Relaxed) {
            crate::notice::show(crate::notice::Kind::Info, "Still saving", "The last clip isn't finished yet. Try again in a moment.");
            return;
        }
        // Close the file being written, so the clip reaches this moment.
        let (rtx, rrx) = sync_channel(1);
        let _ = self.tx.send(Msg::Cut(rtx));
        if rrx.recv_timeout(Duration::from_secs(15)).is_err() {
            log("save: the encoder is behind; saving what's on disk");
        }
        // The newest files that cover the clip length (counted back from the newest file, so a
        // busy PC that left the encoder behind still gets a clip).
        let all = self.segs.lock().unwrap().len();
        let list: Vec<Seg> = {
            let segs = self.segs.lock().unwrap();
            let mut pick: Vec<Seg> = Vec::new();
            let mut covered = 0i64;
            for seg in segs.iter().rev() {
                if covered >= c.seconds as i64 * HNS {
                    break;
                }
                covered += (seg.end - seg.start).max(0);
                pick.push(seg.clone());
            }
            pick.reverse();
            pick
        };
        let held: usize = self.segs.lock().unwrap().iter().filter_map(|s| s.mem.as_ref().map(|m| m.len())).sum();
        log(&format!("save asked: {all} files in the cache{}, {} in the last {} s", if held > 0 { format!(" ({:.1} MB in memory)", held as f64 / 1e6) } else { String::new() }, list.len(), c.seconds));
        let dir = c.save_path().join(clean(&self.game));
        let out = dir.join(clip_name(&self.game));
        let saving = self.saving.clone();
        let seconds = c.seconds;
        let compress_after = c.compress;
        // The separate tracks' names, for the editor's Audio panel.
        let (track_names, track_keys): (Vec<String>, Vec<String>) = {
            let list = self.conf.recorded_sources();
            if self.conf.separate_tracks && list.len() > 1 { list.iter().map(|s| (s.name.clone(), s.key.clone())).unzip() } else { (Vec::new(), Vec::new()) }
        };
        std::thread::spawn(move || {
            com();
            let _mf = MediaFoundation::start();
            let r = if list.is_empty() {
                Err("Nothing recorded yet.".to_string())
            } else {
                // Where the clip starts in the first file: the clip length back from the end.
                let cut = (list[list.len() - 1].end - seconds as i64 * HNS - list[0].start).max(0);
                std::fs::create_dir_all(&dir).map_err(|e| format!("Couldn't use the save folder: {e}")).and_then(|_| join(&list, &out, cut, i64::MAX, None, false).map_err(|e| format!("Couldn't save the clip: {e}")))
            };
            saving.store(false, Ordering::Relaxed);
            log(&format!("save: {} files -> {} : {:?}", list.len(), out.display(), r));
            match r {
                Ok(()) => {
                    if !track_names.is_empty() {
                        super::library::save_tracks(&out, &super::library::TrackInfo { volumes: vec![1.0; track_names.len()], names: track_names, keys: track_keys, v: 2 });
                    }
                    if compress_after {
                        super::queue_add(&out);
                    }
                    set_status(|s| {
                        s.last_clip = Some(out.clone());
                        s.error = None;
                    });
                    crate::notice::show(crate::notice::Kind::Done, "Clip saved", &format!("The last {}, in your Library.", length_words(seconds)));
                }
                Err(e) => {
                    set_status(|s| s.error = Some(e.clone()));
                    crate::notice::show(crate::notice::Kind::Warning, "Couldn't save the clip", &e);
                }
            }
        });
    }
}

fn clean(name: &str) -> String {
    let s: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { ' ' } else { c }).collect();
    let s = s.trim().to_string();
    if s.is_empty() {
        "Clips".into()
    } else {
        s
    }
}

// ------------------------------------------------------------------ capture

fn texture(dev: &ID3D11Device, w: u32, h: u32, fmt: DXGI_FORMAT, bind: u32) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { dev.CreateTexture2D(&desc, None, Some(&mut t)) }.map_err(|e| format!("texture: {e}"))?;
    t.ok_or_else(|| "texture: none".into())
}

/// The picture clips show while the game isn't in front: a dark screen with a paused monitor and
/// "Game out of focus", drawn once with Direct2D on the capture's own device, at the capture's size.
fn away_card(dev: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D, String> {
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::Win32::Graphics::Dxgi::IDXGISurface;
    let tex = texture(dev, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
    let e = |e: windows::core::Error| format!("card: {e}");
    unsafe {
        let surface: IDXGISurface = tex.cast().map_err(e)?;
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(e)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(e)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = d2d.CreateDxgiSurfaceRenderTarget(&surface, &props).map_err(e)?;
        let col = |c: u32| D2D1_COLOR_F { r: ((c >> 16) & 255) as f32 / 255.0, g: ((c >> 8) & 255) as f32 / 255.0, b: (c & 255) as f32 / 255.0, a: 1.0 };
        let (white, grey, orange) = (rt.CreateSolidColorBrush(&col(0xffffff), None).map_err(e)?, rt.CreateSolidColorBrush(&col(0x9a9aa3), None).map_err(e)?, rt.CreateSolidColorBrush(&col(0xf97316), None).map_err(e)?);
        let round = d2d
            .CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES { startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, dashCap: D2D1_CAP_STYLE_ROUND, lineJoin: D2D1_LINE_JOIN_ROUND, miterLimit: 1.0, dashStyle: D2D1_DASH_STYLE_SOLID, dashOffset: 0.0 }, None)
            .ok();
        // Sizes for a 1080-line picture, scaled to this one.
        let u = h as f32 / 1080.0;
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0 - 60.0 * u);
        let p = |x: f32, y: f32| windows_numerics::Vector2 { X: cx + x * u, Y: cy + y * u };
        rt.BeginDraw();
        rt.Clear(Some(&col(0x0b0b0d)));
        // A monitor on its stand, with an orange pause sign on the screen.
        let screen = D2D_RECT_F { left: cx - 95.0 * u, top: cy - 70.0 * u, right: cx + 95.0 * u, bottom: cy + 55.0 * u };
        rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: screen, radiusX: 16.0 * u, radiusY: 16.0 * u }, &grey, 11.0 * u, round.as_ref());
        rt.DrawLine(p(0.0, 60.0), p(0.0, 88.0), &grey, 11.0 * u, round.as_ref());
        rt.DrawLine(p(-45.0, 92.0), p(45.0, 92.0), &grey, 11.0 * u, round.as_ref());
        for x in [-17.0f32, 17.0] {
            let bar = D2D_RECT_F { left: cx + (x - 8.0) * u, top: cy - 33.0 * u, right: cx + (x + 8.0) * u, bottom: cy + 18.0 * u };
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar, radiusX: 4.0 * u, radiusY: 4.0 * u }, &orange);
        }
        // The words, centred under it.
        let text = |s: &str, size: f32, weight: DWRITE_FONT_WEIGHT, top: f32, brush: &ID2D1SolidColorBrush| {
            if let Ok(tf) = dw.CreateTextFormat(windows::core::w!("Segoe UI"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * u, windows::core::w!("en-us")) {
                let _ = tf.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                let s: Vec<u16> = s.encode_utf16().collect();
                let r = D2D_RECT_F { left: 0.0, top: cy + top * u, right: w as f32, bottom: cy + (top + size * 2.0) * u };
                rt.DrawText(&s, &tf, &r, brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            }
        };
        text("Game out of focus", 46.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 140.0, &white);
        text("The picture comes back when the game is in front again", 26.0, DWRITE_FONT_WEIGHT_NORMAL, 208.0, &grey);
        rt.EndDraw(None, None).map_err(e)?;
    }
    Ok(tex)
}

/// Draws the overlay onto the game's frames where it shows on screen (Overlay › In replay clips):
/// the picture the overlay last drew, kept on the graphics card and redone when it changes.
struct OverlayPainter {
    rt: windows::Win32::Graphics::Direct2D::ID2D1RenderTarget,
    seen: u64,
    pic: Option<(windows::Win32::Graphics::Direct2D::ID2D1Bitmap, windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F)>,
}

impl Drop for OverlayPainter {
    fn drop(&mut self) {
        crate::overlay::FOR_CLIPS_WANTED.store(false, Ordering::Relaxed);
    }
}

impl OverlayPainter {
    fn new(target: &ID3D11Texture2D) -> Result<OverlayPainter, String> {
        use windows::Win32::Graphics::Direct2D::Common::*;
        use windows::Win32::Graphics::Direct2D::*;
        let e = |e: windows::core::Error| format!("overlay in clips: {e}");
        unsafe {
            let surface: windows::Win32::Graphics::Dxgi::IDXGISurface = target.cast().map_err(e)?;
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(e)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = d2d.CreateDxgiSurfaceRenderTarget(&surface, &props).map_err(e)?;
            crate::overlay::FOR_CLIPS_WANTED.store(true, Ordering::Relaxed);
            Ok(OverlayPainter { rt, seen: 0, pic: None })
        }
    }

    /// Onto the frame just copied in (the window's top-left is the frame's).
    fn paint(&mut self, hwnd: HWND) {
        use windows::Win32::Graphics::Direct2D::Common::*;
        use windows::Win32::Graphics::Direct2D::*;
        let (n, pic) = crate::overlay::for_clips();
        unsafe {
            if n != self.seen {
                self.seen = n;
                self.pic = pic.and_then(|p| {
                    // Where the window starts on screen, as Windows captures it (without its shadow);
                    // the main screen's corner for the screen test.
                    let mut r = windows::Win32::Foundation::RECT::default();
                    if hwnd.0.is_null() {
                        let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO { cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32, ..Default::default() };
                        let _ = windows::Win32::Graphics::Gdi::GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY), &mut mi);
                        r = mi.rcMonitor;
                    } else {
                        windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(hwnd, windows::Win32::Graphics::Dwm::DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of_val(&r) as u32).ok()?;
                    }
                    let props = D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0 };
                    let b = self.rt.CreateBitmap(D2D_SIZE_U { width: p.w, height: p.h }, Some(p.bgra.as_ptr() as *const _), p.w * 4, &props).ok()?;
                    let (x, y) = ((p.x - r.left) as f32, (p.y - r.top) as f32);
                    Some((b, D2D_RECT_F { left: x, top: y, right: x + p.w as f32, bottom: y + p.h as f32 }))
                });
            }
            if let Some((b, at)) = &self.pic {
                self.rt.BeginDraw();
                self.rt.DrawBitmap(b, Some(at), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
                let _ = self.rt.EndDraw(None, None);
            }
        }
    }
}

/// Whether the game is the program in front (its window, or another window of the same program).
fn game_in_front(hwnd: HWND, pid: u32) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg == hwnd {
            return true;
        }
        if fg.0.is_null() {
            return false;
        }
        let mut p = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut p));
        p != 0 && p == pid
    }
}

/// The recording test's out-of-focus check: the card from 6 to 8 s into the recording.
static FOCUS_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The recording test's overlay check: the overlay drawn onto the screen recording.
static OVERLAY_TEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static NO_PAINT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

type InitResult = Result<(u32, u32, SendCom<IMFDXGIDeviceManager>), String>;

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn capture_thread(hwnd: isize, fps: u32, height: u32, adapter: String, cfr: bool, t0: Instant, tx: Sender<Msg>, inflight: Arc<AtomicUsize>, stop: Arc<AtomicBool>, init: std::sync::mpsc::SyncSender<InitResult>, counts: Arc<[std::sync::atomic::AtomicU64; 2]>, grown: Arc<AtomicBool>) {
    com();
    // Recording the whole screen (the test, or a window Windows won't capture): the overlay is in it already.
    let whole_screen = std::cell::Cell::new(hwnd == 0);
    let setup = || -> Result<_, String> {
        unsafe {
            let hwnd = HWND(hwnd as *mut _);
            let mut dev = None;
            let mut ctx = None;
            // The chosen graphics card, or Windows' main one.
            let card: Option<windows::Win32::Graphics::Dxgi::IDXGIAdapter> = (!adapter.is_empty()).then(|| find_adapter(&adapter)).flatten().and_then(|a| a.cast().ok());
            let driver = if card.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
            D3D11CreateDevice(card.as_ref(), driver, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))
                .map_err(|e| format!("Couldn't use the graphics card: {e}"))?;
            let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev.ok_or("no device")?, ctx.ok_or("no context")?);
            let mt: ID3D11Multithread = dev.cast().map_err(|e| e.to_string())?;
            let _ = mt.SetMultithreadProtected(true);
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(|e| e.to_string())?;
            // The window; its whole screen when the window can't be captured (or for the test).
            let item: GraphicsCaptureItem = match (!hwnd.0.is_null()).then(|| interop.CreateForWindow(hwnd)) {
                Some(Ok(i)) => i,
                other => {
                    if let Some(Err(e)) = other {
                        log(&format!("window capture refused ({e}), recording its screen"));
                    }
                    whole_screen.set(true);
                    interop.CreateForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY)).map_err(|e| format!("Windows refused the capture: {e}"))?
                }
            };
            let dxgi: IDXGIDevice = dev.cast().map_err(|e| e.to_string())?;
            let wrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).and_then(|i| i.cast()).map_err(|e| e.to_string())?;
            let size = item.Size().map_err(|e| e.to_string())?;
            let (mw, mh) = (size.Width.max(16) as u32, size.Height.max(16) as u32);
            // The chosen height (never bigger than the game), even numbers, at most 4K.
            let (w, h) = super::quality::out_size(mw, mh, height);
            let (w, h) = if AV1_SIZE.load(Ordering::Relaxed) { super::quality::av1_size(w, h) } else { (w, h) };
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&wrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 3, size).map_err(|e| e.to_string())?;
            let session = pool.CreateCaptureSession(&item).map_err(|e| e.to_string())?;
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIsBorderRequired(false);
            // Windows hands out at most about 60 frames a second unless asked for more (Windows 11
            // 24H2 and later; older versions refuse and stay at their rate).
            let every = windows::Foundation::TimeSpan { Duration: (HNS / fps.max(1) as i64).max(1) };
            if let Err(e) = session.SetMinUpdateInterval(every) {
                log(&format!("capture: couldn't ask for more than 60 frames a second ({e})"));
            }
            session.StartCapture().map_err(|e| e.to_string())?;
            let mirror = texture(&dev, mw, mh, DXGI_FORMAT_B8G8R8A8_UNORM, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
            // The video processor: BGRA to NV12 (BT.709, studio range), scaled to the output size.
            let vdev: ID3D11VideoDevice = dev.cast().map_err(|e| e.to_string())?;
            let vctx: ID3D11VideoContext = ctx.cast().map_err(|e| e.to_string())?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: mw,
                InputHeight: mh,
                OutputFrameRate: rate,
                OutputWidth: w,
                OutputHeight: h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let en = vdev.CreateVideoProcessorEnumerator(&cd).map_err(|e| format!("video processor: {e}"))?;
            let vp = vdev.CreateVideoProcessor(&en, 0).map_err(|e| format!("video processor: {e}"))?;
            vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 });
            vctx.VideoProcessorSetOutputColorSpace(&vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) });
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut input = None;
            vdev.CreateVideoProcessorInputView(&mirror, &en, &ivd, Some(&mut input)).map_err(|e| e.to_string())?;
            let input = input.ok_or("no input view")?;
            // Media Foundation shares this device; its pool of NV12 samples is what we fill.
            let mut token = 0u32;
            let mut dm: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut token, &mut dm).map_err(|e| e.to_string())?;
            let dm = dm.ok_or("no device manager")?;
            dm.ResetDevice(&dev, token).map_err(|e| e.to_string())?;
            let mut p = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut p).map_err(|e| e.to_string())?;
            let alloc = IMFVideoSampleAllocatorEx::from_raw(p);
            alloc.SetDirectXManager(&dm).map_err(|e| e.to_string())?;
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2).map_err(|e| e.to_string())?;
            let attrs = attrs.ok_or("no attributes")?;
            let _ = attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32);
            let _ = attrs.SetUINT32(&MF_SA_D3D11_USAGE, D3D11_USAGE_DEFAULT.0 as u32);
            let mt_nv12 = video_type(&MFVideoFormat_NV12, w, h, fps).map_err(|e| e.to_string())?;
            alloc.InitializeSampleAllocatorEx(24, 24, &attrs, &mt_nv12).map_err(|e| format!("sample pool: {e}"))?;
            Ok((dev, ctx, mt, pool, session, item, wrt, mirror, vdev, vctx, vp, en, input, dm, alloc, w, h, mw, mh))
        }
    };
    let (dev, ctx, mt, pool, _session, _item, wrt, mirror, vdev, vctx, vp, en, input, dm, alloc, w, h, mw, mh) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = init.send(Err(e));
            return;
        }
    };
    let _ = init.send(Ok((w, h, SendCom(dm))));
    let period = HNS / fps as i64;
    let mut last_slot = -1i64;
    let mut last_t = -1i64;
    let mut sent = 0u64;
    let mut last_sent = Instant::now();
    let mut views: HashMap<usize, ID3D11VideoProcessorOutputView> = HashMap::new();
    // Out of focus: the card instead of the game (the sound carries on). Only for a game's window;
    // the screen test shows it from 6 to 8 s when asked.
    let focus_test = FOCUS_TEST.load(Ordering::Relaxed);
    let card: Option<ID3D11VideoProcessorInputView> = (hwnd != 0 || focus_test)
        .then(|| {
            let tex = away_card(&dev, mw, mh).map_err(|e| log(&format!("capture: no out-of-focus picture ({e})"))).ok()?;
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut v = None;
            unsafe { vdev.CreateVideoProcessorInputView(&tex, &en, &ivd, Some(&mut v)) }.ok()?;
            v
        })
        .flatten();
    let game_pid = {
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut p)) };
        p
    };
    // The overlay, on a game's frames only.
    let mut overlay = ((!whole_screen.get() || OVERLAY_TEST.load(Ordering::Relaxed)) && !NO_PAINT.load(Ordering::Relaxed)).then(|| OverlayPainter::new(&mirror).map_err(|e| log(&format!("capture: {e}"))).ok()).flatten();
    let started = Instant::now();
    let (mut away, mut out_since, mut card_sent): (bool, Option<Instant>, u64) = (false, None, 0);
    // The game's picture size: the capture follows it when the game changes size (or comes back
    // from being minimised), and the part of the mirror it fills is what gets scaled.
    let mut pool_size = windows::Graphics::SizeInt32 { Width: mw as i32, Height: mh as i32 };
    let mut game_rect = windows::Win32::Foundation::RECT { left: 0, top: 0, right: mw as i32, bottom: mh as i32 };
    let full_rect = game_rect;
    let mut grown_since: Option<Instant> = None;
    let pacer = Pacer::new();
    while !stop.load(Ordering::Relaxed) {
        let t = now(t0);
        let slot = t / period;
        if slot == last_slot {
            // Until the next frame's moment, in one wait.
            pacer.wait((slot + 1) * period - t);
            continue;
        }
        last_slot = slot;
        unsafe {
            // The newest frame (the pool is free-threaded: no lock needed).
            let mut newest = None;
            while let Ok(f) = pool.TryGetNextFrame() {
                if let Some(old) = newest.replace(f) {
                    let _ = old.Close();
                }
            }
            let close = |f: Option<windows::Graphics::Capture::Direct3D11CaptureFrame>| {
                if let Some(f) = f {
                    let _ = f.Close();
                }
            };
            // A minimised window comes as its title-bar strip (160x28): not the game's picture.
            if newest.as_ref().and_then(|f| f.ContentSize().ok()).is_some_and(|cs| cs.Width < 320 || cs.Height < 180) {
                close(newest.take());
            }
            // The game changed size: new frames at the new size (Windows keeps the old one otherwise).
            if let Some(cs) = newest.as_ref().and_then(|f| f.ContentSize().ok()) {
                if cs.Width > 0 && cs.Height > 0 && (cs.Width != pool_size.Width || cs.Height != pool_size.Height) && pool.Recreate(&wrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 3, cs).is_ok() {
                    log(&format!("capture: the game is now {}x{} (was {}x{})", cs.Width, cs.Height, pool_size.Width, pool_size.Height));
                    pool_size = cs;
                }
                // Bigger than this recording for 1.5 s (a game going full screen after starting in a window):
                // start again at the new size, as the picture would be cut to the old one.
                if hwnd != 0 && cs.Width > 0 && (cs.Width as u32 > mw || cs.Height as u32 > mh) {
                    if grown_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(1500) && !grown.swap(true, Ordering::Relaxed) {
                        log(&format!("capture: the game stays {}x{}, bigger than the recording ({mw}x{mh})", cs.Width, cs.Height));
                    }
                } else {
                    grown_since = None;
                }
            }
            // Out of the game (Alt+Tab, another window clicked): the card after 0.3 s, so Alt+Tab's
            // own switcher or a moment's click doesn't flash it; back to the game at once.
            let out = if focus_test {
                (6.0..8.0).contains(&started.elapsed().as_secs_f64())
            } else {
                hwnd != 0 && !game_in_front(HWND(hwnd as *mut _), game_pid)
            };
            let now_away = card.is_some() && out && out_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(300);
            if !out {
                out_since = None;
            }
            let changed = now_away != away;
            if changed {
                away = now_away;
                if away {
                    card_sent = 0;
                    log("capture: the game is out of focus, showing the out-of-focus picture");
                } else {
                    log(&format!("capture: the game is in front again ({card_sent} pictures of the card sent)"));
                }
            }
            // Frames the game draws while away aren't shown.
            let fresh = newest.is_some() && !away;
            // Variable frame rate: only frames the game drew (and one a second when nothing changes,
            // so files still turn over and a clip always has a picture).
            if !cfr && !fresh && !changed && sent > 0 && last_sent.elapsed() < Duration::from_secs(1) {
                close(newest);
                continue;
            }
            // The encoder is behind: skip this frame rather than queue it.
            // (12 of the pool's 24 frames: enough to ride out the moment a new cache file starts.)
            if inflight.load(Ordering::Relaxed) >= 12 {
                counts[1].fetch_add(1, Ordering::Relaxed);
                close(newest);
                continue;
            }
            // A buffer from Media Foundation's pool, taken before locking the device: the encoder
            // holds Media Foundation's device lock while it waits for the device, so taking them in
            // the other order deadlocks (it did with NVIDIA's encoder in a game).
            let Ok(sample) = alloc.AllocateSample() else {
                counts[1].fetch_add(1, Ordering::Relaxed);
                close(newest);
                continue;
            };
            // The encoder refuses a buffer that says it holds nothing: mark the whole surface as filled.
            if let Ok(b) = sample.GetBufferByIndex(0) {
                if let Ok(n) = b.GetMaxLength() {
                    let _ = b.SetCurrentLength(n);
                }
            }
            let target = sample.GetBufferByIndex(0).ok().and_then(|b| b.cast::<IMFDXGIBuffer>().ok()).and_then(|d| {
                let mut p = std::ptr::null_mut();
                d.GetResource(&ID3D11Texture2D::IID, &mut p).ok()?;
                Some(ID3D11Texture2D::from_raw(p))
            });
            let Some(target) = target else {
                close(newest);
                continue;
            };
            mt.Enter();
            // The newest frame into the mirror (an unchanged screen repeats the last one).
            if let Some(frame) = newest.as_ref().filter(|_| !away) {
                if let (Ok(cs), Ok(surface)) = (frame.ContentSize(), frame.Surface()) {
                    if let Ok(tex) = surface.cast::<IDirect3DDxgiInterfaceAccess>().and_then(|a| a.GetInterface::<ID3D11Texture2D>()) {
                        let cw = (cs.Width.max(0) as u32).min(mw);
                        let ch = (cs.Height.max(0) as u32).min(mh);
                        if cw > 0 && ch > 0 {
                            let b = D3D11_BOX { left: 0, top: 0, front: 0, right: cw, bottom: ch, back: 1 };
                            ctx.CopySubresourceRegion(&mirror, 0, 0, 0, 0, &tex, 0, Some(&b));
                            game_rect.right = cw as i32;
                            game_rect.bottom = ch as i32;
                            if let Some(o) = overlay.as_mut() {
                                o.paint(HWND(hwnd as *mut _));
                            }
                        }
                    }
                }
            }
            let key = target.as_raw() as usize;
            if !views.contains_key(&key) {
                let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } } };
                let mut v = None;
                if vdev.CreateVideoProcessorOutputView(&target, &en, &ovd, Some(&mut v)).is_ok() {
                    if let Some(v) = v {
                        views.insert(key, v);
                    }
                }
            }
            let ok = views.get(&key).is_some_and(|view| {
                let (src, rect) = match &card {
                    Some(c) if away => (c.clone(), full_rect),
                    _ => (input.clone(), game_rect),
                };
                vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&rect));
                let streams = [D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(Some(src)), ..Default::default() }];
                let r = vctx.VideoProcessorBlt(&vp, view, 0, &streams);
                let [mut s] = streams;
                std::mem::ManuallyDrop::drop(&mut s.pInputSurface);
                r.is_ok()
            });
            mt.Leave();
            close(newest);
            if !ok {
                continue;
            }
            // The real time since the last frame sent (variable frame rate: not always 1/fps).
            let this_t = slot * period;
            let len = if last_t >= 0 { (this_t - last_t).clamp(period, HNS) } else { period };
            last_t = this_t;
            let _ = sample.SetSampleDuration(len);
            inflight.fetch_add(1, Ordering::Relaxed);
            sent += 1;
            if away {
                card_sent += 1;
            }
            counts[0].fetch_add(1, Ordering::Relaxed);
            last_sent = Instant::now();
            if sent == 1 || sent == fps as u64 * 10 {
                log(&format!("capture: {sent} frames sent"));
            }
            if tx.send(Msg::Video(SendCom(sample), slot * period)).is_err() {
                break;
            }
        }
    }
    // Windows keeps capturing (and the graphics card's device, with its driver's threads, stays
    // alive) until both are closed: dropping them isn't enough.
    let _ = _session.Close();
    let _ = pool.Close();
}

fn video_type(sub: &windows::core::GUID, w: u32, h: u32, fps: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, sub)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(t)
    }
}

// ------------------------------------------------------------------ encoder

struct EncCfg {
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u32,
    rate: Option<u32>,
    /// Sound tracks: the mix, then one per source when they're kept apart.
    tracks: usize,
    dir: PathBuf,
    pid: u32,
    devmgr: SendCom<IMFDXGIDeviceManager>,
    /// 0 H.264, 1 H.265, 2 AV1.
    codec: u32,
    /// The processor's encoder instead of the graphics card's.
    cpu: bool,
    /// Cache pieces kept in memory instead of files.
    memory: bool,
    /// Variable frame rate: a key frame every second by the clock (60 frames can take a long time
    /// on a still screen, and clips start on a key frame).
    vfr: bool,
}

struct Writer {
    w: IMFSinkWriter,
    path: PathBuf,
    /// In memory (no file at `path`, which only names it in replay.log).
    mem: Option<super::memfile::MemFile>,
    video: u32,
    audio: Vec<u32>,
    start: i64,
    end: i64,
    /// What went in, for replay.log.
    frames: std::cell::Cell<u32>,
    sound: std::cell::Cell<i64>,
    sound_errors: std::cell::Cell<u32>,
    /// When its first sound sample is, from `start`.
    sound_first: std::cell::Cell<Option<i64>>,
    /// How much sound past its end it got (see SOUND_OVERLAP).
    overlap: std::cell::Cell<i64>,
}

unsafe impl Send for Writer {}

impl Writer {
    /// `pass`: the video comes already encoded (the session's one encoder) and is only stored.
    fn new(cfg: &EncCfg, n: u64, pass: Option<&IMFMediaType>) -> Result<Writer, String> {
        let path = cfg.dir.join(format!("gk-replay-{}-{n:06}.mp4", cfg.pid));
        unsafe {
            let mut a: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut a, 4).map_err(|e| e.to_string())?;
            let a = a.ok_or("no attributes")?;
            a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4).map_err(|e| e.to_string())?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, u32::from(!cfg.cpu && pass.is_none())).map_err(|e| e.to_string())?;
            a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1).map_err(|e| e.to_string())?;
            // The graphics card's encoder reads the frames where they are; the CPU's gets copies.
            if !cfg.cpu && pass.is_none() {
                a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &cfg.devmgr.0).map_err(|e| e.to_string())?;
            }
            // In memory: room for a piece at the bitrate (and the sound) set aside, with a quarter spare.
            let mem = cfg.memory.then(|| super::memfile::MemFile::new((cfg.bitrate as usize + 200_000) / 8 * super::SEGMENT_SECS as usize * 5 / 4));
            let w = match &mem {
                Some(m) => {
                    let bs = MFCreateMFByteStreamOnStream(&m.stream()).map_err(|e| format!("Couldn't keep the recording in memory: {e}"))?;
                    MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), &bs, &a).map_err(|e| format!("Couldn't keep the recording in memory: {e}"))?
                }
                None => MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &a).map_err(|e| format!("Couldn't write to the cache folder: {e}"))?,
            };
            let video = match pass {
                Some(t) => {
                    let video = w.AddStream(t).map_err(|e| format!("The video couldn't be stored: {e}"))?;
                    w.SetInputMediaType(video, t, None).map_err(|e| format!("The video couldn't be stored: {e}"))?;
                    video
                }
                None => Self::encoding_stream(cfg, n, &w)?,
            };
            let mut audio = Vec::new();
            for _ in 0..cfg.tracks {
                let Some(rate) = cfg.rate else { break };
                let o = MFCreateMediaType().map_err(|e| e.to_string())?;
                o.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
                o.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|e| e.to_string())?;
                o.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
                o.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(|e| e.to_string())?;
                o.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).map_err(|e| e.to_string())?;
                o.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000).map_err(|e| e.to_string())?;
                o.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(|e| e.to_string())?;
                let i = MFCreateMediaType().map_err(|e| e.to_string())?;
                i.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
                i.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(|e| e.to_string())?;
                i.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
                i.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate).map_err(|e| e.to_string())?;
                i.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).map_err(|e| e.to_string())?;
                i.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).map_err(|e| e.to_string())?;
                i.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 4 * rate).map_err(|e| e.to_string())?;
                if let Ok(idx) = w.AddStream(&o) {
                    if w.SetInputMediaType(idx, &i, None).is_ok() {
                        audio.push(idx);
                    }
                }
            }
            w.BeginWriting().map_err(|e| format!("The video encoder didn't start: {e}"))?;
            if n == 1 && pass.is_none() {
                // Which encoder Windows picked: the graphics card's, or the slow one on the CPU.
                let name = w.cast::<IMFSinkWriterEx>().ok().and_then(|x| {
                    (0..4).find_map(|i| {
                        let mut t: Option<IMFTransform> = None;
                        x.GetTransformForStream(video, i, None, &mut t).ok()?;
                        let a = t?.GetAttributes().ok()?;
                        let hw = a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0 || a.GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute).is_ok();
                        let mut buf = [0u16; 128];
                        let n = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None).ok().map(|_| String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string()).unwrap_or_default();
                        (hw || !n.is_empty()).then(|| format!("{n} (hardware: {hw})"))
                    })
                });
                log(&format!("video encoder: {}", name.unwrap_or_else(|| "unknown".into())));
            }
            Ok(Writer { w, path, mem, video, audio, start: -1, end: -1, frames: Default::default(), sound: Default::default(), sound_errors: Default::default(), sound_first: Default::default(), overlap: Default::default() })
        }
    }

    /// The video stream with Windows' encoder inside this file's writer (the processor's encoder,
    /// or when the session's own encoder couldn't start).
    fn encoding_stream(cfg: &EncCfg, n: u64, w: &IMFSinkWriter) -> Result<u32, String> {
        unsafe {
            let subtype = [MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_AV1][cfg.codec.min(2) as usize];
            let out = video_type(&subtype, cfg.w, cfg.h, cfg.fps).map_err(|e| e.to_string())?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate).map_err(|e| e.to_string())?;
            match cfg.codec {
                0 => out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32).map_err(|e| e.to_string())?,
                1 => out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH265VProfile_Main_420_8.0 as u32).map_err(|e| e.to_string())?,
                _ => {}
            }
            let inp = video_type(&MFVideoFormat_NV12, cfg.w, cfg.h, cfg.fps).map_err(|e| e.to_string())?;
            for t in [&out, &inp] {
                let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
                let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            }
            let video = w.AddStream(&out).map_err(|e| e.to_string())?;
            if n == 1 {
                log("writer: stream added");
            }
            let mut p: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut p, 2).map_err(|e| e.to_string())?;
            let p = p.ok_or("no attributes")?;
            // A key frame every second and no B-frames: clips can be joined and cut cleanly.
            let _ = p.SetUINT32(&CODECAPI_AVEncMPVGOPSize, cfg.fps);
            let _ = p.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            w.SetInputMediaType(video, &inp, &p).map_err(|e| format!("The graphics card's video encoder refused the format: {e}"))?;
            if n == 1 {
                log("writer: encoder ready");
            }
            Ok(video)
        }
    }

    fn write_audio(&self, track: usize, rate: u32, t: i64, pcm: &[i16]) {
        let Some(&idx) = self.audio.get(track) else { return };
        if pcm.is_empty() || self.start < 0 {
            return;
        }
        let bytes: Vec<u8> = pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
        let dur = (pcm.len() / 2) as i64 * HNS / rate as i64;
        unsafe {
            let Ok(buf) = MFCreateMemoryBuffer(bytes.len() as u32) else { return };
            let mut p = std::ptr::null_mut();
            if buf.Lock(&mut p, None, None).is_err() {
                return;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = buf.Unlock();
            let _ = buf.SetCurrentLength(bytes.len() as u32);
            let Ok(s) = MFCreateSample() else { return };
            let _ = s.AddBuffer(&buf);
            let _ = s.SetSampleTime(t - self.start);
            let _ = s.SetSampleDuration(dur);
            match self.w.WriteSample(idx, &s) {
                Ok(()) => {
                    if track == 0 {
                        if self.sound_first.get().is_none() {
                            self.sound_first.set(Some(t - self.start));
                        }
                        self.sound.set(self.sound.get() + dur);
                    }
                }
                Err(e) => {
                    if self.sound_errors.get() == 0 {
                        log(&format!("sound sample refused: {e}"));
                    }
                    self.sound_errors.set(self.sound_errors.get() + 1);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ the session's one encoder

/// One hardware encoder for the whole session. Its output goes to a new file every few seconds
/// (at a key frame), so the graphics card's encoder is never closed and opened again: AMD's driver
/// crashed now and then when that happened every four seconds.
struct HwEnc {
    t: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: Option<ICodecAPI>,
    /// The encoder hands out its own samples (hardware encoders do); else one is made per output.
    provides: bool,
    out_size: u32,
    need: u32,
    pending: VecDeque<SendCom<IMFSample>>,
    /// The type the files store: the encoder's output with its parameter sets (SPS/PPS).
    stored: Option<IMFMediaType>,
    name: String,
    keys_logged: u32,
    /// The output format asked for (size, frame rate, bitrate), kept through format changes.
    want: IMFMediaType,
}

/// What a key frame starts with (for the log): IDR (a clean start), CRA (H.265's "open" key frame:
/// the frames right after it may lean on the ones before), or the NAL types seen.
fn key_kind(s: &IMFSample) -> String {
    unsafe {
        let Ok(buf) = s.ConvertToContiguousBuffer() else { return "?".into() };
        let mut p = std::ptr::null_mut();
        let mut len = 0u32;
        if buf.Lock(&mut p, None, Some(&mut len as *mut u32)).is_err() {
            return "?".into();
        }
        let data = std::slice::from_raw_parts(p, len as usize);
        let mut kinds = Vec::new();
        let mut i = 0;
        while i + 4 <= data.len() && kinds.len() < 8 {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                kinds.push(data[i + 3]);
                i += 3;
            } else {
                i += 1;
            }
        }
        let _ = buf.Unlock();
        let hevc: Vec<u8> = kinds.iter().map(|h| (h >> 1) & 0x3f).collect();
        let avc: Vec<u8> = kinds.iter().map(|h| h & 0x1f).collect();
        if hevc.iter().any(|k| *k == 19 || *k == 20) {
            "IDR (clean start, H.265)".into()
        } else if hevc.contains(&21) {
            "CRA (open, H.265)".into()
        } else if avc.contains(&5) {
            "IDR (clean start, H.264)".into()
        } else if kinds.is_empty() {
            "AV1 key frame".into()
        } else {
            format!("NAL types {kinds:02x?}")
        }
    }
}

/// ICodecAPI::SetValue with a VT_UI4 (the crate only offers it with the OLE feature).
/// Reads a setting of the encoder (ICodecAPI::GetValue), as a number.
unsafe fn codec_get(c: &ICodecAPI, api: &windows::core::GUID) -> Option<u64> {
    #[repr(C)]
    struct Var {
        vt: u16,
        reserved: [u16; 3],
        val: u64,
        pad: u64,
    }
    let mut var = Var { vt: 0, reserved: [0; 3], val: 0, pad: 0 };
    unsafe {
        let vtbl = *(c.as_raw() as *const *const usize);
        let f: unsafe extern "system" fn(*mut core::ffi::c_void, *const windows::core::GUID, *mut Var) -> windows::core::HRESULT = std::mem::transmute(*vtbl.add(8));
        if !f(c.as_raw(), api, &mut var).is_ok() {
            return None;
        }
    }
    Some(match var.vt { 11 => (var.val as u16 != 0) as u64, 2 | 18 => var.val & 0xFFFF, 3 | 19 | 22 | 23 => var.val & 0xFFFF_FFFF, _ => var.val })
}

unsafe fn codec_set(c: &ICodecAPI, api: &windows::core::GUID, v: u32) -> bool {
    #[repr(C)]
    struct Var {
        vt: u16,
        reserved: [u16; 3],
        val: u64,
        pad: u64,
    }
    let var = Var { vt: 19, reserved: [0; 3], val: v as u64, pad: 0 };
    unsafe {
        let vtbl = *(c.as_raw() as *const *const usize);
        let f: unsafe extern "system" fn(*mut core::ffi::c_void, *const windows::core::GUID, *const Var) -> windows::core::HRESULT = std::mem::transmute(*vtbl.add(9));
        f(c.as_raw(), api, &var).is_ok()
    }
}

/// The encoder's output and input types, as the files had them.
fn enc_types(cfg: &EncCfg) -> windows::core::Result<(IMFMediaType, IMFMediaType)> {
    unsafe {
        let subtype = [MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_AV1][cfg.codec.min(2) as usize];
        let out = video_type(&subtype, cfg.w, cfg.h, cfg.fps)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate)?;
        match cfg.codec {
            0 => out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?,
            1 => out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH265VProfile_Main_420_8.0 as u32)?,
            _ => {}
        }
        let inp = video_type(&MFVideoFormat_NV12, cfg.w, cfg.h, cfg.fps)?;
        for t in [&out, &inp] {
            let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        }
        Ok((out, inp))
    }
}

/// The parameter sets (H.264 SPS/PPS, H.265 VPS/SPS/PPS) at the start of a key frame, Annex B.
fn parameter_sets(data: &[u8], hevc: bool) -> Vec<u8> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &st) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |n| n - 3);
        while end > st && data[end - 1] == 0 {
            end -= 1;
        }
        let Some(&h) = data.get(st) else { continue };
        let kind = if hevc { (h >> 1) & 0x3f } else { h & 0x1f };
        let wanted = if hevc { (32..=34).contains(&kind) } else { kind == 7 || kind == 8 };
        if wanted {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&data[st..end]);
        }
    }
    out
}

impl HwEnc {
    fn new(cfg: &EncCfg) -> Result<HwEnc, String> {
        unsafe {
            let subtype = [MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_AV1][cfg.codec.min(2) as usize];
            let inp = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
            let outp = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
            // The graphics card the frames are on.
            let (luid, card) = {
                let m = &cfg.devmgr.0;
                let h = m.OpenDeviceHandle().map_err(|e| e.to_string())?;
                let mut dev: *mut core::ffi::c_void = std::ptr::null_mut();
                let r = m.GetVideoService(h, &ID3D11Device::IID, &mut dev);
                let _ = m.CloseDeviceHandle(h);
                r.map_err(|e| e.to_string())?;
                let dev = ID3D11Device::from_raw(dev);
                let a = dev.cast::<IDXGIDevice>().map_err(|e| e.to_string())?.GetAdapter().map_err(|e| e.to_string())?;
                let d = a.GetDesc().map_err(|e| e.to_string())?;
                (((d.AdapterLuid.HighPart as u32 as u64) << 32) | d.AdapterLuid.LowPart as u64, String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_string())
            };
            // That card's encoders. MFTEnumEx doesn't tie an encoder to a card: on a laptop with two
            // cards the one it gives can be made for the other card, which then refuses the capture
            // device ("no D3D"). MFTEnum2 with the card's LUID lists that card's encoders and makes
            // them for it. MFTEnumEx stays as the fallback.
            let take = |list: *mut Option<IMFActivate>, count: u32| -> Vec<IMFActivate> {
                let acts = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
                if !list.is_null() {
                    CoTaskMemFree(Some(list as *const _));
                }
                acts
            };
            let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            let mut on_card = None;
            if MFCreateAttributes(&mut on_card, 1).is_ok() {
                if let Some(a) = &on_card {
                    let _ = a.SetUINT64(&MFT_ENUM_ADAPTER_LUID, luid);
                }
            }
            let mut by_card = Some(match &on_card {
                Some(a) if MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&inp), Some(&outp), a, &mut list, &mut count).is_ok() => take(list, count),
                _ => Vec::new(),
            });
            // Even with the LUID, MFTEnum2 can list another card's encoder (on the RTX 5070 Laptop +
            // Radeon 610M it gave AMD's first for the NVIDIA card). So each encoder is tried in turn,
            // the ones that say they're on this card first, and the first that takes the capture
            // device is used. The MFTEnumEx list is only read if none of MFTEnum2's takes it.
            let friendly = |a: &IMFActivate| {
                let mut buf = [0u16; 128];
                a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None).ok().map(|_| String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string()).unwrap_or_default()
            };
            let try_one = |a: &IMFActivate| -> Result<IMFTransform, String> {
                let t: IMFTransform = a.ActivateObject().map_err(|e| e.to_string())?;
                let ready = (|| {
                    let attrs = t.GetAttributes().map_err(|e| e.to_string())?;
                    if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
                        return Err("not a hardware (async) encoder".to_string());
                    }
                    attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| e.to_string())?;
                    t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, cfg.devmgr.0.as_raw() as usize).map_err(|e| format!("no D3D: {e}"))
                })();
                if ready.is_err() {
                    let _ = a.ShutdownObject();
                }
                ready.map(|_| t)
            };
            let mut refused: Vec<String> = Vec::new();
            let mut picked = None;
            for round in 0..2 {
                let mut acts = if round == 0 {
                    by_card.take().unwrap_or_default()
                } else {
                    (list, count) = (std::ptr::null_mut(), 0);
                    MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&inp), Some(&outp), &mut list, &mut count).map_err(|e| e.to_string())?;
                    take(list, count)
                };
                // The ones on this card first, the rest in the order Windows gave.
                acts.sort_by_key(|a| a.GetUINT64(&MFT_ENUM_ADAPTER_LUID).ok() != Some(luid));
                for a in &acts {
                    let n = friendly(a);
                    match try_one(a) {
                        Ok(t) => {
                            picked = Some((t, n, round == 1));
                            break;
                        }
                        Err(e) => {
                            // Windows can list the same encoder twice.
                            let why = format!("{n}: {e}");
                            if !refused.contains(&why) {
                                refused.push(why);
                            }
                        }
                    }
                }
                if picked.is_some() {
                    break;
                }
            }
            let Some((t, name, without_luid)) = picked else {
                return Err(if refused.is_empty() { format!("no hardware encoder for {card}") } else { format!("no encoder took {card} ({})", refused.join("; ")) });
            };
            let name = format!(
                "{name} on {card}{}{}",
                if without_luid { " (found without the card's LUID)" } else { "" },
                if refused.is_empty() { String::new() } else { format!(" (refused first: {})", refused.join("; ")) }
            );
            // A key frame every second and no B-frames: files start on a key frame and join cleanly.
            let codec = t.cast::<ICodecAPI>().ok();
            if let Some(c) = &codec {
                codec_set(c, &CODECAPI_AVEncMPVGOPSize, cfg.fps);
                codec_set(c, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
                codec_set(c, &CODECAPI_AVEncCommonMeanBitRate, cfg.bitrate);
                // Closed groups: a key frame never leans on the frames before it, so each file
                // (which starts on one) plays and joins on its own.
                codec_set(c, &CODECAPI_AVEncMPVGOPOpen, 0);
                // Development: "speed=N" in replayon.flag (0 fastest, 100 best; the NVIDIA default is 33), to compare
                // how hard the video encoder works; the encoder's own values are logged either way.
                let words = std::env::current_exe().ok().and_then(|e| std::fs::read_to_string(e.with_file_name("replayon.flag")).ok()).unwrap_or_default();
                for w in words.split_whitespace() {
                    if let Some(n) = w.strip_prefix("speed=").and_then(|n| n.parse::<u32>().ok()) {
                        log(&format!("encoder test: quality vs speed {n}: {}", codec_set(c, &CODECAPI_AVEncCommonQualityVsSpeed, n)));
                    }
                }
                let get = |api| codec_get(c, api).map(|v| v.to_string()).unwrap_or_else(|| "-".into());
                log(&format!("encoder settings: quality vs speed {}, rate control {}, low latency {}, GOP {}, B-frames {}", get(&CODECAPI_AVEncCommonQualityVsSpeed), get(&CODECAPI_AVEncCommonRateControlMode), get(&CODECAPI_AVLowLatencyMode), get(&CODECAPI_AVEncMPVGOPSize), get(&CODECAPI_AVEncMPVDefaultBPictureCount)));
            }
            let (out, inp) = enc_types(cfg).map_err(|e| e.to_string())?;
            t.SetOutputType(0, &out, 0).map_err(|e| format!("output type: {e}"))?;
            let want = out.clone();
            t.SetInputType(0, &inp, 0).map_err(|e| format!("input type: {e}"))?;
            let info = t.GetOutputStreamInfo(0).map_err(|e| e.to_string())?;
            let events = t.cast::<IMFMediaEventGenerator>().map_err(|e| e.to_string())?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| e.to_string())?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| e.to_string())?;
            Ok(HwEnc {
                t,
                events,
                codec,
                provides: info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
                out_size: info.cbSize.max(1 << 20),
                need: 0,
                pending: VecDeque::new(),
                stored: None,
                name,
                keys_logged: 0,
                want,
            })
        }
    }

    /// The next frame starts a key frame (a clip was just saved: the next file starts now).
    fn force_key(&self) {
        if let Some(c) = &self.codec {
            unsafe {
                codec_set(c, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }
    }

    /// Feeds waiting frames and collects what's encoded, without waiting.
    fn pump(&mut self, out: &mut Vec<IMFSample>) -> Result<(), String> {
        unsafe {
            loop {
                let mut busy = false;
                match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(e) => {
                        busy = true;
                        let kind = e.GetType().unwrap_or(0) as i32;
                        if kind == METransformNeedInput.0 {
                            self.need += 1;
                        } else if kind == METransformHaveOutput.0 {
                            self.output(out)?;
                        }
                    }
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {}
                    Err(e) => return Err(format!("The video encoder stopped: {e}")),
                }
                while self.need > 0 {
                    let Some(s) = self.pending.pop_front() else { break };
                    self.t.ProcessInput(0, &s.0, 0).map_err(|e| format!("The video encoder stopped: {e}"))?;
                    self.need -= 1;
                    busy = true;
                }
                if !busy {
                    return Ok(());
                }
            }
        }
    }

    fn output(&mut self, out: &mut Vec<IMFSample>) -> Result<(), String> {
        unsafe {
            let mine = if self.provides {
                None
            } else {
                let s = MFCreateSample().map_err(|e| e.to_string())?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
                Some(s)
            };
            let mut b = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: std::mem::ManuallyDrop::new(mine), dwStatus: 0, pEvents: std::mem::ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.t.ProcessOutput(0, &mut b, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut b[0].pSample);
            drop(std::mem::ManuallyDrop::take(&mut b[0].pEvents));
            match r {
                Ok(()) => {
                    if let Some(s) = sample {
                        // AV1 key frames carry the sequence header: its largest size made the size
                        // asked (see av1_fix_max).
                        if let Some((w, h)) = self.av1_size().filter(|_| s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0) {
                            if let Ok(buf) = s.ConvertToContiguousBuffer() {
                                let mut p = std::ptr::null_mut();
                                let mut len = 0u32;
                                if buf.Lock(&mut p, None, Some(&mut len as *mut u32)).is_ok() {
                                    let was = av1_fix_max(std::slice::from_raw_parts_mut(p, len as usize), w, h);
                                    let _ = buf.Unlock();
                                    if let (Some(was), true) = (was, self.keys_logged == 0) {
                                        log(&format!("encoder: AV1 key frames' largest size {}x{} made {w}x{h} (the frames' size)", was.0, was.1));
                                    }
                                }
                            }
                        }
                        if self.stored.is_none() {
                            self.stored = self.stored_type(&s);
                        }
                        if self.keys_logged < 4 && s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0 {
                            self.keys_logged += 1;
                            log(&format!("encoder: key frame {}: {}", self.keys_logged, key_kind(&s)));
                        }
                        out.push(s);
                    }
                    Ok(())
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder's new format, with our size, frame rate and bitrate kept (taken as
                    // offered, NVIDIA's AV1 encoder went to its own 1920x1088 whatever was asked).
                    let t = self.t.GetOutputAvailableType(0, 0).map_err(|e| e.to_string())?;
                    let offered = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    for key in [MF_MT_FRAME_SIZE, MF_MT_FRAME_RATE, MF_MT_PIXEL_ASPECT_RATIO] {
                        if let Ok(v) = self.want.GetUINT64(&key) {
                            let _ = t.SetUINT64(&key, v);
                        }
                    }
                    if let Ok(v) = self.want.GetUINT32(&MF_MT_AVG_BITRATE) {
                        let _ = t.SetUINT32(&MF_MT_AVG_BITRATE, v);
                    }
                    let kept = self.t.SetOutputType(0, &t, 0).is_ok();
                    if !kept {
                        // Refused with our size: as offered.
                        let t = self.t.GetOutputAvailableType(0, 0).map_err(|e| e.to_string())?;
                        self.t.SetOutputType(0, &t, 0).map_err(|e| e.to_string())?;
                    }
                    log(&format!("encoder: format change (offered {}x{}): {}", offered >> 32, offered as u32, if kept { "our size kept" } else { "took the offered one" }));
                    self.stored = None;
                    Ok(())
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(()),
                Err(e) => Err(format!("The video encoder stopped: {e}")),
            }
        }
    }

    /// The files' video type: the encoder's output type, with its parameter sets from the first
    /// key frame if the encoder didn't put them there.
    fn stored_type(&self, first: &IMFSample) -> Option<IMFMediaType> {
        unsafe {
            if first.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 0 {
                return None;
            }
            let cur = self.t.GetOutputCurrentType(0).ok()?;
            let t = MFCreateMediaType().ok()?;
            cur.CopyAllItems(&t).ok()?;
            // AV1: the stream's largest size made the size asked (see av1_fix_max), in the
            // header the file is made from too.
            if let Some((w, h)) = self.av1_size() {
                let n = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).unwrap_or(0) as usize;
                if n > 0 {
                    let mut blob = vec![0u8; n];
                    if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None).is_ok() {
                        // An AV1CodecConfigurationRecord (4 bytes, then the OBUs) or bare OBUs.
                        let skip = if blob[0] == 0x81 { 4 } else { 0 };
                        if let Some(was) = av1_fix_max(&mut blob[skip..], w, h) {
                            let _ = t.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &blob);
                            log(&format!("encoder: AV1 stream's largest size {}x{} made {w}x{h} (the frames' size)", was.0, was.1));
                        }
                    }
                }
            }
            if t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).unwrap_or(0) == 0 {
                let buf = first.ConvertToContiguousBuffer().ok()?;
                let mut p = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut p, None, Some(&mut len as *mut u32)).ok()?;
                let sets = parameter_sets(std::slice::from_raw_parts(p, len as usize), self.stored_is_hevc(&t));
                let _ = buf.Unlock();
                if sets.is_empty() {
                    log("encoder: no parameter sets found in the first key frame");
                } else {
                    let _ = t.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &sets);
                }
            }
            Some(t)
        }
    }

    fn stored_is_hevc(&self, t: &IMFMediaType) -> bool {
        unsafe { t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_HEVC) }
    }

    /// The size asked, when recording AV1.
    fn av1_size(&self) -> Option<(u32, u32)> {
        unsafe {
            if self.want.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_AV1) {
                return None;
            }
            let fs = self.want.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            Some(((fs >> 32) as u32, fs as u32))
        }
    }
}

/// NVIDIA's AV1 encoder writes 1920x1088 as the stream's largest frame size (the sequence header's
/// max_frame_width/height) whatever size is asked, and gives each frame its real size in the frame
/// header. Windows' MP4 reader (and writer) take the clip's size from the sequence header, so the
/// clip said 1920x1088 (even at 720p). In every sequence header OBU in `data` (OBUs with sizes, as
/// in a sample or an av1C record), the largest size is set to `w`x`h` when it's bigger and fits the
/// same number of bits, so nothing else moves. Returns the size it was, if one was changed.
fn av1_fix_max(data: &mut [u8], w: u32, h: u32) -> Option<(u32, u32)> {
    struct Bits<'a> {
        d: &'a [u8],
        pos: usize,
    }
    impl Bits<'_> {
        fn read(&mut self, n: u32) -> Option<u32> {
            let mut v = 0u32;
            for _ in 0..n {
                let byte = *self.d.get(self.pos / 8)?;
                v = (v << 1) | ((byte >> (7 - self.pos % 8)) & 1) as u32;
                self.pos += 1;
            }
            Some(v)
        }
    }
    // The bit where max_frame_width_minus_1 starts, and the widths of the two fields (AV1 spec 5.5.1).
    fn find(seq: &[u8]) -> Option<(usize, u32, u32)> {
        let mut b = Bits { d: seq, pos: 0 };
        b.read(3)?; // seq_profile
        b.read(1)?; // still_picture
        if b.read(1)? == 1 {
            b.read(5)?; // reduced_still_picture_header: seq_level_idx[0]
        } else {
            let timing = b.read(1)?;
            let mut model = 0;
            let mut delay_len = 0;
            if timing == 1 {
                b.read(32)?;
                b.read(32)?;
                if b.read(1)? == 1 {
                    // num_ticks_per_picture_minus_1, uvlc
                    let mut zeros = 0;
                    while b.read(1)? == 0 {
                        zeros += 1;
                        if zeros > 32 {
                            return None;
                        }
                    }
                    b.read(zeros)?;
                }
                model = b.read(1)?;
                if model == 1 {
                    delay_len = b.read(5)? + 1;
                    b.read(32)?;
                    b.read(5)?;
                    b.read(5)?;
                }
            }
            let initial_delay = b.read(1)?;
            for _ in 0..=b.read(5)? {
                b.read(12)?; // operating_point_idc
                if b.read(5)? > 7 {
                    b.read(1)?; // seq_tier
                }
                if model == 1 && b.read(1)? == 1 {
                    b.read(delay_len)?;
                    b.read(delay_len)?;
                    b.read(1)?;
                }
                if initial_delay == 1 && b.read(1)? == 1 {
                    b.read(4)?;
                }
            }
        }
        let wb = b.read(4)? + 1;
        let hb = b.read(4)? + 1;
        Some((b.pos, wb, hb))
    }
    fn put(d: &mut [u8], pos: usize, n: u32, v: u32) {
        for i in 0..n as usize {
            let bit = (v >> (n as usize - 1 - i)) & 1;
            let (byte, sh) = ((pos + i) / 8, 7 - (pos + i) % 8);
            d[byte] = (d[byte] & !(1 << sh)) | ((bit as u8) << sh);
        }
    }
    let mut was = None;
    let mut i = 0;
    while i < data.len() {
        let head = data[i];
        let (kind, ext, sized) = ((head >> 3) & 15, (head >> 2) & 1, (head >> 1) & 1);
        let mut j = i + 1 + ext as usize;
        let len = if sized == 1 {
            let (mut len, mut shift) = (0usize, 0);
            loop {
                let x = *data.get(j)?;
                j += 1;
                len |= ((x & 127) as usize) << shift;
                shift += 7;
                if x & 128 == 0 || shift > 56 {
                    break;
                }
            }
            len
        } else {
            data.len() - j
        };
        let end = j.checked_add(len).filter(|&e| e <= data.len())?;
        if kind == 1 {
            let seq = &mut data[j..end];
            if let Some((pos, wb, hb)) = find(seq) {
                let mut b = Bits { d: seq, pos };
                if let (Some(mw), Some(mh)) = (b.read(wb).map(|v| v + 1), b.read(hb).map(|v| v + 1)) {
                    let fits = |v: u32, bits: u32| v >= 1 && (v - 1) < (1u32 << bits);
                    if (mw, mh) != (w, h) && w <= mw && h <= mh && fits(w, wb) && fits(h, hb) {
                        put(seq, pos, wb, w - 1);
                        put(seq, pos + wb as usize, hb, h - 1);
                        was = Some((mw, mh));
                    }
                }
            }
        }
        i = end;
    }
    was
}

impl Drop for HwEnc {
    fn drop(&mut self) {
        unsafe {
            let _ = self.t.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.t.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            // Async encoders keep their event queue (and themselves) alive until shut down.
            if let Ok(sd) = self.t.cast::<IMFShutdown>() {
                let _ = sd.Shutdown();
            }
        }
    }
}

/// Puts a piece of sound in the file it belongs to: the part before the current file's start goes
/// to the previous file. Called only once the picture has passed the sound's time, so a file that
/// starts in the middle of it already exists (see `held` in `encoder_thread`).
fn route_audio(cur: &Option<Writer>, prev: &Option<Writer>, rate: u32, t: i64, tracks: &[Vec<i16>]) {
    let frames = (tracks.first().map_or(0, |p| p.len()) / 2) as i64;
    let t_end = t + frames * HNS / rate as i64;
    let split = cur.as_ref().map_or(i64::MAX, |c| c.start);
    for (k, pcm) in tracks.iter().enumerate() {
        if t >= split {
            if let Some(c) = cur {
                c.write_audio(k, rate, t, pcm);
            }
        } else if t_end <= split {
            if let Some(p) = prev {
                p.write_audio(k, rate, t, pcm);
            }
        } else {
            let cut = (((split - t) * rate as i64 / HNS) as usize * 2).min(pcm.len());
            if let Some(p) = prev {
                p.write_audio(k, rate, t, &pcm[..cut]);
            }
            if let Some(c) = cur {
                c.write_audio(k, rate, t + (cut / 2) as i64 * HNS / rate as i64, &pcm[cut..]);
            }
        }
        // The previous file also gets the first moments after its end (see SOUND_OVERLAP).
        if let Some(p) = prev.as_ref().filter(|_| t_end > split && t < split + SOUND_OVERLAP) {
            let from = if t >= split { 0 } else { (((split - t) * rate as i64 / HNS) as usize * 2).min(pcm.len()) };
            let upto = ((((split + SOUND_OVERLAP - t) * rate as i64 / HNS) as usize) * 2).min(pcm.len());
            if upto > from {
                p.write_audio(k, rate, t + (from / 2) as i64 * HNS / rate as i64, &pcm[from..upto]);
                if k == 0 {
                    p.overlap.set(p.overlap.get() + ((upto - from) / 2) as i64 * HNS / rate as i64);
                }
            }
        }
    }
}

/// Each file's sound carries on this far past its end. A file's sound is encoded on its own: its
/// first ~15 ms decode as near silence (the AAC encoder starting up), and its last ~15 ms can decode
/// faded, a dip in the sound at every join (every 4 s). With the overlap, the join hands over from
/// one file to the next halfway through it (50 ms after the join), where both are clean, with a
/// 5 ms crossfade (see Lane).
const SOUND_OVERLAP: i64 = 100 * HNS / 1000;

/// Sound waits at most this long for the picture to catch up (on a still screen at a variable
/// frame rate, frames can be a second apart). About 230 KB a sound track.
const SOUND_HOLD: i64 = 12 * HNS / 10;

fn encoder_thread(cfg: EncCfg, rx: Receiver<Msg>, segs: Arc<Mutex<VecDeque<Seg>>>, inflight: Arc<AtomicUsize>, error: Arc<Mutex<Option<String>>>) {
    com();
    let seg_len = SEGMENT_SECS as i64 * HNS;
    // Sound waiting to be written: (start, end, tracks). Written once the picture has passed it
    // (the encoder hands frames over a little late, so the file that starts at the next key frame
    // may not exist yet: sound after its start went to the previous file, leaving a hole and an
    // overlap at every join).
    let mut held: VecDeque<(i64, i64, Vec<Vec<i16>>)> = VecDeque::new();
    // The end of the sound written so far.
    let mut routed_t = 0i64;
    let mut n = 0u64;
    let mut cur: Option<Writer> = None;
    // The file just closed stays open a moment for sound that arrives late.
    let mut prev: Option<Writer> = None;
    let mut spare: Option<Writer> = None;
    let mut audio_t = 0i64;
    let mut cut_next = false;
    let mut last_video = 0i64;
    // One thread closes the finished files in turn (rather than a new thread every 4 s).
    let (close_tx, close_rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
    let _ = std::thread::Builder::new().name("replay-close".into()).spawn(move || {
        com();
        let _mf = MediaFoundation::start();
        for job in close_rx {
            job();
        }
    });
    let close = |w: Writer, segs: &Arc<Mutex<VecDeque<Seg>>>, wait: bool| {
        let segs = segs.clone();
        let job = move || {
            // Move the whole Writer in (it's Send), not just its fields.
            let w = w;
            com();
            let _mf = MediaFoundation::start();
            let r = unsafe { w.w.Finalize() };
            log(&format!("closed {}: {} frames, {:.2} s of sound ({} refused), {:.2} s long", w.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), w.frames.get(), w.sound.get() as f64 / 1e7, w.sound_errors.get(), (w.end - w.start) as f64 / 1e7));
            if let Err(e) = &r {
                log(&format!("closing {} failed: {e}", w.path.display()));
            }
            let ok = r.is_ok();
            if ok && w.start >= 0 {
                let mut s = segs.lock().unwrap();
                if let Some(m) = &w.mem {
                    m.shrink();
                }
                // The last half of the overlap is left out: the end of a file's sound can decode faded too,
                // so the next file takes over halfway through it, where both are clean.
                let sound = w.sound_first.get().map(|f| (f, w.sound.get() - w.overlap.get() / 2));
                s.push_back(Seg { path: w.path.clone(), mem: w.mem.clone(), start: w.start, end: w.end, sound });
                s.make_contiguous().sort_by_key(|x| x.start);
            } else if w.mem.is_none() {
                let _ = std::fs::remove_file(&w.path);
            }
        };
        if wait {
            job();
        } else {
            let _ = close_tx.send(Box::new(job));
        }
    };
    let fail = |e: String| {
        log(&format!("encoder: {e}"));
        *error.lock().unwrap() = Some(e);
    };
    let mut prev_since = Instant::now();
    // The graphics card's encoder runs for the whole session; the processor's (or if this one
    // won't start) is inside each file's writer as before.
    let mut hw = if cfg.cpu {
        None
    } else {
        match HwEnc::new(&cfg) {
            Ok(h) => {
                log(&format!("video encoder: {} (one for the whole session)", h.name));
                Some(h)
            }
            Err(e) => {
                log(&format!("session encoder didn't start ({e}): one per file instead"));
                None
            }
        }
    };
    // Encoded (or, without the session encoder, raw) frames to put in files: sample, time, key frame.
    let mut ready: Vec<(IMFSample, i64, bool)> = Vec::new();
    let wait = Duration::from_millis(if hw.is_some() { 4 } else { 100 });
    let mut next_key = 0i64;
    let mut last_key = 0i64;
    let mut prev_vt: Option<i64> = None;
    loop {
        // The previous file closes once its sound is in (or after half a second at most): the
        // encoder keeps frames from the shared pool until its file is closed, and capture stops
        // when the pool runs dry, so this mustn't wait for the next frame.
        if prev.as_ref().is_some_and(|p| cfg.rate.is_none() || routed_t >= p.end + SOUND_OVERLAP || prev_since.elapsed() > Duration::from_millis(500)) {
            // Its sound still waiting goes in first (the current file exists, so the split is known).
            if let (Some(rate), Some(p)) = (cfg.rate, prev.as_ref()) {
                while held.front().is_some_and(|h| h.0 < p.end + SOUND_OVERLAP) {
                    if let Some((t, e, tracks)) = held.pop_front() {
                        route_audio(&cur, &prev, rate, t, &tracks);
                        routed_t = e;
                    }
                }
            }
            if let Some(p) = prev.take() {
                close(p, &segs, false);
            }
        }
        let msg = match rx.recv_timeout(wait) {
            Ok(m) => Some(m),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(_) => break,
        };
        if let Some(msg) = msg {
        match msg {
            Msg::Video(s, t) => {
                inflight.fetch_sub(1, Ordering::Relaxed);
                match hw.as_mut() {
                    Some(h) => {
                        unsafe {
                            let _ = s.0.SetSampleTime(t);
                        }
                        // A fresh key frame where the next file should start.
                        if t >= next_key {
                            h.force_key();
                            next_key = t + seg_len;
                            last_key = t;
                        } else if cfg.vfr && t - last_key >= HNS {
                            h.force_key();
                            last_key = t;
                        }
                        h.pending.push_back(s);
                        // The encoder fell behind: the oldest frames go.
                        while h.pending.len() > 30 {
                            h.pending.pop_front();
                        }
                    }
                    None => ready.push((s.0, t, true)),
                }
            }
            Msg::Audio(t, tracks) => {
                let Some(rate) = cfg.rate else { continue };
                let frames = (tracks.first().map_or(0, |p| p.len()) / 2) as i64;
                audio_t = t + frames * HNS / rate as i64;
                held.push_back((t, audio_t, tracks));
            }
            Msg::Cut(reply) => {
                // Everything heard so far goes in before the files close.
                if let Some(rate) = cfg.rate {
                    for (t, e, tracks) in held.drain(..) {
                        route_audio(&cur, &prev, rate, t, &tracks);
                        routed_t = e;
                    }
                }
                if let Some(p) = prev.take() {
                    close(p, &segs, true);
                }
                if let Some(mut c) = cur.take() {
                    c.end = c.start.max(audio_t).max(c.start + 1);
                    close(c, &segs, true);
                }
                cut_next = true;
                if let Some(h) = &hw {
                    h.force_key();
                }
                let _ = reply.send(());
            }
            Msg::Stop => break,
        }
        }
        if let Some(h) = hw.as_mut() {
            let mut outs = Vec::new();
            if let Err(e) = h.pump(&mut outs) {
                fail(e);
                break;
            }
            for o in outs {
                let t = unsafe { o.GetSampleTime().unwrap_or(0) };
                let key = unsafe { o.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0 };
                ready.push((o, t, key));
            }
        }
        let mut stopped = false;
        for (smp, t, key) in ready.drain(..) {
            last_video = t;
            // Half a frame early counts: the key frame at 4 s is timed a hair before it.
            let due = match &cur {
                None => true,
                Some(c) => cut_next || t + HNS / (2 * cfg.fps.max(1) as i64) >= c.start + seg_len,
            };
            // A new file starts on a key frame (the session encoder makes one every second).
            if due && key {
                let pass = match &hw {
                    Some(h) => match &h.stored {
                        Some(t) => Some(t.clone()),
                        None => continue,
                    },
                    None => None,
                };
                cut_next = false;
                if let Some(mut c) = cur.take() {
                    c.end = t;
                    prev_since = Instant::now();
                    if let Some(p) = prev.replace(c) {
                        close(p, &segs, false);
                    }
                }
                let next = match spare.take() {
                    Some(w) => Ok(w),
                    None => {
                        n += 1;
                        Writer::new(&cfg, n, pass.as_ref())
                    }
                };
                match next {
                    Ok(mut w) => {
                        w.start = t;
                        cur = Some(w);
                    }
                    Err(e) => {
                        fail(e);
                        stopped = true;
                        break;
                    }
                }
            }
            if let Some(c) = &cur {
                unsafe {
                    // From the session encoder: a clean copy (see clean_sample).
                    let len = prev_vt.map_or(HNS / cfg.fps.max(1) as i64, |p| (t - p).clamp(HNS / 1000, HNS));
                    prev_vt = Some(t);
                    let smp = if hw.is_some() { clean_sample(&smp, t - c.start, len).unwrap_or(smp) } else { smp };
                    let _ = smp.SetSampleTime(t - c.start);
                    c.frames.set(c.frames.get() + 1);
                    if let Err(e) = c.w.WriteSample(c.video, &smp) {
                        fail(format!("The video encoder stopped: {e}"));
                        stopped = true;
                        break;
                    }
                }
            }
        }
        // Sound the picture has passed (or that has waited long enough) goes in.
        if let Some(rate) = cfg.rate {
            while held.front().is_some_and(|h| h.1 <= last_video || audio_t - h.1 > SOUND_HOLD) {
                if let Some((t, e, tracks)) = held.pop_front() {
                    route_audio(&cur, &prev, rate, t, &tracks);
                    routed_t = e;
                }
            }
        }
        if stopped {
            break;
        }
    }
    if let Some(rate) = cfg.rate {
        for (t, e, tracks) in held.drain(..) {
            route_audio(&cur, &prev, rate, t, &tracks);
            routed_t = e;
        }
    }
    let _ = routed_t;
    if let Some(c) = cur.as_mut() {
        c.end = c.start.max(audio_t).max(last_video);
    }
    for w in [prev.take(), cur.take()].into_iter().flatten() {
        close(w, &segs, true);
    }
    if let Some(w) = spare.take() {
        let _ = unsafe { w.w.Finalize() };
        if w.mem.is_none() {
            let _ = std::fs::remove_file(&w.path);
        }
    }    drop(hw);
}

// ------------------------------------------------------------------ joining files into a clip

/// A crossfade where two pieces' sound meet: 5 ms at 48 kHz.
const XFADE: usize = 240;

/// One sound track of a clip being joined. Sound is placed by its time, not just put end to end:
/// overlaps are dropped, holes filled with silence, and where pieces meet the two are crossfaded,
/// so a clip's sound has no jumps and stays with the picture however many pieces it's made of.
/// The last few ms are held back for that crossfade.
struct Lane {
    idx: u32,
    rate: i64,
    /// Frames written so far, from the clip's start.
    written: i64,
    started: bool,
    /// The last frames, not written yet.
    hold: Vec<i16>,
    /// Frames still to fade in (after a hole).
    fade_in: usize,
    n: u32,
    bad: u32,
}

impl Lane {
    fn new(idx: u32, rate: u32) -> Lane {
        Lane { idx, rate: rate as i64, written: 0, started: false, hold: Vec::new(), fade_in: 0, n: 0, bad: 0 }
    }

    /// Where the next sound should start, in frames from the clip's start.
    fn next(&self) -> i64 {
        self.written + (self.hold.len() / 2) as i64
    }

    /// Where the sound ends, from the clip's start (100 ns units).
    fn end(&self) -> i64 {
        self.next() * HNS / self.rate
    }

    unsafe fn write(&mut self, w: &IMFSinkWriter, pcm: &[i16]) {
        if pcm.is_empty() {
            return;
        }
        let frames = (pcm.len() / 2) as i64;
        let made = (|| -> windows::core::Result<IMFSample> {
            let bytes = (pcm.len() * 2) as u32;
            let b = MFCreateMemoryBuffer(bytes)?;
            let mut p = std::ptr::null_mut();
            b.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, bytes as usize);
            let _ = b.Unlock();
            b.SetCurrentLength(bytes)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&b)?;
            s.SetSampleTime(self.written * HNS / self.rate)?;
            s.SetSampleDuration(frames * HNS / self.rate)?;
            Ok(s)
        })();
        match made.and_then(|s| w.WriteSample(self.idx, &s)) {
            Ok(()) => self.n += 1,
            Err(_) => self.bad += 1,
        }
        self.written += frames;
    }

    /// Adds sound that starts `at` frames from the clip's start.
    unsafe fn push(&mut self, w: &IMFSinkWriter, at: i64, pcm: &[i16]) {
        if !self.started {
            self.started = true;
            self.written = at.max(0);
        }
        let mut pcm = pcm;
        let d = at - self.next();
        if d < -2 {
            // Overlap: what's already there stays; crossfade into the new sound where it carries on.
            let drop = (-d) as usize;
            if drop * 2 >= pcm.len() {
                return;
            }
            let held = self.hold.len() / 2;
            if held > 0 && drop >= held {
                let from = (drop - held) * 2;
                for i in 0..held {
                    let k = (i + 1) as f32 / (held + 1) as f32;
                    for c in 0..2 {
                        let j = i * 2 + c;
                        self.hold[j] = (self.hold[j] as f32 * (1.0 - k) + pcm[from + j] as f32 * k) as i16;
                    }
                }
            }
            pcm = &pcm[drop * 2..];
        } else if d > 2 {
            // A hole: the sound before fades out, silence, and the sound after fades in.
            let held = self.hold.len() / 2;
            for i in 0..held {
                let k = 1.0 - (i + 1) as f32 / (held + 1) as f32;
                self.hold[i * 2] = (self.hold[i * 2] as f32 * k) as i16;
                self.hold[i * 2 + 1] = (self.hold[i * 2 + 1] as f32 * k) as i16;
            }
            let h = std::mem::take(&mut self.hold);
            self.write(w, &h);
            let mut gap = d.min(10 * self.rate) as usize;
            let quiet = vec![0i16; 9600];
            while gap > 0 {
                let k = gap.min(4800);
                self.write(w, &quiet[..k * 2]);
                gap -= k;
            }
            self.written = at;
            self.fade_in = XFADE;
        }
        let mut all = std::mem::take(&mut self.hold);
        let from = all.len();
        all.extend_from_slice(pcm);
        if self.fade_in > 0 {
            let frames = (all.len() - from) / 2;
            let n = self.fade_in.min(frames);
            for i in 0..n {
                let k = (XFADE - self.fade_in + i + 1) as f32 / (XFADE + 1) as f32;
                all[from + i * 2] = (all[from + i * 2] as f32 * k) as i16;
                all[from + i * 2 + 1] = (all[from + i * 2 + 1] as f32 * k) as i16;
            }
            self.fade_in -= n;
        }
        let keep = (XFADE * 2).min(all.len());
        let split = all.len() - keep;
        self.write(w, &all[..split]);
        self.hold = all[split..].to_vec();
    }

    /// Writes what's held back.
    unsafe fn finish(&mut self, w: &IMFSinkWriter) {
        let h = std::mem::take(&mut self.hold);
        self.write(w, &h);
    }
}

/// A fresh sample with the same picture and only its show time, length and key-frame mark.
/// Encoders and readers add their own stamps (NVIDIA's decode time runs on its own clock); the MP4
/// writer goes by them, so files and clips made from the samples as they came had their later
/// pictures refused (clips whose picture stopped after 4 s while the sound carried on). With no
/// B-frames, decode order is show order and nothing else is needed. `len` is the real time to the
/// neighbouring frame: the MP4 writer places frames by adding up lengths (as SnapForge notes), so a
/// variable frame rate with every frame "1/fps long" drifted a second behind in 4 s and the next
/// file's pictures were refused.
unsafe fn clean_sample(s: &IMFSample, time: i64, len: i64) -> Option<IMFSample> {
    unsafe {
        let fresh = MFCreateSample().ok()?;
        let n = s.GetBufferCount().ok()?;
        for i in 0..n {
            fresh.AddBuffer(&s.GetBufferByIndex(i).ok()?).ok()?;
        }
        fresh.SetSampleTime(time).ok()?;
        let _ = fresh.SetSampleDuration(len.max(1));
        if s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0 {
            let _ = fresh.SetUINT32(&MFSampleExtension_CleanPoint, 1);
        }
        Some(fresh)
    }
}

/// Joins cache files into one MP4 without re-encoding; times follow the session's clock. Each file
/// is read twice, once for its picture and once for its sound, so neither waits on the other.
/// Joins cache files (or trims one clip) into `out`. With `mix` (a volume for each separate
/// track), the first sound track is made again from the separate ones at those volumes; the
/// separate tracks are kept as they were.
/// `flipped`: a clip saved before the track order was fixed (its sound tracks stored last to
/// first): put back in order (the mix first).
fn join(list: &[Seg], out: &Path, cut: i64, end: i64, mix: Option<&[f32]>, flipped: bool) -> Result<(), String> {
    const FIRST_VIDEO: u32 = 0xFFFF_FFFC; // MF_SOURCE_READER_FIRST_VIDEO_STREAM
    const ALL: u32 = 0xFFFF_FFFE; // MF_SOURCE_READER_ALL_STREAMS
    unsafe {
        let base = list[0].start;
        let open = |seg: &Seg, which: u32| -> Option<IMFSourceReader> {
            let r = seg.reader().ok()?;
            let _ = r.SetStreamSelection(ALL, false);
            r.SetStreamSelection(which, true).ok()?;
            Some(r)
        };
        // The output's streams come from the first file.
        let first_v = open(&list[0], FIRST_VIDEO).ok_or("The first recording can't be read.")?;
        let vtype = first_v.GetNativeMediaType(FIRST_VIDEO, 0).map_err(|e| e.to_string())?;
        // Every sound track (the mix, then one per source when they're kept apart), by stream index.
        // In the order they're stored in the file (Windows' reader numbers them otherwise).
        let mut atracks: Vec<u32> = audio_streams_of(&first_v);
        if flipped {
            atracks.reverse();
        }
        let atype = atracks.first().and_then(|&i| first_v.GetNativeMediaType(i, 0).ok());
        drop(first_v);
        let mut a: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut a, 2).map_err(|e| e.to_string())?;
        let a = a.ok_or("no attributes")?;
        a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4).map_err(|e| e.to_string())?;
        let _ = a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
        let w = MFCreateSinkWriterFromURL(&HSTRING::from(out.as_os_str()), None, &a).map_err(|e| e.to_string())?;
        let vout = w.AddStream(&vtype).map_err(|e| e.to_string())?;
        // Sound is decoded and encoded again (cheap): passed through, the MP4 writer kept only the
        // first file's sound.
        let rate = atype.as_ref().and_then(|t| t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok()).unwrap_or(48_000);
        let pcm_type = || -> windows::core::Result<IMFMediaType> {
            let i = MFCreateMediaType()?;
            i.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            i.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            i.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            i.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            i.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            i.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            i.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 4 * rate)?;
            Ok(i)
        };
        let aac = || -> windows::core::Result<IMFMediaType> {
            let o = MFCreateMediaType()?;
            o.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            o.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            o.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            o.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            o.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            o.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?;
            o.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            Ok(o)
        };
        // (stream in the files, stream in the clip)
        let mut aout: Vec<(u32, u32)> = Vec::new();
        for &i in &atracks {
            let idx = w.AddStream(&aac().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            match pcm_type().and_then(|p| w.SetInputMediaType(idx, &p, None)) {
                Ok(()) => aout.push((i, idx)),
                Err(e) => log(&format!("join: sound encoder refused: {e}")),
            }
        }
        w.BeginWriting().map_err(|e| e.to_string())?;
        // The clip starts at the last key frame at or before the cut (the picture can only start on
        // one; cache files start with one and there's one a second), so it's at most about a second
        // longer than asked.
        let start = if cut > 0 {
            let mut k = 0i64;
            if let Some(r) = open(&list[0], FIRST_VIDEO) {
                loop {
                    let (mut flags, mut ts) = (0u32, 0i64);
                    let mut sample: Option<IMFSample> = None;
                    if r.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).is_err() {
                        break;
                    }
                    if ts > cut || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        break;
                    }
                    if sample.is_some_and(|s| s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0) {
                        k = ts;
                    }
                }
            }
            k
        } else {
            0
        };
        // The clip's picture starts on a key frame (frames before the first one can't be shown).
        let started = std::cell::Cell::new(false);
        // A frame lasts until the next one, so each is written when the next is read (the last one
        // after every file, see below). Before, a frame lasted as long as the gap before it: at a
        // variable frame rate on a still screen the last frame could run ~1 s past the sound.
        let pending = std::cell::RefCell::new(None::<(IMFSample, i64)>);
        let copy = |r: &IMFSourceReader, which: u32, out_idx: u32, offset: i64, skip_before: i64, stop_after: i64| -> (u32, u32) {
            let (mut n, mut bad) = (0u32, 0u32);
            loop {
                let (mut flags, mut ts) = (0u32, 0i64);
                let mut sample: Option<IMFSample> = None;
                if r.ReadSample(which, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).is_err() {
                    break;
                }
                // After the clip's end (a trimmed clip): this stream is done.
                if ts > stop_after {
                    break;
                }
                // Before the clip's start (first file only); the picture starts on a key frame.
                let sample = sample.filter(|_| ts >= skip_before).filter(|s| {
                    if !started.get() && s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0 {
                        started.set(true);
                    }
                    started.get()
                });
                // The frame before this one, a clean copy (see clean_sample) lasting until this
                // one; this one waits for the next.
                let sample = sample.and_then(|s| {
                    let t = ts + offset;
                    pending.replace(Some((s, t))).and_then(|(p, pt)| clean_sample(&p, pt, (t - pt).clamp(HNS / 1000, HNS)))
                });
                if let Some(s) = sample {
                    if w.WriteSample(out_idx, &s).is_ok() {
                        n += 1;
                    } else {
                        bad += 1;
                    }
                }
                if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                    break;
                }
            }
            (n, bad)
        };
        // Sound, one lane per track in the clip (see Lane).
        let lanes: Vec<std::cell::RefCell<Lane>> = aout.iter().map(|&(_, ai)| std::cell::RefCell::new(Lane::new(ai, rate))).collect();
        // Puts decoded sound that starts at `t` (the piece's time) in its lane: only the part
        // between `skip` and `stop`, at the clip's time (`offset`).
        let place = |lane: &std::cell::RefCell<Lane>, t: i64, pcm: &[i16], offset: i64, skip: i64, stop: i64| {
            let frames = pcm.len() / 2;
            let t_end = t + frames as i64 * HNS / rate as i64;
            let a = if t < skip { (((skip - t) * rate as i64 / HNS) as usize).min(frames) } else { 0 };
            let b = if t_end > stop { (((stop - t).max(0) * rate as i64 / HNS) as usize).clamp(a, frames) } else { frames };
            if b > a {
                let at = ((t + offset) * rate as i64 + HNS / 2) / HNS + a as i64;
                lane.borrow_mut().push(&w, at, &pcm[a * 2..b * 2]);
            }
        };
        // How much of a piece's sound is real (the rest pads it to whole AAC frames), in frames,
        // and where it starts. A saved clip being trimmed: all of it, where its reader says.
        let sound_of = |seg: &Seg| -> (Option<i64>, i64) {
            match seg.sound {
                Some((first, len)) => (Some(first), len * rate as i64 / HNS),
                None => (None, i64::MAX),
            }
        };
        // One sound track of a piece, decoded and placed.
        let track = |seg: &Seg, i: u32, lane: &std::cell::RefCell<Lane>, offset: i64, skip: i64, stop: i64| -> bool {
            let Some(r) = open(seg, i) else { return false };
            if pcm_type().and_then(|p| r.SetCurrentMediaType(i, None, &p)).is_err() {
                return false;
            }
            let (first, limit) = sound_of(seg);
            let mut taken = 0i64;
            loop {
                let (mut flags, mut ts) = (0u32, 0i64);
                let mut sample: Option<IMFSample> = None;
                if r.ReadSample(i, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).is_err() {
                    break;
                }
                // The piece's sound decodes as starting at 0: it really starts at `first`.
                let t = first.map_or(ts, |f| f + ts);
                if t > stop || taken >= limit {
                    break;
                }
                if let Some(b) = sample.and_then(|s| s.ConvertToContiguousBuffer().ok()) {
                    let mut p = std::ptr::null_mut();
                    let mut len = 0u32;
                    if b.Lock(&mut p, None, Some(&mut len as *mut u32)).is_ok() {
                        let pcm = std::slice::from_raw_parts(p as *const i16, len as usize / 2);
                        let real = ((limit - taken).max(0) as usize).min(pcm.len() / 2);
                        place(lane, t, &pcm[..real * 2], offset, skip, stop);
                        taken += (pcm.len() / 2) as i64;
                        let _ = b.Unlock();
                    }
                }
                if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                    break;
                }
            }
            true
        };
        // The mix made again from the separate tracks: read side by side, added at their volumes.
        let remix = |seg: &Seg, srcs: &[u32], vols: &[f32], lane: &std::cell::RefCell<Lane>, offset: i64, skip: i64, stop: i64| -> bool {
            let readers: Vec<IMFSourceReader> = srcs
                .iter()
                .filter_map(|&i| {
                    let r = open(seg, i)?;
                    pcm_type().and_then(|p| r.SetCurrentMediaType(i, None, &p)).ok()?;
                    Some(r)
                })
                .collect();
            if readers.len() != srcs.len() {
                return false;
            }
            let (first, limit) = sound_of(seg);
            let mut q: Vec<VecDeque<i16>> = vec![VecDeque::new(); srcs.len()];
            let mut done = vec![false; srcs.len()];
            let mut start_ts: Option<i64> = None;
            let mut frames_out = 0i64;
            loop {
                for k in 0..srcs.len() {
                    while !done[k] && q[k].len() < 9600 {
                        let (mut flags, mut ts) = (0u32, 0i64);
                        let mut sample: Option<IMFSample> = None;
                        if readers[k].ReadSample(srcs[k], 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).is_err() {
                            done[k] = true;
                            break;
                        }
                        if let Some(s) = sample {
                            start_ts.get_or_insert(ts);
                            if let Ok(b) = s.ConvertToContiguousBuffer() {
                                let mut p = std::ptr::null_mut();
                                let mut len = 0u32;
                                if b.Lock(&mut p, None, Some(&mut len as *mut u32)).is_ok() {
                                    q[k].extend(std::slice::from_raw_parts(p as *const i16, len as usize / 2));
                                    let _ = b.Unlock();
                                }
                            }
                        }
                        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                            done[k] = true;
                        }
                    }
                }
                // As much as every track still going has; a track that ended adds silence.
                let going = q.iter().zip(&done).filter(|(_, d)| !**d).map(|(x, _)| x.len()).min();
                let mut take = going.unwrap_or_else(|| q.iter().map(|x| x.len()).max().unwrap_or(0)) & !1;
                take = take.min(((limit - frames_out).max(0) * 2) as usize);
                if take == 0 {
                    if going.is_none() || frames_out >= limit {
                        break;
                    }
                    continue;
                }
                let mut pcm = vec![0i16; take];
                for (k, qk) in q.iter_mut().enumerate() {
                    let v = vols.get(k).copied().unwrap_or(1.0);
                    for (j, x) in qk.drain(..take.min(qk.len())).enumerate() {
                        pcm[j] = (pcm[j] as f32 + x as f32 * v).clamp(-32768.0, 32767.0) as i16;
                    }
                }
                let t0 = start_ts.unwrap_or(0);
                let t = first.map_or(t0, |f| f + t0) + frames_out * HNS / rate as i64;
                if t > stop {
                    break;
                }
                place(lane, t, &pcm, offset, skip, stop);
                frames_out += (take / 2) as i64;
            }
            true
        };
        let remix_vols = mix.filter(|_| aout.len() > 1);
        for (n, seg) in list.iter().enumerate() {
            let offset = seg.start - base - start;
            let skip = if n == 0 { start } else { i64::MIN };
            let stop = if n + 1 == list.len() { end } else { i64::MAX };
            let v = open(seg, FIRST_VIDEO).map(|r| copy(&r, FIRST_VIDEO, vout, offset, skip, stop));
            let s: Vec<bool> = aout
                .iter()
                .enumerate()
                .map(|(k, &(i, _))| {
                    if k == 0 {
                        if let Some(vols) = remix_vols {
                            let srcs: Vec<u32> = aout[1..].iter().map(|x| x.0).collect();
                            return remix(seg, &srcs, vols, &lanes[0], offset, skip, stop);
                        }
                    }
                    track(seg, i, &lanes[k], offset, skip, stop)
                })
                .collect();
            log(&format!("join {}: picture {:?} (written, refused), sound read {:?}, sound {:?}", seg.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), v, s, seg.sound.map(|(f, l)| format!("{:.1} ms in, {:.3} s", f as f64 / 1e4, l as f64 / 1e7))));
        }
        let mut a_end = i64::MIN;
        for l in &lanes {
            let mut l = l.borrow_mut();
            l.finish(&w);
            a_end = a_end.max(l.end());
            log(&format!("join: sound track {}: {} samples written, {} refused, {:.3} s", l.idx, l.n, l.bad, l.end() as f64 / 1e7));
        }
        // The last frame lasts until the sound ends (at most a second); without sound, as long as
        // the encoder said.
        if let Some((p, pt)) = pending.take() {
            let len = if a_end > pt { (a_end - pt).clamp(HNS / 1000, HNS) } else { p.GetSampleDuration().unwrap_or(HNS / 60) };
            if let Some(s) = clean_sample(&p, pt, len) {
                let _ = w.WriteSample(vout, &s);
            }
        }
        w.Finalize().map_err(|e| e.to_string())
    }
}

/// The stream numbers of a file's sound tracks, in the order they're stored in the file (the
/// order other players show). Windows' MP4 reader numbers them differently (in reverse, here), so
/// they're put in order by their track number in the file.
pub fn audio_streams(path: &Path) -> Vec<u32> {
    com();
    let _mf = MediaFoundation::start();
    unsafe {
        let Ok(r) = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None) else { return Vec::new() };
        audio_streams_of(&r)
    }
}

unsafe fn audio_streams_of(r: &IMFSourceReader) -> Vec<u32> {
    unsafe {
        let mut list: Vec<(u32, u32)> = Vec::new();
        let mut p = std::ptr::null_mut();
        let by_id = r.GetServiceForStream(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &windows::core::GUID::zeroed(), &IMFMediaSource::IID, &mut p).is_ok() && !p.is_null() && {
            let src = IMFMediaSource::from_raw(p);
            src.CreatePresentationDescriptor().is_ok_and(|pd| {
                for i in 0..pd.GetStreamDescriptorCount().unwrap_or(0) {
                    let mut sel = windows::core::BOOL::default();
                    let mut sd: Option<IMFStreamDescriptor> = None;
                    if pd.GetStreamDescriptorByIndex(i, &mut sel, &mut sd).is_err() {
                        continue;
                    }
                    let Some(sd) = sd else { continue };
                    let audio = sd.GetMediaTypeHandler().and_then(|h| h.GetMajorType()).is_ok_and(|g| g == MFMediaType_Audio);
                    if audio {
                        list.push((sd.GetStreamIdentifier().unwrap_or(i), i));
                    }
                }
                true
            })
        };
        if !by_id {
            // Without the track numbers: the reader's own order.
            list = (0..16u32)
                .map_while(|i| r.GetNativeMediaType(i, 0).ok().map(|t| (i, t)))
                .filter(|(_, t)| t.GetGUID(&MF_MT_MAJOR_TYPE).is_ok_and(|g| g == MFMediaType_Audio))
                .map(|(i, _)| (i, i))
                .collect();
        }
        list.sort_by_key(|x| x.0);
        list.into_iter().map(|x| x.1).collect()
    }
}

/// A trimmed copy of a clip, from `start` to `end` seconds (starting at the key frame before
/// `start`), without encoding the picture again.
pub fn trim(src: &Path, out: &Path, start: f64, end: f64, mix: Option<&[f32]>, flipped: bool) -> Result<(), String> {
    com();
    let _mf = MediaFoundation::start();
    let seg = Seg { path: src.to_path_buf(), mem: None, start: 0, end: (end * HNS as f64) as i64, sound: None };
    join(&[seg], out, (start * HNS as f64) as i64, (end * HNS as f64) as i64, mix, flipped)
}

// ------------------------------------------------------------------ folder picker

/// Windows' folder picker; None when cancelled.
pub fn pick_folder(title: &str, start: &Path) -> Option<String> {
    use windows::Win32::UI::Shell::*;
    unsafe {
        // Its own thread (see mod.rs), so the dialog gets the apartment it wants.
        let _ = CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = d.GetOptions().ok()?;
        d.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = d.SetTitle(&HSTRING::from(title));
        if start.is_dir() {
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start.as_os_str()), None) {
                let _ = d.SetFolder(&item);
            }
        }
        d.Show(Some(GetForegroundWindow())).ok()?;
        let item = d.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

// ------------------------------------------------------------------ library

/// A frame from about one second in, saved small as the clip's thumbnail.
pub fn thumbnail(path: &Path, out: &Path) -> bool {
    const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
    const ALL: u32 = 0xFFFF_FFFE;
    com();
    let _mf = MediaFoundation::start();
    unsafe {
        let make = || -> windows::core::Result<bool> {
            let mut a: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut a, 1)?;
            let a = a.ok_or_else(windows::core::Error::empty)?;
            a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let r = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &a)?;
            r.SetStreamSelection(ALL, false)?;
            r.SetStreamSelection(FIRST_VIDEO, true)?;
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            r.SetCurrentMediaType(FIRST_VIDEO, None, &t)?;
            let cur = r.GetCurrentMediaType(FIRST_VIDEO)?;
            let size = cur.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as usize, (size & 0xFFFF_FFFF) as usize);
            let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or((w * 4) as i32);
            // Frames up to one second in (the very first is often a fade or a loading screen).
            let mut keep: Option<IMFSample> = None;
            for _ in 0..240 {
                let (mut flags, mut ts) = (0u32, 0i64);
                let mut s: Option<IMFSample> = None;
                r.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut s))?;
                if s.is_some() {
                    keep = s;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || ts >= HNS {
                    break;
                }
            }
            let Some(s) = keep else { return Ok(false) };
            let b = s.ConvertToContiguousBuffer()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            b.Lock(&mut p, None, Some(&mut len as *mut u32))?;
            let data = std::slice::from_raw_parts(p, len as usize);
            let row = stride.unsigned_abs() as usize;
            let ok = if stride < 0 {
                // Bottom row first: turn it the right way up.
                let mut flipped = Vec::with_capacity(row * h);
                for y in (0..h).rev() {
                    flipped.extend_from_slice(data.get(y * row..(y + 1) * row).unwrap_or(&[]));
                }
                super::library::save_thumb(&flipped, w, h, row, out)
            } else {
                super::library::save_thumb(data, w, h, row, out)
            };
            let _ = b.Unlock();
            Ok(ok)
        };
        make().unwrap_or(false)
    }
}

/// Small pictures from across a clip for the editor's timeline: `n` of them, `w`×`h`, RGBA.
pub fn strip(path: &Path, n: usize, w: usize, h: usize) -> Vec<Vec<u8>> {
    const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
    const ALL: u32 = 0xFFFF_FFFE;
    com();
    let mut out = Vec::new();
    let _mf = MediaFoundation::start();
    unsafe {
        let Some(secs) = super::library::duration(path) else { return out };
        let run = |card: bool| -> windows::core::Result<Vec<Vec<u8>>> {
            let mut a: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut a, 3)?;
            let a = a.ok_or_else(windows::core::Error::empty)?;
            // Decoded and scaled down on the graphics card: only the small pictures come back
            // (the processor's decoder on its own keeps hundreds of MB of full-size frames).
            a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let mut dev = None;
            if card && D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None).is_ok() {
                if let Some(dev) = dev.as_ref() {
                    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                    let mut token = 0u32;
                    let mut dm: Option<IMFDXGIDeviceManager> = None;
                    if MFCreateDXGIDeviceManager(&mut token, &mut dm).is_ok() {
                        if let Some(dm) = dm {
                            if dm.ResetDevice(dev, token).is_ok() {
                                a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &dm)?;
                                a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
                            }
                        }
                    }
                }
            }
            let r = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &a)?;
            r.SetStreamSelection(ALL, false)?;
            r.SetStreamSelection(FIRST_VIDEO, true)?;
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            if let Err(e) = r.SetCurrentMediaType(FIRST_VIDEO, None, &t) {
                // Full size, scaled here instead.
                super::log(&format!("strip: no scaling ({e}), full size"));
                t.DeleteItem(&MF_MT_FRAME_SIZE)?;
                r.SetCurrentMediaType(FIRST_VIDEO, None, &t)?;
            }
            let cur = r.GetCurrentMediaType(FIRST_VIDEO)?;
            let size = cur.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (fw, fh) = ((size >> 32) as usize, (size & 0xFFFF_FFFF) as usize);
            let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or((fw * 4) as i32);
            let mut pics = Vec::new();
            for i in 0..n {
                // The middle of each slice of the clip.
                let at = ((i as f64 + 0.5) / n as f64 * secs * HNS as f64) as i64;
                let mut pv = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
                {
                    let v = &mut *pv.Anonymous.Anonymous;
                    v.vt = windows::Win32::System::Variant::VT_I8;
                    v.Anonymous.hVal = at;
                }
                let _ = r.SetCurrentPosition(&windows::core::GUID::zeroed(), &pv);
                let mut sample: Option<IMFSample> = None;
                for _ in 0..90 {
                    let (mut flags, mut ts) = (0u32, 0i64);
                    let mut s: Option<IMFSample> = None;
                    r.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut s))?;
                    if s.is_some() {
                        sample = s;
                    }
                    // The first picture after the jump (a key frame near that time) is close enough.
                    let _ = ts;
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || sample.is_some() {
                        break;
                    }
                }
                let mut pic = vec![0u8; w * h * 4];
                if let Some(s) = sample {
                    let b = s.ConvertToContiguousBuffer()?;
                    let mut p = std::ptr::null_mut();
                    let mut len = 0u32;
                    b.Lock(&mut p, None, Some(&mut len as *mut u32))?;
                    let data = std::slice::from_raw_parts(p, len as usize);
                    let row = stride.unsigned_abs() as usize;
                    for y in 0..h {
                        let sy = (y * fh / h).min(fh - 1);
                        let sy = if stride < 0 { fh - 1 - sy } else { sy };
                        for x in 0..w {
                            let sx = (x * fw / w).min(fw - 1);
                            let i = sy * row + sx * 4;
                            let o = (y * w + x) * 4;
                            if i + 2 < data.len() {
                                pic[o] = data[i + 2];
                                pic[o + 1] = data[i + 1];
                                pic[o + 2] = data[i];
                            }
                            pic[o + 3] = 255;
                        }
                    }
                    let _ = b.Unlock();
                }
                pics.push(pic);
            }
            Ok(pics)
        };
        let t0 = std::time::Instant::now();
        // On the graphics card first; on the processor if that fails.
        let got = run(true).or_else(|e| {
            super::log(&format!("strip: graphics card failed ({e}), trying the processor"));
            run(false)
        });
        match got {
            Ok(p) => {
                super::log(&format!("strip: {} pictures in {} ms", p.len(), t0.elapsed().as_millis()));
                out = p;
            }
            Err(e) => super::log(&format!("strip: failed: {e}")),
        }
    }
    out
}

/// Sends a file to the Recycle Bin.
pub fn recycle(path: &Path) -> Result<(), String> {
    use windows::Win32::UI::Shell::*;
    let mut from: Vec<u16> = path.as_os_str().encode_wide_compat();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0) as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("Windows couldn't move it to the Recycle Bin (error {r})."))
    }
}

trait Wide {
    fn encode_wide_compat(&self) -> Vec<u16>;
}

impl Wide for std::ffi::OsStr {
    fn encode_wide_compat(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().collect()
    }
}

// ------------------------------------------------------------------ what this PC has

/// A graphics card by the name DXGI gives it.
fn find_adapter(name: &str) -> Option<windows::Win32::Graphics::Dxgi::IDXGIAdapter1> {
    use windows::Win32::Graphics::Dxgi::*;
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        (0..16).map_while(|i| f.EnumAdapters1(i).ok()).find(|a| a.GetDesc1().is_ok_and(|d| String::from_utf16_lossy(&d.Description).trim_end_matches('\0') == name))
    }
}

/// The graphics cards (not Windows' software one), by name.
pub fn adapters() -> Vec<String> {
    use windows::Win32::Graphics::Dxgi::*;
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return Vec::new() };
        let mut out: Vec<String> = (0..16)
            .map_while(|i| f.EnumAdapters1(i).ok())
            .filter_map(|a| a.GetDesc1().ok())
            .filter(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
            .map(|d| String::from_utf16_lossy(&d.Description).trim_end_matches('\0').to_string())
            .collect();
        out.dedup();
        out
    }
}

fn has_mft(category: windows::core::GUID, hardware: bool, input: Option<windows::core::GUID>, output: Option<windows::core::GUID>) -> bool {
    let _mf = MediaFoundation::start();
    unsafe {
        let t = |g: windows::core::GUID| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: g };
        let (i, o) = (input.map(t), output.map(t));
        let flags = if hardware { MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER } else { MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        let ok = MFTEnumEx(category, flags, i.as_ref().map(|x| x as *const _), o.as_ref().map(|x| x as *const _), &mut list, &mut n).is_ok();
        if !list.is_null() {
            for k in 0..n as usize {
                drop(std::ptr::read(list.add(k)));
            }
            CoTaskMemFree(Some(list as *const _));
        }
        ok && n > 0
    }
}

static CARD_CODECS: std::sync::Mutex<Option<HashMap<String, [bool; 3]>>> = std::sync::Mutex::new(None);

/// What card_codecs found for this card, if it has been checked.
pub fn known_codecs(card: &str) -> Option<[bool; 3]> {
    CARD_CODECS.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.get(card).copied()))
}

/// The codecs some graphics card in the PC has an encoder registered for (quick to ask; shown on
/// the Quality tab until card_codecs has checked the chosen card).
pub fn registered_codecs() -> [bool; 3] {
    static C: std::sync::OnceLock<[bool; 3]> = std::sync::OnceLock::new();
    *C.get_or_init(|| {
        com();
        [MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_AV1].map(|g| has_mft(MFT_CATEGORY_VIDEO_ENCODER, true, Some(MFVideoFormat_NV12), Some(g)))
    })
}

/// Which codecs the graphics card records with can really record: [H.264, H.265, AV1]. `card` is
/// the chosen card's name, or "" for Auto (Windows' main card, as the capture uses). Asking Windows
/// which encoders are registered isn't enough: a driver can register an encoder its card can't run
/// (an RTX 3080 showed AV1), and the list covers every card in the PC. So each codec's encoder is
/// made on that card and set to 720p, as recording does; once per card, then remembered.
pub fn card_codecs(card: &str) -> [bool; 3] {
    if let Some(v) = known_codecs(card) {
        return v;
    }
    com();
    let t0 = Instant::now();
    let _mf = MediaFoundation::start();
    let found = unsafe { probe_card(card) }.unwrap_or_else(|e| {
        log(&format!("codec check on {}: {e}", if card.is_empty() { "Auto" } else { card }));
        [true, false, false]
    });
    log(&format!("codec check on {}: H.264 {}, H.265 {}, AV1 {} ({} ms)", if card.is_empty() { "Auto" } else { card }, found[0], found[1], found[2], t0.elapsed().as_millis()));
    if let Ok(mut m) = CARD_CODECS.lock() {
        m.get_or_insert_with(HashMap::new).insert(card.to_string(), found);
    }
    found
}

unsafe fn probe_card(card: &str) -> Result<[bool; 3], String> {
    let adapter: Option<windows::Win32::Graphics::Dxgi::IDXGIAdapter> = (!card.is_empty()).then(|| find_adapter(card)).flatten().and_then(|a| a.cast().ok());
    let driver = if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
    let mut dev = None;
    D3D11CreateDevice(adapter.as_ref(), driver, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None).map_err(|e| e.to_string())?;
    let dev: ID3D11Device = dev.ok_or("no device")?;
    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    let d = dev.cast::<IDXGIDevice>().map_err(|e| e.to_string())?.GetAdapter().map_err(|e| e.to_string())?.GetDesc().map_err(|e| e.to_string())?;
    let luid = ((d.AdapterLuid.HighPart as u32 as u64) << 32) | d.AdapterLuid.LowPart as u64;
    let mut token = 0u32;
    let mut dm: Option<IMFDXGIDeviceManager> = None;
    MFCreateDXGIDeviceManager(&mut token, &mut dm).map_err(|e| e.to_string())?;
    let dm = dm.ok_or("no device manager")?;
    dm.ResetDevice(&dev, token).map_err(|e| e.to_string())?;
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut on_card = None;
    MFCreateAttributes(&mut on_card, 1).map_err(|e| e.to_string())?;
    let on_card = on_card.ok_or("no attributes")?;
    let _ = on_card.SetUINT64(&MFT_ENUM_ADAPTER_LUID, luid);
    let mut out = [false; 3];
    for (k, sub) in [MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_AV1].iter().enumerate() {
        let inp = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let outp = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: *sub };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&inp), Some(&outp), &on_card, &mut list, &mut count).is_err() {
            continue;
        }
        let acts: Vec<IMFActivate> = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const _));
        }
        for a in &acts {
            let works = (|| -> windows::core::Result<bool> {
                let t: IMFTransform = a.ActivateObject()?;
                let attrs = t.GetAttributes()?;
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
                    return Ok(false);
                }
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, dm.as_raw() as usize)?;
                let ty = video_type(sub, 1280, 720, 60)?;
                ty.SetUINT32(&MF_MT_AVG_BITRATE, 8_000_000)?;
                t.SetOutputType(0, &ty, 0)?;
                t.SetInputType(0, &video_type(&MFVideoFormat_NV12, 1280, 720, 60)?, 0)?;
                Ok(true)
            })()
            .unwrap_or(false);
            let _ = a.ShutdownObject();
            if works {
                out[k] = true;
                break;
            }
        }
    }
    Ok(out)
}

/// Which codecs Windows' main graphics card can record: [H.264, H.265, AV1].
pub fn gpu_codecs() -> [bool; 3] {
    card_codecs("")
}

/// Whether Windows can play H.265 (the HEVC Video Extensions are installed or built in).
pub fn hevc_playable() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *C.get_or_init(|| {
        com();
        has_mft(MFT_CATEGORY_VIDEO_DECODER, false, Some(MFVideoFormat_HEVC), None)
    })
}

/// The recording test's "focus" check: six pictures from across the clip, in a 3×2 grid.
/// The player on a clip with two separate tracks: the mix alone with them at full volume, then
/// the tracks once one changes, with a seek; how far each track is from the picture is logged.
fn player_test(p: &Path) {
    com();
    let _mf = MediaFoundation::start();
    super::player::probe_streams(p);
    log(&format!("probe: audio_streams {:?}", super::audio_streams(p)));
    super::player::VERBOSE.store(true, Ordering::Relaxed);
    for vols in [[1.0f32, 1.0], [1.0, 0.5]] {
        let streams = super::audio_streams(p);
        let tracks: Vec<(u32, f32)> = streams.iter().skip(1).copied().zip(vols).collect();
        log(&format!("test: player, streams {streams:?}, volumes {vols:?}"));
        let tx = super::open_player(p.to_path_buf(), (320, 180), tracks, |u| {
            if let Some(e) = u.error {
                log(&format!("test: player: {e}"));
            }
        });
        std::thread::sleep(std::time::Duration::from_secs(3));
        let _ = tx.send(super::PlayerCmd::Seek(1.0));
        std::thread::sleep(std::time::Duration::from_secs(4));
        let _ = tx.send(super::PlayerCmd::Close);
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    // Each separate track alone (the others at 0): what's heard should be as loud as that track
    // is in the file (checks the player plays the track its slider is for).
    let streams = super::audio_streams(p);
    let n = streams.len().saturating_sub(1);
    for k in 0..n {
        log(&format!("test: player, track {k} in the file: RMS {:.0}", stream_rms(p, streams[k + 1])));
    }
    for k in 0..n {
        let tracks: Vec<(u32, f32)> = streams.iter().skip(1).enumerate().map(|(j, &s)| (s, if j == k { 1.0 } else { 0.0 })).collect();
        let tx = super::open_player(p.to_path_buf(), (320, 180), tracks, |_| {});
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let _ = tx.send(super::PlayerCmd::Seek(1.0));
        std::thread::sleep(std::time::Duration::from_millis(700));
        log(&format!("test: player, only track {k} on: heard RMS {:.0}", super::sound::output_rms(1000)));
        let _ = tx.send(super::PlayerCmd::Close);
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    // Trimmed to 1.0-2.5 s: playing should stay inside it and go round. Before that, 30 seeks
    // at once (a drag) should be done as one.
    log("test: player, trimmed to 1.0-2.5 s");
    let seen = std::sync::Arc::new(std::sync::Mutex::new((f64::MAX, 0.0f64, 0u32, 0.0f64)));
    let s2 = seen.clone();
    let tx = super::open_player(p.to_path_buf(), (320, 180), Vec::new(), move |u| {
        if !u.playing {
            return;
        }
        let mut s = s2.lock().unwrap();
        if u.pos < s.3 - 0.5 {
            s.2 += 1;
            log(&format!("test: player, went round from {:.2} to {:.2} s", s.3, u.pos));
        }
        s.3 = u.pos;
        s.0 = s.0.min(u.pos);
        s.1 = s.1.max(u.pos);
    });
    std::thread::sleep(std::time::Duration::from_secs(2));
    let t0 = Instant::now();
    for k in 0..30 {
        let _ = tx.send(super::PlayerCmd::Seek(0.1 * k as f64));
    }
    let _ = tx.send(super::PlayerCmd::Range(1.0, 2.5));
    let _ = tx.send(super::PlayerCmd::Seek(1.0));
    std::thread::sleep(std::time::Duration::from_millis(300));
    *seen.lock().unwrap() = (f64::MAX, 0.0, 0, 0.0);
    log(&format!("test: player, 31 seeks sent ({:.0} ms ago)", t0.elapsed().as_secs_f64() * 1000.0));
    std::thread::sleep(std::time::Duration::from_secs(6));
    let s = *seen.lock().unwrap();
    log(&format!("test: player, trimmed: played {:.2}-{:.2} s, went round {} times in 6 s", s.0, s.1, s.2));
    let _ = tx.send(super::PlayerCmd::Close);
    std::thread::sleep(std::time::Duration::from_millis(500));
    super::player::VERBOSE.store(false, Ordering::Relaxed);
}

/// How loud a sound track (the reader's stream `i`) is from 1.7 to 2.7 s, as RMS of 16-bit samples.
fn stream_rms(p: &Path, i: u32) -> f64 {
    unsafe {
        let Ok(r) = MFCreateSourceReaderFromURL(&HSTRING::from(p.as_os_str()), None) else { return -1.0 };
        let _ = r.SetStreamSelection(0xFFFF_FFFE, false);
        let _ = r.SetStreamSelection(i, true);
        let Ok(t) = MFCreateMediaType() else { return -1.0 };
        let _ = t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio);
        let _ = t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM);
        let _ = t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
        if r.SetCurrentMediaType(i, None, &t).is_err() {
            return -1.0;
        }
        let (mut sum, mut count) = (0f64, 0usize);
        loop {
            let (mut flags, mut ts) = (0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            if r.ReadSample(i, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)).is_err() || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || ts > 27 * HNS / 10 {
                break;
            }
            let Some(sample) = sample else { continue };
            if ts < 17 * HNS / 10 {
                continue;
            }
            let Ok(b) = sample.ConvertToContiguousBuffer() else { continue };
            let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
            if b.Lock(&mut data, None, Some(&mut len)).is_ok() {
                for &x in std::slice::from_raw_parts(data as *const i16, len as usize / 2) {
                    sum += x as f64 * x as f64;
                    count += 1;
                }
                let _ = b.Unlock();
            }
        }
        if count == 0 { 0.0 } else { (sum / count as f64).sqrt() }
    }
}

fn focus_strip(clip: &Path, out: &Path) {
    let (w, h) = (480usize, 270usize);
    let pics = strip(clip, 6, w, h);
    let Some(mut grid) = tiny_skia::Pixmap::new((w * 3) as u32, (h * 2) as u32) else { return };
    let gw = w * 3 * 4;
    for (i, p) in pics.iter().enumerate() {
        let (ox, oy) = ((i % 3) * w, (i / 3) * h);
        for y in 0..h {
            if let (Some(src), Some(dst)) = (p.get(y * w * 4..(y + 1) * w * 4), grid.data_mut().get_mut((oy + y) * gw + ox * 4..(oy + y) * gw + (ox + w) * 4)) {
                dst.copy_from_slice(src);
            }
        }
    }
    let ok = grid.save_png(out).is_ok();
    log(&format!("test: {} pictures from the clip saved: {ok}", pics.len()));
}
