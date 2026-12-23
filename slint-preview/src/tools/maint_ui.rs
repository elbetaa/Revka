//! Maintenance's Disk space, Drivers and Backup tabs: their state, rows and buttons.

use super::extra::{self, bytes, Backup, Driver, Drive, Entry, RestorePoint};
use super::{update, Tools};
use crate::{AppWindow, BarRow};
use slint::SharedString;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub enum Msg {
    Listed(String, Vec<Entry>),
    Recycled(String, bool),
    Drivers(Result<Vec<Driver>, String>, Option<Driver>),
    Points(Result<Vec<RestorePoint>, String>),
    PointMade(Result<(), String>),
}

#[derive(Default)]
pub struct State {
    drives: RefCell<Vec<Drive>>,
    /// The folder on screen; None shows the drives.
    path: RefCell<Option<String>>,
    listed: RefCell<HashMap<String, Vec<Entry>>>,
    measuring: RefCell<Option<String>>,
    counted: Arc<AtomicU64>,
    confirm: RefCell<Option<String>>,
    space_msg: RefCell<String>,
    drivers: RefCell<Option<Result<Vec<Driver>, String>>>,
    gpu: RefCell<Option<Driver>>,
    drivers_loading: Cell<bool>,
    backups: RefCell<Vec<Backup>>,
    points: RefCell<Option<Result<Vec<RestorePoint>, String>>>,
    points_loading: Cell<bool>,
    point_busy: Cell<bool>,
    backup_msg: RefCell<String>,
}

fn row(key: impl Into<SharedString>, title: impl Into<SharedString>, detail: impl Into<SharedString>) -> BarRow {
    BarRow { key: key.into(), title: title.into(), detail: detail.into(), ..Default::default() }
}

fn header(title: &str) -> BarRow {
    BarRow { header: true, title: title.into(), ..Default::default() }
}

impl Tools {
    pub(super) fn extra_msg(&self, m: Msg) {
        let st = &self.extra;
        match m {
            Msg::Listed(p, l) => {
                if st.measuring.borrow().as_deref() == Some(p.as_str()) {
                    *st.measuring.borrow_mut() = None;
                }
                st.listed.borrow_mut().insert(p, l);
            }
            Msg::Recycled(p, ok) => {
                *st.space_msg.borrow_mut() = if ok { "Moved to the Recycle Bin.".into() } else { "Couldn't move it to the Recycle Bin (it may be in use).".into() };
                if ok {
                    // Sizes above it changed: measure again when they're opened.
                    let mut listed = st.listed.borrow_mut();
                    listed.retain(|k, _| !p.starts_with(k.as_str()) || p == *k);
                    for v in listed.values_mut() {
                        v.retain(|e| e.path != p);
                    }
                    *st.drives.borrow_mut() = extra::drives();
                }
            }
            Msg::Drivers(r, g) => {
                *st.drivers.borrow_mut() = Some(r);
                *st.gpu.borrow_mut() = g;
                st.drivers_loading.set(false);
            }
            Msg::Points(r) => {
                *st.points.borrow_mut() = Some(r);
                st.points_loading.set(false);
            }
            Msg::PointMade(r) => {
                st.point_busy.set(false);
                *st.backup_msg.borrow_mut() = match r {
                    Ok(()) => "Restore point made.".into(),
                    Err(e) => e,
                };
                *st.points.borrow_mut() = None;
            }
        }
    }

    pub(super) fn show_extra(&self, ui: &AppWindow, tab: &str) {
        let (note, rows, primary, secondary, up, busy) = match tab {
            "space" => self.space_rows(),
            "drivers" => self.driver_rows(),
            "backup" => self.backup_rows(),
            _ => return,
        };
        ui.set_maint_note(note.into());
        ui.set_maint_primary(primary.into());
        ui.set_maint_secondary(secondary.into());
        ui.set_maint_can_up(up);
        ui.set_maint_busy(busy);
        update(&ui.get_maint_rows(), rows, |m| ui.set_maint_rows(m));
    }

    // ------------------------------------------------------------ Disk space

    fn measure(&self, path: &str) {
        let st = &self.extra;
        if st.measuring.borrow().is_some() || st.listed.borrow().contains_key(path) {
            return;
        }
        *st.measuring.borrow_mut() = Some(path.to_string());
        st.counted.store(0, Ordering::Relaxed);
        let (tx, p, counted) = (self.tx.clone(), path.to_string(), st.counted.clone());
        std::thread::spawn(move || {
            let l = extra::list_folder(&p, counted);
            let _ = tx.send(super::Msg::Extra(Msg::Listed(p, l)));
        });
    }

    fn space_rows(&self) -> (String, Vec<BarRow>, &'static str, &'static str, bool, bool) {
        let st = &self.extra;
        if st.drives.borrow().is_empty() {
            *st.drives.borrow_mut() = extra::drives();
        }
        let path = st.path.borrow().clone();
        let Some(path) = path else {
            let rows = st
                .drives
                .borrow()
                .iter()
                .map(|d| {
                    let used = d.total.saturating_sub(d.free);
                    let f = used as f32 / d.total.max(1) as f32;
                    BarRow {
                        opens: true,
                        value: format!("{} free", bytes(d.free)).into(),
                        fraction: f.max(0.01),
                        warn: f > 0.92,
                        ..row(format!("open:{}", d.root), d.root.trim_end_matches('\\'), format!("{} used of {}", bytes(used), bytes(d.total)))
                    }
                })
                .collect();
            return ("Pick a drive to see what fills it. Measuring a whole drive can take a minute.".into(), rows, "", "", false, false);
        };
        let measuring = st.measuring.borrow().as_deref() == Some(path.as_str());
        let listed = st.listed.borrow();
        let Some(list) = listed.get(&path) else {
            drop(listed);
            self.measure(&path);
            let note = format!("Measuring {path}… {} so far", bytes(st.counted.load(Ordering::Relaxed)));
            return (note, Vec::new(), "", "", true, true);
        };
        let total: u64 = list.iter().map(|e| e.bytes).sum();
        let confirm = st.confirm.borrow().clone();
        let rows = list
            .iter()
            .take(300)
            .map(|e| {
                let can_bin = !extra::protected(&e.path);
                let key = format!("open:{}", e.path);
                BarRow {
                    opens: e.folder,
                    value: bytes(e.bytes).into(),
                    fraction: if total > 0 { (e.bytes as f32 / total as f32).max(0.004) } else { 0.004 },
                    action: if !can_bin {
                        SharedString::default()
                    } else if confirm.as_deref() == Some(e.path.as_str()) {
                        "Click to confirm".into()
                    } else {
                        "Recycle".into()
                    },
                    action2: "Show".into(),
                    ..row(key, e.name.as_str(), if e.folder { format!("{} files", e.files) } else { "File".into() })
                }
            })
            .collect();
        let msg = st.space_msg.borrow().clone();
        let note = if msg.is_empty() { format!("{path} · {}", bytes(total)) } else { format!("{path} · {} · {msg}", bytes(total)) };
        (note, rows, "", "Measure again", true, measuring)
    }

    // ------------------------------------------------------------ Drivers

    fn driver_rows(&self) -> (String, Vec<BarRow>, &'static str, &'static str, bool, bool) {
        let st = &self.extra;
        if st.drivers.borrow().is_none() {
            if !st.drivers_loading.get() {
                st.drivers_loading.set(true);
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(super::Msg::Extra(Msg::Drivers(extra::drivers(), extra::gpu_driver())));
                });
            }
            return ("Reading the drivers (a few seconds)…".into(), Vec::new(), "", "", false, true);
        }
        let mut rows = Vec::new();
        if let Some(g) = st.gpu.borrow().as_ref() {
            let (label, _) = extra::vendor_page(&g.provider);
            let old = g.age_days().is_some_and(|d| d > 180);
            rows.push(header("Graphics driver"));
            rows.push(BarRow {
                warn: old,
                action: label.into(),
                ..row(format!("vendor:{}", g.provider), g.device.as_str(), format!("{} · version {} · {}{}", g.provider, g.version, extra::when(&g.date), if old { " · more than 6 months old" } else { "" }))
            });
        }
        let drivers = st.drivers.borrow();
        let gpu_name = st.gpu.borrow().as_ref().map(|g| g.device.clone());
        let list = match drivers.as_ref() {
            // The graphics driver already has its own row at the top.
            Some(Ok(l)) => l.iter().filter(|d| Some(&d.device) != gpu_name.as_ref()).cloned().collect::<Vec<_>>(),
            Some(Err(e)) => return (e.clone(), rows, "", "Read again", false, false),
            None => Vec::new(),
        };
        let old_count = list.iter().filter(|d| d.age_days().is_some_and(|a| a > 730)).count();
        let mut class = "";
        for d in &list {
            let c = extra::class_name(&d.class);
            if c != class {
                class = c;
                rows.push(header(c));
            }
            let old = d.age_days().is_some_and(|a| a > 730);
            let (label, _) = extra::vendor_page(&d.provider);
            rows.push(BarRow {
                warn: old,
                action2: label.into(),
                ..row(format!("vendor:{}", d.provider), d.device.as_str(), format!("{} · {} · {}{}", d.provider, d.version, extra::when(&d.date), if old { " · more than 2 years old" } else { "" }))
            });
        }
        let note = format!(
            "{} drivers from device makers{}. Revka doesn't install drivers: each button opens the maker's own page or Windows Update.",
            list.len(),
            if old_count > 0 { format!(", {old_count} more than 2 years old") } else { String::new() }
        );
        (note, rows, "", "Read again", false, false)
    }


    // ------------------------------------------------------------ Backup

    fn backup_rows(&self) -> (String, Vec<BarRow>, &'static str, &'static str, bool, bool) {
        let st = &self.extra;
        *st.backups.borrow_mut() = extra::backups();
        if st.points.borrow().is_none() && !st.points_loading.get() {
            st.points_loading.set(true);
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(super::Msg::Extra(Msg::Points(extra::restore_points())));
            });
        }
        let mut rows = vec![header("Revka's settings")];
        rows.push(BarRow {
            action: "Back up now".into(),
            action2: "Open folder".into(),
            ..row("backup", "Back up Revka", format!("Your settings and the record of every change, saved in {}", extra::backup_folder().display()))
        });
        for (i, b) in st.backups.borrow().iter().enumerate() {
            rows.push(BarRow { action: "Restore".into(), ..row(format!("restore:{i}"), b.name.as_str(), b.path.display().to_string()) });
        }
        rows.push(header("Windows restore points"));
        let busy = st.point_busy.get();
        rows.push(BarRow {
            action: if busy { "Working…".into() } else { "Create one".into() },
            action2: "System Protection".into(),
            busy,
            ..row("point", "Create a restore point", "Lets you put Windows back to how it is now if a driver or update goes wrong. Windows makes at most one a day.")
        });
        match st.points.borrow().as_ref() {
            Some(Ok(l)) if l.is_empty() => rows.push(row("", "No restore points yet", "")),
            Some(Ok(l)) => {
                for (i, p) in l.iter().enumerate() {
                    rows.push(row(format!("rp:{i}"), p.description.as_str(), extra::when(&p.when)));
                }
            }
            Some(Err(e)) => rows.push(BarRow { warn: true, ..row("", "Couldn't list the restore points", e.as_str()) }),
            None => rows.push(row("", "Reading the restore points…", "")),
        }
        let msg = st.backup_msg.borrow().clone();
        let note = if msg.is_empty() { "Back up Revka's settings, and make a Windows restore point before big changes.".into() } else { msg };
        (note, rows, "", "", false, false)
    }

    // ------------------------------------------------------------ Buttons

    /// The buttons above the list: "up", "primary" or "secondary".
    pub fn maint_button(&self, ui: &AppWindow, which: &str) {
        let st = &self.extra;
        let tab = self.tab.borrow().clone();
        match (tab.as_str(), which) {
            ("space", "up") => {
                let mut p = st.path.borrow_mut();
                if let Some(cur) = p.clone() {
                    let parent = std::path::Path::new(&cur).parent().map(|x| x.display().to_string());
                    // From a drive's top folder, back to the drives.
                    *p = parent.filter(|x| !x.is_empty() && x.len() < cur.len() && cur.trim_end_matches(['\\', '/']).len() > 2);
                }
                *st.confirm.borrow_mut() = None;
                st.space_msg.borrow_mut().clear();
            }
            ("space", "secondary") => {
                if let Some(p) = st.path.borrow().clone() {
                    st.listed.borrow_mut().retain(|k, _| !k.starts_with(p.as_str()));
                }
                *st.drives.borrow_mut() = extra::drives();
            }
            ("drivers", "secondary") => *st.drivers.borrow_mut() = None,
            _ => {}
        }
        self.show_maintenance(ui);
    }

    /// A row: `which` is 0 for the row itself, 1 for its main button, 2 for its other button.
    pub fn maint_row(&self, ui: &AppWindow, key: &str, which: i32) {
        let st = &self.extra;
        if let Some(path) = key.strip_prefix("open:") {
            match which {
                0 => {
                    *st.path.borrow_mut() = Some(path.to_string());
                    *st.confirm.borrow_mut() = None;
                    st.space_msg.borrow_mut().clear();
                }
                2 => extra::show_in_explorer(path),
                _ => {
                    if extra::protected(path) {
                        return;
                    }
                    if st.confirm.borrow().as_deref() != Some(path) {
                        *st.confirm.borrow_mut() = Some(path.to_string());
                    } else {
                        *st.confirm.borrow_mut() = None;
                        let (tx, p) = (self.tx.clone(), path.to_string());
                        std::thread::spawn(move || {
                            let ok = super::maintenance::recycle(std::path::Path::new(&p));
                            let _ = tx.send(super::Msg::Extra(Msg::Recycled(p, ok)));
                        });
                    }
                }
            }
        } else if let Some(provider) = key.strip_prefix("vendor:") {
            extra::open(extra::vendor_page(provider).1);
        } else if key == "backup" {
            if which == 2 {
                let f = extra::backup_folder();
                let _ = std::fs::create_dir_all(&f);
                extra::open(&f.display().to_string());
            } else {
                *st.backup_msg.borrow_mut() = match extra::back_up(&extra::stamp()) {
                    Ok(p) => format!("Saved to {p}"),
                    Err(e) => e,
                };
            }
        } else if let Some(i) = key.strip_prefix("restore:") {
            let b = st.backups.borrow().get(i.parse::<usize>().unwrap_or(usize::MAX)).cloned();
            if let Some(b) = b {
                *st.backup_msg.borrow_mut() = match extra::restore(&b.path) {
                    Ok(()) => format!("Restored {}. Close and open Revka to use it.", b.name),
                    Err(e) => e,
                };
            }
        } else if key == "point" {
            if which == 2 {
                extra::open("SystemPropertiesProtection.exe");
            } else if !st.point_busy.get() {
                st.point_busy.set(true);
                *st.backup_msg.borrow_mut() = "Making a restore point (this can take a minute)…".into();
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(super::Msg::Extra(Msg::PointMade(extra::create_restore_point())));
                });
            }
        }
        self.show_maintenance(ui);
    }
}
