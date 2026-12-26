//! `SIFT_HOST_TRY`-guarded Format 1 index build, spill, scope, serial build,
//! C-ABI build entrypoints, and `sift_rs_f1a1_cb` router (`f1_leaf_a1.c` op 2).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{
    SiftColRowC, SiftColRowRefC, sift_cbatch_create, sift_cbatch_reset, sift_cbatch_trim,
};
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_build::sift_cpagg_spec_keep;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_decl::sift_rs_scope_resolve;
use crate::r3_col_ffi::scope_journal::sift_rs_scope_start;
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::build::choices::{
    sift_rs_col_choices_say, sift_rs_scope_refuse, sift_rs_scope_report,
};
use crate::r3_f1_bm_ffi::build::choices_orch::sift_rs_colb_scan_report_fmt;
use crate::r3_f1_bm_ffi::build::open_orch::{
    BuildWriterEnvC, sift_rs_colb_key_leaf, sift_rs_colb_key_of, sift_rs_colb_make_room,
    sift_rs_colb_open_allowed, sift_rs_colb_open_finish, sift_rs_colb_open_take_held,
    sift_rs_colb_spill_leaf_of,
};
use crate::r3_f1_bm_ffi::build::orch::{
    sift_rs_colb_copy_row, sift_rs_colb_spill_batch, sift_rs_colb_spill_finish_drain,
    sift_rs_colb_spill_row_bytes,
};
use crate::r3_f1_bm_ffi::build::pg_btree_ops::{
    BtPlan, btree_feed_next_cb, btree_old_pgclass_cb, btree_probe_next_cb, colb_btree_scan,
};
use crate::r3_f1_bm_ffi::build::pg_build_run::{build_cb_impl, colb_flush_batch};
use crate::r3_f1_bm_ffi::build::pg_build_spill::{
    colb_segs_room, price_cb_impl, r3_spill_run, sample_cb_impl, spill_fits_raw,
};
use crate::r3_f1_bm_ffi::build::pg_choices_par::{
    col_final_name_impl, r3_peak_begin, sift_colb_peak_note, sift_colp_build_impl,
};
use crate::r3_f1_bm_ffi::build::ranges::{sift_rs_colb_init_meta, sift_rs_colb_publish};
use crate::r3_f1_bm_ffi::build::run::{
    sift_rs_col_ambuild, sift_rs_col_ambuildphasename, sift_rs_colb_budget, sift_rs_colb_segs_bound,
};
use crate::r3_f1_bm_ffi::build::spill_orch::{
    sift_rs_colb_flush_page, sift_rs_colb_scope_report_msg, sift_rs_colb_scope_say_rollup,
    sift_rs_colb_spill_start_run,
};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::conn::conn_driver::{sift_rs_conn_auto, sift_rs_conn_lifecycle};
use crate::r3_f1_bm_ffi::keycols::cube::{
    sift_rs_col_auto_arrlen, sift_rs_col_auto_cube, sift_rs_col_auto_paths, sift_rs_col_auto_rows,
};
use crate::r3_f1_bm_ffi::keycols::point_auto::{sift_rs_col_auto_gorder, sift_rs_col_auto_point};
use crate::r3_f1_bm_ffi::keycols::report::sift_rs_col_auto_keys_report;
use crate::r3_f1_bm_ffi::keycols::sift_rs_col_auto_keys;
use crate::r3_f1_bm_ffi::order::sift_rs_colk_write;
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_PROGRAM_LIMIT_EXCEEDED, SiftF1APgReq, f1a1_try,
    f1a2_try, pg_rs_call,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, cur_mcxt, dir_read_snap, mcxt_allocated,
    mcxt_create, mcxt_delete, mcxt_reset, mcxt_switch, opt_str, palloc_cur, pfree, pg_error,
    rel_meta_info, repalloc, table_close, table_open, xid_op,
};
use crate::r3_f1_bm_ffi::root::rowkey::{row_key_prepare_impl, sift_col_track_on};
use crate::r3_f1_bm_ffi::root::spool_driver_ffi::{
    sift_rs_chunkplan_make, sift_rs_chunkplan_row_bytes,
};
use crate::r3_f1_bm_ffi::root::tomblog::sift_rs_col_log_create;
use crate::r3_f1_bm_ffi::scope::fill::{
    SiftScopeFillHeadC, sift_rs_scope_fill_begin, sift_rs_scope_fill_member,
    sift_rs_scope_fill_members, sift_scope_cut, sift_scope_fill_fk_leaf, sift_scope_fill_hook,
};
use crate::r3_f1_bm_ffi::scope::fill_expand::sift_rs_scope_fill_expand;
use crate::r3_f1_bm_ffi::scope::floor_sample::{
    sift_rs_scope_floor_after_build, sift_rs_scope_precheck,
};
use crate::r3_f1_bm_ffi::seg_write::begin::sift_rs_colw_begin;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{
    ColSegWriter, sift_colw_full, sift_colw_set_index_rows,
};
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_add, sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};
use crate::r3_f1_bm_ffi::track::track::{sift_rs_col_track_check, sift_rs_col_track_install};
use crate::r3_f1_ct_ffi::core_f1_eng::sift_colk_run_rows;
use crate::r3_f1_ct_ffi::core_store::sift_rs_f1_store_new_gen;
use crate::r3_f1_ws_ffi::amscan::ord_merge::{sift_rs_gbuf_evict_pick, sift_rs_gbuf_oldest};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::amscan::pg_ord_hooks::{adjust_indexes_impl, set_rel_pathlist_impl};
use crate::r3_f1_ws_ffi::wbuf::arena::ops::sift_rs_cwbuf_arena_forget;
use crate::r3_f1_ws_ffi::wbuf::batches::cache::sift_cwbuf_batches_forget;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_cwbuf_lookup_forget;
use crate::r3_f1_ws_ffi::wbuf::pending::{sift_cwbuf_discard, sift_rs_cwbuf_pending};
use crate::r3_tbl2_ffi::col_am_conn::sift_rs_conn_route_check_parents;

pub(super) use crate::abi::consts::{
    SIFT_MEM_MIN_MAINT_BYTES, SIFT_SEG_SCOPE, SIFT_WRITE_BULK, SIFT_WRITE_INIT, SIFT_WRITE_SHARED,
};
pub(super) use crate::r3_f1_bm_ffi::abi::SIFT_SCOPE_MAX;
pub(super) use crate::r3_f1_bm_ffi::build::{SIFT_COL_PHASE_SCAN, SIFT_COL_PHASE_WRITE};
pub(super) use crate::r3_f1_bm_ffi::maint::merge_exec::{SIFT_SB_PAGES, SIFT_SEG_ROOTS};
pub(super) use crate::r3_f1_bm_ffi::seg::SIFT_SB_SHIFT;
pub(super) use crate::r3_f2_gp_ffi::build_ffi::build::{
    SIFT_JOURNAL_DEFER, SIFT_JOURNAL_EMPTY, SIFT_JOURNAL_PLAIN,
};
pub(super) use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub(super) const SIFT_DIR_WIDE_MAX_I32: i32 = 32768;
pub(super) const SIFT_COL_BUILD_RUNS: u64 = 121;
pub(super) const SIFT_COL_SCAN_LEAVES: i32 = 64;
pub(super) const SIFT_SCAN_KINDS: i32 = 2;
pub(super) const SCOPE_ROWS_FACTOR: u64 = 2;
pub(super) const F1_ROWFILE_BLOCK_MIN: usize = 1 << 10;
pub(super) const F1_ROWFILE_BLOCK_MAX: usize = 32 << 10;
pub(super) const SIFT_TEST_PHASE_COL_BUILD_SCAN: i32 = 2;
pub(super) const SIFT_TEST_PHASE_COL_BUILD_WRITE: i32 = 3;
pub(super) const SIFT_TEST_PHASE_COL_TAIL: i32 = 4;
pub(super) const F1_PROGRESS_SUBPHASE: i32 = 10;
pub(super) const F1_PROGRESS_TUPLES_DONE: i32 = 12;
pub(super) const PROGRESS_SCAN_BLOCKS_TOTAL: i32 = 15;
pub(super) const PROGRESS_SCAN_BLOCKS_DONE: i32 = 16;

pub(super) use crate::r3_f1_ws_ffi::wbuf::StringInfoDataC;

#[derive(Copy, Clone)]
pub(super) struct BuildEnvInfo {
    pub maintenance_work_mem: i32,
    pub nbuffers: i32,
    pub min_parallel_table_scan_size: i32,
    pub journal_empty: bool,
    pub col_building: u32,
    pub max_alloc_size: usize,
    pub scan_sum_off: usize,
    pub cb_table: *const *mut c_void,
}

pub(super) unsafe fn build_env_info() -> BuildEnvInfo {
    let mut r = SiftF1APgReq::sub(2).i(1, 1);
    // SAFETY: reads PG build globals and `f1a1_cb_table`.
    unsafe { call1_infallible(2, &mut r) };
    BuildEnvInfo {
        maintenance_work_mem: r.i32s[2],
        nbuffers: r.i32s[3],
        min_parallel_table_scan_size: r.i32s[4],
        journal_empty: r.b[0],
        col_building: r.u32s[0],
        max_alloc_size: r.u64s[0] as usize,
        scan_sum_off: r.u64s[1] as usize,
        cb_table: r.p[0].cast(),
    }
}

#[derive(Copy, Clone)]
pub(super) struct ColRelInfo {
    pub cr: *mut c_void,
    pub schema: *const SiftColSchema,
    pub pagg: *mut SiftCPaggSpecC,
    pub cut: *mut c_int,
    pub ncut_ptr: *mut c_int,
    pub policy: *const c_void,
    pub scope_leaf: *const c_int,
    pub scope_cols: *const bool,
    pub nscope: c_int,
    pub natts: c_int,
    pub ncols: c_int,
    pub ncut: c_int,
    pub nconn: c_int,
    pub track: bool,
    pub key_cut: bool,
}

pub(super) unsafe fn col_rel_info(
    index: *mut c_void,
    private_cx: *mut HostMemCtx,
) -> Result<ColRelInfo, SiftError> {
    let mut r = SiftF1APgReq::sub(2)
        .p(0, index)
        .p(1, private_cx.cast())
        .b(0, !private_cx.is_null());
    // SAFETY: calls `sift_col_rel` / `sift_col_rel_private` under `SIFT_HOST_TRY`.
    unsafe { call3(5, &mut r)? };
    Ok(ColRelInfo {
        cr: r.p[2],
        schema: r.p[3].cast(),
        pagg: r.p[4].cast(),
        cut: r.p[5].cast(),
        ncut_ptr: r.p[6].cast(),
        policy: r.p[11],
        scope_leaf: r.p[9].cast(),
        scope_cols: r.p[10].cast(),
        nscope: r.i32s[3],
        natts: r.i32s[4],
        ncols: r.i32s[5],
        ncut: r.u32s[0] as c_int,
        nconn: r.u32s[1] as c_int,
        track: r.b[2],
        key_cut: r.b[5],
    })
}

pub(super) unsafe fn pg_make_row(
    col_rel: *mut c_void,
    tid: *const CItemPointerData,
    values: *const usize,
    isnull: *const bool,
    row: *mut SiftColRowC,
    mcxt: *mut HostMemCtx,
) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(6)
        .p(1, col_rel)
        .p(2, tid.cast_mut().cast())
        .p(3, values.cast_mut().cast())
        .p(4, isnull.cast_mut().cast())
        .p(5, row.cast())
        .p(6, mcxt.cast());
    // SAFETY: invokes `sift_col_make_row` under `SIFT_HOST_TRY` in `f1_leaf_a3.c`.
    unsafe { call3(19, &mut r) }
}

pub(super) unsafe fn pg_cbatch_add(
    batch: *mut SiftColBatchC,
    row: *const SiftColRowC,
) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 4)
        .p(0, batch.cast())
        .p(1, row.cast_mut().cast());
    // SAFETY: calls `sift_cbatch_add` under `SIFT_HOST_TRY`.
    unsafe { call1(2, &mut r) }
}

pub(super) unsafe fn pg_test_phase_wait(phase: i32) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 6).i(2, 6).i(3, phase);
    // SAFETY: invokes `sift_test_phase_wait` under `SIFT_HOST_TRY`.
    unsafe { call1(0, &mut r) }
}

pub(super) unsafe fn pg_progress_update(param: i32, val: i64) {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 4)
        .i(2, param)
        .i64v(0, val)
        .b(1, true);
    // SAFETY: calls `pgstat_progress_update_param`.
    unsafe { call1_infallible(2, &mut r) };
}

pub(super) unsafe fn pg_progress_incr(param: i32, delta: i64) {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 4)
        .i(2, param)
        .i64v(0, delta)
        .b(0, true);
    // SAFETY: calls `pgstat_progress_parallel_incr_param`.
    unsafe { call1_infallible(2, &mut r) };
}

pub(super) unsafe fn pg_build_heap_total(heap: *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(1).i(1, 4).p(0, heap).b(2, true);
    // SAFETY: calls `sift_build_heap_total`.
    unsafe { call1(2, &mut r) }
}

pub(super) unsafe fn pg_wt_begin(index: *mut c_void, mode: i32) -> Result<*mut c_void, SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 0).i(2, 0).p(0, index).i(3, mode);
    // SAFETY: calls `sift_wt_begin`.
    unsafe { call1(2, &mut r)? };
    Ok(r.p[3])
}

pub(super) unsafe fn pg_wt_finish(wt: *mut c_void) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 1).i(2, 0).p(0, wt);
    // SAFETY: calls `sift_wt_finish`.
    unsafe { call1(2, &mut r) }
}

pub(super) unsafe fn pg_mem_budget(parts: i32) -> usize {
    let mut r = SiftF1APgReq::sub(0).i(1, 4).i(2, parts).i(3, 1);
    // SAFETY: calls `sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, parts, 1)`.
    unsafe { call1_infallible(2, &mut r) };
    r.u64s[0] as usize
}

pub(crate) unsafe fn pg_mem_init_sub(
    mt: *mut SiftMemTrackerC,
    name: &'static CStr,
    cx: *mut HostMemCtx,
    budget: usize,
) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(2)
        .i(1, 2)
        .i(2, 2)
        .p(0, mt.cast())
        .p(1, name.as_ptr().cast_mut().cast())
        .p(2, cx.cast())
        .u64v(0, budget as u64);
    // SAFETY: initializes `SiftMemTracker`.
    unsafe { call1(2, &mut r) }
}

pub(crate) unsafe fn pg_mem_assert_within(mt: *mut SiftMemTrackerC) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(2).i(1, 2).i(2, 3).p(0, mt.cast());
    // SAFETY: checks `SiftMemTracker`.
    unsafe { call1(2, &mut r) }
}

pub(super) unsafe fn pg_rel_nblocks(rel: *mut c_void) -> Result<u32, SiftError> {
    let mut r = SiftF1APgReq::sub(14).p(0, rel);
    // SAFETY: calls `RelationGetNumberOfBlocks`.
    unsafe { call3(2, &mut r)? };
    Ok(r.u32s[1])
}

pub(super) struct ColSpill {
    pub g: crate::r3_f1_bm_ffi::build::ColRangesC,
    pub cx: *mut HostMemCtx,
    pub plan: *mut c_void,
    pub chunk: *mut *mut c_void,
    pub file: *mut *mut c_void,
    pub rows: *mut u64,
    pub scratch: StringInfoDataC,
}

pub(super) struct ColBuild {
    pub index: *mut c_void,
    pub r: ColRelInfo,
    pub cxt: *mut HostMemCtx,
    pub pagecxt: *mut HostMemCtx,
    pub tmpcxt: *mut HostMemCtx,
    pub heldcxt: *mut HostMemCtx,
    pub wcxt: *mut HostMemCtx,
    pub wt: *mut c_void,
    pub w: *mut ColSegWriter,
    pub fill: *mut c_void,
    pub sfill: *mut SiftScopeFillHeadC,
    pub batch: *mut SiftColBatchC,
    pub held: Vec<*mut SiftColBatchC>,
    pub held_rows: u64,
    pub trimmed: usize,
    pub rows: *mut SiftColRowC,
    pub nrows: c_int,
    pub maxrows: c_int,
    pub page: u32,
    pub pages_seen: u64,
    pub indexed: f64,
    pub reported: f64,
    pub segs: *mut SiftSegEntry,
    pub nsegs: c_int,
    pub segcap: c_int,
    pub segs_fixed: bool,
    pub shared: bool,
    pub metagen: bool,
    pub budget: usize,
    pub run_cap: usize,
    pub maxruns: c_int,
    pub lvl: *mut u8,
    pub total_rows: u64,
    pub entries: u64,
    pub share: u64,
    pub heap_pages: u32,
    pub nslots: c_int,
    pub aim: u32,
    pub unit_base: u32,
    pub spill_aim: u32,
    pub spill_run_rows: u64,
    pub spill_tried: bool,
    pub spill_final: bool,
    pub open: *mut c_void,
    pub spill: Option<Box<ColSpill>>,
    pub ksample: *mut i64,
    pub nksample: u32,
    pub btree: u32,
    pub scope_leaf: c_int,
    pub nscope: c_int,
    pub scopes: Vec<Box<ColBuild>>,
    pub srow: *mut u32,
    pub skey: *mut i64,
    pub scap: u32,
}

unsafe extern "C" fn colb_peak_cb() {
    // SAFETY: records peak memory in testing builds.
    unsafe { sift_colb_peak_note() };
}

unsafe extern "C" fn colb_room_cb(ctx: *mut c_void, n: c_int, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `ctx` is a valid `*mut ColBuild`.
    status_from_res(
        unsafe { colb_segs_room(&mut *ctx.cast::<ColBuild>(), n) },
        eb,
    )
}

pub(super) unsafe extern "C" fn colb_spill_fits_cb(need: f64, lim: *mut f64, rm: *mut f64) -> bool {
    let mut l = -1.0;
    let mut r = -1.0;
    let ok = unsafe { spill_fits_raw(need, &mut l, &mut r) };
    // SAFETY: output pointers are valid.
    unsafe {
        if !lim.is_null() {
            *lim = l;
        }
        if !rm.is_null() {
            *rm = r;
        }
    }
    ok
}

pub(super) unsafe extern "C" fn colb_spill_run_cb(
    ctx: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` is a valid `*mut ColBuild`.
    status_from_res(unsafe { r3_spill_run(&mut *ctx.cast::<ColBuild>()) }, eb)
}

pub(super) unsafe extern "C" fn colb_flush_batch_cb(
    ctx: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` is a valid `*mut ColBuild`.
    status_from_res(
        unsafe { colb_flush_batch(&mut *ctx.cast::<ColBuild>()) },
        eb,
    )
}

pub(super) unsafe extern "C" fn colb_switch_mcxt_cb(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: switches `CurrentMemoryContext` via `f1_leaf_a3.c`.
    unsafe { mcxt_switch(cx) }
}

impl ColBuild {
    pub(super) fn writer_env(&mut self) -> BuildWriterEnvC {
        let b_ptr: *mut c_void = ptr::from_mut(self).cast();
        BuildWriterEnvC {
            index: self.index,
            wt: self.wt,
            cxt: self.cxt,
            schema: self.r.schema,
            policy: self.r.policy,
            pagg: self.r.pagg,
            fill: self.fill,
            cut: self.r.cut,
            ncut: self.r.ncut,
            shared_or_meta: self.shared || self.metagen,
            total_rows: self.total_rows,
            aim: self.aim,
            budget: self.budget,
            unit_base: &raw mut self.unit_base,
            segs: &raw mut self.segs,
            lvl: self.lvl,
            nsegs: &raw mut self.nsegs,
            segcap: &raw mut self.segcap,
            segs_fixed: self.segs_fixed,
            maxruns: self.maxruns,
            peak_cb: Some(colb_peak_cb),
            room_cb: colb_room_cb,
            room_ctx: b_ptr,
        }
    }
}

pub(crate) unsafe fn sift_r3_bld_publish_dir(
    index: *mut c_void,
    segs: *mut SiftSegEntry,
    nsegs: c_int,
    stamped: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let no_roots = unsafe { crate::r3_col_ffi::shred_abi::sift_test_no_roots };
        let roots_flag = if no_roots { 0 } else { SIFT_SEG_ROOTS };
        for i in 0..nsegs as usize {
            // SAFETY: `i < nsegs`.
            unsafe { (*segs.add(i)).flags |= roots_flag };
        }
        if stamped {
            let next = unsafe { xid_op(3)? };
            for i in 0..nsegs as usize {
                let mut rx = SiftF1APgReq::sub(1)
                    .i(1, 6)
                    .p(0, unsafe { segs.add(i).cast() })
                    .u(0, next);
                unsafe { call1(3, &mut rx)? };
            }
        }
        let mut rp = SiftF1APgReq::sub(0)
            .i(1, 2)
            .p(0, index)
            .p(1, segs.cast())
            .i(2, nsegs);
        // SAFETY: publishes segments via `sift_dir_update`.
        unsafe { call1(2, &mut rp) }
    })();
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_r3_bld_init_meta(
    index: *mut c_void,
    is_empty: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let wt = unsafe {
            pg_wt_begin(
                index,
                if is_empty {
                    SIFT_WRITE_INIT
                } else {
                    SIFT_WRITE_BULK
                },
            )?
        };
        let cr = unsafe { col_rel_info(index, ptr::null_mut())? };
        let hash = unsafe { (*cr.schema).hash };
        let mut rm = SiftF1APgReq::sub(0).i(1, 1).i(2, 2).p(0, wt).u(0, hash);
        unsafe { call1(2, &mut rm)? };
        unsafe { pg_wt_finish(wt) }
    })();
    status_from_res(res, eb)
}

pub(crate) unsafe fn sift_r3_bld_segs_bound(index: *mut c_void, nsbs: u32) -> c_int {
    let Ok(cr) = (unsafe { col_rel_info(index, ptr::null_mut()) }) else {
        return SIFT_DIR_WIDE_MAX_I32;
    };
    let base = if cr.key_cut {
        SIFT_COL_BUILD_RUNS
    } else {
        u64::from(nsbs)
    };
    let tot = base.saturating_add((cr.nscope as u64).saturating_mul(SIFT_COL_BUILD_RUNS));
    tot.min(SIFT_DIR_WIDE_MAX_I32 as u64) as c_int
}

pub(super) unsafe fn colb_scan_watch(acc: *mut c_void) {
    let mut r = SiftF1APgReq::sub(2).i(1, 2).i(2, 1).p(0, acc);
    // SAFETY: sets or clears `sift_cenc_scan_hook`.
    unsafe { call1_infallible(2, &mut r) };
}

pub(super) unsafe fn colb_scan_report(
    index: *mut c_void,
    acc: *mut c_void,
) -> Result<(), SiftError> {
    let env = unsafe { build_env_info() };
    let mut rtd = SiftF1APgReq::sub(0).p(0, index);
    unsafe { call3(4, &mut rtd)? };
    let natts = rtd.i32s[2];
    let mut rdesc = SiftF1APgReq::sub(1).i(1, 0).p(0, index);
    let _ = &mut rdesc;
    // Fetch RelationGetDescr(index) via `f1_leaf_a3.c`? Wait: `f1a1_scan_leaf_name` takes TupleDesc!
    // Let's pass `index` or check `f1a1_cb_table[7]` (`f1a1_scan_leaf_name` casts ctx to TupleDesc).
    // Note `sift_col_ambeginscan` sets `scan->xs_itupdesc = RelationGetDescr(index)`, and we can
    // read `RelationGetDescr(index)` from `f1_leaf_a3.c` op 4 or let's check!
    // Actually `f1_leaf_a3.c` op 4 doesn't return `desc` pointer, let's check `f1_leaf_a2.c`!
    // Wait: we can format leaf names in Rust directly using `f1_leaf_a3.c` op 4 (`attname`) + quote_identifier!
    unsafe extern "C" fn rs_scan_leaf_name(ctx: *mut c_void, leaf: c_int) -> *const c_char {
        let mut r = SiftF1APgReq::sub(leaf + 1).p(0, ctx);
        // SAFETY: reads attribute `leaf + 1` name from `Relation`.
        unsafe { call3_infallible(4, &mut r) };
        let mut rq = SiftF1APgReq::sub(1).i(1, 0).i(2, 1).p(0, r.p[1]);
        let _ = unsafe { f1a2_try(0, &mut rq) };
        rq.p[1].cast()
    }
    unsafe extern "C" fn rs_scan_terms(
        z: f64,
        l: f64,
        raw: f64,
        out: *mut crate::r3_f1_bm_ffi::build::choices_orch::SiftCcScanTermsC,
    ) {
        if out.is_null() {
            return;
        }
        let st = sift_codec::scan_terms(z, l, raw);
        // SAFETY: `out` is writable.
        unsafe {
            *out = crate::r3_f1_bm_ffi::build::choices_orch::SiftCcScanTermsC {
                zipb: st.zipb,
                lipb: st.lipb,
                speedup: st.speedup,
                growth: st.growth,
                benefit: st.benefit,
                cost: st.cost,
            };
        }
    }
    let sum_ptr = unsafe { acc.cast::<u8>().add(env.scan_sum_off).cast() };
    let mut nlz4 = 0;
    let mut nkept = 0;
    let mut detail: *mut c_char = ptr::null_mut();
    let ok = unsafe {
        sift_rs_colb_scan_report_fmt(
            cur_mcxt(),
            natts,
            SIFT_SCAN_KINDS,
            SIFT_COL_SCAN_LEAVES,
            sum_ptr,
            rs_scan_leaf_name,
            rs_scan_terms,
            index,
            &mut nlz4,
            &mut nkept,
            &mut detail,
        )
    };
    if !ok {
        return Ok(());
    }
    let rm = unsafe { rel_meta_info(index)? };
    let inm = unsafe { CStr::from_ptr(rm.name) }.to_str().unwrap_or("");
    let det = if detail.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(detail) }.to_str().unwrap_or("")
    };
    let tot = nlz4 + nkept;
    let pl = if tot == 1 { "" } else { "s" };
    let msg = format!(
        "sift_col index \"{inm}\": compression = 'auto' takes lz4 for {nlz4} and keeps zstd for {nkept} of the {tot} text column{pl}: {det}"
    );
    let cm = crate::r3_f1_bm_ffi::root::a3_ops::cstr_of(&msg);
    let mut rl = SiftF1APgReq::sub(1)
        .i(1, 6)
        .p(0, cm.as_ptr().cast_mut().cast())
        .b(0, false);
    // SAFETY: logs DEBUG1 message.
    unsafe { call1_infallible(2, &mut rl) };
    Ok(())
}

/// C->Rust callback router for `f1_leaf_a1.c` (infallible callbacks).
///
/// # Safety
/// Called by `f1_leaf_a1.c` trampolines with valid arguments for `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a1_cb(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    u: u64,
) -> u64 {
    // SAFETY: dispatches by trampoline id registered in `f1_leaf_a1.c`.
    unsafe {
        match id {
            0 => sift_rs_gbuf_oldest(),
            2 => sift_rs_gbuf_evict_pick() as usize as u64,
            6 => u64::from(btree_probe_next_cb(a, b)),
            8 => {
                sift_colb_peak_note();
                0
            }
            14 => {
                btree_old_pgclass_cb(
                    a,
                    b as usize as u32,
                    c as usize as u32,
                    d as usize as u64,
                    u,
                );
                0
            }
            _ => 0,
        }
    }
}

/// C->Rust callback router for `f1_leaf_a1.c` (fallible callbacks).
///
/// # Safety
/// Called by `f1_leaf_a1.c` trampolines with valid arguments and `SiftErrBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a1_cb_try(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    u: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<u64, SiftError> {
        // SAFETY: dispatches by trampoline id registered in `f1_leaf_a1.c`.
        unsafe {
            match id {
                1 => {
                    adjust_indexes_impl(a, b)?;
                    Ok(0)
                }
                3 => {
                    build_cb_impl(a, b.cast(), c.cast(), d.cast())?;
                    Ok(0)
                }
                4 => {
                    price_cb_impl(a, b.cast(), c.cast(), d.cast())?;
                    Ok(0)
                }
                5 => {
                    sample_cb_impl(a, b.cast(), c.cast(), d.cast())?;
                    Ok(0)
                }
                7 => Ok(u64::from(btree_feed_next_cb(a, b)?)),
                9 => {
                    colb_segs_room(&mut *a.cast::<ColBuild>(), u as c_int)?;
                    Ok(0)
                }
                10 => Ok(u64::from(colb_spill_fits_cb(
                    f64::from_bits(u),
                    a.cast(),
                    b.cast(),
                ))),
                11 => {
                    r3_spill_run(&mut *a.cast::<ColBuild>())?;
                    Ok(0)
                }
                12 => {
                    colb_flush_batch(&mut *a.cast::<ColBuild>())?;
                    Ok(0)
                }
                13 => {
                    set_rel_pathlist_impl(a, b)?;
                    Ok(0)
                }
                _ => Ok(0),
            }
        }
    })();
    match res {
        Ok(v) => {
            if !out.is_null() {
                // SAFETY: `out` is writable.
                unsafe { *out = v };
            }
            SiftStatus::Ok
        }
        Err(e) => status_from_res(Err(e), err),
    }
}

/// Public C entrypoint `sift_col_ambuildphasename`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ambuildphasename(phase: i64) -> *mut c_char {
    // SAFETY: returns static string literal pointer as PG AM API expects.
    unsafe { sift_rs_col_ambuildphasename(phase).cast_mut() }
}

/// Public C entrypoint `sift_col_ambuild`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ambuild(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: saves/restores `sift_col_building` around `sift_rs_col_ambuild` before `pg_rs_call` raises.
    unsafe {
        let outer = build_env_info().col_building;
        let mut rmeta = SiftF1APgReq::default().p(0, index);
        call3_infallible(1, &mut rmeta);
        let mut rset = SiftF1APgReq::sub(2).i(1, 2).i(2, 0).u(0, rmeta.u32s[0]);
        call1_infallible(2, &mut rset);
        pg_rs_call(ptr::null_mut(), |eb| {
            let st = sift_rs_col_ambuild(heap, index, info, &mut out, eb);
            let mut rrst = SiftF1APgReq::sub(2).i(1, 2).i(2, 0).u(0, outer);
            call1_infallible(2, &mut rrst);
            st
        });
    }
    out
}

/// Public C entrypoint `sift_col_ambuildempty`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ambuildempty(index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_colb_init_meta(index, true, eb)
        })
    };
}

/// Public C entrypoint `sift_colb_init_meta`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colb_init_meta(index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_colb_init_meta(index, false, eb)
        })
    };
}

/// Public C entrypoint `sift_colb_publish`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colb_publish(
    index: *mut c_void,
    segs: *mut SiftSegEntry,
    nsegs: c_int,
    stamped: bool,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_colb_publish(index, segs, nsegs, stamped, eb)
        });
    }
}

/// Public C entrypoint `sift_colb_budget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colb_budget(nslots: c_int) -> usize {
    unsafe { sift_rs_colb_budget(nslots) }
}

/// Public C entrypoint `sift_colb_segs_bound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colb_segs_bound(index: *mut c_void, nsbs: u32) -> c_int {
    unsafe { sift_rs_colb_segs_bound(index, nsbs) }
}

/// Public C entrypoint `sift_scope_refuse`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_refuse(
    what: *const c_char,
    limit: f64,
    entries: u64,
    rows: u64,
    estimated: bool,
    before: f64,
    added: f64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_scope_refuse(what, limit, entries, rows, estimated, before, added, eb)
        });
    }
}

/// Public C entrypoint `sift_scope_report`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_report(
    index: *mut c_void,
    r: *const c_void,
    s: c_int,
    rows: u64,
    entries: u64,
    before: u64,
    added: u64,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_scope_report(index, r, s, rows, entries, before, added, eb)
        });
    }
}
