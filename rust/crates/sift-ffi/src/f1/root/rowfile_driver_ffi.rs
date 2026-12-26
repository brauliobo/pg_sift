//! Direct Rust implementation of `SiftRowFile` (`col/f1/rowfile.h`) backed by
//! `#![forbid(unsafe_code)]` `sift_f1_col::rowfile_driver`, `r3_col_ffi::compress`,
//! `flip2_f1::rowpack`, and thin `col_pg_prim.c` BufFile/MemoryContext primitives.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::rowfile_driver::{RowBuf, RowFileDriver, RowFileHost};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::common::pg_realloc;
use crate::f1::core::batch::SiftColRowC;
use crate::f1::core::rowpack::{sift_colrow_pack, sift_colrow_unpack};
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_col_ffi::compress::{
    sift_colz_available, sift_colz_bound, sift_colz_compress, sift_colz_decompress,
};
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_buffile_close, sift_cpg_buffile_create, sift_cpg_buffile_read_exact,
    sift_cpg_buffile_read_maybe_eof, sift_cpg_buffile_seek, sift_cpg_mcxt_current,
    sift_cpg_mcxt_disarm_drop, sift_cpg_mcxt_switch, sift_host_pg_buffile_write,
};

use crate::abi::consts::SEEK_SET;
use crate::f1::consts::SIFT_ROWS_FILE;
use crate::f1::consts::SIFT_ROWS_MEMORY;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_spool_layer: c_int;
    static mut sift_test_col_spill_bytes: c_int;
    static mut sift_test_col_spill_rows: c_int;
}

#[derive(Debug)]
struct ContextBuf {
    cx: *mut HostMemCtx,
    ptr: *mut u8,
    len: usize,
    cap: usize,
}

impl ContextBuf {
    const fn new(cx: *mut HostMemCtx) -> Self {
        Self {
            cx,
            ptr: ptr::null_mut(),
            len: 0,
            cap: 0,
        }
    }
}

impl RowBuf for ContextBuf {
    fn empty(&self) -> Self {
        Self::new(self.cx)
    }

    fn resize(&mut self, len: usize) -> Result<(), SiftError> {
        if len > self.cap {
            let cap = len.max(self.cap * 2);
            self.ptr = if self.ptr.is_null() {
                // SAFETY: `cx` is the live context owning this row file.
                unsafe { pg_alloc(self.cx, cap, 1, false)? }
            } else {
                // SAFETY: `ptr` was palloc'd above and is owned by this buffer.
                unsafe { pg_realloc(self.ptr.cast(), cap)? }
            }
            .cast();
            self.cap = cap;
        }
        if len > self.len {
            // SAFETY: `ptr` holds `cap >= len` bytes.
            unsafe { ptr::write_bytes(self.ptr.add(self.len), 0, len - self.len) };
        }
        self.len = len;
        Ok(())
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: first `len` bytes are initialized; null only when `len == 0`.
        unsafe { opt_slice(self.ptr, self.len) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: exclusive borrow of initialized `len` bytes.
        unsafe { opt_slice_mut(self.ptr, self.len) }
    }
}

impl Drop for ContextBuf {
    fn drop(&mut self) {
        // SAFETY: `ptr` is null or owned by this buffer.
        unsafe { pg_free(self.ptr.cast()) };
    }
}

struct PgRowFileHost {
    file: *mut c_void,
}

impl RowFileHost for PgRowFileHost {
    type Buf = ContextBuf;

    fn alg(&self) -> i32 {
        #[cfg(feature = "testing")]
        {
            // SAFETY: reads PG testing GUC.
            if unsafe { sift_test_col_spool_layer } == 4 {
                return c_int::from(SIFT_CC_ALG_NONE);
            }
        }
        if sift_colz_available(c_int::from(SIFT_CC_ALG_LZ4)) {
            c_int::from(SIFT_CC_ALG_LZ4)
        } else if sift_colz_available(c_int::from(SIFT_CC_ALG_ZSTD)) {
            c_int::from(SIFT_CC_ALG_ZSTD)
        } else {
            c_int::from(SIFT_CC_ALG_NONE)
        }
    }

    fn compress(&mut self, alg: i32, src: &[u8], dst: &mut ContextBuf) -> Result<usize, SiftError> {
        let cap = sift_colz_bound(alg, src.len());
        dst.resize(cap)?;
        // SAFETY: `src` and `dst[..cap]` are valid byte slices.
        Ok(unsafe {
            sift_colz_compress(
                alg,
                0,
                src.as_ptr().cast(),
                src.len(),
                dst.as_mut_slice().as_mut_ptr().cast(),
                cap,
            )
        })
    }

    fn decompress(&mut self, alg: i32, src: &[u8], dst: &mut [u8]) -> Result<bool, SiftError> {
        // SAFETY: `src` and `dst` are valid byte slices.
        Ok(unsafe {
            sift_colz_decompress(
                alg,
                src.as_ptr().cast(),
                src.len(),
                dst.as_mut_ptr().cast(),
                dst.len(),
            )
        })
    }

    fn file_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        // SAFETY: `self.file` is a valid PG `BufFile *`.
        host_try(|eb| unsafe {
            sift_host_pg_buffile_write(self.file, data.as_ptr().cast(), data.len(), eb)
        })
    }

    fn file_rewind(&mut self) -> Result<(), SiftError> {
        let mut rc = 0;
        // SAFETY: `self.file` is a valid PG `BufFile *`.
        host_try(|eb| unsafe { sift_cpg_buffile_seek(self.file, 0, 0, SEEK_SET, &mut rc, eb) })?;
        if rc != 0 {
            return Err(SiftError::Invariant {
                msg: "sift_col build: cannot rewind the file of a key range".into(),
            });
        }
        Ok(())
    }

    fn file_read_hdr(&mut self, hdr: &mut [u8; 8]) -> Result<bool, SiftError> {
        let mut got = 0usize;
        // SAFETY: `self.file` is valid and `hdr` holds 8 writable bytes.
        host_try(|eb| unsafe {
            sift_cpg_buffile_read_maybe_eof(
                self.file,
                hdr.as_mut_ptr().cast(),
                8,
                true,
                &mut got,
                eb,
            )
        })?;
        Ok(got != 0)
    }

    fn file_read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        // SAFETY: `self.file` is valid and `dst` is writable.
        host_try(|eb| unsafe {
            sift_cpg_buffile_read_exact(self.file, dst.as_mut_ptr().cast(), dst.len(), eb)
        })
    }
}

/// Complete `SiftRowFile` owned in Rust (registered with PG MemoryContext cleanup).
#[derive(Debug)]
pub struct SiftRowFileRs {
    sc: *const SiftColSchema,
    file: *mut c_void,
    scratch: *mut StringInfoDataC,
    drop_slot: *mut c_void,
    driver: RowFileDriver<ContextBuf>,
}

unsafe extern "C" fn rf_mcxt_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was created with `Box::into_raw` in `rowfile_create_impl`.
        drop(unsafe { Box::from_raw(ptr.cast::<SiftRowFileRs>()) });
    }
}

/// Creates a `SiftRowFileRs` in the current PostgreSQL memory context.
///
/// # Safety
/// `sc`, `scratch`, `out`, and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_rowfile_create(
    sc: *const SiftColSchema,
    scratch: *mut StringInfoDataC,
    sink: c_int,
    block: usize,
    versions: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: queries current PG `MemoryContext`.
        let cx = unsafe { sift_cpg_mcxt_current() };
        let mut file = ptr::null_mut();
        if sink == SIFT_ROWS_FILE {
            // SAFETY: creates temporary PG `BufFile`.
            host_try(|eb| unsafe { sift_cpg_buffile_create(false, &mut file, eb) })?;
        }
        let driver = RowFileDriver::new(
            block,
            sink == SIFT_ROWS_MEMORY,
            !file.is_null(),
            versions,
            ContextBuf::new(cx),
        );
        let raw = Box::into_raw(Box::new(SiftRowFileRs {
            sc,
            file,
            scratch,
            drop_slot: ptr::null_mut(),
            driver,
        }));
        let slot = unsafe { crate::r3_col_ffi::pg_prim::register_box_drop(cx, raw, rf_mcxt_drop)? };
        // SAFETY: `raw` and `out` are valid writable pointers.
        unsafe {
            (*raw).drop_slot = slot;
            *out = raw.cast();
        }
        Ok(())
    })
}

/// Appends one row to `SiftRowFileRs`.
///
/// # Safety
/// `rf`, `row`, and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_rowfile_put(
    rf: *mut c_void,
    row: *const SiftColRowC,
    xmin: u32,
    cmin: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rf` is a live `SiftRowFileRs`.
        let f = unsafe { &mut *rf.cast::<SiftRowFileRs>() };
        // SAFETY: `f.scratch` is a valid `StringInfo`; reset len/NUL and pack row.
        unsafe {
            let s = &mut *f.scratch;
            if !s.data.is_null() {
                *s.data = 0;
            }
            s.len = 0;
            s.cursor = 0;
            sift_colrow_pack(f.scratch.cast(), f.sc, row);
            let bytes = opt_slice(s.data.cast::<u8>(), s.len.max(0) as usize);
            let mut host = PgRowFileHost { file: f.file };
            f.driver.put_row(&mut host, bytes, xmin, cmin)
        }
    })
}

/// Returns total written bytes of `SiftRowFileRs`.
///
/// # Safety
/// `rf` must be a valid `SiftRowFileRs`.
pub(crate) unsafe extern "C" fn sift_rs_rowfile_bytes(rf: *const c_void) -> u64 {
    // SAFETY: `rf` is a live `SiftRowFileRs`.
    unsafe { (*rf.cast::<SiftRowFileRs>()).driver.bytes }
}

/// Seals `SiftRowFileRs`.
///
/// # Safety
/// `rf` and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_rowfile_seal(
    rf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rf` is a live `SiftRowFileRs`.
        let f = unsafe { &mut *rf.cast::<SiftRowFileRs>() };
        let mut host = PgRowFileHost { file: f.file };
        f.driver.seal(&mut host)
    })
}

/// Reads the next row from `SiftRowFileRs`.
///
/// # Safety
/// `rf`, `row`, `got_out`, and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_rowfile_get(
    rf: *mut c_void,
    row: *mut SiftColRowC,
    xmin: *mut u32,
    cmin: *mut u32,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rf` is a live `SiftRowFileRs`.
        let f = unsafe { &mut *rf.cast::<SiftRowFileRs>() };
        let mut host = PgRowFileHost { file: f.file };
        match f.driver.next_row_prep(&mut host)? {
            Some((xm, cm, start)) => {
                // SAFETY: `start <= blk.len()`, `row` and output pointers are valid.
                unsafe {
                    let p = f.driver.blk.as_slice().as_ptr().add(start).cast::<c_char>();
                    let after = sift_colrow_unpack(p, f.sc, row);
                    let consumed = after.offset_from(p).max(0) as usize;
                    f.driver.advance(consumed);
                    if !xmin.is_null() {
                        *xmin = xm;
                    }
                    if !cmin.is_null() {
                        *cmin = cm;
                    }
                    *got_out = true;
                }
            }
            None => {
                // SAFETY: `got_out` is writable.
                unsafe { *got_out = false };
            }
        }
        Ok(())
    })
}

/// Closes and frees `SiftRowFileRs`.
///
/// # Safety
/// `rf` and `err` must be valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_rowfile_close(
    rf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if rf.is_null() {
            return Ok(());
        }
        // SAFETY: `rf` was created by `sift_rs_rowfile_create`; disarm callback before drop.
        let mut boxed = unsafe { Box::from_raw(rf.cast::<SiftRowFileRs>()) };
        // SAFETY: disarms PG MemoryContext callback so it will not double-free.
        unsafe { sift_cpg_mcxt_disarm_drop(boxed.drop_slot) };
        let file = boxed.file;
        boxed.file = ptr::null_mut();
        drop(boxed);
        if !file.is_null() {
            // SAFETY: closes PG `BufFile`.
            host_try(|eb| unsafe { sift_cpg_buffile_close(file, eb) })?;
        }
        Ok(())
    })
}

/// Direct Rust helper for `order::sort` replacing `sift_r3_rowfile_create`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn order_rowfile_create(
    cx: *mut HostMemCtx,
    sc: *const SiftColSchema,
    scratch: *mut StringInfoDataC,
    block: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches context to `cx` for creation and restores caller context.
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    // SAFETY: forwards valid pointers.
    let st = unsafe { sift_rs_rowfile_create(sc, scratch, SIFT_ROWS_FILE, block, true, out, err) };
    // SAFETY: restores previous context.
    let _ = unsafe { sift_cpg_mcxt_switch(old) };
    st
}

/// Direct Rust helper for `order::sort` replacing `sift_r3_rowfile_seal`.
///
/// # Safety
/// `rf` and `err` must be valid.
pub(crate) unsafe fn order_rowfile_seal(
    rf: *mut c_void,
    rows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards valid pointers.
    let st = unsafe { sift_rs_rowfile_seal(rf, err) };
    if st == SiftStatus::Ok {
        #[cfg(feature = "testing")]
        {
            // SAFETY: updates testing counters on backend thread.
            unsafe {
                sift_test_col_spill_bytes =
                    sift_test_col_spill_bytes.wrapping_add(sift_rs_rowfile_bytes(rf) as c_int);
                sift_test_col_spill_rows = sift_test_col_spill_rows.wrapping_add(rows as c_int);
            }
        }
        #[cfg(not(feature = "testing"))]
        let _ = rows;
    }
    st
}

/// Direct Rust helper for `order::sort` replacing `sift_r3_rowfile_get`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn order_rowfile_get(
    rf: *mut c_void,
    rcx: *mut HostMemCtx,
    row: *mut SiftColRowC,
    xmin: *mut u32,
    cmin: *mut u32,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches to `rcx` so unpacked row allocations live in `rcx`.
    let old = unsafe { sift_cpg_mcxt_switch(rcx) };
    // SAFETY: forwards valid pointers.
    let st = unsafe { sift_rs_rowfile_get(rf, row, xmin, cmin, got_out, err) };
    // SAFETY: restores previous context.
    let _ = unsafe { sift_cpg_mcxt_switch(old) };
    st
}
