use crate::colz;
use crate::read_page::ReadPage;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_abi::{HostBufFile, HostMemCtx, HostMemTracker, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_alloc::{BudgetClass, MemPressure};
use sift_host::{Host, RelHandle, SiftError, TrackerHandle};
#[inline]
pub unsafe fn sift_host_free<T>(ptr: *mut T) {
    unsafe extern "C" {
        fn sift_host_free(ptr: *mut u8);
    }
    unsafe { sift_host_free(ptr.cast()) }
}
unsafe extern "C" {
    pub safe fn sift_host_interrupt_pending() -> bool;
    pub fn sift_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_host_alloc(
        cx: *mut HostMemCtx,
        tracker: *mut HostMemTracker,
        bytes: usize,
        align: usize,
        zero: bool,
        err: *mut SiftErrBuf,
    ) -> *mut u8;
    pub fn sift_host_realloc(
        ptr: *mut u8,
        tracker: *mut HostMemTracker,
        new_bytes: usize,
        err: *mut SiftErrBuf,
    ) -> *mut u8;
    pub fn sift_host_mem_pressure(tracker: *mut HostMemTracker, exact: bool) -> u8;
    pub fn sift_host_mem_budget_bytes(budget_class: u8, npart: i32, nops: i32) -> usize;
    pub fn sift_host_pin_heap();
    pub fn sift_host_buffile_create_temp(
        inter_xact: bool,
        out: *mut *mut HostBufFile,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_buffile_write(
        f: *mut HostBufFile,
        data: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_buffile_read_exact(
        f: *mut HostBufFile,
        dst: *mut u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_buffile_seek(
        f: *mut HostBufFile,
        fileno: i32,
        offset: i64,
        whence: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_buffile_close(f: *mut HostBufFile);
    pub fn sift_host_limit_get(name: *const core::ffi::c_char, def: i64) -> i64;
    pub fn sift_host_log(level: u8, msg: *const u8, len: usize);
}
#[inline]
fn c_try(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = f(&mut eb);
    if st.is_ok() { Ok(()) } else { Err(crate::guard::err_from_buf(st, &eb)) }
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CAbiHost;
impl Host for CAbiHost {
    #[inline]
    fn interrupt_pending(&self) -> bool {
        sift_host_interrupt_pending()
    }
    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        c_try(|eb| unsafe { sift_host_check_interrupts(eb) })
    }
    fn mem_pressure(&self, tracker: Option<TrackerHandle>, exact: bool) -> MemPressure {
        let ptr = tracker.map_or(core::ptr::null_mut(), TrackerHandle::as_raw);
        let raw = unsafe { sift_host_mem_pressure(ptr, exact) };
        MemPressure::from_u8(raw)
    }
    fn mem_budget_bytes(&self, class: BudgetClass, npart: i32, nops: i32) -> usize {
        unsafe { sift_host_mem_budget_bytes(class as u8, npart, nops) }
    }
    fn pin_heap(&self) {
        unsafe { sift_host_pin_heap() }
    }
    fn read_page(&self, rel: RelHandle, blkno: u32, dst: &mut [u8; SIFT_RS_BLCKSZ]) -> Result<(), SiftError> {
        // SAFETY: whoever made the handle keeps the relation open while it is used.
        let rel = unsafe { rel.as_raw().as_ref() }
            .ok_or_else(|| SiftError::invariant(format!("block {blkno} is read from no relation")))?;
        *dst = *ReadPage::read(rel, blkno)?;
        Ok(())
    }
    #[inline]
    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        crate::hash::hash_bytes_seeded(data, seed)
    }
    #[inline]
    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        crate::hash::hash_u32_seeded(k, seed)
    }
    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        colz::compress(SIFT_CC_ALG_LZ4, 0, src, dst)
    }
    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        colz::decompress(SIFT_CC_ALG_LZ4, src, dst)
    }
    fn zstd_compress(&self, src: &[u8], level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        colz::compress(SIFT_CC_ALG_ZSTD, level, src, dst)
    }
    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        colz::decompress(SIFT_CC_ALG_ZSTD, src, dst)
    }
    fn log(&self, level: u8, msg: &str) {
        unsafe { sift_host_log(level, msg.as_ptr(), msg.len()) }
    }
}
pub unsafe fn buffile_write(file: *mut HostBufFile, data: *const u8, len: usize) -> Result<(), SiftError> {
    unsafe { crate::host_result!(sift_host_buffile_write(file, data, len)) }
}
pub unsafe fn buffile_read_exact(file: *mut HostBufFile, dst: *mut u8, len: usize) -> Result<(), SiftError> {
    unsafe { crate::host_result!(sift_host_buffile_read_exact(file, dst, len)) }
}
pub unsafe fn buffile_seek(file: *mut HostBufFile, fileno: i32, offset: i64, whence: i32) -> Result<(), SiftError> {
    unsafe { crate::host_result!(sift_host_buffile_seek(file, fileno, offset, whence)) }
}

/// The limit `name`, or `def` when no test has changed it.
pub fn limit_of(name: &core::ffi::CStr, def: i64) -> i64 {
    // SAFETY: C compares the terminated name with its table of limits and keeps no pointer.
    unsafe { sift_host_limit_get(name.as_ptr(), def) }
}
