//! Exported C-ABI entrypoints for `src/core/f1/freelist/alloc.c` (deleted),
//! backed by `core_freelist` and `sift-f1-store`.

use core::cell::Cell;
use core::ffi::c_void;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::pg::INVALID_BUFFER;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f1::common::invariant_err;
use crate::f1::store::freelist::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFreePlan, CUT_ONLINE, alloc_blocks_below_rs,
    alloc_blocks_rs, coalesce_exts, extend_rel, free_own_pages, free_tail, is_space_exclusive,
    prepare_free_rs, read_chain_rs, reuse_blocks, rewrite_chain, sift_f1c_apply_free_page,
    sift_f1c_init_new_pages_try, sift_f1c_lock_meta_try, sift_f1c_rel_nblocks_try,
    sift_f1c_rel_truncate_inval_try, sift_f1c_unlock_release_buf, sift_in_vacuum,
};
use crate::f1::store::types::CSiftExtent;
use crate::ffi_guard;

const SIFT_ALLOC_MAX_LOCKED: u32 = 32;

fn cut_horizon() -> u64 {
    if CUT_ONLINE.with(Cell::get) {
        return 0;
    }
    // SAFETY: queries `sift_in_vacuum()`.
    if unsafe { sift_in_vacuum() } {
        u64::MAX
    } else {
        0
    }
}

/// Direct C export: `sift_store_cut_online`.
pub extern "C" fn sift_store_cut_online(on: bool) {
    CUT_ONLINE.with(|c| c.set(on));
}

/// Direct C export: `apply_free`.
///
/// # Safety
/// `meta`, `flpage` (nullable), and `plan` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn apply_free(
    meta: *mut c_void,
    flpage: *mut c_void,
    plan: *const CFreePlan,
) {
    // SAFETY: `plan` is valid.
    let p = unsafe { &*plan };
    // SAFETY: applies planned freelist entries to `flpage` or updates `meta->freelist_head`.
    unsafe { sift_f1c_apply_free_page(meta, flpage, p.ext, p.n, p.newhead) };
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `alloc_blocks`.
pub(crate) unsafe fn sift_rs_f1_alloc_blocks(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    got_out: *mut u32,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut got = 0u32;
        let blk = alloc_blocks_rs(index, metabuf, want, min, &mut got)?;
        // SAFETY: output pointers are writable.
        unsafe {
            *got_out = got;
            *blk_out = blk;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `alloc_blocks_below`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_alloc_blocks_below(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    got_out: *mut u32,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut got = 0u32;
        let blk = alloc_blocks_below_rs(index, metabuf, want, min, limit, &mut got)?;
        // SAFETY: output pointers are writable.
        unsafe {
            *got_out = got;
            *blk_out = blk;
        }
        Ok(())
    })
}

pub(crate) fn with_locked_meta<T>(
    index: *mut c_void,
    lock_mode: i32,
    f: impl FnOnce(i32, u32, u32) -> Result<T, sift_host::SiftError>,
) -> Result<T, sift_host::SiftError> {
    let mut metabuf = INVALID_BUFFER;
    let mut hwm = 0u32;
    let mut fl_head = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: locks metapage under SIFT_HOST_TRY.
        unsafe {
            sift_f1c_lock_meta_try(index, lock_mode, &mut metabuf, &mut hwm, &mut fl_head, eb)
        }
    })?;
    let res = f(metabuf, hwm, fl_head);
    // SAFETY: always releases metapage lock.
    unsafe { sift_f1c_unlock_release_buf(metabuf) };
    res
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_alloc_extent`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_alloc_extent(
    index: *mut c_void,
    nblocks: u32,
    ptype: u16,
    generation: u64,
    bufs: *mut i32,
    first_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nblocks == 0 || (!bufs.is_null() && nblocks > SIFT_ALLOC_MAX_LOCKED) {
            return Err(invariant_err(format!(
                "sift: cannot allocate {nblocks} locked blocks"
            )));
        }
        let first = with_locked_meta(index, BUFFER_LOCK_EXCLUSIVE, |metabuf, _, _| {
            let mut got = 0u32;
            let first = alloc_blocks_rs(index, metabuf, nblocks, nblocks, &mut got)?;
            if !bufs.is_null() {
                crate::guard::host_try(|eb2| {
                    // SAFETY: initializes and logs `nblocks` new pages under SIFT_HOST_TRY.
                    unsafe {
                        sift_f1c_init_new_pages_try(
                            index, first, nblocks, ptype, generation, bufs, eb2,
                        )
                    }
                })?;
            }
            Ok(first)
        })?;
        // SAFETY: `first_out` is writable.
        unsafe { *first_out = first };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_alloc_page`.
pub(crate) unsafe fn sift_rs_f1_alloc_page(
    index: *mut c_void,
    ptype: u16,
    generation: u64,
    buf_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let buf = with_locked_meta(index, BUFFER_LOCK_EXCLUSIVE, |metabuf, _, _| {
            let mut got = 0u32;
            let first = reuse_blocks(index, metabuf, 1, 1, &mut got)?;
            if first != INVALID_BLOCK_NUMBER {
                let mut buf = INVALID_BUFFER;
                crate::guard::host_try(|eb2| {
                    // SAFETY: initializes single reused page under SIFT_HOST_TRY.
                    unsafe {
                        sift_f1c_init_new_pages_try(
                            index, first, 1, ptype, generation, &mut buf, eb2,
                        )
                    }
                })?;
                Ok(buf)
            } else {
                let (_first, buf) = extend_rel(index, metabuf, 1, ptype, generation)?;
                Ok(buf)
            }
        })?;
        // SAFETY: `buf_out` is writable.
        unsafe { *buf_out = buf };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `prepare_free`.
pub(crate) unsafe fn sift_rs_f1_prepare_free(
    index: *mut c_void,
    metabuf: i32,
    release: *const CSiftExtent,
    nrelease: i32,
    safexid: u64,
    plan: *mut CFreePlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `release` holds `nrelease as usize` readable elements when non-null.
        let rel_slice = unsafe { crate::guard::opt_slice(release, nrelease as usize) };
        // SAFETY: `plan` is valid and writable.
        let p = unsafe { &mut *plan };
        prepare_free_rs(index, metabuf, rel_slice, safexid, p)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_recycle`.
pub(crate) unsafe fn sift_rs_f1_recycle(
    index: *mut c_void,
    cleared_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cleared = with_locked_meta(index, BUFFER_LOCK_EXCLUSIVE, |metabuf, _, _| {
            let mut c = read_chain_rs(index, metabuf, 0)?;
            let raw = c.ext.len();
            coalesce_exts(&mut c.ext);
            if c.pages.is_empty() || (c.cleared == 0 && c.ext.len() == raw && c.pages.len() == 1) {
                Ok(0)
            } else {
                let _ = rewrite_chain(index, metabuf, &mut c, false)?;
                Ok(c.cleared)
            }
        })?;
        // SAFETY: `cleared_out` is writable.
        unsafe { *cleared_out = cleared };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_tail_blocks`.
pub(crate) unsafe fn sift_rs_f1_store_tail_blocks(
    index: *mut c_void,
    tail_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let tail = with_locked_meta(index, BUFFER_LOCK_SHARE, |metabuf, hwm, _| {
            let mut c = read_chain_rs(index, metabuf, cut_horizon())?;
            Ok(if !c.pages.is_empty() {
                coalesce_exts(&mut c.ext);
                free_own_pages(&mut c);
                free_tail(&c, hwm)
            } else {
                hwm
            })
        })?;
        let mut nblocks = 0u32;
        crate::guard::host_try(|eb2| {
            // SAFETY: queries relation block count under SIFT_HOST_TRY.
            unsafe { sift_f1c_rel_nblocks_try(index, &mut nblocks, eb2) }
        })?;
        // SAFETY: `tail_out` is writable.
        unsafe { *tail_out = nblocks.saturating_sub(tail) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_store_truncate`.
pub(crate) unsafe fn sift_rs_f1_store_truncate(
    index: *mut c_void,
    freed_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (hwm, mut newhwm) =
            with_locked_meta(index, BUFFER_LOCK_EXCLUSIVE, |metabuf, hwm, _| {
                let mut c = read_chain_rs(index, metabuf, cut_horizon())?;
                let nh = if !c.pages.is_empty() {
                    rewrite_chain(index, metabuf, &mut c, true)?
                } else {
                    INVALID_BLOCK_NUMBER
                };
                Ok((hwm, nh))
            })?;
        if newhwm == INVALID_BLOCK_NUMBER {
            newhwm = hwm;
        }
        let mut nblocks = 0u32;
        crate::guard::host_try(|eb2| {
            // SAFETY: queries relation block count under SIFT_HOST_TRY.
            unsafe { sift_f1c_rel_nblocks_try(index, &mut nblocks, eb2) }
        })?;
        if nblocks <= newhwm {
            // SAFETY: `freed_out` is writable.
            unsafe { *freed_out = 0 };
            return Ok(());
        }
        let test_pt = is_space_exclusive() || CUT_ONLINE.with(Cell::get);
        crate::guard::host_try(|eb3| {
            // SAFETY: truncates relation and broadcasts relcache invalidation under SIFT_HOST_TRY.
            unsafe { sift_f1c_rel_truncate_inval_try(index, newhwm, test_pt, eb3) }
        })?;
        // SAFETY: `freed_out` is writable.
        unsafe { *freed_out = nblocks - newhwm };
        Ok(())
    })
}
