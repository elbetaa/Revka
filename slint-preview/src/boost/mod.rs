//! Game Boost: notices a game starting, makes temporary changes for it, and puts everything back when
//! it closes. The undo information is saved to disk as it goes, so a crash or power cut can't leave
//! the PC boosted: the next start of Revka undoes it.

pub mod advisor;
pub mod config;
pub mod detect;
pub mod win;

use advisor::{Fix, Report, Sample};
use config::BoostConf;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The game being boosted, for the overlay's FPS (0 = none).
pub static GAME_PID: AtomicU32 = AtomicU32::new(0);
/// The game's install folder (lower case, ending in a backslash) while a game runs: its other
/// programs, like the one a "start_protected_game" opens, count as the game.
pub static GAME_FOLDER: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn game_folder() -> String {
    GAME_FOLDER.lock().unwrap().clone()
}
/// The game being played has the overlay turned off in its own settings.
pub static OVERLAY_OFF: AtomicBool = AtomicBool::new(false);

/// Everything to undo, saved while a game runs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Undo {
    pid: u32,
    priority: Option<u32>,
    plan: Option<String>,
    created_plan: Option<String>,
    cpu_sets: bool,
    notifications: bool,
    toasts: Option<u32>,
    global_toasts: Option<u32>,
    onedrive: Option<String>,
    update_paused: bool,
    update_stopped: bool,
    search_stopped: bool,
    paused: Vec<u32>,
    closed: Vec<String>,
}

fn undo_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("HOME")).map(std::path::PathBuf::from).unwrap_or_default();
    base.join("Revka").join("boost-session-rust.json")
}

/// The game now playing, for the page.
#[derive(Clone, Debug, Default)]
pub struct Playing {
    pub name: String,
    pub exe: String,
    pub pid: u32,
    pub since: Option<Instant>,
}

/// What the page shows; filled by the boost thread.
#[derive(Clone, Debug, Default)]
pub struct Live {
    pub playing: Option<Playing>,
    pub active: Vec<String>,
    pub report: Report,
    pub last: Sample,
    pub frame_ms: Vec<f32>,
    pub fps: Option<f32>,
    pub low1: Option<f32>,
    pub frame: Option<f32>,
    pub tune: String,
    pub library: usize,
    pub message: String,
    pub fast_cores: bool,
    pub gpus: usize,
}

pub enum Cmd {
    Fix(Fix),
    /// Leave the game alone for the rest of this session.
    StopBoost,
}

pub struct Handle {
    pub live: Arc<Mutex<Live>>,
    pub tx: Sender<Cmd>,
    /// Set when auto-tune saved something to the settings.
    pub changed: Arc<AtomicBool>,
}

pub struct Inputs {
    pub conf: Arc<Mutex<BoostConf>>,
    pub stats: Arc<Mutex<crate::sensors::Stats>>,
    pub hw: Arc<Mutex<crate::hw::Snapshot>>,
}

pub fn start(inputs: Inputs) -> Handle {
    let live = Arc::new(Mutex::new(Live::default()));
    let changed = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let (live, changed) = (live.clone(), changed.clone());
        std::thread::spawn(move || Booster::new(inputs, live, changed, rx).run());
    }
    Handle { live, tx, changed }
}

enum Tune {
    Off,
    WarmUp(Instant),
    Measure { step: u8, from: Instant, scores: Vec<(f32, f32)> },
    Settle { step: u8, from: Instant },
    Done,
}

struct Booster {
    i: Inputs,
    live: Arc<Mutex<Live>>,
    changed: Arc<AtomicBool>,
    rx: Receiver<Cmd>,
    library: Vec<detect::LibraryGame>,
    library_at: Option<Instant>,
    session: Option<Playing>,
    undo: Undo,
    active: Vec<String>,
    candidate: (u32, u8),
    window: VecDeque<Sample>,
    procs: sysinfo::System,
    last_standby: Option<Instant>,
    tune: Tune,
    baseline: Option<f32>,
    results: Vec<String>,
    fast_sets: Vec<u32>,
    refresh: u32,
    vendor: String,
    /// The game being played is boosted (Game Boost on, and not turned off for this game).
    boost_on: bool,
}

fn score(scores: &[(f32, f32)]) -> Option<f32> {
    if scores.len() < 20 {
        return None;
    }
    let avg = scores.iter().map(|s| s.0).sum::<f32>() / scores.len() as f32;
    let low = scores.iter().map(|s| s.1).sum::<f32>() / scores.len() as f32;
    Some(avg * 0.5 + low * 0.5)
}

impl Booster {
    fn new(i: Inputs, live: Arc<Mutex<Live>>, changed: Arc<AtomicBool>, rx: Receiver<Cmd>) -> Self {
        let specs = crate::tweaks::win::specs();
        let vendor = specs.primary_gpu().map(|g| g.name.to_ascii_lowercase()).map(|n| if n.contains("nvidia") || n.contains("geforce") || n.contains("rtx") { "nvidia" } else if n.contains("intel") { "intel" } else { "amd" }).unwrap_or("amd").to_string();
        let gpus = specs.gpus.len();
        let refresh = crate::tweaks::win::displays().first().map(|d| d.hz).unwrap_or(60);
        let fast_sets = win::fast_core_sets();
        {
            let mut l = live.lock().unwrap();
            l.fast_cores = !fast_sets.is_empty();
            l.gpus = gpus;
        }
        Booster {
            i,
            live,
            changed,
            rx,
            library: Vec::new(),
            library_at: None,
            session: None,
            undo: Undo::default(),
            active: Vec::new(),
            candidate: (0, 0),
            window: VecDeque::new(),
            procs: sysinfo::System::new().expect("process list"),
            last_standby: None,
            tune: Tune::Off,
            baseline: None,
            results: Vec::new(),
            fast_sets,
            refresh,
            vendor,
            boost_on: false,
        }
    }

    fn run(mut self) {
        self.recover();
        loop {
            if self.library_at.is_none_or(|t| t.elapsed() > Duration::from_secs(600)) {
                self.library = detect::library();
                self.library_at = Some(Instant::now());
                self.live.lock().unwrap().library = self.library.len();
            }
            while let Ok(cmd) = self.rx.try_recv() {
                self.command(cmd);
            }
            self.step();
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    fn conf(&self) -> BoostConf {
        self.i.conf.lock().unwrap().clone()
    }

    fn save_undo(&self) {
        let p = undo_path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(t) = serde_json::to_string(&self.undo) {
            let _ = std::fs::write(p, t);
        }
    }

    /// A crash or power cut mid-game: put everything back now.
    fn recover(&mut self) {
        let Ok(t) = std::fs::read_to_string(undo_path()) else { return };
        if let Ok(u) = serde_json::from_str::<Undo>(&t) {
            undo_all(&u);
        }
        let _ = std::fs::remove_file(undo_path());
    }

    // ------------------------------------------------------------ Noticing games

    fn detect(&mut self) -> Option<Playing> {
        #[cfg(not(windows))]
        {
            // Off Windows, GAMEKIT_DEMO_GAME pretends this very process is a game.
            if std::env::var_os("GAMEKIT_DEMO_GAME").is_some() {
                return Some(Playing { name: "Demo Game".into(), exe: "/demo/game.exe".into(), pid: std::process::id(), since: Some(Instant::now()) });
            }
        }
        let (pid, full) = win::foreground()?;
        let exe = win::exe_path(pid)?;
        // Anti-cheat starters show a small window first; the game is the program they start.
        if detect::never_a_game(&exe) || detect::starter(&exe) {
            self.candidate = (0, 0);
            return None;
        }
        let profile = self.i.conf.lock().unwrap().games.get(&exe.to_ascii_lowercase()).cloned();
        if profile.as_ref().is_some_and(|g| g.ignored) {
            self.candidate = (0, 0);
            return None;
        }
        // Games added by hand count like launcher games.
        let entry = detect::in_library(&self.library, &exe)
            .cloned()
            .or_else(|| profile.filter(|g| g.added).map(|g| detect::LibraryGame { name: if g.name.is_empty() { detect::pretty_name(&exe) } else { g.name }, folder: String::new() }));
        // Drawing frames, by the FPS counter that's following the program in front.
        let drawing = crate::overlay::frames().is_some_and(|f| f.tracked() == Some(pid) && f.stats().is_some_and(|s| s.fps > 5.0));
        if entry.is_none() && !(full && drawing) {
            self.candidate = (0, 0);
            return None;
        }
        // Launcher games start at once; others must look like a game for two checks running.
        self.candidate = if self.candidate.0 == pid { (pid, self.candidate.1.saturating_add(1)) } else { (pid, 1) };
        if entry.is_none() && self.candidate.1 < 2 {
            return None;
        }
        let name = entry.map(|e| e.name).unwrap_or_else(|| detect::pretty_name(&exe));
        Some(Playing { name, exe, pid, since: Some(Instant::now()) })
    }

    fn step(&mut self) {
        if let Some(s) = &self.session {
            if !win::alive(s.pid) && std::env::var_os("GAMEKIT_DEMO_GAME").is_none() {
                self.end();
            }
        }
        if self.session.is_none() {
            if let Some(p) = self.detect() {
                self.begin(p);
            }
        }
        if self.session.is_some() {
            self.during();
        }
        self.publish();
    }

    // ------------------------------------------------------------ Starting and ending

    fn begin(&mut self, p: Playing) {
        let conf = self.conf();
        let key = p.exe.to_ascii_lowercase();
        let profile = conf.games.get(&key).cloned().unwrap_or_default();
        crate::devlog::log("game", &format!("{} started ({}, process {})", p.name, p.exe, p.pid));
        self.undo = Undo { pid: p.pid, ..Default::default() };
        self.active.clear();
        self.window.clear();
        GAME_PID.store(p.pid, Ordering::Relaxed);
        *GAME_FOLDER.lock().unwrap() = detect::in_library(&self.library, &p.exe).map(|g| g.folder.clone()).unwrap_or_else(|| {
            let mut d = std::path::Path::new(&p.exe).parent().map(|d| d.display().to_string().to_ascii_lowercase()).unwrap_or_default();
            if !d.is_empty() && !d.ends_with('\\') {
                d.push('\\');
            }
            d
        });
        OVERLAY_OFF.store(profile.overlay == Some(false), Ordering::Relaxed);
        self.save_undo();
        // Remembered for the "Your games" list.
        {
            let mut c = self.i.conf.lock().unwrap();
            let e = c.games.entry(key.clone()).or_default();
            if e.name.is_empty() || !e.added {
                e.name = p.name.clone();
            }
            e.last_played = Some(iso_utc(0));
            e.plays = e.plays.saturating_add(1);
            self.changed.store(true, Ordering::Relaxed);
        }
        let boost_on = conf.auto && profile.boost.unwrap_or(true);
        self.boost_on = boost_on;
        if boost_on {
            if profile.priority.unwrap_or(conf.priority) {
                self.raise_priority();
            }
            let battery = win::on_battery();
            if profile.power.unwrap_or(conf.power) && !(battery && conf.battery_keep_plan) {
                self.high_power();
            }
            if conf.no_throttling && win::no_power_throttling(p.pid) {
                self.active.push("No power throttling for the game".into());
            }
            if profile.fast_cores.unwrap_or(conf.fast_cores) && !self.fast_sets.is_empty() && win::set_cpu_sets(p.pid, &self.fast_sets) {
                self.undo.cpu_sets = true;
                self.active.push(format!("The game stays on the {} fast cores", self.fast_sets.len()));
            }
            if conf.trim {
                self.trim(p.pid);
            }
            if conf.standby {
                self.active.push(format!("Clearing standby memory when free RAM drops below {} MB", conf.standby_below_mb));
            }
            if conf.pause_search && win::service_running("WSearch") && win::service("WSearch", false) {
                self.undo.search_stopped = true;
                self.active.push("Windows Search indexing paused".into());
            }
        }
        if profile.focus.unwrap_or(conf.focus) {
            self.focus(&conf);
        }
        if profile.apps.unwrap_or(true) {
            self.apps(&conf, p.pid);
        }
        // The fast graphics card takes effect the next time the game starts.
        if conf.fast_gpu && self.live.lock().unwrap().gpus > 1 && !profile.gpu_set {
            win::set_fast_gpu(&p.exe, true);
            let mut c = self.i.conf.lock().unwrap();
            let e = c.games.entry(key.clone()).or_default();
            e.gpu_set = true;
            e.name = p.name.clone();
            self.changed.store(true, Ordering::Relaxed);
        }
        self.save_undo();
        let tune = boost_on && conf.auto_tune && profile.tuned.is_none();
        self.tune = if tune { Tune::WarmUp(Instant::now()) } else { Tune::Off };
        self.baseline = None;
        self.results.clear();
        if tune {
            self.live.lock().unwrap().tune = format!("Auto-tune: letting {} warm up…", p.name);
        }
        self.session = Some(p);
    }

    fn end(&mut self) {
        crate::devlog::log("game", &format!("game ended; Game Boost undid: {}", if self.active.is_empty() { "nothing".to_string() } else { self.active.join(", ") }));
        undo_all(&self.undo);
        let _ = std::fs::remove_file(undo_path());
        self.undo = Undo::default();
        self.session = None;
        self.active.clear();
        self.window.clear();
        GAME_PID.store(0, Ordering::Relaxed);
        GAME_FOLDER.lock().unwrap().clear();
        OVERLAY_OFF.store(false, Ordering::Relaxed);
        self.live.lock().unwrap().message.clear();
        if !matches!(self.tune, Tune::Off | Tune::Done) {
            self.live.lock().unwrap().tune = "Auto-tune stopped when the game closed; it tries again next time.".into();
        }
        self.tune = Tune::Off;
    }

    // ------------------------------------------------------------ The boosts

    fn note(&mut self, what: &str) {
        if !self.active.iter().any(|a| a == what) {
            self.active.push(what.to_string());
        }
    }

    fn raise_priority(&mut self) -> bool {
        let Some(s) = self.session_pid() else { return false };
        match win::raise_priority(s) {
            Some(before) => {
                self.undo.priority.get_or_insert(before);
                self.note("Game priority raised to High");
                self.save_undo();
                true
            }
            None => win::is_high_priority(s),
        }
    }

    fn high_power(&mut self) -> bool {
        use crate::tweaks::win::{ensure_high_performance, is_high_performance, plans, set_plan};
        let list = plans();
        let Some(active) = list.iter().find(|p| p.active) else { return false };
        if is_high_performance(active) {
            return true;
        }
        let Some((id, created)) = ensure_high_performance() else { return false };
        if set_plan(&id) {
            self.undo.plan.get_or_insert(active.id.clone());
            if created {
                self.undo.created_plan = Some(id);
            }
            self.note("High performance power plan");
            self.save_undo();
            return true;
        }
        false
    }

    fn trim(&mut self, game: u32) {
        let mut apps = crate::tools::memory::Apps::new();
        let _ = apps.top(1);
        let pids = apps.user_pids(&[game]);
        let n = pids.iter().filter(|p| crate::tools::memory::trim(**p)).count();
        self.active.push(format!("Trimmed the memory of {n} background apps"));
    }

    fn focus(&mut self, conf: &BoostConf) {
        use crate::tweaks::reg::{self, Hive, Value};
        const PUSH: &str = r"Software\Microsoft\Windows\CurrentVersion\PushNotifications";
        const NOTIFY: &str = r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";
        const UX: &str = r"SOFTWARE\Microsoft\WindowsUpdate\UX\Settings";
        if conf.notifications {
            self.undo.toasts = reg::read(Hive::CurrentUser, PUSH, "ToastEnabled").and_then(|v| v.as_number()).map(|v| v as u32);
            self.undo.global_toasts = reg::read(Hive::CurrentUser, NOTIFY, "NOC_GLOBAL_SETTING_TOASTS_ENABLED").and_then(|v| v.as_number()).map(|v| v as u32);
            if reg::write(Hive::CurrentUser, PUSH, "ToastEnabled", &Value::Dword(0)).is_ok() {
                let _ = reg::write(Hive::CurrentUser, NOTIFY, "NOC_GLOBAL_SETTING_TOASTS_ENABLED", &Value::Dword(0));
                self.undo.notifications = true;
                self.active.push("Notifications off".into());
            }
        }
        if conf.onedrive {
            if let Some(path) = process_path("OneDrive", &mut self.procs) {
                let _ = std::process::Command::new(&path).arg("/shutdown").spawn();
                self.undo.onedrive = Some(path);
                self.active.push("OneDrive paused".into());
            }
        }
        if conf.windows_update {
            if reg::read(Hive::LocalMachine, UX, "PauseUpdatesExpiryTime").is_none() {
                // The pause ends on its own after a day, even if Revka never gets to undo it.
                let (now, later) = (iso_utc(0), iso_utc(86_400));
                let ok = reg::write(Hive::LocalMachine, UX, "PauseUpdatesStartTime", &Value::Str(now.clone())).is_ok();
                if ok {
                    let _ = reg::write(Hive::LocalMachine, UX, "PauseUpdatesExpiryTime", &Value::Str(later.clone()));
                    let _ = reg::write(Hive::LocalMachine, UX, "PauseQualityUpdatesStartTime", &Value::Str(now));
                    let _ = reg::write(Hive::LocalMachine, UX, "PauseQualityUpdatesEndTime", &Value::Str(later));
                    self.undo.update_paused = true;
                }
            }
            // Stopping the service ends a download already running.
            if win::service_running("wuauserv") && win::service("wuauserv", false) {
                self.undo.update_stopped = true;
            }
            if self.undo.update_paused || self.undo.update_stopped {
                self.active.push("Windows Update paused".into());
            }
        }
    }

    fn apps(&mut self, conf: &BoostConf, game: u32) {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
        if conf.apps.is_empty() {
            return;
        }
        self.procs.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet));
        for rule in &conf.apps {
            let mut n = 0;
            let mut close: Vec<u32> = Vec::new();
            for (pid, p) in self.procs.processes() {
                let pid = pid.as_u32();
                let name = p.name().to_string_lossy().trim_end_matches(".exe").to_string();
                if !name.eq_ignore_ascii_case(&rule.name) || pid == game || pid == std::process::id() {
                    continue;
                }
                if rule.pause {
                    if win::suspend(pid) {
                        self.undo.paused.push(pid);
                        n += 1;
                    }
                } else {
                    if let Some(exe) = p.exe() {
                        let e = exe.display().to_string();
                        if !self.undo.closed.contains(&e) {
                            self.undo.closed.push(e);
                        }
                    }
                    close.push(pid);
                    n += 1;
                }
            }
            for pid in close {
                std::thread::spawn(move || crate::tools::memory::end(pid));
            }
            if n > 0 {
                self.active.push(format!("{} {}", rule.name, if rule.pause { "paused" } else { "closed" }));
            }
        }
        self.save_undo();
    }

    fn session_pid(&self) -> Option<u32> {
        self.session.as_ref().map(|s| s.pid).or((self.undo.pid != 0).then_some(self.undo.pid))
    }

    // ------------------------------------------------------------ While playing

    fn during(&mut self) {
        let conf = self.conf();
        let frames = crate::overlay::frames().and_then(|f| f.stats());
        let st = self.i.stats.lock().unwrap().clone();
        let hw = self.i.hw.lock().unwrap().clone();
        let mem = crate::tools::memory::read();
        let mb = |b: u64| b as f32 / 1_048_576.0;
        let sample = Sample {
            fps: frames.as_ref().map(|f| f.fps),
            low1: frames.as_ref().map(|f| f.low1),
            gpu: st.gpu_load,
            cpu: st.cpu_load,
            cpu_max_core: st.cpu_max_core,
            vram_pct: match (st.vram_used_gb, st.vram_total_gb) {
                (Some(u), Some(t)) if t > 0.0 => Some((u / t * 100.0) as f32),
                _ => None,
            },
            ram_pct: mem.used_percent(),
            ram_free_mb: mb(mem.free),
            standby_mb: mb(mem.standby),
            cpu_c: hw.cpu_c,
            gpu_c: st.gpu_temp.map(|t| t as f32).or(hw.gpu_c),
        };
        self.window.push_back(sample.clone());
        while self.window.len() > 15 {
            self.window.pop_front();
        }
        // Clear standby memory when free RAM runs low (at most once a minute).
        if self.boost_on && conf.standby && mem.detailed {
            let below = conf.standby_below_mb as f32;
            if sample.ram_free_mb < below && sample.standby_mb > below && self.last_standby.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
                crate::tools::memory::clear_standby();
                self.last_standby = Some(Instant::now());
            }
        }
        // Some games set their own priority back to Normal after starting: raise it again.
        if self.boost_on && self.undo.priority.is_some() {
            if let Some(pid) = self.session_pid() {
                if !win::is_high_priority(pid) {
                    win::raise_priority(pid);
                }
            }
        }
        self.tune_step(&conf, frames.as_ref().map(|f| (f.fps, f.low1)));
        // Background programs using a lot.
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
        self.procs.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cpu().with_memory());
        let cores = self.procs.cpus().len().max(1) as f32;
        let game = self.session_pid().unwrap_or(0);
        let mut hogs: Vec<(u32, String, f32, u64)> = self
            .procs
            .processes()
            .iter()
            .filter(|(pid, _)| pid.as_u32() != game && pid.as_u32() > 4)
            .map(|(pid, p)| (pid.as_u32(), p.name().to_string_lossy().trim_end_matches(".exe").to_string(), p.cpu_usage() / cores, p.memory()))
            .filter(|(_, n, c, m)| !advisor::keep(n) && (*c >= 4.0 || *m >= 1_200 * 1_048_576))
            .collect();
        hogs.sort_by(|a, b| (b.2 * 50.0 + b.3 as f32 / 1_048_576.0).partial_cmp(&(a.2 * 50.0 + a.3 as f32 / 1_048_576.0)).unwrap());
        let high_priority = win::is_high_priority(game);
        let high_power = crate::tweaks::win::plans().iter().find(|p| p.active).is_some_and(crate::tweaks::win::is_high_performance);
        let window: Vec<Sample> = self.window.iter().cloned().collect();
        let report = advisor::analyze(&window, &hogs, self.refresh, &self.vendor, high_priority, high_power, win::on_battery());
        let mut l = self.live.lock().unwrap();
        l.report = report;
        l.last = sample;
        l.fps = frames.as_ref().map(|f| f.fps);
        l.low1 = frames.as_ref().map(|f| f.low1);
        l.frame = frames.as_ref().map(|f| f.frame_ms);
        l.frame_ms = frames.map(|f| f.recent).unwrap_or_default();
    }

    // ------------------------------------------------------------ Auto-tune

    /// One minute to warm up, then 45 s measured as it is, then each boost that isn't on yet tried
    /// for 45 s (after 8 s to settle). A boost is kept for the game only if FPS and 1% lows together
    /// rise by 4% or more.
    fn tune_step(&mut self, conf: &BoostConf, reading: Option<(f32, f32)>) {
        const WARM: u64 = 60;
        const WINDOW: u64 = 45;
        const SETTLE: u64 = 8;
        let Some(p) = self.session.clone() else { return };
        let status = |s: String, live: &Arc<Mutex<Live>>| live.lock().unwrap().tune = s;
        let high_power_now = || crate::tweaks::win::plans().iter().find(|p| p.active).is_some_and(crate::tweaks::win::is_high_performance);
        match &mut self.tune {
            Tune::Off | Tune::Done => {}
            Tune::WarmUp(t) => {
                if t.elapsed().as_secs() >= WARM {
                    if crate::overlay::frames().is_none_or(|f| f.exe.is_none()) {
                        status("Auto-tune needs the FPS counter (PresentMon isn't next to Revka).".into(), &self.live);
                        self.tune = Tune::Done;
                        return;
                    }
                    status(format!("Auto-tune: measuring {}…", p.name), &self.live);
                    self.tune = Tune::Measure { step: 0, from: Instant::now(), scores: Vec::new() };
                }
            }
            Tune::Settle { step, from } => {
                if from.elapsed().as_secs() >= SETTLE {
                    self.tune = Tune::Measure { step: *step, from: Instant::now(), scores: Vec::new() };
                }
            }
            Tune::Measure { step, from, scores } => {
                if let Some(r) = reading {
                    if r.0 > 0.0 {
                        scores.push(r);
                    }
                }
                if from.elapsed().as_secs() < WINDOW {
                    return;
                }
                let step = *step;
                let got = score(scores);
                let key = p.exe.to_ascii_lowercase();
                if step == 0 {
                    let Some(b) = got else {
                        status("Auto-tune couldn't read FPS for this game; it tries again next time.".into(), &self.live);
                        self.tune = Tune::Done;
                        return;
                    };
                    self.baseline = Some(b);
                } else {
                    let best = self.baseline.unwrap_or(0.0);
                    let kept = got.is_some_and(|g| g >= best * 1.04);
                    let what = if step == 1 { "High priority" } else { "High performance power plan" };
                    self.results.push(match got {
                        None => format!("{what}: no reading"),
                        Some(g) if kept => format!("{what} kept (+{:.0}%)", (g / best - 1.0) * 100.0),
                        Some(_) => format!("{what} left off (no clear gain)"),
                    });
                    if kept {
                        self.baseline = got;
                    }
                    let mut c = self.i.conf.lock().unwrap();
                    let e = c.games.entry(key.clone()).or_default();
                    e.name = p.name.clone();
                    if step == 1 {
                        e.priority = Some(kept);
                    } else {
                        e.power = Some(kept);
                    }
                    drop(c);
                    // Not kept: put it back for the rest of the session.
                    if !kept && step == 1 {
                        if let Some(prev) = self.undo.priority.take() {
                            win::set_priority(p.pid, prev);
                            self.active.retain(|a| !a.starts_with("Game priority"));
                        }
                    }
                    if !kept && step == 2 {
                        if let Some(plan) = self.undo.plan.take() {
                            crate::tweaks::win::set_plan(&plan);
                            self.active.retain(|a| !a.starts_with("High performance"));
                        }
                    }
                }
                // The next thing to try.
                let boosting = conf.auto;
                let next = if step < 1 && !(boosting && conf.games.get(&key).and_then(|g| g.priority).unwrap_or(conf.priority)) && !win::is_high_priority(p.pid) {
                    Some(1)
                } else if step < 2 && !high_power_now() && !win::on_battery() {
                    Some(2)
                } else {
                    None
                };
                match next {
                    Some(1) => {
                        status("Auto-tune: trying high priority for the game…".into(), &self.live);
                        self.raise_priority();
                        self.tune = Tune::Settle { step: 1, from: Instant::now() };
                    }
                    Some(_) => {
                        status("Auto-tune: trying the High performance power plan…".into(), &self.live);
                        self.high_power();
                        self.tune = Tune::Settle { step: 2, from: Instant::now() };
                    }
                    None => {
                        let summary = if self.results.is_empty() { "Everything Game Boost can try was already on.".to_string() } else { self.results.join(" · ") };
                        let mut c = self.i.conf.lock().unwrap();
                        let e = c.games.entry(key).or_default();
                        e.name = p.name.clone();
                        e.tuned = Some(summary.clone());
                        e.tuned_at = Some(iso_utc(0));
                        drop(c);
                        self.changed.store(true, Ordering::Relaxed);
                        status(format!("Auto-tune for {}: {summary}", p.name), &self.live);
                        self.tune = Tune::Done;
                    }
                }
                self.save_undo();
            }
        }
    }

    // ------------------------------------------------------------ Buttons

    fn command(&mut self, cmd: Cmd) {
        let msg = match cmd {
            Cmd::StopBoost => {
                if self.session.is_some() {
                    undo_all(&self.undo);
                    let pid = self.undo.pid;
                    self.undo = Undo { pid, ..Default::default() };
                    self.save_undo();
                    self.active.clear();
                    "Everything Game Boost changed is put back for this game.".to_string()
                } else {
                    String::new()
                }
            }
            Cmd::Fix(f) => match f {
                Fix::RaisePriority => {
                    if self.raise_priority() { "Game priority raised to High.".into() } else { "Windows didn't allow it (some anti-cheat games refuse).".into() }
                }
                Fix::HighPower => {
                    if self.high_power() { "Switched to high performance for this game.".into() } else { "Windows didn't switch the power plan.".into() }
                }
                Fix::TrimBackground => {
                    let game = self.session_pid().unwrap_or(0);
                    self.trim(game);
                    self.active.last().cloned().unwrap_or_default()
                }
                Fix::ClearStandby => crate::tools::memory::clear_standby(),
                Fix::EndApp(pid, name) => {
                    std::thread::spawn(move || crate::tools::memory::end(pid));
                    format!("Closing {name}…")
                }
                Fix::None => String::new(),
            },
        };
        self.live.lock().unwrap().message = msg;
        self.publish();
    }

    fn publish(&self) {
        let mut l = self.live.lock().unwrap();
        l.playing = self.session.clone();
        l.active = self.active.clone();
        if self.session.is_none() {
            l.report = Report::default();
            l.fps = None;
            l.low1 = None;
            l.frame = None;
            l.frame_ms.clear();
        }
    }
}

fn process_path(name: &str, procs: &mut sysinfo::System) -> Option<String> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
    procs.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet));
    procs.processes().values().find(|p| p.name().to_string_lossy().trim_end_matches(".exe").eq_ignore_ascii_case(name)).and_then(|p| p.exe().map(|e| e.display().to_string()))
}

/// Puts back everything in the undo record.
fn undo_all(u: &Undo) {
    use crate::tweaks::reg::{self, Hive, Value};
    if let Some(prev) = u.priority {
        win::set_priority(u.pid, prev);
    }
    if u.cpu_sets {
        win::set_cpu_sets(u.pid, &[]);
    }
    if let Some(plan) = &u.plan {
        crate::tweaks::win::set_plan(plan);
    }
    if let Some(made) = &u.created_plan {
        crate::tweaks::win::delete_plan(made);
    }
    if u.notifications {
        let put = |path: &str, name: &str, old: Option<u32>| match old {
            Some(v) => {
                let _ = reg::write(Hive::CurrentUser, path, name, &Value::Dword(v));
            }
            None => {
                let _ = reg::delete(Hive::CurrentUser, path, name);
            }
        };
        put(r"Software\Microsoft\Windows\CurrentVersion\PushNotifications", "ToastEnabled", u.toasts);
        put(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings", "NOC_GLOBAL_SETTING_TOASTS_ENABLED", u.global_toasts);
    }
    if let Some(path) = &u.onedrive {
        let _ = std::process::Command::new(path).arg("/background").spawn();
    }
    if u.update_paused {
        for n in ["PauseUpdatesStartTime", "PauseUpdatesExpiryTime", "PauseQualityUpdatesStartTime", "PauseQualityUpdatesEndTime"] {
            let _ = reg::delete(Hive::LocalMachine, r"SOFTWARE\Microsoft\WindowsUpdate\UX\Settings", n);
        }
    }
    if u.update_stopped {
        win::service("wuauserv", true);
    }
    if u.search_stopped {
        win::service("WSearch", true);
    }
    for pid in &u.paused {
        win::resume(*pid);
    }
    for exe in &u.closed {
        let running = sysinfo::System::new_with_specifics(sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::Always)))
            .map(|s| s.processes().values().any(|p| p.exe().is_some_and(|e| e.display().to_string().eq_ignore_ascii_case(exe))))
            .unwrap_or(false);
        if !running {
            let _ = std::process::Command::new(exe).spawn();
        }
    }
}

/// Now plus some seconds, as "2026-12-20T01:22:00Z".
pub(crate) fn iso_utc(plus: u64) -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) + plus;
    let days = (t / 86_400) as i64;
    let secs = t % 86_400;
    // Civil date from days since 1970 (Howard Hinnant's method).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs / 60 % 60, secs % 60)
}
