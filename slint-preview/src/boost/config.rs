//! Game Boost's choices, saved with the other settings.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A program to pause or close while a game runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppRule {
    /// The program's name, like "OneDrive" (no .exe).
    pub name: String,
    /// Pause (freeze it, resumed after) instead of closing it (opened again after).
    pub pause: bool,
}

impl Default for AppRule {
    fn default() -> Self {
        AppRule { name: String::new(), pause: true }
    }
}

/// What Revka learned about one game.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GameProfile {
    pub name: String,
    /// Auto-tune's verdicts (None = not tried).
    pub priority: Option<bool>,
    pub power: Option<bool>,
    /// What auto-tune found, and when.
    pub tuned: Option<String>,
    pub tuned_at: Option<String>,
    /// Revka set Windows' "use the fast graphics card" for it.
    pub gpu_set: bool,
    /// This game's own choices; None follows Game Boost's settings.
    pub boost: Option<bool>,
    pub focus: Option<bool>,
    /// Pause or close the programs on the "Apps to pause" list.
    pub apps: Option<bool>,
    pub overlay: Option<bool>,
    pub fast_cores: Option<bool>,
    /// Never treated as a game.
    pub ignored: bool,
    /// Added by hand (not seen being played yet).
    pub added: bool,
    /// When it was last played (UTC, ISO), and how many times.
    pub last_played: Option<String>,
    pub plays: u32,
}

impl GameProfile {
    /// Whether this game has any choice of its own.
    pub fn custom(&self) -> bool {
        self.boost.is_some() || self.focus.is_some() || self.apps.is_some() || self.overlay.is_some() || self.fast_cores.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BoostConf {
    /// Boost games automatically (the switches below).
    pub auto: bool,
    pub priority: bool,
    pub power: bool,
    pub trim: bool,
    pub standby: bool,
    pub standby_below_mb: u32,
    /// More: no power throttling, fast cores only, pause Windows Search, the fast graphics card.
    pub no_throttling: bool,
    pub fast_cores: bool,
    pub pause_search: bool,
    pub fast_gpu: bool,
    /// Game focus mode.
    pub focus: bool,
    pub notifications: bool,
    pub onedrive: bool,
    pub windows_update: bool,
    /// On battery: don't switch to high performance.
    pub battery_keep_plan: bool,
    pub auto_tune: bool,
    pub apps: Vec<AppRule>,
    /// By the game's exe path, in lower case.
    pub games: BTreeMap<String, GameProfile>,
}

impl Default for BoostConf {
    fn default() -> Self {
        BoostConf {
            auto: true,
            priority: true,
            power: true,
            trim: false,
            standby: false,
            standby_below_mb: 1024,
            no_throttling: true,
            fast_cores: false,
            pause_search: false,
            fast_gpu: true,
            focus: true,
            notifications: true,
            onedrive: true,
            windows_update: false,
            battery_keep_plan: true,
            auto_tune: false,
            apps: Vec::new(),
            games: BTreeMap::new(),
        }
    }
}
