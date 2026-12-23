//! What Game Boost does to Windows, one small function each. Every change has its undo next to it.
//! Off Windows these are stand-ins so the page can be tried.

#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE};
#[cfg(windows)]
use windows::Win32::System::Threading::*;

#[cfg(windows)]
fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Option<HANDLE> {
    unsafe { OpenProcess(access, false, pid).ok() }
}

#[cfg(windows)]
fn close(h: HANDLE) {
    unsafe {
        let _ = CloseHandle(h);
    }
}

/// The full path of a process's program.
pub fn exe_path(pid: u32) -> Option<String> {
    #[cfg(windows)]
    unsafe {
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        close(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
    #[cfg(not(windows))]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.display().to_string())
    }
}

pub fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        let Some(h) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return false };
        let mut code = 0u32;
        let ok = windows::Win32::System::Threading::GetExitCodeProcess(h, &mut code).is_ok();
        close(h);
        ok && code == 259 // STILL_ACTIVE
    }
    #[cfg(not(windows))]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
}

/// Waits until a program has closed, or the time runs out.
pub fn wait_for_exit(pid: u32, timeout_ms: u64) {
    let start = std::time::Instant::now();
    while alive(pid) && start.elapsed().as_millis() < timeout_ms as u128 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The program in front: (pid, whether its window covers its monitor).
pub fn foreground() -> Option<(u32, bool)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId};
        let w = GetForegroundWindow();
        if w.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let mut r = RECT::default();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let full = GetWindowRect(w, &mut r).is_ok()
            && GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool()
            && r.left <= mi.rcMonitor.left
            && r.top <= mi.rcMonitor.top
            && r.right >= mi.rcMonitor.right
            && r.bottom >= mi.rcMonitor.bottom;
        Some((pid, full))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

// ---------------------------------------------------------------- Priority

/// Raises a process to High; gives back what it was (None if it couldn't, or already was).
pub fn raise_priority(pid: u32) -> Option<u32> {
    #[cfg(windows)]
    unsafe {
        let h = open(pid, PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION)?;
        let before = GetPriorityClass(h);
        let out = if before == HIGH_PRIORITY_CLASS.0 || before == REALTIME_PRIORITY_CLASS.0 || before == 0 {
            None
        } else if SetPriorityClass(h, HIGH_PRIORITY_CLASS).is_ok() {
            Some(before)
        } else {
            None
        };
        close(h);
        out
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Some(0x20)
    }
}

pub fn is_high_priority(pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        let Some(h) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return false };
        let p = GetPriorityClass(h);
        close(h);
        p == HIGH_PRIORITY_CLASS.0 || p == REALTIME_PRIORITY_CLASS.0
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

pub fn set_priority(pid: u32, class: u32) {
    #[cfg(windows)]
    unsafe {
        if let Some(h) = open(pid, PROCESS_SET_INFORMATION) {
            let _ = SetPriorityClass(h, PROCESS_CREATION_FLAGS(class));
            close(h);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, class);
    }
}

// ---------------------------------------------------------------- Power throttling and fast cores

/// Tells Windows never to slow the game down to save power (EcoQoS), even when it's behind another window.
pub fn no_power_throttling(pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        let Some(h) = open(pid, PROCESS_SET_INFORMATION) else { return false };
        let state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED, StateMask: 0 };
        let ok = SetProcessInformation(h, ProcessPowerThrottling, &state as *const _ as *const _, std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32).is_ok();
        close(h);
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        true
    }
}

/// The CPU sets of the fastest cores, when the CPU has fast and efficient ones (Intel 12th gen and newer).
pub fn fast_core_sets() -> Vec<u32> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
        let mut len = 0u32;
        let _ = GetSystemCpuSetInformation(None, 0, &mut len, None, None);
        if len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; len as usize];
        if !GetSystemCpuSetInformation(Some(buf.as_mut_ptr() as *mut SYSTEM_CPU_SET_INFORMATION), len, &mut len, None, None).as_bool() {
            return Vec::new();
        }
        let mut sets: Vec<(u32, u8)> = Vec::new();
        let mut off = 0usize;
        while off + 8 <= len as usize {
            let info = &*(buf.as_ptr().add(off) as *const SYSTEM_CPU_SET_INFORMATION);
            if info.Size == 0 {
                break;
            }
            let cs = info.Anonymous.CpuSet;
            sets.push((cs.Id, cs.EfficiencyClass));
            off += info.Size as usize;
        }
        let max = sets.iter().map(|s| s.1).max().unwrap_or(0);
        let min = sets.iter().map(|s| s.1).min().unwrap_or(0);
        if max == min {
            return Vec::new();
        }
        sets.into_iter().filter(|s| s.1 == max).map(|s| s.0).collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Keeps a process on the given CPU sets (empty = everywhere again).
pub fn set_cpu_sets(pid: u32, sets: &[u32]) -> bool {
    #[cfg(windows)]
    unsafe {
        let Some(h) = open(pid, PROCESS_SET_LIMITED_INFORMATION) else { return false };
        let ok = SetProcessDefaultCpuSets(h, if sets.is_empty() { None } else { Some(sets) }).as_bool();
        close(h);
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, sets);
        true
    }
}

// ---------------------------------------------------------------- Pausing apps

fn nt(name: &[u8], pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::core::{s, PCSTR};
        use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        let Ok(ntdll) = GetModuleHandleA(s!("ntdll.dll")) else { return false };
        let Some(f) = GetProcAddress(ntdll, PCSTR(name.as_ptr())) else { return false };
        let f: unsafe extern "system" fn(HANDLE) -> i32 = std::mem::transmute(f);
        let Some(h) = open(pid, PROCESS_SUSPEND_RESUME) else { return false };
        let ok = f(h) == 0;
        close(h);
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = (name, pid);
        true
    }
}

pub fn suspend(pid: u32) -> bool {
    nt(b"NtSuspendProcess\0", pid)
}

pub fn resume(pid: u32) -> bool {
    nt(b"NtResumeProcess\0", pid)
}

// ---------------------------------------------------------------- Services and power

/// Whether a Windows service is running.
pub fn service_running(name: &str) -> bool {
    use crate::tweaks::win::{run, system_tool};
    run(&system_tool("sc.exe"), &["query", name], std::time::Duration::from_secs(8)).text.to_ascii_uppercase().contains("RUNNING")
}

pub fn service(name: &str, start: bool) -> bool {
    use crate::tweaks::win::{run, system_tool};
    run(&system_tool("sc.exe"), &[if start { "start" } else { "stop" }, name], std::time::Duration::from_secs(15)).ok
}

pub fn on_battery() -> bool {
    #[cfg(windows)]
    unsafe {
        let mut s = windows::Win32::System::Power::SYSTEM_POWER_STATUS::default();
        windows::Win32::System::Power::GetSystemPowerStatus(&mut s).is_ok() && s.ACLineStatus == 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

// ---------------------------------------------------------------- The fast graphics card

const GPU_PREFS: &str = r"Software\Microsoft\DirectX\UserGpuPreferences";

/// Sets or clears Windows' "High performance" graphics choice for one program (Settings, System,
/// Display, Graphics), keeping any other choices stored with it.
pub fn set_fast_gpu(exe: &str, on: bool) {
    use crate::tweaks::reg::{self, Hive, Value};
    let old = reg::read(Hive::CurrentUser, GPU_PREFS, exe).and_then(|v| v.as_text().map(str::to_string)).unwrap_or_default();
    let mut parts: Vec<String> = old.split(';').filter(|p| !p.is_empty() && !p.to_ascii_lowercase().starts_with("gpupreference=")).map(str::to_string).collect();
    if on {
        parts.push("GpuPreference=2".into());
    }
    if parts.is_empty() {
        let _ = reg::delete(Hive::CurrentUser, GPU_PREFS, exe);
    } else {
        let _ = reg::write(Hive::CurrentUser, GPU_PREFS, exe, &Value::Str(format!("{};", parts.join(";"))));
    }
}

/// Asks for a game's program with Windows' Open dialog. Blocks until it's closed, so call it off the window's thread.
#[cfg(windows)]
pub fn pick_exe() -> Option<String> {
    use windows::core::{w, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::*;
    let mut buf = [0u16; 1024];
    let filter: Vec<u16> = "Programs (*.exe)\0*.exe\0".encode_utf16().chain(std::iter::once(0)).collect();
    // Starts where games usually are.
    let start = [r"C:\Program Files (x86)\Steam\steamapps\common", r"C:\Program Files\Epic Games", r"C:\Games", r"C:\Program Files"]
        .iter()
        .find(|d| std::path::Path::new(d).is_dir())
        .map(|d| d.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>())
        .unwrap_or_else(|| vec![0]);
    let mut ofn = OPENFILENAMEW {
        lpstrInitialDir: windows::core::PCWSTR(start.as_ptr()),
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: w!("Choose the game's program"),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
        ..Default::default()
    };
    unsafe {
        if !GetOpenFileNameW(&mut ofn).as_bool() {
            return None;
        }
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

#[cfg(not(windows))]
pub fn pick_exe() -> Option<String> {
    std::env::var("GAMEKIT_DEMO_PICK").ok()
}
