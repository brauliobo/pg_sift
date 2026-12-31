use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::staged::StagedRows;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, guard};
use sift_pg_table::rows::rows_budget;
use sift_pg_table::types::CTxnStage;

use crate::abi::consts::SIFT_F2_HOST_INDEX;
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::consts::RELKIND_INDEX;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::build::bl::{BuildRuntime, StageRows, bl_dsm_fail, bl_phase_visit};
use crate::f2::storage::common::scope_alloc;
use crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_stage_row_source_try;
use crate::f2::storage::l0::ops::stage::{held_bytes, rows_of, sift_r3_stg_bulk_budget};
use crate::f2::storage::l0::rows::host_of;
use crate::f2::storage::root::entry::sift_batch_flush_rows;
use crate::f2::storage::root::stor::{stor_globals, stor_mcxt_alloc_zero, stor_mcxt_create, stor_rel_info};

/* ---- `l0_ffi/stage.rs` hooks ---- */
pub unsafe fn sift_r3_stg_define_gucs() {
    unsafe { BuildRuntime::run(1, 16) };
}
pub unsafe fn sift_r3_stg_work_mem_bytes() -> u64 {
    unsafe { BuildRuntime::run(1, 9).value }
}
pub unsafe fn sift_r3_stg_check_ser_conflict_try(rel: *mut HostRel) -> Result<(), SiftError> {
    let mut r = StageRows { oid: INVALID_BLOCK_NUMBER, ..StageRows::new(2, 0, rel) };
    unsafe { r.flush_result() }
}
pub unsafe fn sift_r3_stg_open_rel_for_del_try(relid: u32, out: &mut *mut c_void) -> Result<(), SiftError> {
    let mut r = StageRows::by_oid(2, 1, relid);
    unsafe { r.flush_result()? };
    *out = r.rows;
    Ok(())
}
pub unsafe fn sift_r3_stg_rel_close(rel: *mut HostRel) {
    unsafe { BuildRuntime::run_state(1, 10, rel) };
}
pub unsafe fn sift_r3_stg_stage_rel_open_try(st: *mut CTxnStage) -> Result<*mut c_void, SiftError> {
    unsafe {
        let loc = (*st).locator;
        let try_open = |oid: u32| -> Result<*mut c_void, SiftError> {
            let mut r = StageRows::by_oid(2, 3, oid);
            r.flush_result()?;
            let rel = r.rows;
            if !rel.is_null() {
                let mut rloc = CRelFileLocator::default();
                stor_rel_info(rel.cast(), (&raw mut rloc).cast());
                if rloc != loc {
                    let mut cr = StageRows::new(2, 7, rel);
                    cr.flush_result()?;
                    return Ok(ptr::null_mut());
                }
            }
            Ok(rel)
        };
        let mut rel = try_open((*st).relid)?;
        if rel.is_null() {
            let mut fr = StageRows { block: loc.spc_oid, part_id: loc.rel_number, ..StageRows::op(2, 6) };
            fr.flush_result()?;
            (*st).relid = fr.oid;
            rel = try_open(fr.oid)?;
        }
        Ok(rel)
    }
}
pub unsafe fn sift_r3_stg_quarantine_skips(rel: *mut HostRel) -> bool {
    unsafe { BuildRuntime::run_state(1, 11, rel).result_code != 0 }
}
pub unsafe fn sift_r3_stg_host_event_try(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    ev: c_int,
    a: u32,
    b: u32,
) -> Result<(), SiftError> {
    let mut r = StageRows { result_code: ev, rows: st.cast(), oid: a, block: b, ..StageRows::new(4, 20, rel) };
    unsafe { r.append_result() }
}
pub unsafe fn sift_r3_stg_host_holds_in(st: *const CTxnStage, lo: u64, hi: u64) -> bool {
    let mut r = BuildRuntime {
        kind: 1,
        mode: 12,
        state: crate::host::input_ptr(st),
        value: lo,
        size: hi,
        ..Default::default()
    };
    unsafe { r.inspect() };
    r.result_code != 0
}
unsafe fn clone_opt_slice<T: Copy>(src: *const T, n: usize) -> Result<*const T, SiftError> {
    if src.is_null() || n == 0 {
        return Ok(ptr::null());
    }
    let p = scope_alloc(n * size_of::<T>(), false)?.cast::<T>();
    unsafe { sift_pg_base::guard::copy_opt(src, p, n) };
    Ok(p)
}
/// An empty stage for a relation, in a context of its own that ends with the transaction.
pub unsafe fn sift_r3_stg_alloc_new_try(
    rel: *mut HostRel,
    spec: *const CSiftPartSpec,
) -> Result<*mut CTxnStage, SiftError> {
    unsafe {
        let mut transaction = StageRows::op(2, 4);
        transaction.flush_result()?;
        let route_stats = transaction.rows.cast::<u64>();
        let cx = stor_mcxt_create(stor_globals().relation.cast(), c"sift stage".as_ptr(), 0)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let st = stor_mcxt_alloc_zero(cx, size_of::<CTxnStage>())?.cast::<CTxnStage>();
        let mut row_source = 0;
        sift_r3_l0_stage_row_source_try(rel, &mut row_source)?;
        let mut clone = StageRows {
            kind: 3,
            mode: 4,
            relation: cx.cast(),
            rows: crate::host::input_ptr(spec),
            page: (&raw mut (*st).spec).cast(),
            ..Default::default()
        };
        clone.flush_result()?;
        let (from, to) = (&*spec, &mut (*st).spec);
        let (ncols, nsort) = (from.ncols.max(0) as usize, from.nsort.max(0) as usize);
        to.kinds = clone_opt_slice(from.kinds, ncols)?;
        to.sort_cols = if nsort > 0 {
            clone_opt_slice(from.sort_cols, nsort)?
        } else {
            scope_alloc(size_of::<u16>(), true)?.cast::<u16>()
        };
        to.hints = clone_opt_slice(from.hints, ncols)?;
        to.scales = clone_opt_slice(from.scales, ncols)?;
        to.key_leaf = clone_opt_slice(from.key_leaf, ncols)?;
        to.parent = clone_opt_slice(from.parent, ncols)?;
        let mut staged = McxtRef::from_raw(cx).own(StagedRows::new(rows_budget()?, held_bytes())?)?;
        (*st).rows = staged.get().map_or(ptr::null_mut(), |rows| ptr::from_mut(rows).cast());
        (*st).cx = cx;
        (*st).relid = stor_rel_info(rel, (&raw mut (*st).locator).cast()).block;
        (*st).row_source = row_source;
        if !route_stats.is_null() {
            *route_stats.add(6) += 1; // sift_route_stats.stages
        }
        Ok(st)
    }
}
pub unsafe fn sift_r3_stg_note_sub_scan() {
    unsafe { BuildRuntime::run(1, 8) };
}
pub unsafe fn sift_r3_stg_update_pool_ptr() -> *mut c_void {
    unsafe { BuildRuntime::run(2, 0).state }
}
pub unsafe fn sift_r3_stg_update_pool_reset() {
    unsafe { BuildRuntime::run(2, 1) };
}
pub unsafe fn sift_r3_stg_update_pool_set_budget(b: usize) {
    let mut r = BuildRuntime { kind: 2, mode: 2, value: b as u64, ..Default::default() };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_stg_bulk_when_loading_try(rel: *mut HostRel, st: *mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        let (bytes, count) = (rows_of(st).mem_bytes() as u64, rows_of(st).len() as u64);
        if (*st).bulk_rows == 0
            && bytes >= sift_r3_stg_work_mem_bytes()
            && count > 0
            && host_of(rel)?.1.host_kind == SIFT_F2_HOST_INDEX
        {
            (*st).bulk_budget = sift_r3_stg_bulk_budget();
            (*st).bulk_rows = sift_batch_flush_rows((*st).bulk_budget, bytes / count);
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_stg_push_active_snap_try() -> Result<(), SiftError> {
    let mut r = StageRows::op(2, 2);
    unsafe { r.flush_result() }
}
pub unsafe fn sift_r3_stg_pop_active_snap() {
    unsafe { BuildRuntime::run(1, 13) };
}
/* ---- `l0_ffi/stage_flush.rs` & `stage_flush_orch.rs` hooks ---- */
pub unsafe fn sift_r3_sf_register_layout_cbs_try() -> Result<(), SiftError> {
    let mut r = StageRows::op(2, 5);
    unsafe { r.flush_result() }
}
pub unsafe fn sift_r3_sf_is_serializable() -> bool {
    stor_globals().count != 0
}
pub unsafe fn sift_r3_sf_conflict_in_page_try(rel: *mut HostRel, blk: u32) -> Result<(), SiftError> {
    let mut r = StageRows { oid: blk, ..StageRows::new(2, 0, rel) };
    unsafe { r.flush_result() }
}
/// The transaction that everything a stage writes at its end belongs to.
pub unsafe fn top_xid() -> Result<u32, SiftError> {
    let mut r = StageRows::op(2, 8);
    unsafe { r.flush_result()? };
    Ok(r.oid)
}
/// Forgets which partition the last key went to.
pub unsafe fn forget_route(st: *mut CTxnStage) -> Result<(), SiftError> {
    unsafe { StageRows::new(3, 0, st).flush_result() }
}
/// Adds to the count of deletes written, which tests read.
pub unsafe fn count_deletes(count: usize) -> Result<(), SiftError> {
    unsafe { StageRows { value: count as u64, ..StageRows::op(3, 6) }.flush_result() }
}
pub unsafe fn sift_r3_sf_test_route_moved() -> bool {
    unsafe { bl_dsm_fail(c"stage_route_moved") }
}
pub unsafe fn sift_r3_sf_note_direct_l1() {
    unsafe { BuildRuntime::run(1, 5) };
}

pub unsafe fn sift_r3_sf_manifest_commit_add_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    d: *const CPartDesc,
    key_sig: u32,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        let mut committed = false;
        let is_table = stor_rel_info(rel, ptr::null_mut()).result_code != RELKIND_INDEX;
        let mut edit = <CSiftManifestEdit as sift_pg_base::zero::FromZeros>::new_zeroed();
        edit.part_id = part_id;
        edit.key_lo = key_lo;
        edit.add_parts = d.cast();
        edit.nadd = 1;
        edit.key_sig = key_sig;
        edit.committed = &mut committed;
        manifest_commit_inner(rel, &edit)?;
        Ok((committed, is_table))
    }
}
/// Tells the readers of derived data about rows written, by subtransaction.
pub unsafe fn sift_r3_sf_post_part_flushed_try(
    rel: *mut HostRel,
    compressed: bool,
    runs: &[(u32, usize)],
) -> Result<(), SiftError> {
    unsafe {
        let (store, host) = host_of(rel)?;
        guard(|| (host.reset_shred_keys)(rel, store))?;
        let subxids: Vec<u32> = runs.iter().map(|&(subxid, _)| subxid).collect();
        let counts: Vec<c_int> = runs.iter().map(|&(_, count)| count as c_int).collect();
        let mut r = StageRows { rows: crate::host::input_ptr(subxids.as_ptr()), ..StageRows::new(3, 2, rel) };
        r.result_code = i32::from(compressed);
        r.count = runs.len() as i32;
        r.page = crate::host::input_ptr(counts.as_ptr());
        r.flush_result()
    }
}
pub unsafe fn sift_r3_sf_split_lock_try(rel: *mut HostRel, lock: bool) -> Result<(), SiftError> {
    let mut r = StageRows { result_code: i32::from(lock), ..StageRows::new(3, 5, rel) };
    unsafe { r.flush_result() }
}
pub unsafe fn sift_r3_sf_note_flushes_try(
    rel: *mut HostRel,
    entries: *const CSiftPartitionEntry,
    n: c_int,
) -> Result<(), SiftError> {
    let mut r = StageRows { result_code: n, rows: crate::host::input_ptr(entries), ..StageRows::new(3, 3, rel) };
    unsafe { r.flush_result() }
}
pub unsafe fn sift_r3_sf_maint_here_available() -> bool {
    unsafe { BuildRuntime::run(1, 6).result_code != 0 }
}
pub unsafe fn sift_r3_sf_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(2, which) };
}
pub unsafe fn sift_r3_sf_note_stage_flush(any: bool) {
    let mut r = BuildRuntime { kind: 1, mode: 7, result_code: i32::from(any), ..Default::default() };
    unsafe { r.inspect() };
}
