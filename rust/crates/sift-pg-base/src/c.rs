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
    pub fn sift_host_limit_get(name: *const core::ffi::c_char, def: i64) -> i64;
    pub fn sift_host_log(level: u8, msg: *const u8, len: usize);
}
#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn sift_host_buffile_create_temp(inter_xact: bool, out: *mut *mut HostBufFile, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_host_buffile_write(f: *mut HostBufFile, data: *const u8, len: usize, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_host_buffile_read_exact(f: *mut HostBufFile, dst: *mut u8, len: usize, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_host_buffile_seek(
        f: *mut HostBufFile,
        fileno: i32,
        offset: i64,
        whence: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_host_buffile_close(f: *mut HostBufFile);
}
pub fn buffile_create_temp(inter_xact: bool) -> Result<core::ptr::NonNull<HostBufFile>, SiftError> {
    // SAFETY: `BufFileCreateTemp` / `sift_host_buffile_create_temp` allocates in the current context.
    let raw: *mut HostBufFile = unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::pg::pg_try_call(|| sift_pg_sys::pg::BufFileCreateTemp(inter_xact))?.cast()
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let mut out = core::ptr::null_mut();
            crate::host_result!(sift_host_buffile_create_temp(inter_xact, &raw mut out))?;
            out
        }
    };
    core::ptr::NonNull::new(raw).ok_or_else(|| SiftError::invariant("no temporary file"))
}
pub fn buffile_write_bytes(file: core::ptr::NonNull<HostBufFile>, data: &[u8]) -> Result<(), SiftError> {
    // SAFETY: `file` is an open `BufFile` and `data` is readable for `data.len()` bytes.
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::pg::pg_try_call(|| {
                sift_pg_sys::pg::BufFileWrite(file.as_ptr().cast(), data.as_ptr().cast(), data.len());
            })
        }
        #[cfg(not(feature = "host-pg"))]
        {
            crate::host_result!(sift_host_buffile_write(file.as_ptr(), data.as_ptr(), data.len()))
        }
    }
}
pub fn buffile_read_bytes(file: core::ptr::NonNull<HostBufFile>, dst: &mut [u8]) -> Result<(), SiftError> {
    // SAFETY: `file` is an open `BufFile` and `dst` is writable for `dst.len()` bytes.
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::pg::pg_try_call(|| {
                sift_pg_sys::pg::BufFileReadExact(file.as_ptr().cast(), dst.as_mut_ptr().cast(), dst.len());
            })
        }
        #[cfg(not(feature = "host-pg"))]
        {
            crate::host_result!(sift_host_buffile_read_exact(file.as_ptr(), dst.as_mut_ptr(), dst.len()))
        }
    }
}
pub fn buffile_seek_pos(
    file: core::ptr::NonNull<HostBufFile>,
    fileno: i32,
    offset: i64,
    whence: i32,
) -> Result<(), SiftError> {
    // SAFETY: `file` is an open `BufFile`.
    let rc: i32 = unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::pg::pg_try_call(|| sift_pg_sys::pg::BufFileSeek(file.as_ptr().cast(), fileno, offset as _, whence))?
        }
        #[cfg(not(feature = "host-pg"))]
        {
            crate::host_result!(sift_host_buffile_seek(file.as_ptr(), fileno, offset, whence))?;
            0
        }
    };
    if rc != 0 {
        #[cfg(feature = "host-pg")]
        return Err(SiftError::host_sqlstate(
            sift_pg_sys::pg::ERRCODE_IO_ERROR as u32,
            "could not seek temporary spill file",
        ));
        #[cfg(not(feature = "host-pg"))]
        return Err(SiftError::invariant("could not seek temporary spill file"));
    }
    Ok(())
}
pub fn buffile_close_file(file: Option<core::ptr::NonNull<HostBufFile>>) {
    if let Some(file) = file {
        // SAFETY: `file` is an open `BufFile` not used again after this call.
        unsafe {
            #[cfg(feature = "host-pg")]
            sift_pg_sys::pg::BufFileClose(file.as_ptr().cast());
            #[cfg(not(feature = "host-pg"))]
            sift_host_buffile_close(file.as_ptr());
        }
    }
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
/// The limit `name`, or `def` when no test has changed it.
pub fn limit_of(name: &core::ffi::CStr, def: i64) -> i64 {
    // SAFETY: C compares the terminated name with its table of limits and keeps no pointer.
    unsafe { sift_host_limit_get(name.as_ptr(), def) }
}
