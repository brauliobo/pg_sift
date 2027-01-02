//! Rust port of CTE planner hooks, CustomPath/CustomScan methods, and SQL entrypoints from `postgres/plan/path/cte.c`.

pub(crate) mod entry;
pub(crate) mod paths;
pub(crate) mod semi_hyb;

use crate::plan::cte::exports::{sift_rs_cte_adaptive_plan, sift_rs_cte_discover_scans, sift_rs_cte_reads_scannable};
use crate::plan::cte::fields::CteRead;
use crate::plan::ir::emit::CCteWalk;
use crate::plan::join::pg::{sift_rs_join_cb_dispatch, sift_rs_join_cscan_exec, sift_rs_join_cscan_plan};
use crate::plan::pb::callbacks::{
    sift_rs_ap_assign_count, sift_rs_ap_assign_notice, sift_rs_ap_forget_arms, sift_rs_ap_mark_cte,
    sift_rs_ap_may_union,
};
use crate::plan::rewrites::plan::sift_rs_pl_rest_plan_path;
use crate::plan::scope::plan_path::emit::sift_rs_scope_plan_path;
use crate::plan::tail::order_paths::sift_rs_pl_rest_order_pathlist;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::fuse_scope::CSiftAggFuseArm;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::error::{callback_result, err_from_buf};
use sift_pg_base::pg::mcxt_switch;
use sift_pg_sys::pg as sys;

const XACT_EVENT_ABORT: c_int = 1;
const SUBXACT_EVENT_ABORT_SUB: c_int = 2;
const HASH_ELEM: c_int = 0x0010;
const HASH_BLOBS: c_int = 0x0020;
const HASH_CONTEXT: c_int = 0x0400;

#[repr(transparent)]
pub(crate) struct SyncMethods<T>(pub T);
// SAFETY: PostgreSQL method tables are immutable static data read by the backend.
unsafe impl<T> Sync for SyncMethods<T> {}

#[unsafe(no_mangle)]
pub static mut sift_explain_refusals: bool = false;
#[unsafe(no_mangle)]
pub static mut sift_refuse_notice: bool = false;
#[unsafe(no_mangle)]
pub static mut sift_refuse_count: bool = false;
#[unsafe(no_mangle)]
pub static mut sift_planning_without_sift_agg: bool = false;

#[unsafe(no_mangle)]
pub static sift_agg_scope_why_subselect: SyncMethods<*const c_char> = SyncMethods(
    c"a sub-select reads the scope relation and is no select of it alone: the relation, a view or a sub-select that projects its columns, and the union of the two paths of a scope, are read from the units".as_ptr(),
);

#[repr(C)]
struct ApScopeScanState {
    css: sys::CustomScanState,
    rs: *mut c_void,
}

#[repr(C)]
pub(crate) struct ScanDiscovery {
    memo: *mut c_void,
    has_cte: bool,
    scannable: bool,
}

#[repr(C)]
pub(crate) struct ScanWalk {
    memo: *mut c_void,
    rewrite: *mut c_void,
    mark_cte: *const c_void,
    outer: *mut sys::List,
    scannable: bool,
    mat_agg_producer: bool,
    copies: c_int,
    body: *mut c_void,
    raises: bool,
    deps: *mut sys::List,
    hoist_quals: *const sys::List,
}

#[repr(C)]
struct ApCteAdaptiveCx18 {
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    cx: sys::MemoryContext,
    caller: sys::MemoryContext,
    runs_agg: *const c_void,
}

#[repr(C)]
struct ApCteAdaptiveCx19 {
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    es: *mut c_void,
    cx: sys::MemoryContext,
    caller: sys::MemoryContext,
    runs_agg: *const c_void,
}

#[inline]
pub(super) fn check_rs<T: Copy + Default>(st: SiftStatus, eb: &SiftErrBuf, val: T) -> T {
    if st != SiftStatus::Ok {
        return callback_result(Err(err_from_buf(st, eb)));
    }
    val
}

static mut PREV_ORDER_PATHLIST_HOOK: sys::set_rel_pathlist_hook_type = None;

unsafe extern "C-unwind" fn order_pathlist_c(
    root: *mut sys::PlannerInfo,
    rel: *mut sys::RelOptInfo,
    rti: sys::Index,
    rte: *mut sys::RangeTblEntry,
) {
    unsafe {
        if let Some(prev) = PREV_ORDER_PATHLIST_HOOK {
            prev(root, rel, rti, rte);
        }
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_pl_rest_order_pathlist(
            PgRef::from_raw(root.cast()),
            PgRef::from_raw(rel.cast()),
            rti,
            PgRef::from_raw(rte.cast()),
            Some(&mut eb),
        );
        check_rs(st, &eb, ());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_agg_order_init() {
    unsafe {
        PREV_ORDER_PATHLIST_HOOK = sys::set_rel_pathlist_hook;
        sys::set_rel_pathlist_hook = Some(order_pathlist_c);
    }
}

unsafe extern "C-unwind" fn sift_agg_plan_path_c(
    root: *mut sys::PlannerInfo,
    rel: *mut sys::RelOptInfo,
    best: *mut sys::CustomPath,
    tlist: *mut sys::List,
    clauses: *mut sys::List,
    custom_plans: *mut sys::List,
) -> *mut sys::Plan {
    unsafe {
        let mut res: *mut sys::CustomScan = ptr::null_mut();
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_pl_rest_plan_path(
            root.cast(),
            rel.cast(),
            best.cast(),
            tlist.cast(),
            clauses.cast(),
            custom_plans.cast(),
            &mut res,
            eb.as_mut_ptr(),
        );
        check_rs(st, &eb, res as usize) as *mut sys::Plan
    }
}

unsafe extern "C-unwind" fn ap_scope_plan_path(
    r: *mut sys::PlannerInfo,
    rl: *mut sys::RelOptInfo,
    b: *mut sys::CustomPath,
    tl: *mut sys::List,
    cl: *mut sys::List,
    cp: *mut sys::List,
) -> *mut sys::Plan {
    unsafe {
        let mut plan: crate::pg::NodeOpt<'_> = None;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_scope_plan_path(
            PgRef::from_raw(r.cast()),
            PgRef::from_raw(rl.cast()),
            PgRef::from_raw(b.cast()),
            PgRef::from_raw(tl.cast()),
            PgRef::from_raw(cl.cast()),
            PgRef::from_raw(cp.cast()),
            PgRef::from_raw(ptr::from_mut(&mut plan)),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        let raw = sift_pg_base::pg::borrow::PgRefOpt::as_ptr(plan);
        check_rs(st, &eb, raw as usize) as *mut sys::Plan
    }
}

unsafe extern "C-unwind" fn ap_sc_recheck(_ss: *mut sys::ScanState, _slot: *mut sys::TupleTableSlot) -> bool {
    true
}

unsafe fn ap_jpg_call_rs(
    mode: u32,
    kind: u32,
    op: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    flags: c_int,
) -> u64 {
    unsafe {
        let mut out_ptr: *mut c_void = ptr::null_mut();
        let mut out_u64 = 0u64;
        let mut eb = SiftErrBuf::uninit_header();
        let (st, out) = if mode == 0 {
            let st = sift_rs_join_cscan_exec(
                kind,
                op,
                PgRef::from_raw(a.cast()),
                PgRef::from_raw(b.cast()),
                PgRef::from_raw(c.cast()),
                flags,
                Some(&mut out_ptr),
                eb.as_mut_ptr(),
            );
            (st, out_ptr as usize as u64)
        } else {
            let st = sift_rs_join_cb_dispatch(kind, a.cast(), b.cast(), c.cast(), &mut out_u64, eb.as_mut_ptr());
            (st, out_u64)
        };
        check_rs(st, &eb, out)
    }
}

unsafe fn ap_jpg_plan_path(
    kind: u32,
    r: *mut sys::PlannerInfo,
    rl: *mut sys::RelOptInfo,
    b: *mut sys::CustomPath,
    tl: *mut sys::List,
    cl: *mut sys::List,
    cp: *mut sys::List,
) -> *mut sys::Plan {
    unsafe {
        let mut res: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_join_cscan_plan(
            kind,
            PgRef::from_raw(r.cast()),
            PgRef::from_raw(rl.cast()),
            PgRef::from_raw(b.cast()),
            PgListRef::from_raw(tl.cast()),
            PgListRef::from_raw(cl.cast()),
            PgListRef::from_raw(cp.cast()),
            Some(&mut res),
            eb.as_mut_ptr(),
        );
        check_rs(st, &eb, res as usize) as *mut sys::Plan
    }
}

macro_rules! jpg_fns {
    ($plan:ident, $begin:ident, $next:ident, $end:ident, $rescan:ident, $explain:ident, $exec:ident, $cs:ident, $em:ident, $kind:expr, $ops:expr) => {
        unsafe extern "C-unwind" fn $plan(
            r: *mut sys::PlannerInfo,
            rl: *mut sys::RelOptInfo,
            b: *mut sys::CustomPath,
            tl: *mut sys::List,
            cl: *mut sys::List,
            cp: *mut sys::List,
        ) -> *mut sys::Plan {
            unsafe { ap_jpg_plan_path($kind, r, rl, b, tl, cl, cp) }
        }
        unsafe extern "C-unwind" fn $begin(n: *mut sys::CustomScanState, e: *mut sys::EState, f: c_int) {
            unsafe {
                ap_jpg_call_rs(0, $kind, 1, n.cast(), e.cast(), ptr::null_mut(), f);
            }
        }
        unsafe extern "C-unwind" fn $next(s: *mut sys::ScanState) -> *mut sys::TupleTableSlot {
            unsafe { ap_jpg_call_rs(0, $kind, 2, s.cast(), ptr::null_mut(), ptr::null_mut(), 0) as usize as *mut _ }
        }
        unsafe extern "C-unwind" fn $end(n: *mut sys::CustomScanState) {
            unsafe {
                ap_jpg_call_rs(0, $kind, 3, n.cast(), ptr::null_mut(), ptr::null_mut(), 0);
            }
        }
        unsafe extern "C-unwind" fn $rescan(n: *mut sys::CustomScanState) {
            unsafe {
                ap_jpg_call_rs(0, $kind, 4, n.cast(), ptr::null_mut(), ptr::null_mut(), 0);
            }
        }
        unsafe extern "C-unwind" fn $explain(
            n: *mut sys::CustomScanState,
            a: *mut sys::List,
            e: *mut sys::ExplainState,
        ) {
            unsafe {
                ap_jpg_call_rs(0, $kind, 5, n.cast(), a.cast(), e.cast(), 0);
            }
        }
        unsafe extern "C-unwind" fn $exec(n: *mut sys::CustomScanState) -> *mut sys::TupleTableSlot {
            unsafe {
                if $kind == 3 {
                    let old = sys::CurrentMemoryContext;
                    let slot = sys::ExecScan(&raw mut (*n).ss, Some($next), Some(ap_sc_recheck));
                    mcxt_switch(old.cast());
                    slot
                } else {
                    sys::ExecScan(&raw mut (*n).ss, Some($next), Some(ap_sc_recheck))
                }
            }
        }
        unsafe extern "C-unwind" fn $cs(_cscan: *mut sys::CustomScan) -> *mut sys::Node {
            unsafe {
                let st = sys::palloc0(size_of::<ApScopeScanState>()).cast::<ApScopeScanState>();
                (*st).css.ss.ps.type_ = sys::NodeTag::T_CustomScanState;
                (*st).css.methods = &$em.0;
                if $ops {
                    (*st).css.slotOps = &raw const sys::TTSOpsVirtual;
                }
                st.cast()
            }
        }
    };
}

unsafe extern "C-unwind" fn ap_join_par_est(n: *mut sys::CustomScanState, p: *mut sys::ParallelContext) -> usize {
    unsafe { ap_jpg_call_rs(0, 0, 6, n.cast(), p.cast(), ptr::null_mut(), (*p).nworkers) as usize }
}
unsafe extern "C-unwind" fn ap_join_par_init(
    n: *mut sys::CustomScanState,
    p: *mut sys::ParallelContext,
    c: *mut c_void,
) {
    unsafe {
        ap_jpg_call_rs(0, 0, 7, n.cast(), p.cast(), c, (*p).nworkers);
    }
}
unsafe extern "C-unwind" fn ap_join_par_reinit(
    n: *mut sys::CustomScanState,
    p: *mut sys::ParallelContext,
    c: *mut c_void,
) {
    unsafe {
        ap_jpg_call_rs(0, 0, 8, n.cast(), p.cast(), c, (*p).nworkers);
    }
}
unsafe extern "C-unwind" fn ap_join_par_worker(n: *mut sys::CustomScanState, t: *mut sys::shm_toc, c: *mut c_void) {
    unsafe {
        ap_jpg_call_rs(0, 0, 9, n.cast(), t.cast(), c, 0);
    }
}
unsafe extern "C-unwind" fn ap_join_par_shut(n: *mut sys::CustomScanState) {
    unsafe {
        ap_jpg_call_rs(0, 0, 10, n.cast(), ptr::null_mut(), ptr::null_mut(), 0);
    }
}

jpg_fns!(
    ap_join_plan,
    ap_join_begin,
    ap_join_next,
    ap_join_end,
    ap_join_rescan,
    ap_join_explain,
    ap_join_exec,
    ap_join_cs,
    AP_JOIN_EM,
    0,
    true
);
jpg_fns!(
    ap_asof_plan,
    ap_asof_begin,
    ap_asof_next,
    ap_asof_end,
    ap_asof_rescan,
    ap_asof_explain,
    ap_asof_exec,
    ap_asof_cs,
    AP_ASOF_EM,
    1,
    true
);
jpg_fns!(
    ap_bagg_plan,
    ap_bagg_begin,
    ap_bagg_next,
    ap_bagg_end,
    ap_bagg_rescan,
    ap_bagg_explain,
    ap_bagg_exec,
    ap_bagg_cs,
    AP_BAGG_EM,
    2,
    true
);
jpg_fns!(
    ap_push_plan,
    ap_push_begin,
    ap_push_next,
    ap_push_end,
    ap_push_rescan,
    ap_push_explain,
    ap_push_exec,
    ap_push_cs,
    AP_PUSH_EM,
    3,
    false
);

static AP_JOIN_EM: SyncMethods<sys::CustomExecMethods> = SyncMethods(sys::CustomExecMethods {
    CustomName: c"Sift Hash Join".as_ptr(),
    BeginCustomScan: Some(ap_join_begin),
    ExecCustomScan: Some(ap_join_exec),
    EndCustomScan: Some(ap_join_end),
    ReScanCustomScan: Some(ap_join_rescan),
    MarkPosCustomScan: None,
    RestrPosCustomScan: None,
    EstimateDSMCustomScan: Some(ap_join_par_est),
    InitializeDSMCustomScan: Some(ap_join_par_init),
    ReInitializeDSMCustomScan: Some(ap_join_par_reinit),
    InitializeWorkerCustomScan: Some(ap_join_par_worker),
    ShutdownCustomScan: Some(ap_join_par_shut),
    ExplainCustomScan: Some(ap_join_explain),
});

static AP_ASOF_EM: SyncMethods<sys::CustomExecMethods> = SyncMethods(sys::CustomExecMethods {
    CustomName: c"Sift As-Of Join".as_ptr(),
    BeginCustomScan: Some(ap_asof_begin),
    ExecCustomScan: Some(ap_asof_exec),
    EndCustomScan: Some(ap_asof_end),
    ReScanCustomScan: Some(ap_asof_rescan),
    MarkPosCustomScan: None,
    RestrPosCustomScan: None,
    EstimateDSMCustomScan: None,
    InitializeDSMCustomScan: None,
    ReInitializeDSMCustomScan: None,
    InitializeWorkerCustomScan: None,
    ShutdownCustomScan: None,
    ExplainCustomScan: Some(ap_asof_explain),
});

static AP_BAGG_EM: SyncMethods<sys::CustomExecMethods> = SyncMethods(sys::CustomExecMethods {
    CustomName: c"Sift Batch Aggregate".as_ptr(),
    BeginCustomScan: Some(ap_bagg_begin),
    ExecCustomScan: Some(ap_bagg_exec),
    EndCustomScan: Some(ap_bagg_end),
    ReScanCustomScan: Some(ap_bagg_rescan),
    MarkPosCustomScan: None,
    RestrPosCustomScan: None,
    EstimateDSMCustomScan: None,
    InitializeDSMCustomScan: None,
    ReInitializeDSMCustomScan: None,
    InitializeWorkerCustomScan: None,
    ShutdownCustomScan: None,
    ExplainCustomScan: Some(ap_bagg_explain),
});

static AP_PUSH_EM: SyncMethods<sys::CustomExecMethods> = SyncMethods(sys::CustomExecMethods {
    CustomName: c"Sift Join Key Aggregate".as_ptr(),
    BeginCustomScan: Some(ap_push_begin),
    ExecCustomScan: Some(ap_push_exec),
    EndCustomScan: Some(ap_push_end),
    ReScanCustomScan: Some(ap_push_rescan),
    MarkPosCustomScan: None,
    RestrPosCustomScan: None,
    EstimateDSMCustomScan: None,
    InitializeDSMCustomScan: None,
    ReInitializeDSMCustomScan: None,
    InitializeWorkerCustomScan: None,
    ShutdownCustomScan: None,
    ExplainCustomScan: Some(ap_push_explain),
});

#[unsafe(no_mangle)]
pub static sift_agg_group_path_methods: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift Aggregate".as_ptr(),
    PlanCustomPath: Some(sift_agg_plan_path_c),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_agg_scope_path_methods: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift Scope Summary".as_ptr(),
    PlanCustomPath: Some(ap_scope_plan_path),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_agg_join_path_methods: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift Hash Join".as_ptr(),
    PlanCustomPath: Some(ap_join_plan),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_agg_asof_path_methods: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift As-Of Join".as_ptr(),
    PlanCustomPath: Some(ap_asof_plan),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_agg_batch_agg_path_methods: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift Batch Aggregate".as_ptr(),
    PlanCustomPath: Some(ap_bagg_plan),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_agg_push_path_methods: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift Join Key Aggregate".as_ptr(),
    PlanCustomPath: Some(ap_push_plan),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub extern "C-unwind" fn sift_agg_push_methods() -> *const sys::CustomPathMethods {
    &sift_agg_push_path_methods.0
}

#[unsafe(no_mangle)]
pub static sift_agg_join_plan_methods: SyncMethods<sys::CustomScanMethods> = SyncMethods(sys::CustomScanMethods {
    CustomName: c"Sift Hash Join".as_ptr(),
    CreateCustomScanState: Some(ap_join_cs),
});

#[unsafe(no_mangle)]
pub static sift_agg_asof_plan_methods: SyncMethods<sys::CustomScanMethods> = SyncMethods(sys::CustomScanMethods {
    CustomName: c"Sift As-Of Join".as_ptr(),
    CreateCustomScanState: Some(ap_asof_cs),
});

#[unsafe(no_mangle)]
pub static sift_agg_batch_agg_plan_methods: SyncMethods<sys::CustomScanMethods> = SyncMethods(sys::CustomScanMethods {
    CustomName: c"Sift Batch Aggregate".as_ptr(),
    CreateCustomScanState: Some(ap_bagg_cs),
});

#[unsafe(no_mangle)]
pub static sift_agg_push_plan_methods: SyncMethods<sys::CustomScanMethods> = SyncMethods(sys::CustomScanMethods {
    CustomName: c"Sift Join Key Aggregate".as_ptr(),
    CreateCustomScanState: Some(ap_push_cs),
});

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn ap_j_expr_walk(n: *mut sys::Node, ctx: *mut c_void) -> bool {
    unsafe { ap_jpg_call_rs(1, 16, 0, ctx, n.cast(), ptr::null_mut(), 0) != 0 }
}

pub(crate) unsafe extern "C-unwind" fn ap_j_ps_walk(ps: *mut sys::PlanState, ctx: *mut c_void) -> bool {
    unsafe { ap_jpg_call_rs(1, 17, 0, ctx, ps.cast(), ptr::null_mut(), 0) != 0 }
}

unsafe extern "C" {
    static sift_agg_sip_path_methods: sys::CustomPathMethods;
    static sift_agg_topn_path_methods: sys::CustomPathMethods;
    static sift_agg_two_path_methods: sys::CustomPathMethods;
}

pub(crate) fn join_callback(index: u64) -> Result<*mut PgNode, SiftError> {
    let p: *const c_void = match index {
        17 => ptr::from_ref(&sift_agg_join_path_methods.0).cast(),
        18 => ptr::from_ref(&sift_agg_asof_path_methods.0).cast(),
        19 => ptr::from_ref(&sift_agg_batch_agg_path_methods.0).cast(),
        20 => ptr::from_ref(&sift_agg_push_path_methods.0).cast(),
        21 => ptr::from_ref(&sift_agg_join_plan_methods.0).cast(),
        22 => ptr::from_ref(&sift_agg_asof_plan_methods.0).cast(),
        23 => ptr::from_ref(&sift_agg_batch_agg_plan_methods.0).cast(),
        24 => ptr::from_ref(&sift_agg_push_plan_methods.0).cast(),
        25 => (&raw const sift_agg_sip_path_methods).cast(),
        26 => (&raw const sift_agg_topn_path_methods).cast(),
        27 => (&raw const sift_agg_two_path_methods).cast(),
        _ => ptr::null(),
    };
    Ok(p.cast_mut().cast())
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn ap_pb_forget_arms_xact(ev: c_int, _arg: *mut c_void) {
    if ev == XACT_EVENT_ABORT {
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_forget_arms(unsafe { PgRef::from_raw(eb.as_mut_ptr()) });
        check_rs(st, &eb, ());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn ap_pb_forget_arms_subxact(ev: c_int, _s: u32, _p: u32, _arg: *mut c_void) {
    if ev == SUBXACT_EVENT_ABORT_SUB {
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_forget_arms(unsafe { PgRef::from_raw(eb.as_mut_ptr()) });
        check_rs(st, &eb, ());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn ap_pb_assign_notice(v: bool, _extra: *mut c_void) {
    let mut eb = SiftErrBuf::uninit_header();
    let st = sift_rs_ap_assign_notice(v, unsafe { PgRef::from_raw(eb.as_mut_ptr()) });
    check_rs(st, &eb, ());
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn ap_pb_assign_count(v: bool, _extra: *mut c_void) {
    let mut eb = SiftErrBuf::uninit_header();
    let st = sift_rs_ap_assign_count(v, unsafe { PgRef::from_raw(eb.as_mut_ptr()) });
    check_rs(st, &eb, ());
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn ap_pb_mark_cte_cb(q: *mut c_void, c: *mut c_void, r: *mut c_void, w: *mut c_void) {
    let mut eb = SiftErrBuf::uninit_header();
    let st = unsafe {
        sift_rs_ap_mark_cte(
            PgRef::from_raw(q.cast()),
            PgRef::from_raw(c.cast()),
            r.cast::<CteRead>().as_mut(),
            w.cast::<CCteWalk>().as_mut(),
            PgRef::from_raw(eb.as_mut_ptr()),
        )
    };
    check_rs(st, &eb, ());
}

unsafe extern "C" fn ap_pb_may_union_cb(a: *const CSiftAggFuseArm, b: *const CSiftAggFuseArm) -> bool {
    let mut result = false;
    let mut eb = SiftErrBuf::uninit_header();
    let st =
        unsafe { sift_rs_ap_may_union(a.as_ref(), b.as_ref(), Some(&mut result), PgRef::from_raw(eb.as_mut_ptr())) };
    check_rs(st, &eb, result)
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_ap_fuse_union(arm: *mut CSiftAggFuseArm) {
    unsafe {
        (*arm).may_union = ap_pb_may_union_cb as *const c_void;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_cte_scan_memo_table(nm: *const c_char, k: usize, e: usize) -> *mut sys::HTAB {
    unsafe {
        let mut ctl: sys::HASHCTL = core::mem::zeroed();
        ctl.keysize = k;
        ctl.entrysize = e;
        ctl.hcxt = sys::CurrentMemoryContext;
        sys::hash_create(nm, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_cte_discover_scans(n: *mut sys::Node, d: *mut ScanDiscovery) -> bool {
    unsafe {
        let mut found = false;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_cte_discover_scans(
            PgRef::from_raw(n.cast()),
            PgRef::from_raw((*d).memo.cast()),
            &mut (*d).has_cte,
            &mut (*d).scannable,
            &mut found,
            Some(&mut eb),
        );
        check_rs(st, &eb, found)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_cte_reads_scannable_walker(n: *mut sys::Node, w: *mut ScanWalk) -> bool {
    unsafe {
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_cte_reads_scannable(
            PgRef::from_raw(n.cast()),
            PgRef::from_raw((*w).memo.cast()),
            PgRef::from_raw(w.cast()),
            &mut (*w).scannable,
            &mut (*w).mat_agg_producer,
            &mut (*w).copies,
            &mut (*w).raises,
            Some(&mut eb),
        );
        check_rs(st, &eb, false)
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C-unwind" fn sift_agg_try_adaptive_key_plan(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    a4: *const c_void,
    a5: *mut c_void,
    a6: *mut c_void,
    a7: *const c_void,
    a8: *const c_void,
    a9: *const c_void,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut result: *mut PgNode = ptr::null_mut();
        let mut eb = SiftErrBuf::uninit_header();
        if sift_pg_sys::version::IS_PG19 {
            let mut ac = ApCteAdaptiveCx19 {
                query_string,
                cursor_options,
                bound_params,
                es: a4.cast_mut(),
                cx: a6.cast(),
                caller: a7.cast_mut().cast(),
                runs_agg: a9,
            };
            let st = sift_rs_cte_adaptive_plan(
                PgRef::from_raw(ptr::from_mut(&mut ac).cast()),
                PgRef::from_raw(parse.cast()),
                PgRef::from_raw(a5.cast()),
                PgRef::from_raw(a8.cast_mut().cast()),
                PgRef::from_raw(a9.cast_mut().cast()),
                &mut result,
                Some(&mut eb),
            );
            return check_rs(st, &eb, result as usize) as *mut sys::PlannedStmt;
        }
        let mut ac = ApCteAdaptiveCx18 {
            query_string,
            cursor_options,
            bound_params,
            cx: a5.cast(),
            caller: a6.cast(),
            runs_agg: a9,
        };
        let st = sift_rs_cte_adaptive_plan(
            PgRef::from_raw(ptr::from_mut(&mut ac).cast()),
            PgRef::from_raw(parse.cast()),
            PgRef::from_raw(a4.cast_mut().cast()),
            PgRef::from_raw(a7.cast_mut().cast()),
            PgRef::from_raw(a8.cast_mut().cast()),
            &mut result,
            Some(&mut eb),
        );
        check_rs(st, &eb, result as usize) as *mut sys::PlannedStmt
    }
}
