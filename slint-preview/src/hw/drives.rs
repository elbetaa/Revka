//! Drive temperatures (NVMe, SATA SSDs and hard drives), through Windows' own storage query.
//! No driver and no admin rights needed; drives behind some RAID controllers or USB enclosures
//! don't report one.

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    /// "Samsung SSD 990 PRO 2TB"
    pub name: String,
    /// "NVMe", "SATA", "USB"…
    pub bus: &'static str,
    pub temp_c: Option<f32>,
    /// The drive's own warning temperature, when it gives one.
    pub warn_c: Option<f32>,
}

fn bus_name(b: u32) -> &'static str {
    match b {
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        10 => "SAS",
        11 => "SATA",
        17 => "NVMe",
        _ => "Drive",
    }
}

#[cfg(windows)]
pub fn read() -> Vec<Drive> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::Ioctl::IOCTL_STORAGE_QUERY_PROPERTY;
    use windows::Win32::System::IO::DeviceIoControl;

    // STORAGE_PROPERTY_QUERY { PropertyId, QueryType = standard, AdditionalParameters }
    fn query(id: i32) -> [u8; 12] {
        let mut q = [0u8; 12];
        q[..4].copy_from_slice(&id.to_le_bytes());
        q
    }
    let u32_at = |b: &[u8], o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0);
    let i16_at = |b: &[u8], o: usize| b.get(o..o + 2).map(|s| i16::from_le_bytes(s.try_into().unwrap())).unwrap_or(0);
    let text_at = |b: &[u8], o: usize| -> String {
        if o == 0 || o >= b.len() {
            return String::new();
        }
        let end = b[o..].iter().position(|&c| c == 0).map_or(b.len(), |p| o + p);
        String::from_utf8_lossy(&b[o..end]).trim().to_string()
    };

    let mut out = Vec::new();
    for n in 0..16 {
        let path: Vec<u16> = format!("\\\\.\\PhysicalDrive{n}\0").encode_utf16().collect();
        unsafe {
            let Ok(h) = CreateFileW(PCWSTR(path.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) else { continue };
            if h.is_invalid() {
                continue;
            }
            let mut dev = vec![0u8; 1024];
            let mut got = 0u32;
            let q = query(0); // StorageDeviceProperty
            let ok = DeviceIoControl(h, IOCTL_STORAGE_QUERY_PROPERTY, Some(q.as_ptr() as *const _), q.len() as u32, Some(dev.as_mut_ptr() as *mut _), dev.len() as u32, Some(&mut got), None).is_ok();
            if !ok {
                let _ = CloseHandle(h);
                continue;
            }
            dev.truncate(got as usize);
            let vendor = text_at(&dev, u32_at(&dev, 12) as usize);
            let product = text_at(&dev, u32_at(&dev, 16) as usize);
            let bus = u32_at(&dev, 28);
            let name = if vendor.is_empty() || product.to_lowercase().starts_with(&vendor.to_lowercase()) { product } else { format!("{vendor} {product}") };

            let mut t = vec![0u8; 256];
            let q = query(52); // StorageDeviceTemperatureProperty
            let (mut temp_c, mut warn_c) = (None, None);
            if DeviceIoControl(h, IOCTL_STORAGE_QUERY_PROPERTY, Some(q.as_ptr() as *const _), q.len() as u32, Some(t.as_mut_ptr() as *mut _), t.len() as u32, Some(&mut got), None).is_ok() && got >= 28 {
                let count = u16::from_le_bytes([t[12], t[13]]);
                let temp = i16_at(&t, 26);
                // Index 0 is the drive's overall ("composite") temperature.
                if count > 0 && (1..=120).contains(&temp) {
                    temp_c = Some(temp as f32);
                }
                let warn = i16_at(&t, 10);
                if (40..=120).contains(&warn) {
                    warn_c = Some(warn as f32);
                }
            }
            let _ = CloseHandle(h);
            out.push(Drive { name: if name.is_empty() { format!("Drive {n}") } else { name }, bus: bus_name(bus), temp_c, warn_c });
        }
    }
    out
}

#[cfg(not(windows))]
pub fn read() -> Vec<Drive> {
    if std::env::var("GAMEKIT_DEMO_FANS").is_ok_and(|v| v == "1") {
        vec![
            Drive { name: "Samsung SSD 990 PRO 2TB".into(), bus: "NVMe", temp_c: Some(41.0), warn_c: Some(82.0) },
            Drive { name: "Crucial MX500 1TB".into(), bus: "SATA", temp_c: Some(33.0), warn_c: None },
            Drive { name: "WD Elements 25A3".into(), bus: "USB", temp_c: None, warn_c: None },
        ]
    } else {
        Vec::new()
    }
}
