//! Direct C-ABI exports and PG callback trampolines for BM25 Slice B (planner, seg_sql, test).

use core::ffi::{c_int, c_void};
use core::ptr;

use super::Bm25PgCall;
use super::exports::{call_val, call_void};
use super::plan;
use super::plan_attr;
use super::plan_build;
use super::plan_match;
use super::plan_path;
use super::seg_sql;
#[cfg(feature = "testing")]
use super::seg_test;
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::opt_slice;

/// C-ABI mirror of `SiftFilterEst` (`src/bm25/pushdown.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFilterEst {
    pub cost: f64,
    pub sel: f64,
    pub start: f64,
    pub span: f64,
}

/// C-ABI mirror of `ScoreRefs` (`src/bm25/planner/int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CScoreRefs {
    pub relid: u32,
    pub found: *mut c_void,
}

/// C-ABI mirror of `SiftIndexStats` (`src/core/explain.h`).
#[repr(C)]
#[derive(Debug)]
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
    pub root_cx: *mut c_void,
}

/// C-ABI mirror of `Bm25VerifyWrap` prefix in `src/host_pg/bm25_pg_b.c`.
#[repr(C)]
#[derive(Debug)]
pub struct CBm25VerifyWrap {
    pub index: *mut c_void,
    pub snap: *mut c_void,
    pub seg: *const SiftSegEntry,
    pub cxt: *mut c_void,
    pub snapshot: *mut c_void,
    pub rs_vctx: *mut c_void,
}

/* ---- Planner C-ABI exports + callbacks ---- */

/// # Safety
/// `root` and `rel` must be valid PG planner pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_bitmap_path(
    root: *mut c_void,
    rel: *mut c_void,
) -> *mut c_void {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            plan_attr::filter_bitmap_path(root, rel)
        })
    }
}

/// # Safety
/// `root`, `rel`, `bp`, and `est` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_estimate(
    root: *mut c_void,
    rel: *mut c_void,
    bp: *mut c_void,
    est: *mut CSiftFilterEst,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            let e = plan_attr::filter_estimate(root, rel, bp)?;
            (*est).cost = e.cost;
            (*est).sel = e.sel;
            (*est).start = e.start;
            (*est).span = e.span;
            Ok(())
        });
    }
}

/// # Safety
/// `root` and `bitmap` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_plan_deps(root: *mut c_void, bitmap: *mut c_void) {
    unsafe {
        call_void(ptr::null_mut(), || {
            plan_attr::filter_plan_deps(root, bitmap)
        })
    };
}

/// # Safety
/// `keys` must have `nkey` ints; `exprs` and `expr` must be valid PG nodes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_is_whole(
    nkey: c_int,
    keys: *const c_int,
    exprs: *const c_void,
    relid: u32,
    expr: *mut c_void,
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
pub unsafe extern "C" fn sift_index_matches_key(index: *mut c_void, expr: *mut c_void) -> bool {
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
    clause: *mut c_void,
    index: *mut c_void,
    query: *mut *mut c_void,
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
    expr: *mut c_void,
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
pub unsafe extern "C" fn rel_secured(root: *mut c_void, rel: *mut c_void) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            plan_match::rel_secured(root, rel)
        })
    }
}

/// # Safety
/// `ri` must be a valid PG `RestrictInfo*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rinfo_pushable(ri: *mut c_void) -> bool {
    unsafe { call_val(ptr::null_mut(), false, || plan_match::rinfo_pushable(ri)) }
}

/// # Safety
/// `stmt` and `plan_node` must be valid PG planner pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tie_node(stmt: *mut c_void, plan_node: *mut c_void) {
    unsafe { call_void(ptr::null_mut(), || plan_match::tie_node(stmt, plan_node)) };
}

/// # Safety
/// `root` and `rel` must be valid PG planner pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn score_exprs(root: *mut c_void, rel: *mut c_void) -> *mut c_void {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            plan_match::score_exprs(root, rel)
        })
    }
}

/// # Safety
/// `node` and `refs` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn score_walker(node: *mut c_void, refs: *mut CScoreRefs) -> bool {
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
pub unsafe extern "C" fn reads_score_of(node: *mut c_void, relid: u32) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            plan_match::reads_score_of(node, relid)
        })
    }
}

/// # Safety
/// `rel` must be a valid PG `RelOptInfo*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn is_partition(rel: *mut c_void) -> bool {
    unsafe { call_val(ptr::null_mut(), false, || plan_match::is_partition(rel)) }
}

/// # Safety
/// `root`, `rel`, and `pk` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sorted_by_score(
    root: *mut c_void,
    rel: *mut c_void,
    pk: *mut *mut c_void,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn scan_limit(root: *mut c_void, ranked: bool) -> i64 {
    unsafe { call_val(ptr::null_mut(), 0, || plan_match::scan_limit(root, ranked)) }
}

/// # Safety
/// Arguments must follow PostgreSQL `amcostestimate` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_amcostestimate(
    root: *mut c_void,
    path: *mut c_void,
    loop_count: f64,
    st: *mut f64,
    tot: *mut f64,
    sel: *mut f64,
    cor: *mut f64,
    pg: *mut f64,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            let mut c = Bm25PgCall::zeroed();
            c.p[0] = root;
            c.p[1] = path;
            c.f[0] = loop_count;
            plan_path::amcostestimate(&mut c)?;
            *st = c.f[0];
            *tot = c.f[1];
            *sel = c.f[2];
            *cor = c.f[3];
            *pg = f64::from_bits(c.u[0]);
            Ok(())
        });
    }
}

/// # Safety
/// `index` and `queries` must be valid PG planner pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_cost(index: *mut c_void, queries: *mut c_void) -> f64 {
    unsafe {
        call_val(ptr::null_mut(), 0.0, || {
            plan_path::dict_cost(index, queries)
        })
    }
}

/// # Safety
/// `index`, `queries`, and output pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_query_estimate(
    index: *mut c_void,
    queries: *mut c_void,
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
    root: *mut c_void,
    rel: *mut c_void,
    tlist: *mut c_void,
) -> *mut c_void {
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
    root: *mut c_void,
    rel: *mut c_void,
    best_path: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    custom_plans: *mut c_void,
) -> *mut c_void {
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
    root: *mut c_void,
    _rel: *mut c_void,
    best_path: *mut c_void,
    tlist: *mut c_void,
    _clauses: *mut c_void,
    _custom_plans: *mut c_void,
) -> *mut c_void {
    unsafe {
        call_val(ptr::null_mut(), ptr::null_mut(), || {
            plan_build::plan_count(root, best_path, tlist)
        })
    }
}

/// # Safety
/// `path` must be a valid PG `Path*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_scans_only(path: *mut c_void) -> bool {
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
    index: *mut c_void,
    snap: *const c_void,
    st: *mut CSiftIndexStats,
) {
    unsafe { call_void(index, || seg_sql::bm25_stats_snap(index, snap, st)) };
}

/// # Safety
/// `index` and `st` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_stats(index: *mut c_void, st: *mut CSiftIndexStats) {
    unsafe { call_void(index, || seg_sql::bm25_stats(index, st)) };
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maintenance_busy(index: *mut c_void) -> bool {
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
            seg_sql::verify_step_totals(bv.index, bv.snap, bv.rs_vctx)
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mem_track(shared: *mut c_void, slot: c_int) {
    seg_test::mem_track_rs(shared, slot);
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn mem_clear() {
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
            seg_test::mem_watch_rs(cx, tracker.cast())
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
