//! Maintenance: clean up what games, drivers, apps and Windows leave behind (to the Recycle Bin),
//! and one-click repairs that turn things back on or restart them. Nothing here removes programs.

use crate::tweaks::win::{powershell, run, system_tool};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub category: String,
    pub name: String,
    pub path: String,
    pub bytes: u64,
    /// Ticked by default.
    pub safe: bool,
    pub detail: String,
}

fn size(p: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(p) else { return 0 };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(p).map(|d| d.flatten().map(|e| size(&e.path())).sum()).unwrap_or(0)
}

fn entries(p: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(p).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
}

fn older_than_a_day(p: &Path) -> bool {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > Duration::from_secs(86_400))
}

fn env(name: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_default())
}

fn add(items: &mut Vec<Item>, category: &str, name: &str, path: PathBuf, safe: bool, detail: &str) {
    if !path.is_dir() {
        return;
    }
    let bytes = size(&path);
    if bytes > 0 {
        items.push(Item { category: category.into(), name: name.into(), path: path.display().to_string(), bytes, safe, detail: detail.into() });
    }
}

fn steam_root() -> Option<PathBuf> {
    use crate::tweaks::reg::{read, Hive};
    read(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath").and_then(|v| v.as_text().map(|s| PathBuf::from(s.replace('/', "\\"))))
}

fn steam_libraries() -> Vec<PathBuf> {
    let Some(root) = steam_root() else { return Vec::new() };
    let mut libs = vec![root.clone()];
    if let Ok(text) = std::fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf")) {
        for line in text.lines() {
            let l = line.trim();
            if l.starts_with("\"path\"") {
                if let Some(p) = l.split('"').nth(3) {
                    let p = PathBuf::from(p.replace("\\\\", "\\"));
                    if !libs.contains(&p) {
                        libs.push(p);
                    }
                }
            }
        }
    }
    libs
}

pub const TEMP: &str = "Temporary files";
pub const BIN: &str = "Recycle Bin";
const APP_CACHES: &str = "App caches";

/// Looks for leftovers. Takes a few seconds (folder sizes).
pub fn scan() -> Vec<Item> {
    let mut items = Vec::new();
    let local = env("LOCALAPPDATA");
    let roaming = env("APPDATA");
    let windows = env("SystemRoot");
    let drive = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())));
    add(&mut items, "Driver installers", "NVIDIA", drive.join("NVIDIA"), true, "Unpacked NVIDIA driver installers. Not needed after installing.");
    add(&mut items, "Driver installers", "AMD", drive.join("AMD"), true, "Unpacked AMD driver installers. Not needed after installing.");
    add(&mut items, "Driver installers", "Intel", drive.join("Intel"), false, "Intel driver files. Usually safe; check before removing.");
    add(&mut items, "Crash dumps", "App crash dumps", local.join("CrashDumps"), true, "Memory dumps written when programs crash.");
    add(&mut items, "Crash dumps", "Windows error reports", local.join(r"Microsoft\Windows\WER\ReportArchive"), true, "Copies of error reports already sent.");
    let temp = std::env::temp_dir();
    let old: Vec<PathBuf> = entries(&temp).into_iter().filter(|e| older_than_a_day(e)).collect();
    let temp_size: u64 = old.iter().map(|p| size(p)).sum();
    if temp_size > 0 {
        items.push(Item {
            category: TEMP.into(),
            name: format!("{} files and folders older than a day", old.len()),
            path: temp.display().to_string(),
            bytes: temp_size,
            safe: true,
            detail: "Left behind by installers and programs. Newer ones are kept in case they're still in use.".into(),
        });
    }
    for lib in steam_libraries() {
        add(&mut items, "Steam", "Unfinished downloads", lib.join(r"steamapps\downloading"), false, "Pending or abandoned game downloads. Removing restarts those downloads.");
        add(&mut items, "Steam", "Shader pre-caches", lib.join(r"steamapps\shadercache"), false, "Steam downloads these again when needed (first launch may stutter).");
    }
    if let Some(root) = steam_root() {
        add(&mut items, "Steam", "Logs", root.join("logs"), true, "Steam log files.");
    }
    add(&mut items, "Epic Games", "Logs", local.join(r"EpicGamesLauncher\Saved\Logs"), true, "Epic launcher log files.");

    // Browser and app caches.
    let browser = "Pages load a little slower the first time. Cookies, history and logins stay. Close the browser first for the most space.";
    for (name, data) in [("Chrome", r"Google\Chrome\User Data"), ("Edge", r"Microsoft\Edge\User Data"), ("Brave", r"BraveSoftware\Brave-Browser\User Data"), ("Vivaldi", r"Vivaldi\User Data")] {
        for profile in entries(&local.join(data)) {
            let p = profile.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
            if p != "Default" && !p.starts_with("Profile ") {
                continue;
            }
            let label = if p == "Default" { name.to_string() } else { format!("{name} ({p})") };
            add(&mut items, APP_CACHES, &format!("{label} cache"), profile.join("Cache"), false, browser);
            add(&mut items, APP_CACHES, &format!("{label} code cache"), profile.join("Code Cache"), false, browser);
        }
    }
    for (n, d) in [("Opera", "Opera Stable"), ("Opera GX", "Opera GX Stable")] {
        add(&mut items, APP_CACHES, &format!("{n} cache"), local.join("Opera Software").join(d).join("Cache"), false, browser);
    }
    for profile in entries(&local.join(r"Mozilla\Firefox\Profiles")) {
        add(&mut items, APP_CACHES, "Firefox cache", profile.join("cache2"), false, browser);
    }
    let app = "Rebuilt automatically when the app runs. Close the app first for the most space.";
    for (dir, label) in [("discord", "Discord"), ("Slack", "Slack")] {
        for f in ["Cache", "Code Cache", "GPUCache"] {
            add(&mut items, APP_CACHES, &format!("{label} · {f}"), roaming.join(dir).join(f), false, app);
        }
    }
    add(&mut items, APP_CACHES, "Steam web cache", local.join(r"Steam\htmlcache"), false, app);
    add(&mut items, APP_CACHES, "Overwolf web cache", local.join(r"Overwolf\BrowserCache"), false, app);

    // Shader caches.
    let low = local.parent().map(|p| p.join("LocalLow")).unwrap_or_default();
    for (name, path) in [
        ("DirectX (Windows)", local.join("D3DSCache")),
        ("NVIDIA DirectX", local.join(r"NVIDIA\DXCache")),
        ("NVIDIA OpenGL/Vulkan", local.join(r"NVIDIA\GLCache")),
        ("NVIDIA (per user)", low.join(r"NVIDIA\PerDriverVersion\DXCache")),
        ("AMD DirectX", local.join(r"AMD\DxCache")),
        ("AMD DirectX 12", local.join(r"AMD\DxcCache")),
        ("AMD Vulkan", local.join(r"AMD\VkCache")),
        ("AMD OpenGL", local.join(r"AMD\GLCache")),
        ("Intel", low.join(r"Intel\ShaderCache")),
    ] {
        add(&mut items, "Shader caches", name, path, true, "Rebuilt automatically; games may stutter briefly the first time.");
    }

    add(&mut items, "Windows", "Windows Update downloads", windows.join(r"SoftwareDistribution\Download"), true, "Update files already installed. Files in use are skipped.");
    add(&mut items, "Windows", "Windows temporary files", windows.join("Temp"), true, "Windows' own temp folder. Files in use are skipped.");
    add(&mut items, "Windows", "Thumbnail and icon cache", local.join(r"Microsoft\Windows\Explorer"), true, "Picture previews File Explorer rebuilds when needed.");
    add(&mut items, "Windows", "Prefetch", windows.join("Prefetch"), false, "Windows' notes for starting programs faster. Rebuilt automatically; the first starts afterwards are slower.");

    if let Some((bytes, count)) = recycle_bin() {
        if bytes > 0 {
            items.push(Item { category: BIN.into(), name: "Empty the Recycle Bin".into(), path: "shell:RecycleBinFolder".into(), bytes, safe: false, detail: format!("{count} items. Deleted permanently.") });
        }
    }
    items
}

fn recycle_bin() -> Option<(u64, u64)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
        let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        SHQueryRecycleBinW(None, &mut info).ok()?;
        Some((info.i64Size as u64, info.i64NumItems as u64))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Moves a file or folder to the Recycle Bin.
pub fn recycle(p: &Path) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Shell::*;
        let from: Vec<u16> = p.as_os_str().to_string_lossy().encode_utf16().chain([0, 0]).collect();
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: windows::core::PCWSTR(from.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
            ..Default::default()
        };
        SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() && !p.exists()
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        true
    }
}

/// Cleans the chosen items. Returns (bytes freed, items done, files skipped because they're in use).
pub fn clean(items: &[Item]) -> (u64, usize, usize) {
    let (mut freed, mut done, mut skipped) = (0u64, 0usize, 0usize);
    for it in items {
        if it.category == BIN {
            #[cfg(windows)]
            unsafe {
                use windows::Win32::UI::Shell::SHEmptyRecycleBinW;
                if SHEmptyRecycleBinW(None, None, 0x7).is_ok() {
                    freed += it.bytes;
                    done += 1;
                }
            }
            continue;
        }
        let path = Path::new(&it.path);
        if !path.exists() {
            continue;
        }
        // Folders whose files can be in use are cleaned file by file; others as a whole.
        let targets: Vec<PathBuf> = if it.category == TEMP {
            entries(path).into_iter().filter(|e| older_than_a_day(e)).collect()
        } else if matches!(it.category.as_str(), "Shader caches" | "Windows" | APP_CACHES) {
            entries(path)
        } else {
            vec![path.to_path_buf()]
        };
        for t in targets {
            let s = size(&t);
            if recycle(&t) {
                freed += s;
            } else {
                skipped += 1;
            }
        }
        done += 1;
    }
    (freed, done, skipped)
}

pub struct Repair {
    pub id: &'static str,
    pub group: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub slow: bool,
}

pub const REPAIRS: [Repair; 17] = [
    Repair { id: "dev-bluetooth", group: "Devices", title: "Turn Bluetooth adapters back on", description: "Finds Bluetooth adapters that were switched off in Device Manager and turns them on.", slow: false },
    Repair { id: "dev-audio", group: "Devices", title: "Turn sound devices back on", description: "Speakers, headsets and microphones switched off in Device Manager or in Sound settings.", slow: false },
    Repair { id: "dev-camera", group: "Devices", title: "Turn cameras back on", description: "Webcams switched off in Device Manager.", slow: false },
    Repair { id: "dev-network", group: "Devices", title: "Turn network adapters back on", description: "Ethernet and Wi-Fi adapters switched off in Device Manager.", slow: false },
    Repair { id: "dev-input", group: "Devices", title: "Turn mice, keyboards and controllers back on", description: "Input devices switched off in Device Manager.", slow: false },
    Repair { id: "svc-audio", group: "Windows services", title: "Restart the sound services", description: "Fixes no sound or a missing device until the next restart.", slow: false },
    Repair { id: "svc-bluetooth", group: "Windows services", title: "Restart Bluetooth", description: "Fixes Bluetooth devices that won't connect or show up.", slow: false },
    Repair { id: "svc-wifi", group: "Windows services", title: "Restart Wi-Fi", description: "Fixes Wi-Fi that won't list networks or connect.", slow: false },
    Repair { id: "svc-camera", group: "Windows services", title: "Restart the camera service", description: "Fixes a webcam that shows black in every app.", slow: false },
    Repair { id: "svc-printer", group: "Windows services", title: "Restart printing", description: "Clears a stuck print queue.", slow: false },
    Repair { id: "svc-update", group: "Windows services", title: "Restart Windows Update", description: "Fixes updates stuck at 0% or not checking.", slow: false },
    Repair { id: "wu-reset", group: "Windows services", title: "Reset Windows Update completely", description: "When restarting it isn't enough: clears its downloads and catalogue and starts fresh. Your update history list is emptied; installed updates stay.", slow: true },
    Repair { id: "dns", group: "Windows", title: "Clear the DNS cache", description: "Fixes sites or game servers that stopped resolving after a network change.", slow: false },
    Repair { id: "time", group: "Windows", title: "Sync the clock", description: "A wrong clock breaks sign-in to games, stores and websites.", slow: false },
    Repair { id: "icons", group: "Windows", title: "Refresh icons", description: "Fixes blank or wrong icons on the desktop and in File Explorer.", slow: false },
    Repair { id: "winsock", group: "Windows", title: "Reset the network stack", description: "Fixes internet that stays broken after VPNs or other software changed network settings. Restart Windows afterwards.", slow: false },
    Repair { id: "windows-files", group: "Windows", title: "Repair Windows files", description: "Runs Windows' own repair (DISM and System File Checker). Takes 10 to 30 minutes; keep the PC on.", slow: true },
];

fn done(o: crate::tweaks::win::Output, ok: &str) -> String {
    if o.ok {
        ok.into()
    } else {
        format!("It didn't work: {}", o.text.trim())
    }
}

pub fn repair(id: &str) -> String {
    let devices = |classes: &[&str]| {
        let list = classes.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(",");
        let script = format!(
            "$n=0; foreach($c in @({list})) {{ Get-PnpDevice -Class $c -ErrorAction SilentlyContinue | Where-Object {{ $_.ConfigManagerErrorCode -eq 22 }} | ForEach-Object {{ Enable-PnpDevice -InstanceId $_.InstanceId -Confirm:$false -ErrorAction SilentlyContinue; $n++ }} }}; pnputil /scan-devices | Out-Null; $n"
        );
        let o = powershell(&script, Duration::from_secs(120));
        match o.text.lines().filter(|l| !l.trim().is_empty()).last().and_then(|l| l.trim().parse::<u32>().ok()) {
            Some(n) if n > 0 => format!("Turned {n} devices back on."),
            _ if o.ok => "None were switched off. Windows scanned for devices again.".into(),
            _ => format!("It didn't work: {}", o.text.trim()),
        }
    };
    let services = |names: &[&str]| {
        let list = names.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(",");
        let script = format!(
            "foreach($s in @({list})) {{ $svc=Get-Service -Name $s -ErrorAction SilentlyContinue; if($svc -and $svc.StartType -ne 'Disabled') {{ Restart-Service -Name $s -Force -ErrorAction SilentlyContinue; Start-Service -Name $s -ErrorAction SilentlyContinue }} }}"
        );
        done(powershell(&script, Duration::from_secs(120)), "Restarted.")
    };
    match id {
        "dev-bluetooth" => devices(&["Bluetooth"]),
        "dev-camera" => devices(&["Camera", "Image"]),
        "dev-audio" => devices(&["AudioEndpoint", "MEDIA"]),
        "dev-network" => devices(&["Net"]),
        "dev-input" => devices(&["HIDClass", "Mouse", "Keyboard"]),
        "svc-audio" => services(&["AudioEndpointBuilder", "Audiosrv"]),
        "svc-bluetooth" => services(&["bthserv"]),
        "svc-wifi" => services(&["WlanSvc"]),
        "svc-printer" => services(&["Spooler"]),
        "svc-camera" => services(&["FrameServer"]),
        "svc-update" => services(&["wuauserv", "BITS"]),
        "wu-reset" => {
            // From WinUtil's Windows Update reset (MIT), trimmed to what's safe to redo.
            let script = "$s = 'wuauserv','bits','cryptsvc','msiserver','usosvc'; Stop-Service $s -Force -ErrorAction SilentlyContinue; \
                $w = $env:SystemRoot; $t = Get-Date -Format yyyyMMddHHmmss; \
                if (Test-Path \"$w\\SoftwareDistribution\") { Rename-Item \"$w\\SoftwareDistribution\" \"SoftwareDistribution.old-$t\" -ErrorAction Stop }; \
                if (Test-Path \"$w\\System32\\catroot2\") { Rename-Item \"$w\\System32\\catroot2\" \"catroot2.old-$t\" -ErrorAction Stop }; \
                Start-Service $s -ErrorAction SilentlyContinue";
            done(powershell(script, Duration::from_secs(300)), "Windows Update reset. Check for updates again in Settings; the old folders were kept as .old in case you need them.")
        }
        "dns" => done(run(&system_tool("ipconfig.exe"), &["/flushdns"], Duration::from_secs(30)), "DNS cache cleared."),
        "time" => {
            powershell("Start-Service w32time -ErrorAction SilentlyContinue", Duration::from_secs(30));
            done(run(&system_tool("w32tm.exe"), &["/resync", "/force"], Duration::from_secs(30)), "Clock synced.")
        }
        "icons" => done(run(&system_tool("ie4uinit.exe"), &["-show"], Duration::from_secs(30)), "Icons refreshed."),
        "winsock" => done(run(&system_tool("netsh.exe"), &["winsock", "reset"], Duration::from_secs(60)), "Network stack reset. Restart Windows to finish."),
        "windows-files" => {
            let dism = run(&system_tool("dism.exe"), &["/Online", "/Cleanup-Image", "/RestoreHealth"], Duration::from_secs(3600));
            let sfc = run(&system_tool("sfc.exe"), &["/scannow"], Duration::from_secs(3600));
            if dism.ok && sfc.ok {
                "Finished. Windows checked its files and repaired any it found damaged.".into()
            } else {
                "Finished with warnings. Details are in C:\\Windows\\Logs\\CBS\\CBS.log.".into()
            }
        }
        _ => "Unknown repair.".into(),
    }
}
