//! The Overlay page: what the overlay shows, how it looks and where it sits.

use crate::overlay::config::{Corner, OverlayConf};
use crate::overlay::{self};
use crate::settings::Settings;
use crate::{AppWindow, OvItem, OvRow};
use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

const SWATCHES: [u32; 9] = [0xffffff, 0xb8c0cc, 0x4ade80, 0xc6f135, 0x22d3ee, 0x60a5fa, 0xf59e0b, 0xef4444, 0xe879f9];
const UPDATES: [u32; 6] = [16, 50, 100, 250, 500, 1000];
const CORNERS: [Corner; 6] = [Corner::TopLeft, Corner::TopCenter, Corner::TopRight, Corner::BottomLeft, Corner::BottomCenter, Corner::BottomRight];

fn color(c: u32) -> Color {
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// "What this costs" for the update rate, like Replay's: the drawing time measured on this PC.
fn costs(update_ms: u32) -> Vec<crate::CostLine> {
    let rate = 1000.0 / update_ms.max(16) as f32;
    let name = match update_ms {
        0..=16 => "Live (up to 60 times a second)".to_string(),
        50 => "20 times a second".into(),
        100 => "10 times a second".into(),
        250 => "4 times a second".into(),
        500 => "Twice a second".into(),
        _ => "Once a second".into(),
    };
    let by_rate = match update_ms {
        0..=16 => 2,
        17..=100 => 1,
        _ => 0,
    };
    let (text, level) = match overlay::draw_ms() {
        Some(ms) => {
            // As Task Manager counts it: a share of the whole processor.
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get()) as f32;
            let pct = ms * rate / 10.0 / threads;
            let level = if pct < 0.3 { 0 } else if pct < 1.5 { 1 } else { 2 };
            let pct_text = if pct < 0.1 { "under 0.1".to_string() } else { format!("{pct:.1}") };
            (format!("{name}: each redraw takes {ms:.1} ms on this PC, about {pct_text} % of your CPU."), level.max(by_rate.min(1)))
        }
        None => (format!("{name}: the overlay is drawn on the CPU, so more redraws use more of it. The cost on this PC shows here once the overlay has been on screen."), by_rate),
    };
    let mut out = vec![crate::CostLine { text: text.into(), level }];
    if update_ms <= 16 {
        out.push(crate::CostLine { text: "Live moves the frame-time graph with every frame, so stutters show the moment they happen.".into(), level: 0 });
    }
    out.push(crate::CostLine { text: "The FPS number averages the last second at every rate; faster rates make the readings follow the game more closely.".into(), level: 0 });
    out
}

/// Refreshes the cost lines (the measured drawing time changes as the overlay draws).
pub fn refresh_costs(ui: &AppWindow) {
    let ms = UPDATES.get(ui.get_ov_update() as usize).copied().unwrap_or(500);
    ui.set_ov_costs(ModelRc::new(VecModel::from(costs(ms))));
}

/// Puts the settings in the page's controls.
fn to_ui(ui: &AppWindow, c: &OverlayConf) {
    ui.set_ov_only_gaming(c.only_while_gaming);
    ui.set_ov_ping_game(c.ping_game);
    ui.set_ov_in_replay(c.in_replay);
    ui.set_ov_corner(CORNERS.iter().position(|k| *k == c.corner).unwrap_or(0) as i32);
    ui.set_ov_offset_x(c.offset_x as f32);
    ui.set_ov_offset_y(c.offset_y as f32);
    ui.set_ov_horizontal(c.horizontal);
    ui.set_ov_scale(c.scale);
    ui.set_ov_font(c.font_size);
    ui.set_ov_bold(c.bold);
    ui.set_ov_outline(c.outline);
    ui.set_ov_units(c.show_units);
    ui.set_ov_bg_opacity(c.background_opacity);
    ui.set_ov_radius(c.corner_radius);
    ui.set_ov_padding(c.padding);
    ui.set_ov_update(UPDATES.iter().position(|u| *u == c.update_ms).unwrap_or(4) as i32);
    ui.set_ov_costs(ModelRc::new(VecModel::from(costs(c.update_ms))));
    ui.set_ov_value_color(color(c.value_color));
    ui.set_ov_label_color(color(c.label_color));
    ui.set_ov_warn_color(color(c.warn_color));
    ui.set_ov_graph_color(color(c.graph_color));
    ui.set_ov_fps_color(color(c.fps_color));
    let x = &c.crosshair;
    ui.set_ov_cross_on(x.on);
    ui.set_ov_cross_style(x.style);
    ui.set_ov_cross_size(x.size);
    ui.set_ov_cross_thick(x.thickness);
    ui.set_ov_cross_gap(x.gap);
    ui.set_ov_cross_outline(x.outline);
    ui.set_ov_cross_opacity(x.opacity);
    ui.set_ov_cross_color(color(x.color));
}

/// Reads the page's controls into the settings.
fn from_ui(ui: &AppWindow, c: &mut OverlayConf) {
    c.only_while_gaming = ui.get_ov_only_gaming();
    c.ping_game = ui.get_ov_ping_game();
    c.in_replay = ui.get_ov_in_replay();
    c.corner = CORNERS.get(ui.get_ov_corner() as usize).copied().unwrap_or_default();
    c.offset_x = ui.get_ov_offset_x().round() as i32;
    c.offset_y = ui.get_ov_offset_y().round() as i32;
    c.horizontal = ui.get_ov_horizontal();
    c.scale = ui.get_ov_scale();
    c.font_size = ui.get_ov_font();
    c.bold = ui.get_ov_bold();
    c.outline = ui.get_ov_outline();
    c.show_units = ui.get_ov_units();
    c.background_opacity = ui.get_ov_bg_opacity();
    c.corner_radius = ui.get_ov_radius();
    c.padding = ui.get_ov_padding();
    c.update_ms = UPDATES.get(ui.get_ov_update() as usize).copied().unwrap_or(500);
    ui.set_ov_costs(ModelRc::new(VecModel::from(costs(c.update_ms))));
    let x = &mut c.crosshair;
    x.on = ui.get_ov_cross_on();
    x.style = ui.get_ov_cross_style().clamp(0, 3);
    x.size = ui.get_ov_cross_size();
    x.thickness = ui.get_ov_cross_thick();
    x.gap = ui.get_ov_cross_gap();
    x.outline = ui.get_ov_cross_outline();
    x.opacity = ui.get_ov_cross_opacity();
}

pub fn wire(ui: &AppWindow, conf: Arc<Mutex<OverlayConf>>, saved: Rc<RefCell<Settings>>, store: Rc<dyn Fn()>) {
    to_ui(ui, &conf.lock().unwrap());
    // Saves and shows a change.
    let changed: Rc<dyn Fn(&AppWindow)> = {
        let (conf, saved, store) = (conf.clone(), saved.clone(), store.clone());
        Rc::new(move |ui: &AppWindow| {
            let c = conf.lock().unwrap().clone();
            saved.borrow_mut().overlay_conf = c.clone();
            store();
            to_ui(ui, &c);
            show(ui, &c);
        })
    };
    {
        let (weak, conf, changed) = (ui.as_weak(), conf.clone(), changed.clone());
        ui.on_ov_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            from_ui(&ui, &mut conf.lock().unwrap());
            changed(&ui);
        });
    }
    {
        let (weak, conf, changed) = (ui.as_weak(), conf.clone(), changed.clone());
        ui.on_ov_item_toggled(move |i, on| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(it) = conf.lock().unwrap().items.get_mut(i as usize) {
                it.enabled = on;
            }
            changed(&ui);
        });
    }
    {
        let (weak, conf, changed) = (ui.as_weak(), conf.clone(), changed.clone());
        ui.on_ov_item_reorder(move |from, to| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut c = conf.lock().unwrap();
                let (from, to) = (from as usize, to as usize);
                if from != to && from < c.items.len() && to < c.items.len() {
                    let it = c.items.remove(from);
                    c.items.insert(to, it);
                }
            }
            // New rows, so a renamed row's text box doesn't keep its old place.
            ui.set_ov_items(ModelRc::default());
            changed(&ui);
        });
    }
    {
        let (weak, conf, changed) = (ui.as_weak(), conf.clone(), changed.clone());
        ui.on_ov_item_move(move |i, d| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut c = conf.lock().unwrap();
                let (i, j) = (i as usize, (i + d) as usize);
                if j < c.items.len() && i < c.items.len() {
                    c.items.swap(i, j);
                }
            }
            // New rows, so a renamed row's text box doesn't keep its old place.
            ui.set_ov_items(ModelRc::default());
            changed(&ui);
        });
    }
    {
        let (weak, conf, changed) = (ui.as_weak(), conf.clone(), changed.clone());
        ui.on_ov_color_picked(move |key, k| {
            let Some(ui) = weak.upgrade() else { return };
            let v = SWATCHES.get(k as usize).copied().unwrap_or(0xffffff);
            {
                let mut c = conf.lock().unwrap();
                match key.as_str() {
                    "value" => c.value_color = v,
                    "label" => c.label_color = v,
                    "warn" => c.warn_color = v,
                    "cross" => c.crosshair.color = v,
                    "fps" => c.fps_color = v,
                    _ => c.graph_color = v,
                }
            }
            changed(&ui);
        });
    }
    {
        let (weak, conf, saved, store) = (ui.as_weak(), conf.clone(), saved.clone(), store.clone());
        ui.on_ov_item_label(move |i, text| {
            let Some(ui) = weak.upgrade() else { return };
            let c = {
                let mut c = conf.lock().unwrap();
                if let Some(it) = c.items.get_mut(i as usize) {
                    let t = text.trim();
                    // Empty goes back to the standard name.
                    it.label = if t.is_empty() { crate::overlay::config::default_items().into_iter().find(|d| d.metric == it.metric).map(|d| d.label).unwrap_or_default() } else { t.chars().take(16).collect() };
                }
                c.clone()
            };
            saved.borrow_mut().overlay_conf = c.clone();
            store();
            // Not to_ui: the box being typed in keeps its text.
            show(&ui, &c);
        });
    }
    {
        let (weak, conf, changed) = (ui.as_weak(), conf.clone(), changed.clone());
        ui.on_ov_reset_look(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_ov_tab() == "cross" {
                let on = conf.lock().unwrap().crosshair.on;
                conf.lock().unwrap().crosshair = crate::overlay::config::Crosshair { on, ..Default::default() };
            } else {
                conf.lock().unwrap().reset_look();
            }
            changed(&ui);
        });
    }
    {
        let (weak, conf) = (ui.as_weak(), conf.clone());
        ui.on_ov_tab_picked(move |k| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_ov_tab(k);
            show(&ui, &conf.lock().unwrap());
        });
    }
}

/// Refreshes the list and the preview (every second while the page is open).
pub fn show(ui: &AppWindow, c: &OverlayConf) {
    let fps_note = overlay::frames().and_then(|f| f.unavailable());
    let driver = ui.get_driver_state() == 3;
    let items: Vec<OvItem> = c
        .items
        .iter()
        .map(|it| OvItem {
            name: it.metric.name().into(),
            label: it.label.as_str().into(),
            enabled: it.enabled,
            note: if it.metric.needs_frames() && fps_note.is_some() {
                "Needs PresentMon (see above)".into()
            } else if matches!(it.metric, crate::overlay::config::Metric::CpuTemperature | crate::overlay::config::Metric::CpuPower) && !driver {
                "Needs the sensor driver (Settings, Hardware)".into()
            } else {
                Default::default()
            },
        })
        .collect();
    let model = ui.get_ov_items();
    if model.row_count() == items.len() {
        for (i, it) in items.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&it) {
                model.set_row_data(i, it);
            }
        }
    } else {
        ui.set_ov_items(ModelRc::new(VecModel::from(items)));
    }
    ui.set_ov_fps_note(fps_note.unwrap_or_default().into());
    ui.set_ov_game(overlay::game().unwrap_or_default().into());
    let rows: Vec<OvRow> = overlay::rows(c).into_iter().map(|r| OvRow { label: r.label.into(), value: r.value.into(), color: color(r.color), graph: r.graph.is_some() }).collect();
    ui.set_ov_preview(ModelRc::new(VecModel::from(rows)));
}
