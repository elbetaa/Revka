//! The Game Boost page: its switches, the live panel while a game runs, programs to pause, auto-tune.

use crate::boost::advisor::Fix;
use crate::boost::config::{AppRule, BoostConf, GameProfile};
use crate::boost::{self, Cmd, Handle};
use crate::settings::Settings;
use crate::{AppWindow, BarRow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const STANDBY_MB: [u32; 4] = [512, 1024, 2048, 4096];

pub struct Page {
    conf: Arc<Mutex<BoostConf>>,
    handle: Handle,
    /// The suggestions on screen, by their key.
    fixes: RefCell<Vec<(String, Fix)>>,
    /// The running programs offered in "Add a running program".
    running: RefCell<Vec<String>>,
}

fn to_ui(ui: &AppWindow, c: &BoostConf) {
    ui.set_bo_auto(c.auto);
    ui.set_bo_priority(c.priority);
    ui.set_bo_power(c.power);
    ui.set_bo_throttle(c.no_throttling);
    ui.set_bo_fast_cores(c.fast_cores);
    ui.set_bo_trim(c.trim);
    ui.set_bo_standby(c.standby);
    ui.set_bo_standby_mb(STANDBY_MB.iter().position(|m| *m == c.standby_below_mb).unwrap_or(1) as i32);
    ui.set_bo_search(c.pause_search);
    ui.set_bo_gpu(c.fast_gpu);
    ui.set_bo_battery(c.battery_keep_plan);
    ui.set_bo_focus(c.focus);
    ui.set_bo_notify(c.notifications);
    ui.set_bo_onedrive(c.onedrive);
    ui.set_bo_update(c.windows_update);
    ui.set_bo_tune(c.auto_tune);
}

fn from_ui(ui: &AppWindow, c: &mut BoostConf) {
    c.auto = ui.get_bo_auto();
    c.priority = ui.get_bo_priority();
    c.power = ui.get_bo_power();
    c.no_throttling = ui.get_bo_throttle();
    c.fast_cores = ui.get_bo_fast_cores();
    c.trim = ui.get_bo_trim();
    c.standby = ui.get_bo_standby();
    c.standby_below_mb = STANDBY_MB.get(ui.get_bo_standby_mb() as usize).copied().unwrap_or(1024);
    c.pause_search = ui.get_bo_search();
    c.battery_keep_plan = ui.get_bo_battery();
    c.focus = ui.get_bo_focus();
    c.notifications = ui.get_bo_notify();
    c.onedrive = ui.get_bo_onedrive();
    c.windows_update = ui.get_bo_update();
    c.auto_tune = ui.get_bo_tune();
    let gpu = ui.get_bo_gpu();
    if c.fast_gpu && !gpu {
        // Turned off: take the choice back from every game Revka set it for.
        for g in c.games.values_mut().filter(|g| g.gpu_set) {
            g.gpu_set = false;
        }
        for exe in c.games.keys() {
            boost::win::set_fast_gpu(exe, false);
        }
    }
    c.fast_gpu = gpu;
}

fn set_rows(model: ModelRc<BarRow>, rows: Vec<BarRow>, replace: impl FnOnce(ModelRc<BarRow>)) {
    if model.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&r) {
                model.set_row_data(i, r);
            }
        }
    } else {
        replace(ModelRc::new(VecModel::from(rows)));
    }
}

fn row(key: impl Into<SharedString>, title: impl Into<SharedString>, detail: impl Into<SharedString>) -> BarRow {
    BarRow { key: key.into(), title: title.into(), detail: detail.into(), ..Default::default() }
}

impl Page {
    pub fn new(ui: &AppWindow, saved: Rc<RefCell<Settings>>, store: Rc<dyn Fn()>, stats: Arc<Mutex<crate::sensors::Stats>>, hw: Arc<Mutex<crate::hw::Snapshot>>) -> Rc<Page> {
        let conf = Arc::new(Mutex::new(saved.borrow().boost.clone()));
        to_ui(ui, &conf.lock().unwrap());
        let handle = boost::start(boost::Inputs { conf: conf.clone(), stats, hw });
        let page = Rc::new(Page { conf, handle, fixes: RefCell::new(Vec::new()), running: RefCell::new(Vec::new()) });
        let save = {
            let (conf, saved, store) = (page.conf.clone(), saved.clone(), store.clone());
            Rc::new(move || {
                saved.borrow_mut().boost = conf.lock().unwrap().clone();
                store();
            })
        };
        {
            let (weak, p, save) = (ui.as_weak(), page.clone(), save.clone());
            ui.on_bo_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                from_ui(&ui, &mut p.conf.lock().unwrap());
                save();
            });
        }
        {
            let (weak, p) = (ui.as_weak(), page.clone());
            ui.on_bo_fix(move |key| {
                let Some(ui) = weak.upgrade() else { return };
                if let Some((_, f)) = p.fixes.borrow().iter().find(|(k, _)| k.as_str() == key.as_str()) {
                    let _ = p.handle.tx.send(Cmd::Fix(f.clone()));
                }
                p.show(&ui);
            });
        }
        {
            let p = page.clone();
            ui.on_bo_stop(move || {
                let _ = p.handle.tx.send(Cmd::StopBoost);
            });
        }
        {
            let (weak, p, save) = (ui.as_weak(), page.clone(), save.clone());
            ui.on_bo_add_app(move |pause| {
                let Some(ui) = weak.upgrade() else { return };
                let pick = ui.get_bo_running_pick() as usize;
                let Some(name) = p.running.borrow().get(pick).map(|n| n.to_string()) else { return };
                {
                    let mut c = p.conf.lock().unwrap();
                    if !c.apps.iter().any(|a| a.name.eq_ignore_ascii_case(&name)) {
                        c.apps.push(AppRule { name, pause });
                    }
                }
                save();
                p.show(&ui);
            });
        }
        {
            let (weak, p, save) = (ui.as_weak(), page.clone(), save.clone());
            ui.on_bo_app(move |key, which| {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut c = p.conf.lock().unwrap();
                    if let Some(i) = c.apps.iter().position(|a| a.name == key.as_str()) {
                        if which == 1 {
                            c.apps.remove(i);
                        } else {
                            c.apps[i].pause = !c.apps[i].pause;
                        }
                    }
                }
                save();
                p.show(&ui);
            });
        }
        {
            let (weak, p, save) = (ui.as_weak(), page.clone(), save.clone());
            ui.on_bo_retune(move |key| {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut c = p.conf.lock().unwrap();
                    if let Some(g) = c.games.get_mut(key.as_str()) {
                        g.tuned = None;
                        g.tuned_at = None;
                        g.priority = None;
                        g.power = None;
                    }
                }
                save();
                p.show(&ui);
            });
        }
        // ---- Your games
        {
            let (weak, p) = (ui.as_weak(), page.clone());
            ui.on_bo_game_pick(move |key| {
                let Some(ui) = weak.upgrade() else { return };
                ui.set_bo_g_key(if ui.get_bo_g_key() == key { SharedString::new() } else { key });
                p.show(&ui);
            });
        }
        {
            let (weak, p, save) = (ui.as_weak(), page.clone(), save.clone());
            ui.on_bo_game_set(move |which, on| {
                let Some(ui) = weak.upgrade() else { return };
                let key = ui.get_bo_g_key().to_string();
                {
                    let mut c = p.conf.lock().unwrap();
                    let (focus, fast) = (c.focus, c.fast_cores);
                    let Some(g) = c.games.get_mut(&key) else { return };
                    // Kept only when it differs from Game Boost's own setting.
                    let pick = |default: bool| (on != default).then_some(on);
                    match which.as_str() {
                        "boost" => g.boost = pick(true),
                        "focus" => g.focus = pick(focus),
                        "apps" => g.apps = pick(true),
                        "overlay" => g.overlay = pick(true),
                        "fast" => g.fast_cores = pick(fast),
                        _ => {}
                    }
                }
                save();
                p.show(&ui);
            });
        }
        {
            let (weak, p, save) = (ui.as_weak(), page.clone(), save.clone());
            ui.on_bo_game_act(move |what| {
                let Some(ui) = weak.upgrade() else { return };
                let key = ui.get_bo_g_key().to_string();
                let playing = p.handle.live.lock().unwrap().playing.as_ref().is_some_and(|g| g.exe.to_ascii_lowercase() == key);
                {
                    let mut c = p.conf.lock().unwrap();
                    match what.as_str() {
                        "reset" => {
                            if let Some(g) = c.games.get_mut(&key) {
                                (g.boost, g.focus, g.apps, g.overlay, g.fast_cores) = (None, None, None, None, None);
                            }
                        }
                        "folder" => crate::tools::extra::show_in_explorer(&key),
                        "ignore" => {
                            if let Some(g) = c.games.get_mut(&key) {
                                g.ignored = !g.ignored;
                                if g.ignored && playing {
                                    let _ = p.handle.tx.send(Cmd::StopBoost);
                                }
                            }
                        }
                        "remove" => {
                            if let Some(g) = c.games.remove(&key) {
                                if g.gpu_set {
                                    boost::win::set_fast_gpu(&key, false);
                                }
                            }
                            ui.set_bo_g_key(SharedString::new());
                        }
                        _ => {}
                    }
                }
                save();
                p.show(&ui);
            });
        }
        {
            let weak = ui.as_weak();
            ui.on_bo_game_add(move || {
                let weak = weak.clone();
                // Windows' Open dialog waits for the user, so it runs on its own thread.
                std::thread::spawn(move || {
                    if let Some(exe) = boost::win::pick_exe() {
                        let _ = weak.upgrade_in_event_loop(move |ui| ui.invoke_bo_game_added(exe.into()));
                    }
                });
            });
        }
        {
            let (weak, p, save) = (ui.as_weak(), page.clone(), save.clone());
            ui.on_bo_game_added(move |exe| {
                let Some(ui) = weak.upgrade() else { return };
                let key = exe.to_ascii_lowercase();
                {
                    let mut c = p.conf.lock().unwrap();
                    let g = c.games.entry(key.clone()).or_default();
                    g.added = true;
                    g.ignored = false;
                    if g.name.is_empty() {
                        g.name = boost::detect::pretty_name(&exe);
                    }
                }
                save();
                ui.set_bo_g_key(key.into());
                p.show(&ui);
            });
        }
        // Auto-tune or the graphics choice saved something from the boost thread.
        {
            let (p, save) = (page.clone(), save.clone());
            let t = slint::Timer::default();
            t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(3), move || {
                if p.handle.changed.swap(false, Ordering::Relaxed) {
                    save();
                }
            });
            std::mem::forget(t);
        }
        page
    }

    /// Fills the page; called every second while it's open.
    pub fn show(&self, ui: &AppWindow) {
        let live = self.handle.live.lock().unwrap().clone();
        let conf = self.conf.lock().unwrap().clone();
        ui.set_bo_has_fast_cores(live.fast_cores);
        ui.set_bo_multi_gpu(live.gpus > 1);
        ui.set_bo_playing(live.playing.is_some());
        ui.set_bo_message(live.message.as_str().into());
        ui.set_bo_tune_status(live.tune.as_str().into());
        ui.set_bo_waiting(
            format!(
                "Start a game and Revka notices it: games from your launchers ({} found) are recognised by their folder, and any full-screen program that's drawing frames counts too. This keeps working when you close the window, from Revka's icon by the clock.",
                live.library
            )
            .into(),
        );
        if let Some(p) = &live.playing {
            ui.set_bo_game(p.name.as_str().into());
            let mins = p.since.map(|s| s.elapsed().as_secs() / 60).unwrap_or(0);
            ui.set_bo_elapsed(if mins == 0 { "Just started".into() } else if mins == 1 { "Playing for 1 minute".into() } else { format!("Playing for {mins} minutes").into() });
            ui.set_bo_verdict(live.report.verdict.as_str().into());
            let dash = || SharedString::from("—");
            ui.set_bo_fps(live.fps.map_or_else(dash, |v| format!("{v:.0}").into()));
            ui.set_bo_low(live.low1.map_or_else(dash, |v| format!("{v:.0}").into()));
            ui.set_bo_frame(live.frame.map_or_else(dash, |v| format!("{v:.1} ms").into()));
            // The graph: the last 120 frames, scaled to the slowest of them (at least 33 ms).
            let recent: Vec<f32> = live.frame_ms.iter().rev().take(120).rev().copied().collect();
            let top = recent.iter().copied().fold(33.3f32, f32::max);
            ui.set_bo_graph(ModelRc::new(VecModel::from(recent.iter().map(|v| v / top).collect::<Vec<f32>>())));
            ui.set_bo_graph_max(if recent.is_empty() { SharedString::default() } else { format!("top {top:.0} ms").into() });
            let l = &live.last;
            let pct = |v: f32| (v / 100.0).clamp(0.005, 1.0);
            let mut readings = vec![
                BarRow { value: l.gpu.map_or("—".into(), |v| format!("{v:.0} %")).into(), fraction: l.gpu.map_or(0.0, pct), warn: l.gpu.is_some_and(|v| v >= 93.0), ..row("gpu", "Graphics card", "") },
                BarRow { value: format!("{:.0} %", l.cpu).into(), fraction: pct(l.cpu), ..row("cpu", "CPU, all cores", "") },
                BarRow { value: format!("{:.0} %", l.cpu_max_core).into(), fraction: pct(l.cpu_max_core), warn: l.cpu_max_core >= 90.0, ..row("core", "Busiest CPU thread", "A game held back by one thread shows here.") },
            ];
            if let Some(v) = l.vram_pct {
                readings.push(BarRow { value: format!("{v:.0} %").into(), fraction: pct(v), warn: v >= 92.0, ..row("vram", "Video memory", "") });
            }
            readings.push(BarRow { value: format!("{:.0} %", l.ram_pct).into(), fraction: pct(l.ram_pct), warn: l.ram_pct >= 90.0, ..row("ram", "System memory", "") });
            set_rows(ui.get_bo_readings(), readings, |m| ui.set_bo_readings(m));
            let mut fixes = Vec::new();
            let rows: Vec<BarRow> = live
                .report
                .suggestions
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let key = format!("fix{i}:{}", s.title);
                    fixes.push((key.clone(), s.fix.clone()));
                    BarRow { warn: s.level == 2, action: s.label.into(), ..row(key, s.title.as_str(), s.detail.as_str()) }
                })
                .collect();
            *self.fixes.borrow_mut() = fixes;
            set_rows(ui.get_bo_suggestions(), rows, |m| ui.set_bo_suggestions(m));
            ui.set_bo_active(ModelRc::new(VecModel::from(live.active.iter().map(|a| SharedString::from(a.as_str())).collect::<Vec<_>>())));
        }
        // Programs to pause or close.
        let apps: Vec<BarRow> = conf
            .apps
            .iter()
            .map(|a| BarRow {
                value: if a.pause { "Paused while playing".into() } else { "Closed while playing".into() },
                action: "Remove".into(),
                action2: if a.pause { "Close it instead".into() } else { "Pause it instead".into() },
                ..row(a.name.as_str(), a.name.as_str(), "")
            })
            .collect();
        set_rows(ui.get_bo_apps(), apps, |m| ui.set_bo_apps(m));
        if ui.get_bo_tab() == "settings" {
            self.refresh_running(ui, &conf);
        }
        if ui.get_bo_tab() == "games" {
            self.show_games(ui, &conf, live.library);
        }
        let tuned: Vec<BarRow> = conf
            .games
            .iter()
            .filter(|(_, g)| g.tuned.is_some())
            .map(|(k, g)| BarRow { action: "Tune again".into(), ..row(k.as_str(), if g.name.is_empty() { k.as_str() } else { g.name.as_str() }, g.tuned.clone().unwrap_or_default()) })
            .collect();
        set_rows(ui.get_bo_tuned(), tuned, |m| ui.set_bo_tuned(m));
    }

    /// The "Your games" list and the open game's settings.
    fn show_games(&self, ui: &AppWindow, conf: &BoostConf, library: usize) {
        let mut games: Vec<(&String, &GameProfile)> = conf.games.iter().filter(|(_, g)| g.last_played.is_some() || g.added || g.ignored).collect();
        // Ignored ones last; the rest by when they were last played.
        games.sort_by(|a, b| a.1.ignored.cmp(&b.1.ignored).then(b.1.last_played.cmp(&a.1.last_played)).then(a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
        let rows: Vec<BarRow> = games
            .iter()
            .map(|(k, g)| {
                let mut detail = if g.ignored {
                    "Ignored".to_string()
                } else {
                    match &g.last_played {
                        Some(t) if g.plays == 1 => format!("Played on {}", day(t)),
                        Some(t) => format!("Last played on {} · {} times", day(t), g.plays),
                        None => "Added by you · not played yet".into(),
                    }
                };
                if !g.ignored && g.custom() {
                    let mut own = Vec::new();
                    if g.boost == Some(false) {
                        own.push("boost off");
                    }
                    if let Some(f) = g.fast_cores {
                        own.push(if f { "fast cores" } else { "all cores" });
                    }
                    if let Some(f) = g.focus {
                        own.push(if f { "focus mode on" } else { "focus mode off" });
                    }
                    if g.apps == Some(false) {
                        own.push("apps left running");
                    }
                    if g.overlay == Some(false) {
                        own.push("overlay off");
                    }
                    detail += &format!(" · {}", own.join(", "));
                }
                BarRow { opens: true, ..row(k.as_str(), if g.name.is_empty() { boost::detect::pretty_name(k) } else { g.name.clone() }, detail) }
            })
            .collect();
        set_rows(ui.get_bo_games(), rows, |m| ui.set_bo_games(m));
        let listed = games.iter().filter(|(_, g)| !g.ignored).count();
        ui.set_bo_games_note(
            format!(
                "Games appear here once you've played them{}. Click one for its own settings; anything you don't change follows Game Boost's settings.",
                if library > listed { format!(" ({library} found in your launchers)") } else { String::new() }
            )
            .into(),
        );
        let key = ui.get_bo_g_key().to_string();
        if let Some(g) = conf.games.get(&key) {
            ui.set_bo_g_path(key.as_str().into());
            ui.set_bo_g_ignored(g.ignored);
            ui.set_bo_g_custom(g.custom());
            ui.set_bo_g_added(g.added);
            ui.set_bo_g_boost(g.boost.unwrap_or(true));
            ui.set_bo_g_focus(g.focus.unwrap_or(conf.focus));
            ui.set_bo_g_apps(g.apps.unwrap_or(true));
            ui.set_bo_g_overlay(g.overlay.unwrap_or(true));
            ui.set_bo_g_fast(g.fast_cores.unwrap_or(conf.fast_cores));
        } else if !key.is_empty() {
            ui.set_bo_g_key(SharedString::new());
        }
    }

    /// The programs running now in the user's session, for "Add a running program".
    fn refresh_running(&self, ui: &AppWindow, conf: &BoostConf) {
        let mut apps = crate::tools::memory::Apps::new();
        let top = apps.top(60);
        let mut names: Vec<String> = top
            .into_iter()
            .map(|(_, n, _)| n)
            .filter(|n| !crate::boost::advisor::keep(n) && !conf.apps.iter().any(|a| a.name.eq_ignore_ascii_case(n)))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup();
        if *self.running.borrow() != names {
            ui.set_bo_running(ModelRc::new(VecModel::from(names.iter().map(|n| SharedString::from(n.as_str())).collect::<Vec<_>>())));
            if ui.get_bo_running_pick() as usize >= names.len() {
                ui.set_bo_running_pick(0);
            }
            *self.running.borrow_mut() = names;
        }
    }
}

/// "2026-12-20T14:02:00Z" → "20 Dec 2026".
fn day(iso: &str) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let y = iso.get(0..4).unwrap_or("");
    let m = iso.get(5..7).and_then(|m| m.parse::<usize>().ok()).filter(|m| (1..=12).contains(m));
    let d = iso.get(8..10).and_then(|d| d.parse::<u32>().ok());
    match (m, d) {
        (Some(m), Some(d)) => format!("{d} {} {y}", MONTHS[m - 1]),
        _ => iso.to_string(),
    }
}
