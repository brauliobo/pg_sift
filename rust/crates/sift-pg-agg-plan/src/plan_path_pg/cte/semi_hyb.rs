//! Rust port of hybrid/semi-join planner hooks, CustomScan methods, and `sift_ap_star_exec` from `postgres/plan/path/cte.c`.

use super::SyncMethods;
use crate::plan::host::operations::requests::ApStarExec;
use crate::plan::host::pg::try_pg;
use crate::plan::hybrid::bitmask::CSiftMatchKeys;
use crate::plan::s1::host::sift_rs_s1_call;
use crate::plan_path_pg::hybrid::{sift_ap_hyb_pathlist, sift_ap_hyb_upper_paths};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::par_abi_types::CSiftAggParShape;
use sift_host::SiftError;
use sift_pg_agg_abi::sys::hybrid_driver::{
    CSiftHybridBatch, SiftHybridBatchCheck, SiftHybridHeapCheck, SiftHybridHitFn, SiftHybridPageFn, SiftHybridSink,
};
use sift_pg_agg_exec::abi::par::{CSiftAggParEngine, CSiftAggParOwner};
use sift_pg_agg_exec::abi::spec::{CSiftAggScanStats, CSiftHybridStore, HybridParSbFn, HybridRecheckFn, HybridVerFn};
use sift_pg_agg_exec::shared::plan::s1::S1Io;
use sift_pg_base::abi::agg_types::CSiftStoreSchemaFull;
use sift_pg_base::abi::engine::CSiftVis;
use sift_pg_base::abi::shared_types::{CSiftArrQuery, CSiftPageMatch};
use sift_pg_base::pg::error::{callback_result, err_from_buf};
use sift_pg_base::pg::mcxt_switch;
use sift_pg_bm25::parallel::CSiftPar;
use sift_pg_sys::pg as sys;
use sift_plan_ir::hybrid_state_abi_types::CSiftHybridStats;

const INDEX_MAX_KEYS: usize = 32;
const DSA_ALLOC_NO_OOM: c_int = 0x0002;
const INVALID_DSA_POINTER: u64 = 0;

#[repr(C)]
struct ApHybShell {
    css: sys::CustomScanState,
    rs: *mut c_void,
    rs_owned: *mut c_void,
    iinfo: *mut sys::IndexInfo,
    heapslot: *mut sys::TupleTableSlot,
    out_tid: sys::ItemPointerData,
    vis: CSiftVis,
    par: CSiftPar,
    store: CSiftHybridStore,
    tsch: CSiftStoreSchemaFull,
    vmbuf: sys::Buffer,
    matches: CSiftMatchKeys,
    pm: CSiftPageMatch,
    fstats: CSiftAggScanStats,
    owner: CSiftAggParOwner,
    shape: CSiftAggParShape,
    eng: CSiftAggParEngine,
    stats: CSiftHybridStats,
    a_stats: CSiftHybridStats,
}

#[repr(C)]
pub struct ApHybridFields {
    pub rs: *mut c_void,
    pub rs_owned: *mut c_void,
    pub iinfo: *mut c_void,
    pub heapslot: *mut c_void,
    pub tsch: *mut c_void,
    pub owner: *mut c_void,
    pub shape: *mut c_void,
    pub eng: *mut c_void,
    pub store: *mut c_void,
    pub fstats: *mut c_void,
    pub par: *mut c_void,
    pub vmbuf: *mut c_void,
    pub matches: *mut c_void,
    pub vis: *mut c_void,
    pub out_tid: *mut c_void,
    pub sb_pages: u64,
}

#[repr(C)]
struct SiftMorsel {
    first: u64,
    n: u64,
}

#[repr(C)]
struct SiftAggFirstRow {
    ps: *mut sys::PlanState,
    heap: sys::Relation,
    qual: *mut sys::ExprState,
}

static mut AP_PREV_HYB_PATHLIST_HOOK: sys::set_rel_pathlist_hook_type = None;
static mut AP_PREV_HYB_UPPER_HOOK: sys::create_upper_paths_hook_type = None;
static mut AP_PREV_HYB_PLANNER_HOOK: sys::planner_hook_type = None;
static mut AP_SEMI_PLANNING: bool = false;
static mut AP_CUR_PAR_SHELL: *mut ApHybShell = ptr::null_mut();

unsafe extern "C-unwind" {
    fn sift_par_next_range(arg: *mut c_void, lo: *mut u32, hi: *mut u32) -> bool;
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_ap_s1_call(entry: u32, io: *mut S1Io) {
    let mut eb = SiftErrBuf::uninit_header();
    let st = unsafe { sift_rs_s1_call(entry, io, eb.as_mut_ptr()) };
    if st != SiftStatus::Ok {
        callback_result(Err(err_from_buf(st, &eb)))
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn ap_s1_call(entry: u32, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, i0: i64, i1: i64) -> u64 {
    let mut io = S1Io {
        subject: a0,
        input: a1,
        context: a2,
        target: a3,
        data: a4,
        callback: a5,
        mode: i0,
        detail: i1,
        ..Default::default()
    };
    unsafe { sift_ap_s1_call(entry, &mut io) };
    io.out[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_ap_semi_planning() -> bool {
    unsafe { AP_SEMI_PLANNING }
}

unsafe extern "C" fn ap_hyb_index_text(arg: *mut ()) -> *mut () {
    unsafe {
        let sh = &*arg.cast::<ApHybShell>();
        let mut v = [0 as sys::Datum; INDEX_MAX_KEYS];
        let mut nu = [false; INDEX_MAX_KEYS];
        sys::FormIndexDatum(sh.iinfo, sh.heapslot, sh.css.ss.ps.state, v.as_mut_ptr(), nu.as_mut_ptr());
        if nu[0] { ptr::null_mut() } else { sys::pg_detoast_datum_packed(v[0] as *mut sys::varlena).cast() }
    }
}

unsafe extern "C" fn ap_hyb_store_quals(a: *mut c_void, s: SiftHybridSink, sa: *mut c_void) {
    unsafe {
        ap_s1_call(239, a as usize as u64, s as usize as u64, sa as usize as u64, 0, 0, 0, 0, 0);
    }
}

unsafe extern "C" fn ap_hyb_store_bridge(
    a: *mut c_void,
    br: *const c_void,
    s: SiftHybridSink,
    sa: *mut c_void,
    st: *mut c_void,
) {
    unsafe {
        ap_s1_call(
            239,
            a as usize as u64,
            br as usize as u64,
            s as usize as u64,
            sa as usize as u64,
            st as usize as u64,
            0,
            1,
            0,
        );
    }
}

unsafe extern "C" fn ap_hyb_vis_batch(a: *mut c_void, b: *const CSiftHybridBatch, l: *mut u64) {
    unsafe {
        ap_s1_call(241, a as usize as u64, b as usize as u64, l as usize as u64, 0, 0, 0, 0, 0);
    }
}

unsafe extern "C" fn ap_hyb_heap_chk(a: *mut c_void, k: u64, q: bool) -> bool {
    unsafe { ap_s1_call(237, a as usize as u64, k, 0, 0, 0, 0, i64::from(q), 0) != 0 }
}

unsafe extern "C" fn ap_hyb_ver_a(
    a: *mut c_void,
    t: *mut sift_abi::ffi::CItemPointerData,
    w: bool,
    d: *mut *mut sift_abi::handles::Varlena,
) -> bool {
    unsafe { ap_s1_call(238, a as usize as u64, t as usize as u64, d as usize as u64, 0, 0, 0, 0, i64::from(w)) != 0 }
}
unsafe extern "C" fn ap_hyb_ver_b(
    a: *mut c_void,
    t: *mut sift_abi::ffi::CItemPointerData,
    w: bool,
    d: *mut *mut sift_abi::handles::Varlena,
) -> bool {
    unsafe { ap_s1_call(238, a as usize as u64, t as usize as u64, d as usize as u64, 0, 0, 0, 1, i64::from(w)) != 0 }
}
unsafe extern "C" fn ap_hyb_ver_pt(
    a: *mut c_void,
    t: *mut sift_abi::ffi::CItemPointerData,
    w: bool,
    d: *mut *mut sift_abi::handles::Varlena,
) -> bool {
    unsafe { ap_s1_call(238, a as usize as u64, t as usize as u64, d as usize as u64, 0, 0, 0, 2, i64::from(w)) != 0 }
}
unsafe extern "C" fn ap_hyb_ver_rest(
    a: *mut c_void,
    t: *mut sift_abi::ffi::CItemPointerData,
    w: bool,
    d: *mut *mut sift_abi::handles::Varlena,
) -> bool {
    unsafe { ap_s1_call(238, a as usize as u64, t as usize as u64, d as usize as u64, 0, 0, 0, 3, i64::from(w)) != 0 }
}
unsafe extern "C" fn ap_hyb_next_cand(a: *mut c_void, k: *mut u64, s: *mut f32) -> bool {
    unsafe { ap_s1_call(240, a as usize as u64, k as usize as u64, s as usize as u64, 0, 0, 0, 0, 0) != 0 }
}
unsafe extern "C" fn ap_hyb_next_hit(a: *mut c_void, k: *mut u64, s: *mut f32) -> bool {
    unsafe { ap_s1_call(240, a as usize as u64, k as usize as u64, s as usize as u64, 0, 0, 0, 1, 0) != 0 }
}
unsafe extern "C" fn ap_hyb_match_pages(a: *mut c_void, b: *mut u32, m: *mut u64) -> bool {
    unsafe { ap_s1_call(257, a as usize as u64, b as usize as u64, m as usize as u64, 0, 0, 0, 1, 0) != 0 }
}
unsafe extern "C" fn ap_hyb_row_sink(a: *mut c_void, b: *const CSiftHybridBatch) {
    unsafe {
        ap_s1_call(256, a as usize as u64, b as usize as u64, 0, 0, 0, 0, 0, 0);
    }
}
unsafe extern "C" fn ap_hyb_or_scan(a: *mut c_void, b: *const CSiftHybridBatch) {
    unsafe {
        ap_s1_call(256, a as usize as u64, b as usize as u64, 0, 0, 0, 0, 1, 0);
    }
}
unsafe extern "C" fn ap_hyb_fold_sink(a: *mut c_void, b: *const CSiftHybridBatch) {
    unsafe {
        ap_s1_call(267, a as usize as u64, b as usize as u64, 0, 0, 0, 0, 0, 0);
    }
}
unsafe extern "C" fn ap_hyb_or_agg(a: *mut c_void, b: *const CSiftHybridBatch) {
    unsafe {
        ap_s1_call(267, a as usize as u64, b as usize as u64, 0, 0, 0, 0, 1, 0);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_hyb_sink_of(sink: *mut c_void) -> SiftHybridSink {
    unsafe { core::mem::transmute(sink) }
}
unsafe extern "C" fn ap_hyb_agg_recheck(a: *mut c_void, k: u64) -> bool {
    unsafe { ap_hyb_heap_chk(a, k, true) }
}
unsafe extern "C" fn ap_hyb_vetted_later(_a: *mut c_void, _k: u64, _q: bool) -> bool {
    true
}
unsafe extern "C" fn ap_hyb_par_sb(a: *mut c_void, lo: *mut u32, hi: *mut u32) -> bool {
    unsafe { ap_s1_call(266, a as usize as u64, lo as usize as u64, hi as usize as u64, 0, 0, 0, 1, 0) != 0 }
}
unsafe extern "C" fn ap_hyb_par_hit(a: *mut c_void, k: *mut u64, s: *mut f32) -> bool {
    unsafe { ap_s1_call(266, a as usize as u64, k as usize as u64, s as usize as u64, 0, 0, 0, 2, 0) != 0 }
}
unsafe extern "C" fn ap_hyb_par_morsel(l: *mut c_void, m: *const SiftMorsel, _s: *mut c_void) {
    unsafe {
        ap_s1_call(
            266,
            AP_CUR_PAR_SHELL as usize as u64,
            sift_pg_agg_exec::par::fold_merge::sift_agg_par_local_group(l.cast()) as usize as u64,
            (*m).first,
            (*m).n,
            0,
            0,
            0,
            0,
        );
    }
}
unsafe extern "C" fn ap_hyb_iter_page(a: *mut c_void, blk: *mut u32, m: *mut u64) -> bool {
    unsafe { ap_s1_call(266, a as usize as u64, blk as usize as u64, m as usize as u64, 0, 0, 0, 3, 0) != 0 }
}

unsafe extern "C-unwind" fn ap_hyb_plan_path(
    r: *mut sys::PlannerInfo,
    rel: *mut sys::RelOptInfo,
    b: *mut sys::CustomPath,
    tl: *mut sys::List,
    cl: *mut sys::List,
    _cp: *mut sys::List,
) -> *mut sys::Plan {
    unsafe {
        ap_s1_call(
            212,
            r as usize as u64,
            rel as usize as u64,
            b as usize as u64,
            tl as usize as u64,
            cl as usize as u64,
            0,
            0,
            0,
        ) as usize as *mut sys::Plan
    }
}

unsafe extern "C-unwind" fn ap_hyb_agg_plan_path(
    r: *mut sys::PlannerInfo,
    _rel: *mut sys::RelOptInfo,
    b: *mut sys::CustomPath,
    tl: *mut sys::List,
    _cl: *mut sys::List,
    _cp: *mut sys::List,
) -> *mut sys::Plan {
    unsafe {
        ap_s1_call(213, r as usize as u64, b as usize as u64, tl as usize as u64, 0, 0, 0, 0, 0) as usize
            as *mut sys::Plan
    }
}

static AP_HYB_PATH_METHODS: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift Hybrid Scan".as_ptr(),
    PlanCustomPath: Some(ap_hyb_plan_path),
    ReparameterizeCustomPathByChild: None,
});

static AP_HYB_AGG_PATH_METHODS: SyncMethods<sys::CustomPathMethods> = SyncMethods(sys::CustomPathMethods {
    CustomName: c"Sift Hybrid Aggregate".as_ptr(),
    PlanCustomPath: Some(ap_hyb_agg_plan_path),
    ReparameterizeCustomPathByChild: None,
});

unsafe extern "C-unwind" fn ap_hyb_recheck(_ss: *mut sys::ScanState, _s: *mut sys::TupleTableSlot) -> bool {
    true
}

macro_rules! hyb_exec_fns {
    ($begin:ident, $next:ident, $rescan:ident, $end:ident, $explain:ident, $est:ident, $init_dsm:ident, $reinit_dsm:ident, $worker:ident, $base:expr) => {
        unsafe extern "C-unwind" fn $next(ss: *mut sys::ScanState) -> *mut sys::TupleTableSlot {
            unsafe {
                ap_s1_call($base + 1, ss as usize as u64, (*ss).ss_ScanTupleSlot as usize as u64, 0, 0, 0, 0, 0, 0)
                    as usize as *mut sys::TupleTableSlot
            }
        }
        unsafe extern "C-unwind" fn $begin(n: *mut sys::CustomScanState, e: *mut sys::EState, _f: c_int) {
            unsafe {
                ap_s1_call($base, n as usize as u64, e as usize as u64, 0, 0, 0, 0, 0, 0);
            }
        }
        unsafe extern "C-unwind" fn $rescan(n: *mut sys::CustomScanState) {
            unsafe {
                ap_s1_call($base + 2, n as usize as u64, 0, 0, 0, 0, 0, 0, 0);
            }
        }
        unsafe extern "C-unwind" fn $end(n: *mut sys::CustomScanState) {
            unsafe {
                ap_s1_call($base + 3, n as usize as u64, 0, 0, 0, 0, 0, 0, 0);
            }
        }
        unsafe extern "C-unwind" fn $explain(
            n: *mut sys::CustomScanState,
            a: *mut sys::List,
            e: *mut sys::ExplainState,
        ) {
            unsafe {
                ap_s1_call($base + 4, n as usize as u64, a as usize as u64, e as usize as u64, 0, 0, 0, 0, 0);
            }
        }
        unsafe extern "C-unwind" fn $est(n: *mut sys::CustomScanState, p: *mut sys::ParallelContext) -> usize {
            unsafe { ap_s1_call($base + 5, n as usize as u64, p as usize as u64, 0, 0, 0, 0, 0, 0) as usize }
        }
        unsafe extern "C-unwind" fn $init_dsm(
            n: *mut sys::CustomScanState,
            p: *mut sys::ParallelContext,
            c: *mut c_void,
        ) {
            unsafe {
                ap_s1_call($base + 5, n as usize as u64, p as usize as u64, c as usize as u64, 0, 0, 0, 1, 0);
            }
        }
        unsafe extern "C-unwind" fn $reinit_dsm(
            n: *mut sys::CustomScanState,
            p: *mut sys::ParallelContext,
            c: *mut c_void,
        ) {
            unsafe {
                ap_s1_call($base + 5, n as usize as u64, p as usize as u64, c as usize as u64, 0, 0, 0, 2, 0);
            }
        }
        unsafe extern "C-unwind" fn $worker(n: *mut sys::CustomScanState, _t: *mut sys::shm_toc, c: *mut c_void) {
            unsafe {
                ap_s1_call($base + 5, n as usize as u64, 0, c as usize as u64, 0, 0, 0, 3, 0);
            }
        }
    };
}

hyb_exec_fns!(
    ap_hyb_scan_begin,
    ap_hyb_scan_next,
    ap_hyb_scan_rescan,
    ap_hyb_scan_end,
    ap_hyb_scan_explain,
    ap_hyb_scan_est,
    ap_hyb_scan_init_dsm,
    ap_hyb_scan_reinit_dsm,
    ap_hyb_scan_worker,
    250
);
hyb_exec_fns!(
    ap_hyb_agg_begin,
    ap_hyb_agg_next,
    ap_hyb_agg_rescan,
    ap_hyb_agg_end,
    ap_hyb_agg_explain,
    ap_hyb_agg_est,
    ap_hyb_agg_init_dsm,
    ap_hyb_agg_reinit_dsm,
    ap_hyb_agg_worker,
    260
);

unsafe extern "C-unwind" fn ap_hyb_scan_exec(n: *mut sys::CustomScanState) -> *mut sys::TupleTableSlot {
    unsafe { sys::ExecScan(&raw mut (*n).ss, Some(ap_hyb_scan_next), Some(ap_hyb_recheck)) }
}

unsafe extern "C-unwind" fn ap_hyb_agg_shut(n: *mut sys::CustomScanState) {
    unsafe {
        ap_s1_call(265, n as usize as u64, 0, 0, 0, 0, 0, 4, 0);
    }
}

unsafe extern "C-unwind" fn ap_hyb_agg_exec(n: *mut sys::CustomScanState) -> *mut sys::TupleTableSlot {
    unsafe {
        let old = sys::CurrentMemoryContext;
        let s = sys::ExecScan(&raw mut (*n).ss, Some(ap_hyb_agg_next), Some(ap_hyb_recheck));
        mcxt_switch(old.cast());
        s
    }
}

static AP_HYB_EXEC_M: SyncMethods<sys::CustomExecMethods> = SyncMethods(sys::CustomExecMethods {
    CustomName: c"Sift Hybrid Scan".as_ptr(),
    BeginCustomScan: Some(ap_hyb_scan_begin),
    ExecCustomScan: Some(ap_hyb_scan_exec),
    EndCustomScan: Some(ap_hyb_scan_end),
    ReScanCustomScan: Some(ap_hyb_scan_rescan),
    MarkPosCustomScan: None,
    RestrPosCustomScan: None,
    EstimateDSMCustomScan: Some(ap_hyb_scan_est),
    InitializeDSMCustomScan: Some(ap_hyb_scan_init_dsm),
    ReInitializeDSMCustomScan: Some(ap_hyb_scan_reinit_dsm),
    InitializeWorkerCustomScan: Some(ap_hyb_scan_worker),
    ShutdownCustomScan: None,
    ExplainCustomScan: Some(ap_hyb_scan_explain),
});

static AP_HYB_AGG_EXEC_M: SyncMethods<sys::CustomExecMethods> = SyncMethods(sys::CustomExecMethods {
    CustomName: c"Sift Hybrid Aggregate".as_ptr(),
    BeginCustomScan: Some(ap_hyb_agg_begin),
    ExecCustomScan: Some(ap_hyb_agg_exec),
    EndCustomScan: Some(ap_hyb_agg_end),
    ReScanCustomScan: Some(ap_hyb_agg_rescan),
    MarkPosCustomScan: None,
    RestrPosCustomScan: None,
    EstimateDSMCustomScan: Some(ap_hyb_agg_est),
    InitializeDSMCustomScan: Some(ap_hyb_agg_init_dsm),
    ReInitializeDSMCustomScan: Some(ap_hyb_agg_reinit_dsm),
    InitializeWorkerCustomScan: Some(ap_hyb_agg_worker),
    ShutdownCustomScan: Some(ap_hyb_agg_shut),
    ExplainCustomScan: Some(ap_hyb_agg_explain),
});

unsafe extern "C-unwind" fn ap_hyb_create(_cscan: *mut sys::CustomScan) -> *mut sys::Node {
    unsafe {
        let st = sys::palloc0(size_of::<ApHybShell>()).cast::<ApHybShell>();
        (*st).css.ss.ps.type_ = sys::NodeTag::T_CustomScanState;
        (*st).css.methods = &AP_HYB_EXEC_M.0;
        st.cast()
    }
}

unsafe extern "C-unwind" fn ap_hyb_agg_create(_cscan: *mut sys::CustomScan) -> *mut sys::Node {
    unsafe {
        let st = sys::palloc0(size_of::<ApHybShell>()).cast::<ApHybShell>();
        (*st).css.ss.ps.type_ = sys::NodeTag::T_CustomScanState;
        (*st).css.methods = &AP_HYB_AGG_EXEC_M.0;
        st.cast()
    }
}

#[unsafe(no_mangle)]
pub static sift_hybrid_plan_methods: SyncMethods<sys::CustomScanMethods> = SyncMethods(sys::CustomScanMethods {
    CustomName: c"Sift Hybrid Scan".as_ptr(),
    CreateCustomScanState: Some(ap_hyb_create),
});

#[unsafe(no_mangle)]
pub static sift_hybrid_agg_plan_methods: SyncMethods<sys::CustomScanMethods> = SyncMethods(sys::CustomScanMethods {
    CustomName: c"Sift Hybrid Aggregate".as_ptr(),
    CreateCustomScanState: Some(ap_hyb_agg_create),
});

#[unsafe(no_mangle)]
pub static sift_ap_hyb_vetted_later: SiftHybridHeapCheck = ap_hyb_vetted_later;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_heap_chk: SiftHybridHeapCheck = ap_hyb_heap_chk;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_vis_batch: SiftHybridBatchCheck = ap_hyb_vis_batch;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_next_hit: SiftHybridHitFn = ap_hyb_next_hit;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_next_cand: SiftHybridHitFn = ap_hyb_next_cand;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_match_pages: SiftHybridPageFn = ap_hyb_match_pages;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_par_hit: SiftHybridHitFn = ap_hyb_par_hit;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_fold_sink: SiftHybridSink = ap_hyb_fold_sink;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_iter_page: SiftHybridPageFn = ap_hyb_iter_page;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_row_sink: SiftHybridSink = ap_hyb_row_sink;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_or_scan: SiftHybridSink = ap_hyb_or_scan;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_or_agg: SiftHybridSink = ap_hyb_or_agg;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_agg_recheck: HybridRecheckFn = ap_hyb_agg_recheck;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_par_sb: HybridParSbFn = ap_hyb_par_sb;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_index_text: sift_pg_agg_exec::abi::spec::HybridIndexTextFn = ap_hyb_index_text;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_ver_a: HybridVerFn = ap_hyb_ver_a;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_ver_b: HybridVerFn = ap_hyb_ver_b;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_ver_pt: HybridVerFn = ap_hyb_ver_pt;
#[unsafe(no_mangle)]
pub static sift_ap_hyb_ver_rest: HybridVerFn = ap_hyb_ver_rest;

#[unsafe(no_mangle)]
pub extern "C-unwind" fn sift_ap_s1_cb(idx: u32) -> *mut c_void {
    let p: *const c_void = match idx {
        0 => ptr::from_ref(&AP_HYB_PATH_METHODS.0).cast(),
        1 => ptr::from_ref(&AP_HYB_AGG_PATH_METHODS.0).cast(),
        2 => ptr::from_ref(&sift_hybrid_plan_methods.0).cast(),
        3 => ptr::from_ref(&sift_hybrid_agg_plan_methods.0).cast(),
        5 => ap_hyb_ver_a as *const c_void,
        6 => ap_hyb_ver_b as *const c_void,
        7 => ap_hyb_ver_pt as *const c_void,
        8 => ap_hyb_ver_rest as *const c_void,
        9 => sift_par_next_range as *const c_void,
        10 => ap_hyb_par_sb as *const c_void,
        21 => ap_hyb_agg_recheck as *const c_void,
        22 => ap_hyb_or_agg as *const c_void,
        23 => ap_hyb_or_scan as *const c_void,
        24 => ap_hyb_store_quals as *const c_void,
        25 => ap_hyb_store_bridge as *const c_void,
        26 => ap_hyb_index_text as *const c_void,
        27 => ap_hyb_par_morsel as *const c_void,
        _ => ptr::null(),
    };
    p.cast_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_hybrid_plan_base(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
) -> *mut sys::PlannedStmt {
    #[cfg(feature = "testing")]
    unsafe {
        if !super::paths::sift_plan_work.is_null() {
            (*super::paths::sift_plan_work).plan_passes += 1;
        }
    }
    unsafe {
        if let Some(prev) = AP_PREV_HYB_PLANNER_HOOK {
            prev(parse, query_string, cursor_options, bound_params)
        } else {
            sift_pg_sys::version::standard_planner_call(parse, query_string, cursor_options, bound_params)
        }
    }
}

unsafe extern "C-unwind" fn ap_semi_planner(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut io = S1Io { subject: parse as usize as u64, input: bound_params as usize as u64, ..Default::default() };
        sift_ap_s1_call(214, &mut io);
        let alt = io.out[0] as usize as *mut sys::Query;
        let std = if io.out[1] != 0 {
            ptr::null_mut()
        } else {
            sift_hybrid_plan_base(parse, query_string, cursor_options, bound_params)
        };
        if alt.is_null() {
            return std;
        }
        let outer = AP_SEMI_PLANNING;
        AP_SEMI_PLANNING = true;
        let hyb_res = try_pg(|| sift_hybrid_plan_base(alt, query_string, cursor_options, bound_params));
        AP_SEMI_PLANNING = outer;
        let hyb = match hyb_res {
            Ok(h) => h,
            Err(e) => return callback_result(Err(e)),
        };
        let std_tree = if std.is_null() { 0 } else { (*std).planTree as usize as u64 };
        if ap_s1_call(215, (*hyb).planTree as usize as u64, std_tree, 0, 0, 0, 0, 0, 0) != 0 {
            hyb
        } else if !std.is_null() {
            std
        } else {
            sift_hybrid_plan_base(parse, query_string, cursor_options, bound_params)
        }
    }
}

unsafe extern "C-unwind" fn ap_hyb_pathlist_hook(
    r: *mut sys::PlannerInfo,
    rel: *mut sys::RelOptInfo,
    rti: sys::Index,
    rte: *mut sys::RangeTblEntry,
) {
    unsafe {
        if let Some(prev) = AP_PREV_HYB_PATHLIST_HOOK {
            prev(r, rel, rti, rte);
        }
        sift_ap_hyb_pathlist(r, rel, rti, rte);
    }
}

unsafe extern "C-unwind" fn ap_hyb_upper_hook(
    r: *mut sys::PlannerInfo,
    s: sys::UpperRelationKind,
    input: *mut sys::RelOptInfo,
    out: *mut sys::RelOptInfo,
    ex: *mut c_void,
) {
    unsafe {
        if let Some(prev) = AP_PREV_HYB_UPPER_HOOK {
            prev(r, s, input, out, ex);
        }
        sift_ap_hyb_upper_paths(r, s, input, out, ex);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_hybrid_init() {
    unsafe {
        sys::RegisterCustomScanMethods(&sift_hybrid_plan_methods.0);
        sys::RegisterCustomScanMethods(&sift_hybrid_agg_plan_methods.0);
        AP_PREV_HYB_PLANNER_HOOK = sys::planner_hook;
        sys::planner_hook = Some(ap_semi_planner);
        AP_PREV_HYB_PATHLIST_HOOK = sys::set_rel_pathlist_hook;
        sys::set_rel_pathlist_hook = Some(ap_hyb_pathlist_hook);
        AP_PREV_HYB_UPPER_HOOK = sys::create_upper_paths_hook;
        sys::create_upper_paths_hook = Some(ap_hyb_upper_hook);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_ap_hybrid_fields(shell: *mut c_void) -> ApHybridFields {
    unsafe {
        let sh = shell.cast::<ApHybShell>();
        ApHybridFields {
            rs: ptr::addr_of_mut!((*sh).rs).cast(),
            rs_owned: ptr::addr_of_mut!((*sh).rs_owned).cast(),
            iinfo: ptr::addr_of_mut!((*sh).iinfo).cast(),
            heapslot: ptr::addr_of_mut!((*sh).heapslot).cast(),
            tsch: ptr::addr_of_mut!((*sh).tsch).cast(),
            owner: ptr::addr_of_mut!((*sh).owner).cast(),
            shape: ptr::addr_of_mut!((*sh).shape).cast(),
            eng: ptr::addr_of_mut!((*sh).eng).cast(),
            store: ptr::addr_of_mut!((*sh).store).cast(),
            fstats: ptr::addr_of_mut!((*sh).fstats).cast(),
            par: ptr::addr_of_mut!((*sh).par).cast(),
            vmbuf: ptr::addr_of_mut!((*sh).vmbuf).cast(),
            matches: ptr::addr_of_mut!((*sh).matches).cast(),
            vis: ptr::addr_of_mut!((*sh).vis).cast(),
            out_tid: ptr::addr_of_mut!((*sh).out_tid).cast(),
            sb_pages: u64::from(sift_pg_sys::pg_layout().sift_sb_pages),
        }
    }
}

pub(crate) fn star_exec(a: &mut ApStarExec) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let sub = a.action;
        let (p0, p1, p2, p3) = (a.state, a.input, a.context, a.output);
        if sub == 3 {
            let lz = p0.cast::<sift_pg_sys::SiftStarLazy>();
            if a.kind == 7 {
                let tid = p1.cast::<sys::ItemPointerData>();
                let valid = !tid.is_null() && (*tid).ip_posid != 0;
                a.action = u64::from(
                    valid && {
                        let heap = sift_pg_sys::pg_star_lazy_heap(lz);
                        let snap = sift_pg_sys::pg_star_lazy_snapshot(lz);
                        let slot = sift_pg_sys::pg_star_lazy_slot(lz);
                        (*(*heap).rd_tableam).tuple_fetch_row_version.unwrap_unchecked()(heap, tid, snap, slot)
                    },
                );
            } else if a.kind == 10 {
                let ssup = p0
                    .cast::<u8>()
                    .add(sift_pg_sys::pg_layout().star_lazy_tb_ssup)
                    .cast::<sys::SortSupportData>()
                    .add(a.limit as usize);
                let cmp = if a.flags != 0 && a.size != 0 {
                    0
                } else if a.flags != 0 {
                    if (*ssup).ssup_nulls_first { -1 } else { 1 }
                } else if a.size != 0 {
                    if (*ssup).ssup_nulls_first { 1 } else { -1 }
                } else {
                    (*ssup).comparator.unwrap_unchecked()(a.value as sys::Datum, a.count as sys::Datum, ssup)
                };
                a.kind = i64::from(cmp);
            } else if a.index == 1 {
                let scan = p0.cast::<sys::TableScanDescData>();
                let ok = (*(*(*scan).rs_rd).rd_tableam).scan_getnextslot.unwrap_unchecked()(
                    scan,
                    sys::ScanDirection::ForwardScanDirection,
                    p1.cast(),
                );
                a.action = u64::from(ok);
            } else {
                sys::table_endscan(p1.cast());
                a.state = (*p0.cast::<SiftAggFirstRow>()).qual.cast();
            }
        } else if sub == 4 {
            let sh = p0.cast::<ApHybShell>();
            let k = a.kind;
            if k == 0 {
                let cs = (*sh).css.ss.ps.plan.cast::<sys::CustomScan>();
                let sl = (*sh).css.ss.ss_ScanTupleSlot;
                let p: [u64; 24] = [
                    (*sh).rs as usize as u64,
                    cs as usize as u64,
                    (*sh).css.ss.ss_currentRelation as usize as u64,
                    (*sh).css.ss.ps.state as usize as u64,
                    (*cs).custom_private as usize as u64,
                    (*cs).custom_exprs as usize as u64,
                    (*cs).custom_scan_tlist as usize as u64,
                    (*(*sh).css.ss.ps.state).es_query_cxt as usize as u64,
                    ptr::addr_of_mut!((*sh).vis) as usize as u64,
                    ptr::addr_of_mut!((*sh).par) as usize as u64,
                    ptr::addr_of_mut!((*sh).matches) as usize as u64,
                    ptr::addr_of_mut!((*sh).pm) as usize as u64,
                    ptr::addr_of_mut!((*sh).stats) as usize as u64,
                    ptr::addr_of_mut!((*sh).out_tid) as usize as u64,
                    sl as usize as u64,
                    (*sl).tts_values as usize as u64,
                    (*sl).tts_isnull as usize as u64,
                    (*(*sl).tts_tupleDescriptor).natts as u64,
                    (*(*sh).css.ss.ps.ps_ExprContext).ecxt_per_tuple_memory as usize as u64,
                    i64::from(sys::work_mem) as u64,
                    ptr::addr_of_mut!((*sh).a_stats) as usize as u64,
                    ptr::addr_of_mut!((*sh).vmbuf) as usize as u64,
                    (*(*sh).css.ss.ps.state).es_snapshot as usize as u64,
                    u64::from((*cs).scan.scanrelid) | (u64::from((*cs).scan.plan.parallel_aware) << 32),
                ];
                ptr::copy_nonoverlapping(p.as_ptr(), p1.cast::<u64>(), 24);
                a.state = (*sh).rs.cast();
            } else if k == 8 {
                let aq = sys::MemoryContextAllocZero(p1.cast(), size_of::<CSiftArrQuery>()).cast::<CSiftArrQuery>();
                (*aq).kind = a.count as u32;
                let arr = sys::pg_detoast_datum(a.flags as *mut sys::varlena).cast::<sys::ArrayType>();
                *a = ApStarExec {
                    state: sys::array_create_iterator(arr, 0, ptr::null_mut()).cast(),
                    input: aq.cast(),
                    ..Default::default()
                };
            } else if k == 9 && a.value == 2 {
                let dsa = (*(*sh).css.ss.ps.state).es_query_dsa;
                if (a.count as usize) > (*sh).shape.shared_bytes {
                    crate::plan_path_pg::hybrid::pg_ereport_err(
                        sys::ERRCODE_PROGRAM_LIMIT_EXCEEDED as c_int,
                        c"hybrid directory exceeds the reserved parallel layout",
                        None,
                        Some(c"Set max_parallel_workers_per_gather = 0 for this query."),
                    );
                }
                let dp = if !dsa.is_null() {
                    sys::dsa_allocate_extended(dsa, a.count as usize, DSA_ALLOC_NO_OOM)
                } else {
                    INVALID_DSA_POINTER
                };
                if dp != INVALID_DSA_POINTER {
                    let addr = sys::dsa_get_address(dsa, dp);
                    if a.count > 0 && !p1.is_null() {
                        ptr::copy_nonoverlapping(p1.cast::<u8>(), addr.cast::<u8>(), a.count as usize);
                    }
                    a.state = addr.cast();
                }
                a.action = dp;
            } else if k == 9 && a.value == 3 {
                let old = mcxt_switch(a.slot.cast());
                let prev = AP_CUR_PAR_SHELL;
                AP_CUR_PAR_SHELL = sh;
                let slot = p2.cast::<sys::TupleTableSlot>();
                let res = try_pg(|| {
                    sift_pg_agg_exec::par::exec_strat::sift_agg_par_next(
                        p3.cast(),
                        (*slot).tts_values.cast(),
                        (*slot).tts_isnull,
                    )
                });
                AP_CUR_PAR_SHELL = prev;
                mcxt_switch(old);
                let got = match res {
                    Ok(v) => v,
                    Err(e) => return callback_result(Err(e)),
                };
                a.state = p3;
                a.action = u64::from(got);
            } else if k == 10 && a.value == 8 {
                let snap = (*(*sh).css.ss.ps.state).es_snapshot;
                let mvcc = !snap.is_null() && (*snap).snapshot_type == sys::SnapshotType::SNAPSHOT_MVCC;
                let av =
                    mvcc && (sys::visibilitymap_get_status(p1.cast(), a.size as u32, &raw mut (*sh).vmbuf) & 0x01) != 0;
                a.action = u64::from(av);
            }
        }
    })
}
