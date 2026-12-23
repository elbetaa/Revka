//! Plain Windows HID access: list collections, open one, write and read reports with a timeout,
//! and feature reports. Used to read batteries from mice, keyboards and controllers.

#[derive(Clone, Debug)]
pub struct HidInfo {
    pub path: String,
    pub vendor: u16,
    pub product: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: usize,
    pub output_len: usize,
    pub feature_len: usize,
    pub name: String,
}

#[cfg(windows)]
mod imp {
    use super::HidInfo;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::Devices::HumanInterfaceDevice::*;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};

    fn open_raw(path: &str, access: u32, overlapped: bool) -> Option<HANDLE> {
        unsafe {
            CreateFileW(
                &HSTRING::from(path),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                if overlapped { FILE_FLAG_OVERLAPPED } else { FILE_FLAGS_AND_ATTRIBUTES(0) },
                None,
            )
            .ok()
            .filter(|h| !h.is_invalid())
        }
    }

    fn describe(path: &str, vendor: Option<u16>) -> Option<HidInfo> {
        unsafe {
            let h = open_raw(path, 0, false)?;
            let mut attr = HIDD_ATTRIBUTES { Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
            let mut out = None;
            if HidD_GetAttributes(h, &mut attr) && vendor.is_none_or(|v| v == attr.VendorID) {
                let mut pre = PHIDP_PREPARSED_DATA::default();
                if HidD_GetPreparsedData(h, &mut pre) {
                    let mut caps = HIDP_CAPS::default();
                    if HidP_GetCaps(pre, &mut caps).0 == 0x0011_0000 {
                        let mut buf = [0u16; 128];
                        let name = if HidD_GetProductString(h, buf.as_mut_ptr() as *mut _, (buf.len() * 2) as u32) {
                            String::from_utf16_lossy(&buf).trim_end_matches('\0').trim().to_string()
                        } else {
                            String::new()
                        };
                        out = Some(HidInfo {
                            path: path.to_string(),
                            vendor: attr.VendorID,
                            product: attr.ProductID,
                            usage_page: caps.UsagePage,
                            usage: caps.Usage,
                            input_len: caps.InputReportByteLength as usize,
                            output_len: caps.OutputReportByteLength as usize,
                            feature_len: caps.FeatureReportByteLength as usize,
                            name,
                        });
                    }
                    let _ = HidD_FreePreparsedData(pre);
                }
            }
            let _ = CloseHandle(h);
            out
        }
    }

    pub fn enumerate(vendor: Option<u16>) -> Vec<HidInfo> {
        let mut out = Vec::new();
        unsafe {
            let guid = HidD_GetHidGuid();
            let Ok(set) = SetupDiGetClassDevsW(Some(&guid), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) else { return out };
            let mut i = 0;
            loop {
                let mut data = SP_DEVICE_INTERFACE_DATA { cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
                if SetupDiEnumDeviceInterfaces(set, None, &guid, i, &mut data).is_err() {
                    break;
                }
                i += 1;
                let mut size = 0u32;
                let _ = SetupDiGetDeviceInterfaceDetailW(set, &data, None, 0, Some(&mut size), None);
                if size == 0 {
                    continue;
                }
                let mut buf = vec![0u8; size as usize + 8];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &data, Some(detail), size, None, None).is_err() {
                    continue;
                }
                let p = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                let mut len = 0;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let path = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                if let Some(info) = describe(&path, vendor) {
                    out.push(info);
                }
            }
            let _ = SetupDiDestroyDeviceInfoList(set);
        }
        out
    }

    /// An open collection.
    pub struct Conn {
        h: HANDLE,
        input_len: usize,
    }

    unsafe impl Send for Conn {}

    impl Drop for Conn {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.h);
            }
        }
    }

    impl Conn {
        pub fn open(info: &HidInfo) -> Option<Conn> {
            let h = open_raw(&info.path, GENERIC_READ.0 | GENERIC_WRITE.0, true)?;
            Some(Conn { h, input_len: info.input_len.max(64) })
        }

        fn io(&self, write: Option<&[u8]>, read: Option<&mut [u8]>, timeout_ms: u32) -> Option<usize> {
            unsafe {
                let ev = CreateEventW(None, true, false, PCWSTR::null()).ok()?;
                let mut ov = OVERLAPPED { hEvent: ev, ..Default::default() };
                let mut done = 0u32;
                let started = match (write, read) {
                    (Some(w), _) => WriteFile(self.h, Some(w), None, Some(&mut ov)),
                    (None, Some(r)) => ReadFile(self.h, Some(r), None, Some(&mut ov)),
                    _ => return None,
                };
                let ok = match started {
                    Ok(()) => GetOverlappedResult(self.h, &ov, &mut done, true).is_ok(),
                    Err(e) if e.code().0 as u32 == 0x8007_03E5 => {
                        // Pending: wait, or give up.
                        if WaitForSingleObject(ev, timeout_ms).0 == 0 {
                            GetOverlappedResult(self.h, &ov, &mut done, false).is_ok()
                        } else {
                            let _ = CancelIo(self.h);
                            let _ = GetOverlappedResult(self.h, &ov, &mut done, true);
                            false
                        }
                    }
                    Err(_) => false,
                };
                let _ = CloseHandle(ev);
                ok.then_some(done as usize)
            }
        }

        pub fn write(&self, report: &[u8]) -> bool {
            self.io(Some(report), None, 1000).is_some()
        }

        /// One input report, or None after the timeout.
        pub fn read(&self, timeout_ms: u32) -> Option<Vec<u8>> {
            let mut buf = vec![0u8; self.input_len];
            let n = self.io(None, Some(&mut buf), timeout_ms)?;
            buf.truncate(n);
            Some(buf)
        }

        pub fn set_feature(&self, report: &[u8]) -> bool {
            unsafe { HidD_SetFeature(self.h, report.as_ptr() as *const _, report.len() as u32) }
        }

        pub fn get_feature(&self, id: u8, len: usize) -> Option<Vec<u8>> {
            let mut buf = vec![0u8; len];
            buf[0] = id;
            unsafe { HidD_GetFeature(self.h, buf.as_mut_ptr() as *mut _, len as u32).then_some(buf) }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::HidInfo;
    pub fn enumerate(_vendor: Option<u16>) -> Vec<HidInfo> {
        Vec::new()
    }
    pub struct Conn;
    impl Conn {
        pub fn open(_info: &HidInfo) -> Option<Conn> {
            None
        }
        pub fn write(&self, _report: &[u8]) -> bool {
            false
        }
        pub fn read(&self, _timeout_ms: u32) -> Option<Vec<u8>> {
            None
        }
        pub fn set_feature(&self, _report: &[u8]) -> bool {
            false
        }
        pub fn get_feature(&self, _id: u8, _len: usize) -> Option<Vec<u8>> {
            None
        }
    }
}

pub use imp::{enumerate, Conn};
