//! Table AM routine dispatch, utility DDL hook, RMGR registration, `sift_tbl_leaf_q`,
//! and SQL entrypoints ported from `postgres/am/table/dml.c`.

use crate::am::dml_leaves::{DropIndexSessionC, SIFT_TBL_LEGACY_RMGR_ID, SIFT_TBL_RMGR_ID};
use crate::f2::ops_vtable::SiftTableFormatOps;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, HostRel};
use sift_pg_base::backend_cell::PgBackendRaw;
use sift_pg_base::pg::{PgError, SqlCall, pg_entry};
use sift_pg_sys::pg as pg_sys;

unsafe extern "C-unwind" {
    static sift_vacuum_parallel_workers: c_int;
    fn sift_tbl_f1_init();
}

static PREV_UTILITY: PgBackendRaw<pg_sys::ProcessUtility_hook_type> = PgBackendRaw::new(None);

#[repr(C)]
struct SiftTblRelHeader {
    ops: *const SiftTableFormatOps,
}

#[repr(C)]
struct SiftTblScanHeader {
    base: pg_sys::TableScanDescData,
    ops: *const SiftTableFormatOps,
}

#[repr(C)]
struct SiftTblFetchHeader {
    base: pg_sys::IndexFetchTableData,
    ops: *const SiftTableFormatOps,
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_tbl_ops(rel: *mut HostRel) -> *const SiftTableFormatOps {
    unsafe {
        let r = rel.cast::<pg_sys::RelationData>();
        if !(*r).rd_amcache.is_null() {
            (*(*r).rd_amcache.cast::<SiftTblRelHeader>()).ops
        } else {
            let major = (crate::host::page().meta_resolve_major)(rel);
            crate::am::router::sift_tbl_ops_of_major(major)
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_routine() -> *const pg_sys::TableAmRoutine {
    let p = &raw const SIFT_TBL_METHODS.0;
    sift_pg_base::pg::externs::register_tbl_routine(p);
    p
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_tbl_rel_name(rel: *mut HostRel) -> *const c_char {
    unsafe { (*(*rel.cast::<pg_sys::RelationData>()).rd_rel).relname.data.as_ptr() }
}

#[inline]
unsafe fn r_tam(r: pg_sys::Relation) -> *const pg_sys::TableAmRoutine {
    unsafe { (*sift_tbl_ops(r.cast())).tam.cast() }
}
#[inline]
unsafe fn s_tam(s: pg_sys::TableScanDesc) -> *const pg_sys::TableAmRoutine {
    unsafe { (*(*s.cast::<SiftTblScanHeader>()).ops).tam.cast() }
}
#[inline]
unsafe fn f_tam(d: *mut pg_sys::IndexFetchTableData) -> *const pg_sys::TableAmRoutine {
    unsafe { (*(*d.cast::<SiftTblFetchHeader>()).ops).tam.cast() }
}

unsafe extern "C-unwind" fn t_slot_cb(r: pg_sys::Relation) -> *const pg_sys::TupleTableSlotOps {
    unsafe { ((*r_tam(r)).slot_callbacks.unwrap_unchecked())(r) }
}
unsafe extern "C-unwind" fn t_scan_begin(
    r: pg_sys::Relation,
    s: pg_sys::Snapshot,
    nk: c_int,
    k: *mut pg_sys::ScanKeyData,
    p: pg_sys::ParallelTableScanDesc,
    f: u32,
) -> pg_sys::TableScanDesc {
    unsafe { ((*r_tam(r)).scan_begin.unwrap_unchecked())(r, s, nk, k, p, f) }
}
unsafe extern "C-unwind" fn t_scan_end(s: pg_sys::TableScanDesc) {
    unsafe { ((*s_tam(s)).scan_end.unwrap_unchecked())(s) }
}
unsafe extern "C-unwind" fn t_scan_rescan(
    s: pg_sys::TableScanDesc,
    k: *mut pg_sys::ScanKeyData,
    sp: bool,
    as_: bool,
    sy: bool,
    pm: bool,
) {
    unsafe { ((*s_tam(s)).scan_rescan.unwrap_unchecked())(s, k, sp, as_, sy, pm) }
}
unsafe extern "C-unwind" fn t_scan_next(
    s: pg_sys::TableScanDesc,
    d: pg_sys::ScanDirection,
    sl: *mut pg_sys::TupleTableSlot,
) -> bool {
    unsafe { ((*s_tam(s)).scan_getnextslot.unwrap_unchecked())(s, d, sl) }
}
unsafe extern "C-unwind" fn t_scan_set_tidr(
    s: pg_sys::TableScanDesc,
    lo: pg_sys::ItemPointer,
    hi: pg_sys::ItemPointer,
) {
    unsafe { ((*s_tam(s)).scan_set_tidrange.unwrap_unchecked())(s, lo, hi) }
}
unsafe extern "C-unwind" fn t_scan_next_tidr(
    s: pg_sys::TableScanDesc,
    d: pg_sys::ScanDirection,
    sl: *mut pg_sys::TupleTableSlot,
) -> bool {
    unsafe { ((*s_tam(s)).scan_getnextslot_tidrange.unwrap_unchecked())(s, d, sl) }
}
unsafe extern "C-unwind" fn t_par_est(r: pg_sys::Relation) -> usize {
    unsafe { ((*r_tam(r)).parallelscan_estimate.unwrap_unchecked())(r) }
}
unsafe extern "C-unwind" fn t_par_init(r: pg_sys::Relation, p: pg_sys::ParallelTableScanDesc) -> usize {
    unsafe { ((*r_tam(r)).parallelscan_initialize.unwrap_unchecked())(r, p) }
}
unsafe extern "C-unwind" fn t_par_reinit(r: pg_sys::Relation, p: pg_sys::ParallelTableScanDesc) {
    unsafe { ((*r_tam(r)).parallelscan_reinitialize.unwrap_unchecked())(r, p) }
}
unsafe extern "C-unwind" fn t_fetch_begin(r: pg_sys::Relation) -> *mut pg_sys::IndexFetchTableData {
    unsafe {
        let ops = sift_tbl_ops(r.cast());
        let tam = (*ops).tam.cast::<pg_sys::TableAmRoutine>();
        let d = ((*tam).index_fetch_begin.unwrap_unchecked())(r).cast::<SiftTblFetchHeader>();
        (*d).ops = ops;
        &raw mut (*d).base
    }
}
unsafe extern "C-unwind" fn t_fetch_reset(d: *mut pg_sys::IndexFetchTableData) {
    unsafe { ((*f_tam(d)).index_fetch_reset.unwrap_unchecked())(d) }
}
unsafe extern "C-unwind" fn t_fetch_end(d: *mut pg_sys::IndexFetchTableData) {
    unsafe { ((*f_tam(d)).index_fetch_end.unwrap_unchecked())(d) }
}
unsafe extern "C-unwind" fn t_fetch_tup(
    d: *mut pg_sys::IndexFetchTableData,
    tid: pg_sys::ItemPointer,
    s: pg_sys::Snapshot,
    sl: *mut pg_sys::TupleTableSlot,
    ca: *mut bool,
    ad: *mut bool,
) -> bool {
    unsafe { ((*f_tam(d)).index_fetch_tuple.unwrap_unchecked())(d, tid, s, sl, ca, ad) }
}
unsafe extern "C-unwind" fn t_fetch_rv(
    r: pg_sys::Relation,
    tid: pg_sys::ItemPointer,
    s: pg_sys::Snapshot,
    sl: *mut pg_sys::TupleTableSlot,
) -> bool {
    unsafe { ((*r_tam(r)).tuple_fetch_row_version.unwrap_unchecked())(r, tid, s, sl) }
}
unsafe extern "C-unwind" fn t_tid_valid(s: pg_sys::TableScanDesc, tid: pg_sys::ItemPointer) -> bool {
    unsafe { ((*s_tam(s)).tuple_tid_valid.unwrap_unchecked())(s, tid) }
}
unsafe extern "C-unwind" fn t_latest_tid(s: pg_sys::TableScanDesc, tid: pg_sys::ItemPointer) {
    unsafe { ((*s_tam(s)).tuple_get_latest_tid.unwrap_unchecked())(s, tid) }
}
unsafe extern "C-unwind" fn t_sat_snap(
    r: pg_sys::Relation,
    sl: *mut pg_sys::TupleTableSlot,
    s: pg_sys::Snapshot,
) -> bool {
    unsafe { ((*r_tam(r)).tuple_satisfies_snapshot.unwrap_unchecked())(r, sl, s) }
}
unsafe extern "C-unwind" fn t_idx_del(r: pg_sys::Relation, ds: *mut pg_sys::TM_IndexDeleteOp) -> u32 {
    unsafe { ((*r_tam(r)).index_delete_tuples.unwrap_unchecked())(r, ds) }
}
unsafe extern "C-unwind" fn t_ins(
    r: pg_sys::Relation,
    sl: *mut pg_sys::TupleTableSlot,
    c: u32,
    o: c_int,
    b: *mut pg_sys::BulkInsertStateData,
) {
    unsafe { ((*r_tam(r)).tuple_insert.unwrap_unchecked())(r, sl, c, o, b) }
}
unsafe extern "C-unwind" fn t_ins_spec(
    r: pg_sys::Relation,
    sl: *mut pg_sys::TupleTableSlot,
    c: u32,
    o: c_int,
    b: *mut pg_sys::BulkInsertStateData,
    st: u32,
) {
    unsafe { ((*r_tam(r)).tuple_insert_speculative.unwrap_unchecked())(r, sl, c, o, b, st) }
}
unsafe extern "C-unwind" fn t_comp_spec(r: pg_sys::Relation, sl: *mut pg_sys::TupleTableSlot, st: u32, ok: bool) {
    unsafe { ((*r_tam(r)).tuple_complete_speculative.unwrap_unchecked())(r, sl, st, ok) }
}
unsafe extern "C-unwind" fn t_multi_ins(
    r: pg_sys::Relation,
    sl: *mut *mut pg_sys::TupleTableSlot,
    n: c_int,
    c: u32,
    o: c_int,
    b: *mut pg_sys::BulkInsertStateData,
) {
    unsafe { ((*r_tam(r)).multi_insert.unwrap_unchecked())(r, sl, n, c, o, b) }
}
unsafe extern "C-unwind" fn t_del(
    r: pg_sys::Relation,
    t: pg_sys::ItemPointer,
    c: u32,
    s: pg_sys::Snapshot,
    cc: pg_sys::Snapshot,
    w: bool,
    f: *mut pg_sys::TM_FailureData,
    cp: bool,
) -> pg_sys::TM_Result {
    unsafe { ((*r_tam(r)).tuple_delete.unwrap_unchecked())(r, t, c, s, cc, w, f, cp) }
}
unsafe extern "C-unwind" fn t_upd(
    r: pg_sys::Relation,
    t: pg_sys::ItemPointer,
    sl: *mut pg_sys::TupleTableSlot,
    c: u32,
    s: pg_sys::Snapshot,
    cc: pg_sys::Snapshot,
    w: bool,
    f: *mut pg_sys::TM_FailureData,
    lm: *mut pg_sys::LockTupleMode,
    ui: *mut pg_sys::TU_UpdateIndexes,
) -> pg_sys::TM_Result {
    unsafe { ((*r_tam(r)).tuple_update.unwrap_unchecked())(r, t, sl, c, s, cc, w, f, lm, ui) }
}
unsafe extern "C-unwind" fn t_lock(
    r: pg_sys::Relation,
    t: pg_sys::ItemPointer,
    s: pg_sys::Snapshot,
    sl: *mut pg_sys::TupleTableSlot,
    c: u32,
    m: pg_sys::LockTupleMode,
    wp: pg_sys::LockWaitPolicy,
    fl: u8,
    f: *mut pg_sys::TM_FailureData,
) -> pg_sys::TM_Result {
    unsafe { ((*r_tam(r)).tuple_lock.unwrap_unchecked())(r, t, s, sl, c, m, wp, fl, f) }
}
unsafe extern "C-unwind" fn t_fin_bulk(r: pg_sys::Relation, o: c_int) {
    unsafe { ((*r_tam(r)).finish_bulk_insert.unwrap_unchecked())(r, o) }
}
unsafe extern "C-unwind" fn t_set_new_fl(
    r: pg_sys::Relation,
    n: *const pg_sys::RelFileLocator,
    p: c_char,
    fx: *mut u32,
    mm: *mut u32,
) {
    unsafe {
        if let Some(ops) = crate::am::router::sift_tbl_new_file_ops(r.cast::<HostRel>().as_ref()) {
            let tam = ops.tam.cast::<pg_sys::TableAmRoutine>();
            ((*tam).relation_set_new_filelocator.unwrap_unchecked())(r, n, p, fx, mm);
        }
    }
}
unsafe extern "C-unwind" fn t_trunc(r: pg_sys::Relation) {
    unsafe { ((*r_tam(r)).relation_nontransactional_truncate.unwrap_unchecked())(r) }
}
unsafe extern "C-unwind" fn t_copy(r: pg_sys::Relation, n: *const pg_sys::RelFileLocator) {
    unsafe { ((*r_tam(r)).relation_copy_data.unwrap_unchecked())(r, n) }
}
unsafe extern "C-unwind" fn t_cluster(
    o: pg_sys::Relation,
    n: pg_sys::Relation,
    oi: pg_sys::Relation,
    us: bool,
    ox: u32,
    xc: *mut u32,
    mc: *mut u32,
    nt: *mut f64,
    tv: *mut f64,
    trd: *mut f64,
) {
    unsafe { ((*r_tam(n)).relation_copy_for_cluster.unwrap_unchecked())(o, n, oi, us, ox, xc, mc, nt, tv, trd) }
}
unsafe extern "C-unwind" fn t_vac(
    r: pg_sys::Relation,
    params: *mut pg_sys::VacuumParams,
    bs: pg_sys::BufferAccessStrategy,
) {
    unsafe { ((*r_tam(r)).relation_vacuum.unwrap_unchecked())(r, params, bs) }
}
unsafe extern "C-unwind" fn t_ana_blk(s: pg_sys::TableScanDesc, rs: *mut pg_sys::ReadStream) -> bool {
    unsafe { ((*s_tam(s)).scan_analyze_next_block.unwrap_unchecked())(s, rs) }
}
unsafe extern "C-unwind" fn t_ana_tup(
    s: pg_sys::TableScanDesc,
    xmin: u32,
    lr: *mut f64,
    dr: *mut f64,
    sl: *mut pg_sys::TupleTableSlot,
) -> bool {
    unsafe { ((*s_tam(s)).scan_analyze_next_tuple.unwrap_unchecked())(s, xmin, lr, dr, sl) }
}
unsafe extern "C-unwind" fn t_idx_build(
    t: pg_sys::Relation,
    i: pg_sys::Relation,
    ii: *mut pg_sys::IndexInfo,
    as_: bool,
    av: bool,
    pr: bool,
    sb: u32,
    nb: u32,
    cb: pg_sys::IndexBuildCallback,
    cs: *mut c_void,
    s: pg_sys::TableScanDesc,
) -> f64 {
    unsafe { ((*r_tam(t)).index_build_range_scan.unwrap_unchecked())(t, i, ii, as_, av, pr, sb, nb, cb, cs, s) }
}
unsafe extern "C-unwind" fn t_idx_val(
    t: pg_sys::Relation,
    i: pg_sys::Relation,
    ii: *mut pg_sys::IndexInfo,
    s: pg_sys::Snapshot,
    st: *mut pg_sys::ValidateIndexState,
) {
    unsafe { ((*r_tam(t)).index_validate_scan.unwrap_unchecked())(t, i, ii, s, st) }
}
unsafe extern "C-unwind" fn t_rel_sz(r: pg_sys::Relation, f: pg_sys::ForkNumber) -> u64 {
    unsafe { pg_sys::table_block_relation_size(r, f) }
}
unsafe extern "C-unwind" fn t_needs_toast(_r: pg_sys::Relation) -> bool {
    false
}
unsafe extern "C-unwind" fn t_est_sz(r: pg_sys::Relation, aw: *mut i32, p: *mut u32, t: *mut f64, av: *mut f64) {
    unsafe { ((*r_tam(r)).relation_estimate_size.unwrap_unchecked())(r, aw, p, t, av) }
}
unsafe extern "C-unwind" fn t_bmp_tup(
    s: pg_sys::TableScanDesc,
    sl: *mut pg_sys::TupleTableSlot,
    rc: *mut bool,
    lp: *mut u64,
    ep: *mut u64,
) -> bool {
    unsafe { ((*s_tam(s)).scan_bitmap_next_tuple.unwrap_unchecked())(s, sl, rc, lp, ep) }
}
unsafe extern "C-unwind" fn t_samp_blk(s: pg_sys::TableScanDesc, st: *mut pg_sys::SampleScanState) -> bool {
    unsafe { ((*s_tam(s)).scan_sample_next_block.unwrap_unchecked())(s, st) }
}
unsafe extern "C-unwind" fn t_samp_tup(
    s: pg_sys::TableScanDesc,
    st: *mut pg_sys::SampleScanState,
    sl: *mut pg_sys::TupleTableSlot,
) -> bool {
    unsafe { ((*s_tam(s)).scan_sample_next_tuple.unwrap_unchecked())(s, st, sl) }
}

struct SyncTableAm(pg_sys::TableAmRoutine);
unsafe impl Sync for SyncTableAm {}

static SIFT_TBL_METHODS: SyncTableAm = SyncTableAm(pg_sys::TableAmRoutine {
    type_: pg_sys::NodeTag::T_TableAmRoutine,
    slot_callbacks: Some(t_slot_cb),
    scan_begin: Some(t_scan_begin),
    scan_end: Some(t_scan_end),
    scan_rescan: Some(t_scan_rescan),
    scan_getnextslot: Some(t_scan_next),
    scan_set_tidrange: Some(t_scan_set_tidr),
    scan_getnextslot_tidrange: Some(t_scan_next_tidr),
    parallelscan_estimate: Some(t_par_est),
    parallelscan_initialize: Some(t_par_init),
    parallelscan_reinitialize: Some(t_par_reinit),
    index_fetch_begin: Some(t_fetch_begin),
    index_fetch_reset: Some(t_fetch_reset),
    index_fetch_end: Some(t_fetch_end),
    index_fetch_tuple: Some(t_fetch_tup),
    tuple_fetch_row_version: Some(t_fetch_rv),
    tuple_tid_valid: Some(t_tid_valid),
    tuple_get_latest_tid: Some(t_latest_tid),
    tuple_satisfies_snapshot: Some(t_sat_snap),
    index_delete_tuples: Some(t_idx_del),
    tuple_insert: Some(t_ins),
    tuple_insert_speculative: Some(t_ins_spec),
    tuple_complete_speculative: Some(t_comp_spec),
    multi_insert: Some(t_multi_ins),
    tuple_delete: Some(t_del),
    tuple_update: Some(t_upd),
    tuple_lock: Some(t_lock),
    finish_bulk_insert: Some(t_fin_bulk),
    relation_set_new_filelocator: Some(t_set_new_fl),
    relation_nontransactional_truncate: Some(t_trunc),
    relation_copy_data: Some(t_copy),
    relation_copy_for_cluster: Some(t_cluster),
    relation_vacuum: Some(t_vac),
    scan_analyze_next_block: Some(t_ana_blk),
    scan_analyze_next_tuple: Some(t_ana_tup),
    index_build_range_scan: Some(t_idx_build),
    index_validate_scan: Some(t_idx_val),
    relation_size: Some(t_rel_sz),
    relation_needs_toast_table: Some(t_needs_toast),
    relation_estimate_size: Some(t_est_sz),
    scan_bitmap_next_tuple: Some(t_bmp_tup),
    scan_sample_next_block: Some(t_samp_blk),
    scan_sample_next_tuple: Some(t_samp_tup),
    relation_toast_am: None,
    relation_fetch_toast_slice: None,
});

unsafe extern "C" fn tbl_redo(_record: *mut pg_sys::XLogReaderState) {}
unsafe extern "C" fn tbl_rm_desc(buf: pg_sys::StringInfo, record: *mut pg_sys::XLogReaderState) {
    unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        crate::am::wal::sift_tbl_wal_rm_desc(PgRef::from_raw(buf.cast()), PgRef::from_raw(record.cast()));
    }
}
unsafe extern "C" fn tbl_rm_identify(info: u8) -> *const c_char {
    crate::am::wal::sift_tbl_wal_rm_identify(info)
}
unsafe extern "C" fn tbl_rm_decode(ctx: *mut c_void, buf: *mut c_void) {
    unsafe {
        use sift_pg_base::pg::borrow::PgRef;
        crate::am::wal::sift_tbl_wal_rm_decode(PgRef::from_raw(ctx.cast()), PgRef::from_raw(buf.cast()));
    }
}

fn tbl_rmgr(name: *const c_char) -> pg_sys::RmgrData {
    pg_sys::RmgrData {
        rm_name: name,
        rm_redo: Some(tbl_redo),
        rm_desc: Some(tbl_rm_desc),
        rm_identify: Some(tbl_rm_identify),
        rm_startup: None,
        rm_cleanup: None,
        rm_mask: None,
        rm_decode: Some(tbl_rm_decode),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_tbl_init() {
    sift_pg_base::pg::externs::register_tbl_routine(&raw const SIFT_TBL_METHODS.0);
    unsafe {
        let cur = tbl_rmgr(c"sift_table".as_ptr());
        let leg = tbl_rmgr(c"sift_table_legacy".as_ptr());
        sift_tbl_f1_init();
        crate::f2::api_ddl::sift_tbl_v2_init();
        sift_tbl_utility_init();
        if !pg_sys::process_shared_preload_libraries_in_progress {
            return;
        }
        pg_sys::RegisterCustomRmgr(SIFT_TBL_RMGR_ID, &raw const cur);
        pg_sys::RegisterCustomRmgr(SIFT_TBL_LEGACY_RMGR_ID, &raw const leg);
        crate::am::wal::sift_tbl_wal_set_active(true);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_tbl_priced_index_cost(
    root: *mut pg_sys::PlannerInfo,
    path: *mut pg_sys::IndexPath,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
    price: unsafe extern "C-unwind" fn(*mut pg_sys::PlannerInfo, *const pg_sys::IndexPath, f64, f64) -> f64,
) {
    unsafe {
        let am = pg_sys::GetIndexAmRoutineByAmId((*(*path).indexinfo).relam, false);
        ((*am).amcostestimate.unwrap_unchecked())(
            root,
            path,
            loop_count,
            startup,
            total,
            selectivity,
            correlation,
            pages,
        );
        let est = crate::row::cost_opts::sift_rs_tbl_clamp_row_est((*selectivity) * (*(*(*path).indexinfo).rel).tuples);
        *total += price(root, path, est, *correlation);
        pg_sys::pfree(am.cast());
    }
}

pub(crate) unsafe fn tbl_utility_next(
    ps: *mut pg_sys::PlannedStmt,
    q: *const c_char,
    ro: bool,
    cx: pg_sys::ProcessUtilityContext,
    p: pg_sys::ParamListInfo,
    e: *mut pg_sys::QueryEnvironment,
    d: *mut pg_sys::DestReceiver,
    qc: *mut pg_sys::QueryCompletion,
) {
    unsafe {
        let next = (*PREV_UTILITY.as_ptr()).unwrap_or(pg_sys::standard_ProcessUtility);
        next(ps, q, ro, cx, p, e, d, qc);
    }
}

unsafe fn tbl_utility_ddl(
    ps: *mut pg_sys::PlannedStmt,
    q: *const c_char,
    ro: bool,
    cx: pg_sys::ProcessUtilityContext,
    p: pg_sys::ParamListInfo,
    e: *mut pg_sys::QueryEnvironment,
    d: *mut pg_sys::DestReceiver,
    qc: *mut pg_sys::QueryCompletion,
) {
    unsafe {
        let parse = (*ps).utilityStmt;
        let mut sess = DropIndexSessionC {
            heap: pg_sys::LockRelId { relId: 0, dbId: 0 },
            index: pg_sys::LockRelId { relId: 0, dbId: 0 },
            changed: ptr::null_mut(),
        };
        use sift_pg_base::pg::borrow::PgRef;
        if !parse.is_null() && (*parse).type_ == pg_sys::NodeTag::T_DropStmt {
            let ds = parse.cast::<pg_sys::DropStmt>();
            if (*ds).concurrent && (*ds).removeType == pg_sys::ObjectType::OBJECT_INDEX {
                pg_sys::PreventInTransactionBlock(
                    cx == pg_sys::ProcessUtilityContext::PROCESS_UTILITY_TOPLEVEL,
                    c"DROP INDEX CONCURRENTLY".as_ptr(),
                );
                crate::am::util::sift_tbl_prepare_drop_indexes_rs(
                    PgRef::from_raw(ds.cast()),
                    PgRef::from_raw((&raw mut sess).cast()),
                );
            }
        }
        if sess.heap.relId == 0 {
            crate::am::utility_pg::sift_tbl_utility_run_entry(
                PgRef::from_raw(ps.cast()),
                PgRef::from_raw(parse.cast()),
                PgRef::from_raw(q.cast_mut()),
                ro,
                cx.0 as c_int,
                PgRef::from_raw(p.cast()),
                PgRef::from_raw(e.cast()),
                PgRef::from_raw(d.cast()),
                PgRef::from_raw(qc.cast()),
            );
            return;
        }
        pg_sys::LockRelationIdForSession(&raw mut sess.heap, pg_sys::ShareUpdateExclusiveLock as i32);
        pg_sys::LockRelationIdForSession(&raw mut sess.index, pg_sys::ShareUpdateExclusiveLock as i32);
        let mut committed = false;
        let mut slocked = true;
        let drop_res = sift_pg_base::pg::guard(|| {
            pg_sys::PopActiveSnapshot();
            pg_sys::CommitTransactionCommand();
            committed = true;
            pg_sys::StartTransactionCommand();
            pg_sys::CurrentMemoryContext = pg_sys::PortalContext;
            pg_sys::EnsurePortalSnapshotExists();
            crate::am::utility_pg::sift_tbl_utility_run_entry(
                PgRef::from_raw(ps.cast()),
                PgRef::from_raw(parse.cast()),
                PgRef::from_raw(q.cast_mut()),
                ro,
                cx.0 as c_int,
                PgRef::from_raw(p.cast()),
                PgRef::from_raw(e.cast()),
                PgRef::from_raw(d.cast()),
                PgRef::from_raw(qc.cast()),
            );
        });
        let finish_res = match drop_res {
            Ok(()) => sift_pg_base::pg::guard(|| {
                if !sess.changed.is_null() {
                    for i in 0..(*sess.changed).length as usize {
                        let b = (*(*sess.changed).elements.add(i)).ptr_value.cast::<pg_sys::List>();
                        if !b.is_null() && (*b).length > 0 {
                            let mut oid = (*(*b).elements).oid_value;
                            crate::am::utility_pg::sift_tbl_wake_oids(PgRef::from_raw(&raw mut oid), 1);
                        }
                    }
                }
            }),
            Err(err) => {
                if committed {
                    pg_sys::InterruptHoldoffCount += 1;
                    slocked = false;
                    sift_pg_base::kept::keep_err(sift_pg_base::pg::guard(|| {
                        pg_sys::AbortCurrentTransaction();
                        pg_sys::StartTransactionCommand();
                        crate::am::util::sift_rs_tbl_drop_restore(
                            sess.heap.relId,
                            sess.index.relId,
                            PgRef::from_raw(sess.changed.cast()),
                        );
                        pg_sys::CommitTransactionCommand();
                    }));
                    pg_sys::InterruptHoldoffCount -= 1;
                    if pg_sys::InterruptPending != 0 && pg_sys::InterruptHoldoffCount == 0 {
                        pg_sys::ProcessInterrupts();
                    }
                }
                Err(err)
            }
        };
        if !sess.changed.is_null() {
            pg_sys::list_free_deep(sess.changed);
        }
        if slocked {
            pg_sys::UnlockRelationIdForSession(&raw mut sess.index, pg_sys::ShareUpdateExclusiveLock as i32);
            pg_sys::UnlockRelationIdForSession(&raw mut sess.heap, pg_sys::ShareUpdateExclusiveLock as i32);
        }
        if let Err(err) = finish_res {
            sift_pg_base::pg::error::callback_result(Err::<(), _>(sift_host::SiftError::from(err)));
        }
    }
}

unsafe extern "C-unwind" fn tbl_utility(
    ps: *mut pg_sys::PlannedStmt,
    q: *const c_char,
    ro: bool,
    cx: pg_sys::ProcessUtilityContext,
    p: pg_sys::ParamListInfo,
    e: *mut pg_sys::QueryEnvironment,
    d: *mut pg_sys::DestReceiver,
    qc: *mut pg_sys::QueryCompletion,
) {
    unsafe {
        if sift_tbl_leaf_q(34, (*ps).utilityStmt.cast(), ptr::null(), 0) == 0 && sift_vacuum_parallel_workers == 0 {
            tbl_utility_next(ps, q, ro, cx, p, e, d, qc);
        } else {
            tbl_utility_ddl(ps, q, ro, cx, p, e, d, qc);
        }
    }
}

pub unsafe fn sift_tbl_utility_init() {
    unsafe {
        *PREV_UTILITY.as_ptr() = pg_sys::ProcessUtility_hook;
        pg_sys::ProcessUtility_hook = Some(tbl_utility);
    }
}

unsafe extern "C-unwind" fn wake_reindexed_tramp(ev: pg_sys::XactEvent, _arg: *mut c_void) {
    crate::am::utility::sift_tbl_wake_reindexed_cb(ev.0 as c_int);
}

const SIFT_XSTAT_COMMITTED: i64 = 1;
const SIFT_XSTAT_NOT_SEEN: i64 = 2;
const SIFT_XSTAT_ABORTED: i64 = 3;
const SIFT_XSTAT_SELF: i64 = 4;
const SIFT_XSTAT_RUNNING: i64 = 5;

#[inline]
unsafe fn xid_foreign_status(xid: u32) -> i64 {
    unsafe {
        if pg_sys::TransactionIdIsInProgress(xid) {
            SIFT_XSTAT_RUNNING
        } else if pg_sys::TransactionIdDidCommit(xid) {
            SIFT_XSTAT_COMMITTED
        } else {
            SIFT_XSTAT_ABORTED
        }
    }
}

#[inline]
unsafe fn xid_dirty_status(xid: u32) -> i64 {
    unsafe { if pg_sys::TransactionIdIsCurrentTransactionId(xid) { SIFT_XSTAT_SELF } else { xid_foreign_status(xid) } }
}

#[inline]
unsafe fn xid_mvcc_status(xid: u32, snap: pg_sys::Snapshot, has_own_xid: bool) -> i64 {
    unsafe {
        if has_own_xid && pg_sys::TransactionIdIsCurrentTransactionId(xid) {
            return SIFT_XSTAT_SELF;
        }
        if pg_sys::XidInMVCCSnapshot(xid, snap) {
            return SIFT_XSTAT_NOT_SEEN;
        }
        if pg_sys::TransactionIdDidCommit(xid) { SIFT_XSTAT_COMMITTED } else { SIFT_XSTAT_ABORTED }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_tbl_leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        match op {
            24 => {
                if i0 != 0 {
                    pg_sys::RegisterXactCallback(Some(wake_reindexed_tramp), ptr::null_mut());
                } else {
                    pg_sys::UnregisterXactCallback(Some(wake_reindexed_tramp), ptr::null_mut());
                }
                0
            }
            34 => {
                if p0.is_null() {
                    return 0;
                }
                let tag = (*p0.cast::<pg_sys::Node>()).type_;
                let ts = [
                    pg_sys::NodeTag::T_AlterTableStmt,
                    pg_sys::NodeTag::T_AlterObjectSchemaStmt,
                    pg_sys::NodeTag::T_CreateStmt,
                    pg_sys::NodeTag::T_DiscardStmt,
                    pg_sys::NodeTag::T_DropStmt,
                    pg_sys::NodeTag::T_IndexStmt,
                    pg_sys::NodeTag::T_ReindexStmt,
                    pg_sys::NodeTag::T_TruncateStmt,
                    pg_sys::NodeTag::T_VacuumStmt,
                    pg_sys::NodeTag::T_ClusterStmt,
                    pg_sys::NodeTag::T_RenameStmt,
                ];
                for (k, &t) in ts.iter().enumerate() {
                    if tag == t {
                        return (k + 1) as u64;
                    }
                }
                0
            }
            200 => {
                let sub = (i0 & 15) as u32;
                let arg = ((i0 as u64) >> 4) as u32;
                match sub {
                    0 => xid_dirty_status(arg) as u64,
                    1 => xid_mvcc_status(arg, p0.cast_mut().cast(), !p1.is_null()) as u64,
                    2 => {
                        let st = p1 as usize as i64;
                        let snap = p0.cast::<pg_sys::SnapshotData>();
                        u64::from(st == SIFT_XSTAT_COMMITTED || (st == SIFT_XSTAT_SELF && arg < (*snap).curcid))
                    }
                    _ => u64::from(
                        pg_sys::TransactionIdIsCurrentTransactionId(arg) || pg_sys::TransactionIdDidCommit(arg),
                    ),
                }
            }
            216 => {
                let msg = sift_pg_base::cstr::cstr_lossy(p0.cast()).into_owned();
                sift_pg_base::pg::error::callback_result(Err::<(), _>(sift_host::SiftError::invariant(msg)));
                0
            }
            _ => 0,
        }
    }
}

/* ---- SQL entrypoints ---- */

#[inline]
fn fc_pg_ref<'a>(call: &'a SqlCall<'a>) -> Option<sift_pg_base::pg::borrow::PgRef<'a, HostCallInfo>> {
    unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(call.host().as_ptr()) }
}

#[pg_entry(sql)]
pub fn sift_table_handler(_call: SqlCall<'_>) -> Result<u64, PgError> {
    Ok(sift_tbl_routine() as u64)
}

#[pg_entry(sql)]
pub fn sift_table_paths_trg(call: SqlCall<'_>) -> Result<u64, PgError> {
    Ok(crate::am::leaf::sift_tbl_paths_trg_rs(fc_pg_ref(&call)).map_or(0, |p| p.as_ptr() as u64))
}

#[pg_entry(sql)]
pub fn sift_tbl_rmgr_registered(_call: SqlCall<'_>) -> Result<bool, PgError> {
    Ok(crate::am::wal::sift_tbl_rmgr_active())
}

#[pg_entry(sql)]
pub fn sift_tblref_in(call: SqlCall<'_>) -> Result<Option<u32>, PgError> {
    use sift_pg_base::pg::borrow::PgRef;
    let input = call.value::<u64>(0) as *mut c_char;
    let ctx = unsafe { (*call.host().as_ptr().cast::<pg_sys::FunctionCallInfoBaseData>()).context };
    let mut is_null = false;
    let oid = unsafe {
        crate::am::leaf::sift_tblref_in_rs(PgRef::from_raw(input), PgRef::from_raw(ctx.cast()), Some(&mut is_null))
    };
    Ok((!is_null).then_some(oid))
}

#[pg_entry(sql)]
pub fn sift_tblref_out(call: SqlCall<'_>) -> Result<u64, PgError> {
    let arg = call.value::<u64>(0) as usize;
    Ok(sift_pg_base::pg::guard(|| unsafe { pg_sys::DirectFunctionCall1Coll(Some(pg_sys::regclassout), 0, arg) })?
        as u64)
}

#[pg_entry(sql)]
pub fn sift_table_option_values_trg(call: SqlCall<'_>) -> Result<u64, PgError> {
    Ok(crate::am::leaf::sift_table_option_values_trg_rs(fc_pg_ref(&call)).map_or(0, |p| p.as_ptr() as u64))
}

#[pg_entry(sql)]
pub fn sift_table_option_names(_call: SqlCall<'_>) -> Result<u64, PgError> {
    let Some(ops) = crate::am::router::sift_tbl_ops_for_new() else {
        return Ok(0);
    };
    Ok(sift_pg_base::pg::guard(|| unsafe { ops.option_names.map_or(0, |f| f()) })? as u64)
}

#[pg_entry(sql)]
pub fn sift_table_options(call: SqlCall<'_>) -> Result<u64, PgError> {
    let oid = call.value::<u32>(0);
    crate::am::leaf::sift_table_options_rs(fc_pg_ref(&call), oid);
    Ok(0)
}

#[pg_entry(sql)]
pub fn sift_table_set_option(call: SqlCall<'_>) -> Result<(), PgError> {
    use sift_pg_base::pg::borrow::PgRef;
    if call.is_null(0) || call.is_null(1) {
        return Err(PgError::new(
            sift_pg_base::pg::SqlState::new(b"22004"),
            "the table and the name of the option must not be NULL",
        ));
    }
    if call.is_null(2) {
        return Err(PgError::new(sift_pg_base::pg::SqlState::new(b"22004"), "the value of an option must not be NULL")
            .hint("sift.table_reset_option takes the option off the table."));
    }
    let oid = call.value::<u32>(0);
    let name = sift_pg_base::pg::guard(|| unsafe {
        pg_sys::text_to_cstring(pg_sys::pg_detoast_datum_packed(call.value::<u64>(1) as *mut pg_sys::varlena))
    })?;
    let val = sift_pg_base::pg::guard(|| unsafe {
        pg_sys::text_to_cstring(pg_sys::pg_detoast_datum_packed(call.value::<u64>(2) as *mut pg_sys::varlena))
    })?;
    unsafe { crate::am::opts_orch::sift_tbl_set_option_rs(oid, PgRef::from_raw(name), PgRef::from_raw(val)) };
    Ok(())
}

#[pg_entry(sql)]
pub fn sift_table_reset_option(call: SqlCall<'_>) -> Result<(), PgError> {
    use sift_pg_base::pg::borrow::PgRef;
    if call.is_null(0) {
        return Err(PgError::new(sift_pg_base::pg::SqlState::new(b"22004"), "the table must not be NULL"));
    }
    let oid = call.value::<u32>(0);
    let name = if call.is_null(1) {
        ptr::null_mut()
    } else {
        sift_pg_base::pg::guard(|| unsafe {
            pg_sys::text_to_cstring(pg_sys::pg_detoast_datum_packed(call.value::<u64>(1) as *mut pg_sys::varlena))
        })?
    };
    unsafe { crate::am::opts_orch::sift_tbl_reset_option_rs(oid, PgRef::from_raw(name)) };
    Ok(())
}

#[pg_entry(sql)]
pub fn sift_table_get_option(call: SqlCall<'_>) -> Result<u64, PgError> {
    use sift_pg_base::pg::borrow::PgRef;
    let oid = call.value::<u32>(0);
    let name = sift_pg_base::pg::guard(|| unsafe {
        pg_sys::text_to_cstring(pg_sys::pg_detoast_datum_packed(call.value::<u64>(1) as *mut pg_sys::varlena))
    })?;
    Ok(unsafe { crate::am::opts_orch::sift_tbl_opt_stored_rs(oid, PgRef::from_raw(name), true) }
        .map_or(0, |p| p.as_ptr() as u64))
}

#[pg_entry(sql)]
pub fn sift_table_option_stored(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    use sift_pg_base::pg::borrow::PgRef;
    let oid = call.value::<u32>(0);
    let name = sift_pg_base::pg::guard(|| unsafe {
        pg_sys::text_to_cstring(pg_sys::pg_detoast_datum_packed(call.value::<u64>(1) as *mut pg_sys::varlena))
    })?;
    Ok(unsafe { crate::am::opts_orch::sift_tbl_opt_stored_rs(oid, PgRef::from_raw(name), false) }
        .map(|p| p.as_ptr() as u64))
}

#[pg_entry(sql)]
pub fn sift_derived_ddl(call: SqlCall<'_>) -> Result<Option<u64>, PgError> {
    crate::am::utility_pg::sift_tbl_derived_ddl_entry(Some(call.host()));
    Ok(None)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_row_pack_policy(call: SqlCall<'_>) -> Result<i32, PgError> {
    Ok(crate::row::pack::sift_rs_row_pack_set_policy(call.value::<i32>(0)))
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_row_pack_stats(call: SqlCall<'_>) -> Result<u64, PgError> {
    let (mut b, mut r, mut e) = (0u64, 0u64, 0u64);
    crate::row::pack::sift_rs_row_pack_get_stats(call.value::<bool>(0), Some(&mut b), Some(&mut r), Some(&mut e));
    let s = format!("{b} {r} {e}\0");
    Ok(sift_pg_base::pg::guard(|| unsafe { pg_sys::cstring_to_text(s.as_ptr().cast()) })? as u64)
}

#[cfg(feature = "testing")]
#[pg_entry(sql)]
pub fn sift_test_f2_row_pack_parts(call: SqlCall<'_>) -> Result<u64, PgError> {
    let p = crate::row::leaf::sift_test_f2_row_pack_parts_rs(call.value::<u32>(0));
    let ptr = p.map_or(c"".as_ptr(), |r| r.as_ptr().cast_const());
    Ok(sift_pg_base::pg::guard(|| unsafe { pg_sys::cstring_to_text(ptr) })? as u64)
}
