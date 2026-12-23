//! Cases and fan slots for the Cooling page. Sizes are in millimetres: x runs left to right seen
//! from the front, y from the floor up, z from the front to the back.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    X,
    Y,
    Z,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FanStyle {
    /// An ordinary case fan (axial).
    Axial,
    /// A laptop or mini PC blower.
    Blower,
}

#[derive(Clone, Debug)]
pub struct Slot {
    pub id: String,
    pub name: String,
    pub center: [f32; 3],
    /// The fan faces along this axis.
    pub axis: Axis,
    pub size: f32,
    pub style: FanStyle,
}

/// Where the board sits in a tower: on the right-hand wall, components towards the glass.
#[derive(Clone, Copy, Debug)]
pub struct TowerBoard {
    pub wall_x: f32,
    pub bottom: f32,
    pub front: f32,
    pub height: f32,
    pub depth: f32,
}

#[derive(Clone, Copy, Debug)]
pub enum Form {
    Tower { board: TowerBoard, shroud: Option<f32> },
    /// A laptop seen with a see-through keyboard deck, the lid open behind it.
    Laptop,
    /// A small box PC with a see-through lid.
    MiniPc,
}

#[derive(Clone, Debug)]
pub struct CaseModel {
    pub id: &'static str,
    pub name: &'static str,
    pub size: [f32; 3],
    pub form: Form,
    pub slots: Vec<Slot>,
    /// The view it opens with (yaw, pitch).
    pub view: (f32, f32),
}

impl CaseModel {
    pub fn tower(&self) -> Option<TowerBoard> {
        match self.form {
            Form::Tower { board, .. } => Some(board),
            _ => None,
        }
    }

    /// Where the CPU sits (the centre of the socket, on the board's surface).
    pub fn socket(&self) -> [f32; 3] {
        let [w, _, d] = self.size;
        match self.form {
            Form::Tower { board: b, .. } => [b.wall_x - 3.0, b.bottom + b.height - 85.0, b.front + b.depth * 0.5],
            Form::Laptop => [w * 0.42, 6.0, d * 0.62],
            Form::MiniPc => [w * 0.5, 9.0, d * 0.48],
        }
    }
}

/// The slot id of the CPU cooler's fan or pump, on the CPU block.
pub const PUMP: &str = "pump";

/// One fan the user put in a slot, and the board header it's plugged into.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PlacedFan {
    pub slot: String,
    pub header: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum CoolerKind {
    #[default]
    Air,
    Aio,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum RadPlace {
    #[default]
    Top,
    Front,
    Rear,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct CoolingSetup {
    pub case: String,
    pub fans: Vec<PlacedFan>,
    /// The fans of the other cases the user set up, so switching back brings them back.
    pub other_cases: std::collections::BTreeMap<String, Vec<PlacedFan>>,
    pub yaw: f32,
    pub pitch: f32,
    /// None on setups saved before the choice existed (worked out from the fans).
    pub cooler: Option<CoolerKind>,
    pub radiator: RadPlace,
    /// 120, 140, 240, 280 or 360.
    pub radiator_size: u32,
}

impl Default for CoolingSetup {
    fn default() -> Self {
        Self { case: "mid".into(), fans: Vec::new(), other_cases: Default::default(), yaw: DEFAULT_YAW, pitch: DEFAULT_PITCH, cooler: None, radiator: RadPlace::Top, radiator_size: 360 }
    }
}

pub const DEFAULT_YAW: f32 = 0.62;
pub const DEFAULT_PITCH: f32 = 0.32;

pub const CASES: [(&str, &str); 6] = [
    ("mid", "Mid tower (ATX)"),
    ("full", "Full tower"),
    ("matx", "Micro-ATX tower"),
    ("itx", "Mini-ITX"),
    ("laptop", "Laptop"),
    ("mini", "Mini PC"),
];

pub const RAD_SIZES: [u32; 5] = [120, 140, 240, 280, 360];

fn row(prefix: &str, name: &str, axis: Axis, size: f32, centers: &[[f32; 3]]) -> Vec<Slot> {
    centers
        .iter()
        .enumerate()
        .map(|(i, c)| Slot {
            id: format!("{prefix}{}", i + 1),
            name: if centers.len() > 1 { format!("{name} {}", i + 1) } else { name.to_string() },
            center: *c,
            axis,
            size,
            style: FanStyle::Axial,
        })
        .collect()
}

pub fn case(id: &str) -> CaseModel {
    let tower_view = (DEFAULT_YAW, DEFAULT_PITCH);
    match id {
        "full" => {
            let (w, h, d) = (240.0, 560.0, 540.0);
            let mut slots = row("front", "Front", Axis::Z, 140.0, &[[120.0, 160.0, 18.0], [120.0, 300.0, 18.0], [120.0, 440.0, 18.0]]);
            slots.extend(row("top", "Top", Axis::Y, 140.0, &[[105.0, h - 18.0, 120.0], [105.0, h - 18.0, 260.0], [105.0, h - 18.0, 400.0]]));
            slots.extend(row("bottom", "Bottom", Axis::Y, 140.0, &[[105.0, 18.0, 140.0], [105.0, 18.0, 285.0], [105.0, 18.0, 430.0]]));
            slots.extend(row("rear", "Rear", Axis::Z, 140.0, &[[105.0, h - 120.0, d - 15.0]]));
            let board = TowerBoard { wall_x: w - 25.0, bottom: 200.0, front: 240.0, height: 305.0, depth: 244.0 };
            CaseModel { id: "full", name: "Full tower", size: [w, h, d], form: Form::Tower { board, shroud: None }, slots, view: tower_view }
        }
        "matx" => {
            let (w, h, d) = (210.0, 400.0, 380.0);
            let mut slots = row("front", "Front", Axis::Z, 120.0, &[[105.0, 150.0, 18.0], [105.0, 275.0, 18.0]]);
            slots.extend(row("top", "Top", Axis::Y, 120.0, &[[95.0, h - 18.0, 120.0], [95.0, h - 18.0, 245.0]]));
            slots.extend(row("rear", "Rear", Axis::Z, 120.0, &[[95.0, h - 95.0, d - 15.0]]));
            let board = TowerBoard { wall_x: w - 25.0, bottom: 120.0, front: 120.0, height: 244.0, depth: 244.0 };
            CaseModel { id: "matx", name: "Micro-ATX tower", size: [w, h, d], form: Form::Tower { board, shroud: Some(85.0) }, slots, view: tower_view }
        }
        "itx" => {
            let (w, h, d) = (180.0, 300.0, 330.0);
            let mut slots = row("front", "Front", Axis::Z, 140.0, &[[90.0, 150.0, 15.0]]);
            slots.extend(row("rear", "Rear", Axis::Z, 92.0, &[[85.0, h - 75.0, d - 12.0]]));
            let board = TowerBoard { wall_x: w - 20.0, bottom: 105.0, front: 145.0, height: 170.0, depth: 170.0 };
            CaseModel { id: "itx", name: "Mini-ITX", size: [w, h, d], form: Form::Tower { board, shroud: None }, slots, view: tower_view }
        }
        "laptop" => {
            // A 15.6-inch gaming laptop: 356 × 22 × 250 mm, two blowers at the back corners.
            let (w, h, d) = (356.0, 22.0, 250.0);
            let mut slots = vec![
                Slot { id: "fan1".into(), name: "Left fan".into(), center: [62.0, 12.0, d - 52.0], axis: Axis::Y, size: 78.0, style: FanStyle::Blower },
                Slot { id: "fan2".into(), name: "Right fan".into(), center: [w - 62.0, 12.0, d - 52.0], axis: Axis::Y, size: 78.0, style: FanStyle::Blower },
            ];
            slots.shrink_to_fit();
            CaseModel { id: "laptop", name: "Laptop", size: [w, h, d], form: Form::Laptop, slots, view: (0.35, 0.72) }
        }
        "mini" => {
            // A mini PC like the home lab's: a 128 mm square box, one blower over the CPU.
            let (w, h, d) = (128.0, 46.0, 128.0);
            let slots = vec![Slot { id: "fan1".into(), name: "CPU fan".into(), center: [w * 0.5, 33.0, d * 0.46], axis: Axis::Y, size: 66.0, style: FanStyle::Blower }];
            CaseModel { id: "mini", name: "Mini PC", size: [w, h, d], form: Form::MiniPc, slots, view: (0.55, 0.62) }
        }
        // Mid tower (ATX), also for anything unknown.
        _ => {
            let (w, h, d) = (230.0, 480.0, 450.0);
            let mut slots = row("front", "Front", Axis::Z, 120.0, &[[110.0, 140.0, 18.0], [110.0, 265.0, 18.0], [110.0, 390.0, 18.0]]);
            slots.extend(row("top", "Top", Axis::Y, 120.0, &[[100.0, h - 18.0, 95.0], [100.0, h - 18.0, 220.0], [100.0, h - 18.0, 345.0]]));
            slots.extend(row("rear", "Rear", Axis::Z, 120.0, &[[100.0, h - 110.0, d - 15.0]]));
            let board = TowerBoard { wall_x: w - 25.0, bottom: 150.0, front: 170.0, height: 305.0, depth: 244.0 };
            CaseModel { id: "mid", name: "Mid tower (ATX)", size: [w, h, d], form: Form::Tower { board, shroud: Some(90.0) }, slots, view: tower_view }
        }
    }
}

/// An AIO's radiator: its box and the fans on it.
#[derive(Clone, Debug)]
pub struct Radiator {
    pub min: [f32; 3],
    pub max: [f32; 3],
    /// The end with the tubes.
    pub inlet: [f32; 3],
    /// Across the radiator (for spreading the two tubes).
    pub across: [f32; 3],
}

/// The case's fan places with the cooler's choice applied: an AIO's radiator takes over the fan
/// places where it sits (as many fans as the radiator has, at its fan size).
pub fn layout(case: &CaseModel, setup: &CoolingSetup) -> (Vec<Slot>, Option<Radiator>) {
    let mut slots = case.slots.clone();
    if case.tower().is_none() || setup.cooler != Some(CoolerKind::Aio) {
        return (slots, None);
    }
    let size = setup.radiator_size;
    let fan = if size % 140 == 0 { 140.0 } else { 120.0 };
    let n = (size as f32 / fan).round().max(1.0) as usize;
    let prefix = match setup.radiator {
        RadPlace::Top => "top",
        RadPlace::Front => "front",
        RadPlace::Rear => "rear",
    };
    let row: Vec<Slot> = slots.iter().filter(|s| s.id.starts_with(prefix)).cloned().collect();
    let Some(first) = row.first().cloned() else { return (slots, None) };
    slots.retain(|s| !s.id.starts_with(prefix));
    let name = match setup.radiator {
        RadPlace::Top => "Top",
        RadPlace::Front => "Front",
        RadPlace::Rear => "Rear",
    };
    let [cx, cy, cz] = first.center;
    let half = fan / 2.0;
    let mut centers = Vec::new();
    let (min, max, inlet, across);
    match setup.radiator {
        RadPlace::Top => {
            // Fans along z from the first place, under the roof; the radiator below them.
            let start = cz - first.size / 2.0;
            for i in 0..n {
                centers.push([cx, cy, start + half + i as f32 * fan]);
            }
            let (y1, y0) = (cy - 13.0, cy - 13.0 - 27.0);
            min = [cx - half, y0, start - 15.0];
            max = [cx + half, y1, start + n as f32 * fan + 20.0];
            inlet = [cx, (y0 + y1) / 2.0, start - 8.0];
            across = [1.0, 0.0, 0.0];
        }
        RadPlace::Front => {
            // Fans up the front from the first place; the radiator behind them.
            let start = cy - first.size / 2.0;
            for i in 0..n {
                centers.push([cx, start + half + i as f32 * fan, cz]);
            }
            let (z0, z1) = (cz + 13.0, cz + 13.0 + 27.0);
            min = [cx - half, start - 15.0, z0];
            max = [cx + half, start + n as f32 * fan + 20.0, z1];
            inlet = [cx, start + n as f32 * fan + 12.0, (z0 + z1) / 2.0];
            across = [1.0, 0.0, 0.0];
        }
        RadPlace::Rear => {
            // Fans down the back from the rear place; the radiator in front of them.
            let top = cy + first.size / 2.0;
            for i in 0..n {
                centers.push([cx, top - half - i as f32 * fan, cz]);
            }
            let (z1, z0) = (cz - 13.0, cz - 13.0 - 27.0);
            min = [cx - half, top - n as f32 * fan - 20.0, z0];
            max = [cx + half, top + 15.0, z1];
            inlet = [cx, top + 8.0, (z0 + z1) / 2.0];
            across = [1.0, 0.0, 0.0];
        }
    }
    for (i, c) in centers.into_iter().enumerate() {
        slots.push(Slot {
            id: format!("{prefix}{}", i + 1),
            name: if n > 1 { format!("{name} radiator fan {}", i + 1) } else { format!("{name} radiator fan") },
            center: c,
            axis: first.axis,
            size: fan,
            style: FanStyle::Axial,
        });
    }
    (slots, Some(Radiator { min, max, inlet, across }))
}
