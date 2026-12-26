//! Windowed temp-file bitmap for grace hash join matched bits replacing `src/agg/gj_bits.c`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write,
};

const GB_WINDOW_BYTES: usize = 64 * 1024;
const GB_WINDOW_BITS: u64 = (GB_WINDOW_BYTES as u64) * 8;
use sift_pg_base::abi::consts::SEEK_SET;

/// Rust-owned windowed bitmap backed by a PostgreSQL `BufFile`.
#[derive(Debug)]
pub struct RsGjBits {
    file: *mut HostBufFile,
    window: Vec<u8>,
    cur: u64,
    nflushed: u64,
    dirty: bool,
}

impl RsGjBits {
    fn flush(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        if !self.dirty {
            return SiftStatus::Ok;
        }
        let off = (self.cur * GB_WINDOW_BYTES as u64) as i64;
        // SAFETY: `self.file` is an open temp `BufFile`; `sift_host_buffile_seek` uses `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { sift_host_buffile_seek(self.file, 0, off, SEEK_SET, err) });
        // SAFETY: `self.window` has `GB_WINDOW_BYTES` readable bytes.
        crate::try_status!(unsafe {
            sift_host_buffile_write(self.file, self.window.as_ptr(), GB_WINDOW_BYTES, err)
        });
        self.nflushed = self.nflushed.max(self.cur + 1);
        self.dirty = false;
        SiftStatus::Ok
    }

    fn select_window(&mut self, ord: u64, err: *mut SiftErrBuf) -> SiftStatus {
        let w = ord / GB_WINDOW_BITS;
        if w == self.cur {
            return SiftStatus::Ok;
        }
        crate::try_status!(self.flush(err));
        self.cur = w;
        if w < self.nflushed {
            let off = (w * GB_WINDOW_BYTES as u64) as i64;
            // SAFETY: `self.file` is an open temp `BufFile` and `self.window` has `GB_WINDOW_BYTES`.
            let st = unsafe {
                let s = sift_host_buffile_seek(self.file, 0, off, SEEK_SET, err);
                if s.is_ok() {
                    sift_host_buffile_read_exact(
                        self.file,
                        self.window.as_mut_ptr(),
                        GB_WINDOW_BYTES,
                        err,
                    )
                } else {
                    s
                }
            };
            crate::try_status!(st);
        } else {
            self.window.fill(0);
        }
        SiftStatus::Ok
    }
}

/// Creates a new `RsGjBits` backed by a PostgreSQL temp `BufFile`.
///
/// # Safety
/// `out` and `err` must be valid writable pointers.
pub unsafe extern "C" fn sift_rs_gj_bits_open(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut file: *mut HostBufFile = ptr::null_mut();
    // SAFETY: `sift_host_buffile_create_temp` runs under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_host_buffile_create_temp(false, &mut file, err) });
    let b = Box::new(RsGjBits {
        file,
        window: vec![0u8; GB_WINDOW_BYTES],
        cur: 0,
        nflushed: 0,
        dirty: false,
    });
    // SAFETY: caller guarantees `out` is writable.
    unsafe { *out = Box::into_raw(b).cast::<c_void>() };
    SiftStatus::Ok
}

/// Reads bit `ord` from `b`.
///
/// # Safety
/// `b`, `val_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_gj_bits_get(
    b: *mut c_void,
    ord: u64,
    val_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `b` was created by `sift_rs_gj_bits_open`.
    let gb = unsafe { &mut *b.cast::<RsGjBits>() };
    crate::try_status!(gb.select_window(ord, err));
    let idx = ((ord % GB_WINDOW_BITS) >> 3) as usize;
    let bit = ((gb.window[idx] >> (ord & 7)) & 1) != 0;
    // SAFETY: caller guarantees `val_out` is writable.
    unsafe { *val_out = bit };
    SiftStatus::Ok
}

/// Sets bit `ord` in `b`.
///
/// # Safety
/// `b` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_gj_bits_set(
    b: *mut c_void,
    ord: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `b` was created by `sift_rs_gj_bits_open`.
    let gb = unsafe { &mut *b.cast::<RsGjBits>() };
    crate::try_status!(gb.select_window(ord, err));
    let idx = ((ord % GB_WINDOW_BITS) >> 3) as usize;
    gb.window[idx] |= 1u8 << (ord & 7);
    gb.dirty = true;
    SiftStatus::Ok
}

/// Closes `b` and frees its Rust allocation (`BufFile` closed when non-null).
///
/// # Safety
/// `b` must be null or a pointer returned by `sift_rs_gj_bits_open`.
pub unsafe extern "C" fn sift_rs_gj_bits_close(b: *mut c_void) {
    if b.is_null() {
        return;
    }
    // SAFETY: `b` was allocated via `Box::into_raw` in `sift_rs_gj_bits_open`.
    let gb = unsafe { Box::from_raw(b.cast::<RsGjBits>()) };
    if !gb.file.is_null() {
        // SAFETY: closes owned temp `BufFile`.
        unsafe { sift_host_buffile_close(gb.file) };
    }
}

/// Drops `RsGjBits` on MemoryContext reset without touching the BufFile (PG closes temp BufFiles on xact end).
///
/// # Safety
/// `b` must be null or a pointer returned by `sift_rs_gj_bits_open`.
pub unsafe extern "C" fn sift_rs_gj_bits_drop_mem(b: *mut c_void) {
    if b.is_null() {
        return;
    }
    // SAFETY: frees Rust `RsGjBits` allocation.
    let _ = unsafe { Box::from_raw(b.cast::<RsGjBits>()) };
}
