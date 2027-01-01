//! What a transaction holds back per relation: new rows by partition, deletes by key, and queued updates.

use sift_f2_manifest::part_tail::l0_bounds_widen;
pub mod api;
pub mod del;
pub mod flush;
pub(crate) mod flush_rows;
mod runs;
pub mod stage_exports;
pub mod updates;

use core::cell::Cell;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_pg_base::backend_cell::StateCell;
use std::rc::Rc;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::rows::{RowHead, RowKey, Rows};
use sift_f2_l0::staged::StagedPart;
use sift_f2_l0::staged_deletes::StagedDelete;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::rows::{HostRow, new_rows};
use sift_pg_table::types::CTxnStage;

use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use crate::f2::storage::col_delta::srv_stage::{sift_cdi_cache_staged_changed, sift_cdi_cache_sub_aborted};
use crate::f2::storage::common::{MAX_ALLOC_SIZE, pg_mcxt_delete, scope_alloc};
use crate::f2::storage::compact::runner::rust_deps::sift_fsm_note_orphans;
use crate::f2::storage::granule::part::write_abi::FROZEN_XID;
use crate::f2::storage::l0::ops::slab_flush::sift_l0_bounds_from_cells;
use crate::f2::storage::l0::ops::{
    CL0Bounds, CStageBy, SIFT_BOUND_BYTES, SIFT_STAGE_HEAP_REFS, SIZEOF_SIFT_CELL, sift_vis_deleted,
};
use crate::f2::storage::l0::rows::{has_wide, has_wide_of};
use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
use crate::f2::storage::l0::uniq::{CRelFileLocator, sift_r3_uniq_rel_locator};
use crate::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;

use crate::f2::storage::l0::ops::pg::calls::{
    check_serializable, note_sub_scan, pop_snapshot, push_transaction_snapshot, work_mem_bytes,
};
use crate::f2::storage::l0::ops::pg::l0::route_key;
use crate::f2::storage::l0::ops::pg::stage::{call_at_end, open_stage_rel, with_rel, with_stage_rel};

pub use crate::f2::storage::l0::ops::pg::stage::{
    sift_r3_stg_alloc_new_try, sift_r3_stg_bulk_when_loading_try, sift_r3_stg_host_event_try, sift_r3_stg_host_holds_in,
};
pub use stage_exports::*;

use self::del::{add_delete, sift_r3_stage_del_stream};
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
    static STAGES_END: Cell<bool> = const { Cell::new(false) };
    static STAGES: StateCell<Vec<*mut CTxnStage>> = const { StateCell::new(Vec::new()) };
    static HELD: Rc<Cell<u64>> = Rc::default();
}

pub(crate) unsafe fn rb_alloc_typed<T>(cx: *mut HostMemCtx, count: usize, zero: bool) -> Result<*mut T, SiftError> {
    Ok(unsafe { sift_f2d_alloc_huge(cx.as_ref(), count * size_of::<T>(), zero)? }.cast::<T>())
}

/// The bytes all stages of this process hold back.
pub(crate) fn held_bytes() -> Rc<Cell<u64>> {
    HELD.with(Rc::clone)
}

/// An empty buffer for the rows of a stage; heap references have no columns.
fn stage_rows(source: c_int, spec: &CSiftPartSpec) -> Result<Rows, SiftError> {
    if source == SIFT_STAGE_HEAP_REFS { new_rows(&CSiftPartSpec::new_zeroed()) } else { new_rows(spec) }
}

/// Frees rows and gives their memory back to the system.
pub(crate) fn free_parts(parts: Vec<StagedPart>) {
    let bytes = parts.iter().map(|part| part.rows.mem_bytes()).sum();
    drop(parts);
    (crate::host::bindings().crt.sift_mem_release_os)(bytes);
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
pub fn sift_r3_stg_bulk_budget() -> u64 {
    work_mem_bytes().max((crate::host::bindings().crt.sift_mem_budget_bytes)(
        sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(),
        1,
        4,
    ) as u64)
}

fn stage_mem(st: &CTxnStage) -> u64 {
    (st.rows.mem_bytes() + st.rows.index_bytes() + st.dels.mem_bytes()) as u64
}

fn stage_holds(st: &CTxnStage) -> bool {
    !st.updates.is_empty() || !st.dels.is_empty() || st.host_pending > 0 || !st.rows.is_empty()
}

fn host_mem_set(st: &mut CTxnStage, bytes: u64) {
    let before = core::mem::replace(&mut st.host_mem, bytes);
    HELD.with(|held| held.set(held.get() + bytes - before));
}

fn stage_find(loc: &CRelFileLocator) -> *mut CTxnStage {
    let is_of = |&&st: &&*mut CTxnStage| unsafe { (*st).locator == *loc };
    STAGES.with_data(|s| s.iter().find(is_of).copied().unwrap_or(ptr::null_mut()))
}

unsafe fn stage_of(rel: &HostRel) -> *mut CTxnStage {
    unsafe {
        let st = stage_find(&rel.locator());
        if !st.is_null() {
            (*st).relid = rel.oid();
        }
        st
    }
}

fn stages() -> Vec<*mut CTxnStage> {
    STAGES.with_data(|s| s.clone())
}

unsafe fn flush_stage_rows_impl(rel: &HostRel, st: &mut CTxnStage, at_end: bool) -> Result<(), SiftError> {
    unsafe {
        if !st.rows.is_empty() {
            check_serializable(rel, None)?;
        }
        st.rows.settle()?;
        sift_r3_stage_flush_rows(rel, st, at_end)?;
        host_mem_set(st, 0);
        sift_uniq_shm_release(&rel.locator());
        Ok(())
    }
}

unsafe fn flush_rows_and_deletes_impl(
    rel: &HostRel,
    st: &mut CTxnStage,
    at_end: bool,
    drain: bool,
) -> Result<(), SiftError> {
    unsafe {
        let pages = sift_r3_stage_del_pages(st)?;
        if drain {
            sift_r3_stage_drain_updates(Some(rel), st)?;
        }
        flush_stage_rows_impl(rel, st, at_end)?;
        sift_r3_stage_flush_deletes(rel, st, at_end)?;
        sift_r3_stage_conflict_in(rel.as_ptr(), &pages)
    }
}

unsafe fn drop_stage(st: *mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        sift_r3_stage_drain_updates(None, &mut *st)?;
        if !(*st).host_stage.is_null() {
            sift_r3_stg_host_event_try(None, &mut *st, SIFT_STAGE_FREE, 0, 0)?;
        }
        host_mem_set(&mut *st, 0);
        free_parts((*st).rows.take());
        STAGES.with_data(|s| s.retain(|&other| other != st));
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
            let candidates = stages().into_iter().rev().filter(|&st| st.cast_const() != keep && stage_holds(&*st));
            let Some(st) = candidates.max_by_key(|&st| (*st).rows.mem_bytes() as u64 + (*st).host_mem) else {
                break;
            };
            with_stage_rel(st, |rel| flush_stage_rows_impl(rel, &mut *st, false), || drop_stage(st))?;
        }
        Ok(())
    }
}

/// The number of the part that a row with `key` goes to.
fn part_of(rel: &HostRel, st: &mut CTxnStage, key: &RowKey) -> Result<usize, SiftError> {
    let range = route_key(rel, &mut st.routing, key)?;
    st.rows.open(range, || stage_rows(st.row_source, &st.spec))
}

unsafe fn stage_row_impl(
    rel: &HostRel,
    st: &mut CTxnStage,
    key: &RowKey,
    head: RowHead,
    cells: *const CSiftCell,
    elems: *const *const CSiftCell,
    ref_bounds: *const CL0Bounds,
) -> Result<(), SiftError> {
    unsafe {
        let at = part_of(rel, st, key)?;
        let part = st.rows.part_mut(at);
        let (is_ref, has_rows, no_columns) =
            (st.row_source == SIFT_STAGE_HEAP_REFS, !part.rows.is_empty(), CSiftPartSpec::new_zeroed());
        let of_cells = (!is_ref).then(|| sift_l0_bounds_from_cells(&st.spec, key.as_ptr(), cells.cast()));
        let added =
            of_cells.as_ref().or_else(|| ref_bounds.as_ref()).unwrap_or(&sift_f2_manifest::wire::SiftL0Bounds::ZERO);
        part.bounds = l0_bounds_widen(has_rows, &part.bounds, added);
        let row = HostRow::new(if is_ref { &no_columns } else { &st.spec }, cells, elems);
        st.rows.push(at, head, *key, &row)?;
        st.sub_max = st.sub_max.max(head.subxid);
        sift_r3_stg_bulk_when_loading_try(rel, st)?;
        if st.bulk_rows > 0 {
            st.rows.settle()?;
            bulk_check(rel, st, at)?;
        } else if stage_mem(st) >= work_mem_bytes() {
            flush_stage_rows_impl(rel, st, false)?;
        }
        Ok(())
    }
}

unsafe fn add_delete_impl(st: &mut CTxnStage, del: StagedDelete) -> Result<(), SiftError> {
    unsafe {
        add_delete(&mut st.dels, del)?;
        st.sub_max = st.sub_max.max(del.subxid);
        let bytes = 2 * size_of::<StagedDelete>() as u64;
        let most = (work_mem_bytes() / bytes).max(4096).min(MAX_ALLOC_SIZE as u64 / bytes) as usize;
        if st.dels.len() >= most {
            with_rel(st.relid, |rel| flush_rows_and_deletes_impl(rel, st, false, false))?;
        }
        Ok(())
    }
}
