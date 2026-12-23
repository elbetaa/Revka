//! Maintenance's other tabs: what fills a drive, how old the drivers are, how long Windows takes to
//! start, and backups (Revka's own settings and Windows restore points).

use crate::tweaks::reg::{self, Hive};
use crate::tweaks::win::{powershell, system_tool};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub fn bytes(b: u64) -> String {
    let b = b as f64;
    let k = 1024f64;
    if b >= k.powi(4) {
        format!("{:.2} TB", b / k.powi(4))
    } else if b >= k.powi(3) {
        format!("{:.1} GB", b / k.powi(3))
    } else if b >= k.powi(2) {
        format!("{:.0} MB", b / k.powi(2))
    } else {
        format!("{:.0} KB", b / k)
    }
}

/// The command of the program set to open folders, when it isn't File Explorer (a replacement
/// file manager such as RustyFiles or Files): Windows' own way of opening a folder hands it
/// the folder badly or not at all, so Revka starts it with the folder itself.
#[cfg(windows)]
fn folder_app() -> Option<String> {
    use crate::tweaks::reg::{read, Hive};
    for hive in [Hive::CurrentUser, Hive::LocalMachine] {
        for class in ["Directory", "Folder"] {
            let base = format!(r"Software\Classes\{class}\shell");
            let verb = read(hive, &base, "").and_then(|v| v.as_text().map(str::to_string)).filter(|v| !v.is_empty() && v.to_lowercase() != "none");
            let Some(verb) = verb.or_else(|| (class == "Folder").then(|| "open".to_string())) else { continue };
            let Some(cmd) = read(hive, &format!(r"{base}\{verb}\command"), "").and_then(|v| v.as_text().map(str::to_string)) else { continue };
            let low = cmd.to_lowercase();
            if cmd.trim().is_empty() || low.contains("explorer.exe") {
                continue;
            }
            return Some(cmd);
        }
    }
    None
}

/// Opens a folder in the user's file manager.
pub fn open_folder(dir: &str) {
    #[cfg(windows)]
    if let Some(cmd) = folder_app() {
        // "C:\...\app.exe" "%1" → the program, with the folder in place of %1 / %V / %L.
        let cmd = cmd.trim();
        let (exe, rest) = if let Some(r) = cmd.strip_prefix('"') {
            match r.find('"') {
                Some(i) => (r[..i].to_string(), r[i + 1..].to_string()),
                None => (r.to_string(), String::new()),
            }
        } else {
            match cmd.find(' ') {
                Some(i) => (cmd[..i].to_string(), cmd[i..].to_string()),
                None => (cmd.to_string(), String::new()),
            }
        };
        let mut args = rest.clone();
        let mut placed = false;
        for token in ["%1", "%V", "%v", "%L", "%l"] {
            if args.contains(token) {
                args = args.replace(token, dir);
                placed = true;
            }
        }
        if !placed {
            args = format!("{args} \"{dir}\"");
        }
        let exe = std::env::var("SystemRoot").map(|r| exe.replace("%SystemRoot%", &r)).unwrap_or(exe);
        use std::os::windows::process::CommandExt;
        if std::process::Command::new(&exe).raw_arg(args.trim()).spawn().is_ok() {
            return;
        }
    }
    shell_open(dir);
}

/// Opens a file, folder, web page or settings page the way double-clicking it would (folders in
/// the user's file manager).
pub fn open(target: &str) {
    if std::path::Path::new(target).is_dir() {
        open_folder(target);
    } else {
        shell_open(target);
    }
}

fn shell_open(target: &str) {
    #[cfg(windows)]
    unsafe {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
    }
    #[cfg(not(windows))]
    {
        let _ = target;
    }
}

/// Opens File Explorer with the item selected (or the user's file manager at its folder).
pub fn show_in_explorer(path: &str) {
    #[cfg(windows)]
    {
        if folder_app().is_some() {
            if let Some(dir) = std::path::Path::new(path).parent() {
                open_folder(&dir.display().to_string());
                return;
            }
        }
        let _ = std::process::Command::new(system_tool("..\\explorer.exe")).arg(format!("/select,{path}")).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

// ---------------------------------------------------------------- Disk space

#[derive(Clone, Debug)]
pub struct Drive {
    pub root: String,
    pub total: u64,
    pub free: u64,
}

pub fn drives() -> Vec<Drive> {
    let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() else { return Vec::new() };
    let mut out: Vec<Drive> = Vec::new();
    for d in disks.iter() {
        let root = d.mount_point().to_string_lossy().to_string();
        if d.total_space() == 0 || out.iter().any(|o| o.root == root) {
            continue;
        }
        #[cfg(not(windows))]
        if root != "/" {
            continue;
        }
        out.push(Drive { root, total: d.total_space(), free: d.available_space() });
    }
    out.sort_by(|a, b| a.root.cmp(&b.root));
    out
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub bytes: u64,
    pub folder: bool,
    /// Files inside (folders only).
    pub files: u64,
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// A folder's size and file count, following no links (so nothing is counted twice).
fn measure(p: &Path, counted: &AtomicU64) -> (u64, u64) {
    let Ok(dir) = std::fs::read_dir(p) else { return (0, 0) };
    let (mut size, mut files) = (0u64, 0u64);
    for e in dir.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() {
            let (s, f) = measure(&e.path(), counted);
            size += s;
            files += f;
        } else {
            size += meta.len();
            files += 1;
            counted.fetch_add(meta.len(), Ordering::Relaxed);
        }
    }
    (size, files)
}

/// What's directly inside a folder, biggest first. `counted` grows as it measures, for progress.
pub fn list_folder(p: &str, counted: Arc<AtomicU64>) -> Vec<Entry> {
    let Ok(dir) = std::fs::read_dir(p) else { return Vec::new() };
    let mut out = Vec::new();
    for e in dir.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        if is_link(&meta) {
            continue;
        }
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if meta.is_dir() {
            let (bytes, files) = measure(&path, &counted);
            out.push(Entry { name, path: path.display().to_string(), bytes, folder: true, files });
        } else {
            counted.fetch_add(meta.len(), Ordering::Relaxed);
            out.push(Entry { name, path: path.display().to_string(), bytes: meta.len(), folder: false, files: 0 });
        }
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    out
}

/// Drive roots, Windows and the main system folders themselves: shown, never offered for the Recycle Bin.
pub fn protected(path: &str) -> bool {
    let full = path.trim_end_matches(['\\', '/']).to_ascii_lowercase();
    if full.len() <= 2 || full == "/" {
        return true;
    }
    let root = full.get(..2).unwrap_or("").to_string();
    let env = |n: &str| std::env::var(n).unwrap_or_default().trim_end_matches('\\').to_ascii_lowercase();
    let windows = env("SystemRoot");
    let keep = [
        windows.clone(),
        env("ProgramFiles"),
        env("ProgramFiles(x86)"),
        env("ProgramData"),
        env("USERPROFILE"),
        format!("{root}\\users"),
        format!("{root}\\pagefile.sys"),
        format!("{root}\\hiberfil.sys"),
        format!("{root}\\swapfile.sys"),
        format!("{root}\\system volume information"),
        format!("{root}\\recovery"),
        format!("{root}\\$recycle.bin"),
    ];
    keep.iter().any(|k| !k.is_empty() && full == *k) || (!windows.is_empty() && full.starts_with(&format!("{windows}\\")))
}

// ---------------------------------------------------------------- Drivers

#[derive(Clone, Debug)]
pub struct Driver {
    pub device: String,
    pub class: String,
    pub provider: String,
    pub version: String,
    /// "YYYY-MM-DD".
    pub date: String,
}

impl Driver {
    pub fn age_days(&self) -> Option<i64> {
        let y: i64 = self.date.get(0..4)?.parse().ok()?;
        let m: i64 = self.date.get(5..7)?.parse().ok()?;
        let d: i64 = self.date.get(8..10)?.parse().ok()?;
        let then = days_from_civil(y, m, d);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64 / 86_400;
        Some(now - then)
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn class_name(c: &str) -> &'static str {
    match c.to_ascii_uppercase().as_str() {
        "DISPLAY" => "Graphics",
        "MEDIA" | "AUDIOENDPOINT" => "Sound",
        "NET" => "Network",
        "BLUETOOTH" => "Bluetooth",
        "SYSTEM" => "Chipset",
        "USB" => "USB",
        "HDC" | "SCSIADAPTER" | "DISKDRIVE" => "Storage",
        "HIDCLASS" | "MOUSE" | "KEYBOARD" => "Input",
        "CAMERA" | "IMAGE" => "Camera",
        "BIOMETRIC" => "Biometric",
        _ => "Other",
    }
}

/// Where to get newer drivers from a maker.
pub fn vendor_page(provider: &str) -> (&'static str, &'static str) {
    let p = provider.to_ascii_lowercase();
    if p.contains("nvidia") {
        ("NVIDIA drivers", "https://www.nvidia.com/Download/index.aspx")
    } else if p.contains("amd") || p.contains("advanced micro") {
        ("AMD drivers", "https://www.amd.com/en/support/download/drivers.html")
    } else if p.contains("intel") {
        ("Intel drivers", "https://www.intel.com/content/www/us/en/support/detect.html")
    } else if p.contains("realtek") {
        ("Realtek drivers", "https://www.realtek.com/Download/Index")
    } else {
        ("Windows Update", "ms-settings:windowsupdate")
    }
}

/// Every device's driver that didn't come with Windows (slow: PowerShell).
pub fn drivers() -> Result<Vec<Driver>, String> {
    let lines: Vec<String> = if cfg!(windows) {
        let o = powershell(
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_PnPSignedDriver | Where-Object { $_.DeviceName } | ForEach-Object { $d = if ($_.DriverDate) { $_.DriverDate.ToString('yyyy-MM-dd') } else { '' }; $_.DeviceName + '|' + $_.DeviceClass + '|' + $_.DriverProviderName + '|' + $_.DriverVersion + '|' + $d }",
            Duration::from_secs(90),
        );
        if !o.ok {
            return Err("Couldn't read the driver list.".into());
        }
        o.text.lines().map(str::to_string).collect()
    } else {
        vec![
            "NVIDIA GeForce RTX 4070|DISPLAY|NVIDIA|32.0.15.6094|2024-09-24".into(),
            "Realtek High Definition Audio|MEDIA|Realtek Semiconductor Corp.|6.0.9600.1|2023-11-02".into(),
            "Intel(R) Ethernet Controller I226-V|NET|Intel|2.1.4.3|2022-08-10".into(),
            "Intel(R) Wi-Fi 6E AX211|NET|Intel Corporation|23.60.0.10|2024-06-03".into(),
            "AMD SMBus|SYSTEM|Advanced Micro Devices, Inc|5.12.0.38|2019-05-13".into(),
        ]
    };
    let mut out: Vec<Driver> = Vec::new();
    for l in lines {
        let f: Vec<&str> = l.trim().split('|').collect();
        if f.len() < 5 || f[0].is_empty() {
            continue;
        }
        let provider = f[2].trim();
        // Windows' own drivers come and go with Windows Update.
        if provider.is_empty() || provider.eq_ignore_ascii_case("Microsoft") || provider.eq_ignore_ascii_case("(Standard system devices)") || provider.starts_with("(Standard") {
            continue;
        }
        let d = Driver { device: f[0].trim().into(), class: f[1].trim().into(), provider: provider.into(), version: f[3].trim().into(), date: f[4].trim().into() };
        if !out.iter().any(|o| o.device == d.device && o.version == d.version) {
            out.push(d);
        }
    }
    let order = |c: &str| ["Graphics", "Sound", "Network", "Chipset", "Storage", "Input", "Bluetooth", "USB", "Camera", "Biometric", "Other"].iter().position(|x| *x == class_name(c)).unwrap_or(99);
    out.sort_by(|a, b| order(&a.class).cmp(&order(&b.class)).then(a.device.cmp(&b.device)));
    Ok(out)
}

/// The graphics driver, from the registry (quick).
pub fn gpu_driver() -> Option<Driver> {
    const CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let text = |p: &str, n: &str| reg::read(Hive::LocalMachine, p, n).and_then(|v| v.as_text().map(str::to_string)).unwrap_or_default();
    reg::subkeys(Hive::LocalMachine, CLASS)
        .into_iter()
        .filter(|k| k.chars().all(|c| c.is_ascii_digit()))
        .map(|k| format!(r"{CLASS}\{k}"))
        .map(|p| {
            // "9-24-2024" → "2024-09-24".
            let raw = text(&p, "DriverDate");
            let parts: Vec<&str> = raw.split('-').collect();
            let date = if parts.len() == 3 { format!("{}-{:0>2}-{:0>2}", parts[2], parts[0], parts[1]) } else { String::new() };
            Driver { device: text(&p, "DriverDesc"), class: "DISPLAY".into(), provider: text(&p, "ProviderName"), version: text(&p, "DriverVersion"), date }
        })
        .filter(|d| !d.device.is_empty() && !d.provider.eq_ignore_ascii_case("Microsoft"))
        .max_by_key(|d| d.provider.to_ascii_lowercase().contains("intel") as u8 ^ 1)
}

// ---------------------------------------------------------------- Backup

/// Revka's own files: settings and the record of changes.
fn data_files() -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    if let Some(a) = std::env::var_os("APPDATA").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(PathBuf::from)) {
        out.push((a.join("Revka").join("settings-v2.json"), "settings-v2.json"));
    }
    out.push((crate::tweaks::journal::Journal::path(), "changes.json"));
    out
}

pub fn backup_folder() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
    home.join("Documents").join("Revka backups")
}

#[derive(Clone, Debug)]
pub struct Backup {
    pub name: String,
    pub path: PathBuf,
}

pub fn backups() -> Vec<Backup> {
    let Ok(dir) = std::fs::read_dir(backup_folder()) else { return Vec::new() };
    let mut out: Vec<Backup> = dir.flatten().filter(|e| e.path().is_dir()).map(|e| Backup { name: e.file_name().to_string_lossy().to_string(), path: e.path() }).collect();
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

pub fn back_up(stamp: &str) -> Result<String, String> {
    let dest = backup_folder().join(format!("Revka backup {stamp}"));
    std::fs::create_dir_all(&dest).map_err(|e| format!("Couldn't make the backup folder: {e}"))?;
    let mut n = 0;
    for (src, name) in data_files() {
        if src.exists() {
            std::fs::copy(&src, dest.join(name)).map_err(|e| format!("Couldn't copy {name}: {e}"))?;
            n += 1;
        }
    }
    if n == 0 {
        return Err("Revka has nothing saved yet.".into());
    }
    Ok(dest.display().to_string())
}

pub fn restore(from: &Path) -> Result<(), String> {
    let mut n = 0;
    for (dest, name) in data_files() {
        let mut src = from.join(name);
        // Backups made by the previews.
        if !src.exists() && name == "settings-v2.json" {
            src = from.join("rust-preview.json");
        }
        if src.exists() {
            if let Some(dir) = dest.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            std::fs::copy(&src, &dest).map_err(|e| format!("Couldn't restore {name}: {e}"))?;
            n += 1;
        }
    }
    if n == 0 {
        Err("That backup is empty.".into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct RestorePoint {
    pub description: String,
    pub when: String,
}

pub fn restore_points() -> Result<Vec<RestorePoint>, String> {
    if !cfg!(windows) {
        return Ok(vec![RestorePoint { description: "Windows Update".into(), when: "2026-12-12T03:10".into() }]);
    }
    let o = powershell(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-ComputerRestorePoint -ErrorAction Stop | ForEach-Object { $_.Description + '|' + [Management.ManagementDateTimeConverter]::ToDateTime($_.CreationTime).ToString('yyyy-MM-ddTHH:mm') }",
        Duration::from_secs(60),
    );
    if !o.ok {
        return Err("Couldn't read the restore points. System Protection may be off.".into());
    }
    let mut out: Vec<RestorePoint> = o.text.lines().filter_map(|l| l.trim().rsplit_once('|')).map(|(d, w)| RestorePoint { description: d.into(), when: w.into() }).collect();
    out.reverse();
    Ok(out)
}

pub fn create_restore_point() -> Result<(), String> {
    if !cfg!(windows) {
        std::thread::sleep(Duration::from_secs(1));
        return Ok(());
    }
    let o = powershell("Checkpoint-Computer -Description 'Revka' -RestorePointType MODIFY_SETTINGS -ErrorAction Stop *>&1", Duration::from_secs(240));
    let t = o.text.to_ascii_lowercase();
    if !o.ok || t.contains("error") || t.contains("cannot") {
        if t.contains("1440") || t.contains("already been created") || t.contains("past 1440") {
            return Err("Windows makes at most one restore point a day, and there's already one from today.".into());
        }
        if t.contains("disabled") || t.contains("turned off") || t.contains("0x80042306") || t.contains("service cannot be started") {
            return Err("System Protection is off. Turn it on in System Protection (button above), then try again.".into());
        }
        return Err(o.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Windows couldn't make a restore point.").to_string());
    }
    Ok(())
}

/// "2026-12-19T09:12" → "19 Dec 2026, 09:12".
pub fn when(t: &str) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let num = |a: usize, b: usize| t.get(a..b).and_then(|v| v.parse::<usize>().ok());
    match (num(0, 4), num(5, 7), num(8, 10), t.get(11..16)) {
        (Some(y), Some(m), Some(d), Some(hm)) if (1..=12).contains(&m) => format!("{d} {} {y}, {hm}", MONTHS[m - 1]),
        (Some(y), Some(m), Some(d), None) if (1..=12).contains(&m) => format!("{d} {} {y}", MONTHS[m - 1]),
        _ => t.to_string(),
    }
}

/// Now as "2026-12-19 18-40" (safe in a folder name).
pub fn stamp() -> String {
    #[cfg(windows)]
    unsafe {
        let t = windows::Win32::System::SystemInformation::GetLocalTime();
        return format!("{:04}-{:02}-{:02} {:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute);
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        format!("{}", s)
    }
}
