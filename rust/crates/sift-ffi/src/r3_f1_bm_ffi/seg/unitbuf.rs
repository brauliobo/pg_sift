//! Format 1 segment unit read buffer spare pool (`src/col/f1/seg/unitbuf.c` cutover).

use core::ffi::c_void;
use core::ptr;
use std::sync::Mutex;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::host_helpers::host_free;
use crate::r3_f1_bm_ffi::seg::{SIFT_COL_PAD, SegPrivC, SiftColSegmentC};

const UNIT_KEEP: usize = 4;
const UNIT_KEEP_BYTES: usize = 4usize << 20;

#[derive(Copy, Clone)]
struct SpareBuf {
    buf: *mut u8,
    cap: usize,
}

// SAFETY: PostgreSQL backend is single-threaded; Mutex provides sound interior mutability.
unsafe impl Send for SpareBuf {}

struct UnitPool {
    cx: *mut HostMemCtx,
    spares: Vec<SpareBuf>,
    tick: u64,
}

// SAFETY: PostgreSQL backend is single-threaded.
unsafe impl Send for UnitPool {}

static UNIT_POOL: Mutex<UnitPool> = Mutex::new(UnitPool {
    cx: ptr::null_mut(),
    spares: Vec::new(),
    tick: 0,
});

unsafe extern "C" {
    fn sift_r3_unit_cache_init(cx_out: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
}

/// Cache eviction callback: oldest tick of cached spare unit buffers.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_unit_spare_oldest() -> u64 {
    let pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
    if pool.spares.is_empty() {
        u64::MAX
    } else {
        pool.tick
    }
}

/// Cache eviction callback: evict one spare unit buffer.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_unit_spare_evict_one() -> bool {
    let popped = {
        let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.spares.pop()
    };
    if let Some(sp) = popped {
        // SAFETY: `sp.buf` was allocated from `unit_spare_cx`.
        unsafe { crate::r3_aex_ffi::sift_cache_free(sp.buf.cast()) };
        true
    } else {
        false
    }
}

/// Gives a segment's unit buffer back to the backend spare pool or frees it.
///
/// # Safety
/// `pv` must be a valid pointer to `SegPrivC`.
pub(crate) unsafe fn unit_give_back(pv: *mut SegPrivC) {
    // SAFETY: `pv` is valid.
    let pvr = unsafe { &mut *pv };
    if pvr.unitbuf.is_null() {
        return;
    }
    let buf = pvr.unitbuf;
    let cap = pvr.unitcap;
    pvr.unitbuf = ptr::null_mut();
    pvr.unitcap = 0;

    let limit = UNIT_KEEP_BYTES.min(crate::r3_core_ffi::cachebudget_evict::sift_cache_scan_bytes());
    let mut keep = false;
    {
        let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.spares.len() < UNIT_KEEP && cap <= limit {
            pool.spares.push(SpareBuf { buf, cap });
            pool.tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
            keep = true;
        }
    }
    if !keep {
        // SAFETY: `buf` was allocated from PG memory context.
        unsafe { host_free(buf.cast()) };
    }
}

/// PG `MemoryContextCallback` invoked when a segment's context resets/deletes.
///
/// # Safety
/// `arg` must be a valid `*mut SegPrivC`.
pub unsafe extern "C" fn sift_rs_unit_release_cb(arg: *mut c_void) {
    // SAFETY: `arg` is `pv` passed to `MemoryContextRegisterResetCallback`.
    unsafe { unit_give_back(arg.cast()) };
}

/// FFI entrypoint for `sift_cseg_unit_release`.
///
/// # Safety
/// `seg` must be a valid open segment.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_unit_release(seg: *mut SiftColSegmentC) {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    unsafe { unit_give_back((*seg).priv_ptr) };
}

/// FFI entrypoint for `sift_cseg_unit_bytes`.
///
/// # Safety
/// `seg` must be a valid open segment.
pub unsafe extern "C" fn sift_cseg_unit_bytes(seg: *const SiftColSegmentC) -> usize {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    unsafe { (*(*seg).priv_ptr).unitcap }
}

/// Ensures `pv.unitbuf` has room for `len + SIFT_COL_PAD` bytes.
///
/// # Safety
/// `seg` and `pv` must be valid pointers.
pub(crate) unsafe fn cseg_unit_room_impl(
    seg: *mut SiftColSegmentC,
    pv: *mut SegPrivC,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `pv` and `seg` are valid.
    let pvr = unsafe { &mut *pv };
    let need = (len as usize) + SIFT_COL_PAD;
    let grow = pvr.unitcap.saturating_mul(2);
    if need <= pvr.unitcap {
        return Ok(());
    }
    if !pvr.unit_kept {
        let need_init = {
            let pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.cx.is_null()
        };
        if need_init {
            let mut cx: *mut HostMemCtx = ptr::null_mut();
            // SAFETY: initializes spare context and registers cache kind.
            crate::guard::host_try(|eb| unsafe { sift_r3_unit_cache_init(&mut cx, eb) })?;
            let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.cx = cx;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: registers reset callback on `seg.mcxt`.
            unsafe {
                crate::r3_aex_ffi::sift_host_mcxt_register_cb(
                    (*seg).mcxt,
                    sift_rs_unit_release_cb,
                    pv.cast(),
                    eb,
                )
            }
        })?;
        pvr.unit_kept = true;
    }
    if pvr.unitbuf.is_null() {
        let mut pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if !pool.spares.is_empty() {
            let last = pool.spares.len() - 1;
            let mut best = last;
            for i in 0..last {
                let cap = pool.spares[i].cap;
                let pick = pool.spares[best].cap;
                if if pick < need {
                    cap > pick
                } else {
                    cap >= need && cap < pick
                } {
                    best = i;
                }
            }
            let sp = pool.spares.swap_remove(best);
            pvr.unitbuf = sp.buf;
            pvr.unitcap = sp.cap;
        }
    }
    if need > pvr.unitcap {
        let cap = need.max(grow);
        let cx = {
            let pool = UNIT_POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.cx
        };
        // SAFETY: allocates or regrows unit buffer under `unit_spare_cx`.
        pvr.unitbuf =
            unsafe { crate::r3_f1_bm_ffi::regrow_huge_in(cx, pvr.unitbuf.cast(), cap)? }.cast();
        pvr.unitcap = cap;
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_unit_room`.
///
/// # Safety
/// `seg`, `pv`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_unit_room(
    seg: *mut SiftColSegmentC,
    pv: *mut SegPrivC,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `pv` are valid.
        unsafe { cseg_unit_room_impl(seg, pv, len) }
    })
}
