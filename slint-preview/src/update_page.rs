//! Updates in the window: the pop-up when a new version is out, the note under "Revka" in the
//! sidebar, and Settings › About. The checking and installing run on their own thread.

use crate::settings::Settings;
use crate::update::{self, Release, Shared};
use crate::AppWindow;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Shared with the checking thread.
struct Flags {
    check: AtomicBool,
    auto: AtomicBool,
    /// "Check for updates" was pressed.
    now: AtomicBool,
    /// The window is showing (an update installed by itself restarts Revka hidden if it isn't).
    visible: AtomicBool,
}

pub fn wire(ui: &AppWindow, saved: Rc<RefCell<Settings>>, store: Rc<dyn Fn()>) -> slint::Timer {
    let state: Shared = Default::default();
    let flags = Arc::new(Flags {
        check: AtomicBool::new(saved.borrow().update_check),
        auto: AtomicBool::new(saved.borrow().update_auto),
        now: AtomicBool::new(false),
        visible: AtomicBool::new(true),
    });
    ui.set_version(update::CURRENT.into());
    ui.set_update_check(saved.borrow().update_check);
    ui.set_update_auto(saved.borrow().update_auto);
    ui.set_update_status("Revka looks for a new version shortly after it starts.".into());

    // ---- The checking thread
    {
        let (state, flags, weak) = (state.clone(), flags.clone(), ui.as_weak());
        std::thread::spawn(move || {
            let mut next = Instant::now() + Duration::from_secs(20);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let asked = flags.now.swap(false, Ordering::Relaxed);
                if !asked && (!flags.check.load(Ordering::Relaxed) || Instant::now() < next) {
                    continue;
                }
                next = Instant::now() + Duration::from_secs(6 * 3600);
                {
                    let mut s = state.lock().unwrap();
                    s.busy = true;
                    s.status = "Looking for a new version…".into();
                }
                let result = update::check();
                let found = {
                    let mut s = state.lock().unwrap();
                    s.busy = false;
                    match result {
                        Ok(r) if update::is_newer(&r.version, update::CURRENT) => {
                            s.status = format!("Revka {} is available.", r.version);
                            s.checked = true;
                            s.newer = Some(r.clone());
                            Some(r)
                        }
                        Ok(_) => {
                            s.status = "You have the newest version.".into();
                            s.checked = true;
                            s.newer = None;
                            None
                        }
                        Err(e) => {
                            s.status = format!("Couldn't check for updates. {e}");
                            None
                        }
                    }
                };
                // Installing by itself: never while a game is being played.
                if let Some(r) = found {
                    if flags.auto.load(Ordering::Relaxed) {
                        while crate::boost::GAME_PID.load(Ordering::Relaxed) != 0 {
                            std::thread::sleep(Duration::from_secs(30));
                        }
                        run_install(&state, &r, !flags.visible.load(Ordering::Relaxed), weak.clone());
                    }
                }
            }
        });
    }

    // ---- Buttons
    {
        let flags = flags.clone();
        ui.on_update_check_now(move || flags.now.store(true, Ordering::Relaxed));
    }
    {
        let (state, weak) = (state.clone(), ui.as_weak());
        ui.on_update_now(move || {
            let Some(r) = state.lock().unwrap().newer.clone() else { return };
            if r.exe_url.is_none() || r.digest.is_none() {
                // Nothing to install in place (or no checksum): the release page has the download.
                crate::tools::extra::open(&r.page);
                return;
            }
            let (state, weak) = (state.clone(), weak.clone());
            std::thread::spawn(move || run_install(&state, &r, false, weak));
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_update_later(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_update_popup(false);
            }
        });
    }
    {
        let (weak, saved, store, state) = (ui.as_weak(), saved.clone(), store.clone(), state.clone());
        ui.on_update_skip(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(r) = state.lock().unwrap().newer.as_ref() {
                saved.borrow_mut().update_skip = r.version.clone();
            }
            ui.set_update_popup(false);
            store();
        });
    }
    {
        let state = state.clone();
        ui.on_update_page(move || {
            let page = state.lock().unwrap().newer.as_ref().map(|r| r.page.clone()).unwrap_or_else(|| format!("{}/releases", update::PAGE));
            crate::tools::extra::open(&page);
        });
    }
    {
        let (weak, flags, saved, store) = (ui.as_weak(), flags.clone(), saved.clone(), store.clone());
        ui.on_update_options(move || {
            let Some(ui) = weak.upgrade() else { return };
            let (check, auto) = (ui.get_update_check(), ui.get_update_auto());
            flags.check.store(check, Ordering::Relaxed);
            flags.auto.store(auto, Ordering::Relaxed);
            {
                let mut s = saved.borrow_mut();
                s.update_check = check;
                s.update_auto = auto;
            }
            store();
        });
    }
    ui.on_open_link(|which| {
        let url = match which.as_str() {
            "page" => update::PAGE.to_string(),
            "issues" => format!("{}/issues", update::PAGE),
            "releases" => format!("{}/releases", update::PAGE),
            _ => return,
        };
        crate::tools::extra::open(&url);
    });
    ui.on_open_data_folder(|| {
        if let Some(f) = crate::settings::folder() {
            let _ = std::fs::create_dir_all(&f);
            crate::tools::extra::open(&f.display().to_string());
        }
    });

    // ---- Into the window, once a second
    let shown_for = RefCell::new(String::new());
    let told_for = RefCell::new(String::new());
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(ui) = weak.upgrade() else { return };
        let visible = ui.window().is_visible();
        flags.visible.store(visible, Ordering::Relaxed);
        let s = state.lock().unwrap().clone();
        let newer = s.newer.clone().filter(|r| r.version != saved.borrow().update_skip);
        ui.set_update_busy(s.busy);
        if !s.status.is_empty() {
            ui.set_update_status(s.status.as_str().into());
        }
        ui.set_update_available(s.newer.is_some());
        if let Some(r) = &s.newer {
            ui.set_update_version(r.version.as_str().into());
            ui.set_update_notes(update::short_notes(&r.notes).into());
            ui.set_update_installable(r.exe_url.is_some() && r.digest.is_some());
        }
        // The pop-up once per version and run; a Windows note instead while Revka is in the tray.
        if let Some(r) = newer {
            if visible && *shown_for.borrow() != r.version {
                *shown_for.borrow_mut() = r.version.clone();
                ui.set_update_popup(true);
            } else if !visible && *told_for.borrow() != r.version && *shown_for.borrow() != r.version {
                *told_for.borrow_mut() = r.version.clone();
                crate::tray::inform(&format!("Revka {} is available", r.version), "Open Revka to update.");
            }
        }
    });
    timer
}

/// Downloads and installs; on success Revka quits so the new copy takes over.
fn run_install(state: &Shared, r: &Release, hidden: bool, weak: slint::Weak<AppWindow>) {
    {
        let mut s = state.lock().unwrap();
        s.busy = true;
        s.status = format!("Downloading Revka {}…", r.version);
    }
    match update::install(r, hidden) {
        Ok(()) => {
            state.lock().unwrap().status = "Restarting with the new version…".into();
            let _ = weak.upgrade_in_event_loop(|_| {
                let _ = slint::quit_event_loop();
            });
        }
        Err(e) => {
            let mut s = state.lock().unwrap();
            s.busy = false;
            s.status = e;
        }
    }
}

/// Shown once after Revka updated itself.
pub fn after_update_note() {
    if std::env::args().any(|a| a.starts_with("--after-update=")) {
        crate::tray::inform(&format!("Revka was updated to {}", update::CURRENT), "Settings › About has what changed.");
    }
}
