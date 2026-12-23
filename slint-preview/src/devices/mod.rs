//! Devices: the batteries of wireless mice, keyboards, headsets and controllers, read every so often
//! on a thread of their own.

pub mod hid;
mod sources;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    Mouse,
    Keyboard,
    Headset,
    Controller,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Battery {
    pub percent: Option<u8>,
    pub charging: bool,
    pub full: bool,
    /// Not answering now (a sleeping wireless mouse); the level is the last one read.
    pub asleep: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub key: String,
    pub name: String,
    pub kind: Kind,
    pub connection: String,
    pub battery: Battery,
}

#[derive(Default)]
pub struct Shared {
    pub devices: Vec<Device>,
    pub scanning: bool,
    pub last: Option<Instant>,
    /// Set by the page's "Look again".
    pub wake: bool,
}

/// GAMEKIT_DEMO_DEVICES shows a few pretend devices.
fn demo() -> Vec<Device> {
    // Or a demo-devices.flag file next to Revka (for trying the taskbar batteries on a PC without any).
    let flag = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("demo-devices.flag"))).is_some_and(|f| f.exists());
    if std::env::var_os("GAMEKIT_DEMO_DEVICES").is_none() && !flag {
        return Vec::new();
    }
    vec![
        Device { key: "d1".into(), name: "Logitech PRO X 2 SUPERSTRIKE".into(), kind: Kind::Mouse, connection: "Logitech receiver".into(), battery: Battery { percent: Some(76), ..Default::default() } },
        Device { key: "d2".into(), name: "Xbox Wireless Controller".into(), kind: Kind::Controller, connection: "Wireless".into(), battery: Battery { percent: Some(14), ..Default::default() } },
        Device { key: "d3".into(), name: "SteelSeries Arctis Nova 7".into(), kind: Kind::Headset, connection: "Wireless receiver".into(), battery: Battery { percent: Some(52), charging: true, ..Default::default() } },
        Device { key: "d4".into(), name: "Logitech G915 TKL".into(), kind: Kind::Keyboard, connection: "Logitech receiver".into(), battery: Battery { percent: Some(88), asleep: true, ..Default::default() } },
    ]
}

/// Starts the reading thread: every 15 s for the first two minutes, then every minute, or at once when woken.
pub fn start() -> Arc<Mutex<Shared>> {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let s = shared.clone();
    std::thread::spawn(move || {
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
        }
        let started = Instant::now();
        let mut logitech = sources::Logitech::new();
        loop {
            s.lock().unwrap().scanning = true;
            let mut all: Vec<Device> = Vec::new();
            all.extend(logitech.scan());
            all.extend(sources::razer());
            all.extend(sources::asus());
            all.extend(sources::headsets());
            let hyperx = sources::hyperx_unread(&all);
            all.extend(hyperx);
            all.extend(sources::playstation());
            all.extend(sources::controllers());
            let bt = sources::bluetooth();
            all.extend(demo());
            // A Bluetooth entry for a device another source reads (with more detail) is dropped.
            let simple = |n: &str| n.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
            let named: Vec<String> = all.iter().map(|d| simple(&d.name)).collect();
            for d in bt {
                let n = simple(&d.name);
                if !named.iter().any(|m| m.len() > 3 && (m.contains(&n) || n.contains(m.as_str()))) {
                    all.push(d);
                }
            }
            let mut keys: Vec<String> = Vec::new();
            all.retain(|d| {
                let fresh = !keys.contains(&d.key);
                keys.push(d.key.clone());
                fresh
            });
            {
                let mut g = s.lock().unwrap();
                g.devices = all;
                g.scanning = false;
                g.last = Some(Instant::now());
            }
            let wait = if started.elapsed() < Duration::from_secs(120) { 15 } else { 60 };
            for _ in 0..wait * 2 {
                std::thread::sleep(Duration::from_millis(500));
                let mut g = s.lock().unwrap();
                if g.wake {
                    g.wake = false;
                    break;
                }
            }
        }
    });
    shared
}
