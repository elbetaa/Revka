//! The tweak engine: every Windows change Revka offers, each one reversible.
//!
//! Rules every tweak follows (the same as the C# Gamekit, whose catalogue this is):
//! - apply records each original value in the change journal before changing it;
//! - undo restores exactly what was recorded, then forgets it;
//! - risky changes switch only in Expert mode.
//!
//! The catalogue is data (res/tweaks/*.json, made from the C# sources); the kinds below say how
//! each one is read, applied and undone.

pub mod apps;
pub mod home;
pub mod journal;
pub mod reg;
pub mod settings;
pub mod ui;
pub mod win;

use journal::Journal;
use reg::{Hive, Value};
use serde::Deserialize;
use std::time::Duration;
use win::{Specs, Vendor};

const CATALOG: &str = include_str!("../../res/tweaks/catalog.json");
const EXTRA: &str = include_str!("../../res/tweaks/extra.json");
/// Added from WinUtil and Win11Debloat (both MIT): res/tweaks/CREDITS.md.
const MORE: &str = include_str!("../../res/tweaks/more.json");
/// Win11Debloat's empty Start layout, for "Remove every pin from Start".
pub const START_BLANK: &[u8] = include_bytes!("../../res/tweaks/start2.bin");

#[derive(Clone, Debug, Deserialize)]
pub struct Setting {
    pub hive: String,
    pub path: String,
    pub name: String,
    pub kind: String,
    pub value: serde_json::Value,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotApplicable {
    pub min_build: Option<u32>,
    pub note: Option<String>,
    pub needs: Option<String>,
    pub needs_note: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tweak {
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub place: String,
    pub category: String,
    pub risk: String,
    #[serde(default)]
    pub impact: String,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub settings: Vec<Setting>,
    pub recommended: Option<String>,
    pub not_applicable: Option<NotApplicable>,
    #[serde(default)]
    pub restart: bool,
    #[serde(default)]
    pub applied_if_missing: bool,
    #[serde(default)]
    pub revert_defaults: Vec<Setting>,
    pub after_change: Option<String>,
    pub dynamic: Option<String>,
    #[serde(default)]
    pub services: Vec<String>,
    pub start: Option<u32>,
    #[serde(default)]
    pub group: bool,
    pub setting: Option<String>,
    pub value: Option<serde_json::Value>,
    pub default: Option<String>,
    pub feature: Option<String>,
    #[serde(default)]
    pub tasks: Vec<String>,
    pub subgroup: Option<String>,
    pub ac: Option<u32>,
    pub vendor: Option<String>,
    pub value_name: Option<String>,
    /// Features: turned on by the tweak (instead of removed).
    #[serde(default)]
    pub enable: bool,
    /// Command tweaks: PowerShell to apply, to undo, and to check (prints 1 when applied).
    pub apply_ps: Option<String>,
    pub revert_ps: Option<String>,
    pub check_ps: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NotApplied,
    Applied,
    NotApplicable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: State,
    pub recommended: bool,
    pub note: Option<String>,
}

impl Status {
    fn na(note: &str) -> Status {
        Status { state: State::NotApplicable, recommended: false, note: Some(note.into()) }
    }
}

pub fn catalog() -> Vec<Tweak> {
    let mut all: Vec<Tweak> = serde_json::from_str(EXTRA).expect("extra.json");
    all.extend(serde_json::from_str::<Vec<Tweak>>(CATALOG).expect("catalog.json"));
    all.extend(serde_json::from_str::<Vec<Tweak>>(MORE).expect("more.json"));
    // Places that moved when the pages were reorganised.
    for t in all.iter_mut() {
        let moved = match t.id.as_str() {
            "no-auto-reboot" | "wu-drivers" | "driver-searching" | "wu-auto-download" => Some("system/update"),
            "no-lock-screen" => Some("system/look"),
            "multi-select" | "shortcut-suffix" => Some("system/explorer"),
            "menu-delay" | "animations" | "transparency" | "visual-effects" | "wallpaper-quality" | "logon-blur" => Some("system/look"),
            "snap-flyout" => Some("system/desktop"),
            "start-recommendations" => Some("system/start"),
            "device-metadata" => Some("debloat/installs"),
            "taskbar-chat" => Some("system/desktop"),
            _ => None,
        };
        if let Some(m) = moved {
            t.place = m.into();
        }
    }
    all
}

impl Tweak {
    pub fn page(&self) -> &str {
        self.place.split('/').next().unwrap_or("")
    }
    pub fn tab(&self) -> &str {
        self.place.split('/').nth(1).unwrap_or("")
    }
    pub fn requires_restart(&self) -> bool {
        self.restart || matches!(self.kind.as_str(), "service" | "boot" | "feature" | "gpu-driver")
    }
    pub fn full_details(&self) -> String {
        let mut d = self.details.clone();
        match self.kind.as_str() {
            "service" if !self.group => {
                let s = &self.services[0];
                d = if self.start == Some(4) {
                    format!("Service \"{s}\" is switched off. Undo puts back how it started before.")
                } else {
                    format!("Service \"{s}\" starts only when something needs it, instead of with Windows. Undo puts back how it started before.")
                };
            }
            "service" => d = format!("{d} Services: {}.", self.services.join(", ")),
            "feature" if self.enable => d.push_str(" Undo removes it again."),
            "feature" => d.push_str(" Undo installs it again (Windows may need to download it)."),
            "power" => d.push_str(" Changes the power plan you use now; undo puts back its value."),
            _ => {}
        }
        d.trim().to_string()
    }

    // ------------------------------------------------------------ Registry values

    fn resolve(&self, s: &Setting, specs: &Specs) -> (Hive, String, String, Value) {
        let hive = Hive::parse(&s.hive).unwrap_or(Hive::CurrentUser);
        let value = match (&s.value, s.kind.as_str()) {
            (serde_json::Value::String(t), _) if t == "$ram_kb" => Value::Dword((specs.ram_bytes / 1024).min(i32::MAX as u64) as u32),
            (serde_json::Value::String(t), _) => Value::Str(t.clone()),
            (v, "qword") => Value::Qword(v.as_i64().unwrap_or(0) as u64),
            (v, _) => Value::Dword(v.as_i64().unwrap_or(0) as u32),
        };
        (hive, s.path.clone(), s.name.clone(), value)
    }

    /// The values this tweak sets, worked out for this PC.
    fn values(&self, specs: &Specs) -> Vec<(Hive, String, String, Value)> {
        match (self.kind.as_str(), self.dynamic.as_deref()) {
            ("service", _) => {
                let start = self.start.unwrap_or(3);
                self.services
                    .iter()
                    .map(|s| format!(r"SYSTEM\CurrentControlSet\Services\{s}"))
                    .filter(|p| reg::exists(Hive::LocalMachine, p))
                    .map(|p| (Hive::LocalMachine, p, "Start".to_string(), Value::Dword(start)))
                    .collect()
            }
            ("gpu-driver", _) => {
                const CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
                let want = self.vendor.as_deref().unwrap_or("");
                reg::subkeys(Hive::LocalMachine, CLASS)
                    .into_iter()
                    .filter(|n| n.len() == 4 && n.chars().all(|c| c.is_ascii_digit()))
                    .filter(|n| {
                        let p = format!(r"{CLASS}\{n}");
                        let text = |name: &str| reg::read(Hive::LocalMachine, &p, name).and_then(|v| v.as_text().map(str::to_string)).unwrap_or_default();
                        let who = format!("{} {}", text("ProviderName"), text("DriverDesc")).to_ascii_uppercase();
                        match want {
                            "nvidia" => who.contains("NVIDIA"),
                            "amd" => who.contains("AMD") || who.contains("ADVANCED MICRO") || who.contains("RADEON"),
                            _ => false,
                        }
                    })
                    .map(|n| {
                        let v = self.value.as_ref().and_then(|v| v.as_i64()).unwrap_or(0) as u32;
                        (Hive::LocalMachine, format!(r"{CLASS}\{n}"), self.value_name.clone().unwrap_or_default(), Value::Dword(v))
                    })
                    .collect()
            }
            (_, Some("nagle")) => {
                const IF: &str = r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces";
                let mut out = Vec::new();
                for n in reg::subkeys(Hive::LocalMachine, IF) {
                    let p = format!(r"{IF}\{n}");
                    let dhcp = reg::read(Hive::LocalMachine, &p, "DhcpIPAddress").and_then(|v| v.as_text().map(str::to_string)).is_some_and(|a| !a.is_empty() && a != "0.0.0.0");
                    let fixed = matches!(reg::read(Hive::LocalMachine, &p, "IPAddress"), Some(Value::Multi(l)) if l.iter().any(|a| !a.is_empty() && a != "0.0.0.0"));
                    if dhcp || fixed {
                        out.push((Hive::LocalMachine, p.clone(), "TcpAckFrequency".into(), Value::Dword(1)));
                        out.push((Hive::LocalMachine, p, "TCPNoDelay".into(), Value::Dword(1)));
                    }
                }
                out
            }
            (_, Some("gpu-msi")) => {
                const PCI: &str = r"SYSTEM\CurrentControlSet\Enum\PCI";
                let mut out = Vec::new();
                for d in reg::subkeys(Hive::LocalMachine, PCI) {
                    for i in reg::subkeys(Hive::LocalMachine, &format!(r"{PCI}\{d}")) {
                        let p = format!(r"{PCI}\{d}\{i}");
                        let class = reg::read(Hive::LocalMachine, &p, "ClassGUID").and_then(|v| v.as_text().map(str::to_ascii_lowercase));
                        if class.as_deref() == Some("{4d36e968-e325-11ce-bfc1-08002be10318}") {
                            out.push((
                                Hive::LocalMachine,
                                format!(r"{p}\Device Parameters\Interrupt Management\MessageSignaledInterruptProperties"),
                                "MSISupported".into(),
                                Value::Dword(1),
                            ));
                        }
                    }
                }
                out
            }
            _ => self.settings.iter().filter(|s| !matches!(s.kind.as_str(), "delete" | "nokey")).map(|s| self.resolve(s, specs)).collect(),
        }
    }

    /// Values the tweak removes ("delete"), and whole keys it removes ("nokey", name empty).
    fn removals(&self) -> Vec<(Hive, String, String, bool)> {
        self.settings
            .iter()
            .filter(|s| matches!(s.kind.as_str(), "delete" | "nokey"))
            .map(|s| (Hive::parse(&s.hive).unwrap_or(Hive::CurrentUser), s.path.clone(), s.name.clone(), s.kind == "nokey"))
            .collect()
    }

    fn removed(&self) -> bool {
        self.removals().iter().all(|(h, p, n, key)| if *key { !reg::exists(*h, p) } else { reg::read(*h, p, n).is_none() })
    }

    fn matches(current: &Option<Value>, want: &Value) -> bool {
        match (current, want) {
            (Some(c), Value::Str(w)) => c.as_text() == Some(w.as_str()),
            (Some(c), w) => c.as_number().is_some() && c.as_number() == w.as_number(),
            (None, _) => false,
        }
    }

    // ------------------------------------------------------------ Detect

    fn recommended(&self, specs: &Specs) -> bool {
        if self.risk == "risky" {
            return false;
        }
        match self.recommended.as_deref() {
            Some("always") => true,
            Some("desktop") => !specs.laptop,
            Some("windows10") => !specs.windows11(),
            Some("nvidia") => specs.gpus.iter().any(|g| g.vendor == Vendor::Nvidia),
            Some("safe") => self.risk == "safe",
            Some("lowram") => specs.ram_bytes < 12 << 30,
            Some("rtx40") => specs.primary_gpu().is_some_and(|g| {
                let n = g.name.to_ascii_uppercase();
                g.vendor == Vendor::Nvidia && (n.contains("RTX 40") || n.contains("RTX 50") || n.contains("RTX40") || n.contains("RTX50"))
            }),
            _ => false,
        }
    }

    fn applicability(&self, specs: &Specs) -> Option<Status> {
        let na = self.not_applicable.as_ref()?;
        if let Some(b) = na.min_build {
            if specs.build < b {
                return Some(Status::na(na.note.as_deref().unwrap_or("Needs a newer Windows.")));
            }
        }
        let note = || na.needs_note.as_deref().or(na.note.as_deref()).unwrap_or("Not for this PC.");
        match na.needs.as_deref() {
            Some("nvidia") if !specs.gpus.iter().any(|g| g.vendor == Vendor::Nvidia) => Some(Status::na(note())),
            Some("dedicated-gpu") if specs.primary_gpu().map_or(true, |g| g.integrated) => Some(Status::na(note())),
            Some("windows10") if specs.windows11() => Some(Status::na(note())),
            _ => None,
        }
    }

    pub fn detect(&self, specs: &Specs) -> Status {
        if let Some(s) = self.applicability(specs) {
            return s;
        }
        let rec = self.recommended(specs);
        let st = |applied: bool| Status { state: if applied { State::Applied } else { State::NotApplied }, recommended: rec, note: None };
        match self.kind.as_str() {
            "registry" if self.values(specs).is_empty() && !self.removals().is_empty() => st(self.removed()),
            "registry" => {
                let values = self.values(specs);
                if values.is_empty() {
                    return Status::na(if self.dynamic.as_deref() == Some("gpu-msi") { "No graphics card found." } else { "Not for this PC." });
                }
                st(self.removed()
                    && values.iter().all(|(h, p, n, v)| {
                        let cur = reg::read(*h, p, n);
                        (self.applied_if_missing && cur.is_none()) || Self::matches(&cur, v)
                    }))
            }
            "service" => {
                let values = self.values(specs);
                if values.is_empty() {
                    return Status::na(if self.group { "These services aren't on this PC." } else { "This service isn't on this PC." });
                }
                let start = self.start.unwrap_or(3) as i64;
                // Already manual or off counts as done.
                st(values.iter().all(|(h, p, n, _)| reg::read(*h, p, n).and_then(|v| v.as_number()).is_some_and(|s| s >= start)))
            }
            "gpu-driver" => {
                let vendor = if self.vendor.as_deref() == Some("nvidia") { Vendor::Nvidia } else { Vendor::Amd };
                let values = self.values(specs);
                if !specs.gpus.iter().any(|g| g.vendor == vendor) || values.is_empty() {
                    return Status::na(if vendor == Vendor::Nvidia { "Only for NVIDIA graphics." } else { "Only for AMD graphics." });
                }
                st(values.iter().all(|(h, p, n, v)| Self::matches(&reg::read(*h, p, n), v)))
            }
            "dx-pref" => st(dx_settings().get("SwapEffectUpgradeEnable").map(String::as_str) == Some("1")),
            "power-plan" => {
                let list = win::plans();
                let Some(active) = list.iter().find(|p| p.active) else { return Status::na("Couldn't read the power plan.") };
                let applied = win::is_high_performance(active);
                Status {
                    state: if applied { State::Applied } else { State::NotApplied },
                    recommended: rec,
                    note: (specs.laptop && !applied).then(|| "On laptops, Game Boost switches plans only while you play.".into()),
                }
            }
            "display-refresh" => {
                let d = win::displays();
                if d.is_empty() {
                    return Status::na("No displays found.");
                }
                let slow: Vec<_> = d.iter().filter(|d| d.max_hz > d.hz + 2).collect();
                Status {
                    state: if slow.is_empty() { State::Applied } else { State::NotApplied },
                    recommended: true,
                    note: (!slow.is_empty()).then(|| slow.iter().map(|d| format!("{}: {} Hz → {} Hz", d.name, d.hz, d.max_hz)).collect::<Vec<_>>().join("; ")),
                }
            }
            "hibernation" => st(reg::read(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Control\Power", "HibernateEnabled").and_then(|v| v.as_number()) == Some(0)),
            "onedrive" => st(!onedrive_installed()),
            "boot" => match boot_value(self.setting.as_deref().unwrap_or("")) {
                Err(e) => Status::na(&e),
                Ok(v) => st(v.is_some_and(|v| v.eq_ignore_ascii_case(self.value.as_ref().and_then(|v| v.as_str()).unwrap_or("")))),
            },
            "feature" => {
                let names: Vec<&str> = self.feature.as_deref().unwrap_or("").split(',').collect();
                let states: Vec<Option<String>> = names.iter().map(|f| feature_state(f)).collect();
                if states.iter().all(|s| s.is_none()) {
                    return Status::na("Not part of this Windows edition.");
                }
                let on = states.iter().flatten().all(|s| s.to_ascii_lowercase().starts_with("enabled"));
                st(if self.enable { on } else { !states.iter().flatten().any(|s| s.to_ascii_lowercase().starts_with("enabled")) })
            }
            "command" => {
                let Some(check) = self.check_ps.as_deref() else { return Status::na("Not available.") };
                let o = win::powershell(&with_data(check), Duration::from_secs(60));
                match o.text.trim().lines().last().unwrap_or("").trim() {
                    "1" => st(true),
                    "0" => st(false),
                    _ => Status::na("Not for this PC."),
                }
            }
            "tasks" => {
                let states = task_states(&self.tasks);
                if states.is_empty() {
                    return Status::na("These tasks aren't on this PC.");
                }
                st(states.iter().all(|(_, on)| !on))
            }
            "power" => match win::power_read(self.subgroup.as_deref().unwrap_or(""), self.setting.as_deref().unwrap_or("")) {
                None => Status::na("This power plan doesn't have this setting."),
                Some(v) => st(Some(v) == self.ac),
            },
            _ => Status::na("Not available in this version yet."),
        }
    }

    // ------------------------------------------------------------ Apply and undo

    pub fn apply(&self, j: &Journal, specs: &Specs) -> Result<(), String> {
        let id = &self.id;
        match self.kind.as_str() {
            "registry" | "service" | "gpu-driver" => {
                let values = self.values(specs);
                let removals = self.removals();
                if values.is_empty() && removals.is_empty() {
                    return Err("Nothing to change on this PC.".into());
                }
                for (h, p, n, key) in &removals {
                    if *key {
                        if reg::exists(*h, p) {
                            let default = reg::read(*h, p, "").and_then(|v| v.as_text().map(str::to_string));
                            j.save_original(id, &format!("{}\\{}\\{KEY_MARK}", h.name(), p), true, Some("String"), default);
                            reg::delete_tree(*h, p);
                        }
                    } else if let Some(cur) = reg::read(*h, p, n) {
                        j.save_original(id, &format!("{}\\{}\\{}", h.name(), p, n), true, Some(cur.kind_name()), Some(cur.serialize()));
                        reg::delete(*h, p, n);
                    }
                }
                for (h, p, n, v) in &values {
                    let cur = reg::read(*h, p, n);
                    j.save_original(id, &format!("{}\\{}\\{}", h.name(), p, n), cur.is_some(), cur.as_ref().map(|c| c.kind_name()), cur.as_ref().map(|c| c.serialize()));
                    reg::write(*h, p, n, v)?;
                }
                self.after_change();
                Ok(())
            }
            "dx-pref" => {
                const PATH: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";
                let cur = reg::read(Hive::CurrentUser, PATH, "DirectXUserGlobalSettings");
                j.save_original(id, &format!("CurrentUser\\{PATH}\\DirectXUserGlobalSettings"), cur.is_some(), Some("String"), cur.as_ref().map(|c| c.serialize()));
                let mut s = dx_settings();
                s.insert("SwapEffectUpgradeEnable".into(), "1".into());
                write_dx(&s)
            }
            "power-plan" => {
                let list = win::plans();
                let active = list.iter().find(|p| p.active).ok_or("Couldn't read the active power plan.")?;
                j.save_original(id, "previous-plan", true, None, Some(active.id.clone()));
                let (target, created) = win::ensure_high_performance().ok_or("Windows didn't create a High performance plan.")?;
                if created {
                    j.save_original(id, "created-plan", true, None, Some(target.clone()));
                }
                win::set_plan(&target).then_some(()).ok_or_else(|| "powercfg couldn't switch the power plan.".into())
            }
            "display-refresh" => {
                let mut failed = Vec::new();
                for d in win::displays().into_iter().filter(|d| d.max_hz > d.hz + 2) {
                    j.save_original(id, &d.device, true, None, Some(d.hz.to_string()));
                    if !win::set_refresh(&d.device, d.max_hz) {
                        failed.push(d.name);
                    }
                }
                if failed.is_empty() {
                    Ok(())
                } else {
                    Err(format!("Windows refused the new refresh rate for: {}", failed.join(", ")))
                }
            }
            "hibernation" => {
                let on = reg::read(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Control\Power", "HibernateEnabled").and_then(|v| v.as_number()) != Some(0);
                j.save_original(id, "hibernation", true, Some("flag"), Some(if on { "on" } else { "off" }.into()));
                checked(win::run(&win::system_tool("powercfg.exe"), &["/hibernate", "off"], Duration::from_secs(30)))
            }
            "onedrive" => {
                let setup = onedrive_setup().ok_or("OneDrive's setup program wasn't found.")?;
                j.save_original(id, "installed", true, Some("app"), Some("yes".into()));
                let _ = win::run(&win::system_tool("taskkill.exe"), &["/f", "/im", "OneDrive.exe"], Duration::from_secs(10));
                let o = win::run(&setup, &["/uninstall"], Duration::from_secs(180));
                if !o.ok && onedrive_installed() {
                    return Err("OneDrive's uninstaller didn't finish.".into());
                }
                Ok(())
            }
            "boot" => {
                let setting = self.setting.as_deref().unwrap_or("");
                let before = boot_value(setting)?;
                j.save_original(id, setting, before.is_some(), Some("bcd"), before);
                bcd(&["/set", "{current}", setting, self.value.as_ref().and_then(|v| v.as_str()).unwrap_or("")])
            }
            "feature" => {
                let f = self.feature.as_deref().unwrap_or("");
                let verb = if self.enable { "Enable-WindowsOptionalFeature -All" } else { "Disable-WindowsOptionalFeature" };
                j.save_original(id, f, true, Some("feature"), Some(if self.enable { "Disabled" } else { "Enabled" }.into()));
                let names: Vec<String> = f.split(',').filter(|n| feature_state(n).is_some()).map(|n| format!("'{n}'")).collect();
                checked(win::powershell(&format!("{verb} -Online -FeatureName {} -NoRestart -ErrorAction Stop | Out-Null", names.join(",")), Duration::from_secs(900)))
            }
            "command" => {
                let Some(cmd) = self.apply_ps.as_deref() else { return Err("Not available.".into()) };
                j.save_original(id, "command", true, Some("command"), Some("applied".into()));
                if self.id == "start-clear-pins" {
                    write_start_blank()?;
                }
                checked(win::powershell(&with_data(cmd), Duration::from_secs(900)))
            }
            "tasks" => {
                for (t, on) in task_states(&self.tasks) {
                    if on {
                        j.save_original(id, &t, true, Some("task"), Some("on".into()));
                        let (path, name) = split_task(&t);
                        win::powershell(&format!("Disable-ScheduledTask -TaskPath '{path}' -TaskName '{name}' -ErrorAction SilentlyContinue | Out-Null"), Duration::from_secs(60));
                    }
                }
                Ok(())
            }
            "power" => {
                let (sub, set) = (self.subgroup.as_deref().unwrap_or(""), self.setting.as_deref().unwrap_or(""));
                j.save_original(id, "ac", true, Some("power"), win::power_read(sub, set).map(|v| v.to_string()));
                win::power_write(sub, set, self.ac.unwrap_or(0))
            }
            _ => Err("Not available in this version yet.".into()),
        }
    }

    pub fn revert(&self, j: &Journal, specs: &Specs) -> Result<(), String> {
        let id = &self.id;
        let _ = specs;
        let result = match self.kind.as_str() {
            "registry" | "service" | "gpu-driver" | "dx-pref" => {
                if j.has_originals(id) {
                    for saved in j.originals(id) {
                        restore(&saved);
                    }
                } else {
                    // Changed outside Revka: back to Windows' default, where there is one.
                    for s in &self.revert_defaults {
                        let (h, p, n, v) = self.resolve(s, specs);
                        reg::write(h, &p, &n, &v)?;
                    }
                    if self.kind == "dx-pref" {
                        let mut s = dx_settings();
                        s.insert("SwapEffectUpgradeEnable".into(), "0".into());
                        write_dx(&s)?;
                    }
                }
                self.after_change();
                Ok(())
            }
            "power-plan" => {
                let prev = j.original(id, "previous-plan").and_then(|v| v.value).unwrap_or_else(|| win::BALANCED.into());
                win::set_plan(&prev);
                if let Some(created) = j.original(id, "created-plan").and_then(|v| v.value) {
                    win::delete_plan(&created);
                }
                Ok(())
            }
            "display-refresh" => {
                for s in j.originals(id) {
                    if let Some(hz) = s.value.and_then(|v| v.parse().ok()) {
                        win::set_refresh(&s.key, hz);
                    }
                }
                Ok(())
            }
            "hibernation" => {
                let was = j.original(id, "hibernation").and_then(|v| v.value).unwrap_or_else(|| "on".into());
                checked(win::run(&win::system_tool("powercfg.exe"), &["/hibernate", if was == "off" { "off" } else { "on" }], Duration::from_secs(30)))
            }
            "onedrive" => {
                let setup = onedrive_setup().ok_or("Windows' copy of OneDrive setup isn't on this PC. Download OneDrive from microsoft.com.")?;
                win::run(&setup, &[], Duration::from_secs(300));
                Ok(())
            }
            "boot" => {
                let setting = self.setting.as_deref().unwrap_or("");
                match j.original(id, setting) {
                    Some(o) if o.existed => bcd(&["/set", "{current}", setting, o.value.as_deref().unwrap_or("")]),
                    Some(_) => bcd(&["/deletevalue", "{current}", setting]),
                    None => bcd(&["/set", "{current}", setting, self.default.as_deref().unwrap_or("")]),
                }
            }
            "feature" => {
                let f = self.feature.as_deref().unwrap_or("");
                let verb = if self.enable { "Disable-WindowsOptionalFeature" } else { "Enable-WindowsOptionalFeature -All" };
                let names: Vec<String> = f.split(',').filter(|n| feature_state(n).is_some()).map(|n| format!("'{n}'")).collect();
                checked(win::powershell(&format!("{verb} -Online -FeatureName {} -NoRestart -ErrorAction Stop | Out-Null", names.join(",")), Duration::from_secs(900)))
            }
            "command" => match self.revert_ps.as_deref() {
                Some(cmd) => checked(win::powershell(&with_data(cmd), Duration::from_secs(900))),
                None => Err("This one can't be undone from Revka.".into()),
            },
            "tasks" => {
                let list: Vec<String> = if j.has_originals(id) { j.originals(id).into_iter().map(|o| o.key).collect() } else { self.tasks.clone() };
                for t in list {
                    let (path, name) = split_task(&t);
                    win::powershell(&format!("Enable-ScheduledTask -TaskPath '{path}' -TaskName '{name}' -ErrorAction SilentlyContinue | Out-Null"), Duration::from_secs(60));
                }
                Ok(())
            }
            "power" => {
                if let Some(old) = j.original(id, "ac").and_then(|v| v.value).and_then(|v| v.parse().ok()) {
                    win::power_write(self.subgroup.as_deref().unwrap_or(""), self.setting.as_deref().unwrap_or(""), old)?;
                }
                Ok(())
            }
            _ => Err("Not available in this version yet.".into()),
        };
        if result.is_ok() {
            j.forget(id);
        }
        result
    }

    fn after_change(&self) {
        if self.after_change.as_deref() == Some("mouse") {
            let num = |n: &str| reg::read(Hive::CurrentUser, r"Control Panel\Mouse", n).and_then(|v| v.as_text().and_then(|s| s.parse().ok())).unwrap_or(0);
            win::apply_mouse(num("MouseThreshold1"), num("MouseThreshold2"), num("MouseSpeed"));
        }
    }
}

/// The journal's name for "the whole key" (a key a tweak removed).
const KEY_MARK: &str = "(key)";

/// Revka's data folder in a command tweak's text.
fn with_data(cmd: &str) -> String {
    let data = crate::settings::folder().map(|p| p.display().to_string()).unwrap_or_default();
    cmd.replace("{data}", &data.replace('\'', "''"))
}

/// Writes Win11Debloat's empty Start layout where the command tweak picks it up.
fn write_start_blank() -> Result<(), String> {
    let dir = crate::settings::folder().ok_or("No data folder.")?;
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("start-blank.bin"), START_BLANK).map_err(|e| e.to_string())
}

/// Puts back one recorded registry value (key "Hive\path\name").
fn restore(saved: &journal::SavedValue) {
    let parts: Vec<&str> = saved.key.split('\\').collect();
    if parts.len() < 3 {
        return;
    }
    let Some(hive) = Hive::parse(parts[0]) else { return };
    let path = parts[1..parts.len() - 1].join("\\");
    let name = parts[parts.len() - 1];
    // A whole key a tweak removed: made again, with its default value.
    if name == KEY_MARK {
        let _ = reg::write(hive, &path, "", &Value::Str(saved.value.clone().unwrap_or_default()));
        if saved.value.is_none() {
            reg::delete(hive, &path, "");
        }
        return;
    }
    if !reg::exists(hive, &path) {
        return;
    }
    if !saved.existed {
        reg::delete(hive, &path, name);
        // Keys the tweak made, now empty, go too (never shallow ones).
        let mut p = path.clone();
        while p.matches('\\').count() >= 2 && reg::value_names(hive, &p).is_empty() && reg::subkeys(hive, &p).is_empty() {
            reg::delete_tree(hive, &p);
            match p.rfind('\\') {
                Some(i) => p.truncate(i),
                None => break,
            }
        }
    } else {
        let _ = reg::write(hive, &path, name, &Value::deserialize(saved.kind.as_deref(), saved.value.as_deref()));
    }
}

fn checked(o: win::Output) -> Result<(), String> {
    if o.ok {
        Ok(())
    } else {
        Err(o.text.trim().to_string())
    }
}

fn bcd(args: &[&str]) -> Result<(), String> {
    checked(win::run(&win::system_tool("bcdedit.exe"), args, Duration::from_secs(30)))
}

/// The boot setting's value on the running Windows, or None when it isn't set.
fn boot_value(setting: &str) -> Result<Option<String>, String> {
    if !crate::system::is_admin() {
        return Err("Needs administrator rights to read.".into());
    }
    let o = win::run(&win::system_tool("bcdedit.exe"), &["/enum", "{current}"], Duration::from_secs(30));
    if !o.ok {
        return Err("Couldn't read the boot settings.".into());
    }
    Ok(o.text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        (it.next()?.eq_ignore_ascii_case(setting)).then(|| it.next().map(str::to_string)).flatten()
    }))
}

fn feature_state(f: &str) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let o = win::powershell(&format!("(Get-WindowsOptionalFeature -Online -FeatureName '{f}' -ErrorAction SilentlyContinue).State"), Duration::from_secs(90));
    let s = o.text.trim().to_string();
    (o.ok && !s.is_empty()).then_some(s)
}

fn split_task(full: &str) -> (String, String) {
    let i = full.rfind('\\').map_or(0, |i| i + 1);
    (full[..i].to_string(), full[i..].to_string())
}

/// Task → on? for the tasks that exist.
fn task_states(tasks: &[String]) -> Vec<(String, bool)> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let script = tasks
        .iter()
        .map(|t| {
            let (path, name) = split_task(t);
            format!("$t=Get-ScheduledTask -TaskPath '{path}' -TaskName '{name}' -ErrorAction SilentlyContinue; if($t){{'{t}|'+$t.State}}")
        })
        .collect::<Vec<_>>()
        .join(";");
    let o = win::powershell(&script, Duration::from_secs(90));
    o.text
        .lines()
        .filter_map(|l| {
            let (t, s) = l.trim().split_once('|')?;
            Some((t.to_string(), !s.trim().eq_ignore_ascii_case("Disabled")))
        })
        .collect()
}

fn dx_settings() -> std::collections::BTreeMap<String, String> {
    let text = reg::read(Hive::CurrentUser, r"Software\Microsoft\DirectX\UserGpuPreferences", "DirectXUserGlobalSettings").and_then(|v| v.as_text().map(str::to_string)).unwrap_or_default();
    text.split(';').filter_map(|p| p.trim().split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn write_dx(s: &std::collections::BTreeMap<String, String>) -> Result<(), String> {
    let text: String = s.iter().map(|(k, v)| format!("{k}={v};")).collect();
    reg::write(Hive::CurrentUser, r"Software\Microsoft\DirectX\UserGpuPreferences", "DirectXUserGlobalSettings", &Value::Str(text))
}

fn onedrive_installed() -> bool {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let pf = std::env::var("ProgramFiles").unwrap_or_default();
    let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_default();
    [format!(r"{local}\Microsoft\OneDrive\OneDrive.exe"), format!(r"{pf}\Microsoft OneDrive\OneDrive.exe"), format!(r"{pf86}\Microsoft OneDrive\OneDrive.exe")]
        .iter()
        .any(|p| std::path::Path::new(p).exists())
}

fn onedrive_setup() -> Option<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    [format!(r"{root}\System32\OneDriveSetup.exe"), format!(r"{root}\SysWOW64\OneDriveSetup.exe")].into_iter().find(|p| std::path::Path::new(p).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_loads_and_registry_tweaks_undo() {
        let all = catalog();
        assert!(all.len() > 130, "{} tweaks", all.len());
        let mut ids = std::collections::HashSet::new();
        for t in &all {
            assert!(ids.insert(t.id.clone()), "duplicate id {}", t.id);
            assert!(!t.place.is_empty(), "{} has no place", t.id);
        }
        let specs = win::specs();
        std::env::set_var("LOCALAPPDATA", std::env::temp_dir().join("gk-test"));
        let j = Journal::open();
        let t = all.iter().find(|t| t.id == "menu-delay").unwrap();
        reg::write(Hive::CurrentUser, r"Control Panel\Desktop", "MenuShowDelay", &Value::Str("400".into())).unwrap();
        assert_eq!(t.detect(&specs).state, State::NotApplied);
        t.apply(&j, &specs).unwrap();
        assert_eq!(t.detect(&specs).state, State::Applied);
        t.revert(&j, &specs).unwrap();
        assert_eq!(reg::read(Hive::CurrentUser, r"Control Panel\Desktop", "MenuShowDelay"), Some(Value::Str("400".into())));
    }
}
