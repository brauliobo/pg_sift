//! Format 2 inspection & maintenance SQL ops runtime (`sift_f2_inspect_*` and
//! `sift_f2_inspect_ops` callbacks), replacing all orchestration in
//! `src/host_pg/core_f2_inspect_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::inspect_ops::{
    CSecDirEntry, compute_space_f2_blocks, extract_quarantine_info, preagg_section_bytes,
    summarize_free_classes, tally_l0_backlog,
};
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;

use super::CSiftFsmStats;
use super::CSiftPartTailView;
use super::fsm_check::{
    sift_rs_fsm_effective_high_water, sift_rs_fsm_stats_fast, sift_rs_fsm_tail_blocks_and_slab,
};
use super::mf_io::{ScratchMcxtGuard, free_opt, sift_mf_pg_mcxt_switch};
use super::mf_rt_aux::read_parts_vec;
use super::mf_rt_read::{StructReadGuard, open_walk_from_read, walk_entries_inner};
use super::mf_rt_tail::part_tail_read_captured_inner;
use super::pg_io::{
    pg_call_res, pg_check_interrupts, sift_f2_pg_col_meta_read_try, sift_f2_pg_rel_is_derived,
};
use crate::f2::manifest::fsm_quarantine::sift_rs_fsm_shrink_block;
use crate::guard::{host_try, opt_slice, opt_slice_mut};

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_API_COL;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_API_PROJ;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_API_SCOPE;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_API_TABLE;

pub(crate) const DUE_NONE: u32 = 0;
pub(crate) const DUE_SLAB_FLUSH: u32 = 1;
pub(crate) const DUE_PEND_DEL: u32 = 2;
pub(crate) const DUE_COL_DELTA_FOLD: u32 = 3;
pub(crate) const DUE_L0_COMPACT: u32 = 4;
pub(crate) const DUE_DEAD_REWRITE: u32 = 5;
pub(crate) const DUE_PEND_DEL_SHORT: u32 = 6;
pub(crate) const DUE_SCOPE_REFRESH: u32 = 7;
pub(crate) const DUE_SPLIT: u32 = 8;
pub(crate) const DUE_MERGE: u32 = 9;
pub(crate) const DUE_TAIL_SHRINK: u32 = 10;

#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_PEND_DEL_FOLD_PAGES;
pub(crate) const SIFT_PARTENTRY_SPLITTING: u32 = 1 << 1;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_MSTEP_BUSY;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_MSTEP_DONE;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_SCOPEREF_ACTIVE;
const MAX_BLOCK_NUMBER: u64 = 0xFFFF_FFFE;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Counts {
    pub parts: i64,
    pub slabs: i64,
    pub partitions: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2Free {
    pub reusable_blocks: u64,
    pub reusable_extents: u64,
    pub quarantine_blocks: u64,
    pub struct_pending_blocks: u64,
    pub quarantine_extents: u64,
    pub meta_free_blocks: u64,
    pub tail_blocks: u64,
    pub largest_extent: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMetaPeek {
    pub status: u32,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub magic: u32,
    pub used: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftApiRel {
    pub rel: *mut c_void,
    pub am: u32,
    pub peek: CSiftMetaPeek,
    pub inspect: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftApiSpace {
    pub relation_blocks: i64,
    pub high_water: i64,
    pub used_blocks: i64,
    pub free_blocks: i64,
    pub reusable_blocks: i64,
    pub tail_blocks: i64,
    pub pending_blocks: i64,
    pub struct_pending_blocks: i64,
    pub free_extents: i64,
    pub largest_free_extent: i64,
    pub has_largest: bool,
    pub parts: i32,
    pub rows: i64,
    pub dead_rows: i64,
    pub bytes: i64,
    pub has_buffered: bool,
    pub buffered_rows: i64,
    pub busy_known: bool,
    pub busy: bool,
    pub last_shrink: i64,
    pub shrink_blocked_by: *const c_char,
    pub has_vblocks: bool,
    pub vblocks_left: i64,
    pub has_dir_summary: bool,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub granules: i64,
    pub maint_failures: u32,
    pub last_maint_at: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintainResult {
    pub busy: bool,
    pub dead_rows: i64,
    pub promoted: i32,
    pub merged: i32,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub step: u32,
    pub shrink_blocked: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF2StatusFill {
    pub data_bytes: i64,
    pub meta_bytes: i64,
    pub scope_bytes: i64,
    pub skip_bytes: i64,
    pub slack_bytes: i64,
    pub used_bytes: i64,
    pub size: i64,
    pub partitions: i32,
    pub slabs: i32,
    pub l0_parts: i32,
    pub l1_parts: i32,
    pub l2_parts: i32,
    pub hot_parts: i32,
    pub cold_parts: i32,
    pub granules: i64,
    pub dirty_rows: i64,
    pub scopes: i16,
    pub due_name: *const c_char,
    pub maint_failures: i32,
    pub last_maint_at: i64,
    pub dirty_granules: i64,
    pub stale_scopes: i16,
    pub struct_pending_blocks: i64,
}

pub type SiftF2PartitionFn = unsafe extern "C" fn(
    rel: *mut c_void,
    entry: *const SiftPartitionEntry,
    tail: *const CSiftPartTailView,
    parts: *const SiftPartDesc,
    nparts: c_int,
    arg: *mut c_void,
) -> bool;

use super::core_f2_leaf::sift_f2_maintenance_busy;
pub(crate) use super::core_f2_wrap_f2i::{
    sift_f2i_pg_col_meta_read_now_try, sift_f2i_pg_compact_due_try, sift_f2i_pg_compact_l0_due_try,
    sift_f2i_pg_derived_parts_try, sift_f2i_pg_derived_space_try, sift_f2i_pg_emit_buffer_try,
    sift_f2i_pg_emit_part_try, sift_f2i_pg_fill_status_row_try, sift_f2i_pg_fold_due_try,
    sift_f2i_pg_horizon_guard_try, sift_f2i_pg_horizon_unguard, sift_f2i_pg_l0_crowded_try,
    sift_f2i_pg_maintain_acl_and_lock_try, sift_f2i_pg_maintain_run_try,
    sift_f2i_pg_maintain_unlock, sift_f2i_pg_part_dirty_remote_try,
    sift_f2i_pg_part_open_inspect_try, sift_f2i_pg_pdel_idx_build_try, sift_f2i_pg_pdel_idx_free,
    sift_f2i_pg_pend_del_pages_try, sift_f2i_pg_pend_read_live_try, sift_f2i_pg_scope_inspect_try,
    sift_f2i_pg_set_busy, sift_f2i_pg_shm_mf_invalidate, sift_f2i_pg_slab_rows_try,
    sift_f2i_pg_space_extras, sift_f2i_pg_visit_cb_try,
};

struct InspectHorizonGuard {
    rel: *mut c_void,
    guarded: bool,
}

impl InspectHorizonGuard {
    fn enter(rel: *mut c_void) -> Result<Self, SiftError> {
        let mut guarded = false;
        host_try(|eb| unsafe { sift_f2i_pg_horizon_guard_try(rel, &mut guarded, eb) })?;
        Ok(Self { rel, guarded })
    }
}

impl Drop for InspectHorizonGuard {
    fn drop(&mut self) {
        unsafe { sift_f2i_pg_horizon_unguard(self.rel, self.guarded) };
    }
}

pub(crate) fn inspect_free_inner(rel: *mut c_void) -> Result<CSiftF2Free, SiftError> {
    let mut st = CSiftFsmStats::default();
    host_try(|eb| unsafe { sift_rs_fsm_stats_fast(rel.cast::<HostRel>(), &mut st, eb) })?;
    let (reusable_blocks, reusable_extents, largest) =
        summarize_free_classes(&st.class_blocks, &st.class_extents);
    Ok(CSiftF2Free {
        reusable_blocks,
        reusable_extents,
        quarantine_blocks: st.quarantine_blocks,
        struct_pending_blocks: st.struct_pending_blocks,
        quarantine_extents: st.quarantine_extents as u64,
        meta_free_blocks: st.meta_free,
        tail_blocks: st.tail_blocks,
        largest_extent: u64::from(largest),
    })
}

pub(crate) unsafe fn sift_f2_inspect_free(rel: *mut c_void) -> CSiftF2Free {
    pg_call_res(rel, || inspect_free_inner(rel))
}

pub(crate) fn col_meta_read(rel: *mut c_void) -> Result<SiftColMetaPageData, SiftError> {
    let mut m = SiftColMetaPageData::default();
    host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut m, eb) })?;
    Ok(m)
}

pub(crate) fn inspect_partitions_with<F>(
    rel: *mut c_void,
    read_lists: bool,
    mut visit: F,
) -> Result<CSiftF2Counts, SiftError>
where
    F: FnMut(&SiftPartitionEntry, &CSiftPartTailView, &[SiftPartDesc]) -> Result<bool, SiftError>,
{
    let mut count = CSiftF2Counts::default();
    let _hg = InspectHorizonGuard::enter(rel)?;
    let scratch = if read_lists {
        let g = ScratchMcxtGuard::enter(c"sift inspect partition")?;
        unsafe { sift_mf_pg_mcxt_switch(g.old) };
        Some(g)
    } else {
        None
    };
    let read = StructReadGuard::begin(rel)?;
    let walk = open_walk_from_read(rel, read.as_ref())?;
    struct WalkDrop(*mut SiftPartitionEntry);
    impl Drop for WalkDrop {
        fn drop(&mut self) {
            unsafe { free_opt(self.0) };
        }
    }
    let _wd = WalkDrop(walk.inl);
    count.partitions = walk.npartitions as c_int;
    let _ = walk_entries_inner(&walk, |e| {
        pg_check_interrupts()?;
        let mut tail = CSiftPartTailView::none(false);
        part_tail_read_captured_inner(rel, e, walk.version, &mut tail)?;
        count.parts += i64::from(e.nparts);
        count.slabs += i64::from(tail.l0_head != INVALID_BLOCK_NUMBER);
        if !read_lists {
            return Ok(false);
        }
        let Some(sc) = scratch.as_ref() else {
            return Ok(false);
        };
        let prev = unsafe { sift_mf_pg_mcxt_switch(sc.cx) };
        let res = (|| {
            let parts = read_parts_vec(rel, e, None, None, None, None)?.unwrap_or_default();
            visit(e, &tail, &parts)
        })();
        unsafe { sift_mf_pg_mcxt_switch(prev) };
        sc.reset();
        let more = res?;
        Ok(!more)
    })?;
    Ok(count)
}

pub(crate) unsafe fn sift_f2_inspect_partitions(
    rel: *mut c_void,
    read_lists: bool,
    visit: Option<SiftF2PartitionFn>,
    arg: *mut c_void,
) -> CSiftF2Counts {
    pg_call_res(rel, || {
        inspect_partitions_with(rel, read_lists, |e, tail, parts| {
            let Some(cb) = visit else {
                return Ok(true);
            };
            let mut more = false;
            host_try(|eb| unsafe {
                sift_f2i_pg_visit_cb_try(
                    cb,
                    rel,
                    e,
                    tail,
                    parts.as_ptr(),
                    parts.len() as c_int,
                    arg,
                    &mut more,
                    eb,
                )
            })?;
            Ok(more)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_l0_backlog_due(rel: *mut c_void) -> bool {
    pg_call_res(rel, || {
        let mut due = false;
        let _ = inspect_partitions_with(rel, true, |_e, _tail, parts| {
            let (l0_count, l0_bytes, settled) = tally_l0_backlog(parts);
            if l0_count > 0 {
                let mut is_due = false;
                host_try(|eb| unsafe {
                    sift_f2i_pg_compact_l0_due_try(l0_count, l0_bytes, settled, &mut is_due, eb)
                })?;
                if is_due {
                    due = true;
                    return Ok(false);
                }
            }
            Ok(true)
        })?;
        Ok(due)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_quarantine_info(
    index: *mut c_void,
    sqlerrcode: *mut c_int,
    reason: *mut c_char,
    reason_len: usize,
) -> bool {
    pg_call_res(index, || {
        let mut m = SiftColMetaPageData::default();
        let mut ok = false;
        host_try(|eb| unsafe { sift_f2i_pg_col_meta_read_now_try(index, &mut m, &mut ok, eb) })?;
        if !ok {
            return Ok(false);
        }
        let Some((code, msg)) =
            extract_quarantine_info(m.state_flags, m.maint_errcode, &m.maint_errmsg)
        else {
            return Ok(false);
        };
        if !sqlerrcode.is_null() {
            unsafe { *sqlerrcode = code };
        }
        if reason_len > 0 && !reason.is_null() {
            let dst = unsafe { opt_slice_mut(reason.cast::<u8>(), reason_len) };
            if !dst.is_empty() {
                let n = msg.len().min(dst.len() - 1);
                dst[..n].copy_from_slice(&msg[..n]);
                dst[n] = 0;
            }
        }
        Ok(true)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_preagg_bytes(secs: *const CSecDirEntry, nsec: i32) -> u64 {
    let slice = unsafe { opt_slice(secs, nsec.max(0) as usize) };
    preagg_section_bytes(slice)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_space(r: *const CSiftApiRel, s: *mut CSiftApiSpace) {
    let rel_info = unsafe { &*r };
    let rel = rel_info.rel;
    pg_call_res(rel, || {
        let sp = unsafe { &mut *s };
        let derived = rel_info.am >= SIFT_API_PROJ && rel_info.am <= SIFT_API_SCOPE;
        let _hg = if derived {
            Some(InspectHorizonGuard::enter(rel)?)
        } else {
            None
        };
        let meta = col_meta_read(rel)?;
        let st = inspect_free_inner(rel)?;
        let rel_blks = sp.relation_blocks as u32;
        sp.has_largest = true;
        sp.reusable_blocks = st.reusable_blocks as i64;
        sp.largest_free_extent = st.largest_extent as i64;
        sp.struct_pending_blocks = st.struct_pending_blocks as i64;
        let mut tail_blks = 0u64;
        host_try(|eb| unsafe {
            sift_rs_fsm_tail_blocks_and_slab(
                rel.cast::<HostRel>(),
                meta.high_water,
                rel_blks,
                ptr::null_mut(),
                &mut tail_blks,
                eb,
            )
        })?;
        sp.tail_blocks = tail_blks as i64;
        let mut eff_hw = meta.high_water;
        if meta.high_water > rel_blks {
            host_try(|eb| unsafe {
                sift_rs_fsm_effective_high_water(
                    rel.cast::<HostRel>(),
                    meta.high_water,
                    rel_blks,
                    &mut eff_hw,
                    eb,
                )
            })?;
        }
        sp.high_water = i64::from(eff_hw);
        let mut cow_dead = 0u64;
        if derived {
            let mut nparts = 0i32;
            host_try(|eb| unsafe {
                sift_f2i_pg_derived_space_try(
                    rel,
                    &meta,
                    rel_info.am == SIFT_API_SCOPE,
                    &mut nparts,
                    &mut cow_dead,
                    eb,
                )
            })?;
            sp.parts = nparts;
        } else {
            let cnt = inspect_partitions_with(rel, false, |_, _, _| Ok(true))?;
            sp.parts = cnt.parts as i32;
        }
        let (fe, pb, fb, ub) = compute_space_f2_blocks(
            st.reusable_blocks,
            st.reusable_extents,
            st.quarantine_blocks,
            st.quarantine_extents,
            st.struct_pending_blocks,
            sp.high_water as u32,
            rel_blks,
            cow_dead,
        );
        sp.free_extents = fe;
        sp.pending_blocks = pb;
        sp.free_blocks = fb;
        sp.used_blocks = ub;
        drop(_hg);
        sp.rows = meta.total_rows as i64;
        sp.dead_rows = meta.total_dead as i64;
        sp.bytes = meta.total_bytes as i64;
        sp.last_shrink = meta.last_shrink_at;
        let mut sb: c_int = 0;
        host_try(|eb| unsafe { sift_rs_fsm_shrink_block(rel, meta.shrink_blocked, &mut sb, eb) })?;
        let mut sb_str = ptr::null();
        let mut cursor = 0u64;
        unsafe { sift_f2i_pg_space_extras(rel, sb as u16, &mut sb_str, &mut cursor) };
        sp.shrink_blocked_by = sb_str;
        if rel_info.am == SIFT_API_TABLE {
            let used = meta.next_vblock.min(cursor);
            sp.has_vblocks = true;
            sp.vblocks_left = MAX_BLOCK_NUMBER as i64 - used.min(MAX_BLOCK_NUMBER) as i64;
        }
        let busy = unsafe { sift_f2_maintenance_busy(rel) };
        unsafe { sift_f2i_pg_set_busy(s, busy) };
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_parts(row: *mut c_void, rel: *mut c_void) {
    pg_call_res(rel, || {
        if unsafe { sift_f2_pg_rel_is_derived(rel) } {
            let _hg = InspectHorizonGuard::enter(rel)?;
            let meta = col_meta_read(rel)?;
            host_try(|eb| unsafe { sift_f2i_pg_derived_parts_try(rel, &meta, row, eb) })?;
        } else {
            let _ = inspect_partitions_with(rel, true, |e, tail, parts| {
                for p in parts {
                    host_try(|eb| unsafe {
                        sift_f2i_pg_emit_part_try(rel, e.part_id, p, row, eb)
                    })?;
                }
                if tail.l0_head != INVALID_BLOCK_NUMBER {
                    host_try(|eb| unsafe { sift_f2i_pg_emit_buffer_try(e.part_id, row, eb) })?;
                }
                Ok(true)
            })?;
        }
        Ok(())
    });
}
