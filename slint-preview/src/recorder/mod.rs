//! Instant replay: while Game Boost sees a game, the screen and the PC's sound are recorded into
//! short files in a cache folder the user chooses; a key saves the last seconds as one clip in a
//! save folder they choose. Nothing runs outside games.
//!
//! The capture, conversion and encoding run on the graphics card (Windows' game capture, the
//! video processor and the card's hardware encoder through Media Foundation), after SnapForge's
//! recorder (MIT, by Zheer Khalid).

#[cfg(windows)]
mod win;
#[cfg(windows)]
mod sound;
#[cfg(windows)]
mod memfile;
#[cfg(windows)]
mod compress;
#[cfg(windows)]
mod player;
pub mod library;
pub mod quality;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The replay settings (saved with the others).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReplayConf {
    pub enabled: bool,
    /// How many seconds a clip keeps.
    pub seconds: u32,
    pub fps: u32,
    /// 0 high, 1 medium, 2 low.
    pub quality: u32,
    /// The PC's sound in clips.
    pub audio: bool,
    /// Where the recording is kept while you play (empty: Revka's own folder).
    pub cache_dir: String,
    /// Keep the recording in memory (RAM) instead of the cache folder: nothing written to the disk
    /// until a clip is saved, at the cost of RAM for the clip length.
    pub cache_in_memory: bool,
    /// Where clips are saved (empty: Videos\Revka).
    pub save_dir: String,
    /// Index into HOTKEYS (the first version's choice; used until a key is recorded).
    pub hotkey: u32,
    /// The recorded save key: modifiers (1 Alt, 2 Ctrl, 4 Shift, 8 Windows), virtual key and its name.
    /// key_vk 0: not recorded yet.
    pub key_mods: u32,
    pub key_vk: u32,
    pub key_label: String,
    /// Quality: 0 Low, 1 Standard, 2 High, 3 Custom (then height, fps and mbps).
    pub preset: u32,
    /// Custom height (0: the screen's own).
    pub height: u32,
    /// Custom bitrate in Mbps.
    pub mbps: u32,
    /// Encode on the processor instead of the graphics card.
    pub cpu_encoder: bool,
    /// The graphics card to use, by name ("" = the one the game runs on).
    pub adapter: String,
    /// 0 H.264, 1 H.265, 2 AV1.
    pub codec: u32,
    /// Constant frame rate (repeats frames); off = only the frames the game drew.
    pub cfr: bool,
    /// Sound: 0 everything you hear, 1 the apps chosen in `sources`.
    pub sound_mode: u32,
    /// The sound sources and their volumes: "all" (everything you hear), "game", "mic",
    /// "discord", or an app by its program name.
    pub sources: Vec<SoundSource>,
    /// Each source on its own track too (track 1 stays the mix, so every player sounds right).
    pub separate_tracks: bool,
    /// The microphone's Windows id ("" = the default one).
    pub mic_device: String,
    /// The microphone only while a key is held.
    pub ptt: bool,
    pub ptt_mods: u32,
    pub ptt_vk: u32,
    pub ptt_label: String,
    /// A microphone that only sounds in one ear: both channels get it.
    pub mic_mono: bool,
    /// Silence the microphone below a level (cuts background hiss and keyboard between words).
    pub noise_gate: bool,
    /// Make new clips smaller once the game has closed.
    pub compress: bool,
    /// 0 balanced (looks the same), 1 smallest.
    pub compress_level: u32,
    /// Keep the original of a compressed clip (in an "Originals" folder next to it).
    pub keep_originals: bool,
    /// 0 ask after playing (review first), 1 automatically, 2 off.
    pub compress_mode: u32,
    /// Where smaller clips go ("" = where the clip is), in a folder per game.
    pub compressed_dir: String,
    /// Pictures of the clip under the editor's timeline.
    pub timeline_pictures: bool,
    /// Storage: the most space clips may take, in GB (0 = no limit).
    pub storage_gb: u32,
    /// When clips go over it: 0 delete the oldest (to the Recycle Bin), 1 only tell me.
    pub when_full: u32,
    /// Kept clips are never deleted to make room.
    pub protect_kept: bool,
    /// Delete clips older than this many days (0 = never).
    pub max_age_days: u32,
    /// Smaller copies count towards the space.
    pub count_smaller: bool,
    /// Remind before a share link runs out: minutes before (0 = no reminder).
    pub link_remind_mins: u32,
    /// The cloud: clips of 200 MB or less (as saved, or once made smaller) go to Catbox on their
    /// own after the game or the compression ends. Only on after the user agreed to the warning.
    pub cloud: bool,
    /// After a clip is in the cloud, its file is removed from the PC (the Library keeps the link).
    pub cloud_delete: bool,
    /// When the cloud was turned on (seconds since 1970): only clips saved after it go up.
    pub cloud_since: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SoundSource {
    pub key: String,
    pub name: String,
    pub on: bool,
    /// Percent, 0–200.
    pub volume: u32,
}

impl Default for SoundSource {
    fn default() -> Self {
        SoundSource { key: String::new(), name: String::new(), on: true, volume: 100 }
    }
}

/// The sources every list starts with.
pub fn default_sources() -> Vec<SoundSource> {
    let s = |key: &str, name: &str, on: bool| SoundSource { key: key.into(), name: name.into(), on, volume: 100 };
    vec![s("all", "Everything you hear", true), s("game", "Game", true), s("mic", "Microphone", false), s("discord", "Discord", false)]
}

impl Default for ReplayConf {
    fn default() -> Self {
        ReplayConf { enabled: false, seconds: 30, fps: 60, quality: 1, audio: true, cache_dir: String::new(), cache_in_memory: false, save_dir: String::new(), hotkey: 0, key_mods: 0, key_vk: 0, key_label: String::new(), preset: 2, height: 1080, mbps: 30, cpu_encoder: false, adapter: String::new(), codec: 1, cfr: false, sound_mode: 0, sources: default_sources(), separate_tracks: false, mic_device: String::new(), ptt: false, ptt_mods: 0, ptt_vk: 0, ptt_label: String::new(), mic_mono: false, noise_gate: false, compress: true, compress_level: 0, keep_originals: false, compress_mode: 0, compressed_dir: String::new(), timeline_pictures: true, storage_gb: 0, when_full: 0, protect_kept: true, max_age_days: 0, count_smaller: true, link_remind_mins: 60, cloud: false, cloud_delete: false, cloud_since: 0 }
    }
}

pub const LENGTHS: [u32; 6] = [15, 30, 60, 120, 180, 300];
/// The longest clip (Custom): 20 minutes.
pub const MAX_SECONDS: u32 = 20 * 60;
pub const FRAME_RATES: [u32; 2] = [60, 30];
/// (label, modifiers: 1 Alt, 2 Ctrl, 4 Shift, virtual key)
pub const HOTKEYS: [(&str, u32, u32); 4] = [("F8 (like Medal)", 0, 0x77), ("Alt+F10 (like ShadowPlay)", 1, 0x79), ("Alt+F9", 1, 0x78), ("Ctrl+Shift+S", 6, 0x53)];

/// How long each cache file is (seconds). Clips are whole files, so they run up to this much longer.
pub const SEGMENT_SECS: u32 = 4;

impl ReplayConf {
    /// The save key: (modifiers, virtual key, name).
    pub fn key(&self) -> (u32, u32, String) {
        if self.key_vk != 0 {
            return (self.key_mods, self.key_vk, self.key_label.clone());
        }
        let (label, m, vk) = HOTKEYS.get(self.hotkey as usize).copied().unwrap_or(HOTKEYS[0]);
        (m, vk, label.split(" (").next().unwrap_or(label).to_string())
    }

    /// Whether a running recording has to start again for this change.
    pub fn needs_restart(&self, o: &ReplayConf) -> bool {
        quality::settings(self) != quality::settings(o)
            || self.audio != o.audio
            || self.cache_dir != o.cache_dir
            || self.cache_in_memory != o.cache_in_memory
            || self.cpu_encoder != o.cpu_encoder
            || self.adapter != o.adapter
            || self.codec != o.codec
            || self.cfr != o.cfr
            || self.recorded_sources().iter().map(|s| &s.key).ne(o.recorded_sources().iter().map(|s| &s.key))
            || self.separate_tracks != o.separate_tracks
            || self.mic_device != o.mic_device
    }

    /// The sources recorded with these settings, in track order (volumes and microphone options
    /// change while recording; which sources there are needs a fresh start).
    pub fn recorded_sources(&self) -> Vec<SoundSource> {
        if !self.audio {
            return Vec::new();
        }
        let mut list = self.sources.clone();
        for d in default_sources() {
            if !list.iter().any(|s| s.key == d.key) {
                list.push(d);
            }
        }
        list.into_iter()
            .filter(|s| s.on && if self.sound_mode == 0 { s.key == "all" || s.key == "mic" } else { s.key != "all" })
            .collect()
    }

    /// A source's settings by key (with the default ones filled in).
    pub fn source(&self, key: &str) -> SoundSource {
        self.sources.iter().find(|s| s.key == key).cloned().or_else(|| default_sources().into_iter().find(|s| s.key == key)).unwrap_or_else(|| SoundSource { key: key.into(), name: key.into(), ..Default::default() })
    }

    pub fn key_name(&self) -> String {
        self.key().2
    }
    pub fn cache_path(&self) -> PathBuf {
        if !self.cache_dir.is_empty() {
            return PathBuf::from(&self.cache_dir);
        }
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(PathBuf::from)).unwrap_or_else(std::env::temp_dir);
        base.join("Revka").join("Replay cache")
    }

    pub fn save_path(&self) -> PathBuf {
        if !self.save_dir.is_empty() {
            return PathBuf::from(&self.save_dir);
        }
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        home.join("Videos").join("Revka")
    }
}

/// What the Replay page shows.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Recording now (a game is running and replay is on).
    pub running: bool,
    pub text: String,
    pub error: Option<String>,
    pub last_clip: Option<PathBuf>,
    /// The recording test: what it's doing, or where its report is.
    pub test: String,
    pub test_report: Option<PathBuf>,
    /// Making clips smaller after playing: what it's doing or did.
    pub compress: String,
    /// Clips are being made smaller now, and how far through them (0 to 1).
    pub compressing: bool,
    pub compress_progress: f32,
    /// Goes up each time a clip has been made smaller (the Library then reloads).
    pub compress_done: u32,
}

static CONF: Mutex<Option<ReplayConf>> = Mutex::new(None);
static STATUS: Mutex<Option<Status>> = Mutex::new(None);
static SAVE_NOW: AtomicBool = AtomicBool::new(false);
/// Where the recorder's notes go (the test points it elsewhere).
static LOG_TO: Mutex<Option<PathBuf>> = Mutex::new(None);

/// A line in replay.log (next to the settings), to find out why a clip didn't save.
/// Lines logged during a recording test, for its report.
static TEST_LOG: Mutex<Option<Vec<String>>> = Mutex::new(None);
/// Asks for a recording test (Settings, "Run test").
static TEST_NOW: AtomicBool = AtomicBool::new(false);

pub fn run_test() {
    TEST_NOW.store(true, Ordering::Relaxed);
    set_status(|s| {
        s.test = "Starting the test…".into();
        s.test_report = None;
    });
}

/// Sends the log somewhere else (the screenshots' folder).
pub fn log_to(p: PathBuf) {
    *LOG_TO.lock().unwrap() = Some(p);
}

pub fn log(line: &str) {
    use std::io::Write;
    if let Some(v) = TEST_LOG.lock().unwrap().as_mut() {
        v.push(line.to_string());
    }
    // Developer logs: next to the exe.
    let path = LOG_TO.lock().unwrap().clone().or_else(|| crate::devlog::dir().map(|d| d.join("replay.log"))).unwrap_or_else(|| {
        let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("Revka").join("replay.log")
    });
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 512 * 1024) {
        let _ = std::fs::remove_file(&path);
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {line}", stamp());
    }
}


pub fn status() -> Status {
    STATUS.lock().unwrap().clone().unwrap_or_default()
}

fn set_status(f: impl FnOnce(&mut Status)) {
    let mut s = STATUS.lock().unwrap();
    f(s.get_or_insert_with(Status::default));
}


/// New settings from the page (the recorder picks them up at the next game).
pub fn configure(c: &ReplayConf) {
    let mut c = c.clone();
    // Development: replayon.flag next to the exe turns instant replay on for this run only, saving
    // into the shots folder (for screenshots of real clips). Nothing is saved to the settings.
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        if dir.join("replayon.flag").exists() {
            *LOG_TO.lock().unwrap() = Some(dir.join("shots").join("replay.log"));
            c.enabled = true;
            c.save_dir = dir.join("shots").display().to_string();
            c.compress = false;
            // "separate" in the flag: each sound source on its own track too.
            let flag = std::fs::read_to_string(dir.join("replayon.flag")).unwrap_or_default();
            if flag.contains("separate") {
                c.separate_tracks = true;
            }
            // "norecord": the test folder's clips in the Library, without recording.
            if flag.contains("norecord") {
                c.enabled = false;
            }
            // "h264": record H.264 (to compare encoders).
            if flag.contains("h264") {
                c.codec = 0;
            }
            // "memory": the cache kept in memory (RAM) instead of the cache folder.
            if flag.contains("memory") {
                c.cache_in_memory = true;
            }
        }
    }
    *CONF.lock().unwrap() = Some(c);
}

pub fn conf() -> ReplayConf {
    CONF.lock().unwrap().clone().unwrap_or_default()
}

/// While the page records a new key, the old one is let go (so pressing it doesn't save a clip).
static KEY_PAUSED: AtomicBool = AtomicBool::new(false);

pub fn pause_key(on: bool) {
    KEY_PAUSED.store(on, Ordering::Relaxed);
}

/// A key press from the page, as Slint gives it: the save key it makes, or why it can't be one.
/// Ok(None): a modifier on its own (keep waiting).
pub fn key_from(text: &str, ctrl: bool, alt: bool, shift: bool, win: bool, plain_ok: bool) -> Result<Option<(u32, u32, String)>, String> {
    let Some(ch) = text.chars().next() else { return Ok(None) };
    let c = ch as u32;
    if (0x10..=0x18).contains(&c) {
        return Ok(None);
    }
    let shifted_digits = ")!@#$%^&*(";
    let (vk, name): (u32, String) = match c {
        0xF704..=0xF71B => (0x70 + c - 0xF704, format!("F{}", c - 0xF704 + 1)),
        0xF700 => (0x26, "Up".into()),
        0xF701 => (0x28, "Down".into()),
        0xF702 => (0x25, "Left".into()),
        0xF703 => (0x27, "Right".into()),
        0xF727 => (0x2D, "Insert".into()),
        0xF729 => (0x24, "Home".into()),
        0xF72B => (0x23, "End".into()),
        0xF72C => (0x21, "Page Up".into()),
        0xF72D => (0x22, "Page Down".into()),
        0xF72F => (0x91, "Scroll Lock".into()),
        0xF730 => (0x13, "Pause".into()),
        0xF731 => (0x2C, "Print Screen".into()),
        0x7F => (0x2E, "Delete".into()),
        0x20 => (0x20, "Space".into()),
        0x0A => (0x0D, "Enter".into()),
        0x09 => (0x09, "Tab".into()),
        0x08 => (0x08, "Backspace".into()),
        1..=26 if ctrl => (0x40 + c, ((0x40 + c) as u8 as char).to_string()),
        _ if ch.is_ascii_alphabetic() => (ch.to_ascii_uppercase() as u32, ch.to_ascii_uppercase().to_string()),
        _ if ch.is_ascii_digit() => (c, ch.to_string()),
        _ if shifted_digits.contains(ch) => {
            let d = shifted_digits.find(ch).unwrap_or(0) as u32;
            (0x30 + d, d.to_string())
        }
        _ => return Err("That key can't be the save key. Try an F key, or a letter with Ctrl or Alt.".into()),
    };
    let plain = !(ctrl || alt || win);
    if plain && !plain_ok && (vk == 0x20 || vk == 0x0D || vk == 0x09 || vk == 0x08 || (0x30..=0x5A).contains(&vk) || (0x21..=0x28).contains(&vk)) {
        return Err(format!("{name} alone is used while you play. Hold Ctrl or Alt with it, or pick an F key."));
    }
    let mods = (alt as u32) | (ctrl as u32) << 1 | (shift as u32) << 2 | (win as u32) << 3;
    let mut label = String::new();
    for (bit, n) in [(8, "Win"), (2, "Ctrl"), (1, "Alt"), (4, "Shift")] {
        if mods & bit != 0 {
            label.push_str(n);
            label.push('+');
        }
    }
    label.push_str(&name);
    Ok(Some((mods, vk, label)))
}

/// Asks for a clip of the last seconds (the "Save a clip now" button; the key does the same).
pub fn save_now() {
    SAVE_NOW.store(true, Ordering::Relaxed);
}

/// Starts the watcher: records while Game Boost has a game and replay is on.
pub fn start(c: &ReplayConf) {
    configure(c);
    std::thread::Builder::new()
        .name("replay".into())
        .spawn(|| {
            #[cfg(windows)]
            win::run_forever();
            #[cfg(not(windows))]
            demo_loop();
        })
        .ok();
}

/// Windows' folder picker, on its own thread; `done` gets the chosen folder (None when cancelled).
pub fn pick_folder(title: &str, start: PathBuf, done: impl FnOnce(Option<String>) + Send + 'static) {
    let title = title.to_string();
    std::thread::spawn(move || {
        #[cfg(windows)]
        let r = win::pick_folder(&title, &start);
        #[cfg(not(windows))]
        let r = {
            let _ = (&title, &start);
            std::env::var("GAMEKIT_DEMO_FOLDER").ok()
        };
        done(r);
    });
}

/// A clip's file name: "FiveM 2026-12-21 21-05-33.mp4".
fn clip_name(game: &str) -> String {
    let clean: String = game.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { ' ' } else { c }).collect();
    let clean = clean.trim();
    format!("{} {}.mp4", if clean.is_empty() { "Clip" } else { clean }, stamp())
}

/// The local date and time, for file names.
/// The graphics cards, by name (for the GPU choice).
pub fn adapters() -> Vec<String> {
    #[cfg(windows)]
    {
        win::adapters()
    }
    #[cfg(not(windows))]
    {
        vec!["Demo graphics card".into()]
    }
}

/// Which codecs the graphics card can record: [H.264, H.265, AV1].
pub fn gpu_codecs() -> [bool; 3] {
    // On a thread of its own: Media Foundation needs COM set up in a way the window's thread
    // can't have (the window needs it the other way).
    #[cfg(windows)]
    {
        std::thread::spawn(win::gpu_codecs).join().unwrap_or([true, false, false])
    }
    #[cfg(not(windows))]
    {
        [true, true, false]
    }
}

/// For the Quality tab, without waiting: the chosen card's codecs if they have been checked;
/// otherwise the registered ones, while the card is checked in the background (under a second the
/// first time), then `then` runs.
pub fn card_codecs_soon(card: &str, then: impl FnOnce() + Send + 'static) -> [bool; 3] {
    #[cfg(windows)]
    {
        if let Some(v) = win::known_codecs(card) {
            return v;
        }
        static BUSY: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut busy = BUSY.lock().unwrap();
        if !busy.iter().any(|b| b == card) {
            busy.push(card.to_string());
            let card = card.to_string();
            std::thread::spawn(move || {
                win::card_codecs(&card);
                BUSY.lock().unwrap().retain(|b| *b != card);
                then();
            });
        }
        drop(busy);
        std::thread::spawn(win::registered_codecs).join().unwrap_or([true, false, false])
    }
    #[cfg(not(windows))]
    {
        let _ = (card, then);
        [true, true, false]
    }
}

/// Which codecs the chosen graphics card ("" for Auto) can really record: [H.264, H.265, AV1].
pub fn card_codecs(card: &str) -> [bool; 3] {
    #[cfg(windows)]
    {
        let card = card.to_string();
        std::thread::spawn(move || win::card_codecs(&card)).join().unwrap_or([true, false, false])
    }
    #[cfg(not(windows))]
    {
        let _ = card;
        [true, true, false]
    }
}

/// Whether Windows can play H.265 clips.
pub fn hevc_playable() -> bool {
    #[cfg(windows)]
    {
        std::thread::spawn(win::hevc_playable).join().unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Microphones: (Windows id, name).
pub fn microphones() -> Vec<(String, String)> {
    #[cfg(windows)]
    {
        std::thread::spawn(sound::microphones).join().unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        vec![("demo-mic".into(), "Demo microphone".into())]
    }
}

/// Apps that played sound since they started: (program name, display name).
pub fn playing_apps() -> Vec<(String, String, bool)> {
    #[cfg(windows)]
    {
        std::thread::spawn(sound::playing_apps).join().unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        vec![("spotify".into(), "Spotify".into(), true), ("brave".into(), "Brave".into(), true)]
    }
}

/// The user said the new clips can be made smaller now ("Make them smaller now", or done reviewing).
pub static COMPRESS_GO: AtomicBool = AtomicBool::new(false);
/// Clips asked for one at a time from the Library ("Make smaller"), with the level chosen.
pub static ASKED: Mutex<Vec<(PathBuf, u32)>> = Mutex::new(Vec::new());

/// Makes one clip smaller now (also while a game runs), at `level`.
pub fn make_smaller(p: &std::path::Path, level: u32) {
    let mut a = ASKED.lock().unwrap();
    if !a.iter().any(|(x, _)| x == p) {
        a.push((p.to_path_buf(), level));
    }
}

/// A smaller copy of a clip at `out`, for sharing (the clip stays as it is). Ok(false): it
/// wouldn't come out smaller.
pub fn smaller_copy(src: &std::path::Path, out: &std::path::Path, level: u32, stop: &dyn Fn() -> bool, progress: &dyn Fn(f32)) -> Result<bool, String> {
    #[cfg(windows)]
    {
        compress::copy_to(src, out, level, stop, progress)
    }
    #[cfg(not(windows))]
    {
        for i in 0..=10 {
            if stop() {
                return Err("stopped".into());
            }
            progress(i as f32 / 10.0);
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = level;
        std::fs::copy(src, out).map(|_| true).map_err(|e| e.to_string())
    }
}

/// About how big a clip would be made smaller (None: it's already small).
pub fn smaller_estimate(p: &std::path::Path, level: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        compress::estimate(p, level)
    }
    #[cfg(not(windows))]
    {
        let size = std::fs::metadata(p).ok()?.len();
        Some(size * if level == 0 { 50 } else { 35 } / 100)
    }
}

/// "Make them smaller now": start straight away, even while a game runs.
pub static COMPRESS_NOW: AtomicBool = AtomicBool::new(false);
/// A "new clips" note was shown: clicking it opens the Library's new clips.
pub static REVIEW_NOTE: AtomicBool = AtomicBool::new(false);

/// Clips waiting to be made smaller (one path a line, in the data folder).
fn queue_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Revka").join("compress-queue.txt")
}

pub fn queue() -> Vec<PathBuf> {
    std::fs::read_to_string(queue_path()).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect()
}

fn queue_write(list: &[PathBuf]) {
    let p = queue_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let text: String = list.iter().map(|p| format!("{}\n", p.display())).collect();
    let _ = std::fs::write(p, text);
}

/// Adds a clip just saved.
pub fn queue_add(p: &std::path::Path) {
    let mut q = queue();
    if !q.iter().any(|x| x == p) {
        q.push(p.to_path_buf());
        queue_write(&q);
    }
}

/// Takes a clip off the list (done, not worth it, or gone).
pub fn queue_remove(p: &std::path::Path) {
    let q: Vec<PathBuf> = queue().into_iter().filter(|x| x != p).collect();
    queue_write(&q);
}

/// What the page tells the player.
pub enum PlayerCmd {
    Toggle,
    Seek(f64),
    /// The part kept by the trim (start, end, seconds): playing stays inside it and goes round
    /// from its start. The whole clip turns it off.
    Range(f64, f64),
    Volume(f64),
    /// A separate sound track's volume (0 = the first separate track).
    TrackVolume(usize, f64),
    /// Stops playing (if it was): the page went out of sight.
    Pause,
    Close,
}

/// A clip's sound tracks as the reader numbers them, in the order they're stored in the file.
pub fn audio_streams(path: &std::path::Path) -> Vec<u32> {
    #[cfg(windows)]
    {
        win::audio_streams(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Vec::new()
    }
}

/// What the player tells the page: a new picture (RGBA) when there is one, and where it is.
#[derive(Default)]
pub struct PlayerUpdate {
    pub frame: Option<(u32, u32, Vec<u8>)>,
    pub pos: f64,
    pub dur: f64,
    pub playing: bool,
    pub ended: bool,
    pub error: Option<String>,
}

/// Starts playing a clip in the Library, the picture fitted into `max`.
/// `tracks`: each separate sound track (its stream, as the reader numbers it) and its volume;
/// empty plays the mix as it is.
pub fn open_player(path: PathBuf, max: (u32, u32), tracks: Vec<(u32, f32)>, send: impl Fn(PlayerUpdate) + Send + 'static) -> std::sync::mpsc::Sender<PlayerCmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("player".into())
        .spawn(move || {
            #[cfg(windows)]
            player::run(path, max, tracks, rx, Box::new(send));
            #[cfg(not(windows))]
            {
                // The timeline and trimming can still be tried: the clip's length, then a note.
                let _ = (max, rx, tracks);
                send(PlayerUpdate { dur: library::duration(&path).unwrap_or(0.0), ..Default::default() });
                send(PlayerUpdate { error: Some("Clips play in Revka on Windows.".into()), ..Default::default() });
            }
        })
        .ok();
    tx
}

/// Small pictures from across a clip (RGBA, `w`×`h` each) for the editor's timeline.
pub fn strip(path: &std::path::Path, n: usize, w: usize, h: usize) -> Vec<Vec<u8>> {
    #[cfg(windows)]
    {
        win::strip(path, n, w, h)
    }
    #[cfg(not(windows))]
    {
        // Shades of grey, so the timeline can be tried without Windows.
        let _ = path;
        (0..n).map(|i| vec![(40 + i * 8) as u8; w * h * 4]).collect()
    }
}

/// The timeline's pictures for a clip, saved as one image (run in a helper copy of Revka:
/// `revka.exe --strip <clip> <image>`, so the decoder's memory goes when it exits).
pub fn make_strip_file(clip: &std::path::Path, out: &std::path::Path) -> bool {
    let pics = strip(clip, library::STRIP_PICS, library::STRIP_W, library::STRIP_H);
    !pics.is_empty() && library::save_strip(&pics, out)
}

/// A trimmed copy of a clip, from `start` to `end` seconds.
/// With `mix`, the first sound track is made again from the separate tracks at these volumes.
pub fn trim(src: &std::path::Path, out: &std::path::Path, start: f64, end: f64, mix: Option<&[f32]>, flipped: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        win::trim(src, out, start, end, mix, flipped)
    }
    #[cfg(not(windows))]
    {
        let _ = (start, end, mix, flipped);
        std::fs::copy(src, out).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// Today as "YYYY-MM-DD" (local time on Windows).
pub fn today() -> String {
    #[cfg(windows)]
    {
        stamp()[..10].to_string()
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        library::utc_day(secs)
    }
}

fn stamp() -> String {
    #[cfg(windows)]
    {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        format!("{secs}")
    }
}

/// Off Windows: pretends to record while GAMEKIT_DEMO_GAME is set, so the page can be tried.
#[cfg(not(windows))]
fn demo_loop() {
    loop {
        let c = conf();
        let game = crate::boost::GAME_PID.load(Ordering::Relaxed) != 0;
        let running = c.enabled && game;
        set_status(|s| {
            s.running = running;
            s.text = if !c.enabled {
                "Instant replay is off. Turn it on in Settings.".into()
            } else if running {
                format!("Recording the last {} s of {}", c.seconds, crate::overlay::game().unwrap_or_else(|| "the game".into()))
            } else {
                "Waiting for a game".into()
            };
        });
        if SAVE_NOW.swap(false, Ordering::Relaxed) && running {
            let dir = c.save_path();
            let path = dir.join(clip_name(&crate::overlay::game().unwrap_or_default()));
            set_status(|s| s.last_clip = Some(path));
            crate::notice::show(crate::notice::Kind::Done, "Clip saved", "A demo clip, in your Library.");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
