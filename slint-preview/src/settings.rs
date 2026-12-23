//! The choices that stay between runs, in %APPDATA%\Revka\settings-v2.json (the C# version's
//! settings.json is left alone).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// 0 = like Windows, 1 = dark, 2 = light.
    pub theme: i32,
    /// -1 = Windows' colour, 0.. = one of the swatches (0 is Revka orange), -2 = the user's own.
    pub accent: i32,
    /// The background style (see Theme.style).
    pub background: i32,
    /// The user's own accent as 0xRRGGBB.
    pub own_accent: Option<u32>,
    pub status_bar: bool,
    pub overlay: bool,
    /// The window's size in logical pixels.
    pub window: Option<(f32, f32)>,
    pub maximized: bool,
    /// The Cooling page: case, fans and the headers they're on.
    pub cooling: crate::cooling::model::CoolingSetup,
    /// Fan control: off until the user accepts the warning and turns it on.
    pub fan_control: crate::hw::control::FanControl,
    /// Risky tweaks can be switched.
    pub expert_mode: bool,
    /// Memory: automatic clean-up, the threshold and cool-down choices (indexes).
    pub auto_ram: bool,
    pub auto_ram_threshold: i32,
    pub auto_ram_cooldown: i32,
    /// What the overlay shows and how it looks.
    pub overlay_conf: crate::overlay::config::OverlayConf,
    /// Game Boost.
    pub boost: crate::boost::config::BoostConf,
    /// Devices: warn when a battery is low, and the two levels.
    pub battery_alert: bool,
    pub battery_low: i32,
    pub battery_critical: i32,
    /// Closing the window leaves Revka in the tray; and whether that was explained once.
    pub close_to_tray: bool,
    pub tray_hint_shown: bool,
    /// When Windows starts Revka, stay in the notification area instead of opening the window.
    pub start_hidden: bool,
    /// Look for new versions on GitHub.
    pub update_check: bool,
    /// Install them by themselves.
    pub update_auto: bool,
    /// A version the user chose to skip.
    pub update_skip: String,
    /// Device batteries on the taskbar.
    pub taskbar: TaskbarConf,
    /// Instant replay.
    pub replay: crate::recorder::ReplayConf,
    /// Revka's notices: corner and sound.
    pub notices: crate::notice::NoticeConf,
    /// Developer logs next to the exe.
    pub dev_logs: bool,
    /// How the window is drawn: 0 automatic (the graphics card if it's free when Revka starts),
    /// 1 the graphics card, 2 the CPU. The overlay and notices are always drawn on the CPU.
    pub render_mode: i32,
    /// Which look the choices were made for: 2 = the top-bar look with Revka orange (2.6). Older
    /// files are moved to it once (see `load`).
    #[serde(default)]
    pub look: u32,
}

/// Device batteries on the taskbar: next to the clock, or as tray icons.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskbarConf {
    /// 0 on the taskbar, 1 as tray icons, 2 off.
    pub style: i32,
    /// "all", "main", or one monitor's id.
    pub monitors: String,
    /// How far left of the clock, in pixels.
    pub offset: i32,
    pub background: bool,
    /// The icon above the percentage.
    pub compact: bool,
    /// Each device in its maker's colour (Logitech blue, Razer green…).
    pub brand: bool,
    /// Devices not shown (their keys).
    pub hidden: Vec<String>,
}

impl Default for TaskbarConf {
    fn default() -> Self {
        Self { style: 0, monitors: "main".into(), offset: 0, background: true, compact: false, brand: false, hidden: Vec::new() }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self { theme: 0, accent: 0, background: 2, own_accent: None, status_bar: true, overlay: false, window: None, maximized: false, cooling: Default::default(), fan_control: Default::default(), expert_mode: false, auto_ram: false, auto_ram_threshold: 3, auto_ram_cooldown: 1, overlay_conf: Default::default(), boost: Default::default(), battery_alert: true, battery_low: 20, battery_critical: 10, close_to_tray: true, tray_hint_shown: false, start_hidden: true, update_check: true, update_auto: false, update_skip: String::new(), taskbar: Default::default(), replay: Default::default(), notices: Default::default(), dev_logs: false, render_mode: 2, look: 2 }
    }
}

/// Revka's data folder.
pub fn folder() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(PathBuf::from))?;
    Some(base.join("Revka"))
}

fn path() -> Option<PathBuf> {
    Some(folder()?.join("settings-v2.json"))
}

impl Settings {
    pub fn load() -> Self {
        let read = |p: PathBuf| std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok());
        // The previews' file, the first time.
        let mut s: Settings = path().and_then(read).or_else(|| folder().map(|f| f.join("rust-preview.json")).and_then(read)).unwrap_or_default();
        // 2.6's new look: Midnight with Revka orange, set once (the user can change both after).
        if s.look < 2 {
            s.look = 2;
            s.accent = 0;
            s.background = 2;
            s.save();
        }
        s
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            // Written next to the file first, so a crash mid-write never leaves half a file.
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }
}

/// Brings everything over from the app's older names (FrameCraft, and Gamekit before it): the
/// settings, the change record, Game Boost's undo file, clips waiting to be made smaller, the clips
/// folder and the "block Win+Shift+S" choice. Only what Revka doesn't have yet.
pub fn migrate_old_names() {
    fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
        let Ok(list) = std::fs::read_dir(from) else { return };
        let _ = std::fs::create_dir_all(to);
        for e in list.flatten() {
            let (p, q) = (e.path(), to.join(e.file_name()));
            if p.is_dir() {
                copy_dir(&p, &q);
            } else if !q.exists() {
                let _ = std::fs::copy(&p, &q);
            }
        }
    }
    // Paths saved inside a file that point into the old folders.
    fn repoint(file: &std::path::Path, old: &str) {
        let Ok(text) = std::fs::read_to_string(file) else { return };
        let mut t = text.clone();
        for (a, b) in [
            (format!("Videos\\{old}"), "Videos\\Revka".to_string()),
            (format!("Videos\\\\{old}"), "Videos\\\\Revka".to_string()),
            (format!("{old}\\Replay cache"), "Revka\\Replay cache".to_string()),
            (format!("{old}\\\\Replay cache"), "Revka\\\\Replay cache".to_string()),
        ] {
            t = t.replace(&a, &b);
        }
        if t != text {
            let _ = std::fs::write(file, t);
        }
    }
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    // The newest name first: what it has wins over Gamekit's.
    for old in ["FrameCraft", "Gamekit"] {
        // Settings (roaming): the whole folder.
        if let Some(a) = env("APPDATA") {
            let (from, to) = (a.join(old), a.join("Revka"));
            if from.join("settings-v2.json").exists() && !to.join("settings-v2.json").exists() {
                copy_dir(&from, &to);
                repoint(&to.join("settings-v2.json"), old);
            }
        }
        // Local: the change record, Game Boost's undo file and the clips waiting to be made smaller
        // (the rest there is the C# Gamekit's, or caches that are made again).
        if let Some(l) = env("LOCALAPPDATA") {
            let (from, to) = (l.join(old), l.join("Revka"));
            for f in ["changes.json", "boost-session-rust.json", "compress-queue.txt"] {
                if from.join(f).exists() && !to.join(f).exists() {
                    let _ = std::fs::create_dir_all(&to);
                    let _ = std::fs::copy(from.join(f), to.join(f));
                    repoint(&to.join(f), old);
                }
            }
        }
        // Clips saved in the default folder: moved (renamed), since they can be big.
        if let Some(h) = env("USERPROFILE") {
            let (from, to) = (h.join("Videos").join(old), h.join("Videos").join("Revka"));
            if from.is_dir() && !to.exists() {
                let _ = std::fs::rename(&from, &to);
            }
        }
    }
    crate::keyblock::migrate_old_name();
}
