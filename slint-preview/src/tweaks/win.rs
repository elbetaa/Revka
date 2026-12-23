//! Windows pieces the tweaks use: running Windows' own tools, power plans and settings, display
//! modes, and what this PC is (Windows build, laptop or desktop, graphics cards, memory).

use std::process::Command;
use std::time::Duration;

pub struct Output {
    pub ok: bool,
    pub text: String,
}

/// Runs a program with no window and waits for it (up to `timeout`).
pub fn run(exe: &str, args: &[&str], timeout: Duration) -> Output {
    let mut c = Command::new(exe);
    c.args(args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let Ok(mut child) = c.spawn() else { return Output { ok: false, text: format!("Couldn't start {exe}.") } };
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                return Output { ok: false, text: format!("{exe} did not finish in time.") };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => return Output { ok: false, text: e.to_string() },
        }
    }
    match child.wait_with_output() {
        Ok(o) => Output { ok: o.status.success(), text: format!("{}{}", decode(&o.stdout), decode(&o.stderr)) },
        Err(e) => Output { ok: false, text: e.to_string() },
    }
}

/// Windows' console tools write in the OEM code page; UTF-8 covers English output.
fn decode(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

pub fn system_tool(name: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    format!("{root}\\System32\\{name}")
}

pub fn powershell(script: &str, timeout: Duration) -> Output {
    let exe = system_tool("WindowsPowerShell\\v1.0\\powershell.exe");
    run(&exe, &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script], timeout)
}

// ---------------------------------------------------------------- What this PC is

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

#[derive(Clone, Debug)]
pub struct Gpu {
    pub name: String,
    pub vendor: Vendor,
    pub integrated: bool,
}

#[derive(Clone, Debug)]
pub struct Specs {
    pub build: u32,
    pub laptop: bool,
    pub ram_bytes: u64,
    pub gpus: Vec<Gpu>,
}

impl Specs {
    pub fn windows11(&self) -> bool {
        self.build >= 22000
    }
    pub fn primary_gpu(&self) -> Option<&Gpu> {
        self.gpus.iter().find(|g| !g.integrated).or_else(|| self.gpus.first())
    }
}

pub fn specs() -> Specs {
    #[cfg(windows)]
    {
        use super::reg::{read, Hive};
        let build = read(Hive::LocalMachine, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber")
            .and_then(|v| v.as_text().and_then(|s| s.parse().ok()))
            .unwrap_or(0);
        let laptop = unsafe {
            let mut s = windows::Win32::System::Power::SYSTEM_POWER_STATUS::default();
            windows::Win32::System::Power::GetSystemPowerStatus(&mut s).is_ok() && s.BatteryFlag != 128 && s.BatteryFlag != 255
        };
        let ram_bytes = unsafe {
            let mut m = windows::Win32::System::SystemInformation::MEMORYSTATUSEX { dwLength: std::mem::size_of::<windows::Win32::System::SystemInformation::MEMORYSTATUSEX>() as u32, ..Default::default() };
            if windows::Win32::System::SystemInformation::GlobalMemoryStatusEx(&mut m).is_ok() {
                m.ullTotalPhys
            } else {
                0
            }
        };
        Specs { build, laptop, ram_bytes, gpus: gpus() }
    }
    #[cfg(not(windows))]
    {
        // A pretend desktop PC, for trying the pages off Windows.
        Specs { build: 26100, laptop: false, ram_bytes: 32 << 30, gpus: vec![Gpu { name: "NVIDIA GeForce RTX 4070".into(), vendor: Vendor::Nvidia, integrated: false }] }
    }
}

#[cfg(windows)]
fn gpus() -> Vec<Gpu> {
    use windows::Win32::Graphics::Dxgi::*;
    let mut out = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let len = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..len]);
            let vendor = match desc.VendorId {
                0x10DE => Vendor::Nvidia,
                0x1002 | 0x1022 => Vendor::Amd,
                0x8086 => Vendor::Intel,
                _ => Vendor::Other,
            };
            out.push(Gpu { name, vendor, integrated: desc.DedicatedVideoMemory < (768 << 20) });
        }
    }
    out
}

// ---------------------------------------------------------------- Power plans (powercfg)

pub const BALANCED: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
pub const HIGH_PERFORMANCE: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
pub const ULTIMATE: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";

#[derive(Clone, Debug)]
pub struct Plan {
    pub id: String,
    pub name: String,
    pub active: bool,
}

/// The first GUID in a line: (where it starts, the GUID in lower case).
pub fn find_guid(s: &str) -> Option<(usize, String)> {
    let b = s.as_bytes();
    let shape = |i: usize| -> bool {
        (0..36).all(|k| {
            let c = b[i + k];
            if [8, 13, 18, 23].contains(&k) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
    };
    (0..b.len().saturating_sub(35)).find(|&i| shape(i)).map(|i| (i, s[i..i + 36].to_ascii_lowercase()))
}

pub fn plans() -> Vec<Plan> {
    let o = run(&system_tool("powercfg.exe"), &["/list"], Duration::from_secs(20));
    o.text
        .lines()
        .filter_map(|l| {
            let (start, id) = find_guid(l)?;
            let rest = l[start + 36..].trim();
            let active = rest.ends_with('*');
            let name = rest.trim_end_matches('*').trim().trim_start_matches('(').trim_end_matches(')').to_string();
            Some(Plan { id, name, active })
        })
        .collect()
}

pub fn is_high_performance(p: &Plan) -> bool {
    let n = p.name.to_ascii_lowercase();
    p.id == HIGH_PERFORMANCE || p.id == ULTIMATE || (n.contains("performance") && !n.contains("balanced"))
}

pub fn set_plan(id: &str) -> bool {
    run(&system_tool("powercfg.exe"), &["/setactive", id], Duration::from_secs(20)).ok
}

/// The High performance plan's id, making it from Windows' template if it's hidden; and whether it was made.
pub fn ensure_high_performance() -> Option<(String, bool)> {
    let list = plans();
    if let Some(p) = list.iter().find(|p| p.id == HIGH_PERFORMANCE || p.id == ULTIMATE).or_else(|| list.iter().find(|p| is_high_performance(p))) {
        return Some((p.id.clone(), false));
    }
    let o = run(&system_tool("powercfg.exe"), &["/duplicatescheme", HIGH_PERFORMANCE], Duration::from_secs(20));
    find_guid(&o.text).map(|(_, id)| (id, true))
}

pub fn delete_plan(id: &str) {
    run(&system_tool("powercfg.exe"), &["/delete", id], Duration::from_secs(20));
}

// ---------------------------------------------------------------- One setting of the active plan

#[cfg(windows)]
fn guid(s: &str) -> windows::core::GUID {
    windows::core::GUID::from_u128(u128::from_str_radix(&s.replace('-', ""), 16).unwrap_or(0))
}

pub fn power_read(sub: &str, setting: &str) -> Option<u32> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Power::*;
        let mut scheme: *mut windows::core::GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut scheme).0 != 0 || scheme.is_null() {
            return None;
        }
        let mut v = 0u32;
        let r = PowerReadACValueIndex(None, Some(scheme), Some(&guid(sub)), Some(&guid(setting)), &mut v);
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(scheme as _)));
        (r.0 == 0).then_some(v)
    }
    #[cfg(not(windows))]
    {
        let _ = (sub, setting);
        None
    }
}

pub fn power_write(sub: &str, setting: &str, value: u32) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Power::*;
        let mut scheme: *mut windows::core::GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut scheme).0 != 0 || scheme.is_null() {
            return Err("Couldn't read the power plan.".into());
        }
        let r = PowerWriteACValueIndex(None, scheme, Some(&guid(sub)), Some(&guid(setting)), value);
        let _ = PowerSetActiveScheme(None, Some(scheme));
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(scheme as _)));
        if r.0 == 0 {
            Ok(())
        } else {
            Err("Windows didn't accept the power setting.".into())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (sub, setting, value);
        Err("Only on Windows.".into())
    }
}

// ---------------------------------------------------------------- Displays

#[derive(Clone, Debug)]
pub struct Display {
    pub device: String,
    pub name: String,
    pub hz: u32,
    pub max_hz: u32,
}

pub fn displays() -> Vec<Display> {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::Graphics::Gdi::*;
        let mut out = Vec::new();
        let mut i = 0;
        loop {
            let mut ad = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            if !EnumDisplayDevicesW(PCWSTR::null(), i, &mut ad, 0).as_bool() {
                break;
            }
            i += 1;
            if (ad.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP).0 == 0 {
                continue;
            }
            let dev = PCWSTR(ad.DeviceName.as_ptr());
            let mut cur = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            if !EnumDisplaySettingsW(dev, ENUM_CURRENT_SETTINGS, &mut cur).as_bool() {
                continue;
            }
            let mut max = cur.dmDisplayFrequency;
            let mut m = 0;
            loop {
                let mut c = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
                if !EnumDisplaySettingsW(dev, ENUM_DISPLAY_SETTINGS_MODE(m), &mut c).as_bool() {
                    break;
                }
                m += 1;
                let interlaced = c.Anonymous2.dmDisplayFlags & 0x2 != 0;
                if c.dmPelsWidth == cur.dmPelsWidth && c.dmPelsHeight == cur.dmPelsHeight && c.dmBitsPerPel == cur.dmBitsPerPel && !interlaced {
                    max = max.max(c.dmDisplayFrequency);
                }
            }
            let mut mon = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
            let text = |w: &[u16]| String::from_utf16_lossy(&w[..w.iter().position(|c| *c == 0).unwrap_or(w.len())]);
            let mut name = if EnumDisplayDevicesW(dev, 0, &mut mon, 0).as_bool() { text(&mon.DeviceString) } else { text(&ad.DeviceString) };
            if name.trim().is_empty() || name.contains("Generic") {
                name = format!("Display {}", out.len() + 1);
            }
            out.push(Display { device: text(&ad.DeviceName), name, hz: cur.dmDisplayFrequency, max_hz: max });
        }
        out
    }
    #[cfg(not(windows))]
    {
        vec![Display { device: "\\\\.\\DISPLAY1".into(), name: "Demo monitor".into(), hz: 60, max_hz: 144 }]
    }
}

pub fn set_refresh(device: &str, hz: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::core::HSTRING;
        use windows::Win32::Graphics::Gdi::*;
        let dev = HSTRING::from(device);
        let mut cur = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if !EnumDisplaySettingsW(&dev, ENUM_CURRENT_SETTINGS, &mut cur).as_bool() {
            return false;
        }
        cur.dmDisplayFrequency = hz;
        cur.dmFields = DM_DISPLAYFREQUENCY;
        ChangeDisplaySettingsExW(&dev, Some(&cur), None, CDS_UPDATEREGISTRY, None) == DISP_CHANGE_SUCCESSFUL
    }
    #[cfg(not(windows))]
    {
        let _ = (device, hz);
        false
    }
}

/// Tells Windows the mouse acceleration values changed, so they apply at once.
pub fn apply_mouse(threshold1: i32, threshold2: i32, speed: i32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let mut v = [threshold1, threshold2, speed];
        let _ = SystemParametersInfoW(SPI_SETMOUSE, 0, Some(v.as_mut_ptr() as *mut _), SPIF_UPDATEINIFILE | SPIF_SENDCHANGE);
    }
    #[cfg(not(windows))]
    {
        let _ = (threshold1, threshold2, speed);
    }
}

/// Restarts File Explorer, for settings that only show after it starts again.
pub fn restart_explorer() {
    #[cfg(windows)]
    {
        let _ = run(&system_tool("taskkill.exe"), &["/f", "/im", "explorer.exe"], Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(800));
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let _ = Command::new(format!("{root}\\explorer.exe")).spawn();
    }
}
