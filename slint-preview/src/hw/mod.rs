//! The sensor service: everything Revka reads from the hardware, with where each reading comes from.
//!
//! Only what is on screen is read. Home and the overlay need the CPU package temperature, which is
//! one register; the per-core temperatures and the board's fans are read only while the Sensors list
//! (or, later, the Cooling page) is open.

pub mod control;
pub mod cpu;
mod demo;
pub mod drives;
pub mod memory;
pub mod pawnio;
pub mod superio;

use crate::sensors::Stats;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// True while a page that shows every reading is open (the Sensors list, the Cooling page).
pub static WANT_ALL: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Driver {
    #[default]
    Checking,
    /// PawnIO isn't installed.
    Missing,
    /// Installed, but Revka isn't running as administrator.
    NeedsAdmin,
    /// Installed and open.
    Ready,
    /// Installed and Revka is admin, but the driver didn't answer (an old version, or blocked).
    Failed,
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub group: String,
    pub name: String,
    pub value: String,
    pub source: String,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub driver: Driver,
    pub driver_version: Option<String>,
    pub cpu_c: Option<f32>,
    pub cpu_w: Option<f32>,
    pub board_chip: Option<String>,
    pub rows: Vec<Row>,
    /// The board's fan headers and their speed (RPM), when the fan chip is read.
    pub fans: Vec<(String, Option<f32>)>,
    /// Each header's duty now (0–100 %) and whether Revka is setting it, with a note when a
    /// safety rule is in charge.
    pub duty: Vec<HeaderDuty>,
    /// A safety rule acting on every controlled fan (too hot).
    pub alert: Option<String>,
    pub gpu_c: Option<f32>,
    pub board_c: Option<f32>,
    /// The hottest memory stick, when the sticks have sensors.
    pub ram_c: Option<f32>,
    /// When the reading thread made this, for the freeze check.
    pub at: Option<Instant>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeaderDuty {
    pub header: String,
    pub percent: Option<f32>,
    pub controlled: bool,
    pub note: Option<String>,
}

/// Set when Revka closes: the reading thread stops controlling and gives the fans back.
pub static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Gives every fan back to the board before Revka closes.
pub fn shutdown() {
    SHUTDOWN.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(150));
    superio::emergency_restore();
}

/// The board's fan chip, or a pretend one for trying the Cooling page without a fan chip
/// (start Gamekit with GAMEKIT_DEMO_FANS=1).
enum Board {
    Real(superio::SuperIo),
    Demo(demo::Demo),
}

impl Board {
    fn chip(&self) -> String {
        match self {
            Board::Real(b) => b.chip.clone(),
            Board::Demo(_) => "demo".into(),
        }
    }
    fn read(&mut self) -> Option<superio::BoardReading> {
        match self {
            Board::Real(b) => b.read(),
            Board::Demo(d) => Some(d.read()),
        }
    }
    fn labels(&self) -> Vec<String> {
        match self {
            Board::Real(b) => b.labels().to_vec(),
            Board::Demo(d) => d.labels.clone(),
        }
    }
    fn duty(&self, i: usize) -> Option<f32> {
        match self {
            Board::Real(b) => b.duty(i),
            Board::Demo(d) => d.duty.get(i).copied(),
        }
    }
    fn set(&mut self, i: usize, p: u8) -> bool {
        match self {
            Board::Real(b) => b.set(i, p),
            Board::Demo(d) => d.set(i, p),
        }
    }
    fn restore(&mut self, i: usize) {
        match self {
            Board::Real(b) => b.restore(i),
            Board::Demo(d) => d.restore(i),
        }
    }
    fn taken(&self, i: usize) -> bool {
        match self {
            Board::Real(b) => b.taken(i),
            Board::Demo(d) => d.taken[i],
        }
    }
}

pub struct Hw {
    driver: Driver,
    version: Option<String>,
    cpu: Option<cpu::Cpu>,
    board: Option<Board>,
    board_name: String,
    last_try: Option<Instant>,
    /// The last speed set on each header, for slowing down gently.
    last_set: Vec<Option<u8>>,
    /// The graphics are built into the processor (no temperature of their own: they share the CPU's).
    pub igpu: bool,
    ram: Option<memory::Ram>,
    ram_tried: bool,
    drives: Vec<drives::Drive>,
    drives_at: Option<Instant>,
}

/// Graphics built into the processor, from the name Windows gives them.
pub fn integrated(gpu: &str) -> bool {
    let g = gpu.to_lowercase();
    if g.contains("intel") {
        // Intel Arc A-series and B-series cards are separate cards; "Arc Graphics" is built in.
        return !(g.contains("arc(tm) a") || g.contains("arc a") || g.contains("arc(tm) b") || g.contains("arc b"));
    }
    if g.contains("radeon") {
        // "Radeon Graphics", "Radeon 780M", "Radeon 890M", "Radeon Vega 8"…
        return g.contains("radeon(tm) graphics") || g.contains("radeon graphics") || g.contains("vega") || g.split_whitespace().any(|w| w.len() >= 4 && w.ends_with('m') && w[..w.len() - 1].chars().all(|c| c.is_ascii_digit()));
    }
    false
}

impl Hw {
    pub fn new() -> Self {
        let (maker, model) = crate::system::board();
        let mut hw = Hw { driver: Driver::Checking, version: None, cpu: None, board: None, board_name: format!("{maker} {model}").trim().to_string(), last_try: None, last_set: Vec::new(), igpu: false, ram: None, ram_tried: false, drives: Vec::new(), drives_at: None };
        hw.connect();
        hw
    }

    /// Opens the driver. Tried again every 15 seconds while it isn't there, so installing it
    /// while Revka runs works without a restart.
    fn connect(&mut self) {
        self.last_try = Some(Instant::now());
        let demo = std::env::var("GAMEKIT_DEMO_FANS").is_ok_and(|v| v == "1");
        self.version = pawnio::installed_version();
        if self.version.is_none() {
            self.driver = Driver::Missing;
        } else if !crate::system::is_admin() {
            self.driver = Driver::NeedsAdmin;
        } else {
            self.cpu = cpu::Cpu::open();
            self.board = superio::SuperIo::open(&self.board_name).map(Board::Real);
            self.driver = if self.cpu.is_some() || self.board.is_some() { Driver::Ready } else { Driver::Failed };
        }
        if demo && self.board.is_none() {
            self.board = Some(Board::Demo(demo::Demo::new()));
            if self.driver != Driver::Ready {
                self.driver = Driver::Ready;
                self.version = Some("demo".into());
            }
        }
    }

    pub fn read(&mut self, stats: &Stats, plan: &control::FanControl) -> Snapshot {
        if self.driver != Driver::Ready && self.last_try.map_or(true, |t| t.elapsed() > Duration::from_secs(15)) {
            self.connect();
        }
        let all = WANT_ALL.load(Ordering::Relaxed);
        let controlling = plan.enabled && !SHUTDOWN.load(Ordering::Relaxed);
        let mut snap = Snapshot { driver: self.driver, driver_version: self.version.clone(), board_chip: self.board.as_ref().map(|b| b.chip()), at: Some(Instant::now()), ..Default::default() };
        snap.gpu_c = stats.gpu_temp.map(|t| t as f32);
        let mut rows = Vec::new();
        let mut fans = Vec::new();
        let mut row = |group: &str, name: &str, value: String, source: &str| rows.push(Row { group: group.into(), name: name.into(), value, source: source.into() });
        let deg = |v: Option<f32>| v.map_or("—".to_string(), |v| format!("{v:.0} °C"));

        // CPU
        if let Some(c) = self.cpu.as_mut() {
            let r = c.read(all);
            snap.cpu_c = r.package_c;
            snap.cpu_w = r.package_w;
            let src = match c.vendor() {
                cpu::Vendor::Intel => "PawnIO driver · Intel MSR",
                _ => "PawnIO driver · AMD SMN",
            };
            if all {
                row("CPU", "Package temperature", deg(r.package_c), src);
                if c.vendor() == cpu::Vendor::Intel {
                    row("CPU", "Hottest core", deg(r.hottest_core_c), src);
                }
                row("CPU", "Package power", r.package_w.map_or("—".into(), |w| format!("{w:.0} W")), src);
            }
        }
        // Built-in graphics with no reading of their own: the processor's temperature is theirs too.
        let mut gpu_src = stats.gpu_temp_src;
        if snap.gpu_c.is_none() && self.igpu && snap.cpu_c.is_some() {
            snap.gpu_c = snap.cpu_c;
            gpu_src = "Same chip as the CPU";
        }
        if all {
            row("CPU", "Load", format!("{:.0} %", stats.cpu_load), "Windows");
            row("Graphics card", "Load", stats.gpu_load.map_or("—".into(), |v| format!("{v:.0} %")), "Windows GPU counters");
            row("Graphics card", "Temperature", deg(snap.gpu_c), if snap.gpu_c.is_some() { gpu_src } else { "Not read for this card yet" });
            if let (Some(u), Some(t)) = (stats.vram_used_gb, stats.vram_total_gb) {
                row("Graphics card", "Video memory", format!("{u:.1} / {t:.1} GB"), "Windows GPU counters");
            }
            row("Memory", "In use", format!("{:.1} / {:.1} GB", stats.ram_used_gb, stats.ram_total_gb), "Windows");
        }

        // Memory sticks' own sensors (DDR5, some DDR4), over the SMBus.
        if all {
            let demo = std::env::var("GAMEKIT_DEMO_FANS").is_ok_and(|v| v == "1");
            if self.ram.is_none() && !self.ram_tried && self.driver == Driver::Ready {
                self.ram_tried = true;
                self.ram = memory::Ram::open(cpu::vendor().0);
            }
            let sticks = match self.ram.as_mut() {
                Some(r) => r.read(),
                None if demo => Some(memory::demo()),
                None => None,
            };
            match sticks {
                Some(sticks) if !sticks.is_empty() => {
                    snap.ram_c = sticks.iter().filter_map(|s| s.temp_c).reduce(f32::max);
                    for s in sticks {
                        row("Memory", &format!("{} temperature", s.name), s.temp_c.map_or("—".into(), |t| format!("{t:.1} °C")), &format!("PawnIO driver · {} sensor on the stick", s.kind));
                    }
                }
                Some(_) => row("Memory", "Temperature", "Not reported by these sticks".into(), "PawnIO driver · SMBus"),
                None if self.ram.is_some() => row("Memory", "Temperature", "Busy, another app is using the bus".into(), "PawnIO driver · SMBus"),
                None if self.driver == Driver::Ready => row("Memory", "Temperature", "Couldn't reach the memory bus".into(), "PawnIO driver · SMBus"),
                None => row("Memory", "Temperature", "Needs the sensor driver".into(), "PawnIO driver"),
            }

            // Drives: Windows asks them every few seconds at most.
            if self.drives_at.map_or(true, |t| t.elapsed() > Duration::from_secs(5)) {
                self.drives_at = Some(Instant::now());
                self.drives = drives::read();
            }
            for d in &self.drives {
                let value = match d.temp_c {
                    Some(t) => format!("{t:.0} °C"),
                    None => "Not reported".into(),
                };
                let source = match d.warn_c {
                    Some(w) => format!("{} · Windows · warns at {w:.0} °C", d.bus),
                    None => format!("{} · Windows", d.bus),
                };
                row("Drives", &d.name, value, &source);
            }
        }

        // Board: read while it's on screen, and every second while Revka controls fans.
        let cpu_c = snap.cpu_c;
        let gpu_c = snap.gpu_c;
        if let Some(b) = self.board.as_mut() {
            let taken_any = (0..b.labels().len()).any(|i| b.taken(i));
            if all || controlling || taken_any {
                let src = format!("PawnIO driver · {}", b.chip());
                let reading = b.read();
                let board_c = reading.as_ref().and_then(|r| r.board_c);
                snap.board_c = board_c;
                if let Some(r) = reading {
                    if all {
                        row("Motherboard", "Board temperature", deg(r.board_c), &src);
                        row("Motherboard", "CPU socket temperature", deg(r.cpu_socket_c), &src);
                    }
                    for f in r.fans {
                        fans.push((f.label.clone(), f.rpm));
                        if all {
                            let value = match f.rpm {
                                Some(v) if v > 0.0 => format!("{v:.0} RPM"),
                                Some(_) => "Stopped or not connected".into(),
                                None => "—".into(),
                            };
                            row("Fans and pumps", &f.label, value, &src);
                        }
                    }
                } else if all {
                    row("Motherboard", "Fans and temperatures", "Busy, another app is reading the chip".into(), &src);
                }

                // Control.
                let temps = control::Temps { cpu: cpu_c, gpu: gpu_c, board: board_c };
                let hot = control::emergency(&temps);
                let labels = b.labels();
                self.last_set.resize(labels.len(), None);
                for (i, label) in labels.iter().enumerate() {
                    let decision = if controlling { control::decide(&plan.plan(label), &temps, hot.is_some()) } else { None };
                    let mut note = None;
                    match decision {
                        Some((target, why)) => {
                            let p = control::smooth(self.last_set[i], target);
                            if b.set(i, p) {
                                self.last_set[i] = Some(p);
                                note = why.map(str::to_string);
                            } else {
                                note = Some("Couldn't set this header".into());
                            }
                        }
                        None => {
                            if b.taken(i) {
                                b.restore(i);
                            }
                            self.last_set[i] = None;
                        }
                    }
                    snap.duty.push(HeaderDuty { header: label.clone(), percent: b.duty(i), controlled: b.taken(i), note });
                }
                if controlling {
                    snap.alert = hot;
                }
            }
        }
        snap.rows = rows;
        snap.fans = fans;
        snap
    }
}
