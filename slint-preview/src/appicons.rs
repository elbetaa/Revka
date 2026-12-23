//! Apps as people know them: the name a program gives itself ("Steam", "Spotify", not "steam" or
//! "steamwebhelper") and its icon, for the sound sources on the Replay Audio tab and the editor's
//! Audio panel. Icons are saved once as small PNGs in %LOCALAPPDATA%\Revka\Icons.

use std::path::{Path, PathBuf};

fn icons_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Revka").join("Icons")
}

/// The saved icon of the app known by `key` (its program's name in lower case), if there is one.
pub fn icon_file(key: &str) -> Option<PathBuf> {
    let p = icons_dir().join(format!("{key}.png"));
    p.exists().then_some(p)
}

/// The app's own name (its file description), else a tidied program name.
pub fn app_name(exe: &str) -> String {
    #[cfg(windows)]
    // The product's name groups an app's helpers ("Steam" for steamwebhelper); else the file's.
    for field in ["ProductName", "FileDescription"] {
        if let Some(n) = win::version_string(exe, field).filter(|n| !n.trim().is_empty() && n.len() <= 40 && !n.contains("Windows")) {
            return n.trim().trim_end_matches('®').trim_end_matches("(R)").trim().to_string();
        }
    }
    let n = crate::boost::detect::pretty_name(exe);
    let mut c = n.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or(n)
}

/// Saves the program's icon for `key` (once).
pub fn save_icon(key: &str, exe: &str) {
    if icon_file(key).is_some() {
        return;
    }
    #[cfg(windows)]
    if let Some((w, h, rgba)) = win::icon_rgba(exe) {
        let _ = std::fs::create_dir_all(icons_dir());
        let Some(mut pm) = tiny_skia::Pixmap::new(w, h) else { return };
        for (px, s) in pm.pixels_mut().iter_mut().zip(rgba.chunks_exact(4)) {
            *px = tiny_skia::ColorU8::from_rgba(s[0], s[1], s[2], s[3]).premultiply();
        }
        let _ = pm.save_png(icons_dir().join(format!("{key}.png")));
    }
    #[cfg(not(windows))]
    let _ = exe;
}

/// A program that belongs to a game: in a game library folder (Steam, Epic, FiveM and the like),
/// one Game Boost knows as a game, or in the folder of the game running now. Its sound is the
/// "Game audio" row, so it isn't listed as an app of its own (FiveM's browser helpers, the game).
pub fn is_game(exe: &str, games: &[crate::boost::detect::LibraryGame]) -> bool {
    let low = exe.to_lowercase();
    let folders = ["\\steamapps\\common\\", "\\epic games\\", "\\fivem.app\\", "\\riot games\\", "\\xboxgames\\", "\\gog galaxy\\games\\", "\\ea games\\", "\\ubisoft game launcher\\games\\", "\\rockstar games\\", "\\battle.net\\"];
    if folders.iter().any(|f| low.contains(f)) {
        return true;
    }
    let running = crate::boost::game_folder();
    if running.len() > 3 && low.starts_with(&running) {
        return true;
    }
    crate::boost::detect::in_library(games, exe).is_some()
}

/// Windows' own programs (system sounds and the like): not apps to pick.
pub fn is_windows_part(exe: &str) -> bool {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
    exe.to_lowercase().starts_with(&windir)
}

#[cfg(windows)]
mod win {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    use windows::Win32::UI::Shell::ExtractIconExW;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    /// A text of the program's version information, such as ProductName (its first language).
    pub fn version_string(exe: &str, field: &str) -> Option<String> {
        unsafe {
            let path = HSTRING::from(exe);
            let size = GetFileVersionInfoSizeW(&path, None);
            if size == 0 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            GetFileVersionInfoW(&path, None, size, data.as_mut_ptr() as *mut _).ok()?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            let ok = VerQueryValueW(data.as_ptr() as *const _, &HSTRING::from("\\VarFileInfo\\Translation"), &mut p, &mut len).as_bool();
            let langs: Vec<(u16, u16)> = if ok && len >= 4 { std::slice::from_raw_parts(p as *const u16, len as usize / 2).chunks_exact(2).map(|c| (c[0], c[1])).collect() } else { vec![(0x0409, 0x04b0)] };
            for (lang, cp) in langs.into_iter().chain([(0x0409, 0x04b0), (0x0409, 0x04e4)]) {
                let key = HSTRING::from(format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{field}"));
                let mut v = std::ptr::null_mut();
                let mut n = 0u32;
                if VerQueryValueW(data.as_ptr() as *const _, &key, &mut v, &mut n).as_bool() && n > 1 {
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(v as *const u16, n as usize - 1));
                    return Some(s.trim_end_matches('\0').to_string());
                }
            }
            None
        }
    }

    /// The program's large icon as RGBA.
    pub fn icon_rgba(exe: &str) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut large = HICON::default();
            if ExtractIconExW(PCWSTR(HSTRING::from(exe).as_ptr()), 0, Some(&mut large), None, 1) == 0 || large.is_invalid() {
                return None;
            }
            let r = to_rgba(large);
            let _ = DestroyIcon(large);
            r
        }
    }

    unsafe fn to_rgba(icon: HICON) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut info = ICONINFO::default();
            GetIconInfo(icon, &mut info).ok()?;
            let mut bm = BITMAP::default();
            GetObjectW(info.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
            let (w, h) = (bm.bmWidth.max(0) as u32, bm.bmHeight.max(0) as u32);
            let dc = CreateCompatibleDC(None);
            let get = |bmp: HBITMAP| -> Vec<u8> {
                let mut bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w as i32, biHeight: -(h as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
                let mut buf = vec![0u8; (w * h * 4) as usize];
                GetDIBits(dc, bmp, 0, h, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
                buf
            };
            let color = get(info.hbmColor);
            let mask = get(info.hbmMask);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
            if w == 0 || h == 0 {
                return None;
            }
            // BGRA to RGBA; an icon without alpha takes it from its mask.
            let has_alpha = color.chunks_exact(4).any(|p| p[3] != 0);
            let rgba = color
                .chunks_exact(4)
                .zip(mask.chunks_exact(4))
                .flat_map(|(c, m)| [c[2], c[1], c[0], if has_alpha { c[3] } else if m[0] == 0 { 255 } else { 0 }])
                .collect();
            Some((w, h, rgba))
        }
    }
}
