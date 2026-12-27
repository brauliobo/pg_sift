use super::exports::{call_val, call_void};
#[cfg(feature = "testing")]
use super::seg_test;
use super::{plan, plan_match, seg_sql};
use crate::SiftSegEntry;
use crate::guard::opt_slice;
use crate::planner_maintenance::plan::{build, path};
use core::ffi::{c_int, c_void};
use core::ptr;
/// C-ABI mirror of `ScoreRefs` (`src/bm25/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CScoreRefs {
    pub relid: u32,
    pub found: *mut sift_abi::PgList,
}
/// C-ABI mirror of `SiftIndexStats` (`src/core/ffi.h`).
#[repr(C)]
#[derive(Debug, Default)]
pub struct CSiftIndexStats {
    pub segments: i64,
    pub buffered_rows: i64,
    pub rows: i64,
    pub dead_rows: i64,
}
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Debug)]
pub struct CSiftMemTrackerHead {
    pub name: *const core::ffi::c_char,
    pub root_cx: *mut sift_abi::HostMemCtx,
}
/// C-ABI mirror of `Bm25VerifyWrap` prefix in `host_pg/bm25_pg_runtime.c`.
#[repr(C)]
#[derive(Debug)]
pub struct CBm25VerifyWrap {
    pub index: *mut sift_abi::HostRel,
    pub snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    pub seg: *const SiftSegEntry,
    pub cxt: *mut sift_abi::HostMemCtx,
    pub snapshot: *mut sift_abi::HostSnap,
    pub rs_vctx: *mut c_void,
}
/* ---- Planner C-ABI exports + callbacks ---- */
pub unsafe fn sift_key_is_whole(
    nkey: c_int,
    keys: *const c_int,
    exprs: *const sift_abi::PgList,
    relid: u32,
    expr: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            let ks = opt_slice(keys, nkey.max(0) as usize);
            plan_match::key_is_whole(ks.len(), ks, exprs.cast_mut(), relid, expr)
        })
    }
}
pub unsafe extern "C" fn sift_index_matches_key(
    index: *mut sift_abi::HostIndexOptInfo,
    expr: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            plan_match::index_matches_key(index, expr)
        })
    }
}
pub unsafe extern "C" fn sift_match_clause(
    clause: *mut sift_abi::PgNode,
    index: *mut sift_abi::HostIndexOptInfo,
    query: *mut *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            if let Some(q) = plan_match::match_clause(clause, index)? {
                *query = q;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }
}
pub unsafe extern "C" fn sift_is_score_expr(
    expr: *mut sift_abi::PgNode,
    relid: u32,
    is_max: *mut bool,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            if let Some(m) = plan_match::is_score_expr(expr, relid)? {
                sift_pg_base::guard::write_opt(is_max, m);
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }
}
pub unsafe extern "C" fn rel_secured(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            plan_match::rel_secured(root, rel)
        })
    }
}
pub unsafe extern "C" fn score_exprs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> *mut sift_abi::PgList {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            plan_match::score_exprs(root, rel)
        })
    }
}
pub unsafe extern "C" fn score_walker(node: *mut sift_abi::PgNode, refs: *mut CScoreRefs) -> bool {
    unsafe {
        call_void(ptr::null_mut(), || {
            let r = &mut *refs;
            r.found = plan_match::score_walker_collect(node, r.relid, r.found)?;
            Ok(())
        });
    }
    false
}
pub unsafe extern "C" fn reads_score_of(node: *mut sift_abi::PgNode, relid: u32) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            plan_match::reads_score_of(node, relid)
        })
    }
}
pub unsafe extern "C" fn is_partition(rel: *mut sift_abi::HostRelOptInfo) -> bool {
    unsafe { call_val(ptr::null_mut(), false, || plan_match::is_partition(rel)) }
}
pub unsafe extern "C" fn sorted_by_score(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    pk: *mut *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            if let Some(p) = plan_match::sorted_by_score(root, rel)? {
                *pk = p;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }
}
pub unsafe extern "C" fn scan_limit(root: *mut sift_abi::HostPlannerInfo, ranked: bool) -> i64 {
    unsafe { call_val(ptr::null_mut(), 0, || plan_match::scan_limit(root, ranked)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_amcostestimate(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut sift_abi::PgNode,
    loop_count: f64,
    st: *mut f64,
    tot: *mut f64,
    sel: *mut f64,
    cor: *mut f64,
    pg: *mut f64,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            [*st, *tot, *sel, *cor, *pg] = path::amcostestimate(root, path, loop_count)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_dict_cost(
    index: *mut sift_abi::HostIndexOptInfo,
    queries: *mut sift_abi::PgList,
) -> f64 {
    unsafe { call_val(ptr::null_mut(), 0.0, || path::dict_cost(index, queries)) }
}
pub unsafe extern "C" fn sift_query_estimate(
    index: *mut sift_abi::HostIndexOptInfo,
    queries: *mut sift_abi::PgList,
    docs: *mut f64,
    postings: *mut f64,
    dict: *mut f64,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            if let Some((d, p, dc)) = path::query_estimate(index, queries)? {
                *docs = d;
                *postings = p;
                *dict = dc;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }
}
pub unsafe extern "C" fn score_outputs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    tlist: *mut sift_abi::PgList,
) -> *mut sift_abi::PgList {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            build::score_outputs(root, rel, tlist)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_plan_scan_cb(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    best_path: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgList,
    clauses: *mut sift_abi::PgList,
    custom_plans: *mut sift_abi::PgList,
) -> *mut sift_abi::PgNode {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            build::plan_scan(root, rel, best_path, tlist, clauses, custom_plans)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_plan_count_cb(
    root: *mut sift_abi::HostPlannerInfo,
    _rel: *mut c_void,
    best_path: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgList,
    _clauses: *mut c_void,
    _custom_plans: *mut c_void,
) -> *mut sift_abi::PgNode {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            build::plan_count(root, best_path, tlist)
        })
    }
}
pub unsafe extern "C" fn sift_bm25_scans_only(path: *mut sift_abi::PgNode) -> bool {
    unsafe { call_val(ptr::null_mut(), false, || plan::bm25_scans_only(path)) }
}
pub unsafe extern "C" fn sift_finish_plan(stmt: *mut c_void, scans: bool) {
    unsafe { call_void(ptr::null_mut(), || plan::finish_plan(stmt, scans)) };
}
/* ---- Seg SQL & Test C-ABI exports + callbacks ---- */
pub unsafe extern "C" fn sift_bm25_stats_snap(
    index: *mut sift_abi::HostRel,
    snap: *const c_void,
    st: *mut CSiftIndexStats,
) {
    unsafe { call_void(index, || seg_sql::bm25_stats_snap(index, snap, st)) };
}
pub unsafe extern "C" fn sift_bm25_stats(index: *mut sift_abi::HostRel, st: *mut CSiftIndexStats) {
    unsafe { call_void(index, || seg_sql::bm25_stats(index, st)) };
}
pub unsafe extern "C" fn sift_maintenance_busy(index: *mut sift_abi::HostRel) -> bool {
    unsafe { call_val(index, false, || seg_sql::maintenance_busy(index)) }
}
pub unsafe extern "C" fn sift_bm25_check(ck: *mut c_void, indexoid: u32, heapallindexed: bool) {
    unsafe {
        call_void(ptr::null_mut(), || {
            seg_sql::bm25_check(ck, indexoid, heapallindexed)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_v_step_seg(arg: *mut c_void) {
    unsafe {
        let bv = &*arg.cast::<CBm25VerifyWrap>();
        call_void(bv.index, || {
            seg_sql::verify_step_segment(bv.index, bv.snap, bv.seg, bv.cxt, bv.rs_vctx)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_v_step_totals(arg: *mut c_void) {
    unsafe {
        let bv = &*arg.cast::<CBm25VerifyWrap>();
        call_void(bv.index, || {
            seg_sql::verify_step_totals(bv.index.cast(), bv.snap, bv.rs_vctx)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_v_step_heap(arg: *mut c_void) {
    unsafe {
        let bv = &*arg.cast::<CBm25VerifyWrap>();
        call_void(bv.index, || {
            seg_sql::verify_step_heap(bv.index, bv.snap, bv.snapshot, bv.cxt, bv.rs_vctx)
        });
    }
}
#[cfg(feature = "testing")]
pub unsafe fn mem_track(shared: *mut c_void, slot: c_int) {
    seg_test::mem_track_rs(shared, slot);
}
#[cfg(feature = "testing")]
pub fn mem_clear() {
    seg_test::mem_clear_rs();
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mem_sample() {
    unsafe { call_void(ptr::null_mut(), seg_test::mem_sample_rs) };
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mem_watch(cx: *mut c_void) {
    unsafe {
        call_void(ptr::null_mut(), || {
            seg_test::mem_watch_rs(cx, ptr::null_mut())
        })
    };
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mem_watch_tracker(tracker: *mut CSiftMemTrackerHead) {
    unsafe {
        let cx = (*tracker).root_cx;
        call_void(ptr::null_mut(), || {
            seg_test::mem_watch_rs(cx.cast(), tracker.cast())
        });
    }
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_mem_watch_gone_cb(arg: *mut c_void) -> bool {
    seg_test::mem_watch_gone_rs(arg)
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_test_merge_term_cb(nterms: u32, df: u64) {
    unsafe { call_void(ptr::null_mut(), || seg_test::test_merge_term_rs(nterms, df)) };
}
#[cfg(not(feature = "host-embed"))]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_planner_maintenance_exports_plan: sift_pg_base::FnTable<15> =
    sift_pg_base::FnTable([
        reads_score_of as *const ::core::ffi::c_void,
        rel_secured as *const ::core::ffi::c_void,
        score_exprs as *const ::core::ffi::c_void,
        score_outputs as *const ::core::ffi::c_void,
        score_walker as *const ::core::ffi::c_void,
        sift_bm25_check as *const ::core::ffi::c_void,
        sift_bm25_scans_only as *const ::core::ffi::c_void,
        sift_bm25_stats as *const ::core::ffi::c_void,
        sift_bm25_stats_snap as *const ::core::ffi::c_void,
        sift_dict_cost as *const ::core::ffi::c_void,
        sift_finish_plan as *const ::core::ffi::c_void,
        sift_index_matches_key as *const ::core::ffi::c_void,
        sift_is_score_expr as *const ::core::ffi::c_void,
        sift_maintenance_busy as *const ::core::ffi::c_void,
        sift_match_clause as *const ::core::ffi::c_void,
    ]);
