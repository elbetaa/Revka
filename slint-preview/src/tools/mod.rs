//! The Tools pages: Memory, Network and Maintenance. Each reads only while it's on screen.

pub mod dns;
mod dns_ui;
pub mod extra;
mod maint_ui;
pub mod maintenance;
pub mod memory;
pub mod network;

use crate::{AppRow, AppWindow, CleanRow, ConnRow, RepairRow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PRESETS: [&str; 3] = ["1.1.1.1", "8.8.8.8", "9.9.9.9"];
pub const THRESHOLDS: [u32; 5] = [70, 75, 80, 85, 90];
pub const COOLDOWNS: [u64; 3] = [10, 20, 30];

enum Msg {
    Memory(String),
    Extra(maint_ui::Msg),
    Dns(dns_ui::Msg),
    Scanned(Vec<maintenance::Item>),
    Cleaned(String),
    Repaired(String, String),
}

pub struct Tools {
    apps: RefCell<memory::Apps>,
    apps_at: Cell<Option<Instant>>,
    conns_at: Cell<Option<Instant>>,
    pinger: network::Shared,
    pinging: Arc<AtomicBool>,
    items: RefCell<Vec<maintenance::Item>>,
    checked: RefCell<HashSet<usize>>,
    clean_status: RefCell<String>,
    clean_busy: Cell<bool>,
    repair_busy: RefCell<HashSet<String>>,
    repair_msg: RefCell<std::collections::HashMap<String, String>>,
    tab: RefCell<String>,
    extra: maint_ui::State,
    dns: dns_ui::State,
    last_auto: Cell<Option<Instant>>,
    last_auto_text: RefCell<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl Tools {
    pub fn new() -> Rc<Tools> {
        let (tx, rx) = channel();
        let pinger: network::Shared = Arc::new(Mutex::new(network::Pinger { target: PRESETS[0].into(), ..Default::default() }));
        let pinging = Arc::new(AtomicBool::new(false));
        network::start(pinger.clone(), pinging.clone());
        Rc::new(Tools {
            apps: RefCell::new(memory::Apps::new()),
            apps_at: Cell::new(None),
            conns_at: Cell::new(None),
            pinger,
            pinging,
            items: RefCell::new(Vec::new()),
            checked: RefCell::new(HashSet::new()),
            clean_status: RefCell::new("Finds driver installers, crash dumps, caches and temporary files. Everything goes to the Recycle Bin.".into()),
            clean_busy: Cell::new(false),
            repair_busy: RefCell::new(HashSet::new()),
            repair_msg: RefCell::new(Default::default()),
            tab: RefCell::new("clean".into()),
            extra: Default::default(),
            dns: Default::default(),
            last_auto: Cell::new(None),
            last_auto_text: RefCell::new(String::new()),
            tx,
            rx,
        })
    }

    /// Called every second and after each action.
    pub fn tick(self: &Rc<Self>, ui: &AppWindow) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Memory(s) => ui.set_mem_message(s.into()),
                Msg::Scanned(items) => {
                    *self.checked.borrow_mut() = items.iter().enumerate().filter(|(_, i)| i.safe).map(|(n, _)| n).collect();
                    *self.clean_status.borrow_mut() = if items.is_empty() { "Nothing to clean up.".into() } else { format!("Found {} places. Ticked ones are safe to clean.", items.len()) };
                    *self.items.borrow_mut() = items;
                    self.clean_busy.set(false);
                }
                Msg::Cleaned(s) => {
                    *self.clean_status.borrow_mut() = s;
                    self.items.borrow_mut().clear();
                    self.checked.borrow_mut().clear();
                    self.clean_busy.set(false);
                }
                Msg::Extra(m) => self.extra_msg(m),
                Msg::Dns(m) => self.dns_msg(m),
                Msg::Repaired(id, s) => {
                    self.repair_busy.borrow_mut().remove(&id);
                    self.repair_msg.borrow_mut().insert(id, s);
                }
            }
        }
        self.auto_clean(ui);
        self.pinging.store(ui.get_page() == "network", Ordering::Relaxed);
        match ui.get_page().as_str() {
            "memory" => self.show_memory(ui),
            "network" => self.show_network(ui),
            "maintenance" => self.show_maintenance(ui),
            _ => {}
        }
    }

    // ------------------------------------------------------------ Memory

    fn show_memory(&self, ui: &AppWindow) {
        let m = memory::read();
        let t = m.total.max(1) as f32;
        ui.set_mem_used(format!("{:.0}% in use", m.used_percent()).into());
        ui.set_mem_total_text(format!("{} installed · {} available", memory::gb(m.total), memory::gb(m.available)).into());
        ui.set_mem_in_use(m.in_use as f32 / t);
        ui.set_mem_modified(m.modified as f32 / t);
        ui.set_mem_standby(m.standby as f32 / t);
        ui.set_mem_in_use_text(memory::gb(m.in_use).into());
        ui.set_mem_modified_text(memory::gb(m.modified).into());
        ui.set_mem_standby_text(memory::gb(m.standby).into());
        ui.set_mem_free_text(memory::gb(m.free).into());
        ui.set_mem_commit_text(format!("{} of {}", memory::gb(m.commit), memory::gb(m.commit_limit)).into());
        let u = m.used_percent();
        ui.set_mem_advice(
            if u >= 90.0 {
                "RAM is nearly full. Close apps you don't need (browsers with many tabs are often the biggest) or trim background apps."
            } else if u >= 75.0 {
                "RAM is getting busy. Before a demanding game, close large apps from the list below."
            } else {
                "Plenty of free memory. Cached (standby) memory is normal: Windows hands it to games instantly when needed."
            }
            .into(),
        );
        ui.set_auto_ram_last(self.last_auto_text.borrow().as_str().into());
        // The app list every 3 seconds.
        if self.apps_at.get().map_or(true, |t| t.elapsed() > Duration::from_secs(3)) {
            self.apps_at.set(Some(Instant::now()));
            let rows: Vec<AppRow> = self
                .apps
                .borrow_mut()
                .top(15)
                .into_iter()
                .map(|(_, name, bytes)| AppRow { name: name.into(), size: memory::gb(bytes).into(), share: bytes as f32 / t })
                .collect();
            ui.set_mem_apps(ModelRc::new(VecModel::from(rows)));
        }
    }

    fn work(&self, f: impl FnOnce() -> String + Send + 'static) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Memory(f()));
        });
    }

    pub fn trim_all(&self, ui: &AppWindow) {
        ui.set_mem_message("Trimming…".into());
        let pids = self.apps.borrow().user_pids(&[foreground_pid()]);
        self.work(move || memory::trim_many(&pids));
    }

    pub fn trim(&self, ui: &AppWindow, name: &str) {
        let pids = self.apps.borrow().pids_of(name);
        let name = name.to_string();
        ui.set_mem_message(format!("Trimming {name}…").into());
        self.work(move || format!("{name}: {}", memory::trim_many(&pids)));
    }

    pub fn end(&self, ui: &AppWindow, name: &str) {
        let pids = self.apps.borrow().pids_of(name);
        let name = name.to_string();
        ui.set_mem_message(format!("Closing {name}…").into());
        self.apps_at.set(None);
        self.work(move || {
            let n = pids.iter().filter(|p| memory::end(**p)).count();
            if n > 0 {
                format!("{name} closed.")
            } else {
                format!("{name} couldn't be closed.")
            }
        });
    }

    pub fn clear_standby(&self, ui: &AppWindow) {
        ui.set_mem_message("Clearing…".into());
        self.work(memory::clear_standby);
    }

    pub fn flush_modified(&self, ui: &AppWindow) {
        ui.set_mem_message("Writing out…".into());
        self.work(memory::flush_modified);
    }

    /// Automatic clean-up: trims background apps when RAM passes the threshold, at most once per cool-down.
    fn auto_clean(&self, ui: &AppWindow) {
        if !ui.get_auto_ram() {
            return;
        }
        let threshold = THRESHOLDS.get(ui.get_auto_ram_threshold() as usize).copied().unwrap_or(85) as f32;
        let cooldown = Duration::from_secs(60 * COOLDOWNS.get(ui.get_auto_ram_cooldown() as usize).copied().unwrap_or(20));
        if self.last_auto.get().is_some_and(|t| t.elapsed() < cooldown) {
            return;
        }
        let before = memory::read().used_percent();
        if before < threshold {
            return;
        }
        self.last_auto.set(Some(Instant::now()));
        let mut apps = self.apps.borrow_mut();
        apps.top(1); // refresh the process list
        let pids = apps.user_pids(&[foreground_pid()]);
        let n = pids.iter().filter(|p| memory::trim(**p)).count();
        let after = memory::read().used_percent();
        *self.last_auto_text.borrow_mut() = format!("{before:.0}% → {after:.0}%, {n} apps trimmed.");
    }

    // ------------------------------------------------------------ Network

    fn show_network(&self, ui: &AppWindow) {
        let (results, target, error) = {
            let p = self.pinger.lock().unwrap();
            (p.results.clone(), p.target.clone(), p.error.clone())
        };
        ui.set_ping_target(target.into());
        let pings: Vec<i32> = results.iter().map(|r| r.map_or(-1, |v| v as i32)).collect();
        ui.set_pings(ModelRc::new(VecModel::from(pings)));
        match network::stats(&results) {
            Some(s) if s.loss < 100.0 => {
                ui.set_ping_avg(format!("{:.0} ms", s.avg).into());
                ui.set_ping_jitter(format!("{:.1} ms", s.jitter).into());
                ui.set_ping_loss(format!("{:.0} %", s.loss).into());
                ui.set_ping_range(format!("{} – {} ms", s.min, s.max).into());
            }
            _ => {
                for f in [AppWindow::set_ping_avg, AppWindow::set_ping_jitter, AppWindow::set_ping_range] {
                    f(ui, "—".into());
                }
                ui.set_ping_loss(if results.is_empty() { "—".into() } else { "100 %".into() });
            }
        }
        ui.set_ping_advice(error.unwrap_or_else(|| network::advice(&results)).into());
        self.show_dns(ui);
        if self.conns_at.get().map_or(true, |t| t.elapsed() > Duration::from_secs(5)) {
            self.conns_at.set(Some(Instant::now()));
            let mut apps = self.apps.borrow_mut();
            apps.top(1);
            let sys_names: std::collections::HashMap<u32, String> = apps.names();
            let used = network::overlay_server();
            let rows: Vec<ConnRow> = network::connections(&|pid| sys_names.get(&pid).cloned())
                .into_iter()
                .take(40)
                .map(|c| {
                    let remote = format!("{}:{}", c.remote, c.port);
                    ConnRow { app: c.app.into(), overlay: used.as_deref() == Some(remote.as_str()), remote: remote.into() }
                })
                .collect();
            ui.set_connections(ModelRc::new(VecModel::from(rows)));
        }
    }

    /// "Use in the overlay": pins the server (a second click unpins it).
    pub fn overlay_server(&self, ui: &AppWindow, remote: &str) {
        {
            let mut p = network::PINNED.lock().unwrap();
            *p = if p.as_deref() == Some(remote) { None } else { Some(remote.to_string()) };
        }
        network::forget_choice();
        self.conns_at.set(None);
        let _ = ui;
    }

    pub fn ping_preset(&self, i: i32) {
        if let Some(t) = PRESETS.get(i as usize) {
            self.set_target(t);
        }
    }

    pub fn set_target(&self, t: &str) {
        let t = t.split(':').next().unwrap_or(t).trim().to_string();
        if t.is_empty() {
            return;
        }
        let mut p = self.pinger.lock().unwrap();
        p.target = t;
        p.results.clear();
        p.error = None;
    }

    // ------------------------------------------------------------ Maintenance

    fn show_maintenance(&self, ui: &AppWindow) {
        let tab = self.tab.borrow().clone();
        ui.set_maint_tab(tab.as_str().into());
        ui.set_clean_busy(self.clean_busy.get());
        ui.set_clean_status(self.clean_status.borrow().as_str().into());
        let items = self.items.borrow();
        let checked = self.checked.borrow();
        let mut rows = Vec::new();
        let mut cat = String::new();
        for (i, it) in items.iter().enumerate() {
            if it.category != cat {
                cat = it.category.clone();
                rows.push(CleanRow { index: -1, header: true, category: cat.as_str().into(), ..Default::default() });
            }
            rows.push(CleanRow {
                index: i as i32,
                header: false,
                category: SharedString::new(),
                name: it.name.as_str().into(),
                size: memory::gb(it.bytes).into(),
                detail: it.detail.as_str().into(),
                checked: checked.contains(&i),
            });
        }
        let total: u64 = checked.iter().filter_map(|i| items.get(*i)).map(|i| i.bytes).sum();
        ui.set_clean_total(memory::gb(total).into());
        update(&ui.get_clean_rows(), rows, |m| ui.set_clean_rows(m));

        let busy = self.repair_busy.borrow();
        let msgs = self.repair_msg.borrow();
        let mut rows = Vec::new();
        let mut group = "";
        for r in &maintenance::REPAIRS {
            if r.group != group {
                group = r.group;
                rows.push(RepairRow { header: true, group: group.into(), ..Default::default() });
            }
            rows.push(RepairRow {
                id: r.id.into(),
                header: false,
                group: SharedString::new(),
                title: r.title.into(),
                description: r.description.into(),
                busy: busy.contains(r.id),
                message: msgs.get(r.id).cloned().unwrap_or_default().into(),
            });
        }
        update(&ui.get_repair_rows(), rows, |m| ui.set_repair_rows(m));
        self.show_extra(ui, &tab);
    }

    pub fn pick_tab(&self, ui: &AppWindow, t: &str) {
        *self.tab.borrow_mut() = t.into();
        self.show_maintenance(ui);
    }

    pub fn scan(&self, ui: &AppWindow) {
        self.clean_busy.set(true);
        *self.clean_status.borrow_mut() = "Looking for leftovers…".into();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Scanned(maintenance::scan()));
        });
        self.show_maintenance(ui);
    }

    pub fn toggle(&self, ui: &AppWindow, i: i32) {
        let i = i as usize;
        let mut c = self.checked.borrow_mut();
        if !c.remove(&i) {
            c.insert(i);
        }
        drop(c);
        self.show_maintenance(ui);
    }

    pub fn clean(&self, ui: &AppWindow) {
        let chosen: Vec<maintenance::Item> = {
            let items = self.items.borrow();
            let checked = self.checked.borrow();
            items.iter().enumerate().filter(|(i, _)| checked.contains(i)).map(|(_, it)| it.clone()).collect()
        };
        if chosen.is_empty() {
            return;
        }
        self.clean_busy.set(true);
        *self.clean_status.borrow_mut() = "Cleaning up…".into();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let (freed, done, skipped) = maintenance::clean(&chosen);
            let mut s = format!("Freed {} from {done} places.", memory::gb(freed));
            if skipped > 0 {
                s.push_str(&format!(" {skipped} files were in use and were skipped."));
            }
            let _ = tx.send(Msg::Cleaned(s));
        });
        self.show_maintenance(ui);
    }

    pub fn repair(&self, ui: &AppWindow, id: &str) {
        if !self.repair_busy.borrow_mut().insert(id.to_string()) {
            return;
        }
        let slow = maintenance::REPAIRS.iter().any(|r| r.id == id && r.slow);
        self.repair_msg.borrow_mut().insert(id.into(), if slow { "Running… this takes a while.".into() } else { "Running…".into() });
        let (tx, id) = (self.tx.clone(), id.to_string());
        std::thread::spawn(move || {
            let r = maintenance::repair(&id);
            let _ = tx.send(Msg::Repaired(id, r));
        });
        self.show_maintenance(ui);
    }
}

/// Puts rows in a list model, changing only what differs.
fn update<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, rows: Vec<T>, set: impl FnOnce(ModelRc<T>)) {
    if model.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&r) {
                model.set_row_data(i, r);
            }
        }
    } else {
        set(ModelRc::new(VecModel::from(rows)));
    }
}

/// The program whose window is in front (left alone by trimming).
fn foreground_pid() -> u32 {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        pid
    }
    #[cfg(not(windows))]
    {
        0
    }
}

