//! The gaming-readiness score on Home: what holds games back on this PC, each with a fix where
//! Revka can make one. Hardware and security settings are explained, never changed.

use super::reg::{self, Hive};
use super::win::Specs;
use super::{State, Status, Tweak};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Severity {
    Good,
    Info,
    Suggestion,
    Warning,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    /// What the button does: "apply:<tweak id>", "nav:<page>", or empty for none.
    pub action: String,
    pub action_label: String,
    pub cost: i32,
}

impl Finding {
    fn new(severity: Severity, title: impl Into<String>, detail: impl Into<String>, cost: i32) -> Finding {
        Finding { severity, title: title.into(), detail: detail.into(), action: String::new(), action_label: String::new(), cost }
    }
    fn action(mut self, action: impl Into<String>, label: &str) -> Finding {
        self.action = action.into();
        self.action_label = label.into();
        self
    }
}

/// Checks that don't depend on the tweaks: memory, drives, Memory Integrity. Run on a worker thread.
pub fn hardware(specs: &Specs) -> Vec<Finding> {
    let mut out = Vec::new();
    let gb = specs.ram_bytes as f64 / 1024f64.powi(3);
    if gb > 0.0 && gb < 15.0 {
        out.push(
            Finding::new(Severity::Suggestion, format!("{gb:.0} GB of RAM"), "Many current games want 16 GB. Close browsers and launchers while playing; the Memory page shows what's using RAM.", 8)
                .action("nav:memory", "Open Memory"),
        );
    }
    if let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() {
        let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_uppercase();
        let mut seen = std::collections::HashSet::new();
        for d in disks.iter() {
            let root = d.mount_point().to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_uppercase();
            // Drive letters only (C:, D:…).
            let letter = root.len() == 2 && root.ends_with(':');
            if !letter || d.is_removable() || d.total_space() == 0 || !seen.insert(root.clone()) {
                continue;
            }
            if root == windows && d.kind() == sysinfo::DiskKind::HDD {
                out.push(Finding::new(
                    Severity::Warning,
                    "Windows is on a hard disk",
                    "A hard disk makes everything slower to load and causes stutter when games stream data. An SSD is the biggest upgrade for responsiveness.",
                    10,
                ));
            }
            if (d.available_space() as f64) < d.total_space() as f64 * 0.08 {
                out.push(
                    Finding::new(
                        Severity::Suggestion,
                        format!("Drive {root} is almost full ({} free)", bytes(d.available_space())),
                        "Very full drives slow down updates and shader caching. Free some space or move games to an emptier drive.",
                        4,
                    )
                    .action("nav:maintenance", "Clean up"),
                );
            }
        }
    }
    let hvci = reg::read(Hive::LocalMachine, r"SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity", "Enabled").and_then(|v| v.as_number());
    if hvci == Some(1) {
        out.push(Finding::new(
            Severity::Info,
            "Memory Integrity (Core isolation) is on",
            "It protects Windows from malicious drivers and can cost a few percent in some games. Revka leaves it on: turning it off is a security trade-off only you should make, in Windows Security, Device security.",
            0,
        ));
    }
    out
}

/// Tweaks that change how games run, suggested for this PC and not applied yet.
fn counts(t: &Tweak) -> bool {
    matches!(t.category.as_str(), "gaming" | "graphics" | "display" | "input" | "power" | "background") && t.risk == "safe" && !matches!(t.id.as_str(), "fast-startup" | "hibernation")
}

/// The score (5 to 100), its verdict, and the findings, most serious first.
pub fn report(tweaks: &[Tweak], status: &[Option<Status>], hardware: &[Finding]) -> (i32, &'static str, Vec<Finding>) {
    let mut findings: Vec<Finding> = hardware.to_vec();
    for (t, s) in tweaks.iter().zip(status) {
        let Some(s) = s else { continue };
        if s.state != State::NotApplied || !s.recommended || !counts(t) {
            continue;
        }
        let cost = if t.id == "display-refresh" {
            15
        } else {
            match t.impact.as_str() {
                "high" => 8,
                "medium" => 5,
                _ => 2,
            }
        };
        let severity = if t.id == "display-refresh" { Severity::Warning } else { Severity::Suggestion };
        let detail = s.note.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| t.summary.clone());
        findings.push(Finding::new(severity, t.title.clone(), detail, cost).action(format!("apply:{}", t.id), "Apply"));
    }
    let penalty: i32 = findings.iter().map(|f| f.cost).sum();
    if findings.is_empty() {
        findings.push(Finding::new(Severity::Good, "Everything looks good", "No problems found.", 0));
    }
    findings.sort_by(|a, b| b.severity.cmp(&a.severity));
    let score = (100 - penalty).clamp(5, 100);
    let verdict = match score {
        90.. => "Ready to play",
        75.. => "Good, with a few easy wins",
        55.. => "Needs some attention",
        _ => "Several things are holding games back",
    };
    (score, verdict, findings)
}

fn bytes(b: u64) -> String {
    let gb = b as f64 / 1024f64.powi(3);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", b as f64 / 1024f64.powi(2))
    }
}
