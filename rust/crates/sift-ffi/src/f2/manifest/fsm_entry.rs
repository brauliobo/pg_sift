//! Direct C-ABI entrypoints for `core/f2/fsm/{fsm,int,release_guard}.h` via `pg_rs_call`,
//! eliminating 33 `SIFT_RS_CALL` trampolines from `src/host_pg/core_f2_fsm_ext_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2::manifest::fsm_check::{
    sift_rs_fsm_effective_high_water, sift_rs_fsm_is_meta_block, sift_rs_fsm_meta_short_below,
    sift_rs_fsm_meta_used_from, sift_rs_fsm_reusable_blocks, sift_rs_fsm_slab_rehome_start,
    sift_rs_fsm_stats_fast, sift_rs_fsm_tail_blocks_and_slab, sift_rs_fsm_tail_coarse,
};
use crate::f2::manifest::fsm_quarantine::{
    CSiftFsmQuarantinePeek, sift_rs_fsm_quarantine_peek, sift_rs_fsm_reclaim_blocker,
    sift_rs_fsm_shrink_block, sift_rs_fsm_tail_blocker,
};
use crate::f2::manifest::fsm_rehome_coalesce::{
    sift_rs_fsm_move_meta_below, sift_rs_fsm_rehome_list_page, sift_rs_fsm_rehome_lists,
    sift_rs_fsm_slab_room_below,
};
use crate::f2::manifest::fsm_release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_alloc_meta,
    sift_rs_uncommitted_guard_track_blocks, sift_rs_uncommitted_guard_track_extents,
    sift_rs_uncommitted_guard_transfer,
};
use crate::f2::manifest::fsm_shrink::{
    CSiftTailShrinkResult, sift_rs_fsm_suffix_blocks, sift_rs_fsm_tail_pending_meta_blocks,
    sift_rs_fsm_tail_shrink,
};
use crate::f2::manifest::pg_io::CFsmCtx;
use crate::f2::manifest::{CSiftExtent, CSiftFsmStats, CSiftTailCoarse};
use crate::r3_core_ffi::pg_rs_call;

/// Direct C-ABI export replacing `sift_fsm_quarantine_peek`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_quarantine_peek(rel: *mut c_void) -> CSiftFsmQuarantinePeek {
    let mut p = CSiftFsmQuarantinePeek::default();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_fsm_quarantine_peek(rel, &mut p, eb)) };
    p
}

/// Direct C-ABI export replacing `sift_fsm_reclaim_blocker`.
///
/// # Safety
/// `rel` and `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reclaim_blocker(
    rel: *mut c_void,
    p: *const CSiftFsmQuarantinePeek,
) -> *const c_char {
    let mut s = c"none".as_ptr();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_fsm_reclaim_blocker(rel, p, &mut s, eb)) };
    s
}

/// Direct C-ABI export replacing `sift_fsm_tail_blocker`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_blocker(rel: *mut c_void) -> c_int {
    let mut b: c_int = 0;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_fsm_tail_blocker(rel, &mut b, eb)) };
    b
}

/// Direct C-ABI export replacing `sift_fsm_shrink_block`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_shrink_block(rel: *mut c_void, shrink_blocked: u16) -> c_int {
    let mut b: c_int = 0;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_shrink_block(rel, shrink_blocked, &mut b, eb)
        })
    };
    b
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_alloc_meta`.
///
/// # Safety
/// `g` and `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_alloc_meta(
    g: *mut CSiftUncommittedGuard,
    rel: *mut c_void,
) -> u32 {
    let mut b = INVALID_BLOCK_NUMBER;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_uncommitted_guard_alloc_meta(g, rel, &mut b, eb)
        })
    };
    b
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_track_extents`.
///
/// # Safety
/// `g` and `ext` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_track_extents(
    g: *mut CSiftUncommittedGuard,
    ext: *const CSiftExtent,
    n: c_int,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_uncommitted_guard_track_extents(g, ext, n, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_track_blocks`.
///
/// # Safety
/// `g` and `blks` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_track_blocks(
    g: *mut CSiftUncommittedGuard,
    blks: *const u32,
    n: c_int,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_uncommitted_guard_track_blocks(g, blks, n, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_uncommitted_guard_transfer`.
///
/// # Safety
/// `dst` and `src` must be valid.
pub(crate) unsafe fn sift_uncommitted_guard_transfer(
    dst: *mut CSiftUncommittedGuard,
    src: *mut CSiftUncommittedGuard,
) {
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_uncommitted_guard_transfer(dst, src, eb)
        })
    };
}

/// Direct C-ABI export replacing `sift_fsm_move_meta_below`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_move_meta_below(rel: *mut c_void, cut: u32, pages: u32) -> bool {
    let mut ok = false;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_move_meta_below(rel, cut, pages, &mut ok, eb)
        })
    };
    ok
}

/// Direct C-ABI export replacing `sift_fsm_slab_room_below`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_slab_room_below(rel: *mut c_void, from: u32) -> bool {
    let mut ok = false;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_slab_room_below(rel, from, &mut ok, eb)
        })
    };
    ok
}

/// Direct C-ABI export replacing `sift_fsm_rehome_list_page`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_rehome_list_page(
    c: *mut c_void,
    cls: c_int,
    prev: u32,
    blk: u32,
) -> u32 {
    let mut out = blk;
    // SAFETY: `c` is a valid `FsmCtx`.
    let rel = unsafe { (*c.cast::<CFsmCtx>()).rel };
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_rehome_list_page(c, cls, prev, blk, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_fsm_rehome_lists`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_rehome_lists(rel: *mut c_void, from: u32) -> u32 {
    let mut m = 0u32;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_fsm_rehome_lists(rel, from, &mut m, eb)) };
    m
}

/// Direct C-ABI export replacing `sift_fsm_tail_coarse`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_coarse(
    rel: *mut c_void,
    hw: u32,
    nblocks: u32,
) -> CSiftTailCoarse {
    let mut c = CSiftTailCoarse::default();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_tail_coarse(rel.cast::<HostRel>(), hw, nblocks, &mut c, eb)
        })
    };
    c
}

/// Direct C-ABI export replacing `sift_fsm_suffix_blocks`.
///
/// # Safety
/// `rel` and `matured` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_suffix_blocks(
    rel: *mut c_void,
    nblocks: u32,
    matured: *mut u64,
) -> u64 {
    let mut b = 0u64;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_suffix_blocks(rel, nblocks, matured, &mut b, eb)
        })
    };
    b
}

/// Direct C-ABI export replacing `sift_fsm_tail_pending_meta_blocks`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_pending_meta_blocks(rel: *mut c_void, end: u32) -> u64 {
    let mut b = 0u64;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_tail_pending_meta_blocks(rel, end, &mut b, eb)
        })
    };
    b
}

/// Direct C-ABI export replacing `sift_fsm_tail_shrink`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_tail_shrink(
    rel: *mut c_void,
    relocated: bool,
) -> CSiftTailShrinkResult {
    let mut r = CSiftTailShrinkResult::default();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_tail_shrink(rel, relocated, &mut r, eb)
        })
    };
    r
}

/// Direct C-ABI export replacing `sift_fsm_is_meta_block`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_is_meta_block(rel: *mut c_void, blk: u32) -> bool {
    let mut out = false;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_is_meta_block(rel.cast::<HostRel>(), blk, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_fsm_slab_rehome_start`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_slab_rehome_start(rel: *mut c_void, end: u32) -> u32 {
    let mut out = INVALID_BLOCK_NUMBER;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_slab_rehome_start(rel.cast::<HostRel>(), end, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_fsm_meta_used_from`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_meta_used_from(rel: *mut c_void, from: u32) -> u32 {
    let mut out = 0u32;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_meta_used_from(rel.cast::<HostRel>(), from, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_fsm_meta_short_below`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_meta_short_below(rel: *mut c_void, from: u32, for_move: bool) -> u32 {
    let mut out = 0u32;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_meta_short_below(rel.cast::<HostRel>(), from, for_move, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_fsm_stats_fast`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe extern "C" fn sift_fsm_stats_fast(rel: *mut c_void) -> CSiftFsmStats {
    let mut st = CSiftFsmStats::default();
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_stats_fast(rel.cast::<HostRel>(), &mut st, eb)
        })
    };
    st
}

/// Direct C-ABI export replacing `sift_fsm_tail_blocks_and_slab`.
///
/// # Safety
/// `rel` and optional `has_end_slab` must be valid.
pub(crate) unsafe fn sift_fsm_tail_blocks_and_slab(
    rel: *mut c_void,
    hw: u32,
    nblocks: u32,
    has_end_slab: *mut bool,
) -> u64 {
    let mut out = 0u64;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_tail_blocks_and_slab(
                rel.cast::<HostRel>(),
                hw,
                nblocks,
                has_end_slab,
                &mut out,
                eb,
            )
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_fsm_tail_blocks_fast`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_blocks_fast(rel: *mut c_void, hw: u32, nblocks: u32) -> u64 {
    // SAFETY: forwards with null `has_end_slab`.
    unsafe { sift_fsm_tail_blocks_and_slab(rel, hw, nblocks, ptr::null_mut()) }
}

/// Direct C-ABI export replacing `sift_fsm_effective_high_water`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe fn sift_fsm_effective_high_water(rel: *mut c_void, hw: u32, nblocks: u32) -> u32 {
    if hw <= nblocks {
        return hw;
    }
    let mut out = hw;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_effective_high_water(rel.cast::<HostRel>(), hw, nblocks, &mut out, eb)
        })
    };
    out
}

/// Direct C-ABI export replacing `sift_fsm_reusable_blocks`.
///
/// # Safety
/// `rel` must be valid.
pub(crate) unsafe extern "C" fn sift_fsm_reusable_blocks(rel: *mut c_void) -> u64 {
    let mut out = 0u64;
    // SAFETY: delegates through `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_reusable_blocks(rel.cast::<HostRel>(), &mut out, eb)
        })
    };
    out
}
