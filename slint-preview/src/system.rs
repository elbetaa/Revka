//! What the window needs from Windows: light or dark mode, the accent colour, a title bar that
//! matches, and how much memory and CPU Revka uses itself.

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Whether Windows' apps use dark mode.
pub fn dark_mode() -> bool {
    #[cfg(windows)]
    {
        win::dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme").map_or(true, |v| v == 0)
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Windows' accent colour as 0xRRGGBB: the lighter shade for dark mode, the darker one for light mode.
pub fn accent(dark: bool) -> Option<u32> {
    #[cfg(windows)]
    {
        let palette = win::binary(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent", "AccentPalette")?;
        // Eight colours of 4 bytes (R, G, B, A): light 3, light 2, light 1, base, dark 1, dark 2, dark 3.
        let i = if dark { 1 } else { 4 } * 4;
        let p = palette.get(i..i + 3)?;
        Some((p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32)
    }
    #[cfg(not(windows))]
    {
        let _ = dark;
        None
    }
}

/// Makes the window's title bar dark or light to match the theme.
pub fn dark_title_bar(window: &slint::Window, dark: bool) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle();
        if let Ok(h) = handle.window_handle() {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                win::title_bar(w.hwnd.get(), dark);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (window, dark);
    }
}

/// Revka's own private memory (MB) and CPU use (% of the whole processor).
pub struct SelfUse {
    sys: System,
    me: Option<Pid>,
}

impl SelfUse {
    pub fn new() -> Self {
        Self { sys: System::new().expect("system information"), me: sysinfo::get_current_pid().ok() }
    }

    pub fn read(&mut self) -> (f64, f32) {
        let Some(me) = self.me else { return (0.0, 0.0) };
        self.sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[me]), true, ProcessRefreshKind::nothing().with_cpu());
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
        let cpu = self.sys.process(me).map_or(0.0, |p| p.cpu_usage() / cpus);
        (private_mb(me.as_u32()), cpu)
    }
}

/// Whether Revka runs with administrator rights (it asks for them when it starts).
pub fn is_admin() -> bool {
    #[cfg(windows)]
    {
        win::elevated()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The motherboard as Windows reports it, e.g. "ASUSTeK COMPUTER INC. ROG MAXIMUS Z790 DARK HERO".
pub fn board() -> (String, String) {
    #[cfg(windows)]
    {
        let key = r"HARDWARE\DESCRIPTION\System\BIOS";
        (win::machine_string(key, "BaseBoardManufacturer").unwrap_or_default(), win::machine_string(key, "BaseBoardProduct").unwrap_or_default())
    }
    #[cfg(not(windows))]
    {
        (String::new(), String::new())
    }
}

const TASK: &str = "Revka";
/// The task's names before: FrameCraft, the Rust previews, and Gamekit.
const OLD_TASKS: [&str; 3] = ["FrameCraft", "Gamekit (Rust preview)", "Gamekit"];

/// Whether the "start with Windows" task is there and starts this copy of Revka.
pub fn starts_with_windows() -> bool {
    #[cfg(windows)]
    {
        use crate::tweaks::win::{run, system_tool};
        let o = run(&system_tool("schtasks.exe"), &["/Query", "/TN", TASK, "/XML"], std::time::Duration::from_secs(10));
        let Ok(exe) = std::env::current_exe() else { return false };
        o.ok && o.text.to_lowercase().contains(&exe.display().to_string().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        run_hidden("schtasks.exe", &["/Query", "/TN", TASK]).is_some_and(|ok| ok)
    }
}

/// Moves an older "start with Windows" task (a preview's, or Gamekit's from before the rename) to
/// Revka's, if it starts this app (the C# Gamekit's task is left alone).
pub fn move_old_task() {
    // Revka's folder was moved or renamed: point the task at this copy.
    #[cfg(windows)]
    {
        use crate::tweaks::win::{run, system_tool};
        let o = run(&system_tool("schtasks.exe"), &["/Query", "/TN", TASK, "/XML"], std::time::Duration::from_secs(10));
        let cmd = o.text.split("<Command>").nth(1).and_then(|r| r.split("</Command>").next()).map(|c| c.trim().trim_matches('"').replace("&amp;", "&"));
        if o.ok && cmd.is_some_and(|c| !std::path::Path::new(&c).exists()) {
            set_start_with_windows(true);
        }
    }
    #[cfg(windows)]
    for old in OLD_TASKS {
        use crate::tweaks::win::{run, system_tool};
        let o = run(&system_tool("schtasks.exe"), &["/Query", "/TN", old, "/XML"], std::time::Duration::from_secs(10));
        let xml = o.text.to_lowercase();
        let ours = o.ok && (xml.contains("gamekit-slint") || xml.contains("framecraft") || xml.contains("revka"));
        if ours && set_start_with_windows(true) {
            let _ = run_hidden("schtasks.exe", &["/Delete", "/TN", old, "/F"]);
        }
    }
}

/// Starts Revka at sign-in with administrator rights through a Task Scheduler task, so Windows
/// doesn't ask for permission every time. Turning it off removes the task.
pub fn set_start_with_windows(on: bool) -> bool {
    if !on {
        return run_hidden("schtasks.exe", &["/Delete", "/TN", TASK, "/F"]).is_some_and(|ok| ok);
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let user = std::env::var("USERDOMAIN").map(|d| d + "\\").unwrap_or_default() + &std::env::var("USERNAME").unwrap_or_default();
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starts Revka when you sign in, with the rights it needs for the sensors.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT10S</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>"{exe}"</Command><Arguments>--startup</Arguments></Exec></Actions>
</Task>"#,
        user = esc(&user),
        exe = esc(&exe.display().to_string()),
    );
    let path = std::env::temp_dir().join("gamekit-task.xml");
    // Task Scheduler wants UTF-16 with a byte-order mark.
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let ok = run_hidden("schtasks.exe", &["/Create", "/TN", TASK, "/XML", &path.display().to_string(), "/F"]).is_some_and(|ok| ok);
    let _ = std::fs::remove_file(&path);
    ok
}

/// Opens a console window that installs the PawnIO driver with winget, so the user sees and answers
/// winget's and the driver installer's own prompts.
pub fn install_driver() -> Result<(), String> {
    let winget = std::env::var("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join(r"Microsoft\WindowsApps\winget.exe")).map_err(|e| e.to_string())?;
    if !winget.exists() {
        return Err("winget isn't on this PC. Download PawnIO from pawnio.eu instead.".into());
    }
    let mut c = std::process::Command::new("cmd.exe");
    // Written out by hand: start's window title and the quoted winget path need cmd's own quoting,
    // which the usual argument escaping breaks.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.raw_arg(format!(
            "/c start \"Install PawnIO\" cmd /k \"\"{}\" install --id namazso.PawnIO -e --accept-source-agreements --accept-package-agreements\"",
            winget.display()
        ));
    }
    c.spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Runs a program without a console window; Some(true) when it ended well.
fn run_hidden(exe: &str, args: &[&str]) -> Option<bool> {
    let mut c = std::process::Command::new(exe);
    c.args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.status().ok().map(|s| s.success())
}

pub fn private_mb(pid: u32) -> f64 {
    #[cfg(windows)]
    {
        win::private_mb(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        0.0
    }
}

#[cfg(windows)]
mod win {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HWND};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    pub fn dword(key: &str, value: &str) -> Option<u32> {
        let (k, v) = (HSTRING::from(key), HSTRING::from(value));
        let mut data = 0u32;
        let mut size = 4u32;
        let r = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_DWORD, None, Some(&mut data as *mut u32 as *mut _), Some(&mut size))
        };
        r.is_ok().then_some(data)
    }

    pub fn binary(key: &str, value: &str) -> Option<Vec<u8>> {
        let (k, v) = (HSTRING::from(key), HSTRING::from(value));
        let mut data = vec![0u8; 64];
        let mut size = data.len() as u32;
        let r = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_BINARY, None, Some(data.as_mut_ptr() as *mut _), Some(&mut size))
        };
        if r.is_err() {
            return None;
        }
        data.truncate(size as usize);
        Some(data)
    }

    pub fn machine_string(key: &str, value: &str) -> Option<String> {
        let (k, v) = (HSTRING::from(key), HSTRING::from(value));
        let mut data = vec![0u16; 256];
        let mut size = (data.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None, Some(data.as_mut_ptr() as *mut _), Some(&mut size))
        };
        if r.is_err() {
            return None;
        }
        let len = data.iter().position(|&c| c == 0).unwrap_or(data.len());
        Some(String::from_utf16_lossy(&data[..len]).trim().to_string())
    }

    pub fn elevated() -> bool {
        use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        unsafe {
            let mut token = Default::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut e = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            let ok = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
            let _ = CloseHandle(token);
            ok && e.TokenIsElevated != 0
        }
    }

    pub fn title_bar(hwnd: isize, dark: bool) {
        // A Win32 BOOL: 4 bytes, 1 or 0.
        let on: i32 = dark as i32;
        unsafe {
            let _ = DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const i32 as *const _, 4);
        }
    }

    /// Memory the program holds in RAM for itself (its private working set): what Task Manager
    /// shows. Not what it has reserved (committed), which can be far larger and mostly unused.
    pub fn private_mb(pid: u32) -> f64 {
        use windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX2;
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0.0 };
            let mut c = PROCESS_MEMORY_COUNTERS_EX2 { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32, ..Default::default() };
            let mb = if GetProcessMemoryInfo(h, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb).is_ok() {
                c.PrivateWorkingSetSize as f64 / 1024.0 / 1024.0
            } else {
                // Windows 10 before 1809: the whole working set.
                let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
                if GetProcessMemoryInfo(h, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb).is_ok() { c.WorkingSetSize as f64 / 1024.0 / 1024.0 } else { 0.0 }
            };
            let _ = CloseHandle(h);
            mb
        }
    }
}
