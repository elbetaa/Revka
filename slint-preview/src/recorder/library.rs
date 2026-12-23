//! The clips in the save folder, for the Replay library: found on disk (no database), with their
//! length read from the MP4 and a small thumbnail made once and kept in the thumbnail folder.
//! Kept light on memory: the page shows a few dozen at a time and only their thumbnails load.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug)]
pub struct Clip {
    pub path: PathBuf,
    /// The folder it's in (one per game), or "" for clips at the top of the save folder.
    pub game: String,
    pub title: String,
    pub size: u64,
    /// Seconds since 1970 (file time), for sorting.
    pub modified: u64,
    /// "YYYY-MM-DD", from the name the recorder gave it, or the file's date.
    pub day: String,
    /// "YYYY-MM-DD HH-MM-SS" for sorting: from the name, or the file's time.
    pub when: String,
}

/// Every clip in the save folder and its game folders, newest first.
pub fn scan(save: &Path) -> Vec<Clip> {
    let mut out = Vec::new();
    let mut add = |p: PathBuf, game: &str| {
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
            return;
        }
        // The recorder's cache files (if the cache folder is inside the save folder).
        if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("gk-replay-") || n.to_string_lossy().ends_with(".compressing.mp4") || n.to_string_lossy().ends_with(".trimming.mp4")) {
            return;
        }
        let Ok(m) = std::fs::metadata(&p) else { return };
        if m.len() == 0 {
            return;
        }
        let modified = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let title = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let day = day_in_name(&title).unwrap_or_else(|| utc_day(modified));
        let when = title
            .find(&day)
            .and_then(|i| title.get(i..i + 19))
            .filter(|w| w.len() == 19)
            .map(str::to_string)
            .unwrap_or_else(|| format!("{day} {:02}-{:02}-{:02}", modified / 3600 % 24, modified / 60 % 60, modified % 60));
        out.push(Clip { path: p, game: game.to_string(), title, size: m.len(), modified, day, when });
    };
    let Ok(top) = std::fs::read_dir(save) else { return out };
    for e in top.flatten() {
        let p = e.path();
        if p.is_dir() {
            let game = e.file_name().to_string_lossy().to_string();
            if let Ok(inner) = std::fs::read_dir(&p) {
                for f in inner.flatten() {
                    add(f.path(), &game);
                }
            }
        } else {
            add(p, "");
        }
    }
    out.sort_by(|a, b| b.when.cmp(&a.when).then(b.modified.cmp(&a.modified)));
    out
}

/// "FiveM 2026-12-21 21-05-33" → "2026-12-21".
fn day_in_name(name: &str) -> Option<String> {
    let b = name.as_bytes();
    (0..b.len().saturating_sub(9)).rev().find_map(|i| {
        let s = name.get(i..i + 10)?;
        let ok = s.len() == 10 && s.as_bytes().iter().enumerate().all(|(k, c)| if k == 4 || k == 7 { *c == b'-' } else { c.is_ascii_digit() });
        ok.then(|| s.to_string())
    })
}

pub fn utc_day(secs: u64) -> String {
    let (y, m, d) = civil(secs as i64 / 86_400);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970 → (year, month, day).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// "Today", "Yesterday" or "21 Dec 2026", for a "YYYY-MM-DD" day; `today` in the same form.
pub fn day_label(day: &str, today: &str) -> String {
    let parse = |s: &str| -> Option<(i64, i64, i64)> { Some((s.get(0..4)?.parse().ok()?, s.get(5..7)?.parse().ok()?, s.get(8..10)?.parse().ok()?)) };
    let (Some((y, m, d)), Some(t)) = (parse(day), parse(today)) else { return day.to_string() };
    let n = |(y, m, d): (i64, i64, i64)| {
        let y2 = if m <= 2 { y - 1 } else { y };
        let era = y2.div_euclid(400);
        let yoe = y2 - era * 400;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy
    };
    match n(t) - n((y, m, d)) {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => {
            const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
            format!("{d} {} {y}", MONTHS[(m.clamp(1, 12) - 1) as usize])
        }
    }
}

/// The clip's length in seconds, from the MP4's movie header (no decoding).
pub fn duration(path: &Path) -> Option<f64> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let moov = find_box(&mut f, 0, len, b"moov")?;
    let mvhd = find_box(&mut f, moov.0, moov.1, b"mvhd")?;
    f.seek(SeekFrom::Start(mvhd.0)).ok()?;
    let mut v = [0u8; 4];
    f.read_exact(&mut v).ok()?;
    let (scale, dur) = if v[0] == 1 {
        let mut b = [0u8; 28];
        f.read_exact(&mut b).ok()?;
        (u32::from_be_bytes(b[16..20].try_into().ok()?) as f64, u64::from_be_bytes(b[20..28].try_into().ok()?) as f64)
    } else {
        let mut b = [0u8; 16];
        f.read_exact(&mut b).ok()?;
        (u32::from_be_bytes(b[8..12].try_into().ok()?) as f64, u32::from_be_bytes(b[12..16].try_into().ok()?) as f64)
    };
    (scale > 0.0).then(|| dur / scale)
}

/// A box's contents (start, end) between `start` and `end`.
fn find_box(f: &mut std::fs::File, start: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    let mut at = start;
    while at + 8 <= end {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut h = [0u8; 8];
        f.read_exact(&mut h).ok()?;
        let mut size = u32::from_be_bytes(h[0..4].try_into().ok()?) as u64;
        let mut head = 8;
        if size == 1 {
            let mut big = [0u8; 8];
            f.read_exact(&mut big).ok()?;
            size = u64::from_be_bytes(big);
            head = 16;
        } else if size == 0 {
            size = end - at;
        }
        if size < head {
            return None;
        }
        if &h[4..8] == kind {
            return Some((at + head, at + size));
        }
        at += size;
    }
    None
}

/// Where a clip's thumbnail is kept (it changes when the clip does).
pub fn thumb_path(c: &Clip) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    c.path.hash(&mut h);
    c.size.hash(&mut h);
    c.modified.hash(&mut h);
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Revka").join("Thumbnails").join(format!("{:016x}.png", h.finish()))
}

/// A clip's separate sound tracks (when they were kept apart): their names, in the clip's order
/// after the mix, and the volumes chosen in the editor (1.0 = as recorded). Kept next to the
/// thumbnails, by the clip's path.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct TrackInfo {
    pub names: Vec<String>,
    /// Each track's source ("game", "mic", "discord", or an app's program name), for its icon.
    pub keys: Vec<String>,
    pub volumes: Vec<f32>,
    /// 2: the tracks are stored in order (the mix first). Clips saved before that (no file, or
    /// an older one) have them last to first.
    pub v: u32,
}

impl TrackInfo {
    /// The sound tracks are stored last to first (saved before the order was fixed).
    pub fn flipped(&self) -> bool {
        self.v < 2
    }
}

pub fn tracks_path(clip: &Path) -> PathBuf {
    side_path(clip, "tracks.json")
}

/// A small file kept for a clip (by its path) next to the thumbnails.
fn side_path(clip: &Path, what: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    clip.hash(&mut h);
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Revka").join("Thumbnails").join(format!("{:016x}-{what}", h.finish()))
}

/// Revka has made this clip smaller (or found it already small).
pub fn is_smaller(clip: &Path) -> bool {
    side_path(clip, "smaller").exists()
}

pub fn mark_smaller(clip: &Path) {
    let p = side_path(clip, "smaller");
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, b"");
}

/// Kept: never removed to make room (Replay settings, Storage).
pub fn is_kept(clip: &Path) -> bool {
    side_path(clip, "kept").exists()
}

pub fn set_kept(clip: &Path, on: bool) {
    let p = side_path(clip, "kept");
    if on {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, b"");
    } else {
        let _ = std::fs::remove_file(p);
    }
}

pub fn load_tracks(clip: &Path) -> Option<TrackInfo> {
    serde_json::from_str(&std::fs::read_to_string(tracks_path(clip)).ok()?).ok()
}

pub fn save_tracks(clip: &Path, t: &TrackInfo) {
    let p = tracks_path(clip);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(text) = serde_json::to_string(t) {
        let _ = std::fs::write(p, text);
    }
}

/// The timeline's pictures: how many, and their size.
pub const STRIP_PICS: usize = 16;
pub const STRIP_W: usize = 160;
pub const STRIP_H: usize = 90;

/// Where a clip's timeline pictures are kept (next to its thumbnail).
pub fn strip_path(c: &Clip) -> PathBuf {
    let t = thumb_path(c);
    t.with_file_name(format!("{}-strip.png", t.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()))
}

/// Puts the pictures (RGBA) side by side in one PNG.
pub fn save_strip(pics: &[Vec<u8>], out: &Path) -> bool {
    let Some(mut pm) = tiny_skia::Pixmap::new((STRIP_W * pics.len()) as u32, STRIP_H as u32) else { return false };
    let row = STRIP_W * pics.len() * 4;
    let data = pm.data_mut();
    for (i, pic) in pics.iter().enumerate() {
        for y in 0..STRIP_H {
            let src = &pic[y * STRIP_W * 4..(y + 1) * STRIP_W * 4];
            let o = y * row + i * STRIP_W * 4;
            data[o..o + STRIP_W * 4].copy_from_slice(src);
        }
    }
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    pm.save_png(out).is_ok()
}

/// Makes the thumbnail if it's missing; false when it can't be made.
pub fn make_thumb(c: &Clip) -> bool {
    let out = thumb_path(c);
    if out.exists() {
        return true;
    }
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    #[cfg(windows)]
    {
        super::win::thumbnail(&c.path, &out)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Saves BGRA pixels (top row first) as a 320×180 PNG, fitted and centred.
pub fn save_thumb(bgra: &[u8], w: usize, h: usize, stride: usize, out: &Path) -> bool {
    const TW: usize = 320;
    const TH: usize = 180;
    let Some(mut pm) = tiny_skia::Pixmap::new(TW as u32, TH as u32) else { return false };
    pm.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 255));
    if w == 0 || h == 0 {
        return false;
    }
    // Cover: fill the 16:9 frame, cropping the longer side.
    let k = (w as f64 / TW as f64).min(h as f64 / TH as f64);
    let (ox, oy) = ((w as f64 - TW as f64 * k) / 2.0, (h as f64 - TH as f64 * k) / 2.0);
    let data = pm.data_mut();
    for ty in 0..TH {
        for tx in 0..TW {
            // A small box filter: the average of a 2×2 grid inside the source area.
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for (sx, sy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                let x = ((ox + (tx as f64 + sx) * k) as usize).min(w - 1);
                let y = ((oy + (ty as f64 + sy) * k) as usize).min(h - 1);
                let i = y * stride + x * 4;
                if i + 2 < bgra.len() {
                    b += bgra[i] as u32;
                    g += bgra[i + 1] as u32;
                    r += bgra[i + 2] as u32;
                }
            }
            let o = (ty * TW + tx) * 4;
            data[o] = (r / 4) as u8;
            data[o + 1] = (g / 4) as u8;
            data[o + 2] = (b / 4) as u8;
            data[o + 3] = 255;
        }
    }
    pm.save_png(out).is_ok()
}

/// "4:59" or "1:02:03".
pub fn length_text(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb < 1.0 {
        "under 1 MB".into()
    } else if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// Moves a clip to the Recycle Bin (on Windows), with its thumbnail.
pub fn delete(c: &Clip) -> Result<(), String> {
    let _ = std::fs::remove_file(thumb_path(c));
    let _ = std::fs::remove_file(strip_path(c));
    let _ = std::fs::remove_file(tracks_path(&c.path));
    let _ = std::fs::remove_file(side_path(&c.path, "smaller"));
    let _ = std::fs::remove_file(side_path(&c.path, "kept"));
    crate::links::forget(&c.path);
    #[cfg(windows)]
    {
        super::win::recycle(&c.path)
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(&c.path).map_err(|e| e.to_string())
    }
}

/// Renames a clip in its folder; returns the new path.
pub fn rename(c: &Clip, name: &str) -> Result<PathBuf, String> {
    let clean: String = name.trim().chars().map(|ch| if r#"\/:*?"<>|"#.contains(ch) { ' ' } else { ch }).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return Err("The name can't be empty.".into());
    }
    let to = c.path.with_file_name(format!("{clean}.mp4"));
    if to.exists() {
        return Err("A clip with that name is already there.".into());
    }
    std::fs::rename(&c.path, &to).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(thumb_path(c));
    let _ = std::fs::remove_file(strip_path(c));
    let _ = std::fs::rename(tracks_path(&c.path), tracks_path(&to));
    let _ = std::fs::rename(side_path(&c.path, "smaller"), side_path(&to, "smaller"));
    let _ = std::fs::rename(side_path(&c.path, "kept"), side_path(&to, "kept"));
    crate::links::moved(&c.path, &to);
    // Still waiting to be made smaller: under its new name.
    if super::queue().contains(&c.path) {
        super::queue_remove(&c.path);
        super::queue_add(&to);
    }
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days() {
        assert_eq!(day_in_name("FiveM 2026-12-21 21-05-33").as_deref(), Some("2026-12-21"));
        assert_eq!(day_label("2026-12-21", "2026-12-21"), "Today");
        assert_eq!(day_label("2026-12-20", "2026-12-21"), "Yesterday");
        assert_eq!(day_label("2026-11-24", "2026-12-21"), "24 Nov 2026");
        assert_eq!(utc_day(0), "1970-01-01");
    }
}
