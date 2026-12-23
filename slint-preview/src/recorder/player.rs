//! The Library's player: Windows' Media Engine plays the clip (sound, picture timing and seeking
//! are Windows'), and each new picture is copied at a small size for the window to draw. Runs on
//! its own thread; the page sends it commands and gets pictures and the position back.
//!
//! A clip with separate sound tracks: the picture's engine plays no sound, and each separate track
//! plays in a sound-only engine of its own at its own volume, kept in step with the picture.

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
        for i in 0..ex.GetNumberOfStreams().map_err(e)? {
            ex.SetStreamSelection(i, i == stream).map_err(e)?;
        }
        ex.ApplyStreamSelections().map_err(e)?;
        Ok(engine)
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
        // Separate sound tracks: each in its own engine; the picture's engine then plays none.
        let mut subs: Vec<IMFMediaEngine> = Vec::new();
        let mut vols: Vec<f64> = tracks.iter().map(|t| t.1 as f64).collect();
        let mut master = 1.0f64;
        if !tracks.is_empty() {
            for &(si, _) in &tracks {
                match track_engine(&factory, path, si) {
                    Ok(t) => subs.push(t),
                    Err(err) => log(&format!("player: sound track {si}: {err}")),
                }
            }
            if subs.len() == tracks.len() {
                // The picture's engine keeps its streams as they are (changing them under the video
                // renderer crashed it) and is only muted: the tracks are heard instead.
                let _ = engine.SetMuted(true);
                log(&format!("player: {} separate sound tracks", subs.len()));
            } else {
                // Not all of them opened: the mix as it is.
                for t in subs.drain(..) {
                    let _ = t.Shutdown();
                }
            }
        }
        let set_volumes = |subs: &[IMFMediaEngine], master: f64, vols: &[f64]| {
            for (k, t) in subs.iter().enumerate() {
                let _ = t.SetVolume((master * vols.get(k).copied().unwrap_or(1.0)).clamp(0.0, 1.0));
            }
        };
        set_volumes(&subs, master, &vols);
        let _ = engine.Play();
        for t in &subs {
            let _ = t.SetCurrentTime(engine.GetCurrentTime());
            let _ = t.Play();
        }
        let mut synced = Instant::now();

        let mut last_pts = -1i64;
        let mut last_sent = Instant::now();
        let mut ended = false;
        loop {
            match rx.recv_timeout(Duration::from_millis(8)) {
                Ok(PlayerCmd::Close) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(PlayerCmd::Toggle) => {
                    if engine.IsPaused().as_bool() {
                        if ended {
                            let _ = engine.SetCurrentTime(0.0);
                            ended = false;
                        }
                        let _ = engine.Play();
                        for t in &subs {
                            let _ = t.SetCurrentTime(engine.GetCurrentTime());
                            let _ = t.Play();
                        }
                    } else {
                        let _ = engine.Pause();
                        for t in &subs {
                            let _ = t.Pause();
                        }
                    }
                }
                Ok(PlayerCmd::Seek(t)) => {
                    let t = t.clamp(0.0, dur.max(0.0));
                    let _ = engine.SetCurrentTime(t);
                    for s in &subs {
                        let _ = s.SetCurrentTime(t);
                    }
                    ended = false;
                }
                Ok(PlayerCmd::Volume(v)) => {
                    master = v.clamp(0.0, 1.0);
                    if subs.is_empty() {
                        let _ = engine.SetVolume(master);
                    }
                    set_volumes(&subs, master, &vols);
                }
                Ok(PlayerCmd::Pause) => {
                    let _ = engine.Pause();
                    for t in &subs {
                        let _ = t.Pause();
                    }
                }
                Ok(PlayerCmd::TrackVolume(k, v)) => {
                    if let Some(x) = vols.get_mut(k) {
                        *x = v.clamp(0.0, 1.0);
                    }
                    set_volumes(&subs, master, &vols);
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            for ev in events.lock().unwrap().drain(..) {
                if ev == MF_MEDIA_ENGINE_EVENT_ENDED.0 as u32 {
                    ended = true;
                }
            }
            // The tracks stay with the picture (within a tenth of a second).
            if !subs.is_empty() && synced.elapsed() > Duration::from_millis(500) {
                synced = Instant::now();
                if !engine.IsPaused().as_bool() && !ended {
                    let now = engine.GetCurrentTime();
                    for t in &subs {
                        if (t.GetCurrentTime() - now).abs() > 0.1 {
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
