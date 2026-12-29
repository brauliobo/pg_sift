use crate::abi::consts::SEEK_SET;
use crate::col::compress::{
    sift_colz_available, sift_colz_bound, sift_colz_compress, sift_colz_decompress,
};
use crate::col::pg_prim::{
    sift_cpg_buffile_close, sift_cpg_buffile_create, sift_cpg_buffile_read_exact,
    sift_cpg_buffile_read_maybe_eof, sift_cpg_buffile_seek, sift_cpg_mcxt_current,
    sift_cpg_mcxt_disarm_drop, sift_cpg_mcxt_switch, sift_host_buffile_write,
};
use crate::common::host_out;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::{pg_free, pg_realloc};
use crate::consts::{SIFT_ROWS_FILE, SIFT_ROWS_MEMORY};
use crate::core::batch::SiftColRowC;
use crate::core::rowpack::{sift_colrow_pack, sift_colrow_unpack};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::table::col::api::SiftColSchema;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::rowfile_driver::{RowBuf, RowFileDriver, RowFileHost};
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs;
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
        unsafe {
            if len > self.cap {
                let cap = len.max(self.cap * 2);
                self.ptr = if self.ptr.is_null() {
                    pg_alloc(self.cx, cap, 1, false)?
                } else {
                    pg_realloc(self.ptr.cast(), cap)?
                }
                .cast();
                self.cap = cap;
            }
            if len > self.len {
                sift_pg_base::zero::zero_slice(self.ptr.add(self.len), len - self.len);
            }
            self.len = len;
            Ok(())
        }
    }
    fn as_slice(&self) -> &[u8] {
        unsafe { opt_slice(self.ptr, self.len) }
    }
    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { opt_slice_mut(self.ptr, self.len) }
    }
}
impl Drop for ContextBuf {
    fn drop(&mut self) {
        unsafe { pg_free(self.ptr) };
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
            if gucs::SIFT_TEST_COL_SPOOL_LAYER.load(Ordering::Relaxed) == 4 {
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
        unsafe {
            sift_pg_base::host_result!(sift_host_buffile_write(
                self.file.cast(),
                data.as_ptr().cast(),
                data.len()
            ))
        }
    }
    fn file_rewind(&mut self) -> Result<(), SiftError> {
        let rc = host_out(0, |output, err| unsafe {
            sift_cpg_buffile_seek(self.file.cast(), 0, 0, SEEK_SET, output, err)
        })?;
        if rc != 0 {
            return Err(SiftError::invariant(
                "sift_col build: cannot rewind the file of a key range",
            ));
        }
        Ok(())
    }
    fn file_read_hdr(&mut self, hdr: &mut [u8; 8]) -> Result<bool, SiftError> {
        let got = host_out(0usize, |output, err| unsafe {
            sift_cpg_buffile_read_maybe_eof(
                self.file.cast(),
                hdr.as_mut_ptr().cast(),
                8,
                true,
                output,
                err,
            )
        })?;
        Ok(got != 0)
    }
    fn file_read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        unsafe {
            sift_pg_base::host_result!(sift_cpg_buffile_read_exact(
                self.file.cast(),
                dst.as_mut_ptr().cast(),
                dst.len()
            ))
        }
    }
}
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
        drop(unsafe { Box::from_raw(ptr.cast::<SiftRowFileRs>()) });
    }
}
pub(crate) unsafe fn sift_rs_rowfile_create(
    sc: *const SiftColSchema,
    scratch: *mut StringInfoDataC,
    sink: c_int,
    block: usize,
    versions: bool,
    out: *mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let cx = sift_cpg_mcxt_current();
        let mut file = ptr::null_mut();
        if sink == SIFT_ROWS_FILE {
            sift_pg_base::host_result!(sift_cpg_buffile_create(false, &mut file))?;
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
            file: file.cast(),
            scratch,
            drop_slot: ptr::null_mut(),
            driver,
        }));
        let slot = crate::col::pg_prim::register_box_drop(cx, raw, rf_mcxt_drop)?;
        (*raw).drop_slot = slot;
        *out = raw.cast();
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_rowfile_put(
    rf: *mut SiftRowFileRs,
    row: *const SiftColRowC,
    xmin: u32,
    cmin: u32,
) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *rf.cast::<SiftRowFileRs>();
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
}
pub(crate) unsafe fn sift_rs_rowfile_bytes(rf: *const c_void) -> u64 {
    unsafe { (*rf.cast::<SiftRowFileRs>()).driver.bytes }
}
pub(crate) unsafe fn sift_rs_rowfile_seal(rf: *mut SiftRowFileRs) -> Result<(), SiftError> {
    let f = unsafe { &mut *rf.cast::<SiftRowFileRs>() };
    let mut host = PgRowFileHost { file: f.file };
    f.driver.seal(&mut host)
}
pub(crate) unsafe fn sift_rs_rowfile_get(
    rf: *mut SiftRowFileRs,
    row: *mut SiftColRowC,
    xmin: *mut u32,
    cmin: *mut u32,
    got_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *rf.cast::<SiftRowFileRs>();
        let mut host = PgRowFileHost { file: f.file };
        match f.driver.next_row_prep(&mut host)? {
            Some((xm, cm, start)) => {
                let p = f.driver.blk.as_slice().as_ptr().add(start).cast::<c_char>();
                let after = sift_colrow_unpack(p, f.sc, row);
                let consumed = after.offset_from(p).max(0) as usize;
                f.driver.advance(consumed);
                sift_pg_base::guard::write_opt(xmin, xm);
                sift_pg_base::guard::write_opt(cmin, cm);
                *got_out = true;
            }
            None => {
                *got_out = false;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_rowfile_close(rf: *mut SiftRowFileRs) -> Result<(), SiftError> {
    unsafe {
        if rf.is_null() {
            return Ok(());
        }
        let mut boxed = Box::from_raw(rf.cast::<SiftRowFileRs>());
        sift_cpg_mcxt_disarm_drop(boxed.drop_slot.cast());
        let file = boxed.file;
        boxed.file = ptr::null_mut();
        drop(boxed);
        if !file.is_null() {
            sift_pg_base::host_result!(sift_cpg_buffile_close(file.cast()))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn order_rowfile_create(
    cx: *mut HostMemCtx,
    sc: *const SiftColSchema,
    scratch: *mut StringInfoDataC,
    block: usize,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let old = sift_cpg_mcxt_switch(cx);
        let st = crate::guard::run_ffi(err, || {
            sift_rs_rowfile_create(sc, scratch, SIFT_ROWS_FILE, block, true, out)
        });
        let _ = sift_cpg_mcxt_switch(old);
        st
    }
}
pub(crate) unsafe fn order_rowfile_seal(
    rf: *mut c_void,
    rows: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::guard::run_ffi(err, || sift_rs_rowfile_seal(rf.cast()));
        if st == SiftStatus::Ok {
            #[cfg(feature = "testing")]
            {
                gucs::SIFT_TEST_COL_SPILL_BYTES
                    .fetch_add(sift_rs_rowfile_bytes(rf) as i32, Ordering::Relaxed);
                gucs::SIFT_TEST_COL_SPILL_ROWS.fetch_add(rows as i32, Ordering::Relaxed);
            }
            #[cfg(not(feature = "testing"))]
            let _ = rows;
        }
        st
    }
}
pub(crate) unsafe fn order_rowfile_get(
    rf: *mut c_void,
    rcx: *mut HostMemCtx,
    row: *mut SiftColRowC,
    xmin: *mut u32,
    cmin: *mut u32,
    got_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let old = sift_cpg_mcxt_switch(rcx);
        let st = crate::guard::run_ffi(err, || {
            sift_rs_rowfile_get(rf.cast(), row, xmin, cmin, got_out)
        });
        let _ = sift_cpg_mcxt_switch(old);
        st
    }
}
