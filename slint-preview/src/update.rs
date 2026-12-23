//! Updates: asks GitHub for the newest release, and can download and install it. The download is
//! checked against the SHA-256 GitHub publishes for it before it replaces anything. Installing renames
//! the running program aside (Windows allows that), puts the new one in its place and starts it.

use std::sync::{Arc, Mutex};

pub const REPO: &str = "elbetaa/Revka";
pub const PAGE: &str = "https://github.com/elbetaa/Revka";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Default)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub page: String,
    /// The program itself, for installing in place.
    pub exe_url: Option<String>,
    /// "sha256:…" as GitHub gives it.
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// A newer version than this one.
    pub newer: Option<Release>,
    /// What the last check or install said, for Settings › About.
    pub status: String,
    pub busy: bool,
    /// The last check worked.
    pub checked: bool,
}

pub type Shared = Arc<Mutex<State>>;

/// "v2.1.0" or "2.1" → [2, 1, 0]; anything after a "-" (a pre-release) is ignored.
fn parts(v: &str) -> [u64; 3] {
    let mut out = [0u64; 3];
    let core = v.trim().trim_start_matches(['v', 'V']).split(['-', '+']).next().unwrap_or("");
    for (i, p) in core.split('.').take(3).enumerate() {
        out[i] = p.parse().unwrap_or(0);
    }
    out
}

pub fn is_newer(candidate: &str, than: &str) -> bool {
    parts(candidate) > parts(than)
}

/// Asks GitHub for the latest release.
pub fn check() -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let body = http::get(&url, true).map_err(|e| match e.as_str() {
        "404" => "No releases can be seen yet (the project may still be private).".to_string(),
        _ => format!("Couldn't reach GitHub ({e})."),
    })?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|_| "GitHub's answer couldn't be read.".to_string())?;
    let version = v["tag_name"].as_str().unwrap_or("").trim_start_matches(['v', 'V']).to_string();
    if version.is_empty() {
        return Err("GitHub's answer had no version.".into());
    }
    let asset = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("Revka.exe") || n.eq_ignore_ascii_case("FrameCraft.exe") || n.eq_ignore_ascii_case("Gamekit.exe")))
        .cloned();
    Ok(Release {
        version,
        notes: v["body"].as_str().unwrap_or("").trim().to_string(),
        page: v["html_url"].as_str().unwrap_or(PAGE).to_string(),
        exe_url: asset.as_ref().and_then(|a| a["browser_download_url"].as_str().map(str::to_string)),
        digest: asset.as_ref().and_then(|a| a["digest"].as_str().map(str::to_string)),
    })
}

/// Downloads the release, checks it, puts it in place of the running program and starts it.
/// Returns once the new copy is running; the caller then quits.
pub fn install(r: &Release, start_hidden: bool) -> Result<(), String> {
    let url = r.exe_url.as_deref().ok_or("This release has no program to install in place; download it from its page.")?;
    let want = r
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .ok_or("GitHub gave no checksum for this download, so it can't be installed automatically. Download it from its page.")?
        .to_ascii_lowercase();
    let bytes = http::get(url, false).map_err(|e| format!("The download failed ({e})."))?;
    if bytes.len() < 1_000_000 || !bytes.starts_with(b"MZ") {
        return Err("The download isn't a Windows program.".into());
    }
    let got = http::sha256(&bytes).ok_or("Couldn't check the download.")?;
    if got != want {
        return Err("The download didn't match GitHub's checksum, so it wasn't installed.".into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let old = old_copy(&exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("Couldn't move the running copy aside ({e})."))?;
    if let Err(e) = std::fs::write(&exe, &bytes) {
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("Couldn't write the new version ({e})."));
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg(format!("--after-update={}", std::process::id()));
    if start_hidden {
        cmd.arg("--hidden");
    }
    if let Err(e) = cmd.spawn() {
        // Put the old one back so Revka still starts next time.
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::rename(&old, &exe);
        return Err(format!("Couldn't start the new version ({e})."));
    }
    Ok(())
}

fn old_copy(exe: &std::path::Path) -> std::path::PathBuf {
    let mut p = exe.as_os_str().to_owned();
    p.push(".old");
    std::path::PathBuf::from(p)
}

/// After an update: waits for the previous copy to close, then removes it.
pub fn finish_update() {
    let Some(pid) = std::env::args().find_map(|a| a.strip_prefix("--after-update=").and_then(|p| p.parse::<u32>().ok())) else {
        // Left over from an update whose old copy was still running when the new one started.
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(old_copy(&exe));
        }
        return;
    };
    crate::boost::win::wait_for_exit(pid, 15_000);
    if let Ok(exe) = std::env::current_exe() {
        let old = old_copy(&exe);
        for _ in 0..20 {
            if std::fs::remove_file(&old).is_ok() || !old.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

/// The first lines of the release notes, without Markdown's marks, for the pop-up.
pub fn short_notes(notes: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in notes.lines() {
        // Headings ("## What's new") are left out: the pop-up has its own.
        if line.trim_start().starts_with('#') {
            continue;
        }
        let l = line.trim().trim_start_matches(['-', '*']).trim().replace("**", "").replace('`', "");
        if l.is_empty() || l.starts_with("<!--") || l.starts_with('!') || l.starts_with('|') {
            continue;
        }
        out.push(if line.trim_start().starts_with(['-', '*']) { format!("• {l}") } else { l });
        if out.len() >= 8 {
            break;
        }
    }
    out.join("\n")
}

#[cfg(windows)]
mod http {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A GET over HTTPS (redirects followed). Errors are short: "404", "timed out", ….
    pub fn get(url: &str, api: bool) -> Result<Vec<u8>, String> {
        let rest = url.strip_prefix("https://").ok_or("not https")?;
        let (host, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
        let agent = wide(&format!("Revka/{}", super::CURRENT));
        unsafe {
            let session = Handle(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
            if session.0.is_null() {
                return Err("no connection".into());
            }
            let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
            let h = wide(host);
            let connect = Handle(WinHttpConnect(session.0, PCWSTR(h.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT, 0));
            if connect.0.is_null() {
                return Err("no connection".into());
            }
            let p = wide(&path);
            let request = Handle(WinHttpOpenRequest(connect.0, w!("GET"), PCWSTR(p.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
            if request.0.is_null() {
                return Err("no connection".into());
            }
            let headers: Vec<u16> = if api { "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n" } else { "Accept: application/octet-stream\r\n" }.encode_utf16().collect();
            WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(|_| "no connection".to_string())?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| "no answer".to_string())?;
            let mut status = 0u32;
            let mut len = 4u32;
            let mut index = 0u32;
            WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as *mut _), &mut len, &mut index).map_err(|_| "no answer".to_string())?;
            if status != 200 {
                return Err(status.to_string());
            }
            let mut out = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut read = 0u32;
                WinHttpReadData(request.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read).map_err(|_| "cut off".to_string())?;
                if read == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..read as usize]);
                if out.len() > 200 * 1024 * 1024 {
                    return Err("too large".into());
                }
            }
            Ok(out)
        }
    }

    pub fn sha256(data: &[u8]) -> Option<String> {
        use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
        let mut out = [0u8; 32];
        let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
        status.is_ok().then(|| out.iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[cfg(not(windows))]
mod http {
    pub fn get(_url: &str, _api: bool) -> Result<Vec<u8>, String> {
        // GAMEKIT_DEMO_UPDATE pretends a newer release is out, to try the pop-up.
        match std::env::var("GAMEKIT_DEMO_UPDATE") {
            Ok(v) => Ok(serde_json::json!({
                "tag_name": format!("v{v}"),
                "html_url": format!("https://github.com/elbetaa/Revka/releases/tag/v{v}"),
                "body": "## What's new\n- Live frame times on the overlay\n- A stutter counter\n- Fixes for HyperX headsets",
                "assets": []
            })
            .to_string()
            .into_bytes()),
            Err(_) => Err("404".into()),
        }
    }
    pub fn sha256(_data: &[u8]) -> Option<String> {
        None
    }
}
