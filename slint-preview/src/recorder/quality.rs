//! Recording quality: the presets, the Custom choices, what they cost the PC and how much space
//! clips take. Shared by the Quality tab and the recorder.

use super::ReplayConf;

/// (name, height, frames a second, Mbps for H.264)
pub const PRESETS: [(&str, u32, u32, u32); 3] = [("Low", 720, 30, 6), ("Standard", 1080, 60, 12), ("High", 1080, 60, 20)];
pub const CUSTOM: u32 = 3;
/// Custom heights; 0 is the screen's own size.
pub const HEIGHTS: [u32; 5] = [0, 720, 1080, 1440, 2160];
pub const RATES: [u32; 4] = [30, 60, 120, 144];
pub const BITRATES: [u32; 9] = [5, 10, 15, 20, 30, 40, 50, 70, 100];
/// H.264, H.265, AV1.
pub const CODECS: [&str; 3] = ["H.264", "H.265 (HEVC)", "AV1"];

/// What a recording will be: (height, fps, Mbps). Presets need less bitrate with H.265 and AV1.
pub fn settings(c: &ReplayConf) -> (u32, u32, u32) {
    if c.preset >= CUSTOM {
        return (c.height, c.fps.max(10), c.mbps.max(1));
    }
    let (_, h, f, m) = PRESETS[c.preset.min(2) as usize];
    (h, f, (m as f64 * codec_factor(c.codec)).round() as u32)
}

/// The bitrate a codec needs for the same picture as H.264: H.265 about 40 % less, AV1 about half
/// (so 1080p60 is 20 Mbps in H.264, 12 in H.265 and 10 in AV1, Medal's own figure for it).
pub fn codec_factor(codec: u32) -> f64 {
    match codec {
        1 => 0.6,
        2 => 0.5,
        _ => 1.0,
    }
}

/// The size recorded from a picture of `sw`×`sh`: the chosen height (never bigger than the
/// picture), the same shape, even numbers for the encoder, at most 4K.
pub fn out_size(sw: u32, sh: u32, height: u32) -> (u32, u32) {
    let (sw, sh) = (sw.max(16), sh.max(16));
    let h = if height == 0 { sh } else { height.min(sh) };
    let w = (sw as f64 * h as f64 / sh as f64).round() as u32;
    let k = (3840.0 / w as f64).min(2160.0 / h as f64).min(1.0);
    (((w as f64 * k) as u32) & !1, ((h as f64 * k) as u32) & !1)
}

/// AV1 encoders pad the picture to whole 16-line blocks and don't mark the padding to be cut off
/// (1080 came out 1082 or 1088 lines tall). For AV1 the height goes down to a multiple of 16 and the
/// width stays a multiple of 64 (AMD's AV1 encoder stopped answering at 1904 wide): 1920×1080 →
/// 1920×1072 (0.7 % squeezed, not visible); 720p and 1440p stay as they are.
pub fn av1_size(w: u32, h: u32) -> (u32, u32) {
    if w % 64 == 0 && h % 16 == 0 {
        return (w, h);
    }
    let h16 = (h & !15).max(16);
    let w64 = ((w as f64 * h16 as f64 / h as f64 / 64.0).round() as u32 * 64).max(64);
    (w64, h16)
}

/// Bytes a clip of `secs` takes (picture and sound).
pub fn clip_bytes(mbps: u32, secs: u32) -> u64 {
    (mbps as u64 * 1_000_000 + 160_000) / 8 * secs as u64
}

/// "75 MB", "1.1 GB".
pub fn bytes_text(b: u64) -> String {
    super::library::size_text(b)
}

/// How hard the graphics card's encoder works, from pixels a second against 1080p at 60:
/// 0 light, 1 moderate, 2 heavy (it may drop frames).
pub fn encoder_load(w: u32, h: u32, fps: u32) -> u32 {
    let r = w as f64 * h as f64 * fps as f64 / (1920.0 * 1080.0 * 60.0);
    if r <= 1.05 {
        0
    } else if r <= 2.3 {
        1
    } else {
        2
    }
}

/// The cost notes under the choices: (text, level 0 fine / 1 amber / 2 red).
pub fn costs(c: &ReplayConf, screen: (u32, u32)) -> Vec<(String, u32)> {
    let (height, fps, mbps) = settings(c);
    let (w, h) = out_size(screen.0, screen.1, height);
    let mut out = Vec::new();
    let load = encoder_load(w, h, fps);
    let who = if c.cpu_encoder { "the processor (CPU)" } else { "the graphics card's video encoder" };
    out.push((
        match (load, c.cpu_encoder) {
            (_, true) => format!("{w}×{h} at {fps} fps on {who}: this takes CPU cores from your game."),
            (0, _) => format!("{w}×{h} at {fps} fps: light work for {who}."),
            (1, _) => format!("{w}×{h} at {fps} fps: more work for {who}, and more video memory."),
            _ => format!("{w}×{h} at {fps} fps: heavy for {who}. Some cards can't keep up and drop frames."),
        },
        if c.cpu_encoder { 2 } else { load },
    ));
    let per_min = clip_bytes(mbps, 60);
    out.push((
        format!("{mbps} Mbps: {} a minute on the disk. Bitrate costs space, not speed.", bytes_text(per_min)),
        if mbps >= 70 {
            2
        } else if mbps >= 40 {
            1
        } else {
            0
        },
    ));
    if c.cache_in_memory {
        let mem = memory_bytes(c);
        out.push((format!("While you play, about {} of RAM holds the recording (Settings › Cache).", bytes_text(mem)), memory_level(mem, ram_total())));
    } else {
        let cache = clip_bytes(mbps, c.seconds + 2 * super::SEGMENT_SECS);
        out.push((format!("While you play, the cache folder holds about {} (the clip length and a few seconds).", bytes_text(cache)), 0));
    }
    out
}

/// RAM the cache takes when it's kept in memory: the clip length and the pieces kept around it,
/// plus the piece being written and the next one, each with room set aside.
pub fn memory_bytes(c: &ReplayConf) -> u64 {
    let (_, _, mbps) = settings(c);
    clip_bytes(mbps, c.seconds + 2 * super::SEGMENT_SECS) + clip_bytes(mbps, super::SEGMENT_SECS) * 5 / 2
}

/// The PC's RAM (bytes), 0 when unknown.
pub fn ram_total() -> u64 {
    crate::tools::memory::read().total
}

/// 0 fine, 1 amber, 2 red: the share of the PC's RAM the cache in memory would take.
pub fn memory_level(bytes: u64, total: u64) -> u32 {
    let share = if total == 0 { 0.0 } else { bytes as f64 / total as f64 };
    if share < 0.04 && bytes < 400_000_000 {
        0
    } else if share < 0.10 && bytes < 1_500_000_000 {
        1
    } else {
        2
    }
}

/// Free space and whether it's an SSD, for the drive a folder is on.
pub fn drive_info(dir: &std::path::Path) -> (Option<u64>, Option<bool>) {
    let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() else { return (None, None) };
    let d = dir.display().to_string().to_lowercase();
    match disks.iter().filter(|k| d.starts_with(&k.mount_point().display().to_string().to_lowercase())).max_by_key(|k| k.mount_point().as_os_str().len()) {
        Some(k) => (
            Some(k.available_space()),
            match k.kind() {
                sysinfo::DiskKind::SSD => Some(true),
                sysinfo::DiskKind::HDD => Some(false),
                _ => None,
            },
        ),
        None => (None, None),
    }
}

/// Settings › Cache: what each place costs with the chosen quality and clip length.
pub fn cache_costs(c: &ReplayConf) -> Vec<(String, u32)> {
    let (_, _, mbps) = settings(c);
    let total = ram_total();
    let mem = memory_bytes(c);
    let disk = clip_bytes(mbps, c.seconds + 2 * super::SEGMENT_SECS);
    let hour = clip_bytes(mbps, 3600);
    let mut dir = c.cache_path();
    while !dir.exists() {
        match dir.parent() {
            Some(p) => dir = p.to_path_buf(),
            None => break,
        }
    }
    let (free, ssd) = drive_info(&dir);
    let share = if total > 0 {
        let p = mem as f64 * 100.0 / total as f64;
        format!(" ({} of your {} of RAM)", if p < 1.0 { "under 1 %".to_string() } else { format!("{p:.0} %") }, bytes_text(total))
    } else { String::new() };
    let mut out = Vec::new();
    if c.cache_in_memory {
        let level = memory_level(mem, total);
        out.push((format!("In memory: about {}{share} while you play, on top of what Revka uses to record (about 150 MB).", bytes_text(mem)), level));
        if level == 2 {
            out.push(("That's RAM your game can't use. A shorter clip, a lower bitrate or the disk costs far less.".into(), 2));
        }
        out.push(("Nothing is written to the disk until you save a clip.".into(), 0));
        out.push(("If Revka or the PC stops suddenly, what's in memory is gone (saved clips are safe).".into(), 0));
        out.push((format!("On the disk instead: about {disk} in the cache folder, almost no RAM.", disk = bytes_text(disk)), 0));
    } else {
        let room = free.is_some_and(|f| f < disk * 2);
        out.push((
            format!("On the disk: about {} in the cache folder while you play, and {} written for each hour of play. Almost no RAM.", bytes_text(disk), bytes_text(hour)),
            if room { 2 } else { 0 },
        ));
        if room {
            out.push(("The cache folder's drive is nearly full: choose another folder or free some space.".into(), 2));
        }
        match ssd {
            Some(true) => out.push(("The cache folder is on an SSD: fast enough for any bitrate.".into(), 0)),
            Some(false) if mbps >= 50 => out.push((format!("The cache folder is on a hard drive (HDD): at {mbps} Mbps it may not keep up while the game loads. An SSD or memory is better."), 1)),
            Some(false) => out.push(("The cache folder is on a hard drive (HDD): fine at this bitrate; an SSD is quieter and faster.".into(), 0)),
            None => {}
        }
        out.push((format!("In memory instead: about {}{share}, nothing written until you save.", bytes_text(mem)), memory_level(mem, total)));
    }
    out
}

/// The cache place to suggest: memory only when it's light for this PC.
pub fn cache_tip(c: &ReplayConf) -> String {
    let mem = memory_bytes(c);
    if memory_level(mem, ram_total()) == 0 {
        format!("Recommended: on the disk, or in memory (about {}) to keep the drive quiet.", bytes_text(mem))
    } else {
        format!("Recommended: on the disk. In memory would take about {} of RAM with your clip length and quality.", bytes_text(mem))
    }
}

/// The bitrate that looks good for a size, frame rate and codec: 20 Mbps for 1080p at 60 fps in
/// H.264, more for more pixels a second (not in proportion: bigger pictures compress better),
/// less for H.265 and AV1 (codec_factor). As the Custom choices around it: "15" or "10–15".
pub fn recommended_mbps(w: u32, h: u32, fps: u32, codec: u32) -> String {
    let r = w as f64 * h as f64 * fps as f64 / (1920.0 * 1080.0 * 60.0);
    let m = 20.0 * r.powf(0.75) * codec_factor(codec);
    let below = BITRATES.iter().rev().find(|b| **b as f64 <= m * 1.05).copied().unwrap_or(BITRATES[0]);
    let above = BITRATES.iter().find(|b| **b as f64 >= m * 0.95).copied().unwrap_or(BITRATES[BITRATES.len() - 1]);
    if below == above || above < below { below.to_string() } else { format!("{below}–{above}") }
}

/// One line under each Quality choice: what to pick for smooth recording and gameplay.
pub struct Tips {
    pub height: String,
    pub fps: String,
    pub mbps: String,
    pub encoder: String,
    pub gpu: String,
    pub codec: String,
    pub mode: String,
}

pub fn tips(c: &ReplayConf, screen: (u32, u32), codecs: [bool; 3]) -> Tips {
    let (height, fps, _) = settings(c);
    let (w, h) = out_size(screen.0, screen.1, height);
    let rec_h = if screen.1 <= 1080 { "your screen's own size".to_string() } else { "1080p (1440p on a recent card)".to_string() };
    let codec = if c.cpu_encoder { 0 } else { c.codec };
    Tips {
        height: format!("Recommended: {rec_h}. 4K only on the newest cards (RTX 40 or 50, RX 7000 or 9000)."),
        fps: "Recommended: 60 fps. 120 or 144 for fast shooters on a recent card (RTX 20 or newer, RX 6000 or newer, Intel Arc); older cards can drop frames.".into(),
        mbps: format!("Recommended for {w}×{h} at {fps} fps in {}: {} Mbps. More makes bigger files, not smoother games.", CODECS[codec.min(2) as usize], recommended_mbps(w, h, fps, codec)),
        encoder: "Recommended: graphics card; every card from the last few years has a video encoder, so the game keeps all its CPU cores. The processor only with 8 cores or more.".into(),
        gpu: "Recommended: Auto. On a laptop with two graphics cards it uses the fast one your game runs on.".into(),
        codec: if codecs[1] && codecs[2] {
            "Recommended: H.265, the same picture in about 40 % less space. AV1 is smaller again (about half of H.264); H.264 if you share clips with older PCs or apps.".into()
        } else if codecs[1] {
            "Recommended: H.265, the same picture in about 40 % less space. H.264 if you share clips with older PCs or apps. (AV1 needs an RTX 40, RX 7000 or Intel Arc card or newer.)".into()
        } else {
            "Recommended: H.264, the only one this graphics card can record.".into()
        },
        mode: "Recommended: variable. It's less work and smaller files; constant only for editors that need it.".into(),
    }
}

/// Free space on the drive a folder is on, in bytes.
pub fn free_space(dir: &std::path::Path) -> Option<u64> {
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    let d = dir.display().to_string().to_lowercase();
    disks
        .iter()
        .filter(|k| d.starts_with(&k.mount_point().display().to_string().to_lowercase()))
        .max_by_key(|k| k.mount_point().as_os_str().len())
        .map(|k| k.available_space())
}

/// "≈ 160 h" of clips that fit in `free` bytes.
pub fn hours_text(free: u64, mbps: u32) -> String {
    let h = free as f64 / clip_bytes(mbps, 3600) as f64;
    if h >= 10.0 {
        format!("{h:.0} h")
    } else {
        format!("{h:.1} h")
    }
}

/// The screen's size (the main monitor).
pub fn screen() -> (u32, u32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
        let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        if w > 0 && h > 0 {
            return (w as u32, h as u32);
        }
    }
    (1920, 1080)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(out_size(2560, 1440, 1080), (1920, 1080));
        assert_eq!(out_size(2560, 1440, 0), (2560, 1440));
        assert_eq!(out_size(1920, 1080, 2160), (1920, 1080));
        assert_eq!(out_size(3440, 1440, 1080), (2580, 1080));
        assert_eq!(av1_size(1920, 1080), (1920, 1072));
        assert_eq!(av1_size(2580, 1080), (2560, 1072));
        assert_eq!(av1_size(1280, 720), (1280, 720));
        assert_eq!(av1_size(2560, 1440), (2560, 1440));
        // 10 Mbps for a minute ≈ 76 MB.
        assert_eq!(clip_bytes(10, 60) / 1_000_000, 76);
        assert_eq!(encoder_load(1920, 1080, 60), 0);
        assert_eq!(encoder_load(2560, 1440, 144), 2);
    }
}
