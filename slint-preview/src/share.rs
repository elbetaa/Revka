//! Sharing a clip as a link: uploaded to Catbox (kept) or Litterbox (gone after 1 h to 3 days),
//! both free and without an account. The file is sent from disk in pieces, so a big clip costs
//! no extra memory. Only when the user asks, from the Share menu.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The biggest clip each host takes.
pub const CATBOX_MAX: u64 = 200 * 1024 * 1024;
pub const LITTERBOX_MAX: u64 = 1024 * 1024 * 1024;
/// Litterbox's lengths, as its API names them, and as the menu shows them.
pub const LITTER_TIMES: [(&str, &str); 4] = [("1h", "1 hour"), ("12h", "12 hours"), ("24h", "1 day"), ("72h", "3 days")];

pub enum Host {
    Catbox,
    /// For how long (an entry of LITTER_TIMES).
    Litterbox(&'static str),
}

impl Host {
    pub fn name(&self) -> &'static str {
        match self {
            Host::Catbox => "Catbox",
            Host::Litterbox(_) => "Litterbox",
        }
    }
}

/// Uploads the clip and returns its link. `progress` gets 0 to 1 as it goes; `cancel` stops it.
pub fn upload(path: &Path, host: &Host, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<String, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let max = match host {
        Host::Catbox => CATBOX_MAX,
        Host::Litterbox(_) => LITTERBOX_MAX,
    };
    if size > max {
        return Err(format!("The clip is too big for {} (up to {} MB).", host.name(), max / 1024 / 1024));
    }
    let (server, api) = match host {
        Host::Catbox => ("catbox.moe", "/user/api.php"),
        Host::Litterbox(_) => ("litterbox.catbox.moe", "/resources/internals/api.php"),
    };
    let boundary = format!("----RevkaShare{:016x}", size ^ 0x5eed_c1a5);
    let mut head = String::new();
    let mut field = |name: &str, value: &str| head.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"));
    field("reqtype", "fileupload");
    if let Host::Litterbox(t) = host {
        field("time", t);
    }
    // The name only matters for its extension (the link gets a random one).
    let name: String = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().chars().map(|c| if c.is_ascii_alphanumeric() || "-_. ()".contains(c) { c } else { '_' }).collect();
    let name = if name.to_lowercase().ends_with(".mp4") { name } else { "clip.mp4".into() };
    head.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"fileToUpload\"; filename=\"{name}\"\r\nContent-Type: video/mp4\r\n\r\n"));
    let tail = format!("\r\n--{boundary}--\r\n");
    let answer = http::post(server, api, &boundary, head.as_bytes(), path, size, tail.as_bytes(), progress, cancel)?;
    let link = answer.trim().to_string();
    if link.starts_with("https://") && !link.contains(char::is_whitespace) {
        Ok(link)
    } else if link.is_empty() {
        Err(format!("{} didn't answer with a link.", host.name()))
    } else {
        Err(format!("{} said: {}", host.name(), link.chars().take(120).collect::<String>()))
    }
}

/// Checks that a new link works before the cloud removes the clip's file: the host must answer
/// 200 for it, with the size that was uploaded (when it says a size). Tried 3 times, 5 s apart,
/// in case the file takes a moment to show. Only asks for the headers, so nothing is downloaded.
pub fn verify(link: &str, size: u64) -> Result<(), String> {
    let rest = link.strip_prefix("https://").ok_or("The link isn't https.")?;
    let (server, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => return Err("The link has no file.".into()),
    };
    let mut last = String::new();
    for i in 0..3 {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
        match http::head(server, path) {
            Ok((200, len)) if len.map_or(true, |l| l == size) => return Ok(()),
            Ok((200, Some(l))) => last = format!("The link's file is {l} bytes, not {size}."),
            Ok((status, _)) => last = format!("The link answered {status}."),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Puts text on the clipboard (Windows' clip tool; a link is plain ASCII).
pub fn copy(text: &str) {
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        if let Ok(mut c) = std::process::Command::new("clip").stdin(std::process::Stdio::piped()).creation_flags(0x0800_0000).spawn() {
            if let Some(mut i) = c.stdin.take() {
                let _ = i.write_all(text.as_bytes());
            }
            let _ = c.wait();
        }
    }
    #[cfg(not(windows))]
    {
        let _ = text;
    }
}

#[cfg(windows)]
mod http {
    use super::*;
    use std::io::Read;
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

    #[allow(clippy::too_many_arguments)]
    pub fn post(server: &str, api: &str, boundary: &str, head: &[u8], file: &Path, size: u64, tail: &[u8], progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<String, String> {
        let total = head.len() as u64 + size + tail.len() as u64;
        let total32 = u32::try_from(total).map_err(|_| "The clip is too big.".to_string())?;
        let agent = wide(&format!("Revka/{}", crate::update::CURRENT));
        unsafe {
            let session = Handle(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
            if session.0.is_null() {
                return Err("No internet connection.".into());
            }
            // Sending a big clip takes a while; the answer comes once the host has it all.
            let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 120_000, 180_000);
            let h = wide(server);
            let connect = Handle(WinHttpConnect(session.0, PCWSTR(h.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT, 0));
            if connect.0.is_null() {
                return Err("No internet connection.".into());
            }
            let p = wide(api);
            let request = Handle(WinHttpOpenRequest(connect.0, w!("POST"), PCWSTR(p.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
            if request.0.is_null() {
                return Err("No internet connection.".into());
            }
            let headers: Vec<u16> = format!("Content-Type: multipart/form-data; boundary={boundary}\r\n").encode_utf16().collect();
            WinHttpSendRequest(request.0, Some(&headers), None, 0, total32, 0).map_err(|_| format!("Couldn't reach {server}."))?;
            let write = |data: &[u8]| -> Result<(), String> {
                let mut done = 0usize;
                while done < data.len() {
                    let mut n = 0u32;
                    WinHttpWriteData(request.0, Some(data[done..].as_ptr() as *const _), (data.len() - done) as u32, &mut n).map_err(|_| "The upload was cut off.".to_string())?;
                    if n == 0 {
                        return Err("The upload was cut off.".into());
                    }
                    done += n as usize;
                }
                Ok(())
            };
            write(head)?;
            let mut f = std::fs::File::open(file).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 256 * 1024];
            let mut sent = 0u64;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("stopped".into());
                }
                let n = f.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                write(&buf[..n])?;
                sent += n as u64;
                progress((sent as f64 / size.max(1) as f64) as f32 * 0.98);
            }
            write(tail)?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| format!("{server} didn't answer."))?;
            let mut status = 0u32;
            let mut len = 4u32;
            let mut index = 0u32;
            WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as *mut _), &mut len, &mut index).map_err(|_| format!("{server} didn't answer."))?;
            let mut out = Vec::new();
            loop {
                let mut read = 0u32;
                if WinHttpReadData(request.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read).is_err() || read == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..read as usize]);
                if out.len() > 64 * 1024 {
                    break;
                }
            }
            progress(1.0);
            let text = String::from_utf8_lossy(&out).to_string();
            if status != 200 {
                let t = text.trim();
                return Err(if t.is_empty() || t.starts_with('<') { format!("{server} refused the clip ({status}).") } else { format!("{server} refused the clip: {}", t.chars().take(120).collect::<String>()) });
            }
            Ok(text)
        }
    }

    /// A HEAD request: the status and the size the host gives (Content-Length), if any.
    pub fn head(server: &str, path: &str) -> Result<(u32, Option<u64>), String> {
        let agent = wide(&format!("Revka/{}", crate::update::CURRENT));
        unsafe {
            let session = Handle(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
            if session.0.is_null() {
                return Err("No internet connection.".into());
            }
            let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000);
            let h = wide(server);
            let connect = Handle(WinHttpConnect(session.0, PCWSTR(h.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT, 0));
            if connect.0.is_null() {
                return Err("No internet connection.".into());
            }
            let p = wide(path);
            let request = Handle(WinHttpOpenRequest(connect.0, w!("HEAD"), PCWSTR(p.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
            if request.0.is_null() {
                return Err("No internet connection.".into());
            }
            WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|_| format!("Couldn't reach {server}."))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| format!("{server} didn't answer."))?;
            // Both fit in 32 bits (a cloud clip is 200 MB at most).
            let number = |what: u32| -> Option<u32> {
                let mut v = 0u32;
                let mut len = 4u32;
                let mut index = 0u32;
                WinHttpQueryHeaders(request.0, what | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut v as *mut u32 as *mut _), &mut len, &mut index).ok().map(|_| v)
            };
            let status = number(WINHTTP_QUERY_STATUS_CODE).ok_or_else(|| format!("{server} didn't answer."))?;
            Ok((status, number(WINHTTP_QUERY_CONTENT_LENGTH).map(u64::from)))
        }
    }
}

/// Off Windows (the preview): pretends to upload, for trying the menu.
#[cfg(not(windows))]
mod http {
    use super::*;
    #[allow(clippy::too_many_arguments)]
    pub fn post(server: &str, _api: &str, _b: &str, _h: &[u8], _f: &Path, _s: u64, _t: &[u8], progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<String, String> {
        for i in 0..=20 {
            if cancel.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            progress(i as f32 / 20.0);
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(format!("https://{}/a1b2c3.mp4", if server.starts_with("litter") { "litter.catbox.moe" } else { "files.catbox.moe" }))
    }

    /// The pretend link always works.
    pub fn head(_server: &str, _path: &str) -> Result<(u32, Option<u64>), String> {
        Ok((200, None))
    }
}
