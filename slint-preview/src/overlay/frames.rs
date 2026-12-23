//! Frame rate of the program whose window is in front. Revka reads Windows' own frame events
//! itself (see etw.rs): each frame is known within about 100 ms, so the overlay can follow the game
//! closely, and it works for games PresentMon can't follow. Intel PresentMon is the fallback when
//! that reader can't start.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// A line in overlay.log next to the exe, while developer logs are on.
pub(crate) fn log(msg: &str) {
    crate::devlog::write("overlay.log", msg);
}

const SESSION: &str = "RevkaRustFps";

#[derive(Clone, Copy)]
struct Frame {
    /// When PresentMon says the frame was shown, in ms. PresentMon's output arrives in bursts
    /// (and seconds late), so the rate is worked out from these times, not from when lines arrive.
    t: f64,
    ms: f32,
}

#[derive(Default)]
struct Inner {
    frames: VecDeque<Frame>,
    /// When the last line came in.
    last: Option<Instant>,
    api: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    pub fps: f32,
    pub frame_ms: f32,
    pub low1: f32,
    pub low01: f32,
    pub longest_ms: f32,
    /// The last frame times, oldest first (for the graph).
    pub recent: Vec<f32>,
    pub api: Option<String>,
}

pub struct Frames {
    inner: Arc<Mutex<Inner>>,
    child: Mutex<Option<Child>>,
    tracked: Mutex<Option<u32>>,
    /// Set once leftovers from an earlier run are cleaned up; counting waits for it.
    ready: Arc<std::sync::atomic::AtomicBool>,
    pub exe: Option<PathBuf>,
    /// Revka's own reader while it runs, and the process it counts (0: none).
    #[cfg(windows)]
    etw: Mutex<Option<super::etw::Session>>,
    etw_pid: Arc<std::sync::atomic::AtomicU32>,
    /// Set when the reader couldn't start: PresentMon from then on.
    etw_failed: std::sync::atomic::AtomicBool,
}

/// Revka's own reader's session name.
#[cfg(windows)]
const ETW_SESSION: &str = "RevkaFrames";

impl Frames {
    pub fn new() -> Frames {
        let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
        let exe = dir.and_then(|d| [d.join("PresentMon.exe"), d.join("tools").join("PresentMon.exe")].into_iter().find(|p| p.exists()));
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(exe.is_none()));
        if let Some(exe) = exe.clone() {
            let ready = ready.clone();
            std::thread::spawn(move || {
                clean_up_leftovers(&exe);
                ready.store(true, std::sync::atomic::Ordering::Release);
            });
        }
        #[cfg(windows)]
        super::etw::stop_leftover(ETW_SESSION);
        Frames {
            inner: Arc::default(),
            child: Mutex::new(None),
            tracked: Mutex::new(None),
            ready,
            exe,
            #[cfg(windows)]
            etw: Mutex::new(None),
            etw_pid: Arc::default(),
            etw_failed: Default::default(),
        }
    }

    /// The process whose frames are being counted.
    pub fn tracked(&self) -> Option<u32> {
        *self.tracked.lock().unwrap()
    }

    fn end_session(&self, name: &str) {
        if let Some(exe) = self.exe.as_ref() {
            end_session(exe, name);
        }
    }

    pub fn stop(&self) {
        #[cfg(windows)]
        {
            self.etw_pid.store(0, std::sync::atomic::Ordering::Relaxed);
            self.etw.lock().unwrap().take();
        }
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
            self.end_session(SESSION);
        }
    }

    pub fn unavailable(&self) -> Option<String> {
        let own_reader = cfg!(windows) && !self.etw_failed.load(std::sync::atomic::Ordering::Relaxed);
        if self.exe.is_none() && !own_reader {
            return Some("FPS needs Intel PresentMon, which isn't next to Revka.".into());
        }
        if !crate::system::is_admin() {
            return Some("FPS needs administrator rights.".into());
        }
        self.inner.lock().unwrap().error.clone()
    }

    /// Follows a program (by process id); None stops.
    pub fn track(&self, pid: Option<u32>) {
        // Revka's own reader needs no PresentMon clean-up first.
        let own = cfg!(windows) && !self.etw_failed.load(std::sync::atomic::Ordering::Relaxed);
        if !own && !self.ready.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let mut tracked = self.tracked.lock().unwrap();
        if *tracked == pid {
            return;
        }
        *tracked = pid;
        if let Some(mut c) = self.child.lock().unwrap().take() {
            // Killing PresentMon leaves its trace session running: end it before starting another.
            let _ = c.kill();
            let _ = c.wait();
            self.end_session(SESSION);
        }
        {
            let mut i = self.inner.lock().unwrap();
            i.frames.clear();
            i.last = None;
            i.api = None;
        }
        #[cfg(windows)]
        if self.track_own(pid) {
            return;
        }
        let (Some(pid), Some(exe)) = (pid, self.exe.as_ref()) else {
            log(&format!("not tracking (pid {pid:?}, PresentMon {:?})", self.exe));
            return;
        };
        if !crate::system::is_admin() {
            log("not tracking: no administrator rights");
            return;
        }
        log(&format!("tracking process {pid} with {}", exe.display()));
        let mut cmd = Command::new(exe);
        cmd.args(["--process_id", &pid.to_string(), "--output_stdout", "--stop_existing_session", "--session_name", SESSION, "--terminate_on_proc_exit"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                log(&format!("PresentMon didn't start: {e}"));
                self.inner.lock().unwrap().error = Some("Couldn't start PresentMon.".into());
                return;
            }
        };
        let out = child.stdout.take();
        if let Some(err) = child.stderr.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok).take(40) {
                    if !line.trim().is_empty() {
                        log(&format!("PresentMon says: {}", line.trim()));
                    }
                }
            });
        }
        *self.child.lock().unwrap() = Some(child);
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            let Some(out) = out else { return };
            let mut lines = BufReader::new(out).lines();
            let Some(Ok(header)) = lines.next() else {
                log("PresentMon ended without output");
                return;
            };
            log(&format!("columns: {}", header.chars().take(600).collect::<String>()));
            let cols: Vec<String> = header.split(',').map(|c| c.trim().to_ascii_lowercase()).collect();
            let col = |names: &[&str]| names.iter().find_map(|n| cols.iter().position(|c| c == &n.to_ascii_lowercase()));
            let frame = col(&["MsBetweenPresents", "FrameTime", "MsBetweenDisplayChange"]);
            let kind = col(&["FrameType"]);
            let runtime = col(&["PresentRuntime", "Runtime"]);
            // PresentMon 2 gives milliseconds, version 1 seconds.
            let time_ms = col(&["TimeInMs"]);
            let time_s = col(&["TimeInSeconds"]);
            let Some(frame) = frame else {
                inner.lock().unwrap().error = Some("PresentMon's output format wasn't recognised.".into());
                return;
            };
            let mut n = 0u64;
            for line in lines.map_while(Result::ok) {
                n += 1;
                if n <= 2 || n == 500 {
                    log(&format!("line {n}: {}", line.chars().take(400).collect::<String>()));
                }
                let f: Vec<&str> = line.split(',').collect();
                let Some(ms) = f.get(frame).and_then(|v| v.trim().parse::<f32>().ok()) else { continue };
                // Frames made by frame generation aren't the game's own.
                if let Some(t) = kind.and_then(|k| f.get(k)).map(|t| t.trim()) {
                    if !t.is_empty() && !["Application", "NotSet", "Repeated"].iter().any(|a| a.eq_ignore_ascii_case(t)) {
                        continue;
                    }
                }
                let mut i = inner.lock().unwrap();
                if let Some(r) = runtime.and_then(|r| f.get(r)).map(|r| r.trim()).filter(|r| !r.is_empty()) {
                    i.api = Some(if r == "DXGI" { "DirectX".into() } else { r.to_ascii_uppercase() });
                }
                let t = match (time_ms, time_s) {
                    (Some(c), _) => f.get(c).and_then(|v| v.trim().parse::<f64>().ok()),
                    (None, Some(c)) => f.get(c).and_then(|v| v.trim().parse::<f64>().ok()).map(|v| v * 1000.0),
                    _ => None,
                };
                // Without a time column, count from the frame times themselves.
                let t = t.unwrap_or_else(|| i.frames.back().map_or(0.0, |b| b.t) + ms as f64);
                i.last = Some(Instant::now());
                if ms > 0.0 && ms < 1000.0 {
                    i.frames.push_back(Frame { t, ms });
                    if i.frames.len() > 20_000 {
                        i.frames.pop_front();
                    }
                }
            }
            log(&format!("PresentMon output ended after {n} lines"));
        });
    }

    /// Counts with Revka's own reader; false when it can't (PresentMon then).
    #[cfg(windows)]
    fn track_own(&self, pid: Option<u32>) -> bool {
        use std::sync::atomic::Ordering;
        if self.etw_failed.load(Ordering::Relaxed) || !crate::system::is_admin() {
            return false;
        }
        self.etw_pid.store(pid.unwrap_or(0), Ordering::Relaxed);
        let mut session = self.etw.lock().unwrap();
        let Some(pid) = pid else {
            // Nothing to count: the session stops until there is.
            session.take();
            return true;
        };
        if session.is_none() {
            match start_own(self.inner.clone(), self.etw_pid.clone()) {
                Ok(s) => *session = Some(s),
                Err(e) => {
                    log(&format!("Revka's own frame reader didn't start ({e}); PresentMon instead"));
                    self.etw_failed.store(true, Ordering::Relaxed);
                    return false;
                }
            }
        }
        log(&format!("counting the frames of process {pid} (Revka's own reader)"));
        true
    }

    /// Frame rate over the last second, lows over the last 30 seconds (by the frames' own times).
    pub fn stats(&self) -> Option<FrameStats> {
        let mut i = self.inner.lock().unwrap();
        // Nothing new for a while: the game stopped drawing or isn't counted any more.
        if i.last.map_or(true, |l| l.elapsed().as_secs_f32() > 4.0) {
            return None;
        }
        let latest = i.frames.back()?.t;
        while i.frames.front().is_some_and(|f| latest - f.t > 30_000.0) {
            i.frames.pop_front();
        }
        let last: Vec<f32> = i.frames.iter().filter(|f| latest - f.t <= 1000.0).map(|f| f.ms).collect();
        if i.frames.len() < 10 || last.is_empty() {
            return None;
        }
        let avg = last.iter().sum::<f32>() / last.len() as f32;
        let mut all: Vec<f32> = i.frames.iter().map(|f| f.ms).collect();
        let recent = all[all.len().saturating_sub(240)..].to_vec();
        all.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |p: f32| all[((all.len() as f32 * p).ceil() as usize).saturating_sub(1).min(all.len() - 1)];
        Some(FrameStats { fps: 1000.0 / avg, frame_ms: avg, low1: 1000.0 / pct(0.99), low01: 1000.0 / pct(0.999), longest_ms: *all.last().unwrap(), recent, api: i.api.clone() })
    }
}

/// The events that are frames (found on Windows 11 with Rob Run, Unreal Engine 5, DirectX 12):
/// DXGI's Present (178, start) once per frame for DirectX 10 to 12, and the graphics kernel's
/// present (469, start) for every API, used when a program shows no DXGI presents.
#[cfg(windows)]
const DXGI_PRESENT: u16 = 178;
/// The end of that present call.
const DXGI_PRESENT_END: u16 = 179;
#[cfg(windows)]
const KERNEL_PRESENT: u16 = 469;
/// The kernel provider is busy: only the keyword its present event comes under.
#[cfg(windows)]
const KERNEL_KEYWORDS: u64 = u64::MAX;

#[cfg(windows)]
fn start_own(inner: Arc<Mutex<Inner>>, want: Arc<std::sync::atomic::AtomicU32>) -> Result<super::etw::Session, String> {
    use super::etw::{Event, Session, DXGI, DXGKRNL};
    let tpm = super::etw::ticks_per_ms();
    let mut current = 0u32;
    let (mut prev_dxgi, mut prev_kernel): (Option<f64>, Option<f64>) = (None, None);
    let mut last_dxgi: Option<Instant> = None;
    let mut counted = 0u64;
    // Some games present through more than one swap chain (a second window, a menu layer), or
    // call one present inside another: both would count one frame twice. Only the busiest swap
    // chain counts, and a present started inside another on the same thread doesn't.
    // When each thread's present started, until it ends (a present inside another).
    let mut open: HashMap<u32, f64> = HashMap::new();
    let mut chains: HashMap<u64, u32> = HashMap::new();
    let mut main_chain = 0u64;
    // Presents that drew nothing (test or repeat), for the log.
    let mut not_frames = 0u64;
    let mut flag_counts: HashMap<u32, u64> = HashMap::new();
    let mut window_start: Option<f64> = None;
    // Some games (FiveM) call DXGI's Present twice per frame, both with no flags on one swap
    // chain, but only one reaches the graphics kernel (what PresentMon counts). Both are counted
    // for 2 s at a time; when the kernel sees clearly fewer, its count is the frame rate.
    let (mut n_dxgi, mut n_kernel) = (0u32, 0u32);
    let mut rates_start: Option<f64> = None;
    let mut kernel_frames = false;
    let mut rate_logs = 0u32;
    let mut diag = Diag::default();
    // Some games (FiveM) present each frame twice, the second within a millisecond of the first.
    // When presents come in such pairs (many very close together and many far apart, few in
    // between), a present right after another is the same frame.
    let (mut close, mut apart, mut gaps) = (0u32, 0u32, 0u32);
    let mut last_present: Option<f64> = None;
    let mut pairs = false;
    // FiveM's two presents per frame differ in their sync interval (0 and 1). When presents split
    // about evenly between two values, only one value counts, whatever the timing.
    let mut syncs: HashMap<u32, u32> = HashMap::new();
    let mut sync_start: Option<f64> = None;
    let mut sync_only: Option<u32> = None;
    let mut sync_logs = 0u32;
    let mut sync_misses = 0u32;
    // The game presents every frame twice (seen by the sync split): the kernel's count, if it has
    // to be used, counts every other one.
    let mut doubled = false;
    let mut kernel_odd = false;
    let callback = Box::new(move |e: &Event| {
        let pid = want.load(std::sync::atomic::Ordering::Relaxed);
        if pid == 0 || e.pid != pid {
            return;
        }
        if pid != current {
            current = pid;
            counted = 0;
            prev_dxgi = None;
            prev_kernel = None;
            last_dxgi = None;
            open.clear();
            chains.clear();
            main_chain = 0;
            window_start = None;
            not_frames = 0;
            flag_counts.clear();
            (n_dxgi, n_kernel) = (0, 0);
            rates_start = None;
            kernel_frames = false;
            rate_logs = 0;
            diag = Diag::default();
            (close, apart, gaps) = (0, 0, 0);
            last_present = None;
            pairs = false;
            syncs.clear();
            sync_start = None;
            sync_only = None;
            sync_logs = 0;
            sync_misses = 0;
            doubled = false;
            kernel_odd = false;
        }
        diag.see(e, tpm);
        if e.provider == DXGI && e.id == DXGI_PRESENT_END && e.opcode == 2 {
            open.remove(&e.tid);
            return;
        }
        if e.opcode != 1 {
            return;
        }
        if e.provider == DXGI && e.id == DXGI_PRESENT {
            // A present inside another starts right after it (within a millisecond) on the same
            // thread. Counting depth instead, one lost end event made every later present look
            // nested and none counted (FiveM, after 30 minutes: the overlay fell back to the
            // kernel's count, twice too high).
            let now_t = e.time as f64 / tpm;
            if open.get(&e.tid).is_some_and(|o| now_t - o < 1.0) {
                return;
            }
            open.insert(e.tid, now_t);
            let chain = e.data.get(..8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()));
            // Present's flags follow the swap chain. A test present (DXGI_PRESENT_TEST, GTA V and
            // FiveM ask "is the window visible?" this way every frame) or a repeat that isn't a
            // new frame (DXGI_PRESENT_DO_NOT_SEQUENCE) draws nothing: not a frame.
            let flags = e.data.get(8..12).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
            if flags < 0x1000 {
                *flag_counts.entry(flags).or_insert(0u64) += 1;
            }
            if flags < 0x1000 && flags & 0x3 != 0 {
                not_frames += 1;
                return;
            }
            *chains.entry(chain).or_insert(0) += 1;
            let t = e.time as f64 / tpm;
            let start = *window_start.get_or_insert(t);
            if main_chain == 0 {
                main_chain = chain;
            }
            // Every 2 s: the swap chain with the most presents becomes the one that counts.
            if t - start >= 2000.0 {
                if let Some((&busiest, _)) = chains.iter().max_by_key(|(_, n)| **n) {
                    if busiest != main_chain {
                        main_chain = busiest;
                        prev_dxgi = None;
                    }
                }
                if chains.len() > 1 && counted % 600 < 2 {
                    log(&format!("own reader: {} swap chains, counting the busiest", chains.len()));
                }
                chains.clear();
                window_start = Some(t);
            }
            if chain != main_chain {
                return;
            }
            let t = e.time as f64 / tpm;
            let sync = e.data.get(12..16).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
            *syncs.entry(sync).or_insert(0) += 1;
            let s0 = *sync_start.get_or_insert(t);
            if t - s0 >= 2000.0 {
                let total: u32 = syncs.values().sum();
                let mut kinds: Vec<(u32, u32)> = syncs.iter().map(|(k, v)| (*k, *v)).collect();
                kinds.sort();
                // Two values, each 35 to 65 % of the presents: count the first one only.
                let split = (total >= 40 && kinds.len() == 2 && kinds.iter().all(|(_, n)| (0.35..=0.65).contains(&(*n as f64 / total as f64)))).then(|| kinds[0].0);
                // Once seen, kept: off only when one kind is (nearly) gone for three windows in a
                // row, not after one odd stretch (a menu, a loading screen).
                let split = match (sync_only, split) {
                    (Some(k), None) => {
                        let share = syncs.get(&k).copied().unwrap_or(0) as f64 / total.max(1) as f64;
                        let lopsided = total >= 40 && !(0.2..=0.8).contains(&share);
                        sync_misses = if lopsided { sync_misses + 1 } else { 0 };
                        if sync_misses >= 3 { None } else { Some(k) }
                    }
                    (_, s) => {
                        sync_misses = 0;
                        s
                    }
                };
                if split.is_some() {
                    doubled = true;
                }
                if split != sync_only {
                    sync_only = split;
                    prev_dxgi = None;
                    log(&format!("own reader: sync intervals {kinds:?}: {}", if split.is_some() { "two presents per frame, counting one kind" } else { "counting every present" }));
                } else if sync_logs % 30 == 0 {
                    log(&format!("own reader: sync intervals {kinds:?}"));
                }
                sync_logs += 1;
                syncs.clear();
                sync_start = Some(t);
            }
            if let Some(only) = sync_only {
                if sync != only {
                    return;
                }
            }
            let gap = last_present.map(|l| t - l);
            last_present = Some(t);
            if let Some(g) = gap {
                gaps += 1;
                if g < 2.0 {
                    close += 1;
                } else if g >= 4.0 {
                    apart += 1;
                }
                if gaps >= 200 {
                    let (c, a) = (close as f64 / gaps as f64, apart as f64 / gaps as f64);
                    let now = if pairs { c >= 0.2 && a >= 0.2 } else { c >= 0.35 && a >= 0.35 };
                    if now != pairs {
                        pairs = now;
                        log(&format!("own reader: {}", if pairs { "presents come in pairs (each frame presented twice): counting frames" } else { "presents no longer in pairs: counting each" }));
                    }
                    (close, apart, gaps) = (0, 0, 0);
                }
                if pairs && g < 2.0 && sync_only.is_none() {
                    return;
                }
            }
        }
        let dxgi = e.provider == DXGI && e.id == DXGI_PRESENT;
        let kernel = e.provider == DXGKRNL && e.id == KERNEL_PRESENT;
        let t = e.time as f64 / tpm;
        if dxgi {
            n_dxgi += 1;
        } else if kernel {
            n_kernel += 1;
        }
        let start = *rates_start.get_or_insert(t);
        if t - start >= 2000.0 {
            if n_dxgi >= 20 {
                // Clearly fewer (under 70 %): the kernel counts; back to DXGI at 85 % or more.
                let k = n_kernel as f64 / n_dxgi as f64;
                let want = if kernel_frames { k < 0.85 } else { n_kernel > 0 && k < 0.7 };
                // Both rates in overlay.log at the start and then once a minute.
                if rate_logs % 30 == 0 && want == kernel_frames {
                    log(&format!("own reader: DXGI {:.0} presents/s, graphics kernel {:.0}/s", n_dxgi as f64 * 1000.0 / (t - start), n_kernel as f64 * 1000.0 / (t - start)));
                }
                rate_logs += 1;
                if want != kernel_frames {
                    kernel_frames = want;
                    prev_kernel = None;
                    prev_dxgi = None;
                    log(&format!("own reader: DXGI {:.0} presents/s, graphics kernel {:.0}/s: counting {}", n_dxgi as f64 * 1000.0 / (t - start), n_kernel as f64 * 1000.0 / (t - start), if want { "the kernel's (presents that reached the screen)" } else { "DXGI's" }));
                }
            }
            (n_dxgi, n_kernel) = (0, 0);
            rates_start = Some(t);
        }
        // The kernel's count for programs that don't present through DXGI, or that present
        // more often through DXGI than they show.
        let use_kernel = kernel && (kernel_frames || last_dxgi.map_or(true, |l| l.elapsed().as_secs() >= 2));
        if dxgi && kernel_frames {
            last_dxgi = Some(Instant::now());
            inner.lock().unwrap().api = Some("DirectX".into());
            return;
        }
        if !dxgi && !use_kernel {
            return;
        }
        if kernel && use_kernel && doubled && !kernel_frames {
            kernel_odd = !kernel_odd;
            if kernel_odd {
                return;
            }
        }
        let prev = if dxgi { &mut prev_dxgi } else { &mut prev_kernel };
        let mut i = inner.lock().unwrap();
        if kernel && kernel_frames {
            i.api = Some("DirectX".into());
        }
        if let Some(p) = *prev {
            let ms = (t - p) as f32;
            if ms > 0.0 && ms < 1000.0 {
                i.frames.push_back(Frame { t, ms });
                if i.frames.len() > 20_000 {
                    i.frames.pop_front();
                }
            }
        }
        *prev = Some(t);
        i.last = Some(Instant::now());
        // Now and then in overlay.log: what the reader sees.
        counted += 1;
        if counted % 600 == 1 {
            let span = i.frames.back().map_or(0.0, |b| b.t) - i.frames.iter().rev().nth(59).map_or(0.0, |f| f.t);
            let fps = if span > 0.0 { 59_000.0 / span } else { 0.0 };
            log(&format!("own reader: {counted} frames of {pid} ({}), about {fps:.1} FPS over the last 60; {not_frames} presents that drew nothing left out (Present flags seen: {flag_counts:?})", if dxgi { "DXGI" } else { "graphics kernel" }));
        }
        if dxgi {
            last_dxgi = Some(Instant::now());
            i.api = Some("DirectX".into());
        } else if last_dxgi.is_none() && !kernel_frames {
            i.api = None;
        }
    });
    Session::start(ETW_SESSION, &[(DXGI, 4, u64::MAX), (DXGKRNL, 4, KERNEL_KEYWORDS)], callback)
}

/// What the game's presents look like, in overlay.log (for games that present more often than they
/// draw): which threads present, the time between presents and inside each, the order of threads,
/// and the first events' raw data. Once a minute, with developer logs on.
#[cfg(windows)]
#[derive(Default)]
struct Diag {
    start: Option<f64>,
    dx_tid: HashMap<u32, u32>,
    k_tid: HashMap<u32, u32>,
    /// Between DXGI presents: <0.5, 0.5-1, 1-2, 2-4, 4-6, 6-9, 9-15, >15 ms.
    gaps: [u32; 8],
    /// Inside a DXGI present (start to end): same buckets.
    inside: [u32; 8],
    /// DXGI present start to the next kernel present: same buckets.
    to_kernel: [u32; 8],
    last_dx: Option<f64>,
    waiting_kernel: Option<f64>,
    open: HashMap<u32, f64>,
    order: Vec<u32>,
    raw: u8,
    reports: u32,
}

#[cfg(windows)]
impl Diag {
    fn bucket(ms: f64) -> usize {
        [0.5, 1.0, 2.0, 4.0, 6.0, 9.0, 15.0].iter().position(|&b| ms < b).unwrap_or(7)
    }

    fn see(&mut self, e: &super::etw::Event, tpm: f64) {
        use super::etw::{DXGI, DXGKRNL};
        let t = e.time as f64 / tpm;
        let dx_start = e.provider == DXGI && e.id == DXGI_PRESENT && e.opcode == 1;
        let dx_end = e.provider == DXGI && e.id == DXGI_PRESENT_END && e.opcode == 2;
        let kernel = e.provider == DXGKRNL && e.id == KERNEL_PRESENT && e.opcode == 1;
        if !(dx_start || dx_end || kernel) {
            return;
        }
        if self.raw < 4 && (dx_start || kernel) {
            self.raw += 1;
            let hex: String = e.data.iter().take(48).map(|b| format!("{b:02x}")).collect();
            log(&format!("frames test: {} event, thread {}, {} bytes: {hex}", if kernel { "kernel present" } else { "DXGI present" }, e.tid, e.data.len()));
        }
        let start = *self.start.get_or_insert(t);
        if dx_start {
            *self.dx_tid.entry(e.tid).or_insert(0) += 1;
            if let Some(l) = self.last_dx {
                self.gaps[Self::bucket(t - l)] += 1;
            }
            self.last_dx = Some(t);
            self.open.insert(e.tid, t);
            self.waiting_kernel = Some(t);
            if self.order.len() < 16 {
                self.order.push(e.tid);
            }
        } else if dx_end {
            if let Some(s0) = self.open.remove(&e.tid) {
                self.inside[Self::bucket(t - s0)] += 1;
            }
        } else {
            *self.k_tid.entry(e.tid).or_insert(0) += 1;
            if let Some(s0) = self.waiting_kernel.take() {
                self.to_kernel[Self::bucket(t - s0)] += 1;
            }
        }
        let every = 60_000.0;
        if t - start >= every {
            let secs = (t - start) / 1000.0;
            let per_s = |m: &HashMap<u32, u32>| m.iter().map(|(k, v)| format!("{k}: {:.0}/s", *v as f64 / secs)).collect::<Vec<_>>().join(", ");
            log(&format!(
                "frames test: DXGI presents by thread [{}]; kernel presents by thread [{}]; order {:?}; between presents {:?}; inside a present {:?}; present to kernel {:?} (buckets <0.5, <1, <2, <4, <6, <9, <15, more ms)",
                per_s(&self.dx_tid),
                per_s(&self.k_tid),
                self.order,
                self.gaps,
                self.inside,
                self.to_kernel
            ));
            let (raw, reports) = (self.raw, self.reports + 1);
            *self = Diag { raw, reports, ..Default::default() };
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
        }
    }
}

/// Runs PresentMon once to end a trace session by name, and waits for it.
fn end_session(exe: &std::path::Path, name: &str) {
    let mut cmd = Command::new(exe);
    cmd.args(["--terminate_existing_session", "--session_name", name]).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Ok(mut c) = cmd.spawn() {
        let started = Instant::now();
        while started.elapsed().as_secs() < 3 {
            if !matches!(c.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = c.kill();
    }
}

/// A PresentMon left behind by an earlier Revka (it closed without stopping it) keeps its trace
/// session busy: stop those copies and their sessions.
fn clean_up_leftovers(exe: &std::path::Path) {
    let refresh = sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::Always));
    let Ok(sys) = sysinfo::System::new_with_specifics(refresh) else { return };
    let mut stopped = 0;
    for p in sys.processes().values() {
        if p.exe().is_some_and(|e| e == exe) && p.kill() {
            stopped += 1;
        }
    }
    if stopped > 0 {
        log(&format!("stopped {stopped} PresentMon left from before"));
    }
    for name in [SESSION, "RevkaRustPresentMon"] {
        end_session(exe, name);
    }
}
