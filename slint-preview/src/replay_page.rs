//! The Replay page: instant replay on or off, clip length, key, quality, and the two folders the
//! user chooses (where the recording is kept while playing, and where clips go).

use crate::recorder::{self, quality, ReplayConf, LENGTHS};
use crate::{CostLine, PresetRow, SourceRow};
use crate::settings::Settings;
use crate::AppWindow;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

fn to_ui(ui: &AppWindow, c: &ReplayConf) {
    ui.set_rp_on(c.enabled);
    ui.set_rp_length(LENGTHS.iter().position(|l| *l == c.seconds).unwrap_or(LENGTHS.len()) as i32);
    ui.set_rp_len_min((c.seconds / 60).to_string().into());
    ui.set_rp_len_sec(format!("{:02}", c.seconds % 60).into());
    ui.set_rp_key_label(c.key_name().into());
    fill_quality(ui, c);
    fill_sound(ui, c);
    ui.set_rp_compress(c.compress);
    ui.set_rp_compress_mode(if c.compress { c.compress_mode.min(1) as i32 } else { 2 });
    ui.set_rp_compressed(if c.compressed_dir.is_empty() { "".into() } else { c.compressed_dir.clone().into() });
    ui.set_rp_compress_level(c.compress_level.min(1) as i32);
    ui.set_rp_keep_originals(c.keep_originals);
    ui.set_rp_pictures(c.timeline_pictures);
    ui.set_rp_audio(c.audio);
    ui.set_rp_cache(c.cache_path().display().to_string().into());
    ui.set_rp_save(c.save_path().display().to_string().into());
    ui.set_rp_store_gb(c.storage_gb.min(1000) as i32);
    ui.set_rp_when_full(c.when_full.min(1) as i32);
    ui.set_rp_protect_kept(c.protect_kept);
    ui.set_rp_max_age_i(AGES.iter().position(|a| *a == c.max_age_days).unwrap_or(0) as i32);
    ui.set_rp_count_smaller(c.count_smaller);
    ui.set_rp_remind_i(REMINDS.iter().position(|a| *a == c.link_remind_mins).unwrap_or(3) as i32);
    ui.set_rp_cloud(c.cloud);
    ui.set_rp_cloud_delete(c.cloud_delete);
}

/// Replay settings: "Delete clips older than" (days) and "Remind me before a link runs out" (minutes).
const AGES: [u32; 5] = [0, 7, 14, 30, 90];
const REMINDS: [u32; 6] = [0, 10, 30, 60, 180, 1440];

fn from_ui(ui: &AppWindow, c: &mut ReplayConf) {
    c.enabled = ui.get_rp_on();
    c.seconds = match LENGTHS.get(ui.get_rp_length() as usize) {
        Some(l) => *l,
        // Custom: minutes and seconds, 5 s to 20 minutes.
        None => {
            let m: u32 = ui.get_rp_len_min().trim().parse().unwrap_or(0);
            let s: u32 = ui.get_rp_len_sec().trim().parse().unwrap_or(0);
            (m * 60 + s).clamp(5, recorder::MAX_SECONDS)
        }
    };
    c.audio = ui.get_rp_audio();
    let mode = ui.get_rp_compress_mode().clamp(0, 2) as u32;
    c.compress = mode != 2;
    if mode != 2 {
        c.compress_mode = mode;
    }
    c.compress_level = ui.get_rp_compress_level().clamp(0, 1) as u32;
    c.keep_originals = ui.get_rp_keep_originals();
    c.timeline_pictures = ui.get_rp_pictures();
    c.storage_gb = ui.get_rp_store_gb().clamp(0, 1000) as u32;
    c.when_full = ui.get_rp_when_full().clamp(0, 1) as u32;
    c.protect_kept = ui.get_rp_protect_kept();
    c.max_age_days = AGES[ui.get_rp_max_age_i().clamp(0, AGES.len() as i32 - 1) as usize];
    c.count_smaller = ui.get_rp_count_smaller();
    c.link_remind_mins = REMINDS[ui.get_rp_remind_i().clamp(0, REMINDS.len() as i32 - 1) as usize];
}

/// Wires the page and starts the recorder; the timer keeps the status line current.
pub fn wire(ui: &AppWindow, saved: Rc<RefCell<Settings>>, store: Rc<dyn Fn()>) -> slint::Timer {
    let conf = saved.borrow().replay.clone();
    to_ui(ui, &conf);
    recorder::start(&conf);

    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_rp_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let c = {
                let mut s = saved.borrow_mut();
                from_ui(&ui, &mut s.replay);
                s.replay.clone()
            };
            recorder::configure(&c);
            fill_quality(&ui, &c);
            store();
            storage_note(&ui, &c);
        });
    }
    {
        // The cloud's two switches, after the user agreed to their warning ("on", "delete-on").
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_rp_cloud_set(move |what| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut s = saved.borrow_mut();
                let r = &mut s.replay;
                match what.as_str() {
                    "on" => {
                        r.cloud = true;
                        r.cloud_since = crate::links::now();
                    }
                    "off" => {
                        r.cloud = false;
                        r.cloud_delete = false;
                    }
                    "delete-on" => r.cloud_delete = true,
                    "delete-off" => r.cloud_delete = false,
                    _ => return,
                }
                recorder::log(&format!("cloud: {what}"));
            }
            to_ui(&ui, &saved.borrow().replay);
            recorder::configure(&saved.borrow().replay);
            store();
            cloud_note(&ui);
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_choose(move |which| {
            let c = saved.borrow().replay.clone();
            if which == "compressed-clear" {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_rp_folder_chosen("compressed".into(), "".into());
                }
                return;
            }
            let (title, start) = match which.as_str() {
                "cache" => ("Choose where the replay recording is kept", c.cache_path()),
                "compressed" => ("Choose where smaller clips go", if c.compressed_dir.is_empty() { c.save_path() } else { PathBuf::from(&c.compressed_dir) }),
                _ => ("Choose where clips are saved", c.save_path()),
            };
            // The picker runs on its own thread; the answer comes back to this one.
            let weak = weak.clone();
            recorder::pick_folder(title, start, move |chosen| {
                let Some(dir) = chosen else { return };
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    ui.invoke_rp_folder_chosen(which, dir.into());
                });
            });
        });
    }
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_rp_folder_chosen(move |which, dir| {
            let Some(ui) = weak.upgrade() else { return };
            let c = {
                let mut s = saved.borrow_mut();
                if which == "cache" {
                    s.replay.cache_dir = dir.to_string();
                } else if which == "compressed" {
                    s.replay.compressed_dir = dir.to_string();
                } else {
                    s.replay.save_dir = dir.to_string();
                }
                s.replay.clone()
            };
            to_ui(&ui, &c);
            recorder::configure(&c);
            store();
        });
    }
    {
        let saved = saved.clone();
        ui.on_rp_open(move |which| {
            let c = saved.borrow().replay.clone();
            match which.as_str() {
                "last" => {
                    if let Some(p) = recorder::status().last_clip {
                        crate::tools::extra::show_in_explorer(&p.display().to_string());
                    }
                }
                w => {
                    let dir = match w {
                        "cache" => c.cache_path(),
                        "compressed" if !c.compressed_dir.is_empty() => PathBuf::from(&c.compressed_dir),
                        _ => c.save_path(),
                    };
                    let _ = std::fs::create_dir_all(&dir);
                    crate::tools::extra::open_folder(&dir.display().to_string());
                }
            }
        });
    }
    ui.on_rp_save_now(recorder::save_now);
    {
        let weak = ui.as_weak();
        ui.on_rp_key_start(move || {
            let Some(ui) = weak.upgrade() else { return };
            recorder::pause_key(true);
            ui.set_rp_key_note("".into());
            ui.set_rp_recording(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_rp_key_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            recorder::pause_key(false);
            ui.set_rp_key_note("".into());
            ui.set_rp_recording(false);
        });
    }
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_rp_key_pressed(move |text, ctrl, alt, shift, win| {
            let Some(ui) = weak.upgrade() else { return };
            if text.as_str() == "\u{1b}" {
                ui.invoke_rp_key_cancel();
                return;
            }
            let ptt = ui.get_rp_key_target() == "ptt";
            match recorder::key_from(&text, ctrl, alt, shift, win, ptt) {
                Ok(None) => {}
                Err(e) => ui.set_rp_key_note(e.into()),
                Ok(Some((mods, vk, label))) => {
                    let c = {
                        let mut s = saved.borrow_mut();
                        if ptt {
                            s.replay.ptt_mods = mods;
                            s.replay.ptt_vk = vk;
                            s.replay.ptt_label = label;
                        } else {
                            s.replay.key_mods = mods;
                            s.replay.key_vk = vk;
                            s.replay.key_label = label;
                            s.replay.hotkey = 0;
                        }
                        s.replay.clone()
                    };
                    recorder::configure(&c);
                    store();
                    ui.set_rp_recording(false);
                    ui.set_rp_key_note("".into());
                    ui.set_rp_key_label(c.key_name().into());
                    fill_sound(&ui, &c);
                    recorder::pause_key(false);
                }
            }
        });
    }

    wire_library(ui, saved.clone());
    wire_player(ui, saved.clone());
    wire_sound(ui, saved.clone(), store.clone());
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_rp_quality_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let c = {
                let mut s = saved.borrow_mut();
                quality_from_ui(&ui, &mut s.replay);
                s.replay.clone()
            };
            recorder::configure(&c);
            fill_quality(&ui, &c);
            store();
        });
    }
    // Storage limits: once at start (clips older than the limit set), then after each clip saved.
    enforce_storage(&saved.borrow().replay);
    storage_note(ui, &saved.borrow().replay);
    cloud_note(ui);
    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    let mut last_clip: Option<PathBuf> = None;
    let mut compressed = 0u32;
    let mut ticks = 0u32;
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        let Some(ui) = weak.upgrade() else { return };
        tick_library(&ui, &saved, &mut last_clip);
        // Every half minute: links about to run out.
        ticks = ticks.wrapping_add(1);
        if ticks % 60 == 1 {
            let mins = saved.borrow().replay.link_remind_mins;
            for l in crate::links::due(mins as u64 * 60) {
                let name = l.clip.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                crate::tray::inform("A link runs out soon", &format!("The {} link for {name} stops working in {}.", l.host, crate::links::left_text(&l).trim_end_matches(" left")));
            }
        }
        if ticks % 10 == 5 {
            cloud_tick(&ui, &saved);
        }
        let st = recorder::status();
        ui.set_rp_compress_progress(if st.compressing { st.compress_progress } else { -1.0 });
        // A clip was made smaller: its new size in the Library.
        if st.compress_done != compressed {
            compressed = st.compress_done;
            refresh(&ui, &saved);
        }
        ui.set_rp_status(if st.text.is_empty() || st.text == "Off" { "Instant replay is off. Turn it on in Settings.".into() } else { st.text.into() });
        ui.set_rp_running(st.running);
        ui.set_rp_compress_status(st.compress.clone().into());
        ui.set_rp_error(st.error.unwrap_or_default().into());
        ui.set_rp_last(st.last_clip.map(|p| p.display().to_string()).unwrap_or_default().into());
    });
    timer
}

// ------------------------------------------------------------------ library

use crate::recorder::library::{self, Clip};
use crate::ClipCard;
use slint::{Model, VecModel};
use std::collections::HashMap;
use std::path::PathBuf;

/// Clips shown at first, and added by "Show more" (keeps memory low: only these thumbnails load).
const PAGE: usize = 24;

#[derive(Default)]
struct Lib {
    /// The clips that pass the game filter, newest first.
    clips: Vec<Clip>,
    games: Vec<String>,
    shown: usize,
    width: f32,
    lengths: HashMap<PathBuf, String>,
    /// Thumbnails being made, so each is asked for once.
    making: std::collections::HashSet<PathBuf>,
    renaming: Option<usize>,
    loaded: bool,
    /// Clips waiting to be made smaller (shown as new).
    waiting: Vec<PathBuf>,
    /// The clip the "Make smaller" prompt is about.
    asking: Option<Clip>,
    /// Ticked clips, the filter ("all", "game:FiveM", "kept", "shared", "smaller", "new") and the search.
    selected: std::collections::HashSet<PathBuf>,
    filter: String,
    search: String,
    /// The share links, read with the clips.
    links: Vec<crate::links::Link>,
}

thread_local! {
    static LIB: RefCell<Lib> = RefCell::new(Lib::default());
    static MODEL: Rc<VecModel<ClipCard>> = Rc::new(VecModel::default());
}

static FOLDER_OVERRIDE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// For the screenshots: shows the clips in another folder (not saved).
pub fn show_folder(p: PathBuf) {
    *FOLDER_OVERRIDE.lock().unwrap() = Some(p);
}

/// Every clip in the save folder (and the folder for smaller clips), newest first.
fn all_clips(conf: &ReplayConf, over: Option<PathBuf>) -> Vec<Clip> {
    let save = over.clone().unwrap_or_else(|| conf.save_path());
    let mut all = library::scan(&save);
    // Smaller clips kept in their own folder show here too.
    if over.is_none() && !conf.compressed_dir.is_empty() {
        let other = PathBuf::from(&conf.compressed_dir);
        if other != save {
            let mut more = library::scan(&other);
            more.retain(|c| !all.iter().any(|a| a.path == c.path));
            all.extend(more);
            all.sort_by(|a, b| b.when.cmp(&a.when).then(b.modified.cmp(&a.modified)));
        }
    }
    all
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Reads the save folder again (only names, sizes and dates: quick).
fn refresh(ui: &AppWindow, saved: &Rc<RefCell<Settings>>) {
    let over = FOLDER_OVERRIDE.lock().unwrap().clone();
    let conf = saved.borrow().replay.clone();
    let mut all = all_clips(&conf, over.clone());
    let links = crate::links::load();
    // Clips only in the cloud (their file was removed) stay in the Library, through their link.
    let cloud_only = if over.is_none() { crate::links::cloud_only(&links) } else { Vec::new() };
    // Clips not made smaller yet are the "new" ones.
    let waiting = recorder::queue();
    let new_count = all.iter().filter(|c| waiting.contains(&c.path)).count();
    ui.set_rp_new_count(new_count as i32);
    if new_count == 0 {
        ui.set_rp_new_only(false);
    }

    // How much space they take, against the limit.
    let (mut kept_b, mut small_b, mut other_b) = (0u64, 0u64, 0u64);
    for c in all.iter() {
        if library::is_kept(&c.path) {
            kept_b += c.size;
        } else if library::is_smaller(&c.path) {
            small_b += c.size;
        } else {
            other_b += c.size;
        }
    }
    let total = kept_b + small_b + other_b;
    let limit = conf.storage_gb as f64 * GB;
    let base = if limit > 0.0 { limit } else { (total as f64).max(1.0) };
    ui.set_rp_store_limited(limit > 0.0);
    ui.set_rp_store_text(if limit > 0.0 { format!("{} of {} GB", library::size_text(total), conf.storage_gb) } else { format!("{} of clips", library::size_text(total)) }.into());
    ui.set_rp_store_kept((kept_b as f64 / base) as f32);
    ui.set_rp_store_smaller((small_b as f64 / base) as f32);
    ui.set_rp_store_other((other_b as f64 / base) as f32);
    let mut legend = Vec::new();
    for (n, b) in [("Kept", kept_b), ("Smaller", small_b), ("Other clips", other_b)] {
        if b > 0 {
            legend.push(format!("{n} {}", library::size_text(b)));
        }
    }
    ui.set_rp_store_legend(legend.join("    ").into());
    if !cloud_only.is_empty() {
        all.extend(cloud_only);
        all.sort_by(|a, b| b.when.cmp(&a.when).then(b.modified.cmp(&a.modified)));
    }

    // The filters, with how many clips each has.
    let mut games: Vec<String> = all.iter().map(|c| c.game.clone()).filter(|g| !g.is_empty()).collect();
    games.sort_by_key(|g| g.to_lowercase());
    games.dedup();
    let count = |f: &dyn Fn(&Clip) -> bool| all.iter().filter(|c| f(c)).count();
    let mut filters = vec![crate::LibFilter { key: "all".into(), label: format!("All {}", all.len()).into() }];
    for g in &games {
        filters.push(crate::LibFilter { key: format!("game:{g}").into(), label: format!("{g} {}", count(&|c| &c.game == g)).into() });
    }
    let extra: [(&str, &str, usize); 5] = [
        ("new", "New", new_count),
        ("cloud", "Cloud", count(&|c| crate::links::in_cloud(c, &links))),
        ("kept", "Kept", count(&|c| library::is_kept(&c.path))),
        ("shared", "Shared", count(&|c| crate::links::active(&c.path, &links).is_some())),
        ("smaller", "Smaller", count(&|c| library::is_smaller(&c.path))),
    ];
    for (k, n, c) in extra {
        if c > 0 {
            filters.push(crate::LibFilter { key: k.into(), label: format!("{n} {c}").into() });
        }
    }
    let mut filter = LIB.with(|l| l.borrow().filter.clone());
    if ui.get_rp_new_only() {
        filter = "new".into();
    }
    if !filters.iter().any(|f| f.key == filter.as_str()) {
        filter = "all".into();
    }
    ui.set_rp_filters(Rc::new(VecModel::from(filters)).into());
    ui.set_rp_filter(filter.clone().into());
    let search = LIB.with(|l| l.borrow().search.to_lowercase());
    all.retain(|c| {
        let pass = match filter.as_str() {
            "new" => waiting.contains(&c.path),
            "cloud" => crate::links::in_cloud(c, &links),
            "kept" => library::is_kept(&c.path),
            "shared" => crate::links::active(&c.path, &links).is_some(),
            "smaller" => library::is_smaller(&c.path),
            f => f.strip_prefix("game:").is_none_or(|g| c.game == g),
        };
        pass && (search.is_empty() || c.title.to_lowercase().contains(&search) || c.game.to_lowercase().contains(&search))
    });
    let clips = all;
    let shown_total: u64 = clips.iter().map(|c| c.size).sum();
    ui.set_rp_lib_summary(
        if clips.is_empty() { String::new() } else { format!("{} clip{} · {}", clips.len(), if clips.len() == 1 { "" } else { "s" }, library::size_text(shown_total)) }.into(),
    );
    ui.set_rp_lib_empty(clips.is_empty() && filter == "all" && search.is_empty());
    LIB.with(|l| {
        let mut l = l.borrow_mut();
        l.waiting = waiting;
        l.filter = filter;
        l.selected.retain(|p| clips.iter().any(|c| &c.path == p));
        l.clips = clips;
        l.games = games;
        l.links = links;
        l.shown = l.shown.max(PAGE);
        l.loaded = true;
    });
    update_sel(ui);
    relayout(ui);
}

/// The selection bar: how many clips are ticked, and whether they're all kept.
fn update_sel(ui: &AppWindow) {
    let (n, kept) = LIB.with(|l| {
        let l = l.borrow();
        (l.selected.len(), !l.selected.is_empty() && l.selected.iter().all(|p| library::is_kept(p)))
    });
    ui.set_rp_sel_count(n as i32);
    ui.set_rp_sel_kept(kept);
}

/// The ticked clips, newest first.
fn selected_clips() -> Vec<Clip> {
    LIB.with(|l| {
        let l = l.borrow();
        l.clips.iter().filter(|c| l.selected.contains(&c.path)).cloned().collect()
    })
}

/// The line under "Space for clips" in Replay settings.
fn storage_note(ui: &AppWindow, conf: &ReplayConf) {
    let used: u64 = all_clips(conf, None).iter().filter(|c| conf.count_smaller || !library::is_smaller(&c.path)).map(|c| c.size).sum();
    let free = recorder::quality::free_space(&conf.save_path()).map(|f| format!(", {} free on the drive", library::size_text(f))).unwrap_or_default();
    ui.set_rp_store_note(
        if conf.storage_gb == 0 { format!("No limit: clips can fill the drive. They take {} now{free}.", library::size_text(used)) } else { format!("Clips never take more than this. They take {} now{free}.", library::size_text(used)) }.into(),
    );
}

/// Applies the storage limits: clips older than the chosen age, then the oldest while over the
/// space (or only a notice, if the user chose that). Kept clips stay when protected. Deleted clips
/// go to the Recycle Bin.
fn enforce_storage(conf: &ReplayConf) {
    if conf.storage_gb == 0 && conf.max_age_days == 0 {
        return;
    }
    let mut all = all_clips(conf, None);
    // Oldest first.
    all.reverse();
    let protected = |c: &Clip| conf.protect_kept && library::is_kept(&c.path);
    let mut removed = Vec::new();
    if conf.max_age_days > 0 {
        let cut = crate::links::now().saturating_sub(conf.max_age_days as u64 * 86400);
        for c in all.iter().filter(|c| !protected(c) && c.modified < cut) {
            if library::delete(c).is_ok() {
                removed.push(c.path.clone());
            }
        }
        all.retain(|c| !removed.contains(&c.path));
    }
    if conf.storage_gb > 0 {
        let limit = (conf.storage_gb as f64 * GB) as u64;
        let counts = |c: &Clip| conf.count_smaller || !library::is_smaller(&c.path);
        let mut used: u64 = all.iter().filter(|c| counts(c)).map(|c| c.size).sum();
        if used > limit {
            if conf.when_full == 1 {
                crate::tray::inform("Clips are over their space", &format!("Clips take {}, over the {} GB set in Replay settings. Delete some, or raise the limit.", library::size_text(used), conf.storage_gb));
            } else {
                for c in all.iter().filter(|c| !protected(c) && counts(c)) {
                    if used <= limit {
                        break;
                    }
                    if library::delete(c).is_ok() {
                        used = used.saturating_sub(c.size);
                        removed.push(c.path.clone());
                    }
                }
            }
        }
    }
    if !removed.is_empty() {
        recorder::log(&format!("storage: moved {} clip(s) to the Recycle Bin", removed.len()));
        crate::tray::inform("Made room for new clips", &format!("{} old clip{} went to the Recycle Bin (Replay settings, Storage).", removed.len(), if removed.len() == 1 { "" } else { "s" }));
    }
}

/// Places the day headings and cards for the library's width.
fn relayout(ui: &AppWindow) {
    const GAP: f32 = 16.0;
    const MIN_W: f32 = 250.0;
    const HEAD: f32 = 40.0;
    let today = crate::recorder::today();
    let weak = ui.as_weak();
    let (cards, height, more) = LIB.with(|l| {
        let mut l = l.borrow_mut();
        let w = l.width.max(MIN_W);
        let cols = ((w + GAP) / (MIN_W + GAP)).floor().max(1.0);
        let cw = ((w - GAP * (cols - 1.0)) / cols).floor();
        let th = (cw * 9.0 / 16.0).floor();
        // The name and details sit over the picture.
        let ch = th;
        let mut out = Vec::new();
        let (mut y, mut col, mut day) = (0.0f32, 0.0f32, String::new());
        let shown = l.shown.min(l.clips.len());
        let mut want = Vec::new();
        for i in 0..shown {
            let c = l.clips[i].clone();
            if c.day != day {
                if col > 0.0 {
                    y += ch + GAP;
                    col = 0.0;
                }
                day = c.day.clone();
                out.push(ClipCard { header: true, id: -1, title: library::day_label(&day, &today).into(), x: 0.0, y, w, h: HEAD, ..Default::default() });
                y += HEAD;
            }
            let length = l.lengths.entry(c.path.clone()).or_insert_with(|| library::duration(&c.path).map(library::length_text).unwrap_or_default()).clone();
            let tp = library::thumb_path(&c);
            let thumb = if tp.exists() { slint::Image::load_from_path(&tp).ok() } else { None };
            let only_cloud = !c.path.exists();
            if thumb.is_none() && !only_cloud && !l.making.contains(&c.path) {
                l.making.insert(c.path.clone());
                want.push(c.clone());
            }
            // "FiveM 2026-12-21 21-05-33" shows as "FiveM", "21:05 · 1.1 GB" (a name given by
            // the user shows as it is).
            let time = c.when.get(11..16).map(|t| t.replace('-', ":")).unwrap_or_default();
            let shown_title = c.title.strip_suffix(c.when.as_str()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| c.title.clone());
            let mut info = vec![];
            if !time.is_empty() {
                info.push(time);
            }
            if !c.game.is_empty() && c.game != shown_title {
                info.push(c.game.clone());
            }
            if !length.is_empty() {
                info.push(length.clone());
            }
            info.push(library::size_text(c.size));
            let smaller = library::is_smaller(&c.path);
            let kept = library::is_kept(&c.path);
            let is_new = l.waiting.contains(&c.path);
            let link = crate::links::active(&c.path, &l.links);
            let (tag, tag_kind) = if only_cloud {
                ("Cloud".to_string(), 1)
            } else if is_new {
                ("New".to_string(), 1)
            } else if let Some(k) = &link {
                (if k.cloud { "In the cloud".to_string() } else if k.expires == 0 { "Link".to_string() } else { format!("Link, {}", crate::links::left_text(k)) }, 1)
            } else if kept {
                ("Kept".to_string(), 3)
            } else if smaller {
                ("Smaller".to_string(), 2)
            } else {
                (String::new(), 0)
            };
            let selected = l.selected.contains(&c.path);
            out.push(ClipCard {
                header: false,
                new: is_new,
                smaller,
                selected,
                kept,
                tag: tag.into(),
                tag_kind,
                id: i as i32,
                title: shown_title.into(),
                info: info.join(" · ").into(),
                length: length.into(),
                has_thumb: thumb.is_some(),
                thumb: thumb.unwrap_or_default(),
                x: col * (cw + GAP),
                y,
                w: cw,
                h: ch,
                th,
            });
            col += 1.0;
            if col >= cols {
                col = 0.0;
                y += ch + GAP;
            }
        }
        if col > 0.0 {
            y += ch + GAP;
        }
        let more = shown < l.clips.len();
        if more {
            y += 52.0;
        }
        // Thumbnails are made one at a time, away from the window, and shown as they're ready.
        if !want.is_empty() {
            let weak = weak.clone();
            std::thread::Builder::new()
                .name("thumbnails".into())
                .spawn(move || {
                    for c in want {
                        if library::make_thumb(&c) {
                            let (weak, path) = (weak.clone(), c.path.clone());
                            let _ = slint::invoke_from_event_loop(move || {
                                let tp = LIB.with(|l| l.borrow().clips.iter().position(|x| x.path == path).map(|i| (i, library::thumb_path(&l.borrow().clips[i]))));
                                let Some((i, tp)) = tp else { return };
                                let Ok(img) = slint::Image::load_from_path(&tp) else { return };
                                MODEL.with(|m| {
                                    for r in 0..m.row_count() {
                                        if let Some(mut card) = m.row_data(r) {
                                            if card.id == i as i32 && !card.header {
                                                card.thumb = img.clone();
                                                card.has_thumb = true;
                                                m.set_row_data(r, card);
                                            }
                                        }
                                    }
                                });
                                let _ = weak;
                            });
                        }
                    }
                })
                .ok();
        }
        (out, y, more)
    });
    MODEL.with(|m| m.set_vec(cards));
    ui.set_rp_lib_height(height);
    ui.set_rp_more(more);
}

/// Lets go of the cards and their thumbnails (when the library isn't on screen).
fn unload(ui: &AppWindow) {
    MODEL.with(|m| m.set_vec(Vec::new()));
    LIB.with(|l| {
        let mut l = l.borrow_mut();
        l.loaded = false;
        l.shown = PAGE;
        l.making.clear();
    });
    ui.set_rp_lib_height(0.0);
}

fn clip(i: i32) -> Option<Clip> {
    LIB.with(|l| l.borrow().clips.get(i as usize).cloned())
}

fn wire_library(ui: &AppWindow, saved: Rc<RefCell<Settings>>) {
    MODEL.with(|m| ui.set_rp_clips(m.clone().into()));
    {
        let weak = ui.as_weak();
        ui.on_rp_relayout(move |w| {
            let Some(ui) = weak.upgrade() else { return };
            let changed = LIB.with(|l| {
                let mut l = l.borrow_mut();
                let c = (l.width - w).abs() > 1.0;
                l.width = w;
                c
            });
            if changed && LIB.with(|l| l.borrow().loaded) {
                relayout(&ui);
            }
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_lib_refresh(move || {
            if let Some(ui) = weak.upgrade() {
                LIB.with(|l| l.borrow_mut().shown = PAGE);
                refresh(&ui, &saved);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_rp_show_more(move || {
            if let Some(ui) = weak.upgrade() {
                LIB.with(|l| l.borrow_mut().shown += PAGE);
                relayout(&ui);
            }
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_tab_picked(move |t| {
            let Some(ui) = weak.upgrade() else { return };
            close_player(&ui);
            if t == "library" {
                refresh(&ui, &saved);
            } else {
                unload(&ui);
            }
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_clip(move |i, what| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(c) = clip(i) else { return };
            if what != "select" && !c.path.exists() {
                cloud_clip_action(&ui, &[c], &what);
                refresh(&ui, &saved);
                return;
            }
            match what.as_str() {
                "select" => {
                    let on = LIB.with(|l| {
                        let mut l = l.borrow_mut();
                        if !l.selected.remove(&c.path) {
                            l.selected.insert(c.path.clone());
                            true
                        } else {
                            false
                        }
                    });
                    // Only the card's tick changes (the thumbnails stay loaded).
                    MODEL.with(|m| {
                        for r in 0..m.row_count() {
                            if let Some(mut card) = m.row_data(r) {
                                if card.id == i && !card.header {
                                    card.selected = on;
                                    m.set_row_data(r, card);
                                }
                            }
                        }
                    });
                    update_sel(&ui);
                }
                "play" => open_player(&ui, c),
                "show" => crate::tools::extra::show_in_explorer(&c.path.display().to_string()),
                "rename" => {
                    LIB.with(|l| l.borrow_mut().renaming = Some(i as usize));
                    ui.set_rp_rename_text(c.title.clone().into());
                    ui.set_rp_rename_note("".into());
                    ui.set_rp_renaming(true);
                }
                "smaller" => ask_smaller(&ui, c),
                "share" => ask_share(&ui, vec![c]),
                "delete" => {
                    recorder::queue_remove(&c.path);
                    match library::delete(&c) {
                        Ok(()) => crate::tray::inform("Clip deleted", &format!("{} is in the Recycle Bin.", c.title)),
                        Err(e) => ui.set_rp_error(e.into()),
                    }
                    refresh(&ui, &saved);
                }
                _ => {}
            }
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_filter_picked(move |key| {
            let Some(ui) = weak.upgrade() else { return };
            if key != "new" {
                ui.set_rp_new_only(false);
            }
            LIB.with(|l| {
                let mut l = l.borrow_mut();
                l.filter = key.to_string();
                l.shown = PAGE;
            });
            refresh(&ui, &saved);
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_search_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            LIB.with(|l| {
                let mut l = l.borrow_mut();
                l.search = ui.get_rp_search().trim().to_string();
                l.shown = PAGE;
            });
            refresh(&ui, &saved);
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_sel(move |what| {
            let Some(ui) = weak.upgrade() else { return };
            let (chosen, cloud): (Vec<Clip>, Vec<Clip>) = selected_clips().into_iter().partition(|c| c.path.exists());
            if !cloud.is_empty() && matches!(what.as_str(), "share" | "delete") {
                cloud_clip_action(&ui, &cloud, &what);
                if chosen.is_empty() {
                    if what == "delete" {
                        LIB.with(|l| l.borrow_mut().selected.clear());
                    }
                    refresh(&ui, &saved);
                    return;
                }
            }
            match what.as_str() {
                "clear" => LIB.with(|l| l.borrow_mut().selected.clear()),
                "keep" => {
                    let all_kept = chosen.iter().all(|c| library::is_kept(&c.path));
                    for c in &chosen {
                        library::set_kept(&c.path, !all_kept);
                    }
                }
                "share" => {
                    if !chosen.is_empty() {
                        ask_share(&ui, chosen);
                    }
                    return;
                }
                "smaller" => {
                    let todo: Vec<Clip> = chosen.into_iter().filter(|c| !library::is_smaller(&c.path)).collect();
                    match todo.len() {
                        0 => crate::tray::inform("Already smaller", "These clips were made smaller already."),
                        1 => {
                            ask_smaller(&ui, todo[0].clone());
                            return;
                        }
                        n => {
                            let level = recorder::conf().compress_level.min(1);
                            for c in &todo {
                                recorder::queue_remove(&c.path);
                                recorder::make_smaller(&c.path, level);
                            }
                            crate::tray::inform("Making clips smaller", &format!("{n} clips are being made smaller. You can keep using Revka."));
                        }
                    }
                }
                "rename" => {
                    if let Some(c) = chosen.first() {
                        let i = LIB.with(|l| l.borrow().clips.iter().position(|x| x.path == c.path));
                        if let Some(i) = i {
                            ui.invoke_rp_clip(i as i32, "rename".into());
                        }
                    }
                    return;
                }
                "show" => {
                    if let Some(c) = chosen.first() {
                        crate::tools::extra::show_in_explorer(&c.path.display().to_string());
                    }
                    return;
                }
                "delete" => {
                    let mut failed = None;
                    for c in &chosen {
                        recorder::queue_remove(&c.path);
                        if let Err(e) = library::delete(c) {
                            failed = Some(e);
                        }
                    }
                    match failed {
                        Some(e) => ui.set_rp_error(e.into()),
                        None => crate::tray::inform(if chosen.len() == 1 { "Clip deleted" } else { "Clips deleted" }, &format!("{} in the Recycle Bin.", if chosen.len() == 1 { "It's".to_string() } else { format!("{} clips are", chosen.len()) })),
                    }
                    LIB.with(|l| l.borrow_mut().selected.clear());
                }
                _ => return,
            }
            refresh(&ui, &saved);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_rp_upload(move |id, what| {
            if let Some(ui) = weak.upgrade() {
                upload_action(&ui, id, &what);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_rp_share(move |what| {
            if let Some(ui) = weak.upgrade() {
                share_action(&ui, &what);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_rp_smaller_level_changed(move || {
            if let Some(ui) = weak.upgrade() {
                smaller_text(&ui);
            }
        });
        let weak = ui.as_weak();
        ui.on_rp_smaller_done(move |ok| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_rp_smaller_open(false);
            let Some(c) = LIB.with(|l| l.borrow_mut().asking.take()) else { return };
            if !ok {
                return;
            }
            // The file is replaced: the editor lets go of it first.
            if PLAYING.with(|p| p.borrow().as_ref().is_some_and(|p| p.clip.path == c.path)) {
                close_player(&ui);
            }
            recorder::queue_remove(&c.path);
            recorder::make_smaller(&c.path, ui.get_rp_smaller_level().clamp(0, 1) as u32);
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_new_action(move |what| {
            let Some(ui) = weak.upgrade() else { return };
            match what.as_str() {
                "show" => ui.set_rp_new_only(!ui.get_rp_new_only()),
                "smaller" => {
                    // Done reviewing: make them smaller once the PC is free (not during a game).
                    recorder::COMPRESS_GO.store(true, std::sync::atomic::Ordering::Relaxed);
                    recorder::COMPRESS_NOW.store(true, std::sync::atomic::Ordering::Relaxed);
                    ui.set_rp_new_only(false);
                    ui.set_rp_new_hidden(true);
                }
                _ => ui.set_rp_new_hidden(true),
            }
            LIB.with(|l| l.borrow_mut().shown = PAGE);
            refresh(&ui, &saved);
        });
    }
    {
        let (weak, saved) = (ui.as_weak(), saved.clone());
        ui.on_rp_rename_done(move |ok| {
            let Some(ui) = weak.upgrade() else { return };
            let which = LIB.with(|l| l.borrow().renaming);
            if ok {
                let Some(c) = which.and_then(|i| clip(i as i32)) else { return };
                if let Err(e) = library::rename(&c, &ui.get_rp_rename_text()) {
                    ui.set_rp_rename_note(e.into());
                    return;
                }
            }
            LIB.with(|l| l.borrow_mut().renaming = None);
            ui.set_rp_renaming(false);
            if ok {
                refresh(&ui, &saved);
            }
        });
    }
}

/// Called every half second: loads the library when it comes on screen, lets it go when it
/// leaves, and adds a clip just saved.
fn tick_library(ui: &AppWindow, saved: &Rc<RefCell<Settings>>, last: &mut Option<PathBuf>) {
    let showing = ui.get_page() == "replay" && ui.get_rp_tab() == "library";
    let loaded = LIB.with(|l| l.borrow().loaded);
    if showing && !loaded {
        refresh(ui, saved);
    } else if !showing && loaded {
        unload(ui);
    }
    let newest = recorder::status().last_clip;
    if newest != *last {
        *last = newest;
        if showing {
            refresh(ui, saved);
        }
    }
}

// ------------------------------------------------------------------ quality

thread_local! {
    /// The codec each entry of the codec dropdown stands for.
    static CODEC_MAP: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

fn res_label(h: u32, screen: (u32, u32)) -> String {
    match h {
        0 => format!("{}×{}", screen.0, screen.1),
        2160 => "4K".into(),
        h => format!("{h}p"),
    }
}

fn length_label(secs: u32) -> String {
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s} seconds"),
        (1, 0) => "1 minute".into(),
        (m, 0) => format!("{m} minutes"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// Fills the Quality tab from the settings.
fn fill_quality(ui: &AppWindow, c: &ReplayConf) {
    // A codec this card can't record shows (and costs) as H.264, as the recorder will use it.
    let weak = ui.as_weak();
    let hw = recorder::card_codecs_soon(&c.adapter, move || {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                fill_quality(&ui, &recorder::conf());
            }
        });
    });
    let mut c = c.clone();
    if c.cpu_encoder || !hw[c.codec.min(2) as usize] {
        c.codec = 0;
    }
    let c = &c;
    let screen = quality::screen();
    let mut dir = c.save_path();
    while !dir.exists() {
        match dir.parent() {
            Some(p) => dir = p.to_path_buf(),
            None => break,
        }
    }
    let free = quality::free_space(&dir);
    let mut rows = Vec::new();
    for i in 0..4u32 {
        let mut probe = c.clone();
        probe.preset = i;
        let (h, f, m) = quality::settings(&probe);
        let name = if i == quality::CUSTOM { "Custom" } else { quality::PRESETS[i as usize].0 };
        rows.push(PresetRow {
            name: name.into(),
            looks: format!("{} · {f} fps · {m} Mbps", res_label(h, screen)).into(),
            size: format!("≈ {}", quality::bytes_text(quality::clip_bytes(m, c.seconds))).into(),
            fits: free.map(|b| format!("≈ {} fit", quality::hours_text(b, m))).unwrap_or_default().into(),
            recommended: i == 2,
        });
    }
    ui.set_rp_presets(Rc::new(VecModel::from(rows)).into());
    ui.set_rp_preset(c.preset.min(3) as i32);
    let heights: Vec<slint::SharedString> = quality::HEIGHTS
        .iter()
        .map(|h| match h {
            0 => format!("Your screen ({}×{})", screen.0, screen.1),
            1080 => "1080p (Full HD)".into(),
            1440 => "1440p (QHD)".into(),
            2160 => "2160p (4K)".into(),
            h => format!("{h}p"),
        })
        .map(Into::into)
        .collect();
    ui.set_rp_height_items(Rc::new(VecModel::from(heights)).into());
    ui.set_rp_height_i(quality::HEIGHTS.iter().position(|h| *h == c.height).unwrap_or(2) as i32);
    ui.set_rp_fps_i(quality::RATES.iter().position(|f| *f == c.fps).unwrap_or(1) as i32);
    ui.set_rp_mbps_i(quality::BITRATES.iter().position(|m| *m == c.mbps).unwrap_or(4) as i32);
    let costs: Vec<CostLine> = quality::costs(c, screen).into_iter().map(|(t, l)| CostLine { text: t.into(), level: l as i32 }).collect();
    ui.set_rp_costs(Rc::new(VecModel::from(costs)).into());
    // Settings › Cache: the place and what each costs with this quality.
    ui.set_rp_cache_mem(i32::from(c.cache_in_memory));
    let cache: Vec<CostLine> = quality::cache_costs(c).into_iter().map(|(t, l)| CostLine { text: t.into(), level: l as i32 }).collect();
    ui.set_rp_cache_costs(Rc::new(VecModel::from(cache)).into());
    ui.set_rp_cache_tip(quality::cache_tip(c).into());
    ui.set_rp_length_text(length_label(c.seconds).into());
    // Encoding.
    ui.set_rp_encoder(i32::from(c.cpu_encoder));
    let mut gpus = vec![slint::SharedString::from("Auto (your game's card)")];
    let cards = recorder::adapters();
    gpus.extend(cards.iter().map(|n| slint::SharedString::from(n.as_str())));
    ui.set_rp_gpus(Rc::new(VecModel::from(gpus)).into());
    ui.set_rp_gpu(cards.iter().position(|n| *n == c.adapter).map_or(0, |i| i as i32 + 1));
    // Codecs: H.264 always; H.265 and AV1 when the graphics card can record them.
    let mut map = vec![0u32];
    if !c.cpu_encoder {
        for k in [1u32, 2] {
            if hw[k as usize] {
                map.push(k);
            }
        }
    }
    let names: Vec<slint::SharedString> = map.iter().map(|k| slint::SharedString::from(quality::CODECS[*k as usize])).collect();
    ui.set_rp_codecs(Rc::new(VecModel::from(names)).into());
    let codec = if map.contains(&c.codec) { c.codec } else { 0 };
    ui.set_rp_codec_i(map.iter().position(|k| *k == codec).unwrap_or(0) as i32);
    ui.set_rp_codec_note(
        match codec {
            1 if recorder::hevc_playable() => "About 40 % smaller than H.264 for the same quality.".into(),
            1 => "About 40 % smaller than H.264, but Windows needs the HEVC Video Extensions (Microsoft Store) to play these clips and show their pictures.".into(),
            2 => "The smallest files. Plays in Windows 11's Media Player and modern browsers.".into(),
            _ if !hw[1] && !c.cpu_encoder => "H.264 plays in every app. (This graphics card can't record H.265 or AV1.)".to_string(),
            _ => "H.264 plays in every app.".to_string(),
        }
        .into(),
    );
    CODEC_MAP.with(|m| *m.borrow_mut() = map);
    ui.set_rp_cfr_i(i32::from(c.cfr));
    // What to pick for smooth recording and gameplay, under each choice.
    let t = quality::tips(c, screen, hw);
    ui.set_rp_tip_height(t.height.into());
    ui.set_rp_tip_fps(t.fps.into());
    ui.set_rp_tip_mbps(t.mbps.into());
    ui.set_rp_tip_encoder(t.encoder.into());
    ui.set_rp_tip_gpu(t.gpu.into());
    ui.set_rp_tip_codec(t.codec.into());
    ui.set_rp_tip_mode(t.mode.into());
}

/// Reads the Quality tab's choices into the settings.
fn quality_from_ui(ui: &AppWindow, c: &mut ReplayConf) {
    c.preset = ui.get_rp_preset().clamp(0, 3) as u32;
    c.height = quality::HEIGHTS.get(ui.get_rp_height_i().max(0) as usize).copied().unwrap_or(1080);
    c.fps = quality::RATES.get(ui.get_rp_fps_i().max(0) as usize).copied().unwrap_or(60);
    c.mbps = quality::BITRATES.get(ui.get_rp_mbps_i().max(0) as usize).copied().unwrap_or(30);
    c.cpu_encoder = ui.get_rp_encoder() == 1;
    let cards = recorder::adapters();
    c.adapter = match ui.get_rp_gpu() {
        i if i > 0 => cards.get(i as usize - 1).cloned().unwrap_or_default(),
        _ => String::new(),
    };
    c.codec = CODEC_MAP.with(|m| m.borrow().get(ui.get_rp_codec_i().max(0) as usize).copied().unwrap_or(0));
    if c.cpu_encoder {
        c.codec = 0;
    }
    c.cfr = ui.get_rp_cfr_i() == 1;
    c.cache_in_memory = ui.get_rp_cache_mem() == 1;
}

// ------------------------------------------------------------------ sound

thread_local! {
    /// The source each row of the list stands for.
    static SRC_KEYS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static SRC_MODEL: Rc<VecModel<SourceRow>> = Rc::new(VecModel::default());
    /// Microphone ids, in the dropdown's order after "Windows default".
    static MIC_IDS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    /// Apps' icons, loaded once.
    static APP_ICONS: RefCell<HashMap<String, slint::Image>> = RefCell::new(HashMap::new());
}

/// How a sound source shows: its name, a built-in icon, and the app's own icon when it has one.
fn source_look(key: &str, name: &str) -> (String, &'static str, Option<slint::Image>) {
    match key {
        "game" => ("Game audio".into(), "gamepad-2", None),
        "mic" => ("Microphone".into(), "mic", None),
        "all" => (name.to_string(), "volume", None),
        _ => {
            // Only a found picture is kept: the file may be saved later, once the app plays sound.
            let icon = APP_ICONS.with(|m| {
                let mut m = m.borrow_mut();
                if let Some(i) = m.get(key) {
                    return Some(i.clone());
                }
                let i = crate::appicons::icon_file(key).filter(|p| p.exists()).and_then(|p| slint::Image::load_from_path(&p).ok())?;
                m.insert(key.to_string(), i.clone());
                Some(i)
            });
            // Older lists kept the program's name ("steam"): capital first letter.
            let mut shown = name.to_string();
            if shown == shown.to_lowercase() {
                if let Some(f) = shown.get(..1).map(|f| f.to_uppercase()) {
                    shown.replace_range(..1, &f);
                }
            }
            (shown, "volume", icon)
        }
    }
}

/// Parts of Windows that older lists may have kept (new lists skip them by their folder).
const WINDOWS_PARTS: &[&str] = &["shellexperiencehost", "startmenuexperiencehost", "searchhost", "explorer", "systemsettings", "textinputhost", "lockapp", "audiodg"];

/// The rows: everything and the microphone; or the game, the microphone, Discord and the apps.
fn source_keys(c: &ReplayConf) -> Vec<String> {
    if c.sound_mode == 0 {
        return vec!["all".into(), "mic".into()];
    }
    let mut keys: Vec<String> = vec!["game".into(), "mic".into(), "discord".into()];
    for s in &c.sources {
        if !["all", "game", "mic", "discord"].contains(&s.key.as_str()) && !keys.contains(&s.key) && !WINDOWS_PARTS.contains(&s.key.as_str()) {
            keys.push(s.key.clone());
        }
    }
    keys
}

fn fill_sound(ui: &AppWindow, c: &ReplayConf) {
    ui.set_rp_sound_mode(c.sound_mode.min(1) as i32);
    let keys = source_keys(c);
    let rows: Vec<SourceRow> = keys
        .iter()
        .map(|k| {
            let s = c.source(k);
            let (name, icon, app) = source_look(k, &s.name);
            SourceRow { name: name.into(), icon: icon.into(), has_app_icon: app.is_some(), app_icon: app.unwrap_or_default(), on: s.on, volume: s.volume.min(200) as i32 }
        })
        .collect();
    SRC_MODEL.with(|m| {
        if m.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&r) {
                    m.set_row_data(i, r);
                }
            }
        } else {
            m.set_vec(rows);
        }
    });
    SRC_KEYS.with(|k| *k.borrow_mut() = keys);
    ui.set_rp_separate(c.separate_tracks);
    let mics = recorder::microphones();
    let mut names = vec![slint::SharedString::from("Windows default")];
    names.extend(mics.iter().map(|(_, n)| slint::SharedString::from(n.as_str())));
    ui.set_rp_mics(Rc::new(VecModel::from(names)).into());
    ui.set_rp_mic(mics.iter().position(|(id, _)| *id == c.mic_device).map_or(0, |i| i as i32 + 1));
    MIC_IDS.with(|m| *m.borrow_mut() = mics.into_iter().map(|(id, _)| id).collect());
    ui.set_rp_ptt(c.ptt);
    ui.set_rp_ptt_label(if c.ptt_vk == 0 { "Choose a key".into() } else { c.ptt_label.clone().into() });
    ui.set_rp_mono(c.mic_mono);
    ui.set_rp_gate(c.noise_gate);
}

/// Adds apps that have played sound to the list (unticked), from a background thread.
fn find_apps(weak: slint::Weak<AppWindow>, saved: Rc<RefCell<Settings>>, store: Rc<dyn Fn()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(recorder::playing_apps());
    });
    let timer = Rc::new(slint::Timer::default());
    let t2 = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(200), move || {
        let Ok(apps) = rx.try_recv() else { return };
        t2.stop();
        let Some(ui) = weak.upgrade() else { return };
        let c = {
            let mut s = saved.borrow_mut();
            let mut added = false;
            for (key, name, listed) in apps {
                // A game's programs or Windows' own (listed before this was known): gone.
                if !listed {
                    let before = s.replay.sources.len();
                    s.replay.sources.retain(|x| x.key != key);
                    added |= s.replay.sources.len() != before;
                    continue;
                }
                // Revka itself isn't an app to pick; Discord has its own row.
                if ["revka", "gamekit-slint", "discord"].contains(&key.as_str()) {
                    continue;
                }
                // Known already: its app's name (older lists had the program's).
                if let Some(x) = s.replay.sources.iter_mut().find(|x| x.key == key) {
                    if x.name != name {
                        x.name = name;
                        added = true;
                    }
                    continue;
                }
                s.replay.sources.push(recorder::SoundSource { key, name, on: false, volume: 100 });
                added = true;
            }
            (s.replay.clone(), added)
        };
        let (c, changed) = c;
        if changed {
            recorder::configure(&c);
            store();
        }
        // Again either way: app pictures saved just now show up.
        fill_sound(&ui, &c);
    });
    // Kept alive until it has run.
    std::mem::forget(timer);
}

fn wire_sound(ui: &AppWindow, saved: Rc<RefCell<Settings>>, store: Rc<dyn Fn()>) {
    SRC_MODEL.with(|m| ui.set_rp_sources(m.clone().into()));
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_rp_source(move |i, on, volume| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(key) = SRC_KEYS.with(|k| k.borrow().get(i as usize).cloned()) else { return };
            let c = {
                let mut s = saved.borrow_mut();
                let mut src = s.replay.source(&key);
                src.on = on;
                src.volume = volume.clamp(0, 200) as u32;
                match s.replay.sources.iter_mut().find(|x| x.key == key) {
                    Some(x) => *x = src,
                    None => s.replay.sources.push(src),
                }
                s.replay.clone()
            };
            recorder::configure(&c);
            fill_sound(&ui, &c);
            store();
        });
    }
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_rp_sound_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let c = {
                let mut s = saved.borrow_mut();
                let r = &mut s.replay;
                r.sound_mode = ui.get_rp_sound_mode().clamp(0, 1) as u32;
                r.separate_tracks = ui.get_rp_separate();
                r.mic_device = match ui.get_rp_mic() {
                    i if i > 0 => MIC_IDS.with(|m| m.borrow().get(i as usize - 1).cloned()).unwrap_or_default(),
                    _ => String::new(),
                };
                r.ptt = ui.get_rp_ptt();
                r.mic_mono = ui.get_rp_mono();
                r.noise_gate = ui.get_rp_gate();
                r.clone()
            };
            recorder::configure(&c);
            fill_sound(&ui, &c);
            store();
        });
    }
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        let prev = ui.get_rp_tab();
        let last = Rc::new(RefCell::new(prev.to_string()));
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
            let Some(ui) = weak.upgrade() else { return };
            let tab = ui.get_rp_tab().to_string();
            let showing = ui.get_page() == "replay" && tab == "audio";
            let mut l = last.borrow_mut();
            if showing && *l != "audio" {
                find_apps(weak.clone(), saved.clone(), store.clone());
            }
            *l = if showing { tab } else { String::new() };
        });
        std::mem::forget(timer);
    }
}

// ------------------------------------------------------------------ player

struct Playing {
    tx: std::sync::mpsc::Sender<recorder::PlayerCmd>,
    clip: Clip,
    dur: f64,
    trim: (f64, f64),
    /// The separate sound tracks' names and volumes (empty: the clip has only its mix).
    tracks: library::TrackInfo,
}

impl Playing {
    /// A track's volume changed from as recorded: saving mixes the sound again.
    fn mix_changed(&self) -> bool {
        self.tracks.volumes.iter().any(|v| (v - 1.0).abs() > 0.005)
    }
}

/// The separate tracks of a clip: names from when it was recorded (or "Track 2"...), volumes as
/// last chosen, and each one's stream as the reader numbers it. Empty when the clip has only its mix.
fn clip_tracks(path: &std::path::Path) -> (library::TrackInfo, Vec<u32>) {
    // Preview off Windows: three made-up tracks, to see the Audio panel.
    if cfg!(not(windows)) && std::env::var_os("GAMEKIT_DEMO_TRACKS").is_some() {
        let mut t = library::load_tracks(path).unwrap_or_default();
        if t.names.is_empty() {
            t.names = vec!["Game".into(), "Discord".into(), "Microphone".into()];
        }
        t.volumes.resize(3, 1.0);
        return (t, vec![2, 3, 4]);
    }
    let mut streams = recorder::audio_streams(path);
    if streams.len() < 2 {
        return (library::TrackInfo::default(), Vec::new());
    }
    let mut t = library::load_tracks(path).unwrap_or_default();
    // Saved before the track order was fixed: stored last to first.
    if t.flipped() {
        streams.reverse();
    }
    let n = streams.len() - 1;
    t.names.resize_with(n, String::new);
    for (i, name) in t.names.iter_mut().enumerate() {
        if name.is_empty() {
            *name = format!("Track {}", i + 2);
        }
    }
    t.volumes.resize(n, 1.0);
    (t, streams[1..].to_vec())
}
/// Under the clip's name: "Today 14:10 · 4:59 · 412 MB · 3 sound tracks".
fn player_sub(ui: &AppWindow, c: &Clip, dur: Option<f64>, tracks: usize) {
    let mut parts = vec![format!("{} {}", library::day_label(&c.day, &recorder::today()), c.when.get(11..16).unwrap_or("").replace('-', ":"))];
    if let Some(d) = dur.filter(|d| *d > 0.0) {
        parts.push(time_text(d));
    }
    parts.push(format!("{:.0} MB", c.size as f64 / 1_048_576.0));
    if tracks > 0 {
        parts.push(format!("{tracks} sound track{}", if tracks == 1 { "" } else { "s" }));
    }
    ui.set_rp_player_sub(parts.join(" · ").into());
}

/// A clip's length (seconds), from its file.
fn clip_len(c: &Clip) -> Option<f64> {
    library::duration(&c.path)
}

/// The Audio panel's rows.
fn show_tracks(ui: &AppWindow, t: &library::TrackInfo) {
    let rows: Vec<crate::ClipTrack> = t
        .names
        .iter()
        .zip(&t.volumes)
        .enumerate()
        .map(|(i, (name, v))| {
            // Its source: kept with the clip, or guessed from the name (older clips).
            let key = t.keys.get(i).cloned().unwrap_or_else(|| match name.to_lowercase().as_str() {
                "game" | "game audio" => "game".into(),
                "microphone" => "mic".into(),
                other => other.to_string(),
            });
            let (shown, icon, app) = source_look(&key, name);
            crate::ClipTrack { name: shown.into(), icon: icon.into(), has_app_icon: app.is_some(), app_icon: app.unwrap_or_default(), volume: (v * 100.0).round() }
        })
        .collect();
    ui.set_rp_tracks(Rc::new(VecModel::from(rows)).into());
}

thread_local! {
    static PLAYING: RefCell<Option<Playing>> = const { RefCell::new(None) };
}

fn time_text(s: f64) -> String {
    library::length_text(s.max(0.0))
}

fn show_trim(ui: &AppWindow) {
    PLAYING.with(|p| {
        let p = p.borrow();
        let Some(p) = p.as_ref() else { return };
        let (a, b) = p.trim;
        let trimmed = p.dur > 0.0 && (a > 0.05 || b < p.dur - 0.05);
        ui.set_rp_trim_start(a as f32);
        ui.set_rp_trim_end(if b > 0.0 { b } else { p.dur } as f32);
        ui.set_rp_trimmed(trimmed);
        let mixed = p.mix_changed();
        ui.set_rp_mix_changed(mixed);
        ui.set_rp_trim_text(
            if !trimmed && mixed {
                "Saving mixes the sound again at the volumes in Audio. The separate tracks stay as recorded, so you can change them later.".to_string()
            } else if trimmed {
                format!("Keeping {} to {} ({}). The cut starts at the nearest key frame before, so it can begin up to a second earlier.", time_text(a), time_text(b), time_text(b - a))
            } else {
                "Drag the white edges on the timeline to keep only part of the clip. Click the timeline to move around; + and − zoom.".into()
            }
            .into(),
        );
    });
}

/// What the Share menu is for: the clips, the biggest one's size, and about how big the biggest
/// smaller copy would be (None: can't be made smaller).
struct ShareAsk {
    clips: Vec<Clip>,
    biggest: u64,
    smaller: Option<u64>,
}

thread_local! {
    static SHARING: RefCell<Option<ShareAsk>> = const { RefCell::new(None) };
}

/// The Share menu for one or more clips: the original or a smaller copy, Litterbox or Catbox,
/// and the links made for the clip before.
fn ask_share(ui: &AppWindow, clips: Vec<Clip>) {
    let sizes: Vec<u64> = clips.iter().map(|c| std::fs::metadata(&c.path).map(|m| m.len()).unwrap_or(c.size)).collect();
    let total: u64 = sizes.iter().sum();
    let biggest = sizes.iter().copied().max().unwrap_or(0);
    ui.set_rp_share_title(
        if clips.len() == 1 { format!("{} · {}", clips[0].title, library::size_text(total)) } else { format!("{} clips · {}", clips.len(), library::size_text(total)) }.into(),
    );
    ui.set_rp_share_orig_text(if clips.len() == 1 { format!("As it is, {}", library::size_text(total)) } else { format!("As they are, {}", library::size_text(total)) }.into());
    // A smaller copy: for clips not made smaller yet, if it would really be smaller.
    let level = recorder::conf().compress_level.min(1);
    let all_smaller = clips.iter().all(|c| library::is_smaller(&c.path));
    let mut est_total = 0u64;
    let mut est_biggest = 0u64;
    let mut any = false;
    for (c, sz) in clips.iter().zip(&sizes) {
        let e = if library::is_smaller(&c.path) { None } else { recorder::smaller_estimate(&c.path, level) };
        any |= e.is_some();
        let n = e.unwrap_or(*sz);
        est_total += n;
        est_biggest = est_biggest.max(n);
    }
    let (small_text, small_ok) = if all_smaller {
        ("Made smaller already".to_string(), false)
    } else if !any {
        ("Already about as small as it gets".to_string(), false)
    } else {
        (format!("About {}, made first", library::size_text(est_total)), true)
    };
    ui.set_rp_share_small_text(small_text.into());
    ui.set_rp_share_small_ok(small_ok);
    ui.set_rp_share_version(0);
    // Links made before (one clip).
    let rows: Vec<crate::LinkRow> = if clips.len() == 1 {
        crate::links::for_clip(&clips[0].path)
            .iter()
            .map(|l| crate::LinkRow {
                url: l.url.clone().into(),
                info: format!("{}{} · {}", l.host, if l.smaller { ", smaller copy" } else { "" }, crate::links::left_text(l)).into(),
                expired: crate::links::expired(l),
            })
            .collect()
    } else {
        Vec::new()
    };
    ui.set_rp_share_links(Rc::new(VecModel::from(rows)).into());
    ui.set_rp_share_status("".into());
    SHARING.with(|s| *s.borrow_mut() = Some(ShareAsk { clips, biggest, smaller: if small_ok { Some(est_biggest) } else { None } }));
    share_blocked(ui);
    ui.set_rp_share_open(true);
}

/// Why a host can't take what's chosen (the biggest clip, or its smaller copy).
fn share_blocked(ui: &AppWindow) {
    let Some((biggest, smaller)) = SHARING.with(|s| s.borrow().as_ref().map(|a| (a.biggest, a.smaller))) else { return };
    let use_small = ui.get_rp_share_version() == 1;
    let size = if use_small { smaller.unwrap_or(biggest) } else { biggest };
    let too_big = |max: u64, host: &str, other: &str| {
        // A smaller copy is only about that big: say "about".
        if size > max {
            format!("{}{}, over {host}'s {}. {other}", if use_small { "The smaller copy would be about " } else { "This clip is " }, library::size_text(size), library::size_text(max))
        } else {
            String::new()
        }
    };
    let small_hint = if !use_small && smaller.is_some_and(|s| s <= crate::share::CATBOX_MAX) { "Send a smaller copy, or use Litterbox." } else { "Use Litterbox." };
    ui.set_rp_share_catbox_blocked(too_big(crate::share::CATBOX_MAX, "Catbox", small_hint).into());
    ui.set_rp_share_litter_blocked(too_big(crate::share::LITTERBOX_MAX, "Litterbox", "Send a smaller copy.").into());
}

fn share_action(ui: &AppWindow, what: &str) {
    if let Some(url) = what.strip_prefix("copy:") {
        crate::share::copy(url);
        return;
    }
    if let Some(url) = what.strip_prefix("open:") {
        crate::tools::extra::open(url);
        return;
    }
    match what {
        "close" => {
            ui.set_rp_share_open(false);
            SHARING.with(|s| *s.borrow_mut() = None);
        }
        "original" | "smaller" => share_blocked(ui),
        "catbox" | "litterbox" => {
            let Some(ask) = SHARING.with(|s| s.borrow_mut().take()) else { return };
            let time = crate::share::LITTER_TIMES[ui.get_rp_share_time().clamp(0, 3) as usize];
            let smaller = ui.get_rp_share_version() == 1;
            ui.set_rp_share_open(false);
            for c in ask.clips {
                start_upload(ui, c, what == "catbox", time, smaller);
            }
            ui.set_rp_uploads_open(true);
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ uploads

/// A clip being uploaded, shown in the Library's uploads panel.
struct Upload {
    id: i32,
    title: String,
    detail: String,
    progress: f32,
    /// 0 working, 1 done, 2 failed or cancelled.
    state: i32,
    link: String,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

thread_local! {
    static UPLOADS: RefCell<Vec<Upload>> = const { RefCell::new(Vec::new()) };
    static UPLOAD_ID: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

/// Puts the uploads on screen: the rows, and the line at the top of the panel.
fn show_uploads(ui: &AppWindow) {
    let (rows, summary, progress) = UPLOADS.with(|u| {
        let u = u.borrow();
        let rows: Vec<crate::UploadRow> = u
            .iter()
            .map(|x| crate::UploadRow { id: x.id, title: x.title.clone().into(), detail: x.detail.clone().into(), progress: x.progress, state: x.state, link: x.link.clone().into() })
            .collect();
        let working: Vec<&Upload> = u.iter().filter(|x| x.state == 0).collect();
        let done = u.iter().filter(|x| x.state == 1).count();
        let progress = if working.is_empty() { 1.0 } else { working.iter().map(|x| x.progress).sum::<f32>() / working.len() as f32 };
        let summary = if !working.is_empty() {
            format!("Uploading {} clip{} · {:.0} %", working.len(), if working.len() == 1 { "" } else { "s" }, progress * 100.0)
        } else if done > 0 {
            format!("{done} link{} ready", if done == 1 { "" } else { "s" })
        } else {
            "Uploads".to_string()
        };
        (rows, summary, progress)
    });
    ui.set_rp_uploads(Rc::new(VecModel::from(rows)).into());
    ui.set_rp_uploads_summary(summary.into());
    ui.set_rp_uploads_progress(progress);
}

fn set_upload(ui: &AppWindow, id: i32, f: impl FnOnce(&mut Upload)) {
    UPLOADS.with(|u| {
        if let Some(x) = u.borrow_mut().iter_mut().find(|x| x.id == id) {
            f(x);
        }
    });
    show_uploads(ui);
}

/// Uploads one clip (first making a smaller copy, if asked) away from the window.
fn start_upload(ui: &AppWindow, clip: Clip, catbox: bool, time: (&'static str, &'static str), smaller: bool) {
    start_upload_inner(ui, clip, catbox, time, smaller, None);
}

/// An upload in the corner panel. `cloud` is set for the cloud's own uploads (to Catbox, nothing
/// copied; `Some(true)` removes the file from the PC after).
fn start_upload_inner(ui: &AppWindow, clip: Clip, catbox: bool, time: (&'static str, &'static str), smaller: bool, cloud: Option<bool>) {
    use std::sync::atomic::Ordering;
    let id = UPLOAD_ID.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let host_name = if catbox { "Catbox" } else { "Litterbox" };
    let make_copy = smaller && !library::is_smaller(&clip.path);
    let stop: std::sync::Arc<std::sync::atomic::AtomicBool> = Default::default();
    // "FiveM 21:17" (a name the user gave stays as it is).
    let at = clip.when.get(11..16).map(|t| t.replace('-', ":")).unwrap_or_default();
    let title = match clip.title.strip_suffix(clip.when.as_str()).map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("{t} {at}"),
        None => clip.title.clone(),
    };
    UPLOADS.with(|u| {
        u.borrow_mut().push(Upload {
            id,
            title: title.clone(),
            detail: if cloud.is_some() {
                "Putting it in your cloud (Catbox)…".to_string()
            } else if make_copy {
                format!("Making a smaller copy · then {host_name}")
            } else {
                format!("Uploading to {host_name}…")
            },
            progress: 0.0,
            state: 0,
            link: String::new(),
            stop: stop.clone(),
        })
    });
    show_uploads(ui);
    let weak = ui.as_weak();
    let level = recorder::conf().compress_level.min(1);
    std::thread::Builder::new()
        .name("share upload".into())
        .spawn(move || {
            // Updates the row from this thread, by whole percents.
            let last = std::cell::Cell::new(-1i32);
            let tell = |p: f32, detail: Option<String>| {
                let pct = (p * 100.0) as i32;
                if pct == last.get() && detail.is_none() {
                    return;
                }
                last.set(pct);
                let w = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        set_upload(&ui, id, |x| {
                            x.progress = p;
                            if let Some(d) = detail {
                                x.detail = d;
                            }
                        });
                    }
                });
            };
            // The smaller copy goes in Revka's temporary folder and is removed after.
            let mut file = clip.path.clone();
            let mut temp = None;
            let mut used_small = library::is_smaller(&clip.path);
            if make_copy {
                let dir = std::env::temp_dir().join("Revka-share");
                let _ = std::fs::create_dir_all(&dir);
                let out = dir.join(clip.path.file_name().unwrap_or_default());
                let stopped = || stop.load(Ordering::Relaxed);
                match recorder::smaller_copy(&clip.path, &out, level, &stopped, &|f| tell(f * 0.5, None)) {
                    Ok(true) => {
                        file = out.clone();
                        temp = Some(out);
                        used_small = true;
                    }
                    // Not smaller after all: the clip as it is.
                    Ok(false) => {}
                    Err(e) => {
                        let msg = if e == "stopped" { "Cancelled".to_string() } else { e };
                        let w = weak.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = w.upgrade() {
                                set_upload(&ui, id, |x| {
                                    x.state = 2;
                                    x.detail = msg;
                                });
                            }
                        });
                        return;
                    }
                }
                tell(0.5, Some(format!("Uploading to {host_name}…")));
            }
            let base = if make_copy { 0.5 } else { 0.0 };
            let host = if catbox { crate::share::Host::Catbox } else { crate::share::Host::Litterbox(time.0) };
            // The size sent, to check the link against before the cloud removes the file.
            let sent = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            let r = crate::share::upload(&file, &host, &|f| tell(base + f * (1.0 - base), None), &stop);
            if let Some(t) = temp {
                let _ = std::fs::remove_file(t);
            }
            // The cloud: the clip's details go with the link, its picture is made if it wasn't, and
            // the file is removed when the user chose that, but only once the link is saved in
            // links.json, the link works with the size sent, the file hasn't changed since, and the
            // clip isn't marked Keep. Otherwise the file stays and `stayed` says why.
            let mut freed = 0u64;
            let mut stayed: Option<&'static str> = None;
            if let (Ok(link), Some(delete)) = (&r, cloud) {
                recorder::log(&format!("cloud: {} -> {link}", clip.path.display()));
                if !library::thumb_path(&clip).exists() {
                    library::make_thumb(&clip);
                }
                let saved = crate::links::add(crate::links::Link {
                    clip: clip.path.clone(),
                    url: link.clone(),
                    host: "Catbox".into(),
                    made: crate::links::now(),
                    smaller: used_small,
                    cloud: true,
                    game: clip.game.clone(),
                    title: clip.title.clone(),
                    size: clip.size,
                    modified: clip.modified,
                    day: clip.day.clone(),
                    when: clip.when.clone(),
                    ..Default::default()
                });
                if delete {
                    let now_size = std::fs::metadata(&clip.path).map(|m| m.len()).ok();
                    stayed = if library::is_kept(&clip.path) {
                        Some("marked Keep")
                    } else if !saved {
                        Some("the link couldn't be saved")
                    } else if now_size != Some(sent) {
                        Some("the file changed while it went up")
                    } else if let Err(e) = crate::share::verify(link, sent) {
                        recorder::log(&format!("cloud: {link} didn't check out: {e}"));
                        Some("the link couldn't be checked")
                    } else {
                        None
                    };
                }
                if let Some(why) = stayed {
                    recorder::log(&format!("cloud: {} stays on the PC ({why})", clip.path.display()));
                } else if delete {
                    recorder::queue_remove(&clip.path);
                    match std::fs::remove_file(&clip.path) {
                        Ok(()) => {
                            freed = clip.size;
                            recorder::log(&format!("cloud: removed {} from the PC", clip.path.display()));
                        }
                        Err(e) => recorder::log(&format!("cloud: couldn't remove {}: {e}", clip.path.display())),
                    }
                }
            }
            match &r {
                _ if cloud.is_some() => {
                    if let Err(e) = &r {
                        recorder::log(&format!("cloud: {} failed: {e}", clip.path.display()));
                    }
                }
                Ok(link) => {
                    crate::share::copy(link);
                    recorder::log(&format!("share: {} on {} -> {link}", clip.path.display(), host.name()));
                    let hours: u64 = time.0.trim_end_matches('h').parse().unwrap_or(1);
                    let made = crate::links::now();
                    crate::links::add(crate::links::Link {
                        clip: clip.path.clone(),
                        url: link.clone(),
                        host: host_name.into(),
                        made,
                        expires: if catbox { 0 } else { made + hours * 3600 },
                        smaller: used_small,
                        reminded: false,
                        ..Default::default()
                    });
                }
                Err(e) => recorder::log(&format!("share: {} on {} failed: {e}", clip.path.display(), host.name())),
            }
            let w = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = w.upgrade() else { return };
                if cloud.is_some() {
                    CLOUD_BUSY.store(false, Ordering::Relaxed);
                    match r {
                        Ok(link) => {
                            set_upload(&ui, id, |x| {
                                x.state = 1;
                                x.progress = 1.0;
                                x.detail = match (freed, stayed) {
                                    (f, _) if f > 0 => format!("In your cloud · {} freed", library::size_text(f)),
                                    (_, Some(why)) => format!("In your cloud · stays on the PC ({why})"),
                                    _ => "In your cloud · Catbox".into(),
                                };
                                x.link = link;
                            });
                            if freed > 0 {
                                crate::tray::inform("Clip in your cloud", &format!("{title} is on Catbox and was removed from this PC ({} freed). It stays in the Library.", library::size_text(freed)));
                            }
                        }
                        Err(e) => {
                            CLOUD_SKIP.with(|s| s.borrow_mut().insert(clip.path.clone()));
                            set_upload(&ui, id, |x| {
                                x.state = 2;
                                x.detail = if e == "stopped" { "Cancelled · stays on the PC".into() } else { format!("{e} · stays on the PC") };
                            });
                        }
                    }
                    cloud_note(&ui);
                    if LIB.with(|l| l.borrow().loaded) {
                        let shown = LIB.with(|l| l.borrow().shown);
                        ui.invoke_rp_lib_refresh();
                        LIB.with(|l| l.borrow_mut().shown = shown);
                        relayout(&ui);
                    }
                    return;
                }
                match r {
                    Ok(link) => {
                        let lasts = if catbox { "stays".to_string() } else { format!("works for {}", time.1) };
                        set_upload(&ui, id, |x| {
                            x.state = 1;
                            x.progress = 1.0;
                            x.detail = format!("Link copied · {host_name} · {lasts}");
                            x.link = link;
                        });
                        crate::tray::inform("Link copied", &format!("{title}: paste it in Discord with Ctrl+V."));
                        // The card's "Link" tag.
                        LIB.with(|l| l.borrow_mut().links = crate::links::load());
                        if LIB.with(|l| l.borrow().loaded) {
                            relayout(&ui);
                        }
                    }
                    Err(e) => set_upload(&ui, id, |x| {
                        x.state = 2;
                        x.detail = if e == "stopped" { "Cancelled".into() } else { e };
                    }),
                }
            });
        })
        .ok();
}

fn upload_action(ui: &AppWindow, id: i32, what: &str) {
    match what {
        // The panel's close: finished rows go; uploads still running carry on.
        "clear" => UPLOADS.with(|u| u.borrow_mut().retain(|x| x.state == 0)),
        "dismiss" => UPLOADS.with(|u| u.borrow_mut().retain(|x| x.id != id)),
        "cancel" => UPLOADS.with(|u| {
            if let Some(x) = u.borrow().iter().find(|x| x.id == id) {
                x.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }),
        "copy" | "open" => {
            let link = UPLOADS.with(|u| u.borrow().iter().find(|x| x.id == id).map(|x| x.link.clone()));
            if let Some(l) = link.filter(|l| !l.is_empty()) {
                if what == "copy" {
                    crate::share::copy(&l);
                } else {
                    crate::tools::extra::open(&l);
                }
            }
        }
        _ => {}
    }
    show_uploads(ui);
}

/// The "Make smaller" prompt for one clip.
fn ask_smaller(ui: &AppWindow, c: Clip) {
    ui.set_rp_smaller_title(c.title.clone().into());
    ui.set_rp_smaller_level(recorder::conf().compress_level.min(1) as i32);
    LIB.with(|l| l.borrow_mut().asking = Some(c));
    smaller_text(ui);
    ui.set_rp_smaller_open(true);
}

/// What the chosen level would do to the clip's size.
fn smaller_text(ui: &AppWindow) {
    let Some(c) = LIB.with(|l| l.borrow().asking.clone()) else { return };
    let level = ui.get_rp_smaller_level().clamp(0, 1) as u32;
    let size = std::fs::metadata(&c.path).map(|m| m.len()).unwrap_or(c.size);
    let (text, worth) = match recorder::smaller_estimate(&c.path, level) {
        Some(n) => (format!("{} now, about {} after. It plays the same and keeps its sound tracks.", library::size_text(size), library::size_text(n)), true),
        None if level == 0 => ("Already small at Balanced: it wouldn't save much. Smallest can still make it smaller.".to_string(), false),
        None => ("Already about as small as it can be.".to_string(), false),
    };
    ui.set_rp_smaller_text(text.into());
    ui.set_rp_smaller_worth(worth);
}

fn open_player(ui: &AppWindow, c: Clip) {
    recorder::log(&format!("player: opening {}, Revka uses {:.0} MB", c.title, crate::system::private_mb(std::process::id())));
    close_player(ui);
    ui.set_rp_player_title(c.title.clone().into());
    ui.set_rp_player_smaller(library::is_smaller(&c.path));
    ui.set_rp_player_note("Opening…".into());
    ui.set_rp_frame(slint::Image::default());
    ui.set_rp_pos(0.0);
    ui.set_rp_dur(0.0);
    ui.set_rp_player_open(true);
    ui.set_rp_zoom(1.0);
    ui.set_rp_strip(slint::Image::default());
    ui.set_rp_has_strip(false);
    // The timeline's pictures: made once per clip by a helper copy of Revka (the decoder's
    // memory goes when it exits), then kept next to the thumbnails. Here only one small image.
    if recorder::conf().timeline_pictures {
        let file = library::strip_path(&c);
        if let Some(img) = load_strip(&file) {
            ui.set_rp_strip(img);
            ui.set_rp_has_strip(true);
        } else {
            let (weak, clip) = (ui.as_weak(), c.path.clone());
            std::thread::spawn(move || {
                let made = make_strip(&clip, &file);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let same = PLAYING.with(|p| p.borrow().as_ref().is_some_and(|p| p.clip.path == clip));
                    if !made || !ui.get_rp_player_open() || !same {
                        return;
                    }
                    if let Some(img) = load_strip(&file) {
                        ui.set_rp_strip(img);
                        ui.set_rp_has_strip(true);
                    }
                    recorder::log(&format!("player: pictures shown, Revka uses {:.0} MB", crate::system::private_mb(std::process::id())));
                });
            });
        }
    }
    let (tracks, streams) = clip_tracks(&c.path);
    show_tracks(ui, &tracks);
    player_sub(ui, &c, None, tracks.names.len());
    ui.set_rp_audio_open(false);
    let weak = ui.as_weak();
    // Pictures at most the size the player shows them (keeps memory and CPU low).
    let tx = recorder::open_player(c.path.clone(), (1280, 720), streams.iter().copied().zip(tracks.volumes.iter().copied()).collect(), move |u| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_rp_player_open() {
                return;
            }
            if let Some(e) = u.error {
                ui.set_rp_player_note(e.into());
                return;
            }
            if let Some((w, h, rgba)) = u.frame {
                let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
                ui.set_rp_frame(slint::Image::from_rgba8(buf));
                ui.set_rp_player_note("".into());
            }
            ui.set_rp_pos(u.pos as f32);
            ui.set_rp_dur(u.dur as f32);
            ui.set_rp_playing(u.playing);
            ui.set_rp_time_text(format!("{} / {}", time_text(u.pos), time_text(u.dur)).into());
            let first = PLAYING.with(|p| {
                let mut p = p.borrow_mut();
                match p.as_mut() {
                    Some(p) if p.dur == 0.0 && u.dur > 0.0 => {
                        p.dur = u.dur;
                        p.trim = (0.0, u.dur);
                        true
                    }
                    _ => false,
                }
            });
            if first {
                show_trim(&ui);
                PLAYING.with(|p| {
                    if let Some(p) = p.borrow().as_ref() {
                        player_sub(&ui, &p.clip, Some(u.dur), p.tracks.names.len());
                    }
                });
            }
        });
    });
    PLAYING.with(|p| *p.borrow_mut() = Some(Playing { tx, clip: c, dur: 0.0, trim: (0.0, 0.0), tracks }));
    show_trim(ui);
}

/// Stops playing and lets go of the picture.
fn close_player(ui: &AppWindow) {
    if let Some(p) = PLAYING.with(|p| p.borrow_mut().take()) {
        let _ = p.tx.send(recorder::PlayerCmd::Close);
    }
    ui.set_rp_player_open(false);
    ui.set_rp_frame(slint::Image::default());
    ui.set_rp_strip(slint::Image::default());
    ui.set_rp_has_strip(false);
    recorder::log(&format!("player: closed, Revka uses {:.0} MB", crate::system::private_mb(std::process::id())));
}

fn load_strip(file: &std::path::Path) -> Option<slint::Image> {
    file.exists().then(|| slint::Image::load_from_path(file).ok()).flatten()
}

/// Runs the helper (`revka.exe --strip <clip> <image>`) and waits for it (30 s at most).
fn make_strip(clip: &std::path::Path, file: &std::path::Path) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--strip").arg(clip).arg(file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(mut child) = cmd.spawn() else { return false };
    let t0 = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                recorder::log(&format!("player: pictures made in {} ms ({st})", t0.elapsed().as_millis()));
                return st.success() && file.exists();
            }
            Ok(None) if t0.elapsed() < Duration::from_secs(30) => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                recorder::log("player: pictures took too long");
                return false;
            }
        }
    }
}

/// "FiveM 2026-12-22 01-02-03 (trimmed).mp4", "(edited)" when only the sound changed, or
/// "(trimmed 2)" when that's taken.
fn trimmed_name(c: &Clip, word: &str) -> PathBuf {
    let dir = c.path.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    (1..100)
        .map(|n| dir.join(if n == 1 { format!("{} ({word}).mp4", c.title) } else { format!("{} ({word} {n}).mp4", c.title) }))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(format!("{} ({word}).mp4", c.title)))
}

fn wire_player(ui: &AppWindow, saved: Rc<RefCell<Settings>>) {
    {
        // Another tab or page, or the window hidden: the clip pauses (Play goes on from there).
        let weak = ui.as_weak();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(300), move || {
            let Some(ui) = weak.upgrade() else { return };
            let seen = ui.get_page() == "replay" && ui.get_rp_tab() == "library" && ui.window().is_visible() && !ui.window().is_minimized();
            if ui.get_rp_player_open() && ui.get_rp_playing() && !seen {
                PLAYING.with(|p| {
                    if let Some(p) = p.borrow().as_ref() {
                        let _ = p.tx.send(recorder::PlayerCmd::Pause);
                    }
                });
            }
        });
        std::mem::forget(timer);
    }
    {
        let weak = ui.as_weak();
        ui.on_rp_track_volume(move |i, v| {
            let Some(ui) = weak.upgrade() else { return };
            let i = i.max(0) as usize;
            let v = (v / 100.0).clamp(0.0, 1.0);
            PLAYING.with(|p| {
                let mut p = p.borrow_mut();
                let Some(p) = p.as_mut() else { return };
                let Some(x) = p.tracks.volumes.get_mut(i) else { return };
                *x = v;
                let _ = p.tx.send(recorder::PlayerCmd::TrackVolume(i, v as f64));
                // Kept with the clip, so it opens the same way next time.
                library::save_tracks(&p.clip.path, &p.tracks);
            });
            let model = ui.get_rp_tracks();
            if let Some(mut row) = model.row_data(i) {
                row.volume = (v * 100.0).round();
                model.set_row_data(i, row);
            }
            show_trim(&ui);
        });
    }
    let weak = ui.as_weak();
    ui.on_rp_player(move |what, v| {
        let Some(ui) = weak.upgrade() else { return };
        let send = |cmd| PLAYING.with(|p| p.borrow().as_ref().map(|p| p.tx.send(cmd)));
        match what.as_str() {
            "toggle" => {
                send(recorder::PlayerCmd::Toggle);
            }
            "smaller" | "share" => {
                if let Some(c) = PLAYING.with(|p| p.borrow().as_ref().map(|p| p.clip.clone())) {
                    send(recorder::PlayerCmd::Pause);
                    if what == "share" {
                        ask_share(&ui, vec![c]);
                    } else {
                        ask_smaller(&ui, c);
                    }
                }
            }
            "seek" => {
                send(recorder::PlayerCmd::Seek(v as f64));
                ui.set_rp_pos(v);
            }
            "back5" | "fwd5" => {
                let t = (ui.get_rp_pos() + if what == "back5" { -5.0 } else { 5.0 }).clamp(0.0, ui.get_rp_dur());
                send(recorder::PlayerCmd::Seek(t as f64));
                ui.set_rp_pos(t);
            }
            "volume" => {
                send(recorder::PlayerCmd::Volume(v as f64));
            }
            "start" | "end" => {
                // Playing stays inside the part kept. Dragging the start shows (and plays from)
                // the new start; dragging the end shows the new end, or while playing, plays its
                // last 1.5 s before going round.
                let playing = ui.get_rp_playing();
                PLAYING.with(|p| {
                    if let Some(p) = p.borrow_mut().as_mut() {
                        let t = (v as f64).clamp(0.0, p.dur);
                        let at = if what == "start" {
                            p.trim.0 = t.min(p.trim.1 - 1.0).max(0.0);
                            p.trim.0
                        } else {
                            p.trim.1 = t.max(p.trim.0 + 1.0).min(p.dur);
                            if playing { (p.trim.1 - 1.5).max(p.trim.0) } else { p.trim.1 }
                        };
                        let _ = p.tx.send(recorder::PlayerCmd::Range(p.trim.0, p.trim.1));
                        let _ = p.tx.send(recorder::PlayerCmd::Seek(at));
                        ui.set_rp_pos(at as f32);
                    }
                });
                show_trim(&ui);
            }
            "windows" => {
                if let Some(path) = PLAYING.with(|p| p.borrow().as_ref().map(|p| p.clip.path.clone())) {
                    send(recorder::PlayerCmd::Seek(0.0));
                    crate::tools::extra::open(&path.display().to_string());
                }
            }
            "close" => {
                close_player(&ui);
                refresh(&ui, &saved);
            }
            "save" | "replace" => {
                let Some((clip, (a, b), tracks, mixed)) = PLAYING.with(|p| p.borrow().as_ref().map(|p| (p.clip.clone(), p.trim, p.tracks.clone(), p.mix_changed()))) else { return };
                // Changed volumes: the mix is made again from the separate tracks.
                let mix = mixed.then(|| tracks.volumes.clone());
                let flipped = !tracks.names.is_empty() && tracks.flipped();
                // The copy is saved with its tracks in order.
                let tracks = library::TrackInfo { v: 2, ..tracks };
                let replace = what == "replace";
                if replace {
                    // The player has the file open: close it first.
                    close_player(&ui);
                }
                ui.set_rp_player_note(if replace { "Saving…" } else { "Saving the new clip…" }.into());
                let weak = ui.as_weak();
                std::thread::spawn(move || {
                    let r = if replace {
                        let tmp = clip.path.with_extension("trimming.mp4");
                        std::thread::sleep(Duration::from_millis(400));
                        recorder::trim(&clip.path, &tmp, a, b, mix.as_deref(), flipped).and_then(|_| {
                            let was_smaller = library::is_smaller(&clip.path);
                            library::delete(&clip)?;
                            std::fs::rename(&tmp, &clip.path).map_err(|e| e.to_string())?;
                            if was_smaller {
                                library::mark_smaller(&clip.path);
                            }
                            if !tracks.names.is_empty() {
                                library::save_tracks(&clip.path, &tracks);
                            }
                            Ok(())
                        })
                        .map(|_| format!("{} is saved with your edits (the original is in the Recycle Bin).", clip.title))
                    } else {
                        let trimmed = a > 0.05 || (b > 0.0 && clip_len(&clip).is_some_and(|d| b < d - 0.05));
                        let out = trimmed_name(&clip, if trimmed { "trimmed" } else { "edited" });
                        recorder::trim(&clip.path, &out, a, b, mix.as_deref(), flipped).map(|_| {
                            if !tracks.names.is_empty() {
                                library::save_tracks(&out, &tracks);
                            }
                            // A new clip: made smaller with the others (or reviewed first), unless
                            // it comes from one that already is.
                            if library::is_smaller(&clip.path) {
                                library::mark_smaller(&out);
                            } else if recorder::conf().compress {
                                recorder::queue_add(&out);
                            }
                            format!("Saved as {}.", out.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
                        })
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else { return };
                        match r {
                            Ok(msg) => {
                                crate::notice::show(crate::notice::Kind::Done, "Clip saved", &msg);
                                ui.set_rp_player_note("".into());
                            }
                            Err(e) => {
                                ui.set_rp_error(format!("Couldn't trim the clip: {e}").into());
                                ui.set_rp_player_note("".into());
                            }
                        }
                        if !ui.get_rp_player_open() {
                            LIB.with(|l| l.borrow_mut().loaded = false);
                        }
                    });
                });
            }
            _ => {}
        }
    });
}

// ------------------------------------------------------------------ cloud

/// Clips only in the cloud: open, copy or forget their link (there's no file on the PC to use).
fn cloud_clip_action(ui: &AppWindow, clips: &[Clip], what: &str) {
    let links = crate::links::load();
    let url = |c: &Clip| links.iter().find(|l| l.cloud && l.clip == c.path).map(|l| l.url.clone());
    match what {
        "play" => {
            if let Some(u) = clips.first().and_then(url) {
                crate::tools::extra::open(&u);
            }
        }
        "share" => {
            let all: Vec<String> = clips.iter().filter_map(url).collect();
            if !all.is_empty() {
                crate::share::copy(&all.join("\n"));
                crate::tray::inform(if all.len() == 1 { "Link copied" } else { "Links copied" }, "Paste it in Discord with Ctrl+V. It's from your cloud on Catbox.");
            }
        }
        "delete" => {
            for c in clips {
                crate::links::forget_all(&c.path);
            }
            crate::tray::inform(
                if clips.len() == 1 { "Removed from the Library" } else { "Clips removed from the Library" },
                "The video stays on Catbox: anyone with the link can still watch it.",
            );
        }
        _ => crate::tray::inform("Only in the cloud", "This clip's file was removed from the PC. Open it, copy its link or remove it from the Library."),
    }
    let _ = ui;
}

thread_local! {
    /// Clips the cloud gave up on until Revka restarts (too big, or the upload failed).
    static CLOUD_SKIP: RefCell<std::collections::HashSet<PathBuf>> = RefCell::new(Default::default());
}
static CLOUD_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The line under the cloud switch: how many clips are up there.
fn cloud_note(ui: &AppWindow) {
    let links = crate::links::load();
    let up = links.iter().filter(|l| l.cloud).count();
    let gone = links.iter().filter(|l| l.cloud && !l.clip.exists()).count();
    let skipped = CLOUD_SKIP.with(|s| s.borrow().len());
    let mut t = match up {
        0 => "No clips in the cloud yet.".to_string(),
        1 => "1 clip in the cloud".to_string(),
        n => format!("{n} clips in the cloud"),
    };
    if up > 0 && gone > 0 {
        t += &format!(", {gone} only there (removed from this PC)");
    }
    if up > 0 {
        t += ".";
    }
    if skipped > 0 {
        t += &format!(" {skipped} stayed on the PC: over 200 MB, or the upload failed.");
    }
    ui.set_rp_cloud_note(t.into());
}

/// Every few seconds while the cloud is on: puts the next clip up, one at a time, when no game is
/// being recorded and nothing is being made smaller. A clip of 200 MB or less goes as it is; a
/// bigger one waiting to be made smaller goes once it's smaller, if it's 200 MB or less then.
fn cloud_tick(ui: &AppWindow, saved: &Rc<RefCell<Settings>>) {
    use std::sync::atomic::Ordering;
    let conf = saved.borrow().replay.clone();
    if !conf.cloud || CLOUD_BUSY.load(Ordering::Relaxed) || FOLDER_OVERRIDE.lock().unwrap().is_some() {
        return;
    }
    let st = recorder::status();
    if st.running || st.compressing {
        return;
    }
    let links = crate::links::load();
    let waiting = recorder::queue();
    let mut clips = all_clips(&conf, None);
    clips.retain(|c| c.modified >= conf.cloud_since && !crate::links::in_cloud(c, &links) && !CLOUD_SKIP.with(|s| s.borrow().contains(&c.path)));
    // Oldest first.
    clips.sort_by(|a, b| a.when.cmp(&b.when).then(a.modified.cmp(&b.modified)));
    let mut changed = false;
    for c in clips {
        let size = std::fs::metadata(&c.path).map(|m| m.len()).unwrap_or(c.size);
        if size <= crate::share::CATBOX_MAX {
            if changed {
                cloud_note(ui);
            }
            CLOUD_BUSY.store(true, Ordering::Relaxed);
            start_upload_inner(ui, Clip { size, ..c }, true, ("", ""), false, Some(conf.cloud_delete));
            return;
        }
        // Too big for now: it may be made smaller soon.
        if conf.compress && waiting.contains(&c.path) {
            continue;
        }
        recorder::log(&format!("cloud: {} stays on the PC ({} is over 200 MB)", c.path.display(), library::size_text(size)));
        CLOUD_SKIP.with(|s| s.borrow_mut().insert(c.path.clone()));
        changed = true;
    }
    if changed {
        cloud_note(ui);
    }
}
