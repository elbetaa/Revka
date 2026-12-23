//! Making saved clips smaller after you play. Clips are recorded at a high bitrate so fast motion
//! looks good; once the game has closed, each new clip is encoded again on the graphics card
//! (H.265 when the card can and Windows can play it, else H.264) at a lower bitrate. The sound is
//! copied as it is. The new file is checked (same length, smaller) before it replaces the clip;
//! the original goes to an "Originals" folder next to it when the user keeps originals.
//! It stops as soon as a game starts and carries on later.

use super::*;
use std::path::Path;
use windows::core::{Interface, HSTRING};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
const ALL: u32 = 0xFFFF_FFFE;

pub enum Outcome {
    /// (bytes before, bytes after)
    Smaller(u64, u64),
    /// Not worth it (already small, or it came out bigger): left as it is.
    Kept,
    /// A game started: try again later.
    Stopped,
    Failed(String),
}

/// The new picture bitrate, or None when it wouldn't be clearly smaller.
fn new_bps(now_bps: f64, already: bool, to_h265: bool, level: u32) -> Option<u32> {
    let factor = match (already, to_h265, level) {
        // Already H.265/AV1: less to gain, but a high recording bitrate still comes down.
        (true, _, 0) => 0.6,
        (true, _, _) => 0.4,
        (false, true, 0) => 0.5,
        (false, true, _) => 0.35,
        (false, false, 0) => 0.65,
        (false, false, _) => 0.45,
    };
    let bps = ((now_bps * factor) as u32).max(2_000_000);
    (bps as f64 <= now_bps * 0.85).then_some(bps)
}

/// About how big the clip would be made smaller at `level`, in bytes (None: not worth it).
pub fn estimate(path: &Path, level: u32) -> Option<u64> {
    let _mf = super::win::MediaFoundation::start();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let size = std::fs::metadata(path).ok()?.len();
        let secs = super::library::duration(path).filter(|s| *s > 0.5)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None).ok()?;
        let vsub = reader.GetNativeMediaType(FIRST_VIDEO, 0).ok()?.GetGUID(&MF_MT_SUBTYPE).ok()?;
        let mut tracks = 0u32;
        for i in 0..16u32 {
            let Ok(t) = reader.GetNativeMediaType(i, 0) else { break };
            if t.GetGUID(&MF_MT_MAJOR_TYPE).ok() == Some(MFMediaType_Audio) {
                tracks += 1;
            }
        }
        let now_bps = (size as f64 * 8.0 / secs - 160_000.0 * tracks as f64).max(1_000_000.0);
        let hw = super::win::gpu_codecs();
        let already = vsub == MFVideoFormat_HEVC || vsub == MFVideoFormat_AV1;
        let bps = new_bps(now_bps, already, hw[1] && super::win::hevc_playable(), level)?;
        Some(((bps as f64 + 160_000.0 * tracks as f64) * secs / 8.0) as u64)
    }
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// A smaller copy of a clip at `out`; the clip itself stays as it is (for sharing).
/// Ok(false): it wouldn't come out smaller, so there's no copy.
pub fn copy_to(path: &Path, out: &Path, level: u32, stop: &dyn Fn() -> bool, progress: &dyn Fn(f32)) -> Result<bool, String> {
    let _mf = super::win::MediaFoundation::start();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let secs = super::library::duration(path).filter(|s| *s > 0.5).ok_or("Couldn't read the clip's length.")?;
    let _ = std::fs::remove_file(out);
    match unsafe { transcode(path, out, size, secs, level, stop, progress) } {
        Ok(Some(())) => Ok(true),
        Ok(None) => {
            let _ = std::fs::remove_file(out);
            Ok(false)
        }
        Err(e) => {
            let _ = std::fs::remove_file(out);
            Err(e)
        }
    }
}

/// Compresses one clip in place. `stop` is checked between frames.
/// `progress`: how far through the clip (0 to 1), now and then.
pub fn clip(path: &Path, level: u32, keep_original: bool, dest: Option<&Path>, stop: &dyn Fn() -> bool, progress: &dyn Fn(f32)) -> Outcome {
    let _mf = super::win::MediaFoundation::start();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let Some(secs) = super::library::duration(path).filter(|s| *s > 0.5) else { return Outcome::Failed("Couldn't read the clip's length.".into()) };
    let tmp = path.with_extension("compressing.mp4");
    let _ = std::fs::remove_file(&tmp);
    let r = unsafe { transcode(path, &tmp, size, secs, level, stop, progress) };
    match r {
        Ok(None) => {
            let _ = std::fs::remove_file(&tmp);
            Outcome::Kept
        }
        Ok(Some(())) => {
            let new_size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
            let new_secs = super::library::duration(&tmp).unwrap_or(0.0);
            // Checked before anything is replaced: as long, and clearly smaller.
            if new_size == 0 || (new_secs - secs).abs() > 1.0 || new_size as f64 > size as f64 * 0.9 {
                log(&format!("compress: {} kept ({} → {} bytes, {secs:.1} → {new_secs:.1} s)", path.display(), size, new_size));
                let _ = std::fs::remove_file(&tmp);
                return Outcome::Kept;
            }
            if keep_original {
                let dir = path.parent().map(|d| d.join("Originals")).unwrap_or_default();
                let _ = std::fs::create_dir_all(&dir);
                if let Some(name) = path.file_name() {
                    if let Err(e) = std::fs::rename(path, dir.join(name)) {
                        let _ = std::fs::remove_file(&tmp);
                        return Outcome::Failed(format!("Couldn't move the original: {e}"));
                    }
                }
            } else if let Err(e) = std::fs::remove_file(path) {
                let _ = std::fs::remove_file(&tmp);
                return Outcome::Failed(format!("Couldn't replace the clip (is it open?): {e}"));
            }
            // Where the smaller clip goes: the chosen folder, or where the clip was.
            let target = match dest {
                Some(d) => {
                    let _ = std::fs::create_dir_all(d);
                    d.join(path.file_name().unwrap_or_default())
                }
                None => path.to_path_buf(),
            };
            // A rename doesn't cross drives: copy, then remove.
            let moved = std::fs::rename(&tmp, &target).or_else(|_| std::fs::copy(&tmp, &target).map(|_| ()).and_then(|_| std::fs::remove_file(&tmp)));
            match moved {
                Ok(()) => Outcome::Smaller(size, new_size),
                Err(e) => Outcome::Failed(format!("Couldn't put the smaller clip in place: {e}")),
            }
        }
        Err(e) if e == "stopped" => {
            let _ = std::fs::remove_file(&tmp);
            Outcome::Stopped
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Outcome::Failed(e)
        }
    }
}

/// Decodes and encodes the picture on the graphics card and copies the sound. Ok(None): not
/// worth doing.
unsafe fn transcode(src: &Path, out: &Path, size: u64, secs: f64, level: u32, stop: &dyn Fn() -> bool, progress: &dyn Fn(f32)) -> Result<Option<()>, String> {
    unsafe {
        let e = |x: windows::core::Error| x.to_string();
        // A device for decoding and encoding, shared through Media Foundation.
        let mut dev = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None).map_err(e)?;
        let dev: ID3D11Device = dev.ok_or("no device")?;
        if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let mut token = 0u32;
        let mut dm: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut token, &mut dm).map_err(e)?;
        let dm = dm.ok_or("no device manager")?;
        dm.ResetDevice(&dev, token).map_err(e)?;

        let mut ra: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut ra, 2).map_err(e)?;
        let ra = ra.ok_or("no attributes")?;
        ra.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &dm).map_err(e)?;
        ra.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(e)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(src.as_os_str()), &ra).map_err(e)?;
        // The streams: picture, and each sound track.
        let vnative = reader.GetNativeMediaType(FIRST_VIDEO, 0).map_err(e)?;
        let vsub = vnative.GetGUID(&MF_MT_SUBTYPE).map_err(e)?;
        let fsize = vnative.GetUINT64(&MF_MT_FRAME_SIZE).map_err(e)?;
        let (w, h) = ((fsize >> 32) as u32, (fsize & 0xFFFF_FFFF) as u32);
        // The picture as shown: H.265 decoders hand out 1088 lines for 1080 (whole 16-line
        // blocks), with the real size in the display area. Without it, those 8 padded lines
        // ended up in the clip.
        let mut area = [0u8; 16];
        let (dw, dh) = match vnative.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None) {
            Ok(()) => {
                let cx = i32::from_le_bytes(area[8..12].try_into().unwrap());
                let cy = i32::from_le_bytes(area[12..16].try_into().unwrap());
                if cx > 0 && cy > 0 && cx as u32 <= w && cy as u32 <= h { (cx as u32, cy as u32) } else { (w, h) }
            }
            Err(_) if h % 16 == 0 && h > 1080 && h - 1080 < 16 => (w, 1080),
            Err(_) => (w, h),
        };
        let rate = vnative.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(pack(60, 1));
        let mut sound: Vec<(u32, IMFMediaType)> = Vec::new();
        let mut video_index = 0u32;
        for i in 0..16u32 {
            let Ok(t) = reader.GetNativeMediaType(i, 0) else { break };
            match t.GetGUID(&MF_MT_MAJOR_TYPE) {
                Ok(g) if g == MFMediaType_Audio => sound.push((i, t)),
                Ok(g) if g == MFMediaType_Video => video_index = i,
                _ => {}
            }
        }
        // The new bitrate: from the picture's bitrate now (the file minus about 160 kbit/s of sound
        // per track), by how much smaller H.265 can be and how small the user wants it.
        let now_bps = (size as f64 * 8.0 / secs - 160_000.0 * sound.len() as f64).max(1_000_000.0);
        let hw = super::win::gpu_codecs();
        let to_h265 = hw[1] && super::win::hevc_playable();
        let already = vsub == MFVideoFormat_HEVC || vsub == MFVideoFormat_AV1;
        let Some(bps) = new_bps(now_bps, already, to_h265, level) else { return Ok(None) };
        let out_sub = if to_h265 || already { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        log(&format!("compress: {} {dw}x{dh} (decoded {w}x{h}), {:.1} → {:.1} Mbit/s, {}", src.display(), now_bps / 1e6, bps as f64 / 1e6, if out_sub == MFVideoFormat_HEVC { "H.265" } else { "H.264" }));

        // Read the picture as NV12 on the graphics card; the sound as it is.
        reader.SetStreamSelection(ALL, false).map_err(e)?;
        reader.SetStreamSelection(video_index, true).map_err(e)?;
        let nv12 = MFCreateMediaType().map_err(e)?;
        nv12.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e)?;
        nv12.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(e)?;
        reader.SetCurrentMediaType(video_index, None, &nv12).map_err(|x| format!("The decoder can't give NV12: {x}"))?;
        for (i, _) in &sound {
            reader.SetStreamSelection(*i, true).map_err(e)?;
        }

        let mut wa: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut wa, 4).map_err(e)?;
        let wa = wa.ok_or("no attributes")?;
        wa.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4).map_err(e)?;
        wa.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(e)?;
        wa.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1).map_err(e)?;
        wa.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &dm).map_err(e)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(out.as_os_str()), None, &wa).map_err(e)?;
        let vtype = |sub: &windows::core::GUID, w: u32, h: u32| -> windows::core::Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, sub)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            Ok(t)
        };
        let vout_t = vtype(&out_sub, dw, dh).map_err(e)?;
        vout_t.SetUINT32(&MF_MT_AVG_BITRATE, bps).map_err(e)?;
        if out_sub == MFVideoFormat_HEVC {
            let _ = vout_t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH265VProfile_Main_420_8.0 as u32);
        } else {
            let _ = vout_t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
        }
        let vout = writer.AddStream(&vout_t).map_err(e)?;
        // The decoded frames, with their display area: the writer's video processor crops to it.
        let vin_t = vtype(&MFVideoFormat_NV12, w, h).map_err(e)?;
        if (dw, dh) != (w, h) {
            let mut a = [0u8; 16];
            a[8..12].copy_from_slice(&(dw as i32).to_le_bytes());
            a[12..16].copy_from_slice(&(dh as i32).to_le_bytes());
            let _ = vin_t.SetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &a);
            let _ = vin_t.SetBlob(&MF_MT_GEOMETRIC_APERTURE, &a);
        }
        writer.SetInputMediaType(vout, &vin_t, None).map_err(|x| format!("The graphics card's encoder refused: {x}"))?;
        let mut sound_out: Vec<(u32, u32)> = Vec::new();
        for (i, t) in &sound {
            sound_out.push((*i, writer.AddStream(t).map_err(e)?));
        }
        writer.BeginWriting().map_err(e)?;

        let mut ended = std::collections::HashSet::new();
        let streams = 1 + sound.len();
        let mut frames = 0u64;
        while ended.len() < streams {
            if frames % 30 == 0 && stop() {
                let _ = writer.Finalize();
                return Err("stopped".into());
            }
            let (mut idx, mut flags, mut ts) = (0u32, 0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(MF_SOURCE_READER_ANY_STREAM.0 as u32, 0, Some(&mut idx), Some(&mut flags), Some(&mut ts), Some(&mut sample)).map_err(e)?;
            if let Some(s) = sample {
                let out_idx = if idx == video_index { Some(vout) } else { sound_out.iter().find(|(i, _)| *i == idx).map(|(_, o)| *o) };
                if let Some(o) = out_idx {
                    let _ = s.SetSampleTime(ts);
                    writer.WriteSample(o, &s).map_err(e)?;
                    if o == vout {
                        frames += 1;
                        if frames % 30 == 0 {
                            progress((ts as f64 / 1e7 / secs).clamp(0.0, 1.0) as f32);
                        }
                    }
                }
            }
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                ended.insert(idx);
            }
        }
        writer.Finalize().map_err(e)?;
        log(&format!("compress: {frames} frames"));
        Ok(Some(()))
    }
}
