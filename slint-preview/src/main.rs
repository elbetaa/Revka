// No console window next to the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod sensors;
mod boost;
mod tray;
mod devices;
mod devices_page;
mod taskbar;
mod boost_page;
mod overlay;
mod overlay_page;
mod cooling;
mod hw;
mod settings;
mod tools;
mod tweaks;
mod system;
mod titlebar;
mod update;
mod update_page;
mod recorder;
mod keyblock;
mod replay_page;
mod notice;
mod appicons;
mod share;
mod links;
mod devlog;

use sensors::{Sensors, Stats};
use settings::Settings;
use slint::{Color, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

/// The sidebar: sections with their pages (id, name, icon).
const GROUPS: [(&str, &[(&str, &str, &str)]); 5] = [
    ("Home", &[("home", "Home", "house")]),
    ("Play", &[("boost", "Game Boost", "rocket"), ("overlay", "Overlay", "layers"), ("replay", "Replay", "video")]),
    ("Hardware", &[("monitor", "Monitor", "activity"), ("cooling", "Cooling", "fan"), ("devices", "Devices", "mouse")]),
    (
        "Tweaks",
        &[
            ("privacy", "Privacy", "shield"),
            ("debloat", "Debloat", "package"),
            ("services", "Services", "server-cog"),
            ("performance", "Performance", "zap"),
            ("system", "System", "monitor-cog"),
            ("history", "History", "history"),
        ],
    ),
    ("Tools", &[("memory", "Memory", "memory-stick"), ("network", "Network", "wifi"), ("maintenance", "Maintenance", "wrench")]),
];

/// The accent colours on offer next to Windows' own (the same row as rustyfiles).
/// The words each settings card is found by (section, words), as in app.slint.
const CARDS: [(i32, &str); 15] = [
    (0, "Theme dark light system"),
    (0, "Background solid OLED black midnight graphite accent tint glow"),
    (0, "Accent colour color"),
    (1, "Notifications notices where corner position pop-up clip saved battery"),
    (1, "Notification sound click pop chime wav audio volume loud quiet"),
    (1, "Try test notice preview"),
    (2, "Rendering mode drawing cpu gpu"),
    (2, "Performance info status bar"),
    (3, "About version licences credits links GitHub"),
    (6, "Updates check install automatically new version GitHub"),
    (3, "Developer logs debug log files report problem crash"),
    (3, "Slint"),
    (5, "Start with Windows startup sign in administrator"),
    (5, "Close to tray notification area background keep running window X"),
    (5, "Start hidden tray notification area sign in Windows background"),
];

/// The first is Revka's own orange, from the icon (the standard accent since 2.6).
const SWATCHES: [u32; 10] = [0xFF6A2B, 0x0078D4, 0x8764B8, 0xE3008C, 0xE81123, 0xF7630C, 0xFFB900, 0x10893E, 0x00B7C3, 0x7A7574];

struct Nav {
    /// The page open in each group, so a group opens where it was left.
    last: HashMap<String, String>,
    page: String,
}

fn rgb(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Lays out the sidebar rows (folded sections hide their pages) and places the highlight.
/// Something shows the sensor readings (the window or the overlay): read them every second.
static READINGS_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

thread_local! {
    /// The tweak pages; the window's thread owns them.
    static TWEAKS: Rc<tweaks::ui::TweakPages> = tweaks::ui::TweakPages::new();
    /// The Tools pages.
    static TOOLS: Rc<tools::Tools> = tools::Tools::new();
}

/// The group a page belongs to (Settings is its own).
fn group_of(page: &str) -> &'static str {
    GROUPS.iter().find(|(_, p)| p.iter().any(|(id, _, _)| *id == page)).map(|(g, _)| *g).unwrap_or("Settings")
}

/// The settings sections in the row under the top bar: (name, section number).
const SETTING_SECTIONS: [(&str, i32); 6] = [("Appearance", 0), ("Notifications", 1), ("Start-up", 5), ("Updates", 6), ("Performance", 2), ("About", 3)];

/// Shows the open group in the top bar and its pages in the row under it.
fn layout_nav(ui: &AppWindow, nav: &Nav) {
    let group = group_of(&nav.page);
    ui.set_group(group.into());
    let pills: Vec<NavEntry> = if group == "Settings" {
        SETTING_SECTIONS.iter().map(|(l, n)| NavEntry { id: "settings".into(), label: (*l).into(), icon: "".into(), section: false, collapsed: false, y: *n as f32 }).collect()
    } else {
        GROUPS.iter().find(|(g, _)| *g == group).map(|(_, p)| p.iter().map(|(id, l, ic)| NavEntry { id: (*id).into(), label: (*l).into(), icon: (*ic).into(), section: false, collapsed: false, y: 0.0 }).collect()).unwrap_or_default()
    };
    ui.set_pills(ModelRc::new(VecModel::from(pills)));
    ui.set_page(nav.page.as_str().into());
    let label = GROUPS.iter().flat_map(|(_, p)| p.iter()).find(|(id, _, _)| *id == nav.page).map(|(_, l, _)| *l).unwrap_or("Settings");
    ui.set_page_label(label.into());
}

fn apply_theme(ui: &AppWindow, choice: i32) {
    let dark = match choice {
        1 => true,
        2 => false,
        _ => system::dark_mode(),
    };
    Theme::get(ui).set_dark(dark);
    system::dark_title_bar(ui.window(), dark);
}

fn apply_accent(ui: &AppWindow, choice: i32, own: Option<Color>) {
    let theme = Theme::get(ui);
    let dark = theme.get_dark();
    let colour = match choice {
        -2 => own.unwrap_or_else(|| theme.get_accent()),
        i if i >= 0 => rgb(SWATCHES[i as usize]),
        // Windows' own: its lighter shade on the dark theme, its darker one on the light theme (as Windows does).
        _ => system::accent(dark).map(rgb).unwrap_or_else(|| rgb(if dark { 0x60CDFF } else { 0x005FB8 })),
    };
    theme.set_accent(colour);
    // The accent tint background: the solid greys with a little of the accent mixed in.
    let mix = |base: u32, amount: f32| {
        let (r, g, b) = (((base >> 16) & 255) as f32, ((base >> 8) & 255) as f32, (base & 255) as f32);
        let m = |a: f32, c: u8| (a + (c as f32 - a) * amount).round() as u8;
        Color::from_rgb_u8(m(r, colour.red()), m(g, colour.green()), m(b, colour.blue()))
    };
    if dark {
        theme.set_tint_window(mix(0x202020, 0.10));
        theme.set_tint_pane(mix(0x1a1a1a, 0.07));
    } else {
        theme.set_tint_window(mix(0xf3f3f3, 0.10));
        theme.set_tint_pane(mix(0xf9f9f9, 0.05));
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // A helper copy that makes a clip's timeline pictures and exits (its memory goes with it).
    let args: Vec<std::path::PathBuf> = std::env::args_os().map(Into::into).collect();
    if args.len() == 4 && args[1].as_os_str() == "--strip" {
        std::process::exit(if recorder::make_strip_file(&args[2], &args[3]) { 0 } else { 1 });
    }
    // After an update: wait for the previous copy to close and remove it.
    update::finish_update();
    // Started as gamekit.exe or framecraft.exe (an old version updated itself in place, or an old
    // start-up task or shortcut): put a revka.exe next to it if there isn't one, and hand over to it.
    // The old file stays, so shortcuts to it keep working.
    if let Ok(exe) = std::env::current_exe() {
        let stem = exe.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        let revka = exe.with_file_name("Revka.exe");
        if (stem == "framecraft" || stem == "gamekit") && (revka.exists() || std::fs::copy(&exe, &revka).is_ok()) {
            let args = std::env::args().skip(1).filter(|a| !a.starts_with("--after-update="));
            if std::process::Command::new(&revka).args(args).current_dir(exe.parent().unwrap_or(std::path::Path::new("."))).spawn().is_ok() {
                return Ok(());
            }
        }
    }
    // Started again while running: open the running one instead.
    if tray::already_running() {
        return Ok(());
    }
    // The app was called FrameCraft, and Gamekit before that: its settings and clips come over once.
    settings::migrate_old_names();
    // A crash hands every fan Revka controls back to the board first.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        hw::superio::emergency_restore();
        // What went wrong, for a bug report: crash.log in the data folder.
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let line = format!("{} thread '{thread}': {info}\n", recorder::today());
        for d in [settings::folder(), devlog::dir()].into_iter().flatten() {
            let _ = std::fs::create_dir_all(&d);
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join("crash.log")) {
                use std::io::Write;
                let _ = f.write_all(line.as_bytes());
            }
        }
        default_hook(info);
    }));
    #[cfg(windows)]
    native_crash_log();
    // How the window is drawn: chosen once, before it exists (Slint can't change it later).
    let render = choose_renderer();
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        // The graphics card couldn't draw it: start again on the CPU.
        Err(e) if render.gpu => {
            devlog::log("render", &format!("the graphics card couldn't open the window ({e}); starting again on the CPU"));
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe)
                    .arg("--render=cpu")
                    .arg(format!("--after-update={}", std::process::id()))
                    .args(std::env::args().skip(1).filter(|a| !a.starts_with("--after-update=") && a != "--render=cpu"))
                    .spawn();
            }
            return Ok(());
        }
        Err(e) => return Err(e),
    };

    // ---- Sidebar
    let nav = Rc::new(RefCell::new(Nav { last: HashMap::new(), page: "home".into() }));
    layout_nav(&ui, &nav.borrow());
    {
        let (weak, nav) = (ui.as_weak(), nav.clone());
        ui.on_nav_clicked(move |id| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut n = nav.borrow_mut();
                n.page = id.to_string();
                let g = group_of(&n.page).to_string();
                n.last.insert(g, id.to_string());
            }
            layout_nav(&ui, &nav.borrow());
            TWEAKS.with(|t| t.show(&ui));
            TOOLS.with(|t| t.tick(&ui));
        });
    }
    {
        // A group in the top bar: its page that was open last, else its first.
        let weak = ui.as_weak();
        let nav = nav.clone();
        ui.on_group_clicked(move |g| {
            let Some(ui) = weak.upgrade() else { return };
            let first = GROUPS.iter().find(|(x, _)| *x == g.as_str()).and_then(|(_, p)| p.first()).map(|(id, _, _)| id.to_string());
            let Some(first) = first else { return };
            let page = nav.borrow().last.get(g.as_str()).cloned().unwrap_or(first);
            ui.invoke_nav_clicked(page.into());
        });
    }

    // ---- Look: saved choices, else theme and accent follow Windows.
    let saved = Rc::new(RefCell::new(Settings::load()));
    ui.set_swatches(ModelRc::new(VecModel::from(SWATCHES.iter().map(|c| rgb(*c)).collect::<Vec<_>>())));
    let own_colour: Rc<RefCell<Option<Color>>> = Rc::new(RefCell::new(saved.borrow().own_accent.map(rgb)));
    let cooling = Rc::new(RefCell::new(cooling::Cooling::new(saved.borrow().cooling.clone())));
    {
        let s = saved.borrow();
        let accent = if s.accent >= SWATCHES.len() as i32 || s.accent < -2 || (s.accent == -2 && s.own_accent.is_none()) { -1 } else { s.accent };
        ui.set_theme_choice(s.theme.clamp(0, 2));
        ui.set_accent_choice(accent);
        ui.set_background_choice(s.background.clamp(0, 5));
        Theme::get(&ui).set_style(s.background.clamp(0, 5));
        ui.set_status_bar(s.status_bar);
        apply_theme(&ui, s.theme.clamp(0, 2));
        apply_accent(&ui, accent, *own_colour.borrow());
        if let Some((w, h)) = s.window {
            if w >= 960.0 && h >= 600.0 {
                ui.window().set_size(slint::LogicalSize::new(w, h));
            }
        }
    }
    // ---- Notices and developer logs.
    {
        let s = saved.borrow();
        devlog::set(s.dev_logs);
        devlog::log("start", &format!("Revka {} started{}", env!("CARGO_PKG_VERSION"), if std::env::args().any(|a| a == "--startup") { " by Windows at sign-in" } else { "" }));
        notice::configure(&s.notices);
        ui.set_nt_corner(s.notices.corner.clamp(0, 3));
        ui.set_nt_sound(s.notices.sound.clamp(0, 5));
        ui.set_nt_volume(s.notices.volume.clamp(0, 100) as f32);
        ui.set_nt_file(s.notices.sound_file.clone().into());
        ui.set_dev_logs(s.dev_logs);
        ui.set_render_mode(s.render_mode.clamp(0, 2));
        ui.set_dev_logs_folder(devlog::exe_dir().map(|d| d.display().to_string()).unwrap_or_default().into());
    }
    // Writes what's on screen now to the settings file.
    let store = {
        let (weak, saved, own, cooling) = (ui.as_weak(), saved.clone(), own_colour.clone(), cooling.clone());
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut s = saved.borrow_mut();
            s.cooling = cooling.borrow().setup.clone();
            s.theme = ui.get_theme_choice();
            s.background = ui.get_background_choice();
            s.accent = ui.get_accent_choice();
            s.own_accent = own.borrow().map(|c| (c.red() as u32) << 16 | (c.green() as u32) << 8 | c.blue() as u32);
            s.status_bar = ui.get_status_bar();
            s.expert_mode = ui.get_expert_mode();
            s.auto_ram = ui.get_auto_ram();
            s.auto_ram_threshold = ui.get_auto_ram_threshold();
            s.auto_ram_cooldown = ui.get_auto_ram_cooldown();
            s.overlay = ui.get_overlay_on();
            s.close_to_tray = ui.get_close_to_tray();
            s.start_hidden = ui.get_start_hidden();
            s.notices = notice::NoticeConf { corner: ui.get_nt_corner(), sound: ui.get_nt_sound(), volume: ui.get_nt_volume().round() as i32, sound_file: ui.get_nt_file().to_string() };
            notice::configure(&s.notices);
            s.dev_logs = ui.get_dev_logs();
            s.render_mode = ui.get_render_mode().clamp(0, 2);
            devlog::set(s.dev_logs);
            // A window that was never opened (started in the tray) has no size to keep.
            let size = ui.window().size().to_logical(ui.window().scale_factor());
            if size.width >= 200.0 {
                s.maximized = ui.window().is_maximized();
                if !s.maximized {
                    s.window = Some((size.width, size.height));
                }
            }
            s.save();
        })
    };
    {
        let store = store.clone();
        ui.on_settings_changed(move || store());
    }
    {
        let (weak, store) = (ui.as_weak(), store.clone());
        // A new sound or volume is played once the slider stops moving.
        let hear = Rc::new(slint::Timer::default());
        ui.on_nt_changed(move |preview| {
            store();
            if preview {
                let weak = weak.clone();
                hear.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(250), move || {
                    if let Some(ui) = weak.upgrade() {
                        notice::play_sound(&notice::NoticeConf { corner: ui.get_nt_corner(), sound: ui.get_nt_sound(), volume: ui.get_nt_volume().round() as i32, sound_file: ui.get_nt_file().to_string() });
                    }
                });
            }
        });
    }
    ui.on_nt_test(notice::test);
    {
        let (weak, store) = (ui.as_weak(), store.clone());
        ui.on_nt_pick_file(move || {
            let weak = weak.clone();
            let store = store.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            notice::pick_sound(move |p| {
                let _ = tx.send(p);
            });
            // The dialog runs on its own thread: wait for its answer here, without blocking the window.
            let timer = Rc::new(slint::Timer::default());
            let t2 = timer.clone();
            timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(200), move || {
                let Ok(p) = rx.try_recv() else { return };
                t2.stop();
                let (Some(ui), Some(p)) = (weak.upgrade(), p) else { return };
                ui.set_nt_file(p.into());
                ui.set_nt_sound(5);
                store();
                notice::play_sound(&notice::NoticeConf { corner: ui.get_nt_corner(), sound: 5, volume: ui.get_nt_volume().round() as i32, sound_file: ui.get_nt_file().to_string() });
            });
            std::mem::forget(timer);
        });
    }
    {
        let store = store.clone();
        ui.on_dev_logs_toggled(move || store());
    }
    {
        // Rendering: a new choice applies when Revka starts again.
        let started = saved.borrow().render_mode.clamp(0, 2);
        let (weak, store) = (ui.as_weak(), store.clone());
        ui.on_render_chosen(move |i| {
            store();
            if let Some(ui) = weak.upgrade() {
                ui.set_render_restart(i != started);
            }
        });
    }
    {
        let store = store.clone();
        ui.on_restart_app(move || {
            store();
            devlog::log("render", "restarting for the new rendering choice");
            // The new copy waits for this one to close (as after an update), then opens its window.
            if let Ok(exe) = std::env::current_exe() {
                if std::process::Command::new(exe).arg(format!("--after-update={}", std::process::id())).spawn().is_ok() {
                    let _ = slint::quit_event_loop();
                }
            }
        });
    }
    // How long each frame takes to draw on the graphics card (the CPU renderer doesn't report it).
    if RENDER.get().is_some_and(|r| r.gpu) {
        let mut began: Option<std::time::Instant> = None;
        let _ = ui.window().set_rendering_notifier(move |state, _| match state {
            slint::RenderingState::BeforeRendering => began = Some(std::time::Instant::now()),
            slint::RenderingState::AfterRendering => {
                if let Some(t) = began.take() {
                    LAST_FRAME_US.store(t.elapsed().as_micros().min(u32::MAX as u128) as u32, std::sync::atomic::Ordering::Relaxed);
                }
            }
            _ => {}
        });
    }
    ui.on_open_dev_logs(|| {
        if let Some(d) = devlog::exe_dir() {
            tools::extra::open_folder(&d.display().to_string());
        }
    });
    {
        // Clicking a notice that opens something.
        let weak = std::sync::Mutex::new(ui.as_weak());
        notice::on_click(move |a| {
            let weak = weak.lock().unwrap().clone();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                bring_back(&ui);
                if a == notice::Action::NewClips && recorder::REVIEW_NOTE.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    ui.invoke_nav_clicked("replay".into());
                    ui.set_rp_tab("library".into());
                    ui.set_rp_new_only(true);
                    ui.invoke_rp_lib_refresh();
                }
            });
        });
    }
    {
        let (weak, own, store) = (ui.as_weak(), own_colour.clone(), store.clone());
        ui.on_theme_chosen(move |choice| {
            let Some(ui) = weak.upgrade() else { return };
            apply_theme(&ui, choice);
            apply_accent(&ui, ui.get_accent_choice(), *own.borrow());
            store();
        });
    }
    {
        let (weak, store) = (ui.as_weak(), store.clone());
        ui.on_background_chosen(move |choice| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_background_choice(choice);
            Theme::get(&ui).set_style(choice);
            store();
        });
    }
    {
        let (weak, own, store) = (ui.as_weak(), own_colour.clone(), store.clone());
        ui.on_accent_chosen(move |choice| {
            let Some(ui) = weak.upgrade() else { return };
            apply_accent(&ui, choice, *own.borrow());
            store();
        });
    }
    {
        let (weak, own, store) = (ui.as_weak(), own_colour.clone(), store.clone());
        ui.on_own_accent(move |text| {
            let Some(ui) = weak.upgrade() else { return false };
            let hex = text.trim().trim_start_matches('#');
            if hex.len() != 6 {
                return false;
            }
            let Ok(v) = u32::from_str_radix(hex, 16) else { return false };
            *own.borrow_mut() = Some(rgb(v));
            ui.set_accent_choice(-2);
            apply_accent(&ui, -2, Some(rgb(v)));
            store();
            true
        });
    }
    {
        // The window's size and the choices are kept for next time.
        let store = store.clone();
        ui.window().on_close_requested(move || {
            store();
            hw::shutdown();
            slint::CloseRequestResponse::HideWindow
        });
    }

    // ---- Settings: a card shows in its own section, or anywhere when its words match the search.
    ui.on_card_shown(|section, words, query, current| {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return section == current;
        }
        words.to_lowercase().contains(&query)
    });
    ui.on_any_shown(|query| {
        let query = query.trim().to_lowercase();
        CARDS.iter().any(|(_, words)| words.to_lowercase().contains(&query))
    });

    // ---- This PC
    let mut sensors = Sensors::new();
    let info = sensors.info();
    ui.set_pc_line(format!("{} · {}", info.cpu_name, info.gpu_name.clone().unwrap_or_else(|| "graphics card not found".into())).into());
    let specs = vec![
        Spec { name: "Processor".into(), value: format!("{} ({} threads)", info.cpu_name, info.cpu_threads).into() },
        Spec { name: "Graphics".into(), value: info.gpu_name.clone().unwrap_or_else(|| "—".into()).into() },
        Spec { name: "Memory".into(), value: format!("{:.1} GB", info.ram_total_gb).into() },
        Spec { name: "Windows".into(), value: info.windows.clone().into() },
    ];
    ui.set_specs(ModelRc::new(VecModel::from(specs)));

    // ---- Overlay
    let latest = Arc::new(Mutex::new(sensors.read()));
    let hw_snap = Arc::new(Mutex::new(hw::Snapshot::default()));
    let ov_conf = Arc::new(Mutex::new({
        let mut c = saved.borrow().overlay_conf.clone();
        c.complete();
        c
    }));
    overlay::start(overlay::Sources {
        stats: latest.clone(),
        hw: hw_snap.clone(),
        frames: Arc::new(overlay::frames::Frames::new()),
        ping: Arc::new(Mutex::new(tools::network::Pinger { target: "1.1.1.1".into(), ..Default::default() })),
        pinging: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        conf: ov_conf.clone(),
    });
    {
        let store = store.clone();
        ui.on_overlay_toggled(move |on| {
            overlay::set_visible(on);
            store();
        });
    }
    if saved.borrow().overlay {
        ui.set_overlay_on(true);
        overlay::set_visible(true);
    }
    overlay_page::wire(&ui, ov_conf.clone(), saved.clone(), store.clone());
    let devices_page = devices_page::Page::new(&ui, saved.clone(), store.clone());
    let _update_timer = update_page::wire(&ui, saved.clone(), store.clone());
    let _replay_timer = replay_page::wire(&ui, saved.clone(), store.clone());
    #[cfg(windows)]
    overlay::etw::test_if_asked();
    keyblock::restore();
    {
        let weak = ui.as_weak();
        ui.on_win_minimize(move || {
            if let Some(ui) = weak.upgrade() {
                titlebar::minimize(&ui);
            }
        });
        let weak = ui.as_weak();
        ui.on_win_maximize(move || {
            if let Some(ui) = weak.upgrade() {
                titlebar::toggle_maximize(&ui);
            }
        });
        let weak = ui.as_weak();
        ui.on_win_close(move || {
            if let Some(ui) = weak.upgrade() {
                titlebar::close(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_dev_open(move || {
            let Some(ui) = weak.upgrade() else { return };
            bring_back(&ui);
            ui.invoke_nav_clicked("devices".into());
        });
    }
    let boost_page = boost_page::Page::new(&ui, saved.clone(), store.clone(), latest.clone(), hw_snap.clone());

    // ---- Sensors: driver, start with Windows.
    system::move_old_task();
    ui.set_start_with_windows(system::starts_with_windows());
    {
        let weak = ui.as_weak();
        ui.on_install_driver(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_sensors_message(match system::install_driver() {
                Ok(()) => "The driver installer is open in a separate window. Revka picks the driver up by itself a few seconds after it's installed.".into(),
                Err(e) => e.into(),
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_start_with_windows_toggled(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            let ok = system::set_start_with_windows(on);
            let now = system::starts_with_windows();
            ui.set_start_with_windows(now);
            ui.set_sensors_message(if ok { SharedString::new() } else { "Windows didn't accept the change to the start-up task.".into() });
        });
    }

    // ---- Readings on their own thread, once a second; the window picks them up on its own thread.
    let plan = Arc::new(Mutex::new(saved.borrow().fan_control.clone()));
    {
        let (latest, hw_snap, plan) = (latest.clone(), hw_snap.clone(), plan.clone());
        let info_gpu = info.gpu_name.clone();
        std::thread::spawn(move || {
            let mut hw = hw::Hw::new();
            hw.igpu = info_gpu.as_deref().is_some_and(hw::integrated);
            loop {
                // Nothing shows the readings (window in the tray, overlay off, fans not controlled):
                // every 5 seconds instead of every second.
                let mut quiet = 0;
                while quiet < 4 && !READINGS_WANTED.load(std::sync::atomic::Ordering::Relaxed) && !plan.lock().unwrap().enabled {
                    std::thread::sleep(Duration::from_millis(1000));
                    quiet += 1;
                }
                let mut s = sensors.read();
                let p = plan.lock().unwrap().clone();
                let snap = hw.read(&s, &p);
                s.cpu_temp = snap.cpu_c;
                if s.gpu_temp.is_none() {
                    if let Some(t) = snap.gpu_c {
                        s.gpu_temp = Some(t.round() as u32);
                        s.gpu_temp_src = "Same chip as the CPU";
                    }
                }
                *latest.lock().unwrap() = s;
                *hw_snap.lock().unwrap() = snap;
                std::thread::sleep(Duration::from_millis(1000));
            }
        });
    }
    // ---- Fan control
    ui.set_fan_control_on(plan.lock().unwrap().enabled);
    ui.set_source_names(ModelRc::new(VecModel::from(hw::control::SOURCES.iter().map(|(_, n)| SharedString::from(*n)).collect::<Vec<_>>())));
    // Changes the plan, saves it and shows it.
    let change_plan: Rc<dyn Fn(&dyn Fn(&mut hw::control::FanControl, &str))> = {
        let (weak, plan, saved, store) = (ui.as_weak(), plan.clone(), saved.clone(), store.clone());
        Rc::new(move |f| {
            let Some(ui) = weak.upgrade() else { return };
            let header = ui.get_sel_header().to_string();
            {
                let mut p = plan.lock().unwrap();
                f(&mut p, &header);
                saved.borrow_mut().fan_control = p.clone();
            }
            store();
            show_plan(&ui, &plan.lock().unwrap(), None);
        })
    };
    {
        let (weak, change_plan) = (ui.as_weak(), change_plan.clone());
        ui.on_fan_control_toggled(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            if on {
                // Not on until the warning is accepted.
                ui.set_fan_control_on(false);
                ui.set_risk_accepted(false);
                ui.set_show_fan_warning(true);
            } else {
                change_plan(&|p, _| p.enabled = false);
            }
        });
    }
    {
        let (weak, change_plan) = (ui.as_weak(), change_plan.clone());
        ui.on_fan_control_accept(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_show_fan_warning(false);
            ui.set_fan_control_on(true);
            change_plan(&|p, _| {
                p.enabled = true;
                p.accepted = true;
            });
        });
    }
    {
        let change_plan = change_plan.clone();
        ui.on_mode_picked(move |m| {
            let mode = [hw::control::Mode::Board, hw::control::Mode::Fixed, hw::control::Mode::Curve][m.clamp(0, 2) as usize];
            change_plan(&|p, h| p.plan_mut(h).mode = mode);
        });
    }
    {
        let change_plan = change_plan.clone();
        ui.on_fixed_changed(move |v| {
            change_plan(&|p, h| {
                let floor = hw::control::floor(h);
                p.plan_mut(h).fixed = (v.clamp(0, 100) as u8).max(floor);
            });
        });
    }
    {
        let change_plan = change_plan.clone();
        ui.on_source_picked(move |i| {
            let source = hw::control::SOURCES.get(i as usize).map_or(hw::control::Source::Cpu, |(s, _)| *s);
            change_plan(&|p, h| p.plan_mut(h).source = source);
        });
    }
    {
        let change_plan = change_plan.clone();
        ui.on_preset_picked(move |i| {
            let preset = [hw::control::Preset::Silent, hw::control::Preset::Balanced, hw::control::Preset::Performance][i.clamp(0, 2) as usize];
            change_plan(&|p, h| {
                let plan = p.plan_mut(h);
                plan.points = hw::control::preset(preset, hw::control::is_pump(h));
                plan.mode = hw::control::Mode::Curve;
            });
        });
    }
    {
        let change_plan = change_plan.clone();
        ui.on_point_moved(move |i, v| {
            change_plan(&|p, h| {
                let floor = hw::control::floor(h);
                let plan = p.plan_mut(h);
                if let Some(pt) = plan.points.get_mut(i as usize) {
                    *pt = (v.clamp(0, 100) as u8).max(floor);
                }
                // Hotter never means slower.
                for k in 1..5 {
                    if (k as i32) > i && plan.points[k] < plan.points[k - 1] {
                        plan.points[k] = plan.points[k - 1];
                    }
                }
                for k in (0..4).rev() {
                    if (k as i32) < i && plan.points[k] > plan.points[k + 1] {
                        plan.points[k] = plan.points[k + 1];
                    }
                }
            });
        });
    }
    {
        // A preset on every header with a fan on it (pumps get the pump version).
        let (change_plan, cooling) = (change_plan.clone(), cooling.clone());
        ui.on_all_preset(move |i| {
            let preset = [hw::control::Preset::Silent, hw::control::Preset::Balanced, hw::control::Preset::Performance][i.clamp(0, 2) as usize];
            let headers: Vec<String> = cooling.borrow().setup.fans.iter().filter_map(|f| f.header.clone()).collect();
            change_plan(&|p, _| {
                for h in &headers {
                    let plan = p.plan_mut(h);
                    plan.points = hw::control::preset(preset, hw::control::is_pump(h));
                    plan.mode = hw::control::Mode::Curve;
                }
            });
        });
    }
    {
        let (weak, plan) = (ui.as_weak(), plan.clone());
        ui.on_header_picked(move |h| {
            let Some(ui) = weak.upgrade() else { return };
            let same = ui.get_sel_header() == h;
            ui.set_sel_header(if same { SharedString::new() } else { h });
            show_plan(&ui, &plan.lock().unwrap(), None);
        });
    }
    {
        let (weak, nav) = (ui.as_weak(), nav.clone());
        ui.on_open_settings(move |section| {
            let Some(ui) = weak.upgrade() else { return };
            nav.borrow_mut().page = "settings".into();
            layout_nav(&ui, &nav.borrow());
            ui.set_query(SharedString::new());
            ui.set_settings_section(section);
        });
    }

    // ---- Tweak pages
    ui.set_expert_mode(saved.borrow().expert_mode);
    {
        let weak = ui.as_weak();
        ui.on_tweak_tab_picked(move |k| {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.pick_tab(&ui, &k));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tweak_search_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.show(&ui));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tweak_toggled(move |id, on| {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.toggled(&ui, &id, on));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tweak_chosen(move |id, i| {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.chosen(&ui, &id, i));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tweak_apply_suggested(move || {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.apply_suggested(&ui));
        });
    }
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.on_expert_toggled(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            saved.borrow_mut().expert_mode = on;
            store();
            TWEAKS.with(|t| t.show(&ui));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_history_action(move |k| {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.history_action(&ui, &k));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_tweak_list_action(move |k| {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.list_action(&ui, &k));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_home_action(move |a| {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.home_action(&ui, &a));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_home_apply_all(move || {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.home_apply_all(&ui));
        });
    }
    // Home opens first: start checking for the readiness score.
    TWEAKS.with(|t| t.show(&ui));
    {
        let weak = ui.as_weak();
        ui.on_restart_explorer(move || {
            let Some(ui) = weak.upgrade() else { return };
            TWEAKS.with(|t| t.restart_explorer(&ui));
        });
    }

    // ---- Tools
    ui.set_auto_ram(saved.borrow().auto_ram);
    ui.set_auto_ram_threshold(saved.borrow().auto_ram_threshold);
    ui.set_auto_ram_cooldown(saved.borrow().auto_ram_cooldown);
    macro_rules! tool {
        ($on:ident, |$ui:ident, $t:ident $(, $a:ident: $ty:ty)*| $body:expr) => {{
            let weak = ui.as_weak();
            ui.$on(move |$($a: $ty),*| {
                let Some($ui) = weak.upgrade() else { return };
                TOOLS.with(|$t| {
                    $body;
                    $t.tick(&$ui);
                });
            });
        }};
    }
    tool!(on_mem_trim_all, |ui, t| t.trim_all(&ui));
    tool!(on_mem_clear_standby, |ui, t| t.clear_standby(&ui));
    tool!(on_mem_flush_modified, |ui, t| t.flush_modified(&ui));
    tool!(on_mem_trim, |ui, t, n: SharedString| t.trim(&ui, &n));
    tool!(on_mem_end, |ui, t, n: SharedString| t.end(&ui, &n));
    tool!(on_ping_preset_picked, |ui, t, i: i32| t.ping_preset(i));
    tool!(on_ping_custom, |ui, t, s: SharedString| t.set_target(&s));
    tool!(on_ping_server, |ui, t, s: SharedString| {
        t.set_target(&s);
        ui.set_ping_preset(3)
    });
    tool!(on_overlay_server, |ui, t, s: SharedString| t.overlay_server(&ui, &s));
    tool!(on_maint_tab_picked, |ui, t, k: SharedString| t.pick_tab(&ui, &k));
    tool!(on_clean_scan, |ui, t| t.scan(&ui));
    tool!(on_clean_toggle, |ui, t, i: i32| t.toggle(&ui, i));
    tool!(on_clean_run, |ui, t| t.clean(&ui));
    tool!(on_repair_run, |ui, t, id: SharedString| t.repair(&ui, &id));
    tool!(on_dns_action, |ui, t, k: SharedString| t.dns_action(&ui, &k));
    tool!(on_maint_button, |ui, t, w: SharedString| t.maint_button(&ui, &w));
    tool!(on_maint_row, |ui, t, k: SharedString, w: i32| t.maint_row(&ui, &k, w));
    {
        let store = store.clone();
        ui.on_auto_ram_changed(move || store());
    }

    let groups_model = Rc::new(SensorGroups::default());
    ui.set_sensor_groups(ModelRc::from(groups_model.groups.clone()));
    // ---- Cooling
    ui.set_case_names(ModelRc::new(VecModel::from(cooling::model::CASES.iter().map(|(_, n)| SharedString::from(*n)).collect::<Vec<_>>())));
    ui.set_case_index(cooling::model::CASES.iter().position(|(id, _)| *id == cooling.borrow().case().id).unwrap_or(0) as i32);
    let case_px = Rc::new(std::cell::Cell::new((0.0f32, 0.0f32)));
    let redraw: Rc<dyn Fn()> = {
        let (weak, cooling, case_px, hw_snap, plan) = (ui.as_weak(), cooling.clone(), case_px.clone(), hw_snap.clone(), plan.clone());
        let spin = Rc::new(slint::Timer::default());
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_page() != "cooling" {
                spin.stop();
                return;
            }
            let snap = hw_snap.lock().unwrap().clone();
            let rpm: std::collections::HashMap<String, Option<f32>> = snap.fans.iter().cloned().collect();
            let (w, h) = case_px.get();
            let scale = ui.window().scale_factor();
            let theme = Theme::get(&ui);
            let a = theme.get_accent();
            let img = cooling.borrow_mut().render((w * scale) as u32, (h * scale) as u32, scale, theme.get_dark(), [a.red(), a.green(), a.blue()], &rpm);
            if let Some(img) = img {
                ui.set_case_image(img);
            }
            // Temperature balloons on the parts.
            {
                let c = cooling.borrow();
                let a = c.anchors;
                let level = |t: f32, warm: f32, hot: f32| if t >= hot { 2 } else if t >= warm { 1 } else { 0 };
                let mut list = Vec::new();
                let mut put = |at: Option<[f32; 2]>, name: &str, t: Option<f32>, warm: f32, hot: f32| {
                    if let (Some(p), Some(t)) = (at, t) {
                        list.push(Balloon { x: p[0] / scale, y: p[1] / scale, text: format!("{name} {t:.0}°").into(), level: level(t, warm, hot) });
                    }
                };
                put(a.cpu, "CPU", snap.cpu_c, 80.0, 90.0);
                put(a.gpu, "GPU", snap.gpu_c, 75.0, 85.0);
                put(a.board, "Board", snap.board_c, 55.0, 65.0);
                put(a.ram, "RAM", snap.ram_c, 55.0, 70.0);
                let model = ui.get_balloons();
                if model.row_count() != list.len() || list.iter().enumerate().any(|(i, b)| model.row_data(i).as_ref() != Some(b)) {
                    ui.set_balloons(ModelRc::new(VecModel::from(list)));
                }
                ui.set_has_cooler(c.has_cooler_choice());
            }
            // Fans turn: frames while the page is on screen.
            if cooling.borrow().moving() {
                if !spin.running() {
                    let (weak, cooling) = (weak.clone(), cooling.clone());
                    let last = std::cell::Cell::new(std::time::Instant::now());
                    spin.start(slint::TimerMode::Repeated, Duration::from_millis(40), move || {
                        let Some(ui) = weak.upgrade() else { return };
                        if ui.get_page() != "cooling" || !ui.window().is_visible() || ui.window().is_minimized() {
                            return;
                        }
                        let dt = last.get().elapsed().as_secs_f32().min(0.2);
                        last.set(std::time::Instant::now());
                        if let Some(img) = cooling.borrow_mut().frame(dt) {
                            ui.set_case_image(img);
                        }
                    });
                }
            } else {
                spin.stop();
            }
            show_cooling(&ui, &cooling.borrow(), &snap);
            show_plan(&ui, &plan.lock().unwrap(), Some(&snap));
        })
    };
    // After a change of place or fan: the side panel's choice follows, and the setup is saved.
    let chosen: Rc<dyn Fn()> = {
        let (weak, cooling, redraw, store) = (ui.as_weak(), cooling.clone(), redraw.clone(), store.clone());
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else { return };
            redraw();
            let c = cooling.borrow();
            let header = c.selected.as_deref().and_then(|s| c.fan(s)).and_then(|f| f.header.clone());
            if let Some(h) = &header {
                ui.set_sel_header(h.as_str().into());
            }
            let index = header.and_then(|h| ui.get_header_items().iter().position(|i| i == h.as_str())).unwrap_or(0);
            ui.set_header_index(index as i32);
            drop(c);
            store();
        })
    };
    {
        let (case_px, redraw) = (case_px.clone(), redraw.clone());
        ui.on_case_resized(move |w, h| {
            case_px.set((w, h));
            redraw();
        });
    }
    {
        let (cooling, redraw) = (cooling.clone(), redraw.clone());
        ui.on_case_drag(move |dx, dy| {
            cooling.borrow_mut().turn(dx, dy);
            redraw();
        });
    }
    {
        let (weak, cooling, chosen) = (ui.as_weak(), cooling.clone(), chosen.clone());
        ui.on_case_click(move |x, y| {
            let Some(ui) = weak.upgrade() else { return };
            let scale = ui.window().scale_factor();
            cooling.borrow_mut().click(x * scale, y * scale);
            chosen();
        });
    }
    {
        let (cooling, chosen) = (cooling.clone(), chosen.clone());
        ui.on_case_chosen(move |i| {
            let id = cooling::model::CASES.get(i as usize).map_or("mid", |(id, _)| *id);
            cooling.borrow_mut().set_case(id);
            chosen();
        });
    }
    {
        let c = cooling.borrow();
        ui.set_cooler_index(if c.cooler() == cooling::model::CoolerKind::Aio { 1 } else { 0 });
        ui.set_rad_place(c.setup.radiator as i32);
        ui.set_rad_size(cooling::model::RAD_SIZES.iter().position(|s| *s == c.setup.radiator_size).unwrap_or(4) as i32);
        ui.set_has_cooler(c.has_cooler_choice());
    }
    {
        let (cooling, chosen) = (cooling.clone(), chosen.clone());
        ui.on_cooler_chosen(move |i| {
            cooling.borrow_mut().set_cooler(if i == 1 { cooling::model::CoolerKind::Aio } else { cooling::model::CoolerKind::Air });
            chosen();
        });
    }
    {
        let (cooling, chosen) = (cooling.clone(), chosen.clone());
        ui.on_radiator_chosen(move |place, size| {
            let place = match place {
                1 => cooling::model::RadPlace::Front,
                2 => cooling::model::RadPlace::Rear,
                _ => cooling::model::RadPlace::Top,
            };
            let size = cooling::model::RAD_SIZES.get(size as usize).copied().unwrap_or(360);
            cooling.borrow_mut().set_radiator(place, size);
            chosen();
        });
    }
    {
        let (cooling, chosen) = (cooling.clone(), chosen.clone());
        ui.on_case_reset(move || {
            cooling.borrow_mut().reset_view();
            chosen();
        });
    }
    {
        let (cooling, chosen) = (cooling.clone(), chosen.clone());
        ui.on_case_fill(move || {
            cooling.borrow_mut().fill();
            chosen();
        });
    }
    {
        let (cooling, chosen) = (cooling.clone(), chosen.clone());
        ui.on_fan_add(move || {
            cooling.borrow_mut().add_fan();
            chosen();
        });
    }
    {
        let (cooling, chosen) = (cooling.clone(), chosen.clone());
        ui.on_fan_remove(move || {
            cooling.borrow_mut().remove_fan();
            chosen();
        });
    }
    {
        let (weak, cooling, chosen) = (ui.as_weak(), cooling.clone(), chosen.clone());
        ui.on_header_chosen(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let header = (i > 0).then(|| ui.get_header_items().row_data(i as usize)).flatten().map(|h| h.to_string());
            cooling.borrow_mut().set_header(header);
            chosen();
        });
    }

    let stop_flag = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("stop.flag")));
    let weak = ui.as_weak();
    let (store_tick, ov_conf_tick) = (store.clone(), ov_conf.clone());
    let tick = slint::Timer::default();
    let mut seconds = 0u32;
    let mut me = system::SelfUse::new();
    let mut windows_dark = system::dark_mode();
    let mut hidden_for = 0u32;
    let mut was_recording = false;
    // Development: overlayperf.flag next to the exe measures Revka's CPU with the overlay updating
    // twice a second, 20 times a second and Live (20 s each after 15 s to settle), into overlay.log (developer logs).
    // The rate is changed for this run only.
    let mut perf: Option<(usize, u32, Vec<f32>, u32)> = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("overlayperf.flag")))
        .filter(|f| f.exists())
        .map(|f| {
            let _ = std::fs::remove_file(f);
            (0, 0, Vec::new(), ov_conf.lock().unwrap().update_ms)
        });
    const PERF_RATES: [u32; 3] = [500, 50, 16];
    let mut show = move || {
        let Some(ui) = weak.upgrade() else { return };
        // The build script asks a running copy to close (it can't stop an admin app itself).
        if let Some(f) = stop_flag.as_ref().filter(|f| f.exists()) {
            let _ = std::fs::remove_file(f);
            // Straight away: a thread still busy (the recorder, the player) mustn't keep the exe
            // locked while the build waits to replace it.
            std::process::exit(0);
        }
        // Hidden in the tray: only the work that matters (fans, memory clean-up, warnings).
        let visible = ui.window().is_visible();
        READINGS_WANTED.store(visible || overlay::is_visible(), std::sync::atomic::Ordering::Relaxed);
        if visible {
            titlebar::attach(&ui);
        }
        // A few seconds after the window goes to the tray, hand the memory it was using back to Windows
        // (the window's picture and pages it no longer needs); it comes back when the window opens.
        hidden_for = if visible { 0 } else { hidden_for.saturating_add(1) };
        if hidden_for == 5 {
            tools::memory::trim(std::process::id());
        }
        // A recording just ended (the game closed) with the window in the tray: hand back what it used too.
        let recording = recorder::status().running;
        if was_recording && !recording && !visible {
            tools::memory::trim(std::process::id());
        }
        was_recording = recording;
        let s = latest.lock().unwrap().clone();
        if visible {
            show_stats(&ui, &s);
        }
        let snap = hw_snap.lock().unwrap().clone();
        // The reading thread got stuck while controlling fans: give them back to the board.
        if snap.duty.iter().any(|d| d.controlled) && snap.at.is_some_and(|t| t.elapsed() > Duration::from_secs(5)) {
            hw::superio::emergency_restore();
            ui.set_control_alert("Revka stopped getting readings, so every fan went back to the board's settings.".into());
        }
        if visible {
            show_sensors(&ui, &snap, &groups_model);
            redraw();
        }
        TOOLS.with(|t| t.tick(&ui));
        devices_page.alerts(&ui);
        // The hotkey can flip the overlay; keep the switch in step.
        if overlay::is_wanted() != ui.get_overlay_on() {
            ui.set_overlay_on(overlay::is_wanted());
            store_tick();
        }
        if visible && ui.get_page() == "overlay" {
            let c = ov_conf_tick.lock().unwrap().clone();
            overlay_page::show(&ui, &c);
        }
        if visible && ui.get_page() == "boost" {
            boost_page.show(&ui);
        }
        if visible && ui.get_page() == "devices" {
            devices_page.show(&ui);
        }
        // Revka's own use, for the status bar: only while it's on screen.
        let (own_mb, own_cpu) = if visible || perf.is_some() { me.read() } else { (0.0, 0.0) };
        if let Some((i, since, samples, original)) = perf.as_mut() {
            if *since == 0 {
                *since = seconds.max(1);
                ov_conf_tick.lock().unwrap().update_ms = PERF_RATES[*i];
            }
            let t = seconds - *since;
            if t >= 15 {
                samples.push(own_cpu);
            }
            if t >= 35 {
                let avg = samples.iter().sum::<f32>() / samples.len().max(1) as f32;
                overlay::frames::log(&format!(
                    "overlay perf: every {} ms: Revka CPU {avg:.2} % on average (of the whole CPU), each redraw {:.2} ms",
                    PERF_RATES[*i],
                    overlay::draw_ms().unwrap_or(0.0)
                ));
                samples.clear();
                *i += 1;
                *since = 0;
                if *i >= PERF_RATES.len() {
                    ov_conf_tick.lock().unwrap().update_ms = *original;
                    perf = None;
                }
            }
        }
        if seconds % 5 == 0 {
            // Windows switched between light and dark: follow it when "Use system setting" is chosen.
            let now = system::dark_mode();
            if now != windows_dark && ui.get_theme_choice() == 0 {
                apply_theme(&ui, 0);
                apply_accent(&ui, ui.get_accent_choice(), None);
            }
            windows_dark = now;
        }
        if visible {
            ui.set_status_text(
                format!(
                    "{}Drawn on the {} · Revka {own_mb:.0} MB · Revka CPU {own_cpu:.1} %{}",
                    devices_page.low_note(&ui).map(|n| format!("{n} · ")).unwrap_or_default(),
                    if RENDER.get().is_some_and(|r| r.gpu) { "GPU" } else { "CPU" },
                    if overlay::is_visible() { " · overlay on" } else { "" }
                )
                .into(),
            );
        }
        if ui.get_page() == "overlay" {
            overlay_page::refresh_costs(&ui);
        }
        seconds += 1;
    };
    show();
    tick.start(slint::TimerMode::Repeated, Duration::from_millis(1000), show);

    // Development helper: a screenshots.flag next to the exe saves a picture of each main page into
    // a "shots" folder next to it (for the GitHub page), then removes the flag.
    let shots = Rc::new(slint::Timer::default());
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        let flag = dir.join("screenshots.flag");
        if flag.exists() {
            let out = dir.join("shots");
            let _ = std::fs::create_dir_all(&out);
            // The Replay library shows the test clips there.
            replay_page::show_folder(out.clone());
            recorder::log_to(out.join("replay.log"));
            // (file, page, Game Boost tab, settings section, light theme)
            // Every page, every tab and every Settings section; then the player and a light Home.
            let mut plan: Vec<(String, &str, &str, i32, bool)> = Vec::new();
            let mut add = |file: String, page: &'static str, tab: &'static str, section: i32, light: bool| plan.push((file, page, tab, section, light));
            add("home".into(), "home", "", 0, false);
            for t in ["readings", "settings"] {
                add(format!("monitor-{t}"), "monitor", t, 0, false);
            }
            add("cooling".into(), "cooling", "", 0, false);
            for t in ["now", "games", "settings"] {
                add(format!("boost-{t}"), "boost", t, 0, false);
            }
            for t in ["show", "look", "cross", "settings"] {
                add(format!("overlay-{t}"), "overlay", t, 0, false);
            }
            for t in ["library", "quality", "audio", "settings"] {
                add(format!("replay-{t}"), "replay", t, 0, false);
            }
            add("player".into(), "replay", "player", 0, false);
            for t in ["batteries", "settings"] {
                add(format!("devices-{t}"), "devices", t, 0, false);
            }
            for d in tweaks::ui::PAGES.iter() {
                for (t, _) in d.tabs {
                    add(format!("{}-{t}", d.nav), d.nav, t, 0, false);
                }
            }
            add("history".into(), "history", "", 0, false);
            for t in ["overview", "settings"] {
                add(format!("memory-{t}"), "memory", t, 0, false);
            }
            add("network".into(), "network", "", 0, false);
            for t in ["clean", "space", "repair", "drivers", "backup"] {
                add(format!("maintenance-{t}"), "maintenance", t, 0, false);
            }
            for (n, sec) in [("appearance", 0), ("notifications", 1), ("start-up", 5), ("updates", 6), ("performance", 2), ("about", 3)] {
                add(format!("settings-{n}"), "settings", "", sec, false);
            }
            add("home-light".into(), "home", "", 0, true);
            // Words in the flag keep only the pictures named with them ("replay-quality replay-settings");
            // "tall" makes the window taller, for long tabs; "slow" gives each page 4 s to fill in.
            let words = std::fs::read_to_string(&flag).unwrap_or_default();
            let tall = words.split_whitespace().any(|w| w == "tall");
            let slow = words.split_whitespace().any(|w| w == "slow");
            let only: Vec<&str> = words.split_whitespace().filter(|w| *w != "tall" && *w != "slow").collect();
            plan.retain(|p| only.is_empty() || only.iter().any(|w| p.0 == *w));
            let (weak, step) = (ui.as_weak(), Rc::new(RefCell::new(0usize)));
            let player_wait = std::cell::Cell::new(0u32);
            recorder::log("screenshots: started");
            let dark = Theme::get(&ui).get_dark();
            ui.window().set_size(slint::LogicalSize::new(1240.0, if tall { 1900.0 } else { 800.0 }));
            // Even when started into the tray.
            let _ = ui.show();
            shots.start(slint::TimerMode::Repeated, Duration::from_millis(if slow { 4000 } else { 1500 }), move || {
                let Some(ui) = weak.upgrade() else { return };
                let mut s = step.borrow_mut();
                let (i, phase) = (*s / 3, *s % 3);
                *s += 1;
                let Some((file, page, tab, section, light)) = plan.get(i).cloned() else {
                    if i == plan.len() && phase == 0 {
                        Theme::get(&ui).set_dark(dark);
                        ui.invoke_nav_clicked("home".into());
                        let _ = std::fs::remove_file(&flag);
                    }
                    return;
                };
                match phase {
                    0 => {
                        Theme::get(&ui).set_dark(!light);
                        ui.invoke_nav_clicked(page.into());
                        match (page, tab) {
                            (_, "") | (_, "player") => {}
                            ("boost", t) => {
                                ui.set_bo_tab(t.into());
                                ui.invoke_bo_changed();
                            }
                            ("overlay", t) => ui.invoke_ov_tab_picked(t.into()),
                            ("replay", t) => {
                                ui.set_rp_tab(t.into());
                                ui.invoke_rp_tab_picked(t.into());
                            }
                            ("maintenance", t) => ui.invoke_maint_tab_picked(t.into()),
                            ("monitor", t) => ui.set_mon_tab(t.into()),
                            ("devices", t) => ui.set_dev_tab(t.into()),
                            ("memory", t) => ui.set_mem_tab(t.into()),
                            (_, t) => ui.invoke_tweak_tab_picked(t.into()),
                        }
                        ui.set_query("".into());
                        ui.set_settings_section(section);
                    }
                    // The Library's player: the newest clip.
                    1 if tab == "player" => {
                        ui.set_rp_tab("library".into());
                        ui.invoke_rp_clip(0, "play".into());
                    }
                    // The player gets 6 s more: the clip and the timeline's pictures load first.
                    2 if tab == "player" && player_wait.get() < 4 => {
                        player_wait.set(player_wait.get() + 1);
                        *s -= 1;
                    }
                    2 => save_snapshot(&ui, &out.join(format!("{file}.png"))),
                    _ => {}
                }
            });
        }
    }

    // Development helper: a memtest.flag next to the exe logs Revka's memory to
    // shots/replay.log: in the tray, on the Replay library, with a clip open and after closing it.
    let memtest = Rc::new(slint::Timer::default());
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        let flag = dir.join("memtest.flag");
        if flag.exists() {
            let _ = std::fs::remove_file(&flag);
            let out = dir.join("shots");
            let _ = std::fs::create_dir_all(&out);
            replay_page::show_folder(out.clone());
            recorder::log_to(out.join("replay.log"));
            recorder::log(&format!("memory test: instant replay is {}", if saved.borrow().replay.enabled { "on" } else { "off" }));
            let (weak, t) = (ui.as_weak(), Rc::new(std::cell::Cell::new(0u32)));
            memtest.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                let Some(ui) = weak.upgrade() else { return };
                let n = t.get() + 1;
                t.set(n);
                let mb = || system::private_mb(std::process::id());
                match n {
                    1 => {
                        let _ = ui.show();
                        ui.invoke_nav_clicked("home".into());
                    }
                    25 => recorder::log(&format!("memory: window open on Home: {:.0} MB", mb())),
                    26 => {
                        ui.invoke_nav_clicked("replay".into());
                        ui.set_rp_tab("library".into());
                    }
                    35 => recorder::log(&format!("memory: Library open: {:.0} MB", mb())),
                    36 => ui.invoke_rp_clip(0, "play".into()),
                    50 => recorder::log(&format!("memory: clip playing: {:.0} MB", mb())),
                    51 => ui.invoke_rp_player("close".into(), 0.0),
                    60 => recorder::log(&format!("memory: clip closed: {:.0} MB", mb())),
                    61 => {
                        ui.invoke_nav_clicked("home".into());
                        let _ = ui.hide();
                    }
                    90 => recorder::log(&format!("memory: in the tray: {:.0} MB", mb())),
                    91 => {
                        let _ = ui.show();
                    }
                    _ => {}
                }
            });
        }
    }

    if saved.borrow().maximized {
        ui.window().set_maximized(true);
    }
    // ---- The tray icon, and closing the window to it.
    ui.set_close_to_tray(saved.borrow().close_to_tray);
    ui.set_start_hidden(saved.borrow().start_hidden);
    {
        let store = store.clone();
        ui.on_start_hidden_toggled(move || store());
    }
    {
        let (saved, store) = (saved.clone(), store.clone());
        ui.on_close_to_tray_toggled(move || {
            store();
            let _ = &saved;
        });
    }
    {
        let weak = ui.as_weak();
        tray::start(
            Box::new(move |e| match e {
                tray::Event::Open => {
                    let _ = weak.upgrade_in_event_loop(|ui| bring_back(&ui));
                }
                tray::Event::NoteClicked => {
                    let _ = weak.upgrade_in_event_loop(|ui| {
                        bring_back(&ui);
                        // "N new clips": straight to them in the Library.
                        if recorder::REVIEW_NOTE.swap(false, std::sync::atomic::Ordering::Relaxed) {
                            ui.invoke_nav_clicked("replay".into());
                            ui.set_rp_tab("library".into());
                            ui.set_rp_new_only(true);
                            ui.invoke_rp_lib_refresh();
                        }
                    });
                }
                tray::Event::Overlay => overlay::set_visible(!overlay::is_wanted()),
                tray::Event::Quit => {
                    let _ = slint::invoke_from_event_loop(|| {
                        let _ = slint::quit_event_loop();
                    });
                }
            }),
            Box::new(overlay::is_wanted),
        );
    }
    {
        let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
        ui.window().on_close_requested(move || {
            let Some(ui) = weak.upgrade() else { return slint::CloseRequestResponse::HideWindow };
            store();
            if ui.get_close_to_tray() {
                let first = !saved.borrow().tray_hint_shown;
                if first {
                    saved.borrow_mut().tray_hint_shown = true;
                    store();
                    tray::notify("Revka is still running", "It's in the notification area by the clock. Click its icon to open it; right-click to quit.");
                }
            } else {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    // Started by Windows at sign-in: stay in the notification area (the window opens from the tray icon).
    let at_startup = std::env::args().any(|a| a == "--startup");
    let hidden = cfg!(windows) && ((at_startup && saved.borrow().start_hidden && saved.borrow().close_to_tray) || std::env::args().any(|a| a == "--hidden"));
    update_page::after_update_note();
    if !hidden {
        ui.show()?;
    }
    // The title bar is taken over as soon as the window exists (it's made once the event loop runs).
    let caption = slint::Timer::default();
    {
        let weak = ui.as_weak();
        caption.start(slint::TimerMode::SingleShot, Duration::from_millis(1), move || {
            if let Some(ui) = weak.upgrade() {
                if ui.window().is_visible() {
                    titlebar::attach(&ui);
                }
            }
        });
    }
    let result = slint::run_event_loop_until_quit();
    tray::remove();
    taskbar::remove();
    if let Some(f) = overlay::frames() {
        f.stop();
    }
    hw::shutdown();
    result
}

fn save_snapshot(ui: &AppWindow, path: &std::path::Path) {
    let Ok(shot) = ui.window().take_snapshot() else { return };
    let Ok(file) = std::fs::File::create(path) else { return };
    let mut png = png::Encoder::new(std::io::BufWriter::new(file), shot.width(), shot.height());
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    if let Ok(mut w) = png.write_header() {
        let _ = w.write_image_data(shot.as_bytes());
    }
}

/// The Sensors list: one card per group. Kept between updates so only changed values are redrawn.
#[derive(Default)]
struct SensorGroups {
    groups: Rc<VecModel<SensorGroup>>,
    rows: RefCell<Vec<(String, Rc<VecModel<SensorRow>>)>>,
}

fn show_sensors(ui: &AppWindow, snap: &hw::Snapshot, model: &SensorGroups) {
    use hw::Driver;
    // Every reading is read only while the Sensors list is on screen.
    let listed = ui.get_page() == "monitor";
    hw::WANT_ALL.store(listed || ui.get_page() == "cooling", std::sync::atomic::Ordering::Relaxed);
    // Fan control is possible with a fan chip Revka can read.
    ui.set_fan_control_possible(snap.board_chip.is_some());
    ui.set_fan_control_text(
        if snap.board_chip.is_none() {
            match snap.driver {
                Driver::Ready => "Revka can't read this board's fan chip, so it can't control its fans.",
                _ => "Needs the sensor driver (Settings, Hardware) and a fan chip Revka can read.",
            }
        } else if ui.get_fan_control_on() {
            "On. Revka sets the headers you put on Fixed or Curve; the others stay with the board."
        } else {
            "Off. Your board's settings run every fan; Revka only reads them."
        }
        .into(),
    );
    ui.set_control_alert(snap.alert.clone().unwrap_or_default().into());

    let dash = || SharedString::from("—");
    ui.set_ctemp_text(snap.cpu_c.map_or_else(dash, |v| format!("{v:.0} °C").into()));
    ui.set_ctemp_fraction(snap.cpu_c.unwrap_or(0.0) / 100.0);
    ui.set_ctemp_warn(snap.cpu_c.unwrap_or(0.0) > 90.0);
    ui.set_ctemp_note(
        match snap.driver {
            Driver::Missing => "Needs the sensor driver: Settings, Sensors.",
            Driver::NeedsAdmin => "Needs administrator rights.",
            Driver::Failed => "The sensor driver didn't answer.",
            Driver::Ready if snap.cpu_c.is_none() => "Not read for this CPU yet.",
            _ => "",
        }
        .into(),
    );
    // The "installer is open" note goes once the driver works.
    if snap.driver == Driver::Ready && ui.get_sensors_message().starts_with("The driver installer") {
        ui.set_sensors_message(SharedString::new());
    }
    let version = snap.driver_version.clone().unwrap_or_default();
    ui.set_driver_state(match snap.driver {
        Driver::Checking => 0,
        Driver::Missing => 1,
        Driver::NeedsAdmin => 2,
        Driver::Ready => 3,
        Driver::Failed => 4,
    });
    ui.set_driver_line(
        match snap.driver {
            Driver::Checking => "Checking…".to_string(),
            Driver::Missing => "CPU temperatures and the board's fans are read through PawnIO, a small signed driver that other monitoring and fan apps use too. It isn't installed.".to_string(),
            Driver::NeedsAdmin => format!("PawnIO {version} is installed, but Revka isn't running as administrator, so it can't use it."),
            Driver::Ready => format!(
                "PawnIO {version}. Reading the CPU{}.",
                snap.board_chip.as_ref().map_or(String::new(), |c| format!(" and the board's {c} fan chip"))
            ),
            Driver::Failed => format!("PawnIO {version} is installed but didn't answer. Updating it with winget (namazso.PawnIO) usually fixes this."),
        }
        .into(),
    );
    if !listed {
        return;
    }
    let mut wanted: Vec<(String, Vec<SensorRow>)> = Vec::new();
    for r in &snap.rows {
        if wanted.last().map_or(true, |(g, _)| *g != r.group) {
            wanted.push((r.group.clone(), Vec::new()));
        }
        wanted.last_mut().unwrap().1.push(SensorRow { name: r.name.clone().into(), value: r.value.clone().into(), source: r.source.clone().into() });
    }
    let mut kept = model.rows.borrow_mut();
    let same = kept.len() == wanted.len() && kept.iter().zip(&wanted).all(|((g, m), (w, rows))| g == w && m.row_count() == rows.len());
    if same {
        for ((_, m), (_, rows)) in kept.iter().zip(wanted) {
            for (i, r) in rows.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&r) {
                    m.set_row_data(i, r);
                }
            }
        }
    } else {
        *kept = wanted.into_iter().map(|(g, rows)| (g, Rc::new(VecModel::from(rows)))).collect();
        model.groups.set_vec(kept.iter().map(|(g, m)| SensorGroup { title: g.into(), rows: ModelRc::from(m.clone()) }).collect::<Vec<_>>());
    }
}

/// The Cooling page's side panel and header list.
fn show_cooling(ui: &AppWindow, c: &cooling::Cooling, snap: &hw::Snapshot) {
    let rpm_text = |v: Option<f32>| match v {
        Some(v) if v > 0.0 => format!("{} RPM", thousands(v.round() as u64)),
        Some(_) => "Stopped".to_string(),
        None => "—".to_string(),
    };
    let fans = &c.setup.fans;
    ui.set_fan_count(fans.len() as i32);

    // The headers on offer: the board's, plus one a fan was linked to before (another board).
    let mut items: Vec<SharedString> = vec!["Not linked".into()];
    items.extend(snap.fans.iter().map(|(n, _)| SharedString::from(n.as_str())));
    for f in fans {
        if let Some(h) = &f.header {
            if !items.iter().any(|i| i == h.as_str()) {
                items.push(h.as_str().into());
            }
        }
    }
    if ui.get_header_items().iter().collect::<Vec<_>>() != items {
        ui.set_header_items(ModelRc::new(VecModel::from(items)));
    }

    match c.selected.as_deref() {
        None => ui.set_slot_kind(0),
        Some(slot) => {
            ui.set_slot_name(c.slot_name(slot).into());
            match c.fan(slot) {
                None => ui.set_slot_kind(1),
                Some(f) => {
                    ui.set_slot_kind(2);
                    let rpm = f.header.as_ref().and_then(|h| snap.fans.iter().find(|(n, _)| n == h)).map(|(_, r)| *r);
                    ui.set_slot_rpm(match (&f.header, rpm) {
                        (None, _) => "Not linked".into(),
                        (Some(_), Some(r)) => rpm_text(r).into(),
                        (Some(_), None) => "Not read".into(),
                    });
                }
            }
        }
    }

    let on_header = |name: &str| -> String {
        let on: Vec<String> = fans.iter().filter(|f| f.header.as_deref() == Some(name)).map(|f| c.slot_name(&f.slot)).collect();
        if on.is_empty() {
            "No fan linked".into()
        } else {
            on.join(", ")
        }
    };
    let rows: Vec<DutyRow> = snap
        .fans
        .iter()
        .map(|(name, rpm)| {
            let duty = snap.duty.iter().find(|d| &d.header == name);
            let speed = match (duty.and_then(|d| d.percent), rpm) {
                (Some(p), Some(r)) if *r > 0.0 => format!("{p:.0} % · {}", rpm_text(Some(*r))),
                (Some(p), _) => format!("{p:.0} % · {}", rpm_text(*rpm)),
                (None, _) => rpm_text(*rpm),
            };
            DutyRow {
                name: name.as_str().into(),
                fans: on_header(name).into(),
                speed: speed.into(),
                controlled: duty.is_some_and(|d| d.controlled),
                note: duty.and_then(|d| d.note.clone()).unwrap_or_default().into(),
            }
        })
        .collect();
    let sel = ui.get_sel_header();
    if !sel.is_empty() {
        ui.set_sel_fans(on_header(&sel).into());
    }
    let model = ui.get_headers();
    if model.row_count() == rows.len() && rows.iter().enumerate().all(|(i, r)| model.row_data(i).as_ref() == Some(r)) {
        // Unchanged.
    } else {
        ui.set_headers(ModelRc::new(VecModel::from(rows)));
    }
    ui.set_cooling_note(
        match snap.driver {
            hw::Driver::Missing => "Install the sensor driver (Settings, Sensors) to read the board's fan headers. You can place your fans now.",
            hw::Driver::Checking => "Reading…",
            hw::Driver::Ready if snap.board_chip.is_some() => "Reading…",
            hw::Driver::Ready => "Revka can't read this board's fan chip yet. You can still place your fans.",
            _ => "The sensor driver isn't working, so the board's fan headers can't be read. See Settings, Sensors.",
        }
        .into(),
    );
}

/// The chosen header's plan in the speed card; with a reading, also its speed now.
fn show_plan(ui: &AppWindow, plan: &hw::control::FanControl, snap: Option<&hw::Snapshot>) {
    use hw::control::{Mode, CURVE_TEMPS, SOURCES};
    let header = ui.get_sel_header().to_string();
    if header.is_empty() {
        return;
    }
    let p = plan.plan(&header);
    ui.set_sel_mode(match p.mode {
        Mode::Board => 0,
        Mode::Fixed => 1,
        Mode::Curve => 2,
    });
    ui.set_sel_fixed(p.fixed as i32);
    ui.set_sel_floor(hw::control::floor(&header) as i32);
    ui.set_sel_source(SOURCES.iter().position(|(s, _)| *s == p.source).unwrap_or(0) as i32);
    let points: Vec<i32> = p.points.iter().map(|v| *v as i32).collect();
    // Changed in place: a new list would end a drag of a point.
    let model = ui.get_sel_points();
    if model.row_count() == points.len() {
        for (i, v) in points.into_iter().enumerate() {
            if model.row_data(i) != Some(v) {
                model.set_row_data(i, v);
            }
        }
    } else {
        ui.set_sel_points(ModelRc::new(VecModel::from(points)));
    }
    let floor_note = if hw::control::is_pump(&header) { "Pumps never go below 60 %." } else { "Fans never go below 20 %." };
    let Some(snap) = snap else {
        ui.set_sel_note(floor_note.into());
        return;
    };
    let duty = snap.duty.iter().find(|d| d.header == header);
    let rpm = snap.fans.iter().find(|(n, _)| *n == header).and_then(|(_, r)| *r);
    ui.set_sel_now(
        match (duty.and_then(|d| d.percent), rpm) {
            (Some(d), Some(r)) => format!("{d:.0} % · {} RPM", thousands(r.round() as u64)),
            (None, Some(r)) => format!("{} RPM", thousands(r.round() as u64)),
            (Some(d), None) => format!("{d:.0} %"),
            _ => String::new(),
        }
        .into(),
    );
    let temps = hw::control::Temps { cpu: snap.cpu_c, gpu: snap.gpu_c, board: snap.board_c };
    let source_name = SOURCES.iter().find(|(s, _)| *s == p.source).map_or("", |(_, n)| *n);
    match temps.of(p.source) {
        Some(t) => {
            ui.set_sel_temp_at(((t - CURVE_TEMPS[0]) / (CURVE_TEMPS[4] - CURVE_TEMPS[0])).clamp(0.0, 1.0));
            ui.set_sel_temp_text(format!("{source_name}: {t:.0} °C, so the curve asks for {} %.", hw::control::curve(&p.points, t).max(hw::control::floor(&header))).into());
        }
        None => {
            ui.set_sel_temp_at(-1.0);
            ui.set_sel_temp_text(format!("{source_name} can't be read right now, so this header runs at full speed.").into());
        }
    }
    ui.set_sel_note(duty.and_then(|d| d.note.clone()).map_or_else(|| floor_note.to_string(), |n| format!("{n}. {floor_note}")).into());
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub static LAST_FRAME_US: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn show_stats(ui: &AppWindow, s: &Stats) {
    let dash = || SharedString::from("—");
    if let Some(r) = RENDER.get() {
        let frame = LAST_FRAME_US.load(std::sync::atomic::Ordering::Relaxed);
        ui.set_render_now(
            format!(
                "Now: {} ({}) · graphics card {} · CPU {:.0} %{}",
                if r.gpu { "graphics card (OpenGL)" } else { "CPU" },
                r.why,
                s.gpu_load.map_or_else(|| "—".to_string(), |v| format!("{v:.0} %")),
                s.cpu_load,
                if r.gpu && frame > 0 { format!(" · last frame {:.1} ms", frame as f32 / 1000.0) } else { String::new() }
            )
            .into(),
        );
    }
    ui.set_cpu_text(format!("{:.0} %", s.cpu_load).into());
    ui.set_cpu_fraction(s.cpu_load / 100.0);
    ui.set_cpu_warn(s.cpu_load > 90.0);
    ui.set_gpu_text(s.gpu_load.map_or_else(dash, |v| format!("{v:.0} %").into()));
    ui.set_gpu_fraction(s.gpu_load.unwrap_or(0.0) / 100.0);
    ui.set_gtemp_text(s.gpu_temp.map_or_else(dash, |v| format!("{v} °C").into()));
    ui.set_gtemp_note(match (s.gpu_temp, s.gpu_temp_src) {
        (None, _) => "Not read for this graphics card yet.".into(),
        (Some(_), "Same chip as the CPU") => "Built into the processor: same as the CPU.".into(),
        _ => SharedString::new(),
    });
    ui.set_gtemp_fraction(s.gpu_temp.unwrap_or(0) as f32 / 100.0);
    ui.set_gtemp_warn(s.gpu_temp.unwrap_or(0) > 83);
    match (s.vram_used_gb, s.vram_total_gb) {
        (Some(u), Some(t)) if t > 0.0 => {
            ui.set_vram_text(format!("{u:.1} / {t:.1} GB").into());
            ui.set_vram_fraction((u / t) as f32);
        }
        _ => ui.set_vram_text(dash()),
    }
    let ram = s.ram_used_gb / s.ram_total_gb.max(0.001);
    ui.set_ram_text(format!("{:.1} / {:.1} GB", s.ram_used_gb, s.ram_total_gb).into());
    ui.set_ram_fraction(ram as f32);
    ui.set_ram_warn(ram > 0.9);
}

/// Shows the window again from the tray, in front.
fn bring_back(ui: &AppWindow) {
    let _ = ui.show();
    ui.window().set_minimized(false);
    titlebar::attach(ui);
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = ui.window().window_handle().window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                unsafe {
                    let hwnd = windows::Win32::Foundation::HWND(w.hwnd.get() as *mut _);
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_RESTORE);
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
                }
            }
        }
    }
}

/// A crash inside Windows or a driver (not a Rust panic) also goes to crash.log: what failed, where
/// (module and offset) and on which of Revka's threads, so it can be found.
#[cfg(windows)]
fn native_crash_log() {
    use windows::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, HMODULE};
    use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
    use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT};
    unsafe extern "system" fn filter(p: *const EXCEPTION_POINTERS) -> i32 {
        unsafe {
            hw::superio::emergency_restore();
            let Some(rec) = p.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) else { return 0 };
            let addr = rec.ExceptionAddress as usize;
            let mut module = HMODULE::default();
            let (mut name, mut offset) = (String::from("?"), addr);
            if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, windows::core::PCWSTR(addr as *const u16), &mut module).is_ok() {
                let mut buf = [0u16; 260];
                let n = GetModuleFileNameW(Some(module), &mut buf) as usize;
                let path = String::from_utf16_lossy(&buf[..n]);
                name = path.rsplit('\\').next().unwrap_or(&path).to_string();
                offset = addr - module.0 as usize;
            }
            let what = if rec.ExceptionCode == EXCEPTION_ACCESS_VIOLATION { "access violation".to_string() } else { format!("exception {:#x}", rec.ExceptionCode.0 as u32) };
            let thread = std::thread::current().name().unwrap_or("?").to_string();
            let line = format!("{} thread '{thread}': {what} in {name}+{offset:#x}\n", recorder::today());
            for d in [settings::folder(), devlog::dir()].into_iter().flatten() {
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(d.join("crash.log")) {
                    use std::io::Write;
                    let _ = f.write_all(line.as_bytes());
                }
            }
            0 // EXCEPTION_CONTINUE_SEARCH: Windows ends the program as before.
        }
    }
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
}

/// How the window is drawn this run, and why.
pub struct Render {
    pub gpu: bool,
    pub why: String,
}

pub static RENDER: std::sync::OnceLock<Render> = std::sync::OnceLock::new();

/// Settings › Rendering, applied before the window is made: Automatic uses the graphics card if
/// it's free now (under half busy), GPU always tries it, CPU never does. If the graphics card
/// can't be used, the CPU draws as before.
fn choose_renderer() -> &'static Render {
    let forced_cpu = std::env::args().any(|a| a == "--render=cpu");
    let early = settings::Settings::load();
    devlog::set(early.dev_logs);
    let mode = early.render_mode;
    let (want, why) = match mode {
        _ if forced_cpu => (false, "the graphics card couldn't open the window".to_string()),
        1 => (true, "chosen in Settings".to_string()),
        2 => (false, "chosen in Settings".to_string()),
        _ => match sensors::gpu_load_now() {
            Some(l) if l >= 50.0 => (false, format!("the graphics card was {l:.0} % busy when Revka started")),
            Some(l) => (true, format!("the graphics card was {l:.0} % busy when Revka started")),
            None => (true, "the graphics card's load couldn't be read".to_string()),
        },
    };
    #[cfg(windows)]
    let gpu = want && match slint::BackendSelector::new().renderer_name("femtovg".into()).select() {
        Ok(()) => true,
        Err(e) => {
            devlog::log("render", &format!("the graphics card can't draw the window: {e}"));
            false
        }
    };
    #[cfg(not(windows))]
    let gpu = {
        let _ = want;
        false
    };
    devlog::log("render", &format!("drawing on the {} ({why})", if gpu { "graphics card" } else { "CPU" }));
    RENDER.get_or_init(|| Render { gpu, why })
}
