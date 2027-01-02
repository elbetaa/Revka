//! The Library's player: Windows' Media Engine plays the clip (sound, picture timing and seeking
//! are Windows'), and each new picture is copied at a small size for the window to draw. Runs on
//! its own thread; the page sends it commands and gets pictures and the position back.
//!
//! A clip with separate sound tracks: the picture's engine plays the mix until a track's volume is
//! changed; then it's muted and each separate track plays in a sound-only engine of its own at its
//! own volume, started with the picture (see start_together).

use super::*;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows_core::implement;

/// The screen test's player check: every check of the tracks is logged.
pub static VERBOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The screen test's stream check: the attributes of each stream as the file reader sees them
/// (logged), kept so the player can log the same ones as Media Engine numbers its streams.
pub static PROBE: Mutex<Vec<windows::core::GUID>> = Mutex::new(Vec::new());

fn pv(v: &windows::Win32::System::Com::StructuredStorage::PROPVARIANT) -> String {
    unsafe { windows::Win32::System::Com::StructuredStorage::PropVariantToBSTR(v).map(|b| b.to_string()).unwrap_or_else(|_| "?".into()) }
}

pub fn probe_streams(path: &Path) {
    unsafe {
        let Ok(r) = MFCreateSourceReaderFromURL(&windows::core::HSTRING::from(path.as_os_str()), None) else { return };
        let mut p = std::ptr::null_mut();
        if r.GetServiceForStream(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &windows::core::GUID::zeroed(), &IMFMediaSource::IID, &mut p).is_err() || p.is_null() {
            return;
        }
        let src = IMFMediaSource::from_raw(p);
        let Ok(pd) = src.CreatePresentationDescriptor() else { return };
        let mut guids = Vec::new();
        for i in 0..pd.GetStreamDescriptorCount().unwrap_or(0) {
            let mut sel = windows::core::BOOL::default();
            let mut sd: Option<IMFStreamDescriptor> = None;
            if pd.GetStreamDescriptorByIndex(i, &mut sel, &mut sd).is_err() {
                continue;
            }
            let Some(sd) = sd else { continue };
            let mut line = format!("probe: reader stream {i}: id {}", sd.GetStreamIdentifier().unwrap_or(99));
            for k in 0..sd.GetCount().unwrap_or(0) {
                let mut g = windows::core::GUID::zeroed();
                let mut v = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::default();
                if sd.GetItemByIndex(k, &mut g, Some(&mut v)).is_ok() {
                    line += &format!(" | {g:?}={}", pv(&v));
                    if !guids.contains(&g) {
                        guids.push(g);
                    }
                }
            }
            log(&line);
        }
        *PROBE.lock().unwrap() = guids;
    }
}

/// Media Engine's events, collected for the player loop.
#[implement(IMFMediaEngineNotify)]
struct Events(Arc<Mutex<Vec<u32>>>);

impl IMFMediaEngineNotify_Impl for Events_Impl {
    fn EventNotify(&self, event: u32, _p1: usize, _p2: u32) -> windows::core::Result<()> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

/// Plays `path` until Close; `send` gets pictures and the position.
pub fn run(path: PathBuf, max: (u32, u32), tracks: Vec<(u32, f32)>, rx: Receiver<PlayerCmd>, send: Box<dyn Fn(PlayerUpdate) + Send>) {
    let _mf = super::win::MediaFoundation::start();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = play(&path, max, tracks, &rx, &*send) {
            send(PlayerUpdate { error: Some(e), ..Default::default() });
        }
    }
}

/// A sound-only engine playing one sound track (stream `stream`) of the clip.
unsafe fn track_engine(factory: &IMFMediaEngineClassFactory, path: &Path, stream: u32) -> Result<IMFMediaEngine, String> {
    unsafe {
        let e = |x: windows::core::Error| x.to_string();
        let events = Arc::new(Mutex::new(Vec::new()));
        let notify: IMFMediaEngineNotify = Events(events.clone()).into();
        let mut a: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut a, 1).map_err(e)?;
        let a = a.ok_or("no attributes")?;
        a.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify).map_err(e)?;
        let engine = factory.CreateInstance(MF_MEDIA_ENGINE_AUDIOONLY.0 as u32, &a).map_err(e)?;
        engine.SetSource(&BSTR::from(path.display().to_string())).map_err(e)?;
        let start = Instant::now();
        loop {
            if events.lock().unwrap().iter().any(|ev| *ev == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32) {
                break;
            }
            if start.elapsed() > Duration::from_secs(5) {
                let _ = engine.Shutdown();
                return Err("the track didn't open".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let ex: IMFMediaEngineEx = engine.cast().map_err(e)?;
        // `stream` is the file reader's number (audio_streams). Media Engine numbers the same
        // streams the other way round (the reader has the sound tracks then the picture, Media
        // Engine the picture then the sound tracks last to first): picking by the reader's number
        // played the wrong track (the first track's slider moved the last track, and so on).
        let n = ex.GetNumberOfStreams().map_err(e)?;
        let want = n.checked_sub(1 + stream).ok_or("no such track")?;
        for i in 0..n {
            ex.SetStreamSelection(i, i == want).map_err(e)?;
        }
        ex.ApplyStreamSelections().map_err(e)?;
        Ok(engine)
    }
}

/// Starts the picture and the tracks together: all paused, moved to `at` (the tracks to the
/// picture's time when None), then, if `play`, the tracks started once each has finished moving
/// and has sound ready, and the picture once their sound has begun (each at most half a second).
unsafe fn start_together(engine: &IMFMediaEngine, subs: &[IMFMediaEngine], at: Option<f64>, play: bool) {
    unsafe {
        if !subs.is_empty() {
            let _ = engine.Pause();
            for s in subs {
                let _ = s.Pause();
            }
        }
        if let Some(t) = at {
            let _ = engine.SetCurrentTime(t);
        }
        let t = at.unwrap_or_else(|| engine.GetCurrentTime());
        for s in subs {
            let _ = s.SetCurrentTime(t);
        }
        if !play {
            return;
        }
        if !subs.is_empty() {
            let ready = |x: &IMFMediaEngine| !x.IsSeeking().as_bool() && x.GetReadyState() as i32 >= MF_MEDIA_ENGINE_READY_HAVE_FUTURE_DATA.0;
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(500) && !(ready(engine) && subs.iter().all(ready)) {
                std::thread::sleep(Duration::from_millis(5));
            }
            // A sound engine's sound only starts ~130 ms after Play (the sound device starting),
            // the picture's clock at once: the tracks go first and the picture when they've begun.
            for s in subs {
                let _ = s.Play();
            }
            let t = subs[0].GetCurrentTime();
            let begun = Instant::now();
            while begun.elapsed() < Duration::from_millis(500) && subs.iter().any(|s| s.GetCurrentTime() <= t) {
                std::thread::sleep(Duration::from_millis(1));
            }
            if VERBOSE.load(std::sync::atomic::Ordering::Relaxed) {
                log(&format!("player: ready after {} ms, sound begun {} ms later", (begun - start).as_millis(), begun.elapsed().as_millis()));
            }
        }
        let _ = engine.Play();
    }
}

unsafe fn play(path: &Path, max: (u32, u32), tracks: Vec<(u32, f32)>, rx: &Receiver<PlayerCmd>, send: &dyn Fn(PlayerUpdate)) -> Result<(), String> {
    unsafe {
        let e = |x: windows::core::Error| x.to_string();
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).map_err(e)?;
        let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev.ok_or("no device")?, ctx.ok_or("no context")?);
        if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let mut token = 0u32;
        let mut dm: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut token, &mut dm).map_err(e)?;
        let dm = dm.ok_or("no device manager")?;
        dm.ResetDevice(&dev, token).map_err(e)?;

        let events = Arc::new(Mutex::new(Vec::new()));
        let notify: IMFMediaEngineNotify = Events(events.clone()).into();
        let mut a: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut a, 3).map_err(e)?;
        let a = a.ok_or("no attributes")?;
        a.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify).map_err(e)?;
        a.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &dm).map_err(e)?;
        a.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32).map_err(e)?;
        let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_ALL).map_err(e)?;
        let engine = factory.CreateInstance(0, &a).map_err(e)?;
        engine.SetSource(&BSTR::from(path.display().to_string())).map_err(e)?;

        // Waits for the clip to open, then plays it.
        let start = Instant::now();
        let mut ready = false;
        while !ready {
            for ev in events.lock().unwrap().drain(..) {
                if ev == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32 {
                    ready = true;
                } else if ev == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
                    let _ = engine.Shutdown();
                    return Err("Windows can't play this clip.".into());
                }
            }
            if start.elapsed() > Duration::from_secs(10) {
                let _ = engine.Shutdown();
                return Err("The clip didn't open.".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if VERBOSE.load(std::sync::atomic::Ordering::Relaxed) {
            if let Ok(ex) = engine.cast::<IMFMediaEngineEx>() {
                let guids = PROBE.lock().unwrap().clone();
                for i in 0..ex.GetNumberOfStreams().unwrap_or(0) {
                    let mut line = format!("probe: engine stream {i}:");
                    for g in &guids {
                        if let Ok(v) = ex.GetStreamAttribute(i, g) {
                            line += &format!(" | {g:?}={}", pv(&v));
                        }
                    }
                    log(&line);
                }
            }
        }
        let (mut vw, mut vh) = (0u32, 0u32);
        let _ = engine.GetNativeVideoSize(Some(&mut vw), Some(&mut vh));
        // The picture's size here: fitted into `max`, keeping its shape.
        let k = (max.0 as f64 / vw.max(1) as f64).min(max.1 as f64 / vh.max(1) as f64).min(1.0);
        let (w, h) = (((vw as f64 * k) as u32).max(2) & !1, ((vh as f64 * k) as u32).max(2) & !1);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut target = None;
        dev.CreateTexture2D(&desc, None, Some(&mut target)).map_err(e)?;
        let target = target.ok_or("no texture")?;
        let sdesc = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..desc };
        let mut staging = None;
        dev.CreateTexture2D(&sdesc, None, Some(&mut staging)).map_err(e)?;
        let staging = staging.ok_or("no texture")?;
        let dur = engine.GetDuration();
        // Separate sound tracks: while every track is at full volume the picture's engine plays the
        // mix (the clip's first sound track, the sum of the others) and nothing else is open: one
        // clock, so always in step, and less memory. Once a track's volume changes, each separate
        // track plays in a sound-only engine of its own and the picture's engine is muted.
        let mut subs: Vec<IMFMediaEngine> = Vec::new();
        let mut vols: Vec<f64> = tracks.iter().map(|t| t.1 as f64).collect();
        let mut master = 1.0f64;
        // The tracks didn't all open: the mix stays.
        let mut no_tracks = tracks.is_empty();
        let set_volumes = |subs: &[IMFMediaEngine], master: f64, vols: &[f64]| {
            for (k, t) in subs.iter().enumerate() {
                let _ = t.SetVolume((master * vols.get(k).copied().unwrap_or(1.0)).clamp(0.0, 1.0));
            }
        };
        let changed = |vols: &[f64]| vols.iter().any(|v| (v - 1.0).abs() > 0.001);
        // Opens the separate tracks and starts them with the picture.
        let open_tracks = |subs: &mut Vec<IMFMediaEngine>, no_tracks: &mut bool, master: f64, vols: &[f64]| {
            for &(si, _) in &tracks {
                match track_engine(&factory, path, si) {
                    Ok(t) => subs.push(t),
                    Err(err) => log(&format!("player: sound track {si}: {err}")),
                }
            }
            if subs.len() != tracks.len() {
                for t in subs.drain(..) {
                    let _ = t.Shutdown();
                }
                *no_tracks = true;
                return;
            }
            // The picture's engine keeps its streams as they are (changing them under the video
            // renderer crashed it) and is only muted: the tracks are heard instead.
            let _ = engine.SetMuted(true);
            set_volumes(subs, master, vols);
            log(&format!("player: {} separate sound tracks", subs.len()));
            let playing = !engine.IsPaused().as_bool();
            start_together(&engine, subs, None, playing);
        };
        if !no_tracks && changed(&vols) {
            open_tracks(&mut subs, &mut no_tracks, master, &vols);
        }
        start_together(&engine, &subs, None, true);
        let mut synced = Instant::now();

        let mut last_pts = -1i64;
        let mut last_sent = Instant::now();
        let mut ended = false;
        // The trimmed part, when it's less than the whole clip (see PlayerCmd::Range).
        let mut range: Option<(f64, f64)> = None;
        let mut pending: Vec<PlayerCmd> = Vec::new();
        'run: loop {
            // Everything waiting is taken at once, and only the last of several seeks is done:
            // dragging sends one per mouse move, and each seek waits for the picture.
            match rx.recv_timeout(Duration::from_millis(8)) {
                Ok(c) => {
                    pending.push(c);
                    pending.extend(rx.try_iter());
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let last_seek = pending.iter().rposition(|c| matches!(c, PlayerCmd::Seek(_)));
            for (n, cmd) in std::mem::take(&mut pending).into_iter().enumerate() {
            match cmd {
                PlayerCmd::Close => break 'run,
                PlayerCmd::Seek(_) if Some(n) != last_seek => {}
                PlayerCmd::Range(a, b) => {
                    range = (a > 0.05 || b < dur - 0.05).then_some((a, b));
                }
                PlayerCmd::Toggle => {
                    if engine.IsPaused().as_bool() {
                        // Outside the trimmed part (or at its end): play it from its start.
                        let pos = engine.GetCurrentTime();
                        let from = match range {
                            Some((a, b)) if ended || pos >= b - 0.05 || pos < a - 0.05 => Some(a),
                            _ => ended.then_some(0.0),
                        };
                        start_together(&engine, &subs, from, true);
                        ended = false;
                    } else {
                        let _ = engine.Pause();
                        for t in &subs {
                            let _ = t.Pause();
                        }
                    }
                }
                PlayerCmd::Seek(t) => {
                    let t = t.clamp(0.0, dur.max(0.0));
                    let playing = !engine.IsPaused().as_bool() && !ended;
                    start_together(&engine, &subs, Some(t), playing);
                    ended = false;
                }
                PlayerCmd::Volume(v) => {
                    master = v.clamp(0.0, 1.0);
                    if subs.is_empty() {
                        let _ = engine.SetVolume(master);
                    }
                    set_volumes(&subs, master, &vols);
                }
                PlayerCmd::Pause => {
                    let _ = engine.Pause();
                    for t in &subs {
                        let _ = t.Pause();
                    }
                }
                PlayerCmd::TrackVolume(k, v) => {
                    if let Some(x) = vols.get_mut(k) {
                        *x = v.clamp(0.0, 1.0);
                    }
                    if subs.is_empty() && !no_tracks && changed(&vols) {
                        open_tracks(&mut subs, &mut no_tracks, master, &vols);
                    }
                    set_volumes(&subs, master, &vols);
                }
            }
            }
            for ev in events.lock().unwrap().drain(..) {
                if ev == MF_MEDIA_ENGINE_EVENT_ENDED.0 as u32 {
                    ended = true;
                }
            }
            // Trimmed: past the part's end (or the clip's), or before its start while playing,
            // goes round to its start.
            if let Some((a, b)) = range {
                if !engine.IsSeeking().as_bool() {
                    let pos = engine.GetCurrentTime();
                    let playing = !engine.IsPaused().as_bool() && !ended;
                    if ended || (playing && (pos >= b || pos < a - 0.05)) {
                        start_together(&engine, &subs, Some(a), true);
                        ended = false;
                    }
                }
            }
            // The tracks and the picture run on the sound device's clock, so once started together
            // they stay together (measured: under 1 ms over a clip). Changing a track's speed to
            // steer it isn't used: Media Engine stalls the sound ~115 ms each time. Only a track
            // more than 0.3 s off (the picture froze, say) is moved to the picture.
            if !subs.is_empty() && synced.elapsed() > Duration::from_millis(250) {
                synced = Instant::now();
                if !engine.IsPaused().as_bool() && !ended && !engine.IsSeeking().as_bool() {
                    let now = engine.GetCurrentTime();
                    for (k, t) in subs.iter().enumerate() {
                        if t.IsSeeking().as_bool() {
                            continue;
                        }
                        let off = t.GetCurrentTime() - now;
                        if VERBOSE.load(std::sync::atomic::Ordering::Relaxed) {
                            log(&format!("player: track {k} {:.1} ms off at {now:.3} s", off * 1000.0));
                        }
                        if off.abs() > 0.3 {
                            log(&format!("player: track {k} {:.0} ms off at {now:.2} s: moved", off * 1000.0));
                            let _ = t.SetCurrentTime(now);
                        }
                        if t.IsPaused().as_bool() {
                            let _ = t.Play();
                        }
                    }
                }
            }
            let mut update = PlayerUpdate { pos: engine.GetCurrentTime(), dur, playing: !engine.IsPaused().as_bool() && !ended, ended, ..Default::default() };
            // A new picture: drawn into our texture, copied to the CPU, sent as RGBA.
            if let Ok(pts) = engine.OnVideoStreamTick() {
                if pts != last_pts {
                    last_pts = pts;
                    let rect = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
                    if engine.TransferVideoFrame(&target, None, &rect, Some(&MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 })).is_ok() {
                        ctx.CopyResource(&staging, &target);
                        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                        if ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map)).is_ok() {
                            let mut rgba = vec![0u8; (w * h * 4) as usize];
                            for y in 0..h as usize {
                                let row = std::slice::from_raw_parts((map.pData as *const u8).add(y * map.RowPitch as usize), w as usize * 4);
                                for x in 0..w as usize {
                                    let (i, o) = (x * 4, (y * w as usize + x) * 4);
                                    rgba[o] = row[i + 2];
                                    rgba[o + 1] = row[i + 1];
                                    rgba[o + 2] = row[i];
                                    rgba[o + 3] = 255;
                                }
                            }
                            ctx.Unmap(&staging, 0);
                            update.frame = Some((w, h, rgba));
                        }
                    }
                }
            }
            // The position about 10 times a second when there's no new picture.
            if update.frame.is_some() || last_sent.elapsed() > Duration::from_millis(100) {
                last_sent = Instant::now();
                send(update);
            }
        }
        for t in &subs {
            let _ = t.Shutdown();
        }
        let _ = engine.Shutdown();
        Ok(())
    }
}
