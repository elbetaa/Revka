//! Memory: how RAM is used, the apps using most of it, and freeing it (trim apps' working sets,
//! clear the standby list, write out modified pages). Same actions as the C# Gamekit.

#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub total: u64,
    pub available: u64,
    pub in_use: u64,
    pub modified: u64,
    pub standby: u64,
    pub free: u64,
    pub commit: u64,
    pub commit_limit: u64,
    /// The kernel's page lists were read (needs admin); otherwise standby is estimated.
    pub detailed: bool,
}

impl Sample {
    pub fn used_percent(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.total - self.available) as f32 * 100.0 / self.total as f32
        }
    }
}

pub fn gb(b: u64) -> String {
    let g = b as f64 / (1u64 << 30) as f64;
    if g >= 10.0 {
        format!("{g:.1} GB")
    } else if g >= 1.0 {
        format!("{g:.2} GB")
    } else {
        format!("{:.0} MB", b as f64 / (1u64 << 20) as f64)
    }
}

#[cfg(windows)]
mod nt {
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, GetModuleHandleW};

    pub type Query = unsafe extern "system" fn(i32, *mut core::ffi::c_void, u32, *mut u32) -> i32;
    pub type Set = unsafe extern "system" fn(i32, *mut core::ffi::c_void, u32) -> i32;

    pub fn query() -> Option<Query> {
        unsafe {
            let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
            GetProcAddress(ntdll, s!("NtQuerySystemInformation")).map(|f| std::mem::transmute::<_, Query>(f))
        }
    }
    pub fn set() -> Option<Set> {
        unsafe {
            let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
            GetProcAddress(ntdll, s!("NtSetSystemInformation")).map(|f| std::mem::transmute::<_, Set>(f))
        }
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct MemoryLists {
        pub zero: usize,
        pub free: usize,
        pub modified: usize,
        pub modified_no_write: usize,
        pub bad: usize,
        pub standby: [usize; 8],
        pub repurposed: [usize; 8],
        pub modified_page_file: usize,
    }
}

pub fn read() -> Sample {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        let _ = GlobalMemoryStatusEx(&mut m);
        let mut p = PERFORMANCE_INFORMATION::default();
        let _ = GetPerformanceInfo(&mut p, std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32);
        let page = if p.PageSize == 0 { 4096 } else { p.PageSize as u64 };
        let mut s = Sample { total: m.ullTotalPhys, available: m.ullAvailPhys, commit: p.CommitTotal as u64 * page, commit_limit: p.CommitLimit as u64 * page, ..Default::default() };
        let mut lists = nt::MemoryLists::default();
        let ok = nt::query().is_some_and(|q| q(80, &mut lists as *mut _ as *mut _, std::mem::size_of::<nt::MemoryLists>() as u32, std::ptr::null_mut()) == 0);
        if ok {
            s.standby = lists.standby.iter().sum::<usize>() as u64 * page;
            s.modified = lists.modified as u64 * page;
            s.free = (lists.free + lists.zero) as u64 * page;
            s.detailed = true;
        } else {
            s.standby = p.SystemCache as u64 * page;
            s.free = s.available.saturating_sub(s.standby);
        }
        s.in_use = s.total.saturating_sub(s.available).saturating_sub(s.modified);
        s
    }
    #[cfg(not(windows))]
    {
        let total = 32u64 << 30;
        Sample { total, available: 18 << 30, in_use: 13 << 30, modified: 1 << 30, standby: 12 << 30, free: 6 << 30, commit: 20 << 30, commit_limit: 40 << 30, detailed: true }
    }
}

#[cfg(windows)]
fn enable_privilege(name: &str) -> bool {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
    use windows::Win32::Security::*;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut luid = LUID::default();
        let ok = LookupPrivilegeValueW(None, &HSTRING::from(name), &mut luid).is_ok() && {
            let tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).is_ok() && windows::Win32::Foundation::GetLastError().0 == 0
        };
        let _ = CloseHandle(token);
        ok
    }
}

/// Clears the standby list (4) or writes out the modified list (3).
fn list_command(command: i32, done: &str) -> String {
    #[cfg(windows)]
    {
        if !crate::system::is_admin() {
            return "Needs administrator rights.".into();
        }
        if !enable_privilege("SeProfileSingleProcessPrivilege") {
            return "Windows didn't grant the memory-management privilege.".into();
        }
        let mut c = command;
        let status = nt::set().map_or(-1, |f| unsafe { f(80, &mut c as *mut _ as *mut _, 4) });
        if status != 0 {
            return format!("Windows refused (status 0x{:08X}).", status as u32);
        }
        format!("{done}. {} now free.", gb(read().free))
    }
    #[cfg(not(windows))]
    {
        let _ = command;
        format!("{done}.")
    }
}

pub fn clear_standby() -> String {
    list_command(4, "Standby list cleared")
}

pub fn flush_modified() -> String {
    list_command(3, "Modified pages written to disk")
}

/// Moves an app's memory out of active RAM (Windows pages it back in when the app needs it).
pub fn trim(pid: u32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA};
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA, false, pid) else { return false };
        let ok = EmptyWorkingSet(h).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(h);
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        true
    }
}

pub fn trim_many(pids: &[u32]) -> String {
    let before = read().free;
    let n = pids.iter().filter(|p| trim(**p)).count();
    let gained = read().free.saturating_sub(before);
    if n == 0 {
        "No apps could be trimmed.".into()
    } else {
        format!("Trimmed {n} app{}; about {} moved out of active RAM.", if n == 1 { "" } else { "s" }, gb(gained))
    }
}

/// Asks an app to close (like clicking X), then ends it if it hasn't after 4 seconds.
pub fn end(pid: u32) -> bool {
    use crate::tweaks::win::{run, system_tool};
    use std::time::Duration;
    let p = pid.to_string();
    run(&system_tool("taskkill.exe"), &["/pid", &p], Duration::from_secs(5));
    std::thread::sleep(Duration::from_secs(4));
    run(&system_tool("taskkill.exe"), &["/f", "/pid", &p], Duration::from_secs(5)).ok
}

/// The apps using the most RAM: (pid, name, bytes), largest first.
pub struct Apps {
    sys: sysinfo::System,
}

impl Apps {
    pub fn new() -> Self {
        Apps { sys: sysinfo::System::new().expect("process list") }
    }

    pub fn top(&mut self, n: usize) -> Vec<(u32, String, u64)> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_memory());
        let me = std::process::id();
        // One row per program: add up its processes (browsers run many).
        let mut by_name: std::collections::HashMap<String, (u32, u64)> = std::collections::HashMap::new();
        for (pid, p) in self.sys.processes() {
            if pid.as_u32() == me || pid.as_u32() <= 4 {
                continue;
            }
            let name = p.name().to_string_lossy().trim_end_matches(".exe").to_string();
            let e = by_name.entry(name).or_insert((pid.as_u32(), 0));
            e.1 += p.memory();
        }
        let mut v: Vec<(u32, String, u64)> = by_name.into_iter().map(|(name, (pid, bytes))| (pid, name, bytes)).collect();
        v.sort_by(|a, b| b.2.cmp(&a.2));
        v.truncate(n);
        v
    }

    pub fn names(&self) -> std::collections::HashMap<u32, String> {
        self.sys.processes().iter().map(|(pid, p)| (pid.as_u32(), p.name().to_string_lossy().trim_end_matches(".exe").to_string())).collect()
    }

    /// Every process of a program (for trimming or ending all of it).
    pub fn pids_of(&self, name: &str) -> Vec<u32> {
        self.sys.processes().iter().filter(|(_, p)| p.name().to_string_lossy().trim_end_matches(".exe") == name).map(|(pid, _)| pid.as_u32()).collect()
    }

    /// Processes in the user's session, for "trim all" (services and the game are left alone).
    pub fn user_pids(&self, keep: &[u32]) -> Vec<u32> {
        let me = std::process::id();
        self.sys
            .processes()
            .keys()
            .map(|p| p.as_u32())
            .filter(|p| *p != me && *p > 4 && !keep.contains(p) && session(*p).is_some_and(|s| s != 0))
            .collect()
    }
}

fn session(pid: u32) -> Option<u32> {
    #[cfg(windows)]
    unsafe {
        let mut s = 0u32;
        windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(pid, &mut s).is_ok().then_some(s)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        Some(1)
    }
}
