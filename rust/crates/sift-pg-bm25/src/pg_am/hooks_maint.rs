//! Staging hooks, maintenance ops, planner hooks, and SQL entry bridge ported from `postgres/am/text/wbuf.c`.

use super::*;
use crate::SiftSegEntry;
use crate::bm25::RowIsDead;
use crate::planner_maintenance::exports::{
    bm25_bd_imm_cb, bm25_join_paths, bm25_refresh_dead_cb, bm25_rel_paths, bm25_run_step, bm25_stage_subxact,
    merge_locked, merge_next, promote_next, sift_bm25_report_exhaustion, sift_wbuf_bulkdelete, sift_wbuf_seal,
    sift_wbuf_seal_vacuum,
};
use crate::planner_maintenance::exports_plan::{bm25_plan_count_cb, bm25_plan_scan_cb, sift_finish_plan};
use crate::planner_maintenance::hook_callbacks::{
    sift_rs_bm25_score_planner_prep, sift_rs_bm25_stage_event, sift_rs_bm25_upper_paths,
};
use core::cell::{Cell, UnsafeCell};
use sift_abi::HostMaintOps;
use sift_pg_base::abi::engine::SIFT_WK_BM25_READ_PROMOTE;
use sift_pg_base::pg::{PgError, SqlCall};
use sift_pg_sys::pg::{
    self, CustomPathMethods, CustomScanMethods, DestReceiver, ErrorContextCallback, IndexBulkDeleteCallback,
    IndexBulkDeleteResult, IndexVacuumInfo, JoinPathExtraData, JoinType, ModifyTable, NodeTag, OnConflictAction,
    ParamListInfo, Plan, PlannedStmt, PlannerInfo, ProcessUtilityContext, Query, QueryCompletion, QueryDesc,
    QueryEnvironment, RTEKind, RangeTblEntry, RelOptInfo, RelOptKind, UpperRelationKind,
};

const SIFT_PAGE_EDIT_BYTES: usize = 232;

#[unsafe(no_mangle)]
pub static sift_test_wbuf_narrow: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
#[unsafe(no_mangle)]
pub static sift_filter_pushdown: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(1);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_build_peak: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_page_text: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fail_merge: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fail_who: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_phase_gate: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

#[repr(transparent)]
pub struct SyncMethods<T>(pub T);
// SAFETY: PG CustomPathMethods / CustomScanMethods / SiftMaintOps are immutable read-only tables of static pointers.
unsafe impl<T> Sync for SyncMethods<T> {}

thread_local! {
    static PG_B_SPECULATING: Cell<c_int> = const { Cell::new(0) };
    static PG_B_ED: UnsafeCell<[u64; SIFT_PAGE_EDIT_BYTES / 8]> = const { UnsafeCell::new([0u64; SIFT_PAGE_EDIT_BYTES / 8]) };
    static WORKER_ERRCTX: UnsafeCell<ErrorContextCallback> = const {
        UnsafeCell::new(ErrorContextCallback { previous: ptr::null_mut(), callback: None, arg: ptr::null_mut() })
    };
    static PREV_UTILITY: Cell<pg::ProcessUtility_hook_type> = const { Cell::new(None) };
    static PREV_PATHLIST: Cell<pg::set_rel_pathlist_hook_type> = const { Cell::new(None) };
    static PREV_JOIN: Cell<pg::set_join_pathlist_hook_type> = const { Cell::new(None) };
    static PREV_UPPER: Cell<pg::create_upper_paths_hook_type> = const { Cell::new(None) };
}

pub(super) fn pg_b_speculating() -> c_int {
    PG_B_SPECULATING.with(Cell::get)
}

pub(super) fn pg_b_ed_with<R>(f: impl FnOnce(&mut [u64; SIFT_PAGE_EDIT_BYTES / 8]) -> R) -> R {
    // SAFETY: backend thread-local page edit buffer is non-reentrant and 8-byte aligned.
    PG_B_ED.with(|c| f(unsafe { &mut *c.get() }))
}

pub(super) fn worker_errctx_with<R>(f: impl FnOnce(&mut ErrorContextCallback) -> R) -> R {
    // SAFETY: backend thread-local worker error context is non-reentrant.
    WORKER_ERRCTX.with(|c| f(unsafe { &mut *c.get() }))
}

#[repr(C)]
struct SiftMaintOpsC {
    name: *const c_char,
    worker: u32,
    step_lock: pg::LOCKMODE,
    vacuum_to_fixed_point: bool,
    vacuum_budget: bool,
    force_seals: bool,
    is_index: Option<extern "C" fn(*mut HostRel) -> bool>,
    seal: Option<extern "C" fn(&HostRel, bool) -> u64>,
    promote_next: Option<extern "C" fn(&HostRel, bool, Option<&mut u64>) -> c_int>,
    merge_next: Option<extern "C" fn(&HostRel, bool, c_int, bool, Option<&mut u64>) -> c_int>,
    merge_locked: Option<extern "C" fn(&HostRel, bool) -> c_int>,
    bulkdelete_immutable: Option<
        extern "C" fn(*mut HostRel, *const SiftSegEntry, Option<RowIsDead>, *mut u8, *mut IndexBulkDeleteResult),
    >,
    bulkdelete_wbuf: Option<
        extern "C" fn(*mut HostRel, *const SiftSegEntry, Option<RowIsDead>, *mut u8, *mut IndexBulkDeleteResult),
    >,
    bulkdelete_tomb: *const u8,
    vacuum_truncate: Option<extern "C" fn(*mut HostRel) -> bool>,
    vacuum_rotate: *const u8,
    vacuum_seal: Option<extern "C" fn(&HostRel) -> u64>,
    vacuum_refresh: Option<extern "C" fn(&HostRel)>,
    vacuum_net: *const u8,
    vacuum_heap: *const u8,
    vacuum_log: *const u8,
    vacuum_skipped: *const u8,
    vacuum_done: *const u8,
    rewrite_due: *const u8,
    switching: *const u8,
    switched: *const u8,
    relocated: *const u8,
    rewrite_all: *const u8,
}

static BM25_OPS: SyncMethods<SiftMaintOpsC> = SyncMethods(SiftMaintOpsC {
    name: c"sift".as_ptr(),
    worker: SIFT_WK_BM25_READ_PROMOTE as u32,
    step_lock: pg::RowExclusiveLock as pg::LOCKMODE,
    vacuum_to_fixed_point: true,
    vacuum_budget: true,
    force_seals: false,
    is_index: Some(is_sift_rel),
    seal: Some(sift_wbuf_seal),
    promote_next: Some(promote_next),
    merge_next: Some(merge_next),
    merge_locked: Some(merge_locked),
    bulkdelete_immutable: Some(bd_imm_wrap),
    bulkdelete_wbuf: Some(bd_wbuf_wrap),
    bulkdelete_tomb: ptr::null(),
    vacuum_truncate: Some(vac_trunc),
    vacuum_rotate: ptr::null(),
    vacuum_seal: Some(sift_wbuf_seal_vacuum),
    vacuum_refresh: Some(bm25_refresh_dead_cb),
    vacuum_net: ptr::null(),
    vacuum_heap: ptr::null(),
    vacuum_log: ptr::null(),
    vacuum_skipped: ptr::null(),
    vacuum_done: ptr::null(),
    rewrite_due: ptr::null(),
    switching: ptr::null(),
    switched: ptr::null(),
    relocated: ptr::null(),
    rewrite_all: ptr::null(),
});

#[unsafe(no_mangle)]
pub static sift_scan_path_methods: SyncMethods<CustomPathMethods> = SyncMethods(CustomPathMethods {
    CustomName: c"Sift BM25 Search".as_ptr(),
    PlanCustomPath: Some(bm25_plan_scan_tramp),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_count_path_methods: SyncMethods<CustomPathMethods> = SyncMethods(CustomPathMethods {
    CustomName: c"Sift BM25 Count".as_ptr(),
    PlanCustomPath: Some(bm25_plan_count_tramp),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_scan_plan_methods: SyncMethods<CustomScanMethods> = SyncMethods(CustomScanMethods {
    CustomName: c"Sift BM25 Search".as_ptr(),
    CreateCustomScanState: Some(sift_create_scan_state),
});

#[unsafe(no_mangle)]
pub static sift_count_plan_methods: SyncMethods<CustomScanMethods> = SyncMethods(CustomScanMethods {
    CustomName: c"Sift BM25 Count".as_ptr(),
    CreateCustomScanState: Some(sift_create_scan_state),
});

unsafe extern "C" {
    static sift_fallback_plan_methods: CustomScanMethods;
    static sift_agg_plan_methods: CustomScanMethods;
    static sift_agg_ordered_plan_methods: CustomScanMethods;
    static sift_agg_join_plan_methods: CustomScanMethods;
    static sift_agg_asof_plan_methods: CustomScanMethods;
    static sift_agg_push_plan_methods: CustomScanMethods;
    static sift_agg_scope_union_semi_probe_methods: CustomScanMethods;
    static sift_enable_scan: bool;
    static mut sift_agg_force: bool;
    fn sift_xact_callback(cb: Option<extern "C" fn(c_int, Option<&mut u8>)>, arg: Option<&mut u8>) -> c_int;
    fn sift_subxact_callback(cb: Option<extern "C" fn(c_int, u32, u32, Option<&mut u8>)>, arg: Option<&mut u8>);
    fn sift_mops_register(ops: Option<&'static HostMaintOps>);
    fn sift_mops_after_seal(ops: &HostMaintOps, index: &HostRel, allow_self_promote: bool);
    fn sift_mops_self_promote(ops: &HostMaintOps, index: &HostRel);
    fn sift_mops_make_room(ops: &HostMaintOps, index: &HostRel) -> bool;
    fn sift_mops_bulkdelete(
        ops: &HostMaintOps,
        info: &mut IndexVacuumInfo,
        stats: Option<&mut IndexBulkDeleteResult>,
        cb: IndexBulkDeleteCallback,
        cs: Option<&mut u8>,
    ) -> Option<core::ptr::NonNull<IndexBulkDeleteResult>>;
    fn sift_mops_vacuumcleanup(
        ops: &HostMaintOps,
        info: &mut IndexVacuumInfo,
        stats: Option<&mut IndexBulkDeleteResult>,
    ) -> Option<core::ptr::NonNull<IndexBulkDeleteResult>>;
    fn sift_mem_trim_os();
    fn sift_vis_scope(on: bool);
    fn sift_agg_live_register();
}

#[inline]
fn bm25_ops_ref() -> &'static HostMaintOps {
    // SAFETY: `BM25_OPS` is a static `SiftMaintOpsC` matching `HostMaintOps` layout.
    unsafe { &*(&raw const BM25_OPS.0).cast::<HostMaintOps>() }
}

fn stage_flush_all() {
    let mut s = PG_B_SPECULATING.with(Cell::get);
    sift_rs_bm25_stage_event(3, Some(&mut s));
    PG_B_SPECULATING.with(|c| c.set(s));
}

fn raise_pg_error(e: PgError) -> ! {
    pg_global::result(|| Err(e.into()));
    unreachable!()
}

fn stage_run_body(qd: &QueryDesc, next: &mut dyn FnMut()) {
    // SAFETY: PG ExecutorRun hook; `guard` ensures `PG_B_SPECULATING` is always decremented before re-raising.
    let spec = unsafe {
        let ps = &*qd.plannedstmt;
        let is_oc = |p: *const Plan| {
            !p.is_null()
                && pg::nodeTag(p.cast()) == NodeTag::T_ModifyTable
                && (*p.cast::<ModifyTable>()).onConflictAction != OnConflictAction(0)
        };
        let mut found = is_oc(ps.planTree);
        if !found {
            for sub in pg::foreach::<Plan>(ps.subplans) {
                if is_oc(sub) {
                    found = true;
                    break;
                }
            }
        }
        c_int::from(found)
    };
    stage_flush_all();
    PG_B_SPECULATING.with(|c| c.set(c.get() + spec));
    let res = sift_pg_base::pg::guard(next);
    PG_B_SPECULATING.with(|c| c.set(c.get() - spec));
    if let Err(e) = res {
        raise_pg_error(e);
    }
    stage_flush_all();
}

fn score_planner_body(
    parse: core::ptr::NonNull<Query>,
    next: &mut dyn FnMut() -> Option<core::ptr::NonNull<PlannedStmt>>,
) -> Option<core::ptr::NonNull<PlannedStmt>> {
    // SAFETY: PG planner hook; `guard` restores `sift_vis_scope(false)` even on PG error.
    unsafe {
        sift_rs_bm25_score_planner_prep(
            &mut *parse.as_ptr(),
            sift_enable_scan,
            (*sift_pg_base::pg::externs::sift_catalog()).am != 0,
        );
        sift_vis_scope(true);
        let res = sift_pg_base::pg::guard(next);
        sift_vis_scope(false);
        let stmt = match res {
            Ok(s) => s,
            Err(e) => raise_pg_error(e),
        };
        sift_finish_plan(stmt.map(|p| &*p.as_ptr()), sift_enable_scan);
        stmt
    }
}

bm25_unwind_cbs! {
    bm25_plan_scan_tramp(
        r: *mut PlannerInfo, rel: *mut RelOptInfo, b: *mut pg::CustomPath,
        tl: *mut pg::List, cl: *mut pg::List, cp: *mut pg::List,
    ) -> *mut Plan => bm25_plan_scan_cb(
        r.cast::<sift_abi::HostPlannerInfo>().as_ref(),
        rel.cast::<sift_abi::HostRelOptInfo>().as_ref(),
        b.as_ref(),
        tl.cast::<sift_abi::PgList>().as_ref(),
        cl.cast::<sift_abi::PgList>().as_ref(),
        cp.cast::<sift_abi::PgList>().as_ref(),
    );
    bm25_plan_count_tramp(
        r: *mut PlannerInfo, rel: *mut RelOptInfo, b: *mut pg::CustomPath,
        tl: *mut pg::List, cl: *mut pg::List, cp: *mut pg::List,
    ) -> *mut Plan => bm25_plan_count_cb(
        r.cast::<sift_abi::HostPlannerInfo>().as_ref(),
        rel.cast::<sift_abi::HostRelOptInfo>().as_ref(),
        b.as_ref(),
        tl.cast::<sift_abi::PgList>().as_ref(),
        cl.cast::<sift_abi::PgList>().as_ref(),
        cp.cast::<sift_abi::PgList>().as_ref(),
    );
    stage_utility(
        ps: *mut PlannedStmt, q: *const c_char, ro: bool, cx: ProcessUtilityContext,
        p: ParamListInfo, e: *mut QueryEnvironment, d: *mut DestReceiver, qc: *mut QueryCompletion,
    ) -> () => {
        stage_flush_all();
        match PREV_UTILITY.with(Cell::get) {
            Some(f) => f(ps, q, ro, cx, p, e, d, qc),
            None => pg::standard_ProcessUtility(ps, q, ro, cx, p, e, d, qc),
        }
        stage_flush_all();
    };
    sift_set_rel_pathlist_cb(r: *mut PlannerInfo, rel: *mut RelOptInfo, rti: pg::Index, rte: *mut RangeTblEntry) -> () => {
        if let Some(f) = PREV_PATHLIST.with(Cell::get) {
            f(r, rel, rti, rte);
        }
        bm25_rel_paths(r.cast::<sift_abi::HostPlannerInfo>().as_ref(), rel.cast::<sift_abi::HostRelOptInfo>().as_ref(), rti, rte.as_ref());
    };
    sift_set_join_pathlist_cb(
        r: *mut PlannerInfo, jr: *mut RelOptInfo, o: *mut RelOptInfo, i: *mut RelOptInfo,
        jt: JoinType, ex: *mut JoinPathExtraData,
    ) -> () => {
        if let Some(f) = PREV_JOIN.with(Cell::get) {
            f(r, jr, o, i, jt, ex);
        }
        bm25_join_paths(
            r.cast::<sift_abi::HostPlannerInfo>().as_ref(),
            jr.cast::<sift_abi::HostRelOptInfo>().as_ref(),
            o.cast::<sift_abi::HostRelOptInfo>().as_ref(),
            i.cast::<sift_abi::HostRelOptInfo>().as_ref(),
            jt.0 as i32,
            ex.as_ref(),
        );
    };
    sift_upper_paths_cb(
        r: *mut PlannerInfo, st: UpperRelationKind, in_rel: *mut RelOptInfo,
        out_rel: *mut RelOptInfo, ex: *mut core::ffi::c_void,
    ) -> () => {
        if let Some(f) = PREV_UPPER.with(Cell::get) {
            f(r, st, in_rel, out_rel, ex);
        }
        let is_base = st == UpperRelationKind::UPPERREL_GROUP_AGG
            && !in_rel.is_null()
            && (*in_rel).reloptkind == RelOptKind::RELOPT_BASEREL
            && sift_pg_base::guard::opt_slice((*r).simple_rte_array, (*r).simple_rel_array_size.max(0) as usize)
                .get((*in_rel).relid as usize)
                .is_some_and(|&rte| !rte.is_null() && (*rte).rtekind == RTEKind::RTE_RELATION);
        sift_rs_bm25_upper_paths(
            r.cast::<sift_abi::HostPlannerInfo>().as_ref(),
            st.0 as c_int,
            in_rel.cast::<sift_abi::HostRelOptInfo>().as_ref(),
            out_rel.cast::<sift_abi::HostRelOptInfo>().as_ref(),
            ex.cast::<sift_abi::PgNode>().as_ref(),
            (*r).query_level as c_int,
            is_base,
        );
    };
}

bm25_c_exports! {
    stage_xact(ev: c_int, _arg: Option<&mut u8>) -> () => {
        // XACT_EVENT_COMMIT=0, ABORT=1, PREPARE=2, PRE_COMMIT=3, PRE_PREPARE=4
        let kind = if ev == 3 || ev == 4 { 1 } else if ev == 0 || ev == 1 || ev == 2 { 2 } else { 0 };
        let mut s = PG_B_SPECULATING.with(Cell::get);
        sift_rs_bm25_stage_event(kind, Some(&mut s));
        PG_B_SPECULATING.with(|c| c.set(s));
    };
    stage_subxact(ev: c_int, mine: u32, parent: u32, _arg: Option<&mut u8>) -> () => {
        // SUBXACT_EVENT_COMMIT_SUB=1, SUBXACT_EVENT_ABORT_SUB=2
        if ev == 1 || ev == 2 {
            bm25_stage_subxact(ev == 1, ev == 2, mine, parent);
        }
    };
    is_sift_rel(idx: *mut HostRel) -> bool => {
        (*(*idx.cast::<pg::RelationData>()).rd_rel).relam == (*sift_pg_base::pg::externs::sift_catalog()).am
    };
    vac_trunc(idx: *mut HostRel) -> bool => {
        (*sift_index_options(idx)).vacuum_truncate
    };
    bd_imm_wrap(i: *mut HostRel, e: *const SiftSegEntry, cb: Option<RowIsDead>, s: *mut u8, st: *mut IndexBulkDeleteResult) -> () => {
        if let Some(f) = cb {
            bm25_bd_imm_cb(&*i, &*e, f, s.cast(), &mut *st);
        }
    };
    bd_wbuf_wrap(i: *mut HostRel, e: *const SiftSegEntry, cb: Option<RowIsDead>, s: *mut u8, st: *mut IndexBulkDeleteResult) -> () => {
        if let Some(f) = cb {
            let _ = sift_wbuf_bulkdelete(&*i, &*e, f, s.cast(), st.cast::<sift_abi::handles::SiftAggScanStats>().as_mut());
        }
    };
    sift_wbuf_stage_init() -> () => {
        pg::install_executor_run_hook(stage_run_body);
        PREV_UTILITY.with(|c| c.set(pg::ProcessUtility_hook));
        pg::ProcessUtility_hook = Some(stage_utility);
        let _ = sift_xact_callback(Some(stage_xact), None);
        sift_subxact_callback(Some(stage_subxact), None);
    };
    sift_maint_after_seal(i: &HostRel, a: bool) -> () => sift_mops_after_seal(bm25_ops_ref(), i, a);
    sift_maint_self_promote(i: &HostRel) -> () => sift_mops_self_promote(bm25_ops_ref(), i);
    sift_maint_make_room(i: *mut HostRel) -> bool => {
        if sift_mops_make_room(bm25_ops_ref(), &*i) {
            true
        } else {
            sift_bm25_report_exhaustion(&*i);
            false
        }
    };
    sift_ambulkdelete(i: &mut IndexVacuumInfo, s: Option<&mut IndexBulkDeleteResult>, cb: IndexBulkDeleteCallback, cs: Option<&mut u8>) -> *mut IndexBulkDeleteResult => {
        let out = sift_mops_bulkdelete(bm25_ops_ref(), i, s, cb, cs).map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr);
        sift_mem_trim_os();
        out
    };
    sift_amvacuumcleanup(i: &mut IndexVacuumInfo, s: Option<&mut IndexBulkDeleteResult>) -> *mut IndexBulkDeleteResult => {
        sift_mops_vacuumcleanup(bm25_ops_ref(), i, s).map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr)
    };
    sift_bm25_maint_init() -> () => {
        sift_mops_register(Some(bm25_ops_ref()));
        sift_wbuf_stage_init();
    };
    run_step(i: *mut HostRel, prop: bool, f: crate::planner_maintenance::run_step::StepFn, arg: *mut u8) -> i32 => {
        bm25_run_step(&*i, prop, f, arg.cast())
    };
    bm25_run_with_agg_force(cb: unsafe extern "C" fn(*mut u8), ctx: *mut u8) -> () => {
        let save = sift_agg_force;
        sift_agg_force = true;
        let res = sift_pg_base::pg::guard(|| cb(ctx));
        sift_agg_force = save;
        if let Err(e) = res {
            raise_pg_error(e);
        }
    };
    sift_planner_init() -> () => {
        let ms: [*const CustomScanMethods; 9] = [
            &raw const sift_scan_plan_methods.0,
            &raw const sift_count_plan_methods.0,
            &raw const sift_fallback_plan_methods,
            &raw const sift_agg_plan_methods,
            &raw const sift_agg_ordered_plan_methods,
            &raw const sift_agg_join_plan_methods,
            &raw const sift_agg_asof_plan_methods,
            &raw const sift_agg_push_plan_methods,
            &raw const sift_agg_scope_union_semi_probe_methods,
        ];
        for m in ms {
            pg::RegisterCustomScanMethods(m);
        }
        sift_agg_live_register();
        PREV_PATHLIST.with(|c| c.set(pg::set_rel_pathlist_hook));
        pg::set_rel_pathlist_hook = Some(sift_set_rel_pathlist_cb);
        PREV_JOIN.with(|c| c.set(pg::set_join_pathlist_hook));
        pg::set_join_pathlist_hook = Some(sift_set_join_pathlist_cb);
        PREV_UPPER.with(|c| c.set(pg::create_upper_paths_hook));
        pg::create_upper_paths_hook = Some(sift_upper_paths_cb);
        pg::install_planner_hook(score_planner_body);
    };
}

/// Bridge for `#[pg_entry(sql)]` BM25 SQL entrypoints in `sift-ffi`.
pub fn bm25_sql_call(id: i32, call: &SqlCall<'_>) -> Result<Option<u64>, PgError> {
    Ok(crate::planner_maintenance::sql_function(id, call.host())?)
}
