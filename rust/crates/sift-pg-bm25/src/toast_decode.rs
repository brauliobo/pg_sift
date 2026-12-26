//! Portable Rust replacement for `src/bm25/build/decode.c` (deleted).
//!
//! Streaming PGLZ and LZ4 TOAST decoder for BM25 index builds. Both a fallible
//! zero-`longjmp` C-ABI entrypoint (`sift_rs_r3_toast_decode`, used by
//! `src/bm25/build/text.c` via `R3_TRY` callbacks) and an infallible C-ABI
//! entrypoint (`sift_toast_decode`, for in-memory callers and unit tests) are
//! exported.

use core::ffi::{c_int, c_void};
use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

const TOAST_PGLZ_COMPRESSION_ID: c_int = 0;

pub type R3ToastReadFn = unsafe extern "C" fn(
    arg: *mut c_void,
    dst: *mut u8,
    len: c_int,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type R3ToastWriteFn = unsafe extern "C" fn(
    arg: *mut c_void,
    src: *const u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;

pub type PlainToastReadFn =
    unsafe extern "C" fn(arg: *mut c_void, dst: *mut u8, len: c_int) -> bool;
pub type PlainToastWriteFn = unsafe extern "C" fn(arg: *mut c_void, src: *const u8, len: c_int);

struct ToastDecoder<R, W> {
    read: R,
    write: W,
    history: *mut u8,
    chunk: *mut u8,
    mask: usize,
    off: i32,
    len: i32,
}

impl<R, W> ToastDecoder<R, W>
where
    R: FnMut(*mut u8, i32) -> Result<bool, SiftStatus>,
    W: FnMut(*const u8, i32) -> Result<(), SiftStatus>,
{
    fn advance(&mut self, n: i32) -> Result<(), SiftStatus> {
        self.off += n;
        let rem = self.off % (BLCKSZ as i32);
        if rem == 0 || self.off == self.len {
            let wlen = if rem != 0 { rem } else { BLCKSZ as i32 };
            (self.write)(self.chunk.cast_const(), wlen)?;
        }
        Ok(())
    }

    unsafe fn literals(&mut self, mut count: i32) -> Result<bool, SiftStatus> {
        if count > self.len - self.off {
            return Ok(false);
        }
        while count > 0 {
            let chunk_off = (self.off % (BLCKSZ as i32)) as usize;
            let n = count.min((BLCKSZ - chunk_off) as i32);
            // SAFETY: `chunk` has `BLCKSZ` bytes and `history` has `mask + 1` bytes.
            unsafe {
                let dst = self.chunk.add(chunk_off);
                if !(self.read)(dst, n)? {
                    return Ok(false);
                }
                for i in 0..(n as usize) {
                    let hidx = ((self.off as usize) + i) & self.mask;
                    *self.history.add(hidx) = *dst.add(i);
                }
            }
            self.advance(n)?;
            count -= n;
        }
        Ok(true)
    }

    unsafe fn matches(&mut self, distance: i32, mut count: i32) -> Result<bool, SiftStatus> {
        if distance <= 0 || distance > self.off.min(self.mask as i32) || count > self.len - self.off
        {
            return Ok(false);
        }
        let dist = distance as usize;
        while count > 0 {
            let chunk_off = (self.off % (BLCKSZ as i32)) as usize;
            let n = count.min((BLCKSZ - chunk_off) as i32);
            // SAFETY: `history` has `mask + 1` bytes (power of two) and `chunk` has `BLCKSZ` bytes.
            unsafe {
                for i in 0..(n as usize) {
                    let pos = (self.off as usize) + i;
                    let c = *self.history.add(pos.wrapping_sub(dist) & self.mask);
                    *self.history.add(pos & self.mask) = c;
                    *self.chunk.add(pos % BLCKSZ) = c;
                }
            }
            self.advance(n)?;
            count -= n;
        }
        Ok(true)
    }

    unsafe fn decode_pglz(&mut self) -> Result<bool, SiftStatus> {
        while self.off < self.len {
            let mut control = 0u8;
            if !(self.read)(&raw mut control, 1)? {
                return Ok(false);
            }
            for _ in 0..8 {
                if self.off >= self.len {
                    break;
                }
                if (control & 1) == 0 {
                    // SAFETY: `history`/`chunk` valid.
                    if !unsafe { self.literals(1)? } {
                        return Ok(false);
                    }
                } else {
                    let mut tag = [0u8; 2];
                    if !(self.read)(tag.as_mut_ptr(), 2)? {
                        return Ok(false);
                    }
                    let mut count = i32::from(tag[0] & 15) + 3;
                    if count == 18 {
                        let mut extra = 0u8;
                        if !(self.read)(&raw mut extra, 1)? {
                            return Ok(false);
                        }
                        count += i32::from(extra);
                    }
                    let dist = (i32::from(tag[0] & 0xf0) << 4) | i32::from(tag[1]);
                    // SAFETY: `history`/`chunk` valid.
                    if !unsafe { self.matches(dist, count)? } {
                        return Ok(false);
                    }
                }
                control >>= 1;
            }
        }
        Ok(true)
    }

    fn lz4_count(&mut self, mut count: i32) -> Result<i32, SiftStatus> {
        loop {
            let mut extra = 0u8;
            if !(self.read)(&raw mut extra, 1)? || count > self.len - self.off - i32::from(extra) {
                return Ok(-1);
            }
            count += i32::from(extra);
            if extra != 255 {
                return Ok(count);
            }
        }
    }

    unsafe fn decode_lz4(&mut self) -> Result<bool, SiftStatus> {
        let mut matched = false;
        loop {
            let mut token = 0u8;
            if !(self.read)(&raw mut token, 1)? {
                return Ok(false);
            }
            let mut count = i32::from(token >> 4);
            if count == 15 {
                count = self.lz4_count(count)?;
            }
            // SAFETY: `history`/`chunk` valid.
            if count < 0 || !unsafe { self.literals(count)? } {
                return Ok(false);
            }
            if self.off == self.len {
                return Ok(!matched || count >= 5);
            }
            let mut offset = [0u8; 2];
            if !(self.read)(offset.as_mut_ptr(), 2)? {
                return Ok(false);
            }
            let mut mcount = i32::from(token & 15) + 4;
            if mcount == 19 {
                mcount = self.lz4_count(mcount)?;
            }
            let dist = i32::from(offset[0]) | (i32::from(offset[1]) << 8);
            // SAFETY: `history`/`chunk` valid.
            if mcount < 0 || !unsafe { self.matches(dist, mcount)? } {
                return Ok(false);
            }
            matched = true;
        }
    }
}

/// Direct Rust streaming TOAST decoder (PGLZ / LZ4) for `index_access::build_extract`.
#[cfg(feature = "host-pg")]
pub(crate) fn decode_toast_stream(
    codec: c_int,
    len: c_int,
    mut read_fn: impl FnMut(&mut [u8]) -> Result<bool, sift_host::SiftError>,
    mut write_fn: impl FnMut(&[u8]) -> Result<(), sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    let win = if codec == TOAST_PGLZ_COMPRESSION_ID {
        4096usize
    } else {
        65536usize
    };
    let mut history = vec![0u8; win];
    let mut chunk = vec![0u8; BLCKSZ];
    let mut saved_err: Option<sift_host::SiftError> = None;
    let err_slot = &raw mut saved_err;
    let mut dec = ToastDecoder {
        read: |dst: *mut u8, n: i32| -> Result<bool, SiftStatus> {
            let slice = unsafe { crate::guard::opt_slice_mut(dst, n.max(0) as usize) };
            match read_fn(slice) {
                Ok(ok) => Ok(ok),
                Err(e) => {
                    let st = e.status();
                    unsafe { *err_slot = Some(e) };
                    Err(st)
                }
            }
        },
        write: |src: *const u8, n: i32| -> Result<(), SiftStatus> {
            let slice = unsafe { crate::guard::opt_slice(src, n.max(0) as usize) };
            match write_fn(slice) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let st = e.status();
                    unsafe { *err_slot = Some(e) };
                    Err(st)
                }
            }
        },
        history: history.as_mut_ptr(),
        chunk: chunk.as_mut_ptr(),
        mask: win - 1,
        off: 0,
        len,
    };
    let decoded = unsafe {
        if codec == TOAST_PGLZ_COMPRESSION_ID {
            dec.decode_pglz()
        } else {
            dec.decode_lz4()
        }
    };
    match decoded {
        Err(st) => Err(
            saved_err.unwrap_or_else(|| sift_host::SiftError::Invariant {
                msg: format!("toast decode error ({st:?})"),
            }),
        ),
        Ok(false) => Ok(false),
        Ok(true) => {
            let mut extra = 0u8;
            match (dec.read)(&raw mut extra, 1) {
                Err(st) => Err(
                    saved_err.unwrap_or_else(|| sift_host::SiftError::Invariant {
                        msg: format!("toast decode error ({st:?})"),
                    }),
                ),
                Ok(has_extra) => Ok(!has_extra),
            }
        }
    }
}

/// Direct C-ABI entrypoint (`sift_toast_decode`) for infallible in-memory callers.
///
/// # Safety
/// Same buffer requirements as `sift_rs_r3_toast_decode`; `read_fn` and
/// `write_fn` must not `longjmp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_toast_decode(
    codec: c_int,
    len: c_int,
    history: *mut u8,
    chunk: *mut u8,
    read_fn: PlainToastReadFn,
    input: *mut c_void,
    write_fn: PlainToastWriteFn,
    output: *mut c_void,
) -> bool {
    let mut dec = ToastDecoder {
        read: |dst: *mut u8, n: i32| -> Result<bool, SiftStatus> {
            // SAFETY: caller guarantees infallible `read_fn`.
            Ok(unsafe { read_fn(input, dst, n) })
        },
        write: |src: *const u8, n: i32| -> Result<(), SiftStatus> {
            // SAFETY: caller guarantees infallible `write_fn`.
            unsafe { write_fn(output, src, n) };
            Ok(())
        },
        history,
        chunk,
        mask: if codec == TOAST_PGLZ_COMPRESSION_ID {
            4095
        } else {
            65535
        },
        off: 0,
        len,
    };
    // SAFETY: `history` and `chunk` satisfy caller invariants.
    let ok = unsafe {
        if codec == TOAST_PGLZ_COMPRESSION_ID {
            dec.decode_pglz().unwrap_or(false)
        } else {
            dec.decode_lz4().unwrap_or(false)
        }
    };
    if !ok {
        return false;
    }
    let mut extra = 0u8;
    !(dec.read)(&raw mut extra, 1).unwrap_or(true)
}
