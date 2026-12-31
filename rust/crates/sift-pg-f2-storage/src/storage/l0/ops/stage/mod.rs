//! What a transaction holds back per relation: new rows by partition, deletes by key, and queued updates.

pub mod api;
pub mod del;
pub mod flush;
pub(crate) mod flush_rows;
mod runs;
pub mod stage_exports;
pub mod updates;

use core::cell::{Cell, RefCell};
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use std::rc::Rc;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::rows::{RowHead, RowKey, Rows};
use sift_f2_l0::staged::{StagedPart, StagedRows};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::rows::{HostRow, new_rows};
use sift_pg_table::types::CTxnStage;

use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::manifest::aux::sift_l0_bounds_widen;
use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use crate::f2::storage::col_delta::srv_stage::{
    sift_cdi_cache_free, sift_cdi_cache_staged_changed, sift_cdi_cache_sub_aborted,
};
use crate::f2::storage::common::{MAX_ALLOC_SIZE, pg_mcxt_delete, scope_alloc, scope_free};
use crate::f2::storage::compact::runner::rust_deps::sift_fsm_note_orphans;
use crate::f2::storage::granule::part::write_abi::FROZEN_XID;
use crate::f2::storage::l0::ops::slab_flush::sift_l0_bounds_from_cells;
use crate::f2::storage::l0::ops::{
    CL0Bounds, CStageBy, CStageDel, SIFT_BOUND_BYTES, SIFT_STAGE_HEAP_REFS, SIZEOF_SIFT_CELL,
    sift_r3_l0_manifest_route_try, sift_r3_l0_mem_release_os, sift_vis_deleted,
};
use crate::f2::storage::l0::rows::{has_wide, has_wide_of};
use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
use crate::f2::storage::l0::uniq::{CRelFileLocator, sift_r3_uniq_rel_locator};
use crate::guard::opt_slice;

pub use crate::f2::storage::l0::ops::pg::stage::{
    sift_r3_stg_alloc_new_try, sift_r3_stg_bulk_when_loading_try, sift_r3_stg_check_ser_conflict_try,
    sift_r3_stg_define_gucs, sift_r3_stg_host_event_try, sift_r3_stg_host_holds_in, sift_r3_stg_note_sub_scan,
    sift_r3_stg_open_rel_for_del_try, sift_r3_stg_pop_active_snap, sift_r3_stg_push_active_snap_try,
    sift_r3_stg_quarantine_skips, sift_r3_stg_rel_close, sift_r3_stg_stage_rel_open_try, sift_r3_stg_update_pool_ptr,
    sift_r3_stg_update_pool_reset, sift_r3_stg_update_pool_set_budget, sift_r3_stg_work_mem_bytes,
};
pub use stage_exports::*;

use self::del::{
    dels_of, sift_r3_stage_del_end_sub, sift_r3_stage_del_index_reset, sift_r3_stage_del_stream,
    sift_stage_del_index_add,
};
use self::flush::{
    bulk_check, sift_r3_stage_conflict_in, sift_r3_stage_del_pages, sift_r3_stage_flush_deletes,
    sift_r3_stage_flush_rows,
};
use self::updates::{sift_r3_stage_drain_updates, sift_r3_stage_queue_update, sift_stage_updates_end_sub};

const SIFT_STAGE_SUB_ABORT: c_int = 3;
const SIFT_STAGE_SUB_COMMIT: c_int = 4;
const SIFT_STAGE_FREE: c_int = 5;

static STAGE_EPOCH: AtomicU64 = AtomicU64::new(0);
static SPEC_LAST_GEN: AtomicU64 = AtomicU64::new(0);

sift_pg_base::pg_backend_local! {
    static STAGES: RefCell<Vec<*mut CTxnStage>> = const { RefCell::new(Vec::new()) };
    static HELD: Rc<Cell<u64>> = Rc::default();
}

pub(crate) unsafe fn rb_alloc_typed<T>(cx: *mut HostMemCtx, count: usize, zero: bool) -> Result<*mut T, SiftError> {
    Ok(unsafe { sift_f2d_alloc_huge(cx, count * size_of::<T>(), zero)? }.cast::<T>())
}

/// The rows a stage holds back.
///
/// # Safety
/// No other borrow of them is live, and the stage outlives this one.
#[inline]
pub(crate) unsafe fn rows_of<'a>(st: *const CTxnStage) -> &'a mut StagedRows {
    unsafe { &mut *(*st).rows.cast::<StagedRows>() }
}

/// The bytes all stages of this process hold back.
pub(crate) fn held_bytes() -> Rc<Cell<u64>> {
    HELD.with(Rc::clone)
}

/// An empty buffer for the rows of a stage; heap references have no columns.
pub(crate) unsafe fn stage_rows(st: *const CTxnStage) -> Result<Rows, SiftError> {
    unsafe {
        if (*st).row_source == SIFT_STAGE_HEAP_REFS {
            new_rows(&CSiftPartSpec::new_zeroed())
        } else {
            new_rows(&(*st).spec)
        }
    }
}

/// Frees rows and gives their memory back to the system.
pub(crate) fn free_parts(parts: Vec<StagedPart>) {
    let bytes = parts.iter().map(|part| part.rows.mem_bytes()).sum();
    drop(parts);
    sift_r3_l0_mem_release_os(bytes);
}

#[inline]
unsafe fn same_bytes_opt(a: *const u8, b: *const u8, n: usize) -> bool {
    if n == 0 || a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    unsafe { opt_slice(a, n) == opt_slice(b, n) }
}

pub(crate) unsafe fn same_part_spec(a: *const CSiftPartSpec, b: *const CSiftPartSpec) -> bool {
    unsafe {
        let (a, b) = (&*a, &*b);
        let nc = a.ncols.max(0) as usize;
        let ns = a.nsort.max(0) as usize;
        let nci = a.ncol_ids.max(0) as usize;
        a.ncols == b.ncols
            && a.nsort == b.nsort
            && a.ncol_ids == b.ncol_ids
            && a.defaults_len == b.defaults_len
            && a.defaults_stamp == b.defaults_stamp
            && a.time_col == b.time_col
            && a.time_cols == b.time_cols
            && same_bytes_opt(a.kinds.cast(), b.kinds.cast(), nc * 4)
            && same_bytes_opt(a.sort_cols.cast(), b.sort_cols.cast(), ns * 2)
            && a.sort_flags[..ns] == b.sort_flags[..ns]
            && same_bytes_opt(a.hints, b.hints, nc)
            && same_bytes_opt(a.scales, b.scales, nc)
            && same_bytes_opt(a.key_leaf.cast(), b.key_leaf.cast(), nc)
            && same_bytes_opt(a.map_key.cast(), b.map_key.cast(), nc)
            && same_bytes_opt(a.parent.cast(), b.parent.cast(), nc * 2)
            && same_bytes_opt(a.col_ids.cast(), b.col_ids.cast(), nci * 16)
            && same_bytes_opt(a.defaults.cast(), b.defaults.cast(), a.defaults_len as usize)
    }
}

#[inline]
pub unsafe fn sift_r3_stg_bulk_budget() -> u64 {
    let wm = unsafe { sift_r3_stg_work_mem_bytes() };
    wm.max(crate::host::sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), 1, 4) as u64)
}

unsafe fn stage_mem(st: *const CTxnStage) -> u64 {
    unsafe {
        let rows = rows_of(st);
        let dels = (*st).capdels.max(0) as usize * size_of::<CStageDel>() + (*st).del_htab_cap as usize * 4;
        (rows.mem_bytes() + rows.index_bytes() + dels) as u64
    }
}

unsafe fn stage_holds(st: *const CTxnStage) -> bool {
    unsafe { !(*st).updates.is_null() || (*st).ndels > 0 || (*st).host_pending > 0 || !rows_of(st).is_empty() }
}

unsafe fn host_mem_set(st: *mut CTxnStage, bytes: u64) {
    let before = core::mem::replace(unsafe { &mut (*st).host_mem }, bytes);
    HELD.with(|held| held.set(held.get() + bytes - before));
}

fn stage_find(loc: &CRelFileLocator) -> *mut CTxnStage {
    let is_of = |&&st: &&*mut CTxnStage| unsafe { (*st).locator == *loc };
    STAGES.with(|stages| stages.borrow().iter().find(is_of).copied().unwrap_or(ptr::null_mut()))
}

unsafe fn stage_of(rel: *mut HostRel) -> *mut CTxnStage {
    unsafe {
        let st = stage_find(&sift_r3_uniq_rel_locator(rel));
        if !st.is_null() {
            (*st).relid = crate::pg::externs::sift_r3_host_rel_oid(rel);
        }
        st
    }
}

fn stages() -> Vec<*mut CTxnStage> {
    STAGES.with(|stages| stages.borrow().clone())
}

unsafe fn flush_stage_rows_impl(rel: *mut HostRel, st: *mut CTxnStage, at_end: bool) -> Result<(), SiftError> {
    unsafe {
        if !rows_of(st).is_empty() {
            sift_r3_stg_check_ser_conflict_try(rel)?;
        }
        rows_of(st).settle()?;
        sift_r3_stage_flush_rows(rel, st, at_end)?;
        host_mem_set(st, 0);
        sift_uniq_shm_release(&sift_r3_uniq_rel_locator(rel));
        Ok(())
    }
}

unsafe fn flush_rows_and_deletes_impl(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    at_end: bool,
    drain: bool,
) -> Result<(), SiftError> {
    unsafe {
        let pages = sift_r3_stage_del_pages(st)?;
        if drain {
            sift_r3_stage_drain_updates(rel, st)?;
        }
        flush_stage_rows_impl(rel, st, at_end)?;
        sift_r3_stage_flush_deletes(rel, st, at_end)?;
        sift_r3_stage_conflict_in(rel, &pages)
    }
}

unsafe fn drop_stage(st: *mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        sift_r3_stage_drain_updates(ptr::null_mut(), st)?;
        if !(*st).host_stage.is_null() {
            sift_r3_stg_host_event_try(ptr::null_mut(), st, SIFT_STAGE_FREE, 0, 0)?;
        }
        host_mem_set(st, 0);
        sift_cdi_cache_free(st);
        free_parts(rows_of(st).take());
        STAGES.with(|stages| stages.borrow_mut().retain(|&other| other != st));
        pg_mcxt_delete((*st).cx);
    }
    STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Writes the rows of the largest stages while all of them hold back too much, but not those of `keep`.
unsafe fn bound_stages(keep: *const CTxnStage) -> Result<(), SiftError> {
    unsafe {
        let budget = 2 * sift_r3_stg_bulk_budget();
        let held = || HELD.with(|held| held.get());
        if held() < budget {
            return Ok(());
        }
        let mut before = u64::MAX;
        while held() > budget / 2 && held() < before {
            before = held();
            let candidates = stages().into_iter().rev().filter(|&st| st.cast_const() != keep && stage_holds(st));
            let Some(st) = candidates.max_by_key(|&st| rows_of(st).mem_bytes() as u64 + (*st).host_mem) else {
                break;
            };
            let rel = sift_r3_stg_stage_rel_open_try(st)?;
            let done = if !rel.is_null() && !sift_r3_stg_quarantine_skips(rel.cast()) {
                flush_stage_rows_impl(rel.cast(), st, false)
            } else {
                drop_stage(st)
            };
            if !rel.is_null() {
                sift_r3_stg_rel_close(rel.cast());
            }
            done?;
        }
        Ok(())
    }
}

/// The number of the part that a row with `key` goes to.
pub(crate) unsafe fn part_of(rel: *mut HostRel, st: *mut CTxnStage, key: &RowKey) -> Result<usize, SiftError> {
    unsafe {
        let range = sift_r3_l0_manifest_route_try(rel, &mut (*st).routing, key)?;
        rows_of(st).open(range, || stage_rows(st))
    }
}

unsafe fn stage_row_impl(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    key: &RowKey,
    head: RowHead,
    cells: *const CSiftCell,
    elems: *const *const CSiftCell,
    ref_bounds: *const CL0Bounds,
) -> Result<(), SiftError> {
    unsafe {
        let at = part_of(rel, st, key)?;
        let part = rows_of(st).part_mut(at);
        let (is_ref, has_rows, no_columns) =
            ((*st).row_source == SIFT_STAGE_HEAP_REFS, !part.rows.is_empty(), CSiftPartSpec::new_zeroed());
        let of_cells = (!is_ref).then(|| sift_l0_bounds_from_cells(&(*st).spec, key.as_ptr(), cells.cast()));
        let added = of_cells.as_ref().map_or(ref_bounds, ptr::from_ref);
        part.bounds = sift_l0_bounds_widen(has_rows, &part.bounds, added);
        let row = HostRow::new(if is_ref { &no_columns } else { &(*st).spec }, cells, elems);
        rows_of(st).push(at, head, *key, &row)?;
        (*st).sub_max = (*st).sub_max.max(head.subxid);
        sift_r3_stg_bulk_when_loading_try(rel, st)?;
        if (*st).bulk_rows > 0 {
            rows_of(st).settle()?;
            bulk_check(rel, st, at)?;
        } else if stage_mem(st) >= sift_r3_stg_work_mem_bytes() {
            flush_stage_rows_impl(rel, st, false)?;
        }
        bound_stages(ptr::null())
    }
}

unsafe fn add_delete_impl(
    st: *mut CTxnStage,
    key: *const u8,
    tid: u64,
    succ_tid: u64,
    by: CStageBy,
    is_update: bool,
) -> Result<(), SiftError> {
    unsafe {
        if (*st).ndels == (*st).capdels {
            let cap = ((*st).capdels * 2).max(64);
            let grown: *mut CStageDel = rb_alloc_typed((*st).cx, cap as usize, false)?;
            if !(*st).dels.is_null() {
                sift_pg_base::guard::copy_opt((*st).dels, grown, dels_of(st).len());
                scope_free((*st).dels);
            }
            ((*st).dels, (*st).capdels) = (grown, cap);
        }
        let at = dels_of(st).len();
        (*st).dels_disordered |= dels_of(st).last().is_some_and(|before| by.sub < before.subxid);
        let mut del = CStageDel {
            tid,
            succ_tid,
            xmax: by.xid,
            cmax: by.cid,
            subxid: by.sub,
            is_update,
            ..CStageDel::new_zeroed()
        };
        sift_pg_base::guard::copy_opt(key, del._head.as_mut_ptr(), SIFT_BOUND_BYTES);
        (*st).dels.add(at).write(del);
        (*st).ndels += 1;
        (*st).sub_max = (*st).sub_max.max(by.sub);
        let count = at as u32 + 1;
        if (*st).del_htab.is_null() || count * 4 > (*st).del_htab_cap * 3 {
            sift_r3_stage_del_index_reset(st)?;
        } else {
            sift_stage_del_index_add(st, at);
        }
        let bytes = 2 * size_of::<CStageDel>() as u64;
        let most = (sift_r3_stg_work_mem_bytes() / bytes).max(4096).min(MAX_ALLOC_SIZE as u64 / bytes) as u32;
        if count >= most {
            let mut rel = ptr::null_mut();
            sift_r3_stg_open_rel_for_del_try((*st).relid, &mut rel)?;
            let done = flush_rows_and_deletes_impl(rel.cast(), st, false, false);
            sift_r3_stg_rel_close(rel.cast());
            done?;
        }
        Ok(())
    }
}
