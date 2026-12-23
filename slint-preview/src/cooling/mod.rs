//! The Cooling page: the user's case in 3D, the fans in it and the board header each fan is on.
//! Reading only: nothing here changes a fan's speed.

pub mod model;
pub mod render;

use model::{CaseModel, CoolerKind, CoolingSetup, PlacedFan, RadPlace, Slot, PUMP};
use render::{Anchors, Drawn, FanLook, Palette};
use std::collections::HashMap;

pub struct Cooling {
    pub setup: CoolingSetup,
    case: CaseModel,
    hits: Vec<(String, Vec<[f32; 2]>)>,
    pub selected: Option<String>,
    /// The last size drawn at, in pixels, and the looks drawn, to skip needless redraws.
    drawn_size: (u32, u32),
    drawn_looks: Vec<FanLook>,
    pal: Option<(bool, [u8; 3])>,
    /// The scene, for drawing frames while fans turn.
    scene: Option<Drawn>,
    frame: Option<tiny_skia::Pixmap>,
    pub anchors: Anchors,
}

impl Cooling {
    pub fn new(mut setup: CoolingSetup) -> Self {
        let case = model::case(&setup.case);
        // A case Revka no longer has (the NZXT H9 Elite): the mid tower, keeping the fans whose places it has.
        if case.id != setup.case {
            setup.fans.retain(|f| f.slot == PUMP || case.slots.iter().any(|s| s.id == f.slot));
            setup.other_cases.remove(&setup.case);
            setup.case = case.id.to_string();
        }
        // Setups from before the cooler choice: a pump on the AIO header means an AIO.
        if setup.cooler.is_none() {
            // The view turned the other way up before: start from this case's own view.
            setup.yaw = case.view.0;
            setup.pitch = case.view.1;
            let pump = setup.fans.iter().find(|f| f.slot == PUMP);
            setup.cooler = Some(if pump.and_then(|f| f.header.as_deref()).is_some_and(|h| h.to_uppercase().contains("PUMP")) { CoolerKind::Aio } else { CoolerKind::Air });
        }
        Self { setup, case, hits: Vec::new(), selected: None, drawn_size: (0, 0), drawn_looks: Vec::new(), pal: None, scene: None, frame: None, anchors: Anchors::default() }
    }

    fn dirty(&mut self) {
        self.drawn_size = (0, 0);
    }

    /// The fan places with the cooler applied (an AIO's radiator fans, the air cooler's own fan).
    pub fn slots(&self) -> Vec<Slot> {
        let (mut slots, _) = model::layout(&self.case, &self.setup);
        if self.case.tower().is_some() && self.cooler() == CoolerKind::Air {
            let s = self.case.socket();
            slots.push(Slot { id: PUMP.into(), name: "CPU cooler fan".into(), center: [s[0] - 99.0, s[1], s[2] - 27.0 - 13.0], axis: model::Axis::Z, size: 120.0, style: model::FanStyle::Axial });
        }
        slots
    }

    pub fn cooler(&self) -> CoolerKind {
        self.setup.cooler.unwrap_or_default()
    }

    /// Whether the case has a CPU cooler to choose (towers).
    pub fn has_cooler_choice(&self) -> bool {
        self.case.tower().is_some()
    }

    pub fn set_cooler(&mut self, kind: CoolerKind) {
        if self.cooler() == kind {
            return;
        }
        self.setup.cooler = Some(kind);
        // The cooler's fan or pump keeps its place; its usual header follows unless chosen.
        if let Some(f) = self.setup.fans.iter_mut().find(|f| f.slot == PUMP) {
            if matches!(f.header.as_deref(), Some("AIO_PUMP") | Some("CPU_FAN") | None) {
                f.header = Some(if kind == CoolerKind::Aio { "AIO_PUMP" } else { "CPU_FAN" }.into());
            }
        }
        self.dirty();
    }

    pub fn set_radiator(&mut self, place: RadPlace, size: u32) {
        self.setup.radiator = place;
        self.setup.radiator_size = size;
        self.dirty();
    }

    pub fn case(&self) -> &CaseModel {
        &self.case
    }

    pub fn set_case(&mut self, id: &str) {
        let new = model::case(id);
        if new.id == self.case.id {
            return;
        }
        // Each case keeps its own fans: put this one's away and bring back the new one's, if it
        // was set up before. A case never set up starts with just the pump.
        let old_fans = std::mem::take(&mut self.setup.fans);
        let pump: Vec<PlacedFan> = if new.tower().is_some() { old_fans.iter().filter(|f| f.slot == PUMP).cloned().collect() } else { Vec::new() };
        self.setup.other_cases.insert(self.case.id.to_string(), old_fans);
        self.setup.fans = self.setup.other_cases.remove(new.id).unwrap_or(pump);
        self.case = new;
        self.setup.case = self.case.id.to_string();
        self.setup.yaw = self.case.view.0;
        self.setup.pitch = self.case.view.1;
        self.selected = None;
        self.drawn_size = (0, 0);
    }

    pub fn turn(&mut self, dx: f32, dy: f32) {
        self.setup.yaw = (self.setup.yaw + dx * 0.01) % std::f32::consts::TAU;
        self.setup.pitch = (self.setup.pitch + dy * 0.01).clamp(-1.3, 1.3);
        self.drawn_size = (0, 0);
    }

    pub fn reset_view(&mut self) {
        self.setup.yaw = self.case.view.0;
        self.setup.pitch = self.case.view.1;
        self.drawn_size = (0, 0);
    }

    pub fn fan(&self, slot: &str) -> Option<&PlacedFan> {
        self.setup.fans.iter().find(|f| f.slot == slot)
    }

    pub fn slot_name(&self, slot: &str) -> String {
        if slot == PUMP {
            return if self.cooler() == CoolerKind::Aio { "CPU cooler pump" } else { "CPU cooler fan" }.into();
        }
        self.slots().iter().find(|s| s.id == slot).map_or_else(|| slot.to_string(), |s| s.name.clone())
    }

    /// Selects the slot under a point (pixels), or nothing.
    pub fn click(&mut self, x: f32, y: f32) {
        let hit = self.hits.iter().find(|(_, o)| render::inside([x, y], o)).map(|(id, _)| id.clone());
        self.selected = if hit == self.selected { None } else { hit };
        self.drawn_size = (0, 0);
    }

    pub fn add_fan(&mut self) {
        if let Some(s) = self.selected.clone() {
            if self.fan(&s).is_none() {
                // A pump is usually on the board's pump header, a CPU cooler's fan on CPU_FAN.
                let header = (s == PUMP).then(|| if self.cooler() == CoolerKind::Aio { "AIO_PUMP" } else { "CPU_FAN" }.to_string());
                self.setup.fans.push(PlacedFan { slot: s, header });
                self.drawn_size = (0, 0);
            }
        }
    }

    pub fn remove_fan(&mut self) {
        if let Some(s) = &self.selected {
            self.setup.fans.retain(|f| &f.slot != s);
            self.drawn_size = (0, 0);
        }
    }

    /// Puts a fan in every empty place of the case.
    pub fn fill(&mut self) {
        for s in self.slots() {
            if !self.setup.fans.iter().any(|f| f.slot == s.id) {
                self.setup.fans.push(PlacedFan { slot: s.id.clone(), header: None });
            }
        }
        self.drawn_size = (0, 0);
    }

    pub fn set_header(&mut self, header: Option<String>) {
        if let Some(s) = self.selected.clone() {
            if let Some(f) = self.setup.fans.iter_mut().find(|f| f.slot == s) {
                f.header = header;
                self.drawn_size = (0, 0);
            }
        }
    }

    fn look(&self, slot: &str, rpm: &HashMap<String, Option<f32>>) -> FanLook {
        match self.fan(slot) {
            None => FanLook::Empty,
            Some(PlacedFan { header: None, .. }) => FanLook::Unlinked,
            Some(PlacedFan { header: Some(h), .. }) => match rpm.get(h) {
                Some(Some(v)) if *v > 0.0 => FanLook::Spinning(*v),
                Some(Some(_)) => FanLook::Stopped,
                _ => FanLook::Unlinked,
            },
        }
    }

    /// Draws the case when anything changed; None when the picture on screen is still right.
    pub fn render(&mut self, width: u32, height: u32, scale: f32, dark: bool, accent: [u8; 3], rpm: &HashMap<String, Option<f32>>) -> Option<slint::Image> {
        if width < 8 || height < 8 {
            return None;
        }
        let slots = self.slots();
        let mut ids: Vec<String> = slots.iter().map(|s| s.id.clone()).collect();
        if !ids.iter().any(|i| i == PUMP) {
            ids.push(PUMP.into());
        }
        // Speeds rounded so small changes don't redraw the scene.
        let looks: Vec<FanLook> = ids
            .iter()
            .map(|id| match self.look(id, rpm) {
                FanLook::Spinning(v) => FanLook::Spinning((v / 200.0).round() * 200.0),
                l => l,
            })
            .collect();
        if self.drawn_size == (width, height) && self.drawn_looks == looks && self.pal == Some((dark, accent)) {
            return None;
        }
        let map: HashMap<&str, FanLook> = ids.iter().map(|s| s.as_str()).zip(looks.iter().copied()).collect();
        let look = |s: &str| map.get(s).copied().unwrap_or(FanLook::Empty);
        let (_, radiator) = model::layout(&self.case, &self.setup);
        let slots: Vec<Slot> = slots.into_iter().collect();
        let drawn = render::draw(&self.case, &self.setup, &slots, radiator.as_ref(), &look, self.selected.as_deref(), width, height, scale, Palette { dark, accent })?;
        self.hits = drawn.hits.clone();
        self.anchors = drawn.anchors;
        self.drawn_size = (width, height);
        self.drawn_looks = looks;
        self.pal = Some((dark, accent));
        let mut frame = drawn.pixmap.clone();
        let mut drawn = drawn;
        drawn.frame(0.0, &mut frame);
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(frame.data(), width, height);
        self.scene = Some(drawn);
        self.frame = Some(frame);
        Some(slint::Image::from_rgba8_premultiplied(buf))
    }

    /// Whether frames are worth drawing (some fan turns).
    pub fn moving(&self) -> bool {
        self.scene.as_ref().is_some_and(|s| s.moving())
    }

    /// The next frame of the turning fans, `dt` seconds on.
    pub fn frame(&mut self, dt: f32) -> Option<slint::Image> {
        let scene = self.scene.as_mut()?;
        if !scene.moving() {
            return None;
        }
        let frame = self.frame.as_mut()?;
        scene.frame(dt, frame);
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(frame.data(), frame.width(), frame.height());
        Some(slint::Image::from_rgba8_premultiplied(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_case_keeps_its_fans() {
        let mut c = Cooling::new(CoolingSetup::default());
        c.setup.fans = vec![PlacedFan { slot: "top1".into(), header: Some("CHA_FAN3".into()) }, PlacedFan { slot: PUMP.into(), header: Some("AIO_PUMP".into()) }];
        c.set_case("full");
        assert_eq!(c.setup.fans.len(), 1, "only the pump comes along to a new case");
        c.set_case("mid");
        assert_eq!(c.setup.fans.len(), 2);
        assert_eq!(c.setup.fans[0].header.as_deref(), Some("CHA_FAN3"));
    }
}
