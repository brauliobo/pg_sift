use crate::f2::manifest::fsm::check::{
    sift_rs_fsm_effective_high_water, sift_rs_fsm_is_meta_block, sift_rs_fsm_meta_short_below,
    sift_rs_fsm_meta_used_from, sift_rs_fsm_reusable_blocks, sift_rs_fsm_slab_rehome_start,
    sift_rs_fsm_stats_fast, sift_rs_fsm_tail_blocks_and_slab, sift_rs_fsm_tail_coarse,
};
use crate::f2::manifest::fsm::rehome_coalesce::{
    sift_rs_fsm_move_meta_below, sift_rs_fsm_rehome_list_page, sift_rs_fsm_rehome_lists,
    sift_rs_fsm_slab_room_below,
};
use crate::f2::manifest::fsm::release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_alloc_meta,
    sift_rs_uncommitted_guard_track_blocks, sift_rs_uncommitted_guard_track_extents,
    sift_rs_uncommitted_guard_transfer,
};
use crate::f2::manifest::fsm::shrink::{
    CSiftTailShrinkResult, sift_rs_fsm_suffix_blocks, sift_rs_fsm_tail_pending_meta_blocks,
    sift_rs_fsm_tail_shrink,
};
use crate::f2::manifest::fsm_quarantine::{
    CSiftFsmQuarantinePeek, sift_rs_fsm_quarantine_peek, sift_rs_fsm_reclaim_blocker,
    sift_rs_fsm_shrink_block, sift_rs_fsm_tail_blocker,
};
use crate::f2::manifest::pg_io::CFsmCtx;
use crate::f2::manifest::{CSiftExtent, CSiftFsmStats, CSiftTailCoarse};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_rs_call;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_quarantine_peek(
    rel: *mut sift_abi::HostRel,
) -> CSiftFsmQuarantinePeek {
    let mut p = CSiftFsmQuarantinePeek::default();
    unsafe { pg_result(rel, || sift_rs_fsm_quarantine_peek(rel, &mut p)) };
    p
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_reclaim_blocker(
    rel: *mut sift_abi::HostRel,
    p: *const CSiftFsmQuarantinePeek,
) -> *const c_char {
    let mut s = c"none".as_ptr();
    unsafe { pg_result(rel, || sift_rs_fsm_reclaim_blocker(rel, p, &mut s)) };
    s
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_blocker(rel: *mut sift_abi::HostRel) -> c_int {
    let mut b: c_int = 0;
    unsafe { pg_result(rel, || sift_rs_fsm_tail_blocker(rel, &mut b)) };
    b
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_shrink_block(
    rel: *mut sift_abi::HostRel,
    shrink_blocked: u16,
) -> c_int {
    let mut b: c_int = 0;
    unsafe {
        pg_result(rel, || {
            sift_rs_fsm_shrink_block(rel, shrink_blocked, &mut b)
        })
    };
    b
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_alloc_meta(
    g: *mut CSiftUncommittedGuard,
    rel: *mut sift_abi::HostRel,
) -> u32 {
    let mut b = INVALID_BLOCK_NUMBER;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_uncommitted_guard_alloc_meta(g, rel, &mut b)
        })
    };
    b
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_track_extents(
    g: *mut CSiftUncommittedGuard,
    ext: *const CSiftExtent,
    n: c_int,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_uncommitted_guard_track_extents(g, ext, n)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uncommitted_guard_track_blocks(
    g: *mut CSiftUncommittedGuard,
    blks: *const u32,
    n: c_int,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_uncommitted_guard_track_blocks(g, blks, n)
        })
    };
}
pub unsafe fn sift_uncommitted_guard_transfer(
    dst: *mut CSiftUncommittedGuard,
    src: *mut CSiftUncommittedGuard,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_uncommitted_guard_transfer(dst, src)
        })
    };
}
pub unsafe fn sift_fsm_move_meta_below(rel: *mut sift_abi::HostRel, cut: u32, pages: u32) -> bool {
    let mut ok = false;
    unsafe {
        pg_result(rel, || {
            sift_rs_fsm_move_meta_below(rel, cut, pages, &mut ok)
        })
    };
    ok
}
pub unsafe fn sift_fsm_slab_room_below(rel: *mut sift_abi::HostRel, from: u32) -> bool {
    let mut ok = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_fsm_slab_room_below(rel, from, &mut ok))
    };
    ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_rehome_list_page(
    c: *mut c_void,
    cls: c_int,
    prev: u32,
    blk: u32,
) -> u32 {
    unsafe {
        let mut out = blk;
        let rel = (*c.cast::<CFsmCtx>()).rel;
        pg_result(rel, || {
            sift_rs_fsm_rehome_list_page(c, cls, prev, blk, &mut out)
        });
        out
    }
}
pub unsafe fn sift_fsm_rehome_lists(rel: *mut sift_abi::HostRel, from: u32) -> u32 {
    let mut m = 0u32;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_fsm_rehome_lists(rel, from, &mut m))
    };
    m
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_coarse(
    rel: *mut sift_abi::HostRel,
    hw: u32,
    nblocks: u32,
) -> CSiftTailCoarse {
    let mut c = CSiftTailCoarse::default();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_tail_coarse(rel, hw, nblocks, &mut c, eb)
        })
    };
    c
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_suffix_blocks(
    rel: *mut sift_abi::HostRel,
    nblocks: u32,
    matured: *mut u64,
) -> u64 {
    let mut b = 0u64;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_fsm_suffix_blocks(rel, nblocks, matured, &mut b)
        })
    };
    b
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_pending_meta_blocks(
    rel: *mut sift_abi::HostRel,
    end: u32,
) -> u64 {
    let mut b = 0u64;
    unsafe {
        pg_result(rel, || {
            sift_rs_fsm_tail_pending_meta_blocks(rel, end, &mut b)
        })
    };
    b
}
pub unsafe fn sift_fsm_tail_shrink(
    rel: *mut sift_abi::HostRel,
    relocated: bool,
) -> CSiftTailShrinkResult {
    let mut r = CSiftTailShrinkResult::default();
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || sift_rs_fsm_tail_shrink(rel, relocated, &mut r))
    };
    r
}
pub unsafe fn sift_fsm_is_meta_block(rel: *mut sift_abi::HostRel, blk: u32) -> bool {
    let mut out = false;
    unsafe { pg_rs_call(rel, |eb| sift_rs_fsm_is_meta_block(rel, blk, &mut out, eb)) };
    out
}
pub unsafe fn sift_fsm_slab_rehome_start(rel: *mut sift_abi::HostRel, end: u32) -> u32 {
    let mut out = INVALID_BLOCK_NUMBER;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_slab_rehome_start(rel, end, &mut out, eb)
        })
    };
    out
}
pub unsafe fn sift_fsm_meta_used_from(rel: *mut sift_abi::HostRel, from: u32) -> u32 {
    let mut out = 0u32;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_meta_used_from(rel, from, &mut out, eb)
        })
    };
    out
}
pub unsafe fn sift_fsm_meta_short_below(
    rel: *mut sift_abi::HostRel,
    from: u32,
    for_move: bool,
) -> u32 {
    let mut out = 0u32;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_meta_short_below(rel, from, for_move, &mut out, eb)
        })
    };
    out
}
pub unsafe extern "C" fn sift_fsm_stats_fast(rel: *mut sift_abi::HostRel) -> CSiftFsmStats {
    let mut st = CSiftFsmStats::default();
    unsafe { sift_pg_base::pg::frame::pg_result(rel, || sift_rs_fsm_stats_fast(rel, &mut st)) };
    st
}
pub(crate) unsafe fn sift_fsm_tail_blocks_and_slab(
    rel: *mut sift_abi::HostRel,
    hw: u32,
    nblocks: u32,
    has_end_slab: *mut bool,
) -> u64 {
    let mut out = 0u64;
    unsafe {
        pg_result(rel, || {
            sift_rs_fsm_tail_blocks_and_slab(rel, hw, nblocks, has_end_slab, &mut out)
        })
    };
    out
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_tail_blocks_fast(
    rel: *mut sift_abi::HostRel,
    hw: u32,
    nblocks: u32,
) -> u64 {
    unsafe { sift_fsm_tail_blocks_and_slab(rel, hw, nblocks, ptr::null_mut()) }
}
pub unsafe fn sift_fsm_effective_high_water(
    rel: *mut sift_abi::HostRel,
    hw: u32,
    nblocks: u32,
) -> u32 {
    if hw <= nblocks {
        return hw;
    }
    let mut out = hw;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_fsm_effective_high_water(rel, hw, nblocks, &mut out, eb)
        })
    };
    out
}
pub unsafe extern "C" fn sift_fsm_reusable_blocks(rel: *mut sift_abi::HostRel) -> u64 {
    let mut out = 0u64;
    unsafe { pg_rs_call(rel, |eb| sift_rs_fsm_reusable_blocks(rel, &mut out, eb)) };
    out
}
