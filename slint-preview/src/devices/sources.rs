//! Where batteries are read from: Logitech (HID++), Razer, PlayStation and other game controllers,
//! headsets through HeadsetControl, and whatever Windows itself knows over Bluetooth.

use super::hid::{self, Conn, HidInfo};
use super::{Battery, Device, Kind};
use std::collections::HashMap;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- Logitech

const SOFTWARE_ID: u8 = 0x0B;

/// One HID++ collection (a receiver, or a device on a cable) and what it answered last.
pub struct Logitech {
    channels: HashMap<String, Conn>,
    /// Devices seen awake: kept listed as asleep while they don't answer.
    known: HashMap<(String, u8), Device>,
}

struct Hidpp<'a> {
    conn: &'a Conn,
    index: u8,
    features: HashMap<u16, u8>,
}

impl Hidpp<'_> {
    fn request(&self, feature: u8, function: u8, params: &[u8]) -> Option<[u8; 16]> {
        let mut r = [0u8; 20];
        r[0] = 0x11;
        r[1] = self.index;
        r[2] = feature;
        r[3] = (function << 4) | SOFTWARE_ID;
        for (i, p) in params.iter().take(16).enumerate() {
            r[4 + i] = *p;
        }
        if !self.conn.write(&r) {
            return None;
        }
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now()).as_millis().max(1) as u32;
            let Some(reply) = self.conn.read(left) else { continue };
            if reply.len() < 7 || reply[1] != self.index {
                continue;
            }
            // HID++ 1.0 error from the receiver: the device isn't there or is asleep.
            if reply[0] == 0x10 && reply[2] == 0x8F {
                return None;
            }
            if reply[0] != 0x11 || reply.len() < 20 {
                continue;
            }
            if reply[2] == 0xFF && reply[3] == feature && reply[4] == r[3] {
                return None;
            }
            if reply[2] == feature && reply[3] == r[3] {
                let mut out = [0u8; 16];
                out.copy_from_slice(&reply[4..20]);
                return Some(out);
            }
        }
        None
    }

    fn feature(&mut self, id: u16) -> u8 {
        if let Some(i) = self.features.get(&id) {
            return *i;
        }
        let i = self.request(0, 0, &[(id >> 8) as u8, id as u8]).map_or(0, |r| r[0]);
        self.features.insert(id, i);
        i
    }

    fn probe(&self) -> bool {
        self.request(0, 1, &[0, 0, 0x5A]).is_some_and(|r| r[0] >= 2)
    }

    fn name_and_type(&mut self) -> (String, i32) {
        let f = self.feature(0x0005);
        if f == 0 {
            return ("Logitech device".into(), -1);
        }
        let count = self.request(f, 0, &[]).map_or(0, |r| r[0] as usize);
        let mut chars: Vec<u8> = Vec::new();
        while chars.len() < count {
            let Some(part) = self.request(f, 1, &[chars.len() as u8]) else { break };
            let take = 16.min(count - chars.len());
            chars.extend_from_slice(&part[..take]);
        }
        let name = String::from_utf8_lossy(&chars).trim_matches(|c: char| c == '\0' || c == ' ').to_string();
        let kind = self.request(f, 2, &[]).map_or(-1, |r| r[0] as i32);
        (if name.is_empty() { "Logitech device".into() } else { name }, kind)
    }

    fn battery(&mut self) -> Battery {
        let unified = self.feature(0x1004);
        if unified != 0 {
            if let Some(u) = self.request(unified, 1, &[]) {
                return Battery { percent: Some(u[0].min(100)), charging: matches!(u[2], 1 | 2), full: u[2] == 3, asleep: false };
            }
        }
        let status = self.feature(0x1000);
        if status != 0 {
            if let Some(s) = self.request(status, 0, &[]) {
                return Battery { percent: Some(s[0].min(100)), charging: matches!(s[2], 1 | 2 | 4), full: s[2] == 3, asleep: false };
            }
        }
        let voltage = self.feature(0x1001);
        if voltage != 0 {
            if let Some(v) = self.request(voltage, 0, &[]) {
                let mv = ((v[0] as i32) << 8) | v[1] as i32;
                return Battery { percent: Some(percent_from_voltage(mv)), charging: v[2] & 0x80 != 0, full: false, asleep: false };
            }
        }
        Battery::default()
    }
}

/// A typical Li-ion discharge curve, as Logitech's own software estimates it.
fn percent_from_voltage(mv: i32) -> u8 {
    const CURVE: [(i32, i32); 13] = [(4186, 100), (4067, 90), (3989, 80), (3922, 70), (3859, 60), (3811, 50), (3778, 40), (3751, 30), (3717, 20), (3671, 10), (3646, 5), (3579, 2), (3500, 0)];
    if mv >= CURVE[0].0 {
        return 100;
    }
    for i in 1..CURVE.len() {
        if mv >= CURVE[i].0 {
            let (hm, hp) = CURVE[i - 1];
            let (lm, lp) = CURVE[i];
            return (lp + (mv - lm) * (hp - lp) / (hm - lm)) as u8;
        }
    }
    0
}

impl Logitech {
    pub fn new() -> Self {
        Logitech { channels: HashMap::new(), known: HashMap::new() }
    }

    pub fn scan(&mut self) -> Vec<Device> {
        let mut out = Vec::new();
        let all = hid::enumerate(Some(0x046D));
        let collections: Vec<HidInfo> = all.into_iter().filter(|h| h.usage_page == 0xFF00 && h.usage == 0x0002).collect();
        for info in &collections {
            if !self.channels.contains_key(&info.path) {
                let Some(c) = Conn::open(info) else { continue };
                self.channels.insert(info.path.clone(), c);
            }
            let conn = &self.channels[&info.path];
            let receiver = info.name.to_ascii_lowercase().contains("receiver");
            let indices: &[u8] = if receiver { &[1, 2, 3, 4, 5, 6] } else { &[0xFF, 1] };
            for &index in indices {
                let mut d = Hidpp { conn, index, features: HashMap::new() };
                let key = (info.path.clone(), index);
                if d.probe() {
                    let (mut name, kind) = d.name_and_type();
                    if kind == 7 {
                        continue; // the receiver itself
                    }
                    if !name.to_ascii_lowercase().starts_with("logitech") {
                        name = format!("Logitech {name}");
                    }
                    let kind = match kind {
                        0 | 2 => Kind::Keyboard,
                        3..=5 => Kind::Mouse,
                        8 => Kind::Headset,
                        _ => Kind::Other,
                    };
                    let dev = Device {
                        key: format!("logitech:{:04X}:{index}:{name}", info.product),
                        name,
                        kind,
                        connection: if receiver { "Logitech receiver".into() } else { "USB cable".into() },
                        battery: d.battery(),
                    };
                    self.known.insert(key, dev.clone());
                    out.push(dev);
                } else if let Some(k) = self.known.get(&key) {
                    // Wireless mice sleep after a few seconds without movement; keep them listed.
                    let mut k = k.clone();
                    k.battery.asleep = true;
                    out.push(k);
                }
            }
        }
        // Forget receivers that were unplugged.
        let present: Vec<String> = collections.iter().map(|c| c.path.clone()).collect();
        self.channels.retain(|p, _| present.contains(p));
        self.known.retain(|(p, _), _| present.contains(p));
        out
    }
}

// ---------------------------------------------------------------- Razer

/// Razer's 90-byte feature-report protocol: battery (class 0x07, 0x80) and charging (0x84).
pub fn razer() -> Vec<Device> {
    let mut out = Vec::new();
    let mut seen: Vec<u16> = Vec::new();
    for info in hid::enumerate(Some(0x1532)).into_iter().filter(|h| h.feature_len >= 91) {
        if seen.contains(&info.product) {
            continue;
        }
        let Some(conn) = Conn::open(&info) else { continue };
        let command = |tx: u8, class: u8, id: u8, size: u8| -> Option<Vec<u8>> {
            let mut r = [0u8; 91];
            r[2] = tx;
            r[6] = size;
            r[7] = class;
            r[8] = id;
            let mut crc = 0u8;
            for b in &r[3..89] {
                crc ^= b;
            }
            r[89] = crc;
            for _ in 0..3 {
                if !conn.set_feature(&r) {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(if tx == 0xFF { 20 } else { 60 }));
                for _ in 0..8 {
                    let reply = conn.get_feature(0, 91)?;
                    match reply[1] {
                        0x02 if reply[7] == class && reply[8] == id => return Some(reply[9..89].to_vec()),
                        0x00 | 0x01 => std::thread::sleep(Duration::from_millis(15)),
                        0x03 | 0x05 => return None,
                        _ => break,
                    }
                }
            }
            None
        };
        let Some(tx) = [0x1Fu8, 0x3F, 0xFF, 0x9F].into_iter().find(|t| command(*t, 0x00, 0x81, 2).is_some()) else { continue };
        seen.push(info.product);
        let Some(level) = command(tx, 0x07, 0x80, 2) else { continue };
        let charging = command(tx, 0x07, 0x84, 2).is_some_and(|c| c[1] == 1);
        let name = if info.name.is_empty() { "Razer device".to_string() } else if info.name.to_ascii_lowercase().starts_with("razer") { info.name.clone() } else { format!("Razer {}", info.name) };
        out.push(Device {
            key: format!("razer:{:04X}", info.product),
            kind: guess_kind(&name),
            name,
            connection: "Wireless".into(),
            battery: Battery { percent: Some(((level[1] as f32) / 255.0 * 100.0).round() as u8), charging, full: false, asleep: false },
        });
    }
    out
}

// ---------------------------------------------------------------- ASUS ROG

/// ASUS ROG mice: a 0x12 0x07 request on the mouse's first interface (mi_00) answers with the
/// battery in byte 5 and charging in byte 10 (as G-Helper reads them). (product, name, wireless,
/// battery step: the Chakram reports 0–4, a quarter each).
const ASUS_MICE: [(u16, &str, bool, u8); 2] = [
    (0x18E5, "ASUS ROG Chakram", true, 25),
    (0x18E3, "ASUS ROG Chakram", false, 25),
];

pub fn asus() -> Vec<Device> {
    let mut out = Vec::new();
    let mut seen: Vec<u16> = Vec::new();
    let all = hid::enumerate(Some(0x0B05));
    for info in &all {
        crate::devlog::log("devices", &format!("asus: {:04X} page {:04X} usage {:04X} in {} out {} feature {} {}", info.product, info.usage_page, info.usage, info.input_len, info.output_len, info.feature_len, info.path));
    }
    for info in all {
        let Some(&(product, name, wireless, step)) = ASUS_MICE.iter().find(|m| m.0 == info.product) else { continue };
        if seen.contains(&product) || !info.path.to_ascii_lowercase().contains("mi_00") || info.output_len < 64 {
            continue;
        }
        let Some(conn) = Conn::open(&info) else { continue };
        // Old answers waiting in the queue are dropped first.
        while conn.read(5).is_some() {}
        let mut ask = vec![0u8; info.output_len];
        ask[1] = 0x12;
        ask[2] = 0x07;
        let mut reply = None;
        'tries: for _ in 0..3 {
            if !conn.write(&ask) {
                break;
            }
            for _ in 0..6 {
                match conn.read(300) {
                    Some(r) if r.len() > 10 && r[1] == 0xFF && r[2] == 0xAA => break 'tries,
                    Some(r) if r.len() > 10 && r[1] == 0x12 && r[2] == 0x07 => {
                        reply = Some(r);
                        break 'tries;
                    }
                    Some(_) => continue,
                    None => break,
                }
            }
        }
        let Some(r) = reply else { continue };
        seen.push(product);
        let charging = r[10] > 0;
        let level = (r[5] as u32 * step as u32).min(100) as u8;
        // The receiver answers 0 when the mouse is off or asleep.
        let asleep = wireless && level == 0 && !charging;
        out.push(Device {
            key: format!("asus:{product:04X}"),
            name: name.into(),
            kind: Kind::Mouse,
            connection: if wireless { "ASUS receiver".into() } else { "USB cable".into() },
            battery: Battery { percent: (!asleep).then_some(level), charging, full: false, asleep },
        });
    }
    out
}

// ---------------------------------------------------------------- PlayStation

/// DualSense, DualSense Edge and DualShock 4, by cable or Bluetooth: battery from their own input reports.
pub fn playstation() -> Vec<Device> {
    const MODELS: [(u16, &str); 5] = [
        (0x0CE6, "DualSense Wireless Controller"),
        (0x0DF2, "DualSense Edge Wireless Controller"),
        (0x05C4, "DualShock 4 Wireless Controller"),
        (0x09CC, "DualShock 4 Wireless Controller"),
        (0x0BA0, "DualShock 4 USB Wireless Adaptor"),
    ];
    let pads: Vec<HidInfo> = hid::enumerate(Some(0x054C)).into_iter().filter(|h| h.usage_page == 1 && h.usage == 5 && MODELS.iter().any(|m| m.0 == h.product)).collect();
    let count = pads.len();
    let mut out = Vec::new();
    for (n, info) in pads.iter().enumerate() {
        let bluetooth = info.input_len > 64;
        let dualsense = matches!(info.product, 0x0CE6 | 0x0DF2);
        let mut battery = Battery::default();
        if let Some(conn) = Conn::open(info) {
            if bluetooth {
                // Over Bluetooth the full report (with the battery) comes after the calibration is asked for.
                let _ = conn.get_feature(if dualsense { 0x05 } else { 0x02 }, if dualsense { 41 } else { 37 });
            }
            for _ in 0..20 {
                let Some(r) = conn.read(250) else { break };
                let at = if dualsense {
                    if r.first() == Some(&0x01) && !bluetooth { 53 } else if r.first() == Some(&0x31) { 54 } else { usize::MAX }
                } else if r.first() == Some(&0x01) && !bluetooth {
                    30
                } else if r.first() == Some(&0x11) {
                    32
                } else {
                    usize::MAX
                };
                let Some(&v) = r.get(at) else { continue };
                battery = if dualsense {
                    let state = v >> 4;
                    let level = ((v & 0x0F) as u32 * 10 + 5).min(100) as u8;
                    Battery { percent: Some(if state == 2 { 100 } else { level }), charging: state == 1, full: state == 2, asleep: false }
                } else {
                    let cable = v & 0x10 != 0;
                    let level = (v & 0x0F) as u32;
                    let pct = if cable { (level * 10).min(100) } else { (level * 10 + 5).min(100) } as u8;
                    Battery { percent: Some(pct), charging: cable && level < 11, full: cable && level >= 11, asleep: false }
                };
                break;
            }
        }
        let model = MODELS.iter().find(|m| m.0 == info.product).map_or("PlayStation controller", |m| m.1);
        out.push(Device {
            key: format!("ps:{:04X}:{}", info.product, n + 1),
            name: if count > 1 { format!("{model} {}", n + 1) } else { model.into() },
            kind: Kind::Controller,
            connection: if bluetooth { "Bluetooth".into() } else { "USB cable".into() },
            battery,
        });
    }
    out
}

// ---------------------------------------------------------------- Xbox and other controllers

/// Game controllers' batteries through Windows.Gaming.Input (Xbox pads over the wireless adapter,
/// Bluetooth or a cable).
pub fn controllers() -> Vec<Device> {
    #[cfg(windows)]
    {
        use windows::Gaming::Input::RawGameController;
        let mut out = Vec::new();
        let Ok(list) = RawGameController::RawGameControllers() else { return out };
        let Ok(n) = list.Size() else { return out };
        for i in 0..n {
            let Ok(c) = list.GetAt(i) else { continue };
            let vendor = c.HardwareVendorId().unwrap_or(0);
            let product = c.HardwareProductId().unwrap_or(0);
            if vendor == 0x054C {
                continue; // PlayStation pads are read directly, with their battery
            }
            let name = c.DisplayName().map(|s| s.to_string()).ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "Game controller".into());
            let mut battery = Battery::default();
            if let Ok(r) = c.TryGetBatteryReport() {
                let full = r.FullChargeCapacityInMilliwattHours().ok().and_then(|v| v.Value().ok()).unwrap_or(0);
                let left = r.RemainingCapacityInMilliwattHours().ok().and_then(|v| v.Value().ok()).unwrap_or(0);
                if full > 0 {
                    let status = r.Status().map(|s| s.0).unwrap_or(0);
                    // BatteryStatus: 0 not present, 1 discharging, 2 idle, 3 charging.
                    battery = Battery { percent: Some(((left as f32 / full as f32) * 100.0).round().clamp(0.0, 100.0) as u8), charging: status == 3, full: status == 2 && left >= full, asleep: false };
                }
            }
            let id = c.NonRoamableId().map(|s| s.to_string()).unwrap_or_default();
            out.push(Device {
                key: format!("pad:{vendor:04X}:{product:04X}:{id}"),
                name,
                kind: Kind::Controller,
                connection: if c.IsWireless().unwrap_or(false) { "Wireless".into() } else { "USB cable".into() },
                battery,
            });
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

// ---------------------------------------------------------------- Bluetooth

/// Battery levels Windows already knows for Bluetooth devices (the ones Settings shows).
pub fn bluetooth() -> Vec<Device> {
    #[cfg(windows)]
    unsafe {
        use windows::core::{GUID, PCWSTR};
        use windows::Win32::Devices::DeviceAndDriverInstallation::*;
        use windows::Win32::Devices::Properties::DEVPROPTYPE;
        use windows::Win32::Foundation::DEVPROPKEY;
        let battery_key = DEVPROPKEY { fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5), pid: 2 };
        let friendly = DEVPROPKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
        let desc = DEVPROPKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 2 };
        let mut out = Vec::new();
        let Ok(set) = SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_ALLCLASSES) else { return out };
        let mut i = 0;
        let mut seen: Vec<String> = Vec::new();
        loop {
            let mut info = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, i, &mut info).is_err() {
                break;
            }
            i += 1;
            let mut t = DEVPROPTYPE::default();
            let mut b = [0u8; 4];
            let mut size = 0u32;
            if SetupDiGetDevicePropertyW(set, &info, &battery_key, &mut t, Some(&mut b), Some(&mut size), 0).is_err() || size < 1 || b[0] > 100 {
                continue;
            }
            let text = |k: &DEVPROPKEY| -> Option<String> {
                let mut t = DEVPROPTYPE::default();
                let mut buf = [0u8; 512];
                let mut size = 0u32;
                SetupDiGetDevicePropertyW(set, &info, k, &mut t, Some(&mut buf), Some(&mut size), 0).ok()?;
                let w: Vec<u16> = buf[..size as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                Some(String::from_utf16_lossy(&w).trim_end_matches('\0').to_string())
            };
            let name = text(&friendly).or_else(|| text(&desc)).unwrap_or_else(|| "Bluetooth device".into());
            if seen.contains(&name) {
                continue;
            }
            seen.push(name.clone());
            out.push(Device { key: format!("bt:{name}"), kind: guess_kind(&name), name, connection: "Bluetooth".into(), battery: Battery { percent: Some(b[0]), ..Default::default() } });
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

// ---------------------------------------------------------------- Headsets

/// Headsets through HeadsetControl, when it's in Revka's tools folder (a separate program; Revka reads its output).
pub fn headsets() -> Vec<Device> {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) else { return Vec::new() };
    let Some(exe) = [dir.join("tools").join("HeadsetControl").join("headsetcontrol.exe"), dir.join("tools").join("headsetcontrol.exe")].into_iter().find(|p| p.exists()) else { return Vec::new() };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["-b", "-o", "json"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(o) = cmd.output() else { return Vec::new() };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else { return Vec::new() };
    let mut out = Vec::new();
    for d in v["devices"].as_array().cloned().unwrap_or_default() {
        let name = d["device"].as_str().unwrap_or("Headset").to_string();
        let b = &d["battery"];
        let level = b["level"].as_i64().filter(|l| *l >= 0).map(|l| l.min(100) as u8);
        let status = b["status"].as_str().unwrap_or("");
        out.push(Device {
            key: format!("headset:0x{:04x}:0x{:04x}", hex(&d["id_vendor"]), hex(&d["id_product"])),
            name,
            kind: Kind::Headset,
            connection: "Wireless receiver".into(),
            battery: Battery { percent: level, charging: status == "BATTERY_CHARGING", full: false, asleep: status == "BATTERY_UNAVAILABLE" },
        });
    }
    out
}

/// HyperX devices plugged in that nothing above could read (HeadsetControl doesn't know every model), so they
/// still show up, with a note, instead of being missing.
pub fn hyperx_unread(known: &[Device]) -> Vec<Device> {
    let mut out: Vec<Device> = Vec::new();
    // Kingston-era HyperX (0x0951) and HP-era HyperX (0x03F0).
    for vendor in [0x0951u16, 0x03f0] {
        for info in super::hid::enumerate(Some(vendor)) {
            if vendor == 0x03f0 && !info.name.to_ascii_lowercase().contains("hyperx") {
                continue;
            }
            let key = format!("headset:0x{:04x}:0x{:04x}", info.vendor, info.product);
            let read = known.iter().any(|d| d.key.eq_ignore_ascii_case(&key));
            if read || out.iter().any(|d| d.key == key) {
                continue;
            }
            let name = if info.name.trim().is_empty() { "HyperX device".to_string() } else { info.name.trim().to_string() };
            // Wired-only HyperX gear has no battery to show.
            let n = name.to_ascii_lowercase();
            if !(n.contains("wireless") || n.contains("dongle") || n.contains("flight") || n.contains("2.4")) {
                continue;
            }
            out.push(Device { key, kind: guess_kind(&name), name, connection: "HyperX receiver · this model's battery can't be read yet".into(), battery: Battery::default() });
        }
    }
    out
}

/// "0x03f0", "03F0" or 1008 → 0x03f0.
fn hex(v: &serde_json::Value) -> u16 {
    if let Some(n) = v.as_u64() {
        return n as u16;
    }
    let t = v.as_str().unwrap_or("").trim();
    u16::from_str_radix(t.trim_start_matches("0x").trim_start_matches("0X"), 16).unwrap_or(0)
}

pub fn guess_kind(name: &str) -> Kind {
    let n = name.to_ascii_lowercase();
    let any = |w: &[&str]| w.iter().any(|x| n.contains(x));
    if any(&["mouse", "mx ", "trackball", "viper", "deathadder", "basilisk", "naga", "orochi", "cobra", "superlight", "g pro", "g502", "g305"]) {
        Kind::Mouse
    } else if any(&["keyboard", "keys", "blackwidow", "huntsman", "ornata", "deathstalker"]) {
        Kind::Keyboard
    } else if any(&["controller", "gamepad", "dualsense", "xbox", "wolverine", "kishi"]) {
        Kind::Controller
    } else if any(&["head", "buds", "airpods", "ear", "wh-", "wf-", "kraken", "blackshark", "barracuda", "arctis", "cloud"]) {
        Kind::Headset
    } else {
        Kind::Other
    }
}
