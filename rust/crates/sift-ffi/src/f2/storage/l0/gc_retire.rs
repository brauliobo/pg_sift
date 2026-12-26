//! Live C-ABI cutover for `src/col/f2/l0/{group_commit,shard_retire}.c`
//! and `src/col/f2/uniq/bloom.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CRelFileLocator, INVALID_BLOCK_NUMBER};
use crate::f2d_storage_ffi::abi_structs::CSiftL0Flush;
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf};
use crate::ffi_guard;

const SIFT_L0_GC_MAX_SHARDS: usize = 8;
use crate::f2::storage::abi::consts::SIFT_L0_DIR_PD_PAGES;
const SIFT_PEND_DEL_PAGES_MAX: u32 = 255;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CL0Totals {
    pub rows: u64,
    pub pages: u32,
    pub pd_pages: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CL0ShardDirData {
    pub raw: [u8; 152],
}

const _: () = assert!(core::mem::size_of::<CL0Totals>() == 16);
const _: () = assert!(core::mem::size_of::<CL0ShardDirData>() == 152);

use crate::r3_f2_gp_ffi::f2d_rust_hooks::{sift_f2d_l0_gc_init, sift_f2d_part_shard_stripe};

#[inline]
unsafe fn sift_f2d_l0_dir_read_try(
    io: *const c_void,
    blk: u32,
    dir_out: *mut CL0ShardDirData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_l0_dir_read_try(io, blk, dir_out.cast(), err)
    }
}

use crate::r3_f2_gp_ffi::f2d_rust_hooks_d::{
    sift_f2d_l0_dir_release_try, sift_f2d_uniq_filter_add_cols_try, sift_f2d_uniq_filter_begin_try,
    sift_f2d_uniq_filter_finish,
};

use crate::f2d_storage_ffi::stor_pg::{
    sift_f2d_l0_gc_submit_try, sift_f2d_l0_io_release_one_try, sift_f2d_l0_pd_prev_try,
    sift_f2d_l0_slab_chain_rows_try, sift_f2d_part_stripe_lock, sift_f2d_part_stripe_unlock,
};

/* ---- 1. l0/group_commit.c ---- */

/// # Safety
/// `gc` points to cache-line-aligned `SiftL0GroupCommit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_gc_init(gc: *mut c_void) {
    // SAFETY: initializes group commit pool in shared memory.
    unsafe { sift_f2d_l0_gc_init(gc) };
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_gc_submit`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_gc_submit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_gc_submit(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const c_void,
    p_3: *mut c_void,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_rs_l0_gc_submit(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_l0_gc_submit(
    gc: *mut c_void,
    req: *const c_void,
    apply: *const c_void,
    ctx: *mut c_void,
    res_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: submits batch via combiner under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_l0_gc_submit_try(gc, req, apply, ctx, res_out, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// `loc` and `held` are valid pointers (`held` holds at least `nshards` u32s).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_gc_lock_shards(
    _gc: *mut c_void,
    loc: *const CRelFileLocator,
    part_id: u64,
    nshards: u32,
    held: *mut u32,
) -> u32 {
    let mut stripes = [0u32; SIFT_L0_GC_MAX_SHARDS];
    let ns = (nshards as usize).min(SIFT_L0_GC_MAX_SHARDS);
    for (s, slot) in stripes.iter_mut().enumerate().take(ns) {
        // SAFETY: computes shard stripe index.
        *slot = unsafe { sift_f2d_part_shard_stripe(loc, part_id, s as u32) };
    }
    stripes[..ns].sort_unstable();
    let mut n = 0usize;
    for i in 0..ns {
        if i == 0 || stripes[i] != stripes[i - 1] {
            // SAFETY: `n < ns`.
            unsafe { *held.add(n) = stripes[i] };
            n += 1;
        }
    }
    for i in 0..n {
        // SAFETY: acquires stripes in canonical sorted order.
        unsafe { sift_f2d_part_stripe_lock(*held.add(i)) };
    }
    n as u32
}

/// # Safety
/// `held` holds `nheld` stripe ids locked by `sift_l0_gc_lock_shards`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_gc_unlock_shards(_gc: *mut c_void, held: *const u32, nheld: u32) {
    for i in (0..(nheld as usize)).rev() {
        // SAFETY: releases stripes in reverse order.
        unsafe { sift_f2d_part_stripe_unlock(*held.add(i)) };
    }
}

/* ---- 2. l0/shard_retire.c ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_dir_release`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_dir_release`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_release(p_0: *const c_void, p_1: u32, p_2: bool) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_rs_l0_dir_release(p_0, p_1, p_2, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_l0_dir_release(
    io: *const c_void,
    anchor: u32,
    follow_draining: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: scans and releases pages in batches under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_l0_dir_release_try(io, anchor, follow_draining, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_flush_retire`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_flush_retire`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_flush_retire(p_0: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_rs_l0_flush_retire(p_0, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_l0_flush_retire(
    f: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `f` points to a valid `SiftL0Flush`.
        let fl = unsafe { &*f.cast::<CSiftL0Flush>() };
        let io = fl.io;
        let old_dir = fl.old_dir;
        let active_dir = fl.active_dir;
        let repl = fl.replacement;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: releases `old_dir` and its draining chain.
        let st = unsafe { sift_f2d_l0_dir_release_try(io, old_dir, true, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let mut eb2 = SiftErrBuf::zeroed();
        let st2 = if repl == INVALID_BLOCK_NUMBER {
            // SAFETY: releases entire `active_dir`.
            unsafe { sift_f2d_l0_dir_release_try(io, active_dir, false, &mut eb2) }
        } else {
            // SAFETY: releases only `active_dir` block itself.
            unsafe { sift_f2d_l0_io_release_one_try(io, active_dir, &mut eb2) }
        };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb2));
        }
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint for `sift_l0_dir_totals`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_dir_totals(
    io: *const c_void,
    anchor: u32,
    dir: CL0ShardDirData,
    follow_draining: bool,
) -> CL0Totals {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), CL0Totals::default(), |t, eb| {
            sift_rs_l0_dir_totals(io, anchor, &dir, follow_draining, t, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_l0_dir_totals(
    io: *const c_void,
    anchor: u32,
    dir_in: *const CL0ShardDirData,
    follow_draining: bool,
    out: *mut CL0Totals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `dir_in` is readable.
        let mut dir = unsafe { *dir_in };
        let mut totals = CL0Totals::default();
        let mut dirs = 0u32;
        loop {
            totals.pages += 1;
            let raw = dir.raw.as_ptr();
            // SAFETY: `SiftL0ShardDirData`: `nshards` @4 (u16), `dir_flags` @6 (u16), `draining_slab_blk` @16 (u32), `slab_tail` @24 ([u32;8]), `slab_pages` @56 ([u16;8]), `pd_tail` @104 ([u32;8]), `pd_pages` @136 ([u16;8]).
            let nshards = usize::from(unsafe { ptr::read_unaligned(raw.add(4).cast::<u16>()) });
            // SAFETY: `dir_flags` @6.
            let dir_flags = unsafe { ptr::read_unaligned(raw.add(6).cast::<u16>()) };
            // SAFETY: `draining_slab_blk` @16.
            let draining = unsafe { ptr::read_unaligned(raw.add(16).cast::<u32>()) };
            for s in 0..nshards {
                // SAFETY: `slab_tail[s]` @24+4s, `slab_pages[s]` @56+2s, `pd_tail[s]` @104+4s, `pd_pages[s]` @136+2s.
                let stail = unsafe { ptr::read_unaligned(raw.add(24 + s * 4).cast::<u32>()) };
                // SAFETY: `slab_pages[s]` @56+2s.
                let spages =
                    u32::from(unsafe { ptr::read_unaligned(raw.add(56 + s * 2).cast::<u16>()) });
                // SAFETY: `pd_tail[s]` @104+4s.
                let ptail = unsafe { ptr::read_unaligned(raw.add(104 + s * 4).cast::<u32>()) };
                // SAFETY: `pd_pages[s]` @136+2s.
                let mut pd_pages =
                    u32::from(unsafe { ptr::read_unaligned(raw.add(136 + s * 2).cast::<u16>()) });
                if (dir_flags & SIFT_L0_DIR_PD_PAGES) == 0 && pd_pages > SIFT_PEND_DEL_PAGES_MAX {
                    let mut pages = 0u32;
                    let mut blk = ptail;
                    while blk != INVALID_BLOCK_NUMBER {
                        pages += 1;
                        if pages > u32::from(u16::MAX) {
                            return Err(corrupt_err(format!(
                                "sift: the L0 pending-delete chain through block {blk} loops back on itself"
                            )));
                        }
                        let mut prev = INVALID_BLOCK_NUMBER;
                        let mut eb = SiftErrBuf::zeroed();
                        // SAFETY: reads `prev_blk` under SIFT_HOST_TRY.
                        let st = unsafe { sift_f2d_l0_pd_prev_try(io, blk, &mut prev, &mut eb) };
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &eb));
                        }
                        blk = prev;
                    }
                    pd_pages = pages;
                }
                let mut crows = 0u64;
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: reads `chain_rows` from slab tail under SIFT_HOST_TRY.
                let st = unsafe { sift_f2d_l0_slab_chain_rows_try(io, stail, &mut crows, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                totals.rows += crows;
                totals.pages += spages + pd_pages;
                totals.pd_pages += pd_pages;
            }
            if !follow_draining || draining == INVALID_BLOCK_NUMBER {
                break;
            }
            dirs += 1;
            if dirs > u32::from(u16::MAX) {
                return Err(corrupt_err(format!(
                    "sift: the L0 directory chain through block {anchor} loops back on itself"
                )));
            }
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: reads next draining directory under SIFT_HOST_TRY.
            let st = unsafe { sift_f2d_l0_dir_read_try(io, draining, &mut dir, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: `out` is writable.
        unsafe { *out = totals };
        Ok(())
    })
}

/* ---- 3. uniq/bloom.c ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_uniq_filter_begin`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_uniq_filter_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_filter_begin(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *mut HostMemCtx,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_uniq_filter_begin(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_uniq_filter_begin(
    rel: *mut c_void,
    est_rows: u64,
    cx: *mut HostMemCtx,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: initializes unique bloom builder under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_uniq_filter_begin_try(rel, est_rows, cx, out_ptr, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_uniq_filter_add_cols`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_uniq_filter_add_cols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_filter_add_cols(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: c_int,
    p_3: u32,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_rs_uniq_filter_add_cols(p_0, p_1, p_2, p_3, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_uniq_filter_add_cols(
    b: *mut c_void,
    cols: *const c_void,
    ncols: c_int,
    nrows: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if b.is_null() || nrows == 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: hashes rows into unique bloom filter under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_uniq_filter_add_cols_try(b, cols, ncols, nrows, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// `b` is null or created by `sift_uniq_filter_begin`; `len_out` is nullable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_filter_finish(b: *mut c_void, len_out: *mut u64) -> *mut c_void {
    // SAFETY: finalizes header and returns buffer.
    unsafe { sift_f2d_uniq_filter_finish(b, len_out) }
}
