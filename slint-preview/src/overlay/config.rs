//! What the overlay shows and how it looks. Saved with the other settings.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "camelCase")]
pub enum Metric {
    Fps,
    FrameTime,
    OnePercentLow,
    PointOnePercentLow,
    FrameTimeGraph,
    LongestFrame,
    Api,
    GpuLoad,
    GpuTemperature,
    Vram,
    CpuLoad,
    CpuTemperature,
    CpuPower,
    RamUsed,
    RamPercent,
    Ping,
    PacketLoss,
    GameName,
    Clock,
}

impl Metric {
    pub fn name(self) -> &'static str {
        match self {
            Metric::Fps => "Frames per second",
            Metric::FrameTime => "Frame time",
            Metric::OnePercentLow => "1% low FPS",
            Metric::PointOnePercentLow => "0.1% low FPS",
            Metric::FrameTimeGraph => "Frame time graph",
            Metric::LongestFrame => "Longest frame",
            Metric::Api => "Graphics API",
            Metric::GpuLoad => "Graphics card load",
            Metric::GpuTemperature => "Graphics card temperature",
            Metric::Vram => "Video memory",
            Metric::CpuLoad => "CPU load",
            Metric::CpuTemperature => "CPU temperature",
            Metric::CpuPower => "CPU power",
            Metric::RamUsed => "RAM in use",
            Metric::RamPercent => "RAM in use (%)",
            Metric::Ping => "Ping",
            Metric::PacketLoss => "Packet loss",
            Metric::GameName => "Game name",
            Metric::Clock => "Time of day",
        }
    }

    /// Readings from frames need PresentMon.
    pub fn needs_frames(self) -> bool {
        matches!(self, Metric::Fps | Metric::FrameTime | Metric::OnePercentLow | Metric::PointOnePercentLow | Metric::FrameTimeGraph | Metric::LongestFrame | Metric::Api)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Item {
    pub metric: Metric,
    pub enabled: bool,
    pub label: String,
    /// Shown in the warning colour above this.
    pub warn_above: Option<f32>,
    /// Its own value colour (0xRRGGBB), or the overlay's.
    pub color: Option<u32>,
}

impl Default for Item {
    fn default() -> Self {
        Item { metric: Metric::Fps, enabled: true, label: String::new(), warn_above: None, color: None }
    }
}

fn item(metric: Metric, label: &str, enabled: bool, warn: Option<f32>, color: Option<u32>) -> Item {
    Item { metric, enabled, label: label.into(), warn_above: warn, color }
}

pub fn default_items() -> Vec<Item> {
    use Metric::*;
    vec![
        item(Fps, "FPS", true, None, Some(0x4ADE80)),
        item(FrameTime, "Frame", true, None, None),
        item(OnePercentLow, "1% low", true, None, None),
        item(PointOnePercentLow, "0.1% low", false, None, None),
        item(FrameTimeGraph, "", true, None, None),
        item(GpuLoad, "GPU", true, None, None),
        item(GpuTemperature, "GPU temp", true, Some(85.0), None),
        item(Vram, "VRAM", true, None, None),
        item(CpuLoad, "CPU", true, None, None),
        item(CpuTemperature, "CPU temp", true, Some(90.0), None),
        item(CpuPower, "CPU power", false, None, None),
        item(RamUsed, "RAM", true, None, None),
        item(RamPercent, "RAM %", false, Some(90.0), None),
        item(LongestFrame, "Longest", false, None, None),
        item(Api, "API", false, None, None),
        item(Ping, "Ping", false, Some(100.0), None),
        item(PacketLoss, "Loss", false, Some(2.0), None),
        item(GameName, "", false, None, None),
        item(Clock, "Time", false, None, None),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    TopCenter,
    BottomCenter,
}

/// A crosshair in the middle of the screen while a full-screen game is in front.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Crosshair {
    pub on: bool,
    /// 0 cross, 1 dot, 2 circle, 3 cross with a dot.
    pub style: i32,
    pub color: u32,
    /// Arm length (or circle radius), in points.
    pub size: f32,
    pub thickness: f32,
    /// Space left empty in the middle of a cross.
    pub gap: f32,
    pub outline: bool,
    pub opacity: f32,
}

impl Default for Crosshair {
    fn default() -> Self {
        Crosshair { on: false, style: 0, color: 0x4ADE80, size: 8.0, thickness: 2.0, gap: 3.0, outline: true, opacity: 1.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayConf {
    pub only_while_gaming: bool,
    pub corner: Corner,
    pub offset_x: i32,
    pub offset_y: i32,
    pub horizontal: bool,
    pub scale: f32,
    pub font_size: f32,
    pub bold: bool,
    pub outline: bool,
    pub show_units: bool,
    pub label_color: u32,
    pub value_color: u32,
    pub warn_color: u32,
    pub graph_color: u32,
    pub fps_color: u32,
    pub background: u32,
    pub background_opacity: f32,
    pub corner_radius: f32,
    pub padding: f32,
    pub update_ms: u32,
    pub ping_host: String,
    /// While a game is played, ping its server instead of ping_host.
    pub ping_game: bool,
    /// Drawn into replay clips too (while it shows over the game).
    pub in_replay: bool,
    pub items: Vec<Item>,
    pub crosshair: Crosshair,
}

impl Default for OverlayConf {
    fn default() -> Self {
        OverlayConf {
            only_while_gaming: false,
            corner: Corner::TopLeft,
            offset_x: 16,
            offset_y: 16,
            horizontal: false,
            scale: 1.0,
            font_size: 15.0,
            bold: true,
            outline: true,
            show_units: true,
            label_color: 0xB8C0CC,
            value_color: 0xFFFFFF,
            warn_color: 0xF59E0B,
            graph_color: 0xC6F135,
            fps_color: 0x4ADE80,
            background: 0x07080A,
            background_opacity: 0.55,
            corner_radius: 8.0,
            padding: 10.0,
            update_ms: 500,
            ping_host: "1.1.1.1".into(),
            ping_game: true,
            in_replay: true,
            items: default_items(),
            crosshair: Crosshair::default(),
        }
    }
}

impl OverlayConf {
    /// Adds metrics a newer version knows to a saved list.
    pub fn complete(&mut self) {
        for d in default_items() {
            if !self.items.iter().any(|i| i.metric == d.metric) {
                let mut d = d;
                d.enabled = false;
                self.items.push(d);
            }
        }
    }

    pub fn reset_look(&mut self) {
        let d = OverlayConf::default();
        self.font_size = d.font_size;
        self.bold = d.bold;
        self.outline = d.outline;
        self.show_units = d.show_units;
        self.label_color = d.label_color;
        self.value_color = d.value_color;
        self.warn_color = d.warn_color;
        self.graph_color = d.graph_color;
        self.fps_color = d.fps_color;
        self.background = d.background;
        self.background_opacity = d.background_opacity;
        self.corner_radius = d.corner_radius;
        self.padding = d.padding;
        self.scale = d.scale;
    }
}
