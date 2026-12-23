//! Fan control: what the user asked for each board header, and the safety rules on top of it.
//!
//! Off by default. When on, only headers the user set to "Fixed" or "Curve" are taken over; the
//! rest stay with the board. Rules that always apply:
//! - fans never go below 20 %, pumps never below 60 %;
//! - a curve whose temperature can't be read runs at 100 %;
//! - CPU at 90 °C or graphics card at 85 °C: every controlled header runs at 100 %;
//! - speeds go up at once and come down slowly (5 % a second), so fans don't hunt;
//! - turning control off, closing Revka, a crash or a stuck reading thread hands every header back
//!   to the board.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// The board's own (BIOS) settings.
    #[default]
    Board,
    Fixed,
    Curve,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    #[default]
    Cpu,
    Gpu,
    Board,
    /// The hotter of the CPU and the graphics card.
    Hottest,
}

pub const SOURCES: [(Source, &str); 4] = [
    (Source::Cpu, "CPU temperature"),
    (Source::Gpu, "Graphics card temperature"),
    (Source::Hottest, "Hotter of CPU and graphics card"),
    (Source::Board, "Board temperature"),
];

/// The temperatures of the five curve points, °C.
pub const CURVE_TEMPS: [f32; 5] = [30.0, 45.0, 60.0, 75.0, 90.0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HeaderPlan {
    pub header: String,
    pub mode: Mode,
    pub fixed: u8,
    pub source: Source,
    pub points: [u8; 5],
}

impl HeaderPlan {
    pub fn new(header: &str) -> Self {
        let mut p = HeaderPlan { header: header.into(), mode: Mode::Board, fixed: 50, source: Source::Cpu, points: [0; 5] };
        p.points = preset(Preset::Balanced, is_pump(header));
        if is_pump(header) {
            p.fixed = 100;
        }
        p
    }
}

impl Default for HeaderPlan {
    fn default() -> Self {
        HeaderPlan::new("")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FanControl {
    pub enabled: bool,
    /// The user accepted the warning once.
    pub accepted: bool,
    pub headers: Vec<HeaderPlan>,
}

impl FanControl {
    pub fn plan(&self, header: &str) -> HeaderPlan {
        self.headers.iter().find(|p| p.header == header).cloned().unwrap_or_else(|| HeaderPlan::new(header))
    }

    pub fn plan_mut(&mut self, header: &str) -> &mut HeaderPlan {
        if let Some(i) = self.headers.iter().position(|p| p.header == header) {
            &mut self.headers[i]
        } else {
            self.headers.push(HeaderPlan::new(header));
            self.headers.last_mut().unwrap()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Silent,
    Balanced,
    Performance,
}

pub fn preset(p: Preset, pump: bool) -> [u8; 5] {
    match (p, pump) {
        (Preset::Silent, false) => [20, 25, 35, 60, 90],
        (Preset::Balanced, false) => [25, 35, 50, 75, 100],
        (Preset::Performance, false) => [40, 50, 65, 90, 100],
        (Preset::Silent, true) => [60, 60, 70, 85, 100],
        (Preset::Balanced, true) => [70, 75, 85, 100, 100],
        (Preset::Performance, true) => [100, 100, 100, 100, 100],
    }
}

pub fn is_pump(header: &str) -> bool {
    header.to_ascii_uppercase().contains("PUMP")
}

/// The lowest speed Revka sets on a header.
pub fn floor(header: &str) -> u8 {
    if is_pump(header) {
        60
    } else {
        20
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Temps {
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
    pub board: Option<f32>,
}

impl Temps {
    pub fn of(&self, s: Source) -> Option<f32> {
        match s {
            Source::Cpu => self.cpu,
            Source::Gpu => self.gpu,
            Source::Board => self.board,
            Source::Hottest => match (self.cpu, self.gpu) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            },
        }
    }
}

/// Too hot: every controlled header at full speed. The text says why.
pub fn emergency(t: &Temps) -> Option<String> {
    if let Some(c) = t.cpu.filter(|c| *c >= 90.0) {
        return Some(format!("The CPU is at {c:.0} °C, so every fan Revka controls is at full speed."));
    }
    if let Some(g) = t.gpu.filter(|g| *g >= 85.0) {
        return Some(format!("The graphics card is at {g:.0} °C, so every fan Revka controls is at full speed."));
    }
    None
}

/// The speed a header should run at, or None to leave it with the board.
pub fn decide(plan: &HeaderPlan, t: &Temps, hot: bool) -> Option<(u8, Option<&'static str>)> {
    let floor = floor(&plan.header);
    match plan.mode {
        Mode::Board => None,
        _ if hot => Some((100, Some("Full speed: too hot"))),
        Mode::Fixed => Some((plan.fixed.clamp(floor, 100), None)),
        Mode::Curve => match t.of(plan.source) {
            None => Some((100, Some("Full speed: its temperature can't be read"))),
            Some(temp) => Some((curve(&plan.points, temp).clamp(floor, 100), None)),
        },
    }
}

/// The speed on a curve at a temperature, straight lines between the points.
pub fn curve(points: &[u8; 5], temp: f32) -> u8 {
    if temp <= CURVE_TEMPS[0] {
        return points[0];
    }
    for i in 1..5 {
        if temp <= CURVE_TEMPS[i] {
            let f = (temp - CURVE_TEMPS[i - 1]) / (CURVE_TEMPS[i] - CURVE_TEMPS[i - 1]);
            return (points[i - 1] as f32 + f * (points[i] as f32 - points[i - 1] as f32)).round() as u8;
        }
    }
    points[4]
}

/// Up at once, down by at most 5 % a second.
pub fn smooth(last: Option<u8>, target: u8) -> u8 {
    match last {
        Some(l) if target < l => target.max(l.saturating_sub(5)),
        _ => target,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        let mut p = HeaderPlan::new("CHA_FAN1");
        p.mode = Mode::Curve;
        p.points = [10, 30, 50, 70, 90];
        let t = Temps { cpu: Some(52.5), gpu: None, board: Some(30.0) };
        assert_eq!(decide(&p, &t, false), Some((40, None)));
        // Floor for fans.
        let cold = Temps { cpu: Some(20.0), ..t };
        assert_eq!(decide(&p, &cold, false).unwrap().0, 20);
        // Lost temperature.
        p.source = Source::Gpu;
        assert_eq!(decide(&p, &t, false).unwrap().0, 100);
        // Pump floor.
        let mut pump = HeaderPlan::new("AIO_PUMP");
        pump.mode = Mode::Fixed;
        pump.fixed = 10;
        assert_eq!(decide(&pump, &t, false).unwrap().0, 60);
        // Too hot.
        assert!(emergency(&Temps { cpu: Some(91.0), ..t }).is_some());
        assert_eq!(decide(&pump, &t, true).unwrap().0, 100);
        // Board mode is left alone.
        assert_eq!(decide(&HeaderPlan::new("CPU_FAN"), &t, false), None);
        assert_eq!(smooth(Some(80), 40), 75);
        assert_eq!(smooth(Some(40), 80), 80);
    }
}
