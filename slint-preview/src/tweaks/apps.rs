//! Start-up apps (listed, and turned back on; Revka never turns them off) and the Store apps that
//! can be removed.

use super::reg::{self, Hive, Value};
use super::win;
use std::time::Duration;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\";

#[derive(Clone, Debug)]
pub struct StartupApp {
    /// "hive|approved key|value name", to turn it back on.
    pub id: String,
    pub name: String,
    pub command: String,
    pub location: &'static str,
    pub on: bool,
}

/// Whether Task Manager's flag (StartupApproved) lets it start: no entry, or an even first byte.
fn approved(h: Hive, key: &str, name: &str) -> bool {
    match reg::read(h, &format!("{APPROVED}{key}"), name) {
        Some(Value::Binary(b)) if !b.is_empty() => b[0] & 1 == 0,
        _ => true,
    }
}

fn hive_name(h: Hive) -> &'static str {
    match h {
        Hive::CurrentUser => "cu",
        Hive::LocalMachine => "lm",
    }
}

pub fn startup_apps() -> Vec<StartupApp> {
    #[cfg(not(windows))]
    demo_startup();
    let mut out = Vec::new();
    for (h, run, key, location) in [
        (Hive::CurrentUser, RUN, "Run", "Starts for you"),
        (Hive::LocalMachine, RUN, "Run", "Starts for everyone"),
        (Hive::LocalMachine, RUN32, "Run32", "Starts for everyone"),
    ] {
        for name in reg::value_names(h, run) {
            if name.is_empty() {
                continue;
            }
            let command = reg::read(h, run, &name).and_then(|v| v.as_text().map(str::to_string)).unwrap_or_default();
            out.push(StartupApp { id: format!("{}|{key}|{name}", hive_name(h)), on: approved(h, key, &name), name, command, location });
        }
    }
    let folders = [
        (Hive::CurrentUser, std::env::var("APPDATA").ok().map(|a| format!(r"{a}\Microsoft\Windows\Start Menu\Programs\Startup")), "Startup folder (you)"),
        (Hive::LocalMachine, std::env::var("ProgramData").ok().map(|a| format!(r"{a}\Microsoft\Windows\Start Menu\Programs\StartUp")), "Startup folder (everyone)"),
    ];
    for (h, folder, location) in folders {
        let Some(Ok(entries)) = folder.map(std::fs::read_dir) else { continue };
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().to_string();
            if file.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            let name = std::path::Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(file.clone());
            out.push(StartupApp { id: format!("{}|StartupFolder|{file}", hive_name(h)), on: approved(h, "StartupFolder", &file), name, command: e.path().display().to_string(), location });
        }
    }
    out.sort_by(|a, b| a.on.cmp(&b.on).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// Turns a start-up app on or off with the same flag Task Manager's Enable and Disable write
/// (turning off also stores when, as Task Manager does), so either one can undo the other.
pub fn set_startup(id: &str, on: bool) -> Result<(), String> {
    let mut parts = id.splitn(3, '|');
    let (Some(h), Some(key), Some(name)) = (parts.next(), parts.next(), parts.next()) else { return Err("Unknown app.".into()) };
    let h = if h == "lm" { Hive::LocalMachine } else { Hive::CurrentUser };
    let mut flags = vec![0u8; 12];
    if on {
        flags[0] = 2;
    } else {
        flags[0] = 3;
        // Windows file time: 100 ns steps since 1601.
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64 / 100).unwrap_or(0);
        flags[4..12].copy_from_slice(&(unix + 116_444_736_000_000_000).to_le_bytes());
    }
    reg::write(h, &format!("{APPROVED}{key}"), name, &Value::Binary(flags))
}

#[cfg(not(windows))]
fn demo_startup() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = reg::write(Hive::CurrentUser, RUN, "Discord", &Value::Str(r"C:\Users\you\AppData\Local\Discord\Update.exe --processStart Discord.exe".into()));
        let _ = reg::write(Hive::CurrentUser, RUN, "Steam", &Value::Str(r#""C:\Program Files (x86)\Steam\steam.exe" -silent"#.into()));
        let _ = reg::write(Hive::LocalMachine, RUN, "RtkAudUService", &Value::Str(r"C:\Windows\System32\RtkAudUService64.exe -background".into()));
        let mut off = vec![0u8; 12];
        off[0] = 3;
        let _ = reg::write(Hive::CurrentUser, &format!("{APPROVED}Run"), "Discord", &Value::Binary(off));
    });
}

// ---------------------------------------------------------------- Store apps

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum AppRisk {
    Safe,
    Caution,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct StoreApp {
    pub package: String,
    pub full_name: String,
    pub name: String,
    pub note: String,
    pub risk: AppRisk,
}

/// Part of Windows or needed by other apps: never listed.
const HIDDEN: &[&str] = &[
    "Microsoft.WindowsStore", "Microsoft.DesktopAppInstaller", "Microsoft.StorePurchaseApp", "Microsoft.SecHealthUI", "Microsoft.XboxIdentityProvider",
    "Microsoft.GamingServices", "Microsoft.Xbox.TCUI", "Microsoft.Services.Store.Engagement", "Microsoft.Winget.Source", "Microsoft.WindowsAppRuntime",
    "Microsoft.UI.Xaml", "Microsoft.VCLibs", "Microsoft.NET", "Microsoft.LanguageExperiencePack", "Microsoft.ApplicationCompatibilityEnhancements",
    "MicrosoftWindows.", "Microsoft.Windows.", "windows.", "Microsoft.AV1VideoExtension", "Microsoft.HEIFImageExtension", "Microsoft.HEVCVideoExtension",
    "Microsoft.VP9VideoExtensions", "Microsoft.WebMediaExtensions", "Microsoft.WebpImageExtension", "Microsoft.RawImageExtension", "Microsoft.MPEG2VideoExtension",
    "Microsoft.AVCEncoderVideoExtension", "Microsoft.DolbyAudioExtensions", "MicrosoftCorporationII.WinAppRuntime", "Microsoft.Ink.Handwriting",
    "Microsoft.WidgetsPlatformRuntime", "Microsoft.MicrosoftEdge", "Microsoft.Edge", "Microsoft.DirectXRuntime", "Microsoft.Office.ActionsServer",
];

/// Not needed by Windows or games.
const SAFE: &[(&str, &str)] = &[
    ("Microsoft.BingNews", "News"), ("Microsoft.BingWeather", "Weather"), ("Microsoft.BingSports", "Sports"), ("Microsoft.BingFinance", "Money"),
    ("Microsoft.BingSearch", "Bing Search"), ("Microsoft.GetHelp", "Get Help"), ("Microsoft.Getstarted", "Tips"),
    ("Microsoft.MicrosoftSolitaireCollection", "Solitaire Collection"), ("Microsoft.People", "People"), ("Microsoft.WindowsFeedbackHub", "Feedback Hub"),
    ("Microsoft.ZuneVideo", "Films & TV"), ("Microsoft.MicrosoftOfficeHub", "Microsoft 365 (Office)"), ("Microsoft.SkypeApp", "Skype"),
    ("Microsoft.Todos", "To Do"), ("Clipchamp.Clipchamp", "Clipchamp"), ("Microsoft.549981C3F5F10", "Cortana"),
    ("Microsoft.MixedReality.Portal", "Mixed Reality Portal"), ("Microsoft.WindowsMaps", "Maps"), ("Microsoft.PowerAutomateDesktop", "Power Automate"),
    ("MicrosoftTeams", "Teams (personal)"), ("MSTeams", "Teams"), ("Microsoft.Windows.DevHome", "Dev Home"), ("Microsoft.Copilot", "Copilot"),
    ("Microsoft.MicrosoftJournal", "Journal"), ("Microsoft.3DBuilder", "3D Builder"), ("Microsoft.Microsoft3DViewer", "3D Viewer"),
    ("Microsoft.Print3D", "Print 3D"), ("Microsoft.Wallet", "Wallet"), ("Microsoft.OneConnect", "Mobile Plans"), ("Microsoft.Messaging", "Messaging"),
    ("Microsoft.MSPaint", "Paint 3D"), ("MicrosoftCorporationII.QuickAssist", "Quick Assist"), ("king.com.", "Candy Crush"), ("Disney", "Disney+"),
    ("BytedancePte.Ltd.TikTok", "TikTok"), ("Facebook", "Facebook"), ("AmazonVideo.PrimeVideo", "Prime Video"),
    ("Microsoft.MicrosoftFamily", "Family Safety"), ("MicrosoftCorporationII.MicrosoftFamily", "Family Safety"),
    // More of Microsoft's extras (labels from Win11Debloat's list, MIT).
    ("Microsoft.BingFoodAndDrink", "Food & Drink"), ("Microsoft.BingHealthAndFitness", "Health & Fitness"), ("Microsoft.BingTranslator", "Translator"),
    ("Microsoft.BingTravel", "Travel"), ("Microsoft.PCManager", "PC Manager"), ("Microsoft.MicrosoftPowerBIForWindows", "Power BI"),
    ("Microsoft.NetworkSpeedTest", "Network Speed Test"), ("Microsoft.Office.OneNote", "OneNote (Store)"), ("Microsoft.Office.Sway", "Sway"),
    ("Microsoft.M365Companions", "Microsoft 365 Companions"), ("MicrosoftCorporationII.Windows365", "Windows 365"), ("Microsoft.Whiteboard", "Whiteboard"),
    ("Microsoft.SurfaceHub", "Surface Hub"), ("Microsoft.StartExperiencesApp", "Start experiences (ads in Start)"),
    // Promoted apps and games PC makers and Windows preinstall.
    ("ACGMediaPlayer", "ACG Media Player"), ("ActiproSoftwareLLC", "Actipro code writer"), ("AdobeSystemsIncorporated.AdobePhotoshopExpress", "Photoshop Express"),
    ("Amazon.com.Amazon", "Amazon"), ("Asphalt8Airborne", "Asphalt 8"), ("AutodeskSketchBook", "SketchBook"), ("CaesarsSlotsFreeCasino", "Caesars Slots"),
    ("COOKINGFEVER", "Cooking Fever"), ("CyberLinkMediaSuiteEssentials", "CyberLink Media Suite"), ("DisneyMagicKingdoms", "Disney Magic Kingdoms"),
    ("DrawboardPDF", "Drawboard PDF"), ("Duolingo-LearnLanguagesforFree", "Duolingo"), ("FarmVille2CountryEscape", "FarmVille 2"), ("Flipboard", "Flipboard"),
    ("HiddenCity", "Hidden City"), ("HULULLC.HULUPLUS", "Hulu"), ("iHeartRadio", "iHeartRadio"), ("Facebook.Instagram", "Instagram"),
    ("LinkedInforWindows", "LinkedIn"), ("MarchofEmpires", "March of Empires"), ("4DF9E0F8.Netflix", "Netflix"), ("NYTCrossword", "NYT Crossword"),
    ("OneCalendar", "One Calendar"), ("PandoraMediaInc", "Pandora"), ("PhototasticCollage", "Phototastic Collage"), ("PicsArt-PhotoStudio", "PicsArt"),
    ("PolarrPhotoEditorAcademicEdition", "Polarr"), ("flaregamesGmbH.RoyalRevolt", "Royal Revolt"), ("Sidia.LiveWallpaper", "Live Wallpaper"),
    ("SlingTV", "Sling TV"), ("TuneInRadio", "TuneIn Radio"), ("WinZipUniversal", "WinZip"), ("XINGAG.XING", "XING"),
    // PC makers' extras that nothing else needs.
    ("AcerIncorporated.AcerRegistration", "Acer Registration"), ("E0469640.SmartAppearance", "Smart Appearance"),
    ("AD2F1837.HPConnectedMusic", "HP Connected Music"), ("AD2F1837.HPConnectedPhotopoweredbySnapfish", "HP Connected Photo"),
    ("AD2F1837.HPFileViewer", "HP File Viewer"), ("AD2F1837.HPJumpStarts", "HP JumpStart"), ("AD2F1837.HPRegistration", "HP Registration"),
    ("AD2F1837.HPWelcome", "HP Welcome"), ("AD2F1837.HPWorkWell", "HP WorkWell"), ("AD2F1837.HPQuickTouch", "HP QuickTouch"),
    ("AD2F1837.HPEasyClean", "HP Easy Clean"), ("AD2F1837.HPAIExperienceCenter", "HP AI Experience Center"), ("AD2F1837.HPSureShieldAI", "HP Sure Shield AI"),
    ("AD2F1837.myHP", "myHP"), ("DellInc.DellDigitalDelivery", "Dell Digital Delivery"), ("DellInc.DellMobileConnect", "Dell Mobile Connect"),
    ("SAMSUNGELECTRONICSCO.LTD.SamsungWelcome", "Samsung Welcome"), ("SAMSUNGELECTRONICSCO.LTD.Bixby", "Bixby"), ("SAMSUNGELECTRONICSCO.LTD.PENUP", "PENUP"),
    ("SAMSUNGELECTRONICSCO.LTD.SamsungStudio", "Samsung Studio"), ("SAMSUNGELECTRONICSCO.LTD.SamsungScreenRecording", "Samsung Screen Recording"),
    ("SAMSUNGELECTRONICSCO.LTD.PCGallery", "Samsung Gallery"), ("SAMSUNGELECTRONICSCoLtd.SamsungFlux", "Samsung Flux"),
];

/// Useful to some people: listed with what removing them costs.
const CAUTION: &[(&str, &str, &str)] = &[
    ("Microsoft.Windows.Photos", "Photos", "Opens your pictures."),
    ("Microsoft.WindowsCalculator", "Calculator", "Windows has no other calculator."),
    ("Microsoft.WindowsCamera", "Camera", "Needed for the webcam app."),
    ("Microsoft.WindowsAlarms", "Clock", "Alarms, timers and focus sessions."),
    ("Microsoft.WindowsNotepad", "Notepad", "Opens text files."),
    ("Microsoft.Paint", "Paint", "Simple image editing."),
    ("Microsoft.ScreenSketch", "Snipping Tool", "Win+Shift+S screenshots stop working."),
    ("Microsoft.WindowsSoundRecorder", "Sound Recorder", "Records audio."),
    ("Microsoft.ZuneMusic", "Media Player", "Plays music and videos."),
    ("Microsoft.YourPhone", "Phone Link", "Connects your phone to the PC."),
    ("Microsoft.GamingApp", "Xbox", "Needed for PC Game Pass."),
    ("Microsoft.XboxApp", "Xbox Console Companion", "Old Xbox app."),
    ("Microsoft.XboxGamingOverlay", "Game Bar", "Win+G overlay, clips and screenshots in games."),
    ("Microsoft.XboxGameOverlay", "Game Bar plugin", "Part of Game Bar."),
    ("Microsoft.XboxSpeechToTextOverlay", "Game Bar speech to text", "Part of Game Bar."),
    ("Microsoft.WindowsTerminal", "Terminal", "Command line."),
    ("Microsoft.MicrosoftStickyNotes", "Sticky Notes", "Your notes are kept in your Microsoft account."),
    ("Microsoft.windowscommunicationsapps", "Mail and Calendar", "Old mail app."),
    ("Microsoft.OutlookForWindows", "Outlook (new)", "Mail and calendar."),
    ("SpotifyAB.SpotifyMusic", "Spotify", "Music."),
    ("NVIDIACorp.NVIDIAControlPanel", "NVIDIA Control Panel", "Graphics driver settings."),
    ("AdvancedMicroDevicesInc", "AMD Radeon Software", "Graphics driver settings."),
    ("AppUp.IntelGraphicsExperience", "Intel Graphics Command Center", "Graphics driver settings."),
    ("RealtekSemiconductorCorp", "Realtek Audio Console", "Sound driver settings."),
    ("DolbyLaboratories", "Dolby Access", "Sound settings."),
    ("Microsoft.OneDriveSync", "OneDrive", "Syncs your files with OneDrive."),
    ("MicrosoftCorporationII.WindowsSubsystemForLinux", "Windows Subsystem for Linux", "Runs Linux programs; your Linux files go with it."),
    ("Microsoft.WindowsSubsystemForLinux", "Windows Subsystem for Linux", "Runs Linux programs; your Linux files go with it."),
    // PC makers' control apps: often the only way to set fans, battery care, RGB or update the BIOS.
    ("B9ECED6F.ArmouryCrate", "Armoury Crate", "ASUS fans, RGB, performance modes and updates."),
    ("B9ECED6F.ASUSPCAssistant", "MyASUS", "ASUS battery care, fan modes, drivers and support."),
    ("B9ECED6F.Glidex", "GlideX", "ASUS screen sharing with your phone."),
    ("B9ECED6F.ScreenPadMaster", "ScreenPad", "Runs the second screen on ASUS laptops that have one."),
    ("9426MICRO-STARINTERNATION.MSICenter", "MSI Center", "MSI fans, RGB, performance modes and updates."),
    ("9426MICRO-STARINTERNATION.BusinessCenter", "MSI Business Center", "MSI device settings."),
    ("AD2F1837.OMENCommandCenter", "OMEN Gaming Hub", "HP OMEN performance modes, fans and RGB."),
    ("AD2F1837.HPSupportAssistant", "HP Support Assistant", "HP drivers, BIOS updates and support."),
    ("AD2F1837.HPPCHardwareDiagnosticsWindows", "HP PC Hardware Diagnostics", "Tests your HP's hardware."),
    ("AD2F1837.HPPowerManager", "HP Power Manager", "Battery care on HP laptops."),
    ("AD2F1837.HPPrinterControl", "HP Smart", "Your HP printer's app."),
    ("AD2F1837.HPPrivacySettings", "HP Privacy Settings", "HP's data sharing choices."),
    ("AD2F1837.HPQuickDrop", "HP QuickDrop", "Sends files between your phone and PC."),
    ("AD2F1837.HPSystemInformation", "HP System Information", "Shows your HP's model and serial number."),
    ("AD2F1837.HPDesktopSupportUtilities", "HP Support Utilities", "HP support tools."),
    ("E046963F.LenovoCompanion", "Lenovo Vantage", "Lenovo battery care, fan modes and updates."),
    ("LenovoCompanyLimited.LenovoVantageService", "Lenovo Vantage Service", "Needed by Lenovo Vantage."),
    ("DellInc.DellSupportAssistforPCs", "Dell SupportAssist", "Dell drivers, BIOS updates and support."),
    ("AcerIncorporated.AcerCareCenterS", "Acer Care Center", "Acer drivers and support."),
    ("SAMSUNGELECTRONICSCoLtd.SamsungQuickShare", "Quick Share", "Sends files to Samsung phones."),
    ("SAMSUNGELECTRONICSCO.LTD.SmartThingsWindows", "SmartThings", "Controls Samsung smart-home devices."),
    ("SAMSUNGELECTRONICSCoLtd.MultiControl", "Multi Control", "Shares mouse and keyboard with a Samsung tablet."),
    ("SAMSUNGELECTRONICSCoLtd.SecondScreen", "Second Screen", "Uses a Samsung tablet as a second screen."),
    ("SAMSUNGELECTRONICSCoLtd.SamsungNotes", "Samsung Notes", "Your Samsung notes."),
    ("LGElectronics.LGMonitorApp", "LG Switch", "Splits the screen on LG monitors."),
];

fn starts(name: &str, prefix: &str) -> bool {
    name.len() >= prefix.len() && name[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// "5319275A.WhatsAppDesktop" → "WhatsApp Desktop".
fn pretty(name: &str) -> String {
    let part = name.split('.').filter(|p| p.len() > 1 && !p.chars().all(|c| c.is_ascii_digit()) && *p != "Main" && *p != "Stable").last().unwrap_or(name);
    let mut out = String::new();
    let chars: Vec<char> = part.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() && chars[i - 1].is_lowercase() && chars.get(i + 1).is_some_and(|n| n.is_lowercase()) {
            out.push(' ');
        }
        out.push(*c);
    }
    out
}

/// The Store apps installed for this user that can be removed (slow: PowerShell).
pub fn store_apps() -> Result<Vec<StoreApp>, String> {
    let list: Vec<(String, String)> = if cfg!(windows) {
        let o = win::powershell(
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-AppxPackage | Where-Object { -not $_.IsFramework -and -not $_.NonRemovable -and $_.SignatureKind -ne 'System' } | ForEach-Object { $_.Name + '|' + $_.PackageFullName }",
            Duration::from_secs(90),
        );
        if !o.ok {
            return Err("Couldn't list the installed apps.".into());
        }
        o.text.lines().filter_map(|l| l.trim().split_once('|').map(|(a, b)| (a.to_string(), b.to_string()))).collect()
    } else {
        ["Microsoft.BingNews", "Microsoft.GetHelp", "Clipchamp.Clipchamp", "Microsoft.WindowsCalculator", "Microsoft.XboxGamingOverlay", "5319275A.WhatsAppDesktop", "Microsoft.Windows.Photos"]
            .iter()
            .map(|n| (n.to_string(), format!("{n}_1.0.0.0_x64__8wekyb3d8bbwe")))
            .collect()
    };
    let mut out: Vec<StoreApp> = Vec::new();
    for (package, full_name) in list {
        if package.is_empty() || HIDDEN.iter().any(|h| starts(&package, h)) || out.iter().any(|a| a.package == package) {
            continue;
        }
        let (name, note, risk) = if let Some((_, n)) = SAFE.iter().find(|(p, _)| starts(&package, p)) {
            (n.to_string(), "Not needed by Windows or games.".to_string(), AppRisk::Safe)
        } else if let Some((_, n, why)) = CAUTION.iter().find(|(p, _, _)| starts(&package, p)) {
            (n.to_string(), why.to_string(), AppRisk::Caution)
        } else if starts(&package, "Microsoft") {
            (pretty(&package), "Revka doesn't know this app. Check what it is before removing it.".into(), AppRisk::Unknown)
        } else {
            (pretty(&package), "Not part of Windows; you or your PC maker installed it. Remove it only if you don't use it.".into(), AppRisk::Unknown)
        };
        out.push(StoreApp { package, full_name, name, note, risk });
    }
    out.sort_by(|a, b| a.risk.cmp(&b.risk).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

pub fn remove_store_app(full_name: &str) -> Result<(), String> {
    if !cfg!(windows) {
        std::thread::sleep(Duration::from_millis(600));
        return Ok(());
    }
    let o = win::powershell(&format!("Remove-AppxPackage -Package '{}' -ErrorAction Stop", full_name.replace('\'', "''")), Duration::from_secs(120));
    if o.ok {
        Ok(())
    } else {
        Err(o.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Windows couldn't remove it.").to_string())
    }
}
