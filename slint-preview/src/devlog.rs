//! Developer logs: with the setting on (or a devlogs.flag next to the exe), every log Revka keeps
//! is written into the folder Revka.exe is in: revka.log (what the app does), replay.log,
//! overlay.log and crash.log. Off, only replay.log and crash.log are kept, in Revka's data folders.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

/// Each file is started again once it passes this size.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub fn set(on: bool) {
    let flag = exe_dir().is_some_and(|d| d.join("devlogs.flag").exists());
    let was = ON.swap(on || flag, Ordering::Relaxed);
    if on || flag {
        if !was {
            log("logs", &format!("developer logs on: Revka {} at {}", env!("CARGO_PKG_VERSION"), std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()));
        }
    }
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The folder Revka.exe is in.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf()))
}

/// Where the logs go while they're on.
pub fn dir() -> Option<PathBuf> {
    if on() {
        exe_dir()
    } else {
        None
    }
}

/// The local time, "HH:MM:SS".
fn time() -> String {
    #[cfg(windows)]
    unsafe {
        let t = windows::Win32::System::SystemInformation::GetLocalTime();
        format!("{:02}:{:02}:{:02}.{:03}", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds)
    }
    #[cfg(not(windows))]
    {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() % 86_400).unwrap_or(0);
        format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

/// Adds a line to one of the log files next to the exe (only while the logs are on).
pub fn write(file: &str, line: &str) {
    let Some(dir) = dir() else { return };
    append(&dir.join(file), &format!("{} {line}", time()));
}

/// A line in revka.log: what part of Revka, and what happened.
pub fn log(area: &str, msg: &str) {
    write("revka.log", &format!("[{area}] {msg}"));
}

pub fn append(path: &std::path::Path, line: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}
