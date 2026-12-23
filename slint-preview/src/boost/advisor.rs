//! While a game runs: what limits it, and what can be done, from the last ~30 seconds (averages,
//! so one spike never triggers advice).

#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub fps: Option<f32>,
    pub low1: Option<f32>,
    pub gpu: Option<f32>,
    pub cpu: f32,
    pub cpu_max_core: f32,
    pub vram_pct: Option<f32>,
    pub ram_pct: f32,
    pub ram_free_mb: f32,
    pub standby_mb: f32,
    pub cpu_c: Option<f32>,
    pub gpu_c: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    None,
    EndApp(u32, String),
    TrimBackground,
    ClearStandby,
    RaisePriority,
    HighPower,
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    /// 0 info, 1 suggestion, 2 warning.
    pub level: u8,
    pub title: String,
    pub detail: String,
    pub fix: Fix,
    pub label: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub verdict: String,
    pub suggestions: Vec<Suggestion>,
}

/// Background programs never suggested for closing.
const KEEP: &[&str] = &[
    "system", "idle", "registry", "memory compression", "smss", "csrss", "wininit", "winlogon", "services", "lsass", "svchost", "dwm",
    "explorer", "fontdrvhost", "audiodg", "sihost", "ctfmon", "conhost", "runtimebroker", "searchhost", "startmenuexperiencehost",
    "shellexperiencehost", "textinputhost", "msmpeng", "nissrv", "securityhealthservice", "securityhealthsystray", "spoolsv",
    "wmiprvse", "nvcontainer", "nvdisplay.container", "amdfendrsr", "atiesrxx", "atieclxx", "radeonsoftware", "igfxem",
    "gamekit", "gamekit-slint", "revka", "presentmon", "steam", "steamwebhelper", "epicgameslauncher", "galaxyclient", "eadesktop", "upc",
    "battle.net", "riotclientservices", "vgc", "vgtray", "easyanticheat", "easyanticheat_eos", "beservice", "faceit", "faceitclient",
    "gamebar", "gamebarftserver", "xboxpcapp", "claude",
];

pub fn keep(name: &str) -> bool {
    KEEP.contains(&name.to_ascii_lowercase().as_str())
}

fn avg(v: impl Iterator<Item = Option<f32>>) -> Option<f32> {
    let v: Vec<f32> = v.flatten().collect();
    (!v.is_empty()).then(|| v.iter().sum::<f32>() / v.len() as f32)
}

/// `hogs`: background programs using a lot (pid, name, CPU %, RAM bytes), busiest first.
pub fn analyze(window: &[Sample], hogs: &[(u32, String, f32, u64)], refresh: u32, gpu_vendor: &str, high_priority: bool, high_power: bool, battery: bool) -> Report {
    let mut s: Vec<Suggestion> = Vec::new();
    if window.len() < 5 {
        return Report { verdict: "Measuring… give it a few seconds of play.".into(), suggestions: s };
    }
    let gpu = avg(window.iter().map(|w| w.gpu));
    let cpu = avg(window.iter().map(|w| Some(w.cpu))).unwrap_or(0.0);
    let core = avg(window.iter().map(|w| Some(w.cpu_max_core))).unwrap_or(0.0);
    let vram = avg(window.iter().map(|w| w.vram_pct));
    let ram = avg(window.iter().map(|w| Some(w.ram_pct))).unwrap_or(0.0);
    let cpu_c = avg(window.iter().map(|w| w.cpu_c));
    let gpu_c = avg(window.iter().map(|w| w.gpu_c));
    let fps = avg(window.iter().map(|w| w.fps));
    let last = window.last().cloned().unwrap_or_default();
    let refresh = refresh.max(30) as f32;

    let verdict = match (gpu, fps) {
        (Some(g), _) if g >= 93.0 => {
            let up = match gpu_vendor {
                "nvidia" => "DLSS (or FSR)",
                "intel" => "XeSS (or FSR)",
                _ => "FSR",
            };
            s.push(Suggestion {
                level: 0,
                title: "Your graphics card is the limit".into(),
                detail: format!("For more FPS, turn on {up} in the game's graphics settings, or lower shadows, volumetrics and ray tracing first; they cost the most. Closing other apps won't help much here."),
                fix: Fix::None,
                label: "",
            });
            format!("Held back by the graphics card: it's busy {g:.0}% of the time.")
        }
        (g, Some(f)) if f >= refresh * 0.97 && f <= refresh * 1.03 && g.is_none_or(|g| g < 85.0) => {
            format!("Capped at your {refresh:.0} Hz refresh rate (V-Sync or a frame limit). That's smooth and efficient.")
        }
        (Some(g), _) if g < 80.0 && (core >= 90.0 || cpu >= 85.0) => {
            s.push(Suggestion {
                level: 0,
                title: "Your CPU is the limit".into(),
                detail: "Lower CPU-heavy settings (crowds, view distance, physics, simulation quality). Higher resolution or graphics quality is nearly free right now: the graphics card has room.".into(),
                fix: Fix::None,
                label: "",
            });
            format!("Held back by the CPU: the graphics card waits ({g:.0}% busy) while the busiest CPU thread is at {core:.0}%.")
        }
        (Some(g), _) => format!("Balanced: graphics card {g:.0}% busy, CPU {cpu:.0}% overall."),
        (None, _) => "The graphics card's load can't be read here, so the limit can't be told.".into(),
    };

    for (pid, name, c, mem) in hogs.iter().take(3) {
        let why = if *c >= 4.0 { format!("uses {c:.0}% CPU") } else { format!("holds {} of RAM", crate::tools::memory::gb(*mem)) };
        let matters = verdict.contains("CPU:") || ram > 85.0 || *c >= 8.0;
        s.push(Suggestion { level: if matters { 1 } else { 0 }, title: format!("{name} {why} in the background"), detail: "Closing it frees resources for the game. Save any work in it first.".into(), fix: Fix::EndApp(*pid, name.clone()), label: "Close it" });
    }
    if ram >= 90.0 || last.ram_free_mb + last.standby_mb < 1500.0 {
        s.push(Suggestion {
            level: 2,
            title: format!("RAM is nearly full ({ram:.0}% used)"),
            detail: "Windows starts moving game data to disk, which causes stutter. Trim background apps now, and close browsers and launchers you don't need.".into(),
            fix: Fix::TrimBackground,
            label: "Trim background apps",
        });
    } else if last.ram_free_mb < 512.0 && last.standby_mb > 4096.0 {
        s.push(Suggestion {
            level: 0,
            title: "Free memory is low while cached (standby) memory is large".into(),
            detail: "Usually harmless; if you notice stutter, clearing the standby list can help some games.".into(),
            fix: Fix::ClearStandby,
            label: "Clear standby list",
        });
    }
    if let Some(v) = vram.filter(|v| *v >= 92.0) {
        s.push(Suggestion { level: 2, title: format!("Video memory is nearly full ({v:.0}%)"), detail: "When it overflows the game stutters. Lower texture quality one step, or turn off ray tracing or frame generation, which need extra video memory.".into(), fix: Fix::None, label: "" });
    }
    if let Some(t) = cpu_c.filter(|t| *t >= 95.0) {
        s.push(Suggestion { level: 2, title: format!("The CPU is very hot ({t:.0} °C)"), detail: "It's probably slowing itself down. Check that the fans spin, the vents are clear and the cooler sits right.".into(), fix: Fix::None, label: "" });
    }
    if let Some(t) = gpu_c.filter(|t| *t >= 87.0) {
        s.push(Suggestion { level: 2, title: format!("The graphics card is very hot ({t:.0} °C)"), detail: "High temperatures lower its boost clocks. Improve the case airflow, clean the dust filters, or cap the frame rate.".into(), fix: Fix::None, label: "" });
    }
    if let (Some(f), Some(l)) = (fps, last.low1) {
        if l < f * 0.5 && f > 30.0 {
            s.push(Suggestion {
                level: 1,
                title: format!("Uneven frame pacing (1% low {l:.0} FPS against {f:.0} on average)"),
                detail: format!("Capping the frame rate a little below your {refresh:.0} Hz (for example {:.0}) with V-Sync off and G-Sync or FreeSync on usually smooths this out. New games also stutter in their first minutes while they build shaders.", (refresh - 3.0).max(30.0)),
                fix: Fix::None,
                label: "",
            });
        }
        if f > refresh * 1.6 && refresh >= 60.0 {
            s.push(Suggestion {
                level: 0,
                title: format!("Running {f:.0} FPS on a {refresh:.0} Hz screen"),
                detail: format!("A frame cap near {refresh:.0} FPS would cut heat, fan noise and power with no visible difference, unless you play competitive shooters, where more FPS still lowers input lag."),
                fix: Fix::None,
                label: "",
            });
        }
    }
    if !high_priority {
        s.push(Suggestion { level: 1, title: "The game runs at normal priority".into(), detail: "High lets Windows serve the game first when background apps want the CPU. Put back when the game closes.".into(), fix: Fix::RaisePriority, label: "Raise priority" });
    }
    if !high_power && !battery {
        s.push(Suggestion { level: 1, title: "Windows isn't on high performance power".into(), detail: "Switching for this game stops the CPU parking cores and lowering clocks mid-game. Switched back when the game closes.".into(), fix: Fix::HighPower, label: "Switch for this game" });
    }
    if battery {
        s.push(Suggestion { level: 2, title: "Playing on battery".into(), detail: "The laptop is limiting the CPU and graphics card. Plug in for full speed.".into(), fix: Fix::None, label: "" });
    }
    s.sort_by(|a, b| b.level.cmp(&a.level));
    Report { verdict, suggestions: s }
}
