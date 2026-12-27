//! Link-time `sift_host_*` C declarations and zero-sized `CAbiHost` adapter.

use core::ffi::c_void;

use sift_abi::{
    HostBuf, HostBufFile, HostMemCtx, HostMemTracker, HostRel, HostXlog, SIFT_BUF_LOCK_EXCLUSIVE,
    SIFT_BUF_LOCK_SHARE, SIFT_RS_BLCKSZ, SiftErrBuf, SiftHostBlockRead, SiftHostSliceCopy,
    SiftStatus,
};
use sift_alloc::{BudgetClass, MemPressure};
use sift_host::{
    BlockNo, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SiftError, TrackerHandle, XlogHandle,
    XlogImageMode,
};

const GENERIC_XLOG_FULL_IMAGE_FLAG: u32 = 1;

struct CAbiXlogTx {
    xlog: *mut HostXlog,
    bufs: [HostBuf; MAX_GENERIC_XLOG_PAGES],
    len: usize,
}

#[inline]
pub unsafe fn sift_host_free<T>(ptr: *mut T) {
    unsafe extern "C" {
        fn sift_host_free(ptr: *mut c_void);
    }
    unsafe { sift_host_free(ptr.cast()) }
}

unsafe extern "C" {
    pub fn sift_host_interrupt_pending() -> bool;
    pub fn sift_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;

    pub fn sift_host_alloc(
        cx: *mut HostMemCtx,
        tracker: *mut HostMemTracker,
        bytes: usize,
        align: usize,
        zero: bool,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    pub fn sift_host_realloc(
        ptr: *mut c_void,
        tracker: *mut HostMemTracker,
        new_bytes: usize,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    pub fn sift_host_mem_pressure(tracker: *mut HostMemTracker, exact: bool) -> u8;
    pub fn sift_host_mem_budget_bytes(budget_class: u8, npart: i32, nops: i32) -> usize;
    pub fn sift_host_pin_heap();

    pub fn sift_host_buf_read(
        rel: *mut HostRel,
        blkno: u32,
        lock_mode: u8,
        out: *mut HostBuf,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_buf_read_batch(
        rel: *mut HostRel,
        reqs: *const SiftHostBlockRead,
        nreqs: u32,
        outs: *mut HostBuf,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_buf_release(buf: *mut HostBuf);
    pub fn sift_host_buf_release_batch(bufs: *mut HostBuf, nbufs: u32);
    pub fn sift_host_buf_read_slices(
        rel: *mut HostRel,
        copies: *const SiftHostSliceCopy,
        ncopies: u32,
        dst_base: *mut u8,
        dst_cap: usize,
        expect_type: u8,
        expect_gen: u64,
        expect_part_id: u32,
        io_mode: u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_page_check(
        rel: *mut HostRel,
        buf: *const HostBuf,
        expect_type: u8,
        expect_gen: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_host_xlog_start(
        rel: *mut HostRel,
        out: *mut *mut HostXlog,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_xlog_register(
        xlog: *mut HostXlog,
        buf: *mut HostBuf,
        flags: u32,
        page_out: *mut *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_xlog_finish(xlog: *mut HostXlog, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_host_xlog_abort(xlog: *mut HostXlog);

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

    pub fn sift_host_hash_bytes(data: *const u8, len: usize) -> u32;
    pub fn sift_host_hash_bytes_ext(data: *const u8, len: usize, seed: u64) -> u64;
    pub fn sift_host_hash_u32_ext(k: u32, seed: u64) -> u64;
    pub fn sift_host_colz_available(alg: u8) -> bool;
    pub fn sift_host_colz_bound(alg: u8, len: usize) -> usize;

    pub fn sift_host_stringinfo_append(
        si: *mut c_void,
        data: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_stringinfo_reset(si: *mut c_void);
    pub fn sift_host_stringinfo_len(si: *const c_void) -> i32;
    pub fn sift_host_limit_get(name: *const core::ffi::c_char, def: i64) -> i64;

    pub fn sift_host_lz4_compress(
        src: *const u8,
        src_len: usize,
        dst: *mut u8,
        dst_cap: usize,
        out_len: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_lz4_decompress(
        src: *const u8,
        src_len: usize,
        dst: *mut u8,
        dst_len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_zstd_compress(
        src: *const u8,
        src_len: usize,
        level: i32,
        dst: *mut u8,
        dst_cap: usize,
        out_len: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_zstd_decompress(
        src: *const u8,
        src_len: usize,
        dst: *mut u8,
        dst_len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_host_log(level: u8, msg: *const u8, len: usize);
}

#[inline]
fn c_try(f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = f(&mut eb);
    if st.is_ok() {
        Ok(())
    } else {
        Err(SiftError::from_err_buf(st, &eb))
    }
}

#[inline]
fn c_decompress(
    src: &[u8],
    dst: &mut [u8],
    f: unsafe extern "C" fn(*const u8, usize, *mut u8, usize, *mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    // SAFETY: `src` and `dst` are valid non-overlapping byte slices.
    c_try(|eb| unsafe { f(src.as_ptr(), src.len(), dst.as_mut_ptr(), dst.len(), eb) })
}

/// Zero-sized production host that monomorphizes directly to C `sift_host_*` calls.
#[derive(Copy, Clone, Debug, Default)]
pub struct CAbiHost;

impl Host for CAbiHost {
    #[inline]
    fn interrupt_pending(&self) -> bool {
        // SAFETY: `sift_host_interrupt_pending` performs a single volatile load
        // and never fails or longjmps.
        unsafe { sift_host_interrupt_pending() }
    }

    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        // SAFETY: `eb` is a valid writable `SiftErrBuf`; callback uses `SIFT_HOST_TRY`.
        c_try(|eb| unsafe { sift_host_check_interrupts(eb) })
    }

    fn mem_pressure(&self, tracker: Option<TrackerHandle>, exact: bool) -> MemPressure {
        let ptr = tracker.map_or(core::ptr::null_mut(), TrackerHandle::as_raw);
        // SAFETY: `ptr` is either null or a valid host `SiftMemTracker`.
        let raw = unsafe { sift_host_mem_pressure(ptr, exact) };
        MemPressure::from_u8(raw)
    }

    fn mem_budget_bytes(&self, class: BudgetClass, npart: i32, nops: i32) -> usize {
        // SAFETY: pure budget query, infallible.
        unsafe { sift_host_mem_budget_bytes(class as u8, npart, nops) }
    }

    fn pin_heap(&self) {
        // SAFETY: infallible `mallopt` / no-op on embedded hosts.
        unsafe { sift_host_pin_heap() }
    }

    fn read_page(
        &self,
        rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        let mut buf = HostBuf::INVALID;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `rel` is a host-provided relation handle; `buf` and `eb` are
        // valid stack outputs. `sift_host_buf_read` wraps PG calls in `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_host_buf_read(rel.as_raw(), blkno, SIFT_BUF_LOCK_SHARE, &mut buf, &mut eb)
        };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        if !buf.is_valid() {
            return Err(SiftError::Invariant {
                msg: "sift_host_buf_read returned OK with null page".to_owned(),
            });
        }
        // SAFETY: when `buf.is_valid()` after `sift_host_buf_read` returns OK,
        // `buf.page` points to a pinned/locked `SIFT_RS_BLCKSZ`-byte page until released.
        unsafe {
            core::ptr::copy_nonoverlapping(buf.page, dst.as_mut_ptr(), SIFT_RS_BLCKSZ);
            sift_host_buf_release(&mut buf);
        }
        Ok(())
    }

    #[inline]
    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        // SAFETY: `data.as_ptr()` is valid for `data.len()` bytes; hash is infallible.
        unsafe { sift_host_hash_bytes_ext(data.as_ptr(), data.len(), seed) }
    }

    #[inline]
    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        // SAFETY: pure integer hash, infallible.
        unsafe { sift_host_hash_u32_ext(k, seed) }
    }

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        let mut out_len = 0usize;
        // SAFETY: `src` and `dst` are valid non-overlapping byte slices.
        c_try(|eb| unsafe {
            sift_host_lz4_compress(
                src.as_ptr(),
                src.len(),
                dst.as_mut_ptr(),
                dst.len(),
                &mut out_len,
                eb,
            )
        })
        .map(|()| out_len)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        c_decompress(src, dst, sift_host_lz4_decompress)
    }

    fn zstd_compress(&self, src: &[u8], level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        let mut out_len = 0usize;
        // SAFETY: `src` and `dst` are valid non-overlapping byte slices.
        c_try(|eb| unsafe {
            sift_host_zstd_compress(
                src.as_ptr(),
                src.len(),
                level,
                dst.as_mut_ptr(),
                dst.len(),
                &mut out_len,
                eb,
            )
        })
        .map(|()| out_len)
    }

    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        c_decompress(src, dst, sift_host_zstd_decompress)
    }

    fn log(&self, level: u8, msg: &str) {
        // SAFETY: `msg.as_ptr()` is valid for `msg.len()` bytes; host log never raises ERROR.
        unsafe { sift_host_log(level, msg.as_ptr(), msg.len()) }
    }

    fn xlog_start(&self, rel: RelHandle) -> Result<XlogHandle, SiftError> {
        let mut hx: *mut HostXlog = core::ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `rel` is a valid host relation; `hx` and `eb` are valid stack outputs.
        let st = unsafe { sift_host_xlog_start(rel.as_raw(), &mut hx, &mut eb) };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        if hx.is_null() {
            return Err(SiftError::Invariant {
                msg: "sift_host_xlog_start returned OK with null HostXlog".to_owned(),
            });
        }
        let tx = Box::new(CAbiXlogTx {
            xlog: hx,
            bufs: [HostBuf::INVALID; MAX_GENERIC_XLOG_PAGES],
            len: 0,
        });
        Ok(XlogHandle(Box::into_raw(tx) as usize as u64))
    }

    fn xlog_stage_page(
        &self,
        xlog: XlogHandle,
        rel: RelHandle,
        blkno: BlockNo,
        mode: XlogImageMode,
        page: &[u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        if xlog.0 == 0 {
            return Err(SiftError::Invariant {
                msg: "xlog_stage_page called with null XlogHandle".to_owned(),
            });
        }
        // SAFETY: `xlog.0` was created by `CAbiHost::xlog_start` and has not yet been finished or aborted.
        let tx = unsafe { &mut *(xlog.0 as usize as *mut CAbiXlogTx) };
        if tx.len >= MAX_GENERIC_XLOG_PAGES {
            return Err(SiftError::limit(
                "generic WAL record exceeds 4-page limit",
                "Split the update across multiple transactions.",
            ));
        }
        let mut buf = HostBuf::INVALID;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `rel`, `buf`, and `eb` are valid; `sift_host_buf_read` uses `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_host_buf_read(
                rel.as_raw(),
                blkno.as_u32(),
                SIFT_BUF_LOCK_EXCLUSIVE,
                &mut buf,
                &mut eb,
            )
        };
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &eb));
        }
        let flags = match mode {
            XlogImageMode::FullImage => GENERIC_XLOG_FULL_IMAGE_FLAG,
            XlogImageMode::Delta => 0,
        };
        let mut dst_page: *mut u8 = core::ptr::null_mut();
        // SAFETY: `tx.xlog`, `buf`, `dst_page`, and `eb` are valid; `buf` stays pinned until finish/abort.
        let st =
            unsafe { sift_host_xlog_register(tx.xlog, &mut buf, flags, &mut dst_page, &mut eb) };
        if !st.is_ok() {
            // SAFETY: registration failed, so release the pinned/locked buffer immediately.
            unsafe { sift_host_buf_release(&mut buf) };
            return Err(SiftError::from_err_buf(st, &eb));
        }
        if dst_page.is_null() {
            // SAFETY: release buffer on unexpected null output.
            unsafe { sift_host_buf_release(&mut buf) };
            return Err(SiftError::Invariant {
                msg: "sift_host_xlog_register returned OK with null page".to_owned(),
            });
        }
        // SAFETY: `dst_page` is a valid BLCKSZ working copy owned by the active `GenericXLogState`.
        unsafe {
            core::ptr::copy_nonoverlapping(page.as_ptr(), dst_page, SIFT_RS_BLCKSZ);
        }
        tx.bufs[tx.len] = buf;
        tx.len += 1;
        Ok(())
    }

    fn xlog_finish(&self, xlog: XlogHandle) -> Result<u64, SiftError> {
        if xlog.0 == 0 {
            return Err(SiftError::Invariant {
                msg: "xlog_finish called with null XlogHandle".to_owned(),
            });
        }
        // SAFETY: `xlog.0` was allocated by `Box::into_raw` in `xlog_start` and is consumed once here.
        let mut tx = unsafe { Box::from_raw(xlog.0 as usize as *mut CAbiXlogTx) };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `tx.xlog` is valid and all staged buffers remain locked across `sift_host_xlog_finish`.
        let st = unsafe { sift_host_xlog_finish(tx.xlog, &mut eb) };
        // SAFETY: release all staged buffers after `GenericXLogFinish` (whether OK or error).
        unsafe { sift_host_buf_release_batch(tx.bufs.as_mut_ptr(), tx.len as u32) };
        if st.is_ok() {
            Ok(1)
        } else {
            Err(SiftError::from_err_buf(st, &eb))
        }
    }

    fn xlog_abort(&self, xlog: XlogHandle) {
        if xlog.0 == 0 {
            return;
        }
        // SAFETY: `xlog.0` was allocated by `Box::into_raw` in `xlog_start` and is consumed once here.
        let mut tx = unsafe { Box::from_raw(xlog.0 as usize as *mut CAbiXlogTx) };
        // SAFETY: abort WAL state before releasing all staged buffers.
        unsafe {
            sift_host_xlog_abort(tx.xlog);
            sift_host_buf_release_batch(tx.bufs.as_mut_ptr(), tx.len as u32);
        }
    }
}

pub unsafe fn buffile_write(
    file: *mut HostBufFile,
    data: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    crate::guard::host_try(|err| unsafe { sift_host_buffile_write(file, data, len, err) })
}

pub unsafe fn buffile_read_exact(
    file: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
) -> Result<(), SiftError> {
    crate::guard::host_try(|err| unsafe { sift_host_buffile_read_exact(file, dst, len, err) })
}

pub unsafe fn buffile_seek(
    file: *mut HostBufFile,
    fileno: i32,
    offset: i64,
    whence: i32,
) -> Result<(), SiftError> {
    crate::guard::host_try(|err| unsafe {
        sift_host_buffile_seek(file, fileno, offset, whence, err)
    })
}
