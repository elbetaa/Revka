//! A cache file kept in memory instead of on the disk (Settings › Cache: Memory).
//!
//! Windows' MP4 writer writes to any stream it can seek in. Its own memory stream
//! (CreateStreamOnHGlobal) grows by reallocating the whole block for every write past the end,
//! which copies the file again and again; this one is a Rust Vec with room for the expected size
//! set aside up front, so a 4 s piece is written once. Readers (saving a clip) get their own
//! position on the same bytes.

#![cfg(windows)]

use std::sync::{Arc, Mutex};
use windows::core::Result;
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, S_OK};
use windows::Win32::System::Com::*;
use windows_core::implement;

/// The bytes of one cache piece, shared by the writer and every reader.
#[derive(Clone, Default)]
pub struct MemFile(Arc<Mutex<Vec<u8>>>);

impl MemFile {
    /// Room for `expected` bytes set aside now (a little more than a piece at the bitrate).
    pub fn new(expected: usize) -> MemFile {
        MemFile(Arc::new(Mutex::new(Vec::with_capacity(expected))))
    }
    /// A stream on it at the start (for the writer, or for a reader).
    pub fn stream(&self) -> IStream {
        Stream { bytes: self.0.clone(), pos: Mutex::new(0) }.into()
    }
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    /// After the piece is finished: give back the room set aside that it didn't use.
    pub fn shrink(&self) {
        self.0.lock().unwrap().shrink_to_fit();
    }
}

#[implement(IStream)]
struct Stream {
    bytes: Arc<Mutex<Vec<u8>>>,
    pos: Mutex<u64>,
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, pv: *mut core::ffi::c_void, cb: u32, pcbread: *mut u32) -> windows::core::HRESULT {
        let b = self.bytes.lock().unwrap();
        let mut pos = self.pos.lock().unwrap();
        let start = (*pos as usize).min(b.len());
        let n = (cb as usize).min(b.len() - start);
        unsafe {
            std::ptr::copy_nonoverlapping(b.as_ptr().add(start), pv as *mut u8, n);
            if !pcbread.is_null() {
                *pcbread = n as u32;
            }
        }
        *pos += n as u64;
        // S_FALSE at the end, as file streams do.
        if n < cb as usize {
            windows::core::HRESULT(1)
        } else {
            S_OK
        }
    }

    fn Write(&self, pv: *const core::ffi::c_void, cb: u32, pcbwritten: *mut u32) -> windows::core::HRESULT {
        let mut b = self.bytes.lock().unwrap();
        let mut pos = self.pos.lock().unwrap();
        let start = *pos as usize;
        let end = start + cb as usize;
        if b.len() < end {
            // Past the end: grow (the Vec doubles when the room set aside runs out).
            b.resize(end, 0);
        }
        unsafe {
            std::ptr::copy_nonoverlapping(pv as *const u8, b.as_mut_ptr().add(start), cb as usize);
            if !pcbwritten.is_null() {
                *pcbwritten = cb;
            }
        }
        *pos = end as u64;
        S_OK
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, dlibmove: i64, dworigin: STREAM_SEEK, plibnewposition: *mut u64) -> Result<()> {
        let len = self.bytes.lock().unwrap().len() as i64;
        let mut pos = self.pos.lock().unwrap();
        let base = match dworigin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *pos as i64,
            STREAM_SEEK_END => len,
            _ => return Err(E_INVALIDARG.into()),
        };
        let to = base + dlibmove;
        if to < 0 {
            return Err(E_INVALIDARG.into());
        }
        *pos = to as u64;
        if !plibnewposition.is_null() {
            unsafe { *plibnewposition = *pos };
        }
        Ok(())
    }

    fn SetSize(&self, libnewsize: u64) -> Result<()> {
        self.bytes.lock().unwrap().resize(libnewsize as usize, 0);
        Ok(())
    }

    fn CopyTo(&self, _pstm: windows_core::Ref<'_, IStream>, _cb: u64, _pcbread: *mut u64, _pcbwritten: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn UnlockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> Result<()> {
        if pstatstg.is_null() {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            *pstatstg = STATSTG { r#type: STGTY_STREAM.0 as u32, cbSize: self.bytes.lock().unwrap().len() as u64, grfMode: STGM_READWRITE, ..Default::default() };
        }
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        Ok(Stream { bytes: self.bytes.clone(), pos: Mutex::new(*self.pos.lock().unwrap()) }.into())
    }
}
