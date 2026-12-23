//! Reading Windows' own events about frames (Event Tracing for Windows) inside Revka: the same
//! events PresentMon reads, without running it. A real-time session delivers each event within
//! about 100 ms, so the overlay's numbers can follow the game closely.
//!
//! Providers that report a game's frames:
//! - Microsoft-Windows-DXGI: Present start/stop (DirectX 10, 11 and 12)
//! - Microsoft-Windows-D3D9: Present start/stop (DirectX 9)
//! - Microsoft-Windows-DxgKrnl: the graphics kernel's present and flip events (every API,
//!   Vulkan and OpenGL included)

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::*;

pub const DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
pub const D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);
pub const DXGKRNL: GUID = GUID::from_u128(0x802EC45A_1E99_4B83_9920_87C98277BA9D);

/// Flush buffers on a timer in milliseconds rather than seconds.
const EVENT_TRACE_USE_MS_FLUSH_TIMER: u32 = 0x10;

/// What a callback gets for each event.
pub struct Event<'a> {
    pub provider: GUID,
    pub id: u16,
    pub opcode: u8,
    pub level: u8,
    pub keyword: u64,
    pub pid: u32,
    pub tid: u32,
    /// Performance-counter ticks (see `ticks_per_ms`).
    pub time: i64,
    pub data: &'a [u8],
}

type Callback = Box<dyn FnMut(&Event) + Send>;

/// A running session; stopping it (or dropping it) ends the reading thread.
pub struct Session {
    handle: CONTROLTRACE_HANDLE,
    name: Vec<u16>,
    stopped: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Performance-counter ticks in a millisecond.
pub fn ticks_per_ms() -> f64 {
    let mut f = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
    }
    f.max(1) as f64 / 1000.0
}

/// EVENT_TRACE_PROPERTIES followed by room for the session's name, 8-byte aligned.
fn properties(name: &[u16]) -> Vec<u64> {
    let head = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
    let total = head + name.len() * 2 + 2;
    let mut buf = vec![0u64; total.div_ceil(8)];
    let p = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*p).Wnode.BufferSize = total as u32;
        (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        // Time stamps from the performance counter.
        (*p).Wnode.ClientContext = 1;
        (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_USE_MS_FLUSH_TIMER;
        (*p).FlushTimer = 100;
        (*p).BufferSize = 64; // KB
        (*p).MinimumBuffers = 4;
        (*p).MaximumBuffers = 32;
        (*p).LoggerNameOffset = head as u32;
    }
    buf
}

fn stop_named(name: &[u16]) {
    let mut props = properties(name);
    unsafe {
        let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), PCWSTR(name.as_ptr()), props.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
    }
}

/// Ends a session left from an earlier run (by its name).
pub fn stop_leftover(name: &str) {
    let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
    stop_named(&w);
}

unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
    let Some(r) = rec.as_ref() else { return };
    let Some(cb) = (r.UserContext as *mut Callback).as_mut() else { return };
    let h = &r.EventHeader;
    let data = if r.UserData.is_null() || r.UserDataLength == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize)
    };
    let d = &h.EventDescriptor;
    cb(&Event { provider: h.ProviderId, id: d.Id, opcode: d.Opcode, level: d.Level, keyword: d.Keyword, pid: h.ProcessId, tid: h.ThreadId, time: h.TimeStamp, data });
}

impl Session {
    /// Starts a real-time session with these providers (GUID, level, keywords) and calls
    /// `callback` for every event on a thread of its own. Needs administrator rights.
    pub fn start(name: &str, providers: &[(GUID, u8, u64)], callback: Callback) -> Result<Session, String> {
        let wname: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut handle = CONTROLTRACE_HANDLE::default();
        let mut props = properties(&wname);
        let mut err: WIN32_ERROR = unsafe { StartTraceW(&mut handle, PCWSTR(wname.as_ptr()), props.as_mut_ptr() as *mut _) };
        if err == ERROR_ALREADY_EXISTS {
            stop_named(&wname);
            props = properties(&wname);
            err = unsafe { StartTraceW(&mut handle, PCWSTR(wname.as_ptr()), props.as_mut_ptr() as *mut _) };
        }
        if err != ERROR_SUCCESS {
            return Err(format!("StartTrace: {}", err.0));
        }
        for (guid, level, keywords) in providers {
            let e = unsafe { EnableTraceEx2(handle, guid, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, *level, *keywords, 0, 0, None) };
            if e != ERROR_SUCCESS {
                stop_named(&wname);
                return Err(format!("EnableTrace {guid:?}: {}", e.0));
            }
        }
        // The callback lives on the reading thread, which owns it until ProcessTrace returns.
        let ctx = Box::into_raw(Box::new(callback)) as usize;
        let mut reader_name = wname.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("frames-etw".into())
            .spawn(move || unsafe {
                let mut log = EVENT_TRACE_LOGFILEW::default();
                log.LoggerName = PWSTR(reader_name.as_mut_ptr());
                log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
                log.Anonymous2.EventRecordCallback = Some(on_event);
                log.Context = ctx as *mut _;
                let trace = OpenTraceW(&mut log);
                if trace.Value == u64::MAX {
                    let _ = tx.send(Err(format!("OpenTrace: {:?}", windows::core::Error::from_win32())));
                    drop(Box::from_raw(ctx as *mut Callback));
                    return;
                }
                let _ = tx.send(Ok(()));
                // Blocks until the session stops.
                let _ = ProcessTrace(&[trace], None, None);
                let _ = CloseTrace(trace);
                drop(Box::from_raw(ctx as *mut Callback));
            })
            .map_err(|e| e.to_string())?;
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Session { handle, name: wname, stopped, thread: Some(thread) }),
            Ok(Err(e)) => {
                stop_named(&wname);
                Err(e)
            }
            Err(_) => {
                stop_named(&wname);
                Err("the reader didn't start".into())
            }
        }
    }

    pub fn stop(&mut self) {
        if self.stopped.swap(true, Ordering::Relaxed) {
            return;
        }
        let mut props = properties(&self.name);
        unsafe {
            let _ = ControlTraceW(self.handle, PCWSTR::null(), props.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Development check (etwtest.flag next to the exe): once a game is in front, listens to every
/// frame-related event for 20 seconds next to PresentMon, and writes which events come how often
/// for the game (and for everyone) to shots\etw.log. That shows which events match the frame rate.
pub fn test_if_asked() {
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) else { return };
    let flag = dir.join("etwtest.flag");
    if !flag.exists() {
        return;
    }
    let _ = std::fs::remove_file(&flag);
    std::thread::spawn(move || {
        use std::collections::HashMap;
        use std::io::Write;
        let out = dir.join("shots");
        let _ = std::fs::create_dir_all(&out);
        let mut f = match std::fs::File::create(out.join("etw.log")) {
            Ok(f) => f,
            Err(_) => return,
        };
        let _ = writeln!(f, "etw test: waiting for a game in front (5 minutes at most)");
        let _ = f.flush();
        // The game the overlay follows.
        let mut pid = None;
        for _ in 0..300 {
            // The game, and the process that draws it (what the overlay counts) when that differs;
            // with etwtest-any.flag, whatever the overlay follows (a browser animation, say).
            let any = dir.join("etwtest-any.flag").exists();
            if let Some((p, _, _)) = super::game_window() {
                pid = Some(super::frames().and_then(|fr| fr.tracked()).unwrap_or(p));
                break;
            }
            if any {
                if let Some(p) = super::frames().and_then(|fr| fr.tracked()) {
                    let _ = std::fs::remove_file(dir.join("etwtest-any.flag"));
                    pid = Some(p);
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        let Some(pid) = pid else {
            let _ = writeln!(f, "no game came to the front");
            return;
        };
        // Let it settle (loading screens), then listen.
        std::thread::sleep(std::time::Duration::from_secs(10));
        let pid = super::frames().and_then(|fr| fr.tracked()).unwrap_or(pid);
        let _ = writeln!(f, "game pid {pid}");
        type Key = (&'static str, u16, u8);
        #[derive(Default)]
        struct Tally {
            n: u64,
            first: i64,
            last: i64,
        }
        let counts: Arc<std::sync::Mutex<(HashMap<Key, Tally>, HashMap<Key, u64>)>> = Default::default();
        // For the events that could be frames: a few payloads and how many swap chains (first 8 bytes).
        let looks: Arc<std::sync::Mutex<HashMap<Key, (Vec<String>, std::collections::HashSet<u64>)>>> = Default::default();
        let l2 = looks.clone();
        let c2 = counts.clone();
        let name = |g: &GUID| {
            if *g == DXGI {
                "DXGI"
            } else if *g == D3D9 {
                "D3D9"
            } else if *g == DXGKRNL {
                "DxgKrnl"
            } else {
                "other"
            }
        };
        let cb: Callback = Box::new(move |e: &Event| {
            let key = (name(&e.provider), e.id, e.opcode);
            let mut c = c2.lock().unwrap();
            *c.1.entry(key).or_default() += 1;
            if e.pid == pid && matches!((key.0, key.1), ("DXGI", 178 | 186) | ("DxgKrnl", 305 | 469 | 262 | 552)) {
                let mut l = l2.lock().unwrap();
                let entry = l.entry(key).or_default();
                if entry.0.len() < 1 {
                    entry.0.push(format!("level {} keyword {:#x}", e.level, e.keyword));
                }
                if e.data.len() >= 8 {
                    entry.1.insert(u64::from_le_bytes(e.data[..8].try_into().unwrap()));
                }
            }
            if e.pid == pid {
                let t = c.0.entry(key).or_default();
                if t.n == 0 {
                    t.first = e.time;
                }
                t.n += 1;
                t.last = e.time;
            }
        });
        let providers = [(DXGI, 5u8, u64::MAX), (D3D9, 5, u64::MAX), (DXGKRNL, 5, u64::MAX)];
        let mut s = match Session::start("RevkaFramesTest", &providers, cb) {
            Ok(s) => s,
            Err(e) => {
                let _ = writeln!(f, "session failed: {e}");
                return;
            }
        };
        let mut pm = Vec::new();
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if let Some(st) = super::frames().and_then(|fr| fr.stats()) {
                pm.push(st.fps);
            }
        }
        s.stop();
        let tpm = ticks_per_ms();
        let pm_avg = if pm.is_empty() { 0.0 } else { pm.iter().sum::<f32>() / pm.len() as f32 };
        let _ = writeln!(f, "PresentMon FPS over the 20 s: {pm_avg:.1} (samples {:?})", pm.iter().map(|v| v.round() as i32).collect::<Vec<_>>());
        let c = counts.lock().unwrap();
        let mut game: Vec<_> = c.0.iter().collect();
        game.sort_by(|a, b| b.1.n.cmp(&a.1.n));
        let _ = writeln!(f, "\nevents from the game (provider, id, opcode): count, per second over their own span");
        for (k, t) in game.iter().take(40) {
            let span = (t.last - t.first) as f64 / tpm / 1000.0;
            let rate = if span > 0.0 { (t.n.saturating_sub(1)) as f64 / span } else { 0.0 };
            let _ = writeln!(f, "  {:8} {:5} {:3}: {:7}  {:7.1}/s", k.0, k.1, k.2, t.n, rate);
        }
        let mut all: Vec<_> = c.1.iter().collect();
        all.sort_by(|a, b| b.1.cmp(a.1));
        let _ = writeln!(f, "\nevents from every process (top 40): count over 20 s");
        for (k, n) in all.iter().take(40) {
            let _ = writeln!(f, "  {:8} {:5} {:3}: {:7}  {:7.1}/s", k.0, k.1, k.2, n, **n as f64 / 20.0);
        }
        let _ = writeln!(f, "\npayloads (first 48 bytes) and distinct first-8-byte values");
        for (k, (p, d)) in looks.lock().unwrap().iter() {
            let _ = writeln!(f, "  {:8} {:5} {:3}: {} distinct; {:?}", k.0, k.1, k.2, d.len(), p);
        }
        let _ = writeln!(f, "done");
    });
}
