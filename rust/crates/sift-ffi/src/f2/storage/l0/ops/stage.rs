//! Live C-ABI cutover replacing `src/col/f2/l0/stage.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_stage_algo::{
    STAGE_TID_TOMB, stage_tid_htab_cap, stage_tid_htab_find_exact, stage_tid_htab_find_insert,
    stage_tid_htab_has, stage_tid_htab_last_row,
};
use sift_host::SiftError;

pub(crate) unsafe fn rb_alloc_typed<T>(
    cx: *mut c_void,
    count: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates `count * size_of::<T>()` bytes in `cx` via `sift_r3_rb_alloc`.
    let p =
        unsafe { sift_r3_rb_alloc(cx, count * core::mem::size_of::<T>(), zero, false, &mut eb) }
            .cast::<T>();
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_switch;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::FROZEN_XID;
use crate::r3_f2_gp_ffi::l0_ffi::stage_del::{
    sift_r3_stage_del_end_sub, sift_r3_stage_del_stream, sift_stage_del_index_add,
    stage_del_index_reset_impl,
};
use crate::r3_f2_gp_ffi::l0_ffi::stage_flush::{
    sift_r3_stage_bulk_check, sift_r3_stage_conflict_in, sift_r3_stage_del_pages,
    sift_r3_stage_flush_deletes, sift_r3_stage_flush_rows,
};
use crate::r3_f2_gp_ffi::l0_ffi::stage_part::{
    sift_r3_stage_drain_updates, sift_r3_stage_part_get, sift_r3_stage_part_mark_dropped,
    sift_r3_stage_part_trim_tail, sift_r3_stage_queue_update, sift_stage_updates_end_sub,
};
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, CStageBy, CStageDel, CStagePart, SIFT_BOUND_BYTES, SIFT_STAGE_HEAP_REFS,
    SIZEOF_SIFT_CELL, rb_mem_bytes, rb_n, rb_tid, sift_r3_l0_bms_free, sift_r3_l0_bms_is_member,
    sift_r3_l0_mem_release_os, sift_r3_l0_rowbuf_drop_at_try, sift_r3_l0_rowbuf_drop_if_try,
    sift_r3_l0_rowbuf_free, sift_vis_deleted, spec_ncols, st_cx, st_del_htab_cap_mut,
    st_del_htab_slot, st_dels, st_dels_disordered_mut, st_ndels_mut, st_ndropped_mut,
    st_nparts_mut, st_part_htab_mask_mut, st_part_htab_slot, st_parts_slot, st_row_source, st_spec,
    st_sub_max_mut, st_updates_slot,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete;
use crate::r3_f2_gp_ffi::uniq_ffi::shm::sift_uniq_shm_release;
use crate::r3_f2_gp_ffi::uniq_ffi::{CRelFileLocator, sift_r3_uniq_rel_locator};
use crate::r3_f2_gp_ffi::{
    MAX_ALLOC_SIZE, err_from_buf, raw_slice, raw_slice_mut, scope_alloc, scope_free, status_from_eb,
};

const SIFT_STG_POINT_PROBES: u64 = 16;
const SIFT_STG_TID_TOMB: u32 = STAGE_TID_TOMB;
const SIFT_STAGE_SUB_ABORT: c_int = 3;
const SIFT_STAGE_SUB_COMMIT: c_int = 4;
const SIFT_STAGE_FREE: c_int = 5;

#[repr(C)]
#[derive(Copy, Clone)]
struct CStageTidSlot {
    tid: u64,
    part_idx: u32,
    row_idx: u32,
}

static STAGE_EPOCH: AtomicU64 = AtomicU64::new(0);
static SPEC_LAST_GEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static STAGES: RefCell<Vec<*mut c_void>> = const { RefCell::new(Vec::new()) };
    static STAGES_MEM: RefCell<u64> = const { RefCell::new(0) };
}

// Verified SiftTxnStage extra accessors (sizeof == 608).
#[inline]
fn st_relid_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(8).cast() }
}
#[inline]
fn st_locator(st: *const c_void) -> CRelFileLocator {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *st.cast::<u8>().add(12).cast() }
}
#[inline]
pub(crate) fn st_mem_bytes_mut(st: *mut c_void) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(440).cast() }
}
#[inline]
pub(crate) fn st_total_rows_mut(st: *mut c_void) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(448).cast() }
}
#[inline]
fn st_tid_min_mut(st: *mut c_void) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(464).cast() }
}
#[inline]
fn st_tid_max_mut(st: *mut c_void) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(472).cast() }
}
#[inline]
fn st_tid_htab_slot(st: *mut c_void) -> *mut *mut CStageTidSlot {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(480).cast() }
}
#[inline]
fn st_tid_htab_mask_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(488).cast() }
}
#[inline]
fn st_tid_htab_used_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(492).cast() }
}
#[inline]
fn st_tid_htab_live_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(496).cast() }
}
#[inline]
fn st_tid_htab_valid_mut(st: *mut c_void) -> *mut bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(500).cast() }
}
#[inline]
fn st_capdels_mut(st: *mut c_void) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(516).cast() }
}
#[inline]
pub(crate) fn st_host_stage(st: *const c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *st.cast::<u8>().add(544).cast() }
}
#[inline]
pub(crate) fn st_bulk_rows_mut(st: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(568).cast() }
}
#[inline]
pub(crate) fn st_bulk_budget_mut(st: *mut c_void) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(576).cast() }
}
#[inline]
fn st_host_pending(st: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *st.cast::<u8>().add(584).cast() }
}
#[inline]
fn st_host_mem_mut(st: *mut c_void) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { st.cast::<u8>().add(592).cast() }
}

#[inline]
fn part_mem_seen_mut(p: *mut CStagePart) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(96).cast() }
}
#[inline]
fn part_rows_seen_mut(p: *mut CStagePart) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(104).cast() }
}
#[inline]
fn rb_ncols(rb: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(0).cast() }
}
#[inline]
fn rb_xmin(rb: *const c_void) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(32).cast() }
}
#[inline]
fn rb_cmin(rb: *const c_void) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(40).cast() }
}
#[inline]
fn rb_subxid(rb: *const c_void) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(48).cast() }
}
#[inline]
fn rb_cx(rb: *const c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *rb.cast::<u8>().add(216).cast() }
}

use crate::f2_fsm_manifest_ffi::manifest_aux::sift_l0_bounds_widen;
use crate::r3_f2_gp_ffi::rowbuf_ffi::CPartSpec;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_r3_rowbuf_add;

#[inline]
unsafe fn same_bytes_opt(a: *const u8, b: *const u8, n: usize) -> bool {
    if n == 0 || a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: caller ensures `a` and `b` are readable for `n` bytes when non-null.
    unsafe { crate::guard::opt_slice(a, n) == crate::guard::opt_slice(b, n) }
}

/// Compares two `SiftPartSpec` structs by value and backing arrays (`sift_r3_stg_same_spec`).
///
/// # Safety
/// `a_ptr` and `b_ptr` must be valid non-null `SiftPartSpec` pointers.
pub(crate) unsafe fn same_part_spec(a_ptr: *const c_void, b_ptr: *const c_void) -> bool {
    // SAFETY: caller upholds validity of `a_ptr` and `b_ptr`.
    unsafe {
        let a = &*a_ptr.cast::<CPartSpec>();
        let b = &*b_ptr.cast::<CPartSpec>();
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
            && same_bytes_opt(
                a.defaults.cast(),
                b.defaults.cast(),
                a.defaults_len as usize,
            )
    }
}

#[inline]
pub unsafe fn sift_r3_stg_bulk_budget() -> u64 {
    let wm = unsafe { sift_r3_stg_work_mem_bytes() };
    wm.max(crate::r3_core_ffi::memtrack::sift_mem_budget_bytes(2, 1, 4) as u64)
}
#[inline]
pub unsafe fn sift_r3_stg_relid(rel: *mut c_void) -> u32 {
    unsafe { sift_r3_host_rel_oid(rel) }
}
#[inline]
pub unsafe fn sift_r3_stg_rowbuf_drop_sub_try(
    rb: *mut c_void,
    sub: u32,
    parent: u32,
    ordered: bool,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2_part_l0_ffi::rowbuf_reorder::sift_rowbuf_drop_sub(
            rb.cast(),
            sub,
            parent,
            ordered,
        );
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_r3_stg_rowbuf_drops_move_last(rb: *const c_void) -> bool {
    unsafe {
        (*rb.cast::<crate::f2d_storage_ffi::abi_structs::CSiftRowBuf>())
            .estart
            .is_null()
    }
}
#[inline]
pub unsafe fn sift_r3_stg_rowbuf_has_wide(rb: *const c_void, sub: u32) -> bool {
    if rb.is_null() {
        return false;
    }
    let r = unsafe { &*rb.cast::<crate::f2d_storage_ffi::abi_structs::CSiftRowBuf>() };
    if r.tag.is_null() || r.xpay.is_null() {
        return false;
    }
    for c in 0..r.ncols.max(0) as usize {
        if (!r.parent.is_null() && unsafe { *r.parent.add(c) } >= 0)
            || unsafe { *r.tag.add(c) }.is_null()
            || unsafe { *r.xpay.add(c) }.is_null()
        {
            continue;
        }
        let tc = unsafe { *r.tag.add(c) };
        let xc = unsafe { *r.xpay.add(c) };
        for i in 0..r.n.max(0) as usize {
            if (sub == 0 || unsafe { *r.subxid.add(i) } == sub)
                && unsafe { *tc.add(i) } == sift_abi::col::SIFT_COLTAG_WIDE_BLOB
                && !unsafe { *xc.add(i) }.is_null()
            {
                return true;
            }
        }
    }
    false
}
#[inline]
pub unsafe fn sift_r3_stg_fsm_note_orphans_loc(loc: *const CRelFileLocator) {
    unsafe { sift_fsm_note_orphans(loc) };
}
#[inline]
pub unsafe fn sift_r3_stg_cdi_free(st: *mut c_void) {
    unsafe { sift_cdi_cache_free(st) };
}
#[inline]
pub unsafe fn sift_r3_stg_cdi_changed(st: *mut c_void) {
    unsafe { sift_cdi_cache_staged_changed(st) };
}
#[inline]
pub unsafe fn sift_r3_stg_cdi_sub_aborted(st: *mut c_void) {
    unsafe { sift_cdi_cache_sub_aborted(st) };
}

use crate::f2_storage::col_delta::srv_stage::{
    sift_cdi_cache_free, sift_cdi_cache_staged_changed, sift_cdi_cache_sub_aborted,
};

#[inline]
unsafe fn sift_fsm_note_orphans(loc: *const CRelFileLocator) {
    // SAFETY: forwards to canonical `fsm_rt_sweep::sift_fsm_note_orphans`.
    unsafe { crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans(loc.cast()) };
}

pub use crate::r3_f2_gp_ffi::l0_ffi::pg_stage::{
    sift_r3_stg_alloc_new_try, sift_r3_stg_bulk_when_loading_try,
    sift_r3_stg_check_ser_conflict_try, sift_r3_stg_define_gucs, sift_r3_stg_host_event_try,
    sift_r3_stg_host_holds_in, sift_r3_stg_note_sub_scan, sift_r3_stg_open_rel_for_del_try,
    sift_r3_stg_pop_active_snap, sift_r3_stg_push_active_snap_try, sift_r3_stg_quarantine_skips,
    sift_r3_stg_rel_close, sift_r3_stg_stage_rel_open_try, sift_r3_stg_update_pool_ptr,
    sift_r3_stg_update_pool_reset, sift_r3_stg_update_pool_set_budget, sift_r3_stg_work_mem_bytes,
};

#[inline]
unsafe fn sift_r3_host_rel_oid(rel: *mut c_void) -> u32 {
    unsafe { crate::pg::externs::sift_r3_host_rel_oid(rel) }
}

#[inline]
fn stage_mem(st: *mut c_void) -> u64 {
    // SAFETY: reads memory accounting fields from valid `SiftTxnStage`.
    unsafe {
        let base = *st_mem_bytes_mut(st);
        let capd = (*st_capdels_mut(st)).max(0) as u64 * core::mem::size_of::<CStageDel>() as u64;
        let dcap = *st_del_htab_cap_mut(st) as u64 * 4;
        let th = if !(*st_tid_htab_slot(st)).is_null() {
            (*st_tid_htab_mask_mut(st) as u64 + 1) * core::mem::size_of::<CStageTidSlot>() as u64
        } else {
            0
        };
        base + capd + dcap + th
    }
}

#[inline]
fn stage_holds(st: *mut c_void) -> bool {
    // SAFETY: reads staged-content flags from valid `SiftTxnStage`.
    unsafe {
        !(*st_updates_slot(st)).is_null()
            || *st_ndels_mut(st) > 0
            || st_host_pending(st) > 0
            || *st_total_rows_mut(st) > 0
    }
}

fn host_mem_set(st: *mut c_void, bytes: u64) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cur = unsafe { *st_host_mem_mut(st) };
    STAGES_MEM.with(|m| {
        let mut v = m.borrow_mut();
        *v = v.wrapping_add(bytes).wrapping_sub(cur);
    });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { *st_host_mem_mut(st) = bytes };
}

fn stage_find(loc: &CRelFileLocator) -> *mut c_void {
    STAGES.with(|c| {
        for &st in c.borrow().iter() {
            if st_locator(st) == *loc {
                return st;
            }
        }
        ptr::null_mut()
    })
}

fn stage_of(rel: *mut c_void) -> *mut c_void {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    let st = stage_find(&loc);
    if !st.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { *st_relid_mut(st) = sift_r3_stg_relid(rel) };
    }
    st
}

unsafe extern "C" fn is_dropped_cb(_rb: *mut c_void, r: c_int, arg: *mut c_void) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0_bms_is_member(arg, r) }
}

fn stage_compact(st: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *st_ndropped_mut(st) } == 0 {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nparts = unsafe { *st_nparts_mut(st) } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let parts = unsafe { *st_parts_slot(st) };
    let mut eb = SiftErrBuf::zeroed();
    for i in 0..nparts {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { parts.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { (*p).ndropped } == 0 {
            continue;
        }
        let mut dummy = 0;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_rowbuf_drop_if_try((*p).rb, is_dropped_cb, (*p).dropped, &mut dummy, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_l0_bms_free((*p).dropped);
            (*p).dropped = ptr::null_mut();
            (*p).ndropped = 0;
            sift_stage_part_changed(st, p);
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *st_ndropped_mut(st) = 0;
        sift_stage_tid_invalidate(st);
    }
    Ok(())
}

fn flush_stage_rows_impl(rel: *mut c_void, st: *mut c_void, at_end: bool) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *st_total_rows_mut(st) } > 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_stg_check_ser_conflict_try(rel, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    stage_compact(st)?;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_stage_flush_rows(rel, st, at_end, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    host_mem_set(st, 0);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_uniq_shm_release(&loc) };
    Ok(())
}

fn flush_rows_and_deletes_impl(
    rel: *mut c_void,
    st: *mut c_void,
    at_end: bool,
    drain: bool,
) -> Result<(), SiftError> {
    let mut npages = 0;
    let mut pages = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_stage_del_pages(st, &mut npages, &mut pages, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    if drain {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_stage_drain_updates(rel, st, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    flush_stage_rows_impl(rel, st, at_end)?;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_stage_flush_deletes(rel, st, at_end, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_stage_conflict_in(rel, pages, npages, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(())
}

fn free_stage(st: *mut c_void) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let _ = unsafe { sift_r3_stage_drain_updates(ptr::null_mut(), st, &mut eb) };
    if !st_host_stage(st).is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_stg_host_event_try(ptr::null_mut(), st, SIFT_STAGE_FREE, 0, 0, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    host_mem_set(st, 0);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_stg_cdi_free(st);
        sift_stage_reset_parts(st);
        *st_ndels_mut(st) = 0;
        *st_dels_disordered_mut(st) = false;
    }
    Ok(())
}

fn drop_stage(st: *mut c_void) -> Result<(), SiftError> {
    free_stage(st)?;
    STAGES.with(|c| {
        let mut v = c.borrow_mut();
        if let Some(pos) = v.iter().position(|&x| x == st) {
            v.remove(pos);
        }
    });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_rb_ctx_delete(st_cx(st)) };
    STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

fn tid_htab_put(st: *mut c_void, tid: u64, part_idx: u32, row_idx: u32) {
    // SAFETY: `st` has an allocated `tid_htab` of `mask + 1` slots.
    unsafe {
        let len = (*st_tid_htab_mask_mut(st) as usize) + 1;
        let slots = raw_slice_mut(*st_tid_htab_slot(st), len);
        let (h, was_empty) = stage_tid_htab_find_insert(slots.len(), tid, |i| slots[i].part_idx);
        if was_empty {
            *st_tid_htab_used_mut(st) += 1;
        }
        slots[h] = CStageTidSlot {
            tid,
            part_idx,
            row_idx,
        };
        *st_tid_htab_live_mut(st) += 1;
    }
}

fn tid_htab_build(st: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: reads `total_rows` and frees previous `tid_htab` if present.
    let cap = unsafe {
        let live = *st_total_rows_mut(st) as u32;
        let slot = st_tid_htab_slot(st);
        if !(*slot).is_null() {
            scope_free((*slot).cast());
        }
        stage_tid_htab_cap(live)
    };
    // SAFETY: allocates `cap` `CStageTidSlot` entries in `st_cx(st)`.
    let ht: *mut CStageTidSlot = unsafe { rb_alloc_typed(st_cx(st), cap as usize, false)? };
    // SAFETY: initializes hash table to empty (`0xFF`) and iterates staged parts.
    unsafe {
        ptr::write_bytes(
            ht.cast::<u8>(),
            0xFF,
            (cap as usize) * core::mem::size_of::<CStageTidSlot>(),
        );
        *st_tid_htab_slot(st) = ht;
        *st_tid_htab_mask_mut(st) = cap - 1;
        *st_tid_htab_used_mut(st) = 0;
        *st_tid_htab_live_mut(st) = 0;
        let parts = raw_slice(*st_parts_slot(st), (*st_nparts_mut(st)).max(0) as usize);
        for (i, p) in parts.iter().enumerate() {
            let nr = rb_n(p.rb).max(0) as usize;
            let tids = raw_slice(rb_tid(p.rb), nr);
            for (r, &tid) in tids.iter().enumerate() {
                if !sift_r3_l0_bms_is_member(p.dropped, r as c_int) {
                    tid_htab_put(st, tid, i as u32, r as u32);
                }
            }
        }
        *st_tid_htab_valid_mut(st) = true;
    }
    Ok(())
}

fn tid_htab_ensure(st: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: reads `tid_htab_valid` from valid `st`.
    if !unsafe { *st_tid_htab_valid_mut(st) } {
        tid_htab_build(st)?;
    }
    Ok(())
}

fn tid_htab_find(st: *mut c_void, tid: u64, part_idx: u32, row_idx: u32) -> *mut CStageTidSlot {
    // SAFETY: `st` has a valid `tid_htab` of `mask + 1` slots.
    unsafe {
        let ht = *st_tid_htab_slot(st);
        let len = (*st_tid_htab_mask_mut(st) as usize) + 1;
        let slots = raw_slice(ht, len);
        match stage_tid_htab_find_exact(slots.len(), tid, part_idx, row_idx, |i| {
            (slots[i].tid, slots[i].part_idx, slots[i].row_idx)
        }) {
            Some(h) => ht.add(h),
            None => ptr::null_mut(),
        }
    }
}

fn tid_htab_has(st: *const c_void, tid: u64) -> bool {
    // SAFETY: `st` has a valid `tid_htab` of `mask + 1` slots.
    unsafe {
        let len = (*st_tid_htab_mask_mut(st.cast_mut()) as usize) + 1;
        let slots = raw_slice(*st_tid_htab_slot(st.cast_mut()), len);
        stage_tid_htab_has(slots.len(), tid, |i| (slots[i].tid, slots[i].part_idx))
    }
}

fn tid_last_row(st: *const c_void, tid: u64) -> Option<(u32, u32)> {
    // SAFETY: `st` has a valid `tid_htab` of `mask + 1` slots.
    unsafe {
        let len = (*st_tid_htab_mask_mut(st.cast_mut()) as usize) + 1;
        let slots = raw_slice(*st_tid_htab_slot(st.cast_mut()), len);
        stage_tid_htab_last_row(slots.len(), tid, |i| {
            (slots[i].tid, slots[i].part_idx, slots[i].row_idx)
        })
    }
}

fn part_holds_in(p: &CStagePart, lo: u64, hi: u64) -> bool {
    let nr = rb_n(p.rb).max(0) as usize;
    if nr == 0 || hi < p.tid_min || lo > p.tid_max {
        return false;
    }
    // SAFETY: `rb_tid(p.rb)` holds `nr` entries; checks bitmapset membership per candidate.
    unsafe {
        let tids = raw_slice(rb_tid(p.rb), nr);
        for (r, &t) in tids.iter().enumerate() {
            if t >= lo && t <= hi && !sift_r3_l0_bms_is_member(p.dropped, r as c_int) {
                return true;
            }
        }
    }
    false
}

fn bound_stages(keep: *const c_void) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let budget = 2 * unsafe { sift_r3_stg_bulk_budget() };
    let cur_mem = || STAGES_MEM.with(|m| *m.borrow());
    if cur_mem() < budget {
        return Ok(());
    }
    let mut before = u64::MAX;
    while cur_mem() > budget / 2 && cur_mem() < before {
        before = cur_mem();
        let big = STAGES.with(|c| {
            let mut best: *mut c_void = ptr::null_mut();
            let mut best_m = 0u64;
            for &st in c.borrow().iter() {
                if st.cast_const() != keep && stage_holds(st) {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let sm = unsafe { *st_mem_bytes_mut(st) + *st_host_mem_mut(st) };
                    if best.is_null() || sm > best_m {
                        best = st;
                        best_m = sm;
                    }
                }
            }
            best
        });
        if big.is_null() {
            break;
        }
        let mut rel = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_stg_stage_rel_open_try(big, &mut rel, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let res = if !rel.is_null() && !unsafe { sift_r3_stg_quarantine_skips(rel) } {
            flush_stage_rows_impl(rel, big, false)
        } else {
            drop_stage(big)
        };
        if !rel.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_stg_rel_close(rel) };
        }
        res?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage_row_impl(
    rel: *mut c_void,
    st: *mut c_void,
    p: *mut CStagePart,
    key: *const u8,
    tid: u64,
    xmin: u32,
    cmin: u32,
    sub: u32,
    cells: *const u8,
    elem: *const *const u8,
    row_bounds: *const CL0Bounds,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rb = unsafe { (*p).rb };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_switch(rb_cx(rb)) };
    let have = rb_n(rb) > 0;
    if st_row_source(st) == SIFT_STAGE_HEAP_REFS && rb_ncols(rb) == 0 {
        // SAFETY: calls direct Rust `sift_l0_bounds_widen`.
        unsafe {
            let b =
                sift_l0_bounds_widen(have, (&raw const (*p).l0_bounds).cast(), row_bounds.cast());
            ptr::copy_nonoverlapping(
                (&raw const b).cast::<u8>(),
                (&raw mut (*p).l0_bounds).cast::<u8>(),
                core::mem::size_of::<CL0Bounds>(),
            );
        }
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rb_b = unsafe {
            crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_l0_bounds_from_cells(
                st_spec(st),
                key,
                cells,
            )
        };
        // SAFETY: calls direct Rust `sift_l0_bounds_widen`.
        unsafe {
            let b = sift_l0_bounds_widen(
                have,
                (&raw const (*p).l0_bounds).cast(),
                (&raw const rb_b).cast(),
            );
            ptr::copy_nonoverlapping(
                (&raw const b).cast::<u8>(),
                (&raw mut (*p).l0_bounds).cast::<u8>(),
                core::mem::size_of::<CL0Bounds>(),
            );
        }
    }
    let mut eb = SiftErrBuf::zeroed();
    let rc =
        // SAFETY: calls Rust `sift_r3_rowbuf_add` directly.
        unsafe { sift_r3_rowbuf_add(rb.cast(), tid, xmin, cmin, sub, key, cells.cast(), elem.cast(), &mut eb) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_mcxt_switch(old) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let sm = st_sub_max_mut(st);
        if sub > *sm {
            *sm = sub;
        }
    }
    stage_row_added_impl(st, p, tid)?;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_stg_bulk_when_loading_try(rel, st, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *st_bulk_rows_mut(st) } > 0 {
        stage_compact(st)?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_stage_bulk_check(rel, st, p, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    } else if stage_mem(st) >= unsafe { sift_r3_stg_work_mem_bytes() } {
        flush_stage_rows_impl(rel, st, false)?;
    }
    bound_stages(ptr::null())
}

fn stage_row_added_impl(st: *mut c_void, p: *mut CStagePart, tid: u64) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rb = unsafe { (*p).rb };
    let row = rb_n(rb) - 1;
    if row > 0 {
        let sx = rb_subxid(rb);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *sx.add(row as usize) < *sx.add(row as usize - 1) } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*p).sub_disordered = true };
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_stage_part_changed(st, p);
        let mn = st_tid_min_mut(st);
        let mx = st_tid_max_mut(st);
        if tid < *mn {
            *mn = tid;
        }
        if tid > *mx {
            *mx = tid;
        }
        if tid < (*p).tid_min {
            (*p).tid_min = tid;
        }
        if tid > (*p).tid_max {
            (*p).tid_max = tid;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *st_tid_htab_valid_mut(st) } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let used = unsafe { *st_tid_htab_used_mut(st) } as u64;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cap = unsafe { *st_tid_htab_mask_mut(st) } as u64 + 1;
        if (used + 1) * 10 > cap * 6 {
            tid_htab_build(st)?;
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let pidx = unsafe { p.offset_from(*st_parts_slot(st)) } as u32;
            tid_htab_put(st, tid, pidx, row as u32);
        }
    }
    Ok(())
}

fn add_delete_impl(
    st: *mut c_void,
    key: *const u8,
    tid: u64,
    succ_tid: u64,
    by: CStageBy,
    is_update: bool,
) -> Result<(), SiftError> {
    let ndels_p = st_ndels_mut(st);
    let cap_p = st_capdels_mut(st);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *ndels_p == *cap_p } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ncap = (unsafe { *cap_p } * 2).max(64);
        // SAFETY: allocates `ncap` `CStageDel` entries in `st_cx(st)`.
        let nd: *mut CStageDel = unsafe { rb_alloc_typed(st_cx(st), ncap as usize, false)? };
        let cur = st_dels(st);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !cur.is_null() && unsafe { *ndels_p } > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(cur, nd, *ndels_p as usize);
                scope_free(cur.cast());
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *st.cast::<u8>().add(504).cast::<*mut CStageDel>() = nd;
            *cap_p = ncap;
        }
    }
    let dels = st_dels(st);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let idx = unsafe { *ndels_p } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if idx > 0 && by.sub < unsafe { (*dels.add(idx - 1)).subxid } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *st_dels_disordered_mut(st) = true };
    }
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let mut rec: CStageDel = unsafe { core::mem::zeroed() };
    rec.tid = tid;
    rec.succ_tid = succ_tid;
    rec.xmax = by.xid;
    rec.cmax = by.cid;
    rec.subxid = by.sub;
    rec.is_update = is_update;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(key, rec._head.as_mut_ptr(), SIFT_BOUND_BYTES);
        *dels.add(idx) = rec;
        *ndels_p = (idx + 1) as c_int;
        let sm = st_sub_max_mut(st);
        if by.sub > *sm {
            *sm = by.sub;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let htab = unsafe { *st_del_htab_slot(st) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hcap = unsafe { *st_del_htab_cap_mut(st) };
    if htab.is_null() || ((idx + 1) as u32) * 4 > hcap * 3 {
        stage_del_index_reset_impl(st)?;
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_stage_del_index_add(st, idx as c_int) };
    }
    let bytes = (2 * core::mem::size_of::<CStageDel>()) as u64;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let wm = unsafe { sift_r3_stg_work_mem_bytes() };
    let flush_cap = (wm / bytes).max(4096).min((MAX_ALLOC_SIZE as u64) / bytes) as u32;
    if ((idx + 1) as u32) >= flush_cap {
        let mut rel = ptr::null_mut();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_stg_open_rel_for_del_try(*st_relid_mut(st), &mut rel, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let res = flush_rows_and_deletes_impl(rel, st, false, false);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_stg_rel_close(rel) };
        res?;
    }
    Ok(())
}

#[path = "stage_exports/mod.rs"]
pub mod stage_exports;
#[allow(unused_imports)]
pub use stage_exports::*;
