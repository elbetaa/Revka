//! CPU temperature and power through the PawnIO driver.
//! Intel: the per-core and package thermal registers (MSRs) and the RAPL energy counter.
//! AMD Ryzen (Zen 1–5): the Tctl/Tdie register over the SMN bus and the package energy counter.

use super::pawnio::{modules, Module};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Vendor {
    Intel,
    Amd,
    Other,
}

pub fn vendor() -> (Vendor, u32) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::__cpuid;
        let v = __cpuid(0);
        let mut name = [0u8; 12];
        name[0..4].copy_from_slice(&v.ebx.to_le_bytes());
        name[4..8].copy_from_slice(&v.edx.to_le_bytes());
        name[8..12].copy_from_slice(&v.ecx.to_le_bytes());
        let f = __cpuid(1).eax;
        let family = ((f >> 8) & 0xF) + if (f >> 8) & 0xF == 0xF { (f >> 20) & 0xFF } else { 0 };
        let vendor = match &name {
            b"GenuineIntel" => Vendor::Intel,
            b"AuthenticAMD" => Vendor::Amd,
            _ => Vendor::Other,
        };
        (vendor, family)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        (Vendor::Other, 0)
    }
}

/// One CPU reading.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuReading {
    pub package_c: Option<f32>,
    pub hottest_core_c: Option<f32>,
    pub package_w: Option<f32>,
}

pub struct Cpu {
    module: Module,
    vendor: Vendor,
    tjmax: f32,
    threads: usize,
    energy_unit: f64,
    last_energy: Option<(u64, Instant)>,
}

// Intel
const IA32_THERM_STATUS: i64 = 0x19C;
const IA32_PACKAGE_THERM_STATUS: i64 = 0x1B1;
const MSR_TEMPERATURE_TARGET: i64 = 0x1A2;
const MSR_RAPL_POWER_UNIT: i64 = 0x606;
const MSR_PKG_ENERGY_STATUS: i64 = 0x611;
// AMD
const AMD_RAPL_POWER_UNIT: i64 = 0xC001_0299;
const AMD_PKG_ENERGY_STATUS: i64 = 0xC001_029B;
const ZEN_REPORTED_TEMP_CTRL: i64 = 0x0005_9800;

impl Cpu {
    /// None when the driver isn't installed, Revka isn't running as admin, or the CPU isn't supported.
    pub fn open() -> Option<Cpu> {
        let (vendor, family) = vendor();
        let module = match vendor {
            Vendor::Intel => Module::load(modules::INTEL_MSR)?,
            // Zen and later are family 17h and up.
            Vendor::Amd if family >= 0x17 => Module::load(modules::AMD_FAMILY_17)?,
            _ => return None,
        };
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(64);
        let mut cpu = Cpu { module, vendor, tjmax: 100.0, threads, energy_unit: 0.0, last_energy: None };
        let unit_msr = match vendor {
            Vendor::Intel => {
                if let Some(v) = cpu.msr(MSR_TEMPERATURE_TARGET) {
                    let t = ((v >> 16) & 0xFF) as f32;
                    if t > 0.0 {
                        cpu.tjmax = t;
                    }
                }
                MSR_RAPL_POWER_UNIT
            }
            _ => AMD_RAPL_POWER_UNIT,
        };
        if let Some(units) = cpu.msr(unit_msr) {
            cpu.energy_unit = 1.0 / (1u64 << ((units >> 8) & 0x1F)) as f64;
        }
        Some(cpu)
    }

    pub fn vendor(&self) -> Vendor {
        self.vendor
    }

    fn msr(&self, index: i64) -> Option<u64> {
        self.module.call1("ioctl_read_msr", &[index]).map(|v| v as u64)
    }

    /// Reads an MSR on one logical CPU (the thermal registers are per core).
    fn msr_on(&self, thread: usize, index: i64) -> Option<u64> {
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
            unsafe {
                let me = GetCurrentThread();
                let old = SetThreadAffinityMask(me, 1usize << thread);
                if old == 0 {
                    return None;
                }
                let v = self.msr(index);
                SetThreadAffinityMask(me, old);
                v
            }
        }
        #[cfg(not(windows))]
        {
            let _ = thread;
            self.msr(index)
        }
    }

    pub fn read(&mut self, want_cores: bool) -> CpuReading {
        let mut r = CpuReading::default();
        match self.vendor {
            Vendor::Intel => {
                r.package_c = self.msr(IA32_PACKAGE_THERM_STATUS).and_then(|v| self.intel_temp(v));
                if want_cores {
                    r.hottest_core_c = (0..self.threads)
                        .filter_map(|t| self.msr_on(t, IA32_THERM_STATUS).and_then(|v| self.intel_temp(v)))
                        .fold(None, |m: Option<f32>, t| Some(m.map_or(t, |m| m.max(t))));
                }
                r.package_w = self.power(MSR_PKG_ENERGY_STATUS);
            }
            Vendor::Amd => {
                r.package_c = self.module.call1("ioctl_read_smn", &[ZEN_REPORTED_TEMP_CTRL]).map(|v| {
                    let v = v as u32;
                    let mut t = ((v >> 21) & 0x7FF) as f32 * 0.125;
                    // Some parts report with a 49 °C offset in this range.
                    if v & (1 << 19) != 0 {
                        t -= 49.0;
                    }
                    t
                });
                r.package_w = self.power(AMD_PKG_ENERGY_STATUS);
            }
            Vendor::Other => {}
        }
        r
    }

    fn intel_temp(&self, v: u64) -> Option<f32> {
        // Bit 31: the reading is valid. Bits 22:16: degrees below TjMax.
        (v & (1 << 31) != 0).then(|| self.tjmax - ((v >> 16) & 0x7F) as f32)
    }

    fn power(&mut self, msr: i64) -> Option<f32> {
        if self.energy_unit == 0.0 {
            return None;
        }
        let now = Instant::now();
        let energy = self.msr(msr)? & 0xFFFF_FFFF;
        let watts = self.last_energy.and_then(|(prev, at)| {
            let dt = now.duration_since(at).as_secs_f64();
            let delta = energy.wrapping_sub(prev) & 0xFFFF_FFFF;
            (dt > 0.05).then(|| (delta as f64 * self.energy_unit / dt) as f32)
        });
        self.last_energy = Some((energy, now));
        watts.filter(|w| *w >= 0.0 && *w < 1000.0)
    }
}
