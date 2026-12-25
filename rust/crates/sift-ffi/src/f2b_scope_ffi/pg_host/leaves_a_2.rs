//! Thin Rust leaf wrappers backed by `sift_f2s_pg_query`, `sift_f2s_pg_op_a`,
//! `sift_f2s_phase_visit`, `pl_cte_leaf`, `c_host`, and Rust-owned statics.

#![allow(unused_imports)]
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CRelFileLocator, CSiftColDef, CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c_host::{sift_host_stringinfo_append, sift_host_zstd_decompress};
use crate::f2a_cube_ffi::abi::{SiftScopeSectionC, StringInfoDataC};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::planner_ir_ffi::pl_cte_leaf::{p_bms_add, p_list_len, p_list_nth, p_list_nth_int};

use super::super::cfg_structs::{CColDef, CF2Store, CScopeSpec};
#[cfg(feature = "testing")]
use super::super::chunk_tree_types::sift_f2_scope_chunk_stats;
use super::super::misc_utils::{CParBgPolicyEnv, sift_scope_xs, xs_on};
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_caches::{CProbeEnv, CSiftScopeSpan};
use super::super::scope_structs::CScopeParts;
use super::super::store_structs::{CManifestRead, CSiftSecInput};
use super::super::w6_structs::{CScopeOptions, with_refreshes};
use super::{F2ScopeArgs, pg_a, pg_err_a, pg_q, pg_q_p, pg_q0, sift_f2s_phase_visit};

#[allow(unused_imports)]
use super::leaves_a::*;

pub(crate) unsafe fn sift_pg_part_swap_read_page(
    part: *mut c_void,
    rp: *mut c_void,
    mask: u8,
    saved_rp: *mut *mut c_void,
    saved_mask: *mut u8,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = part;
    a.p[1] = rp;
    a.u[1] = u64::from(mask);
    unsafe {
        pg_q(23, &mut a);
        *saved_rp = a.p[2];
        *saved_mask = a.u[2] as u8;
    }
}
pub(crate) unsafe fn sift_pg_w5a_part_granule_hdrlen(part: *const c_void) -> u32 {
    unsafe { pg_q_p(23, 3, part.cast_mut()) as u32 }
}
pub(crate) unsafe fn sift_pg_preagg_ngranules(pp: *const c_void) -> u32 {
    unsafe { pg_q_p(23, 4, pp.cast_mut()) as u32 }
}
pub(crate) unsafe fn sift_pg_plan_scopes(
    plan: *const c_void,
    scopes_out: *mut *const CSiftManifestScopeRef,
    nscopes_out: *mut i32,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = plan.cast_mut();
    unsafe {
        pg_q(23, &mut a);
        *scopes_out = a.p[1].cast();
        *nscopes_out = a.i[0] as i32;
    }
}
pub(crate) unsafe fn sift_pg_w6a_index_info_read(
    info: *const c_void,
    workers_out: *mut i32,
    concurrent_out: *mut bool,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = info.cast_mut();
    unsafe {
        pg_q(23, &mut a);
        *workers_out = a.i[0] as i32;
        *concurrent_out = a.u[1] != 0;
    }
}
pub(crate) unsafe fn sift_pg_partentry_at_watermark(e: *const c_void) -> bool {
    unsafe { pg_q_p(23, 7, e.cast_mut()) != 0 }
}
pub(crate) unsafe fn sift_pg_w5a_col_map_info(
    map: *const c_void,
    leaf: i32,
    phys_out: *mut i32,
    mode_out: *mut i32,
    missing_null_out: *mut bool,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.p[0] = map.cast_mut();
    a.i[0] = i64::from(leaf);
    unsafe {
        pg_q(23, &mut a);
        if !phys_out.is_null() {
            *phys_out = a.i[1] as i32;
        }
        if !mode_out.is_null() {
            *mode_out = a.i[2] as i32;
        }
        if !missing_null_out.is_null() {
            *missing_null_out = a.u[1] != 0;
        }
    }
}

/* ---- Pure-Query Small Helpers (op 24 & 25 & 26-33) ---- */

pub(crate) unsafe fn sift_pg_store_is_table(st: *const c_void) -> bool {
    unsafe { pg_q_p(24, 0, st.cast_mut()) != 0 }
}
pub(crate) unsafe fn sift_pg_list_meas_slots(lm: *const c_void) -> u32 {
    unsafe { pg_q_p(24, 1, lm.cast_mut()) as u32 }
}
pub(crate) unsafe fn sift_pg_f2_delta_attnum(st: *const c_void, leaf: i32) -> i16 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = st.cast_mut();
    a.i[0] = i64::from(leaf);
    unsafe { pg_q(24, &mut a) as i16 }
}
pub(crate) unsafe fn sift_pg_col_value_lanes(d: *const CColDef) -> i32 {
    unsafe { pg_q_p(24, 3, d.cast_mut().cast()) as i32 }
}
pub(crate) unsafe fn sift_pg_rowbuf_is_group(rb: *const c_void, leaf: i32) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = rb.cast_mut();
    a.i[0] = i64::from(leaf);
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_u64set_has(set: *const c_void, key: u64) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = set.cast_mut();
    a.u[1] = key;
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_col_def_is_present(d: *const c_void) -> bool {
    unsafe { pg_q_p(24, 6, d.cast_mut()) != 0 }
}
pub(crate) unsafe fn sift_pg_scope_njournals(sp: *const c_void) -> i32 {
    unsafe { pg_q_p(24, 7, sp.cast_mut()) as i32 }
}
pub(crate) unsafe fn sift_pg_w4_pair_types(member: u32, key: u32) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.u[1] = u64::from(member);
    a.u[2] = u64::from(key);
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_w4_preagg_dv_current<R>(
    rec: *const R,
    d: *const CSiftPartDesc,
) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = rec.cast_mut().cast();
    a.p[1] = d.cast_mut().cast();
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_w4_derived_is_slice<R>(rec: *const R) -> bool {
    unsafe { pg_q_p(24, 10, rec.cast_mut().cast()) != 0 }
}
pub(crate) unsafe fn sift_pg_w4_derived_granule_span<R>(rec: *const R) -> u32 {
    unsafe { pg_q_p(24, 11, rec.cast_mut().cast()) as u32 }
}
pub(crate) unsafe fn sift_pg_w4_derived_payload_slot<R>(rec: *const R, phys_g: u32) -> u32 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 12;
    a.p[0] = rec.cast_mut().cast();
    a.u[1] = u64::from(phys_g);
    unsafe { pg_q(24, &mut a) as u32 }
}
pub(crate) unsafe fn sift_pg_w4_pag_cell_size<C>(cd: *const C) -> u32 {
    unsafe { pg_q_p(24, 13, cd.cast_mut().cast()) as u32 }
}
pub(crate) unsafe fn sift_pg_pdel_may_hit_granule<P>(px: *const P, tix: *const c_void) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 14;
    a.p[0] = px.cast_mut().cast();
    a.p[1] = tix.cast_mut();
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_w5a_pdel_idx_has(px: *const c_void, tid: u64) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 15;
    a.p[0] = px.cast_mut();
    a.u[1] = tid;
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_w5a_pdel_may_hit_part(
    px: *const c_void,
    d: *const CSiftPartDesc,
) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 16;
    a.p[0] = px.cast_mut();
    a.p[1] = d.cast_mut().cast();
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_w5a_cdi_changes(cd: *const c_void, g: u32) -> *const c_void {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 17;
    a.p[0] = cd.cast_mut();
    a.u[1] = u64::from(g);
    unsafe { pg_q(24, &mut a) as usize as *const c_void }
}
pub(crate) unsafe fn sift_pg_w5a_cdi_gran_remaps(gm: *const c_void) -> bool {
    unsafe { pg_q_p(24, 18, gm.cast_mut()) != 0 }
}
pub(crate) unsafe fn sift_pg_w5a_l0_bounds_wanted(
    store: *const CF2Store,
    tail: *const CSiftPartTailView,
    ks: *const c_void,
) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 19;
    a.p[0] = store.cast_mut().cast();
    a.p[1] = tail.cast_mut().cast();
    a.p[2] = ks.cast_mut();
    unsafe { pg_q(24, &mut a) != 0 }
}
pub(crate) unsafe fn sift_pg_reconcile_should_rebuild<C>(cost: *const C) -> bool {
    unsafe { pg_q_p(24, 20, cost.cast_mut().cast()) != 0 }
}
pub(crate) unsafe fn sift_pg_par_maint_ok(storage: *const c_void, heap: *mut c_void) -> bool {
    unsafe { super::super::refresh_main_rt::sift_f2s_par_maint_ok(storage.cast(), heap) }
}
pub(crate) unsafe fn sift_pg_tail_blocks_from(ext: *const CSiftExtent, next: u32, cut: u32) -> u64 {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 21;
    a.p[0] = ext.cast_mut().cast();
    a.u[1] = u64::from(next);
    a.u[2] = u64::from(cut);
    unsafe { pg_q(24, &mut a) }
}

/* ---- Close / Release / Env / Registration / Bridge Sync / Progress ---- */

pub(crate) unsafe fn sift_pg_w4_table_close_nolock(heap: *mut c_void) {
    let _ = unsafe { pg_q_p(25, 0, heap) };
}
pub(crate) unsafe fn sift_pg_w4_rel_close_nolock(rel: *mut c_void) {
    let _ = unsafe { pg_q_p(25, 1, rel) };
}
pub(crate) unsafe fn sift_pg_w4_index_close_nolock(rel: *mut c_void) {
    let _ = unsafe { pg_q_p(25, 2, rel) };
}
pub(crate) unsafe fn sift_pg_w6b_index_close_share(rel: *mut c_void) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.u[1] = 1;
    a.p[0] = rel;
    let _ = unsafe { pg_q(25, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6b_buffile_close(f: *mut *mut c_void, unwind: bool) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.u[1] = u64::from(unwind);
    a.p[0] = f.cast();
    let _ = unsafe { pg_q(25, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6b_buffile_delete_fs(fs: *mut c_void, name: *const c_char) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = fs;
    a.p[1] = name.cast_mut().cast();
    let _ = unsafe { pg_q(25, &mut a) };
}
pub(crate) unsafe fn sift_pg_file_close(f: i32) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.i[0] = i64::from(f);
    let _ = unsafe { pg_q(25, &mut a) };
}
pub(crate) unsafe fn sift_pg_mc_spans_release(sp_buf: *mut c_void) {
    let _ = unsafe { pg_q_p(25, 6, sp_buf) };
}
pub(crate) unsafe fn sift_pg_cd_part_map_free(map: *mut c_void) {
    let _ = unsafe { pg_q_p(25, 7, map) };
}
pub(crate) unsafe fn sift_pg_replace_delta_close(rdr_buf: *mut c_void) {
    let _ = unsafe { pg_q_p(25, 8, rdr_buf) };
}
pub(crate) unsafe fn sift_pg_fsm_note_orphans(rel: *mut c_void) {
    let _ = unsafe { pg_q_p(25, 9, rel) };
}
pub(crate) unsafe fn sift_pg_delta_stats_merge<D>(into: *mut D, x: *const D) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = into.cast();
    a.p[1] = x.cast_mut().cast();
    let _ = unsafe { pg_q(25, &mut a) };
}
pub(crate) unsafe fn sift_pg_probe_env(
    rel: *mut c_void,
    ix: *mut c_void,
    snap: *const c_void,
    out: *mut CProbeEnv,
) {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    a.p[1] = ix;
    a.p[2] = snap.cast_mut();
    a.p[3] = out.cast();
    let _ = unsafe { pg_q(26, &mut a) };
}
pub(crate) unsafe fn sift_pg_par_bg_env(
    storage: *const c_void,
    heap: *mut c_void,
    out: *mut CParBgPolicyEnv,
) {
    let mut a = F2ScopeArgs::default();
    a.p[0] = storage.cast_mut();
    a.p[1] = heap;
    a.p[2] = out.cast();
    let _ = unsafe { pg_q(27, &mut a) };
}
pub(crate) unsafe fn sift_pg_readiness_env(
    base: *mut c_void,
    sum: *mut c_void,
    snap: *mut c_void,
    ser: *mut bool,
    mvcc: *mut bool,
    hm: *mut bool,
    ep: *mut u64,
    bo: *mut u32,
    so: *mut u32,
    inv: *mut u64,
    cid: *mut u32,
    scid: *mut u32,
) {
    let mut a = F2ScopeArgs::default();
    a.p[0] = base;
    a.p[1] = sum;
    a.p[2] = snap;
    unsafe {
        pg_q(28, &mut a);
        *ser = (a.u[1] & 1) != 0;
        *mvcc = (a.u[1] & 2) != 0;
        *hm = (a.u[1] & 4) != 0;
        *ep = a.u[2];
        *bo = a.u[3] as u32;
        *so = a.u[4] as u32;
        *inv = a.u[5];
        *cid = a.u[6] as u32;
        *scid = a.u[7] as u32;
    }
}
pub(crate) unsafe fn sift_pg_w6a_plan_memo_ctx(
    plan_out: *mut u64,
    inval_out: *mut u64,
    cid_out: *mut u32,
) -> bool {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    let ok = unsafe { pg_q(28, &mut a) != 0 };
    if ok {
        unsafe {
            *plan_out = a.u[1];
            *inval_out = a.u[2];
            *cid_out = a.u[3] as u32;
        }
    }
    ok
}
pub(crate) unsafe fn sift_pg_xs_explain_info(
    es: *mut c_void,
    details_out: *mut bool,
    is_text_out: *mut bool,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = es;
    unsafe {
        pg_q(28, &mut a);
        *details_out = a.u[1] != 0;
        *is_text_out = a.u[2] != 0;
    }
}
pub(crate) unsafe fn sift_pg_probe_register_syscache() {
    let _ = unsafe { pg_q0(30, 0) };
}
pub(crate) unsafe fn sift_pg_unnamed_register() {
    let _ = unsafe { pg_q0(30, 1) };
}
pub(crate) unsafe fn sift_pg_unnamed_xact_touch() {
    let _ = unsafe { pg_q0(30, 2) };
}
pub(crate) unsafe fn sift_pg_unnamed_rel_info(
    rel: *mut c_void,
    loc_out: *mut CRelFileLocator,
    subid_out: *mut u32,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = rel;
    a.p[1] = loc_out.cast();
    unsafe {
        pg_q(30, &mut a);
        *subid_out = a.u[1] as u32;
    }
}
pub(crate) unsafe fn sift_pg_bridge_register_cbs() {
    let _ = unsafe { pg_q0(30, 4) };
}
pub(crate) unsafe fn sift_pg_bridge_unpin_lockrel(lock_rel: u64) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.u[1] = lock_rel;
    let _ = unsafe { pg_q(30, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_register_exit() {
    let _ = unsafe { pg_q0(30, 6) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_register_xact() {
    let _ = unsafe { pg_q0(30, 7) };
}
pub(crate) unsafe fn sift_pg_w6b_par_worker_reg_exit() {
    let _ = unsafe { pg_q0(30, 8) };
}
pub(crate) unsafe fn sift_pg_w6b_pool_detach_register(
    ldr: *mut c_void,
    pool: *mut c_void,
    cancel: bool,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = ldr;
    a.p[1] = pool;
    a.u[1] = u64::from(cancel);
    let _ = unsafe { pg_q(30, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6b_sfs_init(sfs: *mut c_void, ldr: *mut c_void) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = sfs;
    a.p[1] = ldr;
    let _ = unsafe { pg_q(30, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6b_sfs_attach(sfs: *mut c_void, seg: *mut c_void) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 11;
    a.p[0] = sfs;
    a.p[1] = seg;
    let _ = unsafe { pg_q(30, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_shm_cached() -> *mut c_void {
    let mut a = F2ScopeArgs::default();
    unsafe {
        pg_q(31, &mut a);
        a.p[0]
    }
}
pub(crate) unsafe fn sift_pg_w6a_bridge_stripe(loc: *const CRelFileLocator) -> i32 {
    unsafe { pg_q_p(31, 1, loc.cast_mut().cast()) as i32 }
}
pub(crate) unsafe fn sift_pg_w6a_bridge_lock(stripe: i32, exclusive: bool, raw_lwlock: bool) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.i[0] = i64::from(stripe);
    a.u[1] = u64::from(exclusive);
    a.u[2] = u64::from(raw_lwlock);
    let _ = unsafe { pg_q(31, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_unlock(stripe: i32, raw_lwlock: bool) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.i[0] = i64::from(stripe);
    a.u[1] = u64::from(raw_lwlock);
    let _ = unsafe { pg_q(31, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_cv_prepare(stripe: i32) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.i[0] = i64::from(stripe);
    let _ = unsafe { pg_q(31, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_cv_sleep(stripe: i32, ms: i32) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.i[0] = i64::from(stripe);
    a.i[1] = i64::from(ms);
    let _ = unsafe { pg_q(31, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_cv_cancel() {
    let _ = unsafe { pg_q0(31, 6) };
}
pub(crate) unsafe fn sift_pg_w6a_bridge_cv_broadcast(stripe: i32) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 7;
    a.i[0] = i64::from(stripe);
    let _ = unsafe { pg_q(31, &mut a) };
}
pub(crate) unsafe fn sift_pg_lineage_lock_try(rel: *mut c_void) -> bool {
    unsafe { pg_q_p(32, 0, rel) != 0 }
}
pub(crate) unsafe fn sift_pg_lineage_unlock(rel: *mut c_void) {
    let _ = unsafe { pg_q_p(32, 1, rel) };
}
pub(crate) unsafe fn sift_pg_w6a_unlock_heap(heap_oid: u32, heap: *mut c_void, locked: bool) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = heap;
    a.u[1] = u64::from(heap_oid);
    a.u[2] = u64::from(locked);
    let _ = unsafe { pg_q(32, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6b_scan_progress(blocks: u64, rows: u64) {
    let mut a = F2ScopeArgs::default();
    a.u[1] = blocks;
    a.u[2] = rows;
    let _ = unsafe { pg_q(33, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6b_granule_progress(rows: u32, blocks: u64, report: bool) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.u[1] = u64::from(rows);
    a.u[2] = blocks;
    a.u[3] = u64::from(report);
    let _ = unsafe { pg_q(33, &mut a) };
}
pub(crate) unsafe fn sift_pg_w6b_progress_incr_part_done(heap: *mut c_void) {
    let _ = unsafe { pg_q_p(33, 2, heap) };
}
pub(crate) unsafe fn sift_pg_w6b_progress_par_incr_part() {
    let _ = unsafe { pg_q0(33, 3) };
}
pub(crate) unsafe fn sift_pg_w6b_progress_set_parts_total(
    heap: *mut c_void,
    total: i64,
    is_part_out: *mut bool,
) {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = heap;
    a.i[0] = total;
    unsafe { *is_part_out = pg_q(33, &mut a) != 0 };
}

/* ---- Throwing Part A Leaves (Errors, Gates, Callbacks, Mcxt, IO, Part/Manifest) ---- */

pub(crate) unsafe fn sift_pg_seg_corrupt(
    rel: *mut c_void,
    part_gen: u64,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(0, rel, msg.cast(), part_gen, 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_corrupt(
    rel: *mut c_void,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(1, rel, msg.cast(), 0, 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_damage_other_data(
    msg: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(2, msg.cast(), hint.cast(), 0, 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_invariant_fail(
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(3, msg.cast(), ptr::null(), 0, 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_bad_opt_err(
    opt: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(4, opt.cast(), val.cast(), 0, 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_unsupported_member_err(
    key_name: *const c_char,
    is_table: bool,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(5, key_name.cast(), rel, u64::from(is_table), 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_limit_exceeded_err(
    msg: *const c_char,
    detail: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(6, msg.cast(), detail.cast(), 0, 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_w4_unsupported_dims_err(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg_err_a(7, ptr::null(), ptr::null(), 0, 0, 0, err) }
}
pub(crate) unsafe fn sift_pg_w5b_open_stale_err(
    rel: *mut c_void,
    ord: i32,
    state: u8,
    missing: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_err_a(
            8,
            rel,
            ptr::null(),
            u64::from(state),
            missing,
            i64::from(ord),
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6a_err_budget_small(
    budget: u64,
    pub_cost: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_err_a(9, ptr::null(), ptr::null(), budget, pub_cost, 0, err) }
}
pub(crate) unsafe fn sift_pg_f2_gate(kind: i32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = kind as u64;
    unsafe { pg_a(1, &mut a, err) }
}

pub(crate) unsafe fn sift_pg_call_sec_read_raw(
    f: *const c_void,
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = f.cast_mut();
    a.p[1] = arg;
    a.p[2] = dst;
    a.u[1] = off;
    a.u[2] = len;
    unsafe { pg_a(2, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_call_sec_read(
    f: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let fp = f.map_or(ptr::null(), |g| g as usize as *const c_void);
    unsafe { sift_pg_call_sec_read_raw(fp, arg, off, len, dst, err) }
}
pub(crate) unsafe fn sift_pg_call_write_append(
    f: *const c_void,
    arg: *mut c_void,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = f.cast_mut();
    a.p[1] = arg;
    a.p[2] = data.cast_mut();
    a.u[1] = len;
    unsafe { pg_a(2, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_call_write_at(
    f: *const c_void,
    arg: *mut c_void,
    off: u64,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = f.cast_mut();
    a.p[1] = arg;
    a.p[2] = data.cast_mut();
    a.u[1] = off;
    a.u[2] = len;
    unsafe { pg_a(2, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_call_write_mark(
    f: *const c_void,
    arg: *mut c_void,
    off: u64,
    len: u64,
    tag: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = f.cast_mut();
    a.p[1] = arg;
    a.u[1] = off;
    a.u[2] = len;
    a.u[3] = u64::from(tag);
    unsafe { pg_a(2, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_call_write_mark_reused(
    f: *const c_void,
    arg: *mut c_void,
    old_off: u64,
    len: u64,
    tag: u16,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = f.cast_mut();
    a.p[1] = arg;
    a.u[1] = old_off;
    a.u[2] = len;
    a.u[3] = u64::from(tag);
    unsafe {
        *ok_out = false;
        let st = pg_a(2, &mut a, err);
        *ok_out = a.u[4] != 0;
        st
    }
}
pub(crate) unsafe fn sift_pg_call_added_cube(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    key: i64,
    span: CSiftScopeSpan,
    out: *mut c_void,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = fn_ptr.cast_mut();
    a.p[1] = arg;
    a.p[2] = (&raw const span).cast_mut().cast();
    a.p[3] = out;
    a.i[0] = key;
    unsafe {
        *has_out = false;
        let st = pg_a(2, &mut a, err);
        *has_out = a.u[1] != 0;
        st
    }
}
pub(crate) unsafe fn sift_pg_call_entity_owns(
    sc: *mut c_void,
    code: i64,
    key: i64,
    owns: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = sc;
    a.i[0] = code;
    a.i[1] = key;
    let st = unsafe { pg_a(2, &mut a, err) };
    unsafe { *owns = a.u[1] != 0 };
    st
}
