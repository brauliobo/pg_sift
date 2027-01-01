//! The space map for PostgreSQL callers: an error of these functions is an error of PostgreSQL.

use super::alloc::meta_has_spare;
use super::check::{
    sift_rs_fsm_effective_high_water, sift_rs_fsm_is_meta_block, sift_rs_fsm_meta_short_below,
    sift_rs_fsm_meta_used_from, sift_rs_fsm_reusable_blocks, sift_rs_fsm_slab_rehome_start, sift_rs_fsm_tail_coarse,
    stats_fast, tail_blocks_and_slab,
};
use super::rehome_coalesce::{move_meta_below, rehome_lists, slab_room_below};
use super::release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_alloc_meta, sift_rs_uncommitted_guard_track_blocks,
    sift_rs_uncommitted_guard_track_extents, sift_rs_uncommitted_guard_transfer,
};
use super::shrink::{CSiftTailShrinkResult, suffix_blocks, tail_pending_meta_blocks, tail_shrink};
use crate::f2::manifest::fsm_quarantine::{
    CSiftFsmQuarantinePeek, quarantine_peek, reclaim_blocker, shrink_block, tail_blocker,
};
use crate::f2::manifest::pg_io::pg_call_res;
use crate::f2::manifest::{CSiftExtent, CSiftFsmStats, CSiftTailCoarse};
use core::ffi::{CStr, c_char, c_int};
use sift_abi::HostRel;
use sift_pg_base::pg::frame::global as pg_global;

pub unsafe extern "C" fn sift_fsm_quarantine_peek(rel: &HostRel) -> CSiftFsmQuarantinePeek {
    pg_call_res(rel.as_ptr(), || quarantine_peek(rel))
}
pub unsafe extern "C" fn sift_fsm_reclaim_blocker(rel: &HostRel, peek: &CSiftFsmQuarantinePeek) -> *const c_char {
    pg_call_res(rel.as_ptr(), || reclaim_blocker(rel, peek).map(CStr::as_ptr))
}
pub unsafe extern "C" fn sift_fsm_tail_blocker(rel: &HostRel) -> c_int {
    pg_call_res(rel.as_ptr(), || tail_blocker(rel))
}
pub unsafe extern "C" fn sift_fsm_shrink_block(rel: &HostRel, noted: u16) -> c_int {
    pg_call_res(rel.as_ptr(), || shrink_block(rel, noted))
}
pub unsafe extern "C" fn sift_uncommitted_guard_alloc_meta(
    g: *mut CSiftUncommittedGuard,
    rel: *mut sift_abi::HostRel,
) -> u32 {
    let (guard, rel_ref) = unsafe { (g.as_mut(), &*rel) };
    pg_call_res(rel, || sift_rs_uncommitted_guard_alloc_meta(guard, rel_ref))
}
pub unsafe extern "C" fn sift_uncommitted_guard_track_extents(
    g: *mut CSiftUncommittedGuard,
    ext: *const CSiftExtent,
    n: c_int,
) {
    unsafe {
        let (guard, sl) = (g.as_mut(), sift_pg_base::guard::opt_slice(ext, n.max(0) as usize));
        pg_global::result(|| sift_rs_uncommitted_guard_track_extents(guard, sl));
    }
}
pub unsafe extern "C" fn sift_uncommitted_guard_track_blocks(
    g: *mut CSiftUncommittedGuard,
    blks: *const u32,
    n: c_int,
) {
    unsafe {
        let (guard, sl) = (g.as_mut(), sift_pg_base::guard::opt_slice(blks, n.max(0) as usize));
        pg_global::result(|| sift_rs_uncommitted_guard_track_blocks(guard, sl));
    }
}
pub unsafe fn sift_uncommitted_guard_transfer(dst: *mut CSiftUncommittedGuard, src: *mut CSiftUncommittedGuard) {
    unsafe {
        let (d, s) = (dst.as_mut(), src.as_mut());
        pg_global::result(|| sift_rs_uncommitted_guard_transfer(d, s));
    }
}
pub unsafe fn sift_fsm_move_meta_below(rel: &HostRel, cut: u32, pages: u32) -> bool {
    pg_call_res(rel.as_ptr(), || move_meta_below(rel, cut, pages))
}
pub unsafe fn sift_fsm_slab_room_below(rel: &HostRel, from: u32) -> bool {
    pg_call_res(rel.as_ptr(), || slab_room_below(rel, from))
}
pub unsafe fn sift_fsm_rehome_lists(rel: &HostRel, from: u32) -> u32 {
    pg_call_res(rel.as_ptr(), || rehome_lists(rel, from))
}
pub unsafe extern "C" fn sift_fsm_tail_coarse(rel: &HostRel, hw: u32, nblocks: u32) -> CSiftTailCoarse {
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_tail_coarse(rel, hw, nblocks))
}
pub unsafe extern "C" fn sift_fsm_suffix_blocks(rel: &HostRel, nblocks: u32, matured: &mut u64) -> u64 {
    let (blocks, out) = pg_call_res(rel.as_ptr(), || suffix_blocks(rel, nblocks));
    *matured = out;
    blocks
}
pub unsafe extern "C" fn sift_fsm_tail_pending_meta_blocks(rel: &HostRel, end: u32) -> u64 {
    pg_call_res(rel.as_ptr(), || tail_pending_meta_blocks(rel, end))
}
pub unsafe fn sift_fsm_tail_shrink(rel: &HostRel, relocated: bool) -> CSiftTailShrinkResult {
    pg_call_res(rel.as_ptr(), || tail_shrink(rel, relocated))
}
pub unsafe fn sift_fsm_is_meta_block(rel: &HostRel, blk: u32) -> bool {
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_is_meta_block(rel, blk))
}
pub unsafe fn sift_fsm_slab_rehome_start(rel: &HostRel, end: u32) -> u32 {
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_slab_rehome_start(rel, end))
}
pub unsafe fn sift_fsm_meta_used_from(rel: &HostRel, from: u32) -> u32 {
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_meta_used_from(rel, from))
}
pub unsafe fn sift_fsm_meta_short_below(rel: &HostRel, from: u32, for_move: bool) -> u32 {
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_meta_short_below(rel, from, for_move))
}
pub fn sift_fsm_meta_has_spare(rel: &HostRel) -> bool {
    pg_call_res(rel.as_ptr(), || meta_has_spare(rel))
}
pub unsafe fn sift_fsm_stats_fast(rel: &HostRel) -> CSiftFsmStats {
    pg_call_res(rel.as_ptr(), || stats_fast(rel))
}
pub unsafe extern "C" fn sift_fsm_tail_blocks_fast(rel: &HostRel, hw: u32, nblocks: u32) -> u64 {
    pg_call_res(rel.as_ptr(), || tail_blocks_and_slab(rel, hw, nblocks)).0
}
pub unsafe fn sift_fsm_effective_high_water(rel: &HostRel, hw: u32, nblocks: u32) -> u32 {
    if hw <= nblocks {
        return hw;
    }
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_effective_high_water(rel, hw, nblocks))
}
pub unsafe fn sift_fsm_reusable_blocks(rel: &HostRel) -> u64 {
    pg_call_res(rel.as_ptr(), || sift_rs_fsm_reusable_blocks(rel))
}
