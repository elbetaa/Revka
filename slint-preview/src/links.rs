//! The links made with Share, kept per clip (links.json in Revka's data folder), so the Library can
//! show which clips have a link and how long it lasts, and Revka can remind before one runs out.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Link {
    pub clip: PathBuf,
    pub url: String,
    /// "Litterbox" or "Catbox".
    pub host: String,
    /// When it was made and when it stops working (seconds since 1970; 0 = it stays).
    pub made: u64,
    pub expires: u64,
    /// A smaller copy was uploaded.
    pub smaller: bool,
    /// The reminder before it runs out was shown.
    pub reminded: bool,
    /// Put there by the cloud (on its own, not with Share). Its clip's details are kept, so the
    /// Library can still show the clip after its file was removed from the PC.
    pub cloud: bool,
    pub game: String,
    pub title: String,
    pub size: u64,
    pub modified: u64,
    pub day: String,
    pub when: String,
}

/// The clip a cloud link is for, as the Library shows it (its file may be gone).
pub fn as_clip(l: &Link) -> crate::recorder::library::Clip {
    crate::recorder::library::Clip { path: l.clip.clone(), game: l.game.clone(), title: l.title.clone(), size: l.size, modified: l.modified, day: l.day.clone(), when: l.when.clone() }
}

/// Clips only in the cloud: their file was removed from the PC.
pub fn cloud_only(all: &[Link]) -> Vec<crate::recorder::library::Clip> {
    all.iter().filter(|l| l.cloud && !l.clip.exists()).map(as_clip).collect()
}

/// The clip, or a smaller copy of it with the same name in the same game, is in the cloud already.
pub fn in_cloud(c: &crate::recorder::library::Clip, all: &[Link]) -> bool {
    all.iter().any(|l| l.cloud && (l.clip == c.path || (l.game == c.game && l.clip.file_name() == c.path.file_name())))
}

/// Uploads finish on their own threads: one change to the file at a time.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn path() -> Option<PathBuf> {
    Some(crate::settings::folder()?.join("links.json"))
}

pub fn load() -> Vec<Link> {
    path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Writes links.json; false when it couldn't be written.
fn save(list: &[Link]) -> bool {
    let Some(p) = path() else { return false };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match serde_json::to_string_pretty(list) {
        Ok(t) => std::fs::write(p, t).is_ok(),
        Err(_) => false,
    }
}

/// A new link. Links that ran out more than a week ago are let go of. True only when the link is
/// in links.json afterwards (read back from the file), so the cloud can trust it before it
/// removes a clip's file.
pub fn add(link: Link) -> bool {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load();
    let cut = now().saturating_sub(7 * 24 * 3600);
    all.retain(|l| l.cloud || l.expires == 0 || l.expires > cut);
    let (clip, url, cloud) = (link.clip.clone(), link.url.clone(), link.cloud);
    all.push(link);
    save(&all) && load().iter().any(|l| l.clip == clip && l.url == url && l.cloud == cloud)
}

/// A clip's links, newest first.
pub fn for_clip(clip: &Path) -> Vec<Link> {
    let mut v: Vec<Link> = load().into_iter().filter(|l| l.clip == clip).collect();
    v.sort_by(|a, b| b.made.cmp(&a.made));
    v
}

pub fn expired(l: &Link) -> bool {
    l.expires != 0 && l.expires <= now()
}

/// "23 h left", "40 min left", "Stays", "Expired".
pub fn left_text(l: &Link) -> String {
    if l.expires == 0 {
        return "Stays".into();
    }
    let n = now();
    if l.expires <= n {
        return "Expired".into();
    }
    let left = l.expires - n;
    if left >= 2 * 3600 {
        format!("{} h left", left / 3600)
    } else if left >= 3600 {
        "1 h left".into()
    } else {
        format!("{} min left", (left / 60).max(1))
    }
}

/// The clip's link still working (the one that lasts longest), for the card's tag.
pub fn active(clip: &Path, all: &[Link]) -> Option<Link> {
    all.iter().filter(|l| l.clip == clip && !expired(l)).max_by_key(|l| if l.expires == 0 { u64::MAX } else { l.expires }).cloned()
}

/// Links running out within `secs` that weren't reminded about yet (marked as reminded now).
pub fn due(secs: u64) -> Vec<Link> {
    if secs == 0 {
        return Vec::new();
    }
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load();
    let n = now();
    let mut out = Vec::new();
    for l in all.iter_mut() {
        if l.expires != 0 && !l.reminded && l.expires > n && l.expires - n <= secs {
            l.reminded = true;
            out.push(l.clone());
        }
    }
    if !out.is_empty() {
        save(&all);
    }
    out
}

/// The clip's file was deleted. Its cloud link stays: the clip is still in the Library, from the cloud.
pub fn forget(clip: &Path) {
    forget_where(clip, false);
}

/// A clip only in the cloud was removed from the Library: every link to it goes.
pub fn forget_all(clip: &Path) {
    forget_where(clip, true);
}

fn forget_where(clip: &Path, cloud_too: bool) {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load();
    let before = all.len();
    all.retain(|l| l.clip != clip || (l.cloud && !cloud_too));
    if all.len() != before {
        save(&all);
    }
}

/// The clip was renamed.
pub fn moved(from: &Path, to: &Path) {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load();
    let mut changed = false;
    for l in all.iter_mut().filter(|l| l.clip == from) {
        l.clip = to.to_path_buf();
        changed = true;
    }
    if changed {
        save(&all);
    }
}
