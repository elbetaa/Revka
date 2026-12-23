//! The Devices page (batteries) and the low-battery note on the status bar.

use crate::devices::{self, Device, Kind, Shared};
use crate::settings::{Settings, TaskbarConf};
use crate::taskbar;
use crate::{AppWindow, DeviceRow};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub struct Page {
    shared: Arc<Mutex<Shared>>,
    /// Batteries on the taskbar (shared with its thread).
    pub taskbar: Arc<Mutex<TaskbarConf>>,
    /// The monitors in the "Show on" list, and when they were read.
    monitors: RefCell<(Vec<(String, String)>, Option<std::time::Instant>)>,
    /// The warning given for each device: 1 low, 2 nearly empty.
    warned: RefCell<std::collections::HashMap<String, i32>>,
}

fn icon(k: Kind) -> &'static str {
    match k {
        Kind::Mouse => "mouse",
        Kind::Keyboard => "keyboard",
        Kind::Headset => "headphones",
        Kind::Controller => "gamepad-2",
        Kind::Other => "battery",
    }
}

impl Page {
    pub fn new(ui: &AppWindow, saved: Rc<RefCell<Settings>>, store: Rc<dyn Fn()>) -> Rc<Page> {
        {
            let s = saved.borrow();
            ui.set_dev_alert(s.battery_alert);
            ui.set_dev_low(s.battery_low);
            ui.set_dev_critical(s.battery_critical);
        }
        taskbar::set_low(saved.borrow().battery_low);
        let page = Rc::new(Page {
            shared: devices::start(),
            taskbar: Arc::new(Mutex::new(saved.borrow().taskbar.clone())),
            monitors: RefCell::new((Vec::new(), None)),
            warned: RefCell::new(Default::default()),
        });
        // The taskbar's own thread: its menu changes the options, opens this page or reads again.
        {
            let weak = ui.as_weak();
            taskbar::start(
                page.taskbar.clone(),
                page.shared.clone(),
                Box::new(move |a| {
                    let weak = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(ui) = weak.upgrade() else { return };
                        match a {
                            taskbar::Action::OpenDevices => ui.invoke_dev_open(),
                            taskbar::Action::Refresh => ui.invoke_dev_rescan(),
                            taskbar::Action::Saved => ui.invoke_dev_tb_saved(),
                        }
                    });
                }),
            );
        }
        page.load_taskbar(ui);
        // Options changed from the taskbar's menu: keep them and show them here.
        {
            let (weak, p, saved, store) = (ui.as_weak(), page.clone(), saved.clone(), store.clone());
            ui.on_dev_tb_saved(move || {
                saved.borrow_mut().taskbar = p.taskbar.lock().unwrap().clone();
                store();
                if let Some(ui) = weak.upgrade() {
                    p.load_taskbar(&ui);
                    p.show(&ui);
                }
            });
        }
        // Options changed on this page.
        {
            let (weak, p, saved, store) = (ui.as_weak(), page.clone(), saved.clone(), store.clone());
            ui.on_dev_tb_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                let conf = {
                    let mut c = p.taskbar.lock().unwrap();
                    c.style = ui.get_dev_tb_style();
                    c.background = ui.get_dev_tb_background();
                    c.compact = ui.get_dev_tb_compact();
                    c.brand = ui.get_dev_tb_brand();
                    let ids = p.monitors.borrow();
                    c.monitors = match ui.get_dev_tb_monitor() {
                        0 => "all".into(),
                        1 => "main".into(),
                        i => ids.0.get(i as usize - 2).map_or("main".into(), |m| m.0.clone()),
                    };
                    c.clone()
                };
                saved.borrow_mut().taskbar = conf;
                store();
                taskbar::wake();
            });
        }
        {
            let (weak, p, saved, store) = (ui.as_weak(), page.clone(), saved.clone(), store.clone());
            ui.on_dev_tb_move(move |by| {
                let conf = {
                    let mut c = p.taskbar.lock().unwrap();
                    c.offset = if by == 0 { 0 } else { (c.offset + by).max(0) };
                    c.clone()
                };
                if let Some(ui) = weak.upgrade() {
                    ui.set_dev_tb_offset(conf.offset);
                }
                saved.borrow_mut().taskbar = conf;
                store();
                taskbar::wake();
            });
        }
        {
            let (weak, p, saved, store) = (ui.as_weak(), page.clone(), saved.clone(), store.clone());
            ui.on_dev_show(move |key, on| {
                let conf = {
                    let mut c = p.taskbar.lock().unwrap();
                    c.hidden.retain(|k| k.as_str() != key.as_str());
                    if !on {
                        c.hidden.push(key.to_string());
                    }
                    c.clone()
                };
                saved.borrow_mut().taskbar = conf;
                store();
                taskbar::wake();
                if let Some(ui) = weak.upgrade() {
                    p.show(&ui);
                }
            });
        }
        {
            let (weak, saved, store) = (ui.as_weak(), saved.clone(), store.clone());
            ui.on_dev_changed(move || {
                let Some(ui) = weak.upgrade() else { return };
                {
                    let mut s = saved.borrow_mut();
                    s.battery_alert = ui.get_dev_alert();
                    s.battery_low = ui.get_dev_low();
                    // Nearly empty stays below low.
                    s.battery_critical = ui.get_dev_critical().min(s.battery_low - 5).max(5);
                    ui.set_dev_critical(s.battery_critical);
                    taskbar::set_low(s.battery_low);
                }
                store();
                taskbar::wake();
            });
        }
        {
            let (weak, p) = (ui.as_weak(), page.clone());
            ui.on_dev_rescan(move || {
                {
                    let mut g = p.shared.lock().unwrap();
                    g.wake = true;
                    g.scanning = true;
                }
                if let Some(ui) = weak.upgrade() {
                    p.show(&ui);
                }
            });
        }
        page
    }

    /// The taskbar options into the page.
    fn load_taskbar(&self, ui: &AppWindow) {
        let c = self.taskbar.lock().unwrap().clone();
        ui.set_dev_tb_style(c.style.clamp(0, 2));
        ui.set_dev_tb_background(c.background);
        ui.set_dev_tb_compact(c.compact);
        ui.set_dev_tb_brand(c.brand);
        ui.set_dev_tb_offset(c.offset);
        self.monitors.borrow_mut().1 = None;
        self.refresh_monitors(ui);
    }

    /// The "Show on" list: all, the main one, then each monitor (read again every few seconds).
    fn refresh_monitors(&self, ui: &AppWindow) {
        let mut m = self.monitors.borrow_mut();
        if m.1.is_some_and(|t| t.elapsed().as_secs() < 5) {
            return;
        }
        let list = taskbar::monitors();
        let choice = self.taskbar.lock().unwrap().monitors.clone();
        let mut names: Vec<SharedString> = vec!["All monitors".into(), "Main monitor only".into()];
        if list.len() > 1 {
            names.extend(list.iter().map(|(_, n)| SharedString::from(format!("{n} only"))));
        }
        let current = match choice.as_str() {
            "all" => 0,
            "main" => 1,
            id => list.iter().position(|(i, _)| i == id).filter(|_| list.len() > 1).map_or(1, |p| p as i32 + 2),
        };
        let model = ui.get_dev_tb_monitors();
        if model.row_count() != names.len() || (0..names.len()).any(|i| model.row_data(i).as_ref() != Some(&names[i])) {
            ui.set_dev_tb_monitors(ModelRc::new(VecModel::from(names)));
        }
        ui.set_dev_tb_monitor(current);
        *m = (if list.len() > 1 { list } else { Vec::new() }, Some(std::time::Instant::now()));
    }

    /// The level of a device: 0 fine, 1 low, 2 nearly empty, 3 charging.
    fn state(ui: &AppWindow, d: &Device) -> i32 {
        match d.battery.percent {
            _ if d.battery.charging => 3,
            Some(p) if (p as i32) <= ui.get_dev_critical() => 2,
            Some(p) if (p as i32) <= ui.get_dev_low() => 1,
            _ => 0,
        }
    }

    pub fn show(&self, ui: &AppWindow) {
        let (devices, scanning, last) = {
            let g = self.shared.lock().unwrap();
            (g.devices.clone(), g.scanning, g.last)
        };
        let hidden = self.taskbar.lock().unwrap().hidden.clone();
        self.refresh_monitors(ui);
        let rows: Vec<DeviceRow> = devices
            .iter()
            .map(|d| {
                let b = d.battery;
                let text = match b.percent {
                    None => "Battery not reported".to_string(),
                    Some(_) if b.full => "Full".to_string(),
                    Some(p) if b.charging => format!("{p}% · charging"),
                    Some(p) if b.asleep => format!("{p}% · asleep"),
                    Some(p) => format!("{p}%"),
                };
                DeviceRow {
                    key: d.key.as_str().into(),
                    name: d.name.as_str().into(),
                    icon: icon(d.kind).into(),
                    detail: d.connection.as_str().into(),
                    level: b.percent.map_or(-1.0, |p| p as f32 / 100.0),
                    text: text.into(),
                    state: Self::state(ui, d),
                    shown: !hidden.contains(&d.key),
                }
            })
            .collect();
        let model = ui.get_dev_rows();
        if model.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&r) {
                    model.set_row_data(i, r);
                }
            }
        } else {
            ui.set_dev_rows(ModelRc::new(VecModel::from(rows)));
        }
        ui.set_dev_scanning(scanning);
        let note: SharedString = if last.is_none() {
            "Looking for wireless devices…".into()
        } else if devices.is_empty() {
            "No wireless devices with a battery found. Logitech, Razer, PlayStation and Xbox devices, headsets through HeadsetControl, and Bluetooth devices Windows reports are read.".into()
        } else {
            let secs = last.map_or(0, |t| t.elapsed().as_secs());
            format!("{} found · read {} ago. Revka reads them every minute.", devices.len(), if secs < 60 { format!("{secs} s") } else { format!("{} min", secs / 60) }).into()
        };
        ui.set_dev_note(note);
    }

    /// For the status bar: the lowest battery that's low, if any (and warnings are on).
    pub fn low_note(&self, ui: &AppWindow) -> Option<String> {
        if !ui.get_dev_alert() {
            return None;
        }
        let g = self.shared.lock().unwrap();
        g.devices
            .iter()
            .filter(|d| !d.battery.charging)
            .filter_map(|d| d.battery.percent.filter(|p| (*p as i32) <= ui.get_dev_low()).map(|p| (p, d)))
            .min_by_key(|(p, _)| *p)
            .map(|(p, d)| if (p as i32) <= ui.get_dev_critical() { format!("{} is almost empty ({p}%)", d.name) } else { format!("{} battery low ({p}%)", d.name) })
    }

    /// A Windows pop-up once when a battery gets low, and once more when it's nearly empty.
    pub fn alerts(&self, ui: &AppWindow) {
        if !ui.get_dev_alert() {
            return;
        }
        let devices = self.shared.lock().unwrap().devices.clone();
        let mut warned = self.warned.borrow_mut();
        for d in devices {
            let Some(p) = d.battery.percent else { continue };
            let p = p as i32;
            if d.battery.charging || p > ui.get_dev_low() + 5 {
                warned.remove(&d.key);
                continue;
            }
            let level = if p <= ui.get_dev_critical() { 2 } else if p <= ui.get_dev_low() { 1 } else { 0 };
            if level == 0 || warned.get(&d.key).copied().unwrap_or(0) >= level {
                continue;
            }
            warned.insert(d.key.clone(), level);
            if level == 2 {
                crate::tray::notify(&format!("{} is almost empty", d.name), &format!("{p}% left. Plug it in now."));
            } else {
                crate::tray::notify(&format!("{} battery low", d.name), &format!("{p}% left. Time to charge it."));
            }
        }
    }
}
