//! Replay's sound: everything you hear, or chosen apps on their own (Windows 10 2004 and later
//! can capture one program's sound), and the microphone. Every source is asked for the same
//! format (48 kHz, 16-bit stereo; Windows converts), kept in a small buffer, and a mixer turns
//! them into tracks on the recording's clock: track 1 is the mix, then one per source when
//! "separate tracks" is on. Volumes and the microphone options follow the settings live.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::Arc;
use windows::core::{Interface, HSTRING};
use windows_core::implement;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PropVariantToBSTR, PROPVARIANT};
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VT_BLOB;

pub const RATE: u32 = 48_000;
const HNS: i64 = 10_000_000;
/// How far behind live the mixer takes sound (see `run`).
const LAG: i64 = HNS / 20;

fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn format() -> WAVEFORMATEX {
    WAVEFORMATEX { wFormatTag: 1, nChannels: 2, nSamplesPerSec: RATE, nAvgBytesPerSec: RATE * 4, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 }
}

/// Where a source's sound comes from.
#[derive(Clone)]
enum From {
    /// Everything played on the default output.
    Everything,
    Microphone(String),
    /// A program and the programs it starts.
    Process(u32),
}

/// Samples from one source, waiting for the mixer (interleaved stereo).
type Buf = Arc<Mutex<VecDeque<i16>>>;

// ------------------------------------------------------------------ capture

/// The completion handler Windows calls when a per-app capture is ready.
#[implement(IActivateAudioInterfaceCompletionHandler, windows::Win32::System::Com::IAgileObject)]
struct Ready(SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
    fn ActivateCompleted(&self, _op: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

impl windows::Win32::System::Com::IAgileObject_Impl for Ready_Impl {}

/// An audio client for a source, set up for 48 kHz 16-bit stereo.
fn client(from: &From) -> Result<IAudioClient, String> {
    unsafe {
        let f = format();
        let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        match from {
            From::Everything | From::Microphone(_) => {
                let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
                let dev = match from {
                    From::Microphone(id) if !id.is_empty() => e.GetDevice(&HSTRING::from(id.as_str())).map_err(|e| format!("That microphone isn't there: {e}"))?,
                    From::Microphone(_) => e.GetDefaultAudioEndpoint(eCapture, eConsole).map_err(|e| format!("No microphone: {e}"))?,
                    _ => e.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| format!("No sound output: {e}"))?,
                };
                let c: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
                let loopback = if matches!(from, From::Everything) { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
                c.Initialize(AUDCLNT_SHAREMODE_SHARED, loopback | convert, 2_000_000, 0, &f, None).map_err(|e| e.to_string())?;
                Ok(c)
            }
            From::Process(pid) => {
                let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
                    ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                    Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 { ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: *pid, ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE } },
                };
                // The blob points at `params` here on the stack: Windows only reads it. Dropping a
                // PROPVARIANT frees its blob (PropVariantClear), which on memory Windows never
                // allocated corrupts the heap and ends Revka, so this one is never cleared.
                let mut pv = std::mem::ManuallyDrop::new(PROPVARIANT::default());
                {
                    let v = &mut *pv.Anonymous.Anonymous;
                    v.vt = VT_BLOB;
                    v.Anonymous.blob.cbSize = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
                    v.Anonymous.blob.pBlobData = &mut params as *mut _ as *mut u8;
                }
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                let handler: IActivateAudioInterfaceCompletionHandler = Ready(tx).into();
                let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*pv), &handler).map_err(|e| format!("Windows can't capture one app's sound here (needs Windows 10 2004 or later): {e}"))?;
                rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "The app's sound didn't answer.".to_string())?;
                let mut hr = windows::core::HRESULT(0);
                let mut unk: Option<windows::core::IUnknown> = None;
                op.GetActivateResult(&mut hr, &mut unk).map_err(|e| e.to_string())?;
                hr.ok().map_err(|e| e.to_string())?;
                let c: IAudioClient = unk.ok_or("no audio client")?.cast().map_err(|e| e.to_string())?;
                c.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK | convert, 2_000_000, 0, &f, None).map_err(|e| e.to_string())?;
                Ok(c)
            }
        }
    }
}

/// Reads a source into its buffer until `stop` (or the source goes away).
fn capture(from: From, buf: Buf, stop: Arc<AtomicBool>, name: String) {
    com();
    let c = match client(&from) {
        Ok(c) => c,
        Err(e) => {
            log(&format!("sound: {name}: {e}"));
            return;
        }
    };
    unsafe {
        let Ok(cap) = c.GetService::<IAudioCaptureClient>() else { return };
        if c.Start().is_err() {
            return;
        }
        log(&format!("sound: capturing {name}"));
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            let mut got: Vec<i16> = Vec::new();
            while let Ok(n) = cap.GetNextPacketSize() {
                if n == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags) = (0u32, 0u32);
                if cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    break;
                }
                let count = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    got.extend(std::iter::repeat(0).take(count));
                } else {
                    got.extend_from_slice(std::slice::from_raw_parts(data as *const i16, count));
                }
                let _ = cap.ReleaseBuffer(frames);
            }
            if !got.is_empty() {
                let mut b = buf.lock().unwrap();
                b.extend(got);
                // At most a second waiting (the mixer takes it every 10 ms).
                let max = RATE as usize * 2;
                if b.len() > max {
                    let extra = b.len() - max;
                    b.drain(..extra);
                }
            }
        }
        let _ = c.Stop();
    }
}

/// The screen test's player check: how loud everything played on the default output is, over
/// the next `ms` (at most a second), as RMS of 16-bit samples.
pub fn output_rms(ms: u64) -> f64 {
    let buf: Buf = Arc::new(Mutex::new(VecDeque::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (b, st) = (buf.clone(), stop.clone());
    let h = std::thread::spawn(move || capture(From::Everything, b, st, "player check".into()));
    std::thread::sleep(Duration::from_millis(ms.min(1000)));
    stop.store(true, Ordering::Relaxed);
    let _ = h.join();
    let b = buf.lock().unwrap();
    if b.is_empty() {
        return 0.0;
    }
    (b.iter().map(|&x| x as f64 * x as f64).sum::<f64>() / b.len() as f64).sqrt()
}

// ------------------------------------------------------------------ finding programs

/// Running programs whose name is `stem` (e.g. "discord"), only the first of a family (a program
/// started by another of the same name is in its tree already).
fn processes(stem: &str) -> Vec<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let mut all: Vec<(u32, u32, String)> = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let name = String::from_utf16_lossy(&e.szExeFile).trim_end_matches('\0').to_lowercase();
                all.push((e.th32ProcessID, e.th32ParentProcessID, name.trim_end_matches(".exe").to_string()));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
    }
    let want = stem.to_lowercase();
    all.iter()
        .filter(|(_, _, n)| *n == want)
        .filter(|(_, parent, _)| !all.iter().any(|(p, _, n)| p == parent && *n == want))
        .map(|(p, _, _)| *p)
        .collect()
}

// ------------------------------------------------------------------ the mixer

struct Source {
    key: String,
    bufs: Vec<Buf>,
    /// The programs already being captured (apps are looked for again every few seconds).
    pids: Vec<u32>,
    /// For each of `bufs`: taken from (it has had the cushion waiting since it last ran dry).
    primed: Vec<bool>,
}

/// Runs the sources and the mixer; tells `init` how many tracks there are.
pub fn run(t0: Instant, tx: Sender<super::win::Msg>, stop: Arc<AtomicBool>, init: SyncSender<usize>, c: ReplayConf, game_pid: u32) {
    com();
    let pacer = super::win::Pacer::new();
    let list = c.recorded_sources();
    let separate = c.separate_tracks && list.len() > 1;
    let tracks = if list.is_empty() { 0 } else { 1 + if separate { list.len() } else { 0 } };
    let _ = init.send(tracks);
    if tracks == 0 {
        return;
    }
    let mut sources: Vec<Source> = list.iter().map(|s| Source { key: s.key.clone(), bufs: Vec::new(), pids: Vec::new(), primed: Vec::new() }).collect();
    let spawn = |from: From, name: String, stop: &Arc<AtomicBool>| -> Buf {
        let buf: Buf = Arc::new(Mutex::new(VecDeque::new()));
        let (b, st) = (buf.clone(), stop.clone());
        std::thread::Builder::new().name("replay-sound".into()).spawn(move || capture(from, b, st, name)).ok();
        buf
    };
    let mut looked = Instant::now() - Duration::from_secs(60);
    let start = super::win::now(t0);
    let mut produced: i64 = 0;
    let mut conf_now = c.clone();
    let mut conf_read = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        // Sources: the fixed ones once, the apps whenever they appear.
        if looked.elapsed() > Duration::from_secs(3) {
            looked = Instant::now();
            for s in sources.iter_mut() {
                match s.key.as_str() {
                    "all" | "mic" => {
                        if s.bufs.is_empty() {
                            let from = if s.key == "all" { From::Everything } else { From::Microphone(c.mic_device.clone()) };
                            s.bufs.push(spawn(from, s.key.clone(), &stop));
                        }
                    }
                    key => {
                        let pids = if key == "game" { vec![game_pid].into_iter().filter(|p| *p != 0 && *p != std::process::id()).collect() } else { processes(key) };
                        for p in pids {
                            if !s.pids.contains(&p) {
                                s.pids.push(p);
                                s.bufs.push(spawn(From::Process(p), format!("{key} ({p})"), &stop));
                            }
                        }
                    }
                }
            }
        }
        if conf_read.elapsed() > Duration::from_millis(200) {
            conf_read = Instant::now();
            conf_now = conf();
        }
        pacer.wait(100_000);
        // As many frames as the clock says, 50 ms behind it (gap-free). The 50 ms are a cushion: a
        // source that hands its sound over a little late (the game keeping the PC busy) is still
        // in time, where before it gave a moment of silence. The times stay right: the first
        // frames are still the ones heard at `start`. About 10 KB a source.
        let expected = (super::win::now(t0) - start - LAG) * RATE as i64 / HNS;
        let need = (expected - produced).max(0) as usize;
        if need == 0 {
            continue;
        }
        let ptt_held = !conf_now.ptt || conf_now.ptt_vk == 0 || unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(conf_now.ptt_vk as i32) as u16 & 0x8000 != 0 };
        let mut per: Vec<Vec<i16>> = Vec::with_capacity(sources.len());
        for s in &mut sources {
            let mut mixed = vec![0i32; need * 2];
            s.primed.resize(s.bufs.len(), false);
            for (b, primed) in s.bufs.iter().zip(s.primed.iter_mut()) {
                let mut q = b.lock().unwrap();
                // Too far ahead (more than 200 ms waiting): drop the oldest to stay in sync.
                let max = need * 2 + RATE as usize * 2 / 5;
                if q.len() > max {
                    let extra = q.len() - max;
                    q.drain(..extra);
                }
                // A source is only taken from once it has the cushion (LAG) waiting: when it
                // starts, and again if it ever runs dry. Before, a source that started a little
                // after the mixer was taken from as soon as anything came, ran dry every few
                // turns and left a hole every 10 ms for the first second or so.
                let cushion = (LAG * RATE as i64 / HNS) as usize * 2;
                if !*primed {
                    if q.len() < need * 2 + cushion {
                        continue;
                    }
                    *primed = true;
                }
                if q.len() < need * 2 {
                    *primed = false;
                }
                let take = (need * 2).min(q.len());
                for (i, v) in q.drain(..take).enumerate() {
                    mixed[i] += v as i32;
                }
            }
            let vol = conf_now.source(&s.key).volume.min(200) as i32;
            let mut out: Vec<i16> = mixed.iter().map(|v| (v * vol / 100).clamp(-32768, 32767) as i16).collect();
            if s.key == "mic" {
                if !ptt_held {
                    out.iter_mut().for_each(|v| *v = 0);
                } else {
                    if conf_now.mic_mono {
                        for fr in out.chunks_mut(2) {
                            if let [l, r] = fr {
                                let m = (*l as i32 + *r as i32).clamp(-32768, 32767) as i16;
                                *l = m;
                                *r = m;
                            }
                        }
                    }
                    if conf_now.noise_gate {
                        // Below about -45 dB over these 10 ms: silence.
                        let rms = (out.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / out.len().max(1) as f64).sqrt();
                        if rms < 180.0 {
                            out.iter_mut().for_each(|v| *v = 0);
                        }
                    }
                }
            }
            per.push(out);
        }
        let mut mix = vec![0i32; need * 2];
        for p in &per {
            for (i, v) in p.iter().enumerate() {
                mix[i] += *v as i32;
            }
        }
        let mut out = vec![mix.iter().map(|v| (*v).clamp(-32768, 32767) as i16).collect::<Vec<i16>>()];
        if separate {
            out.extend(per);
        }
        let t = start + produced * HNS / RATE as i64;
        produced += need as i64;
        if tx.send(super::win::Msg::Audio(t, out)).is_err() {
            break;
        }
    }
}

// ------------------------------------------------------------------ for the Audio tab

/// Microphones: (Windows id, name).
pub fn microphones() -> Vec<(String, String)> {
    com();
    unsafe {
        let Ok(e) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return Vec::new() };
        let Ok(list) = e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else { return Vec::new() };
        let n = list.GetCount().unwrap_or(0);
        (0..n)
            .filter_map(|i| {
                let d = list.Item(i).ok()?;
                let id = d.GetId().ok()?;
                let id_s = id.to_string().ok()?;
                CoTaskMemFree(Some(id.0 as *const _));
                let props = d.OpenPropertyStore(STGM_READ).ok()?;
                let v = props.GetValue(&PKEY_Device_FriendlyName).ok()?;
                let name = PropVariantToBSTR(&v).ok()?.to_string();
                Some((id_s, name))
            })
            .collect()
    }
}

/// Programs playing sound now (or that played since they started): their program names
/// (lower case, without .exe) and a display name.
/// The programs playing sound: (key, the app's name, whether it's an app to list). A game's own
/// programs and Windows' are returned unlisted, so the page can drop them from older lists.
pub fn playing_apps() -> Vec<(String, String, bool)> {
    com();
    let mut out: Vec<(String, String, bool)> = Vec::new();
    unsafe {
        let Ok(e) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let Ok(dev) = e.GetDefaultAudioEndpoint(eRender, eConsole) else { return out };
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(list) = mgr.GetSessionEnumerator() else { return out };
        let games = crate::boost::detect::library();
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(s) = list.GetSession(i) else { continue };
            let Ok(s2) = s.cast::<IAudioSessionControl2>() else { continue };
            let Ok(pid) = s2.GetProcessId() else { continue };
            if pid == 0 || pid == std::process::id() {
                continue;
            }
            let Some(exe) = crate::boost::win::exe_path(pid) else { continue };
            let stem = std::path::Path::new(&exe).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
            if stem.is_empty() || out.iter().any(|(k, _, _)| *k == stem) {
                continue;
            }
            // A game's own programs are its "Game audio"; Windows' own sounds aren't an app.
            if crate::appicons::is_game(&exe, &games) || crate::appicons::is_windows_part(&exe) {
                out.push((stem, String::new(), false));
                continue;
            }
            crate::appicons::save_icon(&stem, &exe);
            out.push((stem.clone(), crate::appicons::app_name(&exe), true));
        }
    }
    out
}
