//! Which program is a game: one installed by a game launcher, or one that fills its screen and is
//! drawing frames. Browsers, players, launchers and work apps never count.

use crate::tweaks::reg::{self, Hive};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct LibraryGame {
    pub name: String,
    /// The install folder, lower case, ending in a backslash.
    pub folder: String,
}

const NOT_GAMES: &[&str] = &[
    "explorer", "chrome", "msedge", "firefox", "opera", "opera_gx", "brave", "vivaldi", "arc", "zen", "vlc", "mpv", "mpc-hc64",
    "potplayermini64", "netflix", "spotify", "discord", "obs64", "obs32", "steam", "steamwebhelper", "epicgameslauncher",
    "galaxyclient", "eadesktop", "upc", "battle.net", "riotclientservices", "xboxpcapp", "gamekit", "gamekit-slint", "revka",
    "applicationframehost", "searchhost", "startmenuexperiencehost", "shellexperiencehost", "lockapp", "textinputhost", "devenv",
    "code", "rider64", "photoshop", "premiere pro", "resolve", "blender", "teams", "ms-teams", "zoom", "slack", "winword", "excel",
    "powerpnt", "acrobat", "mstsc", "vmware", "virtualboxvm", "taskmgr", "claude", "windowsterminal", "cmd", "powershell",
    // Video players and clip apps: full-screen video isn't a game.
    "medal", "video.ui", "microsoft.media.player", "wmplayer", "plex", "kodi", "twitch", "potplayer", "potplayer64", "mpc-be64", "smplayer",
];

fn folder(p: &Path) -> String {
    let mut s = p.display().to_string().replace('/', "\\").to_ascii_lowercase();
    if !s.ends_with('\\') {
        s.push('\\');
    }
    s
}

/// Pulls every `"key" "value"` pair for a key out of Valve's text files.
fn vdf_values(text: &str, key: &str) -> Vec<String> {
    let pat = format!("\"{key}\"");
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let rest = l.strip_prefix(&pat).or_else(|| (l.len() >= pat.len() && l[..pat.len()].eq_ignore_ascii_case(&pat)).then(|| &l[pat.len()..]))?;
            let v = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
            Some(v.replace("\\\\", "\\"))
        })
        .collect()
}

fn steam(out: &mut Vec<LibraryGame>) {
    let Some(root) = reg::read(Hive::CurrentUser, r"Software\Valve\Steam", "SteamPath").and_then(|v| v.as_text().map(|s| s.replace('/', "\\"))) else { return };
    let mut libraries = vec![root.clone()];
    if let Ok(t) = std::fs::read_to_string(Path::new(&root).join("steamapps").join("libraryfolders.vdf")) {
        libraries.extend(vdf_values(&t, "path"));
    }
    libraries.dedup();
    for lib in libraries {
        let apps = Path::new(&lib).join("steamapps");
        let Ok(dir) = std::fs::read_dir(&apps) else { continue };
        for e in dir.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !n.starts_with("appmanifest_") {
                continue;
            }
            let Ok(t) = std::fs::read_to_string(e.path()) else { continue };
            let (Some(name), Some(dirname)) = (vdf_values(&t, "name").into_iter().next(), vdf_values(&t, "installdir").into_iter().next()) else { continue };
            if name.starts_with("Steamworks Common") || name.starts_with("Proton") || name.contains("Redistributable") {
                continue;
            }
            out.push(LibraryGame { name, folder: folder(&apps.join("common").join(dirname)) });
        }
    }
}

fn epic(out: &mut Vec<LibraryGame>) {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    let Ok(dir) = std::fs::read_dir(Path::new(&base).join(r"Epic\EpicGamesLauncher\Data\Manifests")) else { return };
    for e in dir.flatten() {
        let Ok(t) = std::fs::read_to_string(e.path()) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { continue };
        if let (Some(name), Some(loc)) = (v["DisplayName"].as_str(), v["InstallLocation"].as_str()) {
            out.push(LibraryGame { name: name.into(), folder: folder(Path::new(loc)) });
        }
    }
}

fn registry_games(out: &mut Vec<LibraryGame>) {
    for id in reg::subkeys(Hive::LocalMachine, r"SOFTWARE\WOW6432Node\GOG.com\Games") {
        let k = format!(r"SOFTWARE\WOW6432Node\GOG.com\Games\{id}");
        let text = |n: &str| reg::read(Hive::LocalMachine, &k, n).and_then(|v| v.as_text().map(str::to_string));
        if let (Some(name), Some(path)) = (text("gameName"), text("path")) {
            out.push(LibraryGame { name, folder: folder(Path::new(&path)) });
        }
    }
    for id in reg::subkeys(Hive::LocalMachine, r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs") {
        let k = format!(r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs\{id}");
        if let Some(dir) = reg::read(Hive::LocalMachine, &k, "InstallDir").and_then(|v| v.as_text().map(|s| s.replace('/', "\\"))) {
            let name = Path::new(dir.trim_end_matches('\\')).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            out.push(LibraryGame { name, folder: folder(Path::new(&dir)) });
        }
    }
}

/// Launchers that keep one folder per game.
fn folder_games(out: &mut Vec<LibraryGame>) {
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let mut roots: Vec<(PathBuf, bool)> = vec![
        (Path::new(&pf).join("EA Games"), false),
        (Path::new(&pf86).join("Origin Games"), false),
        (Path::new(&pf).join("Riot Games"), false),
        (Path::new(&pf86).join("Battle.net"), false),
    ];
    for letter in b'C'..=b'Z' {
        let d = format!("{}:\\", letter as char);
        if Path::new(&d).exists() {
            roots.push((Path::new(&d).join("XboxGames"), true));
            roots.push((Path::new(&d).join("Riot Games"), false));
            roots.push((Path::new(&d).join("Games"), false));
        }
    }
    let skip = ["riot client", "gamesave", "battle.net", "battle.net launcher"];
    for (root, xbox) in roots {
        let Ok(dir) = std::fs::read_dir(&root) else { continue };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !e.path().is_dir() || name.starts_with('.') || skip.contains(&name.to_ascii_lowercase().as_str()) {
                continue;
            }
            let path = if xbox && e.path().join("Content").is_dir() { e.path().join("Content") } else { e.path() };
            out.push(LibraryGame { name, folder: folder(&path) });
        }
    }
}

/// The installed games Revka can recognise (read-only; never touches game files).
pub fn library() -> Vec<LibraryGame> {
    let mut out = Vec::new();
    if cfg!(windows) {
        steam(&mut out);
        epic(&mut out);
        registry_games(&mut out);
        folder_games(&mut out);
    }
    out.retain(|g| Path::new(&g.folder).is_dir());
    out.sort_by(|a, b| a.folder.cmp(&b.folder));
    out.dedup_by(|a, b| a.folder == b.folder);
    out
}

/// The library game a program belongs to.
pub fn in_library<'a>(library: &'a [LibraryGame], exe: &str) -> Option<&'a LibraryGame> {
    let e = exe.to_ascii_lowercase();
    library.iter().filter(|g| e.starts_with(&g.folder)).max_by_key(|g| g.folder.len())
}

/// Anti-cheat starters, installers and crash reporters in a game's folder: they open first (or
/// beside the game) and show a small window, but the game is another program in the same folder.
pub fn starter(exe: &str) -> bool {
    let stem = Path::new(exe).file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    const NAMES: &[&str] = &[
        "start_protected_game", "easyanticheat", "easyanticheat_setup", "easyanticheat_eos", "easyanticheat_eos_setup", "eaclauncher",
        "beservice", "beservice_x64", "battleye", "battleyelauncher", "be_launcher", "vgc", "vgtray", "anticheatexpert", "ace-base",
        "crashreportclient", "unrealcefsubprocess", "ue4prereqsetup_x64", "ueprereqsetup_x64", "vc_redist.x64", "vc_redist.x86",
        "dxsetup", "dxwebsetup", "unins000", "uninstall", "crashpad_handler", "crashhandler", "cefsharp.browsersubprocess",
    ];
    NAMES.contains(&stem.as_str())
        || stem.ends_with("_be")
        || stem.ends_with("_eac")
        || stem.ends_with("-eac")
        || stem.ends_with("launcher")
        || stem.contains("crashreport")
}

/// Programs that are never games, by name.
pub fn never_a_game(exe: &str) -> bool {
    let stem = Path::new(exe).file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_ascii_lowercase();
    NOT_GAMES.contains(&stem.as_str()) || exe.to_ascii_lowercase().starts_with(&windows)
}

/// A name for a game from its program: "FarmingSimulator2025Game" → "Farming Simulator 2025 Game".
pub fn pretty_name(exe: &str) -> String {
    let stem = Path::new(exe).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let chars: Vec<char> = stem.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        if i > 0 {
            let p = chars[i - 1];
            let split = (c.is_uppercase() && p.is_lowercase()) || (c.is_ascii_digit() && p.is_alphabetic()) || (c.is_alphabetic() && p.is_ascii_digit());
            if split {
                out.push(' ');
            }
        }
        out.push(if *c == '_' || *c == '-' { ' ' } else { *c });
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}
