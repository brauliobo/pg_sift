//! Direct C-ABI exports and PG callback trampolines for BM25 (planner, seg_sql, test).

use core::ffi::{c_int, c_void};
use core::ptr;

use super::exports::{call_val, call_void};
#[cfg(feature = "testing")]
use super::seg_test;
use super::{plan, plan_build, plan_match, plan_path, seg_sql};
use crate::SiftSegEntry;
use crate::guard::opt_slice;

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

/// Prefix of `SiftMemTracker` (`src/core/memtrack.h`).
#[cfg(feature = "testing")]
#[repr(C)]
#[derive(Debug)]
pub struct CSiftMemTrackerHead {
    pub name: *const core::ffi::c_char,
    pub root_cx: *mut sift_abi::HostMemCtx,
}

/// C-ABI mirror of `Bm25VerifyWrap` prefix in `src/host_pg/bm25_pg_runtime.c`.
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

/// # Safety
/// `keys` must have `nkey` ints; `exprs` and `expr` must be valid PG nodes.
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

/// # Safety
/// `index` and `expr` must be valid PG planner nodes.
#[unsafe(no_mangle)]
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

/// # Safety
/// `clause`, `index`, and `query` must be valid pointers.
#[unsafe(no_mangle)]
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

/// # Safety
/// `expr` must be a valid PG `Node*`; `is_max` is optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_is_score_expr(
    expr: *mut sift_abi::PgNode,
    relid: u32,
    is_max: *mut bool,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            if let Some(m) = plan_match::is_score_expr(expr, relid)? {
                if !is_max.is_null() {
                    *is_max = m;
                }
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }
}

/// # Safety
/// `root` and `rel` must be valid PG planner pointers.
#[unsafe(no_mangle)]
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

/// # Safety
/// `root` and `rel` must be valid PG planner pointers.
#[unsafe(no_mangle)]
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

/// # Safety
/// `node` and `refs` must be valid pointers.
#[unsafe(no_mangle)]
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

/// # Safety
/// `node` must be a valid PG `Node*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reads_score_of(node: *mut sift_abi::PgNode, relid: u32) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            plan_match::reads_score_of(node, relid)
        })
    }
}

/// # Safety
/// `rel` must be a valid PG `RelOptInfo*`.
pub unsafe extern "C" fn is_partition(rel: *mut sift_abi::HostRelOptInfo) -> bool {
    unsafe { call_val(ptr::null_mut(), false, || plan_match::is_partition(rel)) }
}

/// # Safety
/// `root`, `rel`, and `pk` must be valid pointers.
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

/// # Safety
/// `root` must be a valid PG `PlannerInfo*`.
pub unsafe extern "C" fn scan_limit(root: *mut sift_abi::HostPlannerInfo, ranked: bool) -> i64 {
    unsafe { call_val(ptr::null_mut(), 0, || plan_match::scan_limit(root, ranked)) }
}

/// # Safety
/// Arguments must follow PostgreSQL `amcostestimate` contract.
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
            [*st, *tot, *sel, *cor, *pg] = plan_path::amcostestimate(root, path, loop_count)?;
            Ok(())
        });
    }
}

/// # Safety
/// `index` and `queries` must be valid PG planner pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_cost(
    index: *mut sift_abi::HostIndexOptInfo,
    queries: *mut sift_abi::PgList,
) -> f64 {
    unsafe {
        call_val(ptr::null_mut(), 0.0, || {
            plan_path::dict_cost(index, queries)
        })
    }
}

/// # Safety
/// `index`, `queries`, and output pointers must be valid.
pub unsafe extern "C" fn sift_query_estimate(
    index: *mut sift_abi::HostIndexOptInfo,
    queries: *mut sift_abi::PgList,
    docs: *mut f64,
    postings: *mut f64,
    dict: *mut f64,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            if let Some((d, p, dc)) = plan_path::query_estimate(index, queries)? {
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

/// # Safety
/// `root`, `rel`, and `tlist` must be valid PG planner pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn score_outputs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    tlist: *mut sift_abi::PgList,
) -> *mut sift_abi::PgList {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            plan_build::score_outputs(root, rel, tlist)
        })
    }
}

/// # Safety
/// `CustomPathMethods.PlanCustomPath` callback for ranked/unranked scan.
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
            plan_build::plan_scan(root, rel, best_path, tlist, clauses, custom_plans)
        })
    }
}

/// # Safety
/// `CustomPathMethods.PlanCustomPath` callback for count scan.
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
            plan_build::plan_count(root, best_path, tlist)
        })
    }
}

/// # Safety
/// `path` must be a valid PG `Path*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_scans_only(path: *mut sift_abi::PgNode) -> bool {
    unsafe { call_val(ptr::null_mut(), false, || plan::bm25_scans_only(path)) }
}

/// # Safety
/// `stmt` must be a valid PG `PlannedStmt*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_finish_plan(stmt: *mut c_void, scans: bool) {
    unsafe { call_void(ptr::null_mut(), || plan::finish_plan(stmt, scans)) };
}

/* ---- Seg SQL & Test C-ABI exports + callbacks ---- */

/// # Safety
/// `index`, `snap`, and `st` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_stats_snap(
    index: *mut sift_abi::HostRel,
    snap: *const c_void,
    st: *mut CSiftIndexStats,
) {
    unsafe { call_void(index, || seg_sql::bm25_stats_snap(index, snap, st)) };
}

/// # Safety
/// `index` and `st` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_stats(index: *mut sift_abi::HostRel, st: *mut CSiftIndexStats) {
    unsafe { call_void(index, || seg_sql::bm25_stats(index, st)) };
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maintenance_busy(index: *mut sift_abi::HostRel) -> bool {
    unsafe { call_val(index, false, || seg_sql::maintenance_busy(index)) }
}

/// # Safety
/// `ck` may be null or a valid `SiftCheck*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_check(ck: *mut c_void, indexoid: u32, heapallindexed: bool) {
    unsafe {
        call_void(ptr::null_mut(), || {
            seg_sql::bm25_check(ck, indexoid, heapallindexed)
        })
    };
}

/// # Safety
/// `arg` must be a valid `CBm25VerifyWrap*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_v_step_seg(arg: *mut c_void) {
    unsafe {
        let bv = &*arg.cast::<CBm25VerifyWrap>();
        call_void(bv.index, || {
            seg_sql::verify_step_segment(bv.index, bv.snap, bv.seg, bv.cxt, bv.rs_vctx)
        });
    }
}

/// # Safety
/// `arg` must be a valid `CBm25VerifyWrap*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_v_step_totals(arg: *mut c_void) {
    unsafe {
        let bv = &*arg.cast::<CBm25VerifyWrap>();
        call_void(bv.index, || {
            seg_sql::verify_step_totals(bv.index.cast(), bv.snap, bv.rs_vctx)
        });
    }
}

/// # Safety
/// `arg` must be a valid `CBm25VerifyWrap*`.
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
/// # Safety
/// `shared` must be a valid `SiftBuildShared*` or null.
pub unsafe fn mem_track(shared: *mut c_void, slot: c_int) {
    seg_test::mem_track_rs(shared, slot);
}

#[cfg(feature = "testing")]
pub fn mem_clear() {
    seg_test::mem_clear_rs();
}

#[cfg(feature = "testing")]
/// # Safety
/// Samples build memory usage into `sift_test_build_peak` / `SiftBuildShared`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mem_sample() {
    unsafe { call_void(ptr::null_mut(), seg_test::mem_sample_rs) };
}

#[cfg(feature = "testing")]
/// # Safety
/// `cx` must be a valid PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mem_watch(cx: *mut c_void) {
    unsafe {
        call_void(ptr::null_mut(), || {
            seg_test::mem_watch_rs(cx, ptr::null_mut())
        })
    };
}

#[cfg(feature = "testing")]
/// # Safety
/// `tracker` must be a valid `SiftMemTracker*`.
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
/// # Safety
/// Called by PG `MemoryContextCallback` on watched context reset/delete.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_mem_watch_gone_cb(arg: *mut c_void) -> bool {
    seg_test::mem_watch_gone_rs(arg)
}

#[cfg(feature = "testing")]
/// # Safety
/// Called by `TEST_MERGE_TERM` hook during merge tests.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_test_merge_term_cb(nterms: u32, df: u64) {
    unsafe { call_void(ptr::null_mut(), || seg_test::test_merge_term_rs(nterms, df)) };
}
