//! The PawnIO driver: a signed Windows driver that runs small, signed modules to read CPU and board
//! registers (the same driver and modules LibreHardwareMonitor and FanControl use). Revka only
//! talks to it; installing it is the user's choice (Settings > Sensors).
//!
//! Protocol: open \\?\GLOBALROOT\Device\PawnIO, load a module with one control call, then call the
//! module's functions by name with 64-bit arguments.

#[cfg(windows)]
use windows::{
    core::PCWSTR,
    Win32::Foundation::{CloseHandle, HANDLE},
    Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
    Win32::System::IO::DeviceIoControl,
};

/// The modules Revka carries (PawnIO.Modules 0.2.11, signed builds by namazso, LGPL-2.1: res/pawnio/COPYING).
pub mod modules {
    pub const INTEL_MSR: &[u8] = include_bytes!("../../res/pawnio/IntelMSR.bin");
    pub const AMD_FAMILY_17: &[u8] = include_bytes!("../../res/pawnio/AMDFamily17.bin");
    pub const LPC_IO: &[u8] = include_bytes!("../../res/pawnio/LpcIO.bin");
    pub const SMBUS_I801: &[u8] = include_bytes!("../../res/pawnio/SmbusI801.bin");
    pub const SMBUS_PIIX4: &[u8] = include_bytes!("../../res/pawnio/SmbusPIIX4.bin");
}

const DEVICE_TYPE: u32 = 41394 << 16;
const LOAD_BINARY: u32 = DEVICE_TYPE | (0x821 << 2);
const EXECUTE: u32 = DEVICE_TYPE | (0x841 << 2);
const NAME_LENGTH: usize = 32;

/// One loaded module. Each module gets its own handle to the driver.
pub struct Module {
    #[cfg(windows)]
    handle: HANDLE,
}

// The handle is only used by the thread that owns the module at a time.
unsafe impl Send for Module {}

/// Whether the driver is installed (its uninstall entry exists), and its version.
pub fn installed_version() -> Option<String> {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
        let key = HSTRING::from(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PawnIO");
        let value = HSTRING::from("DisplayVersion");
        let mut buf = [0u16; 64];
        let mut size = (buf.len() * 2) as u32;
        let ok = unsafe {
            RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
        }
        .is_ok();
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

impl Module {
    /// Opens the driver and loads a module; None when the driver isn't there or Revka isn't admin.
    pub fn load(binary: &[u8]) -> Option<Module> {
        #[cfg(windows)]
        unsafe {
            let path: Vec<u16> = "\\\\?\\GLOBALROOT\\Device\\PawnIO\0".encode_utf16().collect();
            let handle = CreateFileW(
                PCWSTR(path.as_ptr()),
                0xC000_0000, // GENERIC_READ | GENERIC_WRITE
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .ok()?;
            if handle.is_invalid() {
                return None;
            }
            let loaded = DeviceIoControl(handle, LOAD_BINARY, Some(binary.as_ptr() as *const _), binary.len() as u32, None, 0, None, None).is_ok();
            if !loaded {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Module { handle })
        }
        #[cfg(not(windows))]
        {
            let _ = binary;
            None
        }
    }

    /// Calls a module function by name; returns its output values, or None when the call failed.
    pub fn call(&self, name: &str, input: &[i64], outputs: usize) -> Option<Vec<i64>> {
        #[cfg(windows)]
        unsafe {
            let mut buf = vec![0u8; NAME_LENGTH + input.len() * 8];
            let n = name.len().min(NAME_LENGTH - 1);
            buf[..n].copy_from_slice(&name.as_bytes()[..n]);
            for (i, v) in input.iter().enumerate() {
                buf[NAME_LENGTH + i * 8..NAME_LENGTH + i * 8 + 8].copy_from_slice(&v.to_le_bytes());
            }
            let mut out = vec![0i64; outputs.max(1)];
            let mut read = 0u32;
            DeviceIoControl(
                self.handle,
                EXECUTE,
                Some(buf.as_ptr() as *const _),
                buf.len() as u32,
                Some(out.as_mut_ptr() as *mut _),
                (outputs * 8) as u32,
                Some(&mut read),
                None,
            )
            .ok()?;
            out.truncate((read / 8) as usize);
            Some(out)
        }
        #[cfg(not(windows))]
        {
            let _ = (name, input, outputs);
            None
        }
    }

    pub fn call1(&self, name: &str, input: &[i64]) -> Option<i64> {
        self.call(name, input, 1)?.first().copied()
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}
