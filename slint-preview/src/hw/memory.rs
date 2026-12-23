//! RAM temperatures: the thermal sensor on each memory stick, read over the board's SMBus through
//! PawnIO (the same way LibreHardwareMonitor does it). Every DDR5 stick has one, in its SPD hub;
//! some DDR4 sticks carry a separate sensor chip. Only reads: nothing is ever written to a stick.
//!
//! RGB apps (iCUE, Armoury Crate…) use the same bus, so every access holds the shared
//! "Access_SMBUS.HTP.Method" mutex and gives up rather than wait when someone else has it.

use super::pawnio::{modules, Module};

#[derive(Clone, Debug, PartialEq)]
pub struct Stick {
    /// "DIMM 2"
    pub name: String,
    pub kind: &'static str,
    pub temp_c: Option<f32>,
}

#[derive(Clone, Copy)]
enum Kind {
    Ddr5,
    Ddr4,
}

pub struct Ram {
    bus: Module,
    sticks: Vec<(u8, Kind)>,
    scanned: bool,
}

const READ: i64 = 1;
const BYTE_DATA: i64 = 2;
const WORD_DATA: i64 = 3;

/// The 13-bit JEDEC temperature format (sign at bit 12, 1/16 °C), used by both kinds.
fn celsius(raw: u16) -> Option<f32> {
    let mut v = (raw & 0x1FFF) as i32;
    if v & 0x1000 != 0 {
        v -= 0x2000;
    }
    let t = v as f32 / 16.0;
    (1.0..110.0).contains(&t).then_some(t)
}

impl Ram {
    pub fn open(vendor: super::cpu::Vendor) -> Option<Ram> {
        let bus = match vendor {
            super::cpu::Vendor::Intel => Module::load(modules::SMBUS_I801)?,
            super::cpu::Vendor::Amd => Module::load(modules::SMBUS_PIIX4)?,
            super::cpu::Vendor::Other => return None,
        };
        Some(Ram { bus, sticks: Vec::new(), scanned: false })
    }

    fn byte(&self, addr: u8, reg: u8) -> Option<u8> {
        self.bus.call1("ioctl_smbus_xfer", &[addr as i64, READ, reg as i64, BYTE_DATA]).map(|v| v as u8)
    }

    fn word(&self, addr: u8, reg: u8) -> Option<u16> {
        self.bus.call1("ioctl_smbus_xfer", &[addr as i64, READ, reg as i64, WORD_DATA]).map(|v| v as u16)
    }

    /// Finds the sticks with a sensor (once).
    fn scan(&mut self) {
        self.scanned = true;
        // DDR5: an SPD5118 hub at 0x50–0x57 says 0x51 0x18 in its first two registers, and has its
        // sensor switched on (register 0x1A, bit 0 clear).
        for a in 0x50u8..=0x57 {
            if self.byte(a, 0x00) == Some(0x51) && self.byte(a, 0x01) == Some(0x18) && self.byte(a, 0x1A).is_some_and(|c| c & 1 == 0) {
                self.sticks.push((a, Kind::Ddr5));
            }
        }
        if !self.sticks.is_empty() {
            return;
        }
        // DDR4: a separate sensor chip at 0x18–0x1F with a maker ID and a sensible reading.
        for a in 0x18u8..=0x1F {
            let id = self.word(a, 0x06).map(u16::swap_bytes);
            if id.is_some_and(|i| i != 0 && i != 0xFFFF) && self.word(a, 0x05).map(u16::swap_bytes).and_then(celsius).is_some() {
                self.sticks.push((a, Kind::Ddr4));
            }
        }
    }

    pub fn read(&mut self) -> Option<Vec<Stick>> {
        let _lock = Lock::take()?;
        if !self.scanned {
            self.scan();
        }
        Some(
            self.sticks
                .iter()
                .map(|&(a, k)| {
                    let (n, kind, raw) = match k {
                        Kind::Ddr5 => (a - 0x50, "DDR5", self.word(a, 0x31)),
                        Kind::Ddr4 => (a - 0x18, "DDR4", self.word(a, 0x05).map(u16::swap_bytes)),
                    };
                    Stick { name: format!("DIMM {}", n + 1), kind, temp_c: raw.and_then(celsius) }
                })
                .collect(),
        )
    }
}

/// The shared SMBus mutex, held for one read.
struct Lock {
    #[cfg(windows)]
    h: windows::Win32::Foundation::HANDLE,
}

impl Lock {
    fn take() -> Option<Lock> {
        #[cfg(windows)]
        unsafe {
            use windows::core::w;
            use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
            let h = CreateMutexW(None, false, w!("Global\\Access_SMBUS.HTP.Method")).ok()?;
            let r = WaitForSingleObject(h, 50);
            if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
                Some(Lock { h })
            } else {
                let _ = windows::Win32::Foundation::CloseHandle(h);
                None
            }
        }
        #[cfg(not(windows))]
        None
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.h);
            let _ = windows::Win32::Foundation::CloseHandle(self.h);
        }
    }
}

/// Pretend sticks for trying the pages without the driver (GAMEKIT_DEMO_FANS=1).
pub fn demo() -> Vec<Stick> {
    vec![Stick { name: "DIMM 2".into(), kind: "DDR5", temp_c: Some(44.5) }, Stick { name: "DIMM 4".into(), kind: "DDR5", temp_c: Some(46.0) }]
}
