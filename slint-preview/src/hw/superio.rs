//! The board's fan and temperature chip (the "Super I/O"), read through the PawnIO driver's LPC
//! module. This first version handles Nuvoton NCT6791D–NCT6799D chips, used on most ASUS boards and
//! many others (the Z790 Dark Hero has an NCT6798D).
//!
//! Fan control: a header is taken over by putting it in manual mode and writing a duty (0–255).
//! Its original mode and duty are saved first and written back when Revka lets go, and also from
//! the crash and freeze paths (see `emergency_restore`).
//!
//! Access is shared with other tools (the board maker's software, fan apps), so every use of the
//! chip holds the same Windows mutex they use.

use super::pawnio::{modules, Module};

pub struct Fan {
    pub label: String,
    pub rpm: Option<f32>,
}

pub struct BoardReading {
    pub fans: Vec<Fan>,
    pub board_c: Option<f32>,
    pub cpu_socket_c: Option<f32>,
}

pub struct SuperIo {
    module: Module,
    pub chip: String,
    slot: i64,
    base: u16,
    fan_count: usize,
    labels: Vec<String>,
    pwm_out: [u16; 7],
    /// Each header's mode and duty before Revka took it over.
    saved: Vec<Option<(u8, u8)>>,
}

const PWM_COMMAND: [u16; 7] = [0x109, 0x209, 0x309, 0x809, 0x909, 0xA09, 0xB09];
const CONTROL_MODE: [u16; 7] = [0x102, 0x202, 0x302, 0x802, 0x902, 0xA02, 0xB02];

/// What to write to hand every taken header back to the board, kept outside the reading thread
/// so a crash or a stuck thread can still do it.
struct Emergency {
    slot: i64,
    base: u16,
    writes: Vec<(u16, u8)>,
}

static EMERGENCY: std::sync::Mutex<Option<Emergency>> = std::sync::Mutex::new(None);

/// Hands every header Revka took back to the board's own settings. Safe to call from any thread,
/// from the crash handler, and more than once.
pub fn emergency_restore() {
    let Ok(guard) = EMERGENCY.try_lock() else { return };
    let Some(e) = guard.as_ref() else { return };
    if e.writes.is_empty() {
        return;
    }
    let Some(module) = Module::load(modules::LPC_IO) else { return };
    let Some(_bus) = IsaBus::lock() else { return };
    module.call("ioctl_select_slot", &[e.slot], 0);
    module.call("ioctl_find_bars", &[], 0);
    for (address, value) in &e.writes {
        write_reg(&module, e.base, *address, *value);
    }
}

fn write_reg(module: &Module, base: u16, address: u16, value: u8) {
    let (index, data) = (base as i64 + 5, base as i64 + 6);
    module.call("ioctl_pio_outb", &[index, BANK_SELECT as i64], 0);
    module.call("ioctl_pio_outb", &[data, (address >> 8) as i64], 0);
    module.call("ioctl_pio_outb", &[index, (address & 0xFF) as i64], 0);
    module.call("ioctl_pio_outb", &[data, value as i64], 0);
}

const FAN_COUNT_REGISTERS: [u16; 7] = [0x4B0, 0x4B2, 0x4B4, 0x4B6, 0x4B8, 0x4BA, 0x4CC];
const SYSTIN: u16 = 0x490;
const CPUTIN: u16 = 0x491;
const BANK_SELECT: u8 = 0x4E;
const HARDWARE_MONITOR_LDN: i64 = 0x0B;

impl SuperIo {
    pub fn open(board: &str) -> Option<SuperIo> {
        let module = Module::load(modules::LPC_IO)?;
        let _bus = IsaBus::lock()?;
        for slot in 0..2i64 {
            let reg_port: i64 = if slot == 0 { 0x2E } else { 0x4E };
            module.call("ioctl_select_slot", &[slot], 0)?;
            // Nuvoton/Winbond: two writes of 0x87 open the configuration space.
            module.call("ioctl_pio_outb", &[reg_port, 0x87], 0);
            module.call("ioctl_pio_outb", &[reg_port, 0x87], 0);
            let cfg = |r: i64| module.call1("ioctl_superio_inb", &[r]).map(|v| v as u8);
            let (Some(id), Some(rev)) = (cfg(0x20), cfg(0x21)) else { continue };
            let found = match (id, rev) {
                (0xC8, _) => Some(("NCT6791D", 6)),
                (0xC9, _) => Some(("NCT6792D", 6)),
                (0xD1, _) => Some(("NCT6793D", 6)),
                (0xD3, _) => Some(("NCT6795D", 6)),
                (0xD4, 0x23) => Some(("NCT6796D", 6)),
                (0xD4, 0x2A) => Some(("NCT6796D-R", 7)),
                (0xD4, 0x51) => Some(("NCT6797D", 7)),
                (0xD4, 0x2B) => Some(("NCT6798D", 7)),
                (0xD8, 0x02) => Some(("NCT6799D", 7)),
                _ => None,
            };
            let Some((chip, fan_count)) = found else {
                module.call("ioctl_pio_outb", &[reg_port, 0xAA], 0);
                continue;
            };
            module.call("ioctl_find_bars", &[], 0);
            module.call("ioctl_superio_outb", &[0x07, HARDWARE_MONITOR_LDN], 0);
            let word = |r: i64| Some(((cfg(r)? as u16) << 8) | cfg(r + 1)? as u16);
            let address = word(0x60);
            let verify = word(0x60);
            // Some chips lock the monitor's I/O space; LibreHardwareMonitor clears that bit too.
            if let Some(lock) = cfg(0x28) {
                if lock & 0x10 != 0 {
                    module.call("ioctl_superio_outb", &[0x28, (lock & !0x10) as i64], 0);
                }
            }
            module.call("ioctl_pio_outb", &[reg_port, 0xAA], 0);
            let base = match (address, verify) {
                (Some(a), Some(v)) if a == v && a >= 0x100 && a & 0xF000 == 0 => a & 0xFFF8,
                _ => continue,
            };
            let new_pwm = matches!(chip, "NCT6797D" | "NCT6798D" | "NCT6799D");
            let pwm_out = if new_pwm { [0x001, 0x003, 0x011, 0x013, 0x015, 0xA09, 0xB09] } else { [0x001, 0x003, 0x011, 0x013, 0x015, 0x017, 0x029] };
            return Some(SuperIo { module, chip: chip.into(), slot, base, fan_count, labels: labels(board, fan_count), pwm_out, saved: vec![None; fan_count] });
        }
        None
    }

    fn port_out(&self, port: u16, value: u8) {
        self.module.call("ioctl_pio_outb", &[port as i64, value as i64], 0);
    }

    fn port_in(&self, port: u16) -> Option<u8> {
        self.module.call1("ioctl_pio_inb", &[port as i64]).map(|v| v as u8)
    }

    /// Reads a banked register: bank in the high byte, register in the low byte.
    fn reg(&self, address: u16) -> Option<u8> {
        let (index, data) = (self.base + 5, self.base + 6);
        self.port_out(index, BANK_SELECT);
        self.port_out(data, (address >> 8) as u8);
        self.port_out(index, (address & 0xFF) as u8);
        self.port_in(data)
    }

    fn write(&self, address: u16, value: u8) {
        write_reg(&self.module, self.base, address, value);
    }

    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// A header's current duty, 0–100 %.
    pub fn duty(&self, i: usize) -> Option<f32> {
        let _bus = IsaBus::lock()?;
        self.reg(*self.pwm_out.get(i)?).map(|v| v as f32 / 2.55)
    }

    /// Takes a header over and sets its duty (0–100 %).
    pub fn set(&mut self, i: usize, percent: u8) -> bool {
        if i >= self.fan_count {
            return false;
        }
        let Some(_bus) = IsaBus::lock() else { return false };
        if self.saved[i].is_none() {
            let (Some(mode), Some(command)) = (self.reg(CONTROL_MODE[i]), self.reg(PWM_COMMAND[i])) else { return false };
            self.saved[i] = Some((mode, command));
            self.publish();
        }
        self.write(CONTROL_MODE[i], 0); // manual
        self.write(PWM_COMMAND[i], (percent.min(100) as f32 * 2.55).round() as u8);
        true
    }

    /// Gives a header back to the board.
    pub fn restore(&mut self, i: usize) {
        let Some((mode, command)) = self.saved.get_mut(i).and_then(|s| s.take()) else { return };
        if let Some(_bus) = IsaBus::lock() {
            self.write(CONTROL_MODE[i], mode);
            self.write(PWM_COMMAND[i], command);
        }
        self.publish();
    }

    pub fn restore_all(&mut self) {
        for i in 0..self.fan_count {
            self.restore(i);
        }
    }

    pub fn taken(&self, i: usize) -> bool {
        self.saved.get(i).is_some_and(|s| s.is_some())
    }

    fn publish(&self) {
        let writes = self
            .saved
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.map(|(m, c)| [(CONTROL_MODE[i], m), (PWM_COMMAND[i], c)]))
            .flatten()
            .collect();
        if let Ok(mut e) = EMERGENCY.lock() {
            *e = Some(Emergency { slot: self.slot, base: self.base, writes });
        }
    }

    pub fn read(&self) -> Option<BoardReading> {
        let _bus = IsaBus::lock()?;
        let fans = (0..self.fan_count)
            .map(|i| {
                let r = FAN_COUNT_REGISTERS[i];
                let rpm = match (self.reg(r), self.reg(r + 1)) {
                    (Some(high), Some(low)) => {
                        let count = ((high as u32) << 5) | (low as u32 & 0x1F);
                        if count >= 0x1FFF {
                            Some(0.0) // stopped or nothing plugged in
                        } else if count >= 0x15 {
                            Some(1.35e6 / count as f32)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                Fan { label: self.labels[i].clone(), rpm }
            })
            .collect();
        let temp = |r: u16| self.reg(r).map(|v| v as i8 as f32).filter(|t| *t > -55.0 && *t < 125.0);
        Some(BoardReading { fans, board_c: temp(SYSTIN), cpu_socket_c: temp(CPUTIN) })
    }
}

/// Header names as printed on the board, for boards Revka knows; numbered otherwise.
fn labels(board: &str, count: usize) -> Vec<String> {
    let b = board.to_ascii_uppercase();
    let known: Option<&[&str]> = if b.contains("MAXIMUS Z790 DARK HERO") {
        Some(&["CHA_FAN1", "CPU_FAN", "CHA_FAN2", "CHA_FAN3", "CHA_FAN4", "W_PUMP+", "AIO_PUMP"])
    } else if b.starts_with("ROG ") || b.starts_with("TUF ") || b.starts_with("PRIME ") || b.starts_with("PROART ") {
        // ASUS boards with these chips mostly share this order.
        Some(&["CHA_FAN1", "CPU_FAN", "CHA_FAN2", "CHA_FAN3", "CHA_FAN4", "W_PUMP+", "AIO_PUMP"])
    } else {
        None
    };
    (0..count)
        .map(|i| known.and_then(|k| k.get(i)).map_or_else(|| format!("Fan header {}", i + 1), |s| s.to_string()))
        .collect()
}

impl Drop for SuperIo {
    fn drop(&mut self) {
        self.restore_all();
    }
}

/// The mutex board tools share for the chip's ports.
struct IsaBus {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

impl IsaBus {
    fn lock() -> Option<IsaBus> {
        #[cfg(windows)]
        unsafe {
            use windows::core::w;
            use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
            let handle = CreateMutexW(None, false, w!("Global\\Access_ISABUS.HTP.Method")).ok()?;
            let r = WaitForSingleObject(handle, 100);
            if r != WAIT_OBJECT_0 && r != WAIT_ABANDONED {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
                return None;
            }
            Some(IsaBus { handle })
        }
        #[cfg(not(windows))]
        {
            Some(IsaBus {})
        }
    }
}

impl Drop for IsaBus {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.handle);
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}
