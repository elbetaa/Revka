//! Live readings: CPU and memory (sysinfo), graphics card load and video memory (Windows' own
//! counters, works for NVIDIA, AMD and Intel), and the graphics card temperature (NVIDIA through the
//! driver's NVML library, AMD through the driver's ADL library).

use serde::Serialize;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

/// One snapshot, sent to the window every second and read by the overlay.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub cpu_load: f32,
    /// The busiest single CPU thread (a game held back by one thread shows here).
    pub cpu_max_core: f32,
    /// Filled in by the sensor service when the driver is there (Slint version).
    pub cpu_temp: Option<f32>,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub gpu_load: Option<f32>,
    pub gpu_temp: Option<u32>,
    /// Where the graphics card temperature comes from.
    #[serde(skip)]
    pub gpu_temp_src: &'static str,
    pub vram_used_gb: Option<f64>,
    pub vram_total_gb: Option<f64>,
}

/// What doesn't change while Gamekit runs.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub cpu_name: String,
    pub cpu_threads: usize,
    pub gpu_name: Option<String>,
    pub ram_total_gb: f64,
    pub windows: String,
}

pub struct Sensors {
    sys: System,
    nvml: Option<nvml_wrapper::Nvml>,
    #[cfg(windows)]
    gpu: gpu::Gpu,
    #[cfg(windows)]
    amd: Option<amd::Adl>,
}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

impl Sensors {
    pub fn new() -> Self {
        let sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_usage())
                .with_memory(MemoryRefreshKind::nothing().with_ram()),
        )
        .expect("Windows didn't give system information");
        Self {
            sys,
            // Only there with an NVIDIA driver; anything else just has no temperature yet.
            nvml: nvml_wrapper::Nvml::init().ok(),
            #[cfg(windows)]
            gpu: gpu::Gpu::new(),
            #[cfg(windows)]
            amd: amd::Adl::open(),
        }
    }

    pub fn info(&mut self) -> Info {
        self.sys.refresh_cpu_all();
        let cpus = self.sys.cpus();
        Info {
            cpu_name: cpus.first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
            cpu_threads: cpus.len(),
            #[cfg(windows)]
            gpu_name: self.gpu.name.clone(),
            #[cfg(not(windows))]
            gpu_name: None,
            ram_total_gb: self.sys.total_memory() as f64 / GB,
            windows: System::long_os_version().unwrap_or_default(),
        }
    }

    pub fn read(&mut self) -> Stats {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        let mut s = Stats {
            cpu_load: self.sys.global_cpu_usage(),
            cpu_max_core: self.sys.cpus().iter().map(|c| c.usage()).fold(0.0, f32::max),
            ram_used_gb: self.sys.used_memory() as f64 / GB,
            ram_total_gb: self.sys.total_memory() as f64 / GB,
            ..Default::default()
        };
        if let Some(nvml) = &self.nvml {
            if let Ok(dev) = nvml.device_by_index(0) {
                s.gpu_temp = dev.temperature(nvml_wrapper::enum_wrappers::device::TemperatureSensor::Gpu).ok();
                if s.gpu_temp.is_some() {
                    s.gpu_temp_src = "NVIDIA driver (NVML)";
                }
            }
        }
        #[cfg(windows)]
        if s.gpu_temp.is_none() {
            if let Some(t) = self.amd.as_mut().and_then(|a| a.temperature()) {
                s.gpu_temp = Some(t);
                s.gpu_temp_src = "AMD driver (ADL)";
            }
        }
        #[cfg(windows)]
        {
            s.gpu_load = self.gpu.load();
            if let Some((used, total)) = self.gpu.vram() {
                s.vram_used_gb = Some(used as f64 / GB);
                s.vram_total_gb = Some(total as f64 / GB);
            }
        }
        s
    }
}

/// How busy the graphics card is right now (%, Task Manager's 3D load), measured over a short
/// moment. For Settings › Rendering's Automatic choice when Revka starts.
pub fn gpu_load_now() -> Option<f32> {
    #[cfg(windows)]
    {
        let mut g = gpu::Gpu::new();
        g.load()?;
        std::thread::sleep(std::time::Duration::from_millis(250));
        g.load()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
mod gpu {
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::System::Performance::*;

    pub struct Gpu {
        pub name: Option<String>,
        adapter: Option<IDXGIAdapter3>,
        total: u64,
        query: Option<(PDH_HQUERY, PDH_HCOUNTER)>,
        /// Video memory in use, the way Task Manager counts it (also right for built-in graphics).
        memory: Option<PDH_HCOUNTER>,
    }

    // The adapter and counter handles are only used from the sampling thread.
    unsafe impl Send for Gpu {}

    impl Gpu {
        pub fn new() -> Self {
            let mut gpu = Gpu { name: None, adapter: None, total: 0, query: None, memory: None };
            unsafe {
                // The first real graphics card (not Microsoft's software one), biggest memory first.
                if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
                    let mut best: Option<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)> = None;
                    let mut i = 0;
                    while let Ok(a) = factory.EnumAdapters1(i) {
                        i += 1;
                        let Ok(d) = a.GetDesc1() else { continue };
                        if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                            continue;
                        }
                        if best.as_ref().map_or(true, |(_, b)| d.DedicatedVideoMemory > b.DedicatedVideoMemory) {
                            best = Some((a, d));
                        }
                    }
                    if let Some((a, d)) = best {
                        let len = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                        gpu.name = Some(String::from_utf16_lossy(&d.Description[..len]).trim().to_string());
                        gpu.total = d.DedicatedVideoMemory as u64;
                        gpu.adapter = a.cast::<IDXGIAdapter3>().ok();
                    }
                }
                // Load: the same counter Task Manager's "3D" graph uses, summed over all programs.
                let mut q = PDH_HQUERY::default();
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut q) == 0 {
                    let mut c = PDH_HCOUNTER::default();
                    let path: Vec<u16> = "\\GPU Engine(*engtype_3D)\\Utilization Percentage\0".encode_utf16().collect();
                    if PdhAddEnglishCounterW(q, PCWSTR(path.as_ptr()), 0, &mut c) == 0 {
                        let mut m = PDH_HCOUNTER::default();
                        let mem: Vec<u16> = "\\GPU Adapter Memory(*)\\Dedicated Usage\0".encode_utf16().collect();
                        if PdhAddEnglishCounterW(q, PCWSTR(mem.as_ptr()), 0, &mut m) == 0 {
                            gpu.memory = Some(m);
                        }
                        PdhCollectQueryData(q);
                        gpu.query = Some((q, c));
                    } else {
                        PdhCloseQuery(q);
                    }
                }
            }
            gpu
        }

        pub fn vram(&self) -> Option<(u64, u64)> {
            // Task Manager's counter first (updated by load(), which runs just before).
            let used = self.memory.and_then(|m| unsafe { values(m) }).map(|v| v.into_iter().fold(0.0, f64::max) as u64);
            let a = self.adapter.as_ref()?;
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            unsafe { a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info).ok()? };
            let used = used.filter(|&u| u > 0).unwrap_or(info.CurrentUsage);
            Some((used, if self.total > 0 { self.total } else { info.Budget }))
        }

        pub fn load(&mut self) -> Option<f32> {
            let (q, c) = self.query?;
            unsafe {
                if PdhCollectQueryData(q) != 0 {
                    return None;
                }
                let total: f64 = values(c)?.into_iter().sum();
                Some(total.clamp(0.0, 100.0) as f32)
            }
        }
    }

    /// PDH_FMT_NOCAP100: report values over 100 as they are.
    const NOCAP100: u32 = 0x0000_8000;

    /// Every instance's value of a counter (one per program and engine, or per graphics card).
    unsafe fn values(c: PDH_HCOUNTER) -> Option<Vec<f64>> {
        let (mut size, mut count) = (0u32, 0u32);
        PdhGetFormattedCounterArrayW(c, PDH_FMT(PDH_FMT_DOUBLE.0 | NOCAP100), &mut size, &mut count, None);
        if size == 0 {
            return Some(Vec::new());
        }
        let mut buf = vec![0u8; size as usize];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if PdhGetFormattedCounterArrayW(c, PDH_FMT(PDH_FMT_DOUBLE.0 | NOCAP100), &mut size, &mut count, Some(items)) != 0 {
            return None;
        }
        Some(
            std::slice::from_raw_parts(items, count as usize)
                .iter()
                .filter(|i| i.FmtValue.CStatus == 0)
                .map(|i| i.FmtValue.Anonymous.doubleValue)
                .collect(),
        )
    }
}

/// AMD graphics temperature through the driver's own library (atiadlxx.dll), the same readings AMD's
/// software shows. Works for Radeon cards and the Radeon graphics built into Ryzen processors.
#[cfg(windows)]
mod amd {
    use std::ffi::c_void;
    use windows::core::{s, w};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type Malloc = unsafe extern "C" fn(i32) -> *mut c_void;
    type Create = unsafe extern "C" fn(Malloc, i32, *mut *mut c_void) -> i32;
    type Count = unsafe extern "C" fn(*mut c_void, *mut i32) -> i32;
    type Query = unsafe extern "C" fn(*mut c_void, i32, *mut Output) -> i32;

    // ADL_PMLOG_TEMPERATURE_EDGE, _GFX, _HOTSPOT, _SOC: the first one the card reports is used.
    const SENSORS: [usize; 4] = [8, 28, 27, 29];

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Sensor {
        supported: i32,
        value: i32,
    }

    #[repr(C)]
    pub struct Output {
        size: i32,
        sensors: [Sensor; 256],
    }

    extern "C" {
        fn malloc(size: usize) -> *mut c_void;
    }

    unsafe extern "C" fn alloc(size: i32) -> *mut c_void {
        malloc(size.max(0) as usize)
    }

    pub struct Adl {
        ctx: *mut c_void,
        query: Query,
        adapter: i32,
        sensor: usize,
        failures: u32,
    }

    // Only used from the sampling thread.
    unsafe impl Send for Adl {}

    impl Adl {
        pub fn open() -> Option<Adl> {
            unsafe {
                let lib = LoadLibraryW(w!("atiadlxx.dll")).ok()?;
                let create: Create = std::mem::transmute(GetProcAddress(lib, s!("ADL2_Main_Control_Create"))?);
                let count: Count = std::mem::transmute(GetProcAddress(lib, s!("ADL2_Adapter_NumberOfAdapters_Get"))?);
                let query: Query = std::mem::transmute(GetProcAddress(lib, s!("ADL2_New_QueryPMLogData_Get"))?);
                let mut ctx = std::ptr::null_mut();
                if create(alloc, 1, &mut ctx) != 0 || ctx.is_null() {
                    return None;
                }
                let mut n = 0;
                if count(ctx, &mut n) != 0 {
                    return None;
                }
                // Each card shows up once per display output: the first index that reports a temperature is the card.
                let mut out: Box<Output> = Box::new(std::mem::zeroed());
                for adapter in 0..n.clamp(0, 64) {
                    out.size = std::mem::size_of::<Output>() as i32;
                    if query(ctx, adapter, &mut *out) != 0 {
                        continue;
                    }
                    if let Some(&sensor) = SENSORS.iter().find(|&&i| out.sensors[i].supported != 0 && plausible(out.sensors[i].value).is_some()) {
                        return Some(Adl { ctx, query, adapter, sensor, failures: 0 });
                    }
                }
                None
            }
        }

        pub fn temperature(&mut self) -> Option<u32> {
            if self.failures > 30 {
                return None;
            }
            unsafe {
                let mut out: Box<Output> = Box::new(std::mem::zeroed());
                out.size = std::mem::size_of::<Output>() as i32;
                let t = if (self.query)(self.ctx, self.adapter, &mut *out) == 0 { plausible(out.sensors[self.sensor].value) } else { None };
                self.failures = if t.is_some() { 0 } else { self.failures + 1 };
                t
            }
        }
    }

    /// Some drivers report thousandths of a degree.
    fn plausible(v: i32) -> Option<u32> {
        let v = if v > 1000 { v / 1000 } else { v };
        (1..=150).contains(&v).then_some(v as u32)
    }
}
