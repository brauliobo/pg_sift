use super::directory::IndexDirectory;
use super::exports::{call_val, call_void};
use super::pg_syms::pg_try;
use super::seg_sql::stats;
use super::seg_verify::{VerifyCtx, verify_index};
#[cfg(feature = "testing")]
use super::segment_diagnostics;
use super::sql_open::maintenance_busy;
use super::{plan, plan_match};
use crate::SiftSegEntry;
use crate::bm25::{sift_dir_read, sift_store_verify};
use crate::guard::opt_slice;
use crate::planner_maintenance::plan::ast::{PlanList, PlanNode, plan_live};
use crate::planner_maintenance::plan::{build, path};
use crate::text_index::TextIndex;
use core::ffi::c_int;
#[cfg(feature = "testing")]
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_host::SiftError;
use sift_pg_base::sys::pg;
/// C-ABI mirror of `ScoreRefs` (`src/bm25/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CScoreRefs {
    pub relid: u32,
    pub found: *mut sift_abi::PgList,
}
pub use sift_pg_base::abi::shared_types::CSiftIndexStats;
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
    pub seen: *mut Option<VerifyCtx>,
}
/* ---- Planner C-ABI exports + callbacks ---- */
pub unsafe extern "C" fn score_walker(node: *mut sift_abi::PgNode, refs: *mut CScoreRefs) -> bool {
    unsafe {
        call_void(None, || {
            let r = &mut *refs;
            r.found = plan_match::score_walker_collect(
                PlanNode::from_raw(node.cast()),
                r.relid,
                PlanList::from_raw(r.found.cast()),
            )?
            .as_ptr()
            .cast();
            Ok(())
        });
    }
    false
}
/* ---- Steps of the check of an index ---- */
/// Runs a step of the check with what the steps before it saw.
///
/// # Safety
/// `check` must belong to a running check, after its first step.
unsafe fn verify_step(
    check: &CBm25VerifyWrap,
    step: impl FnOnce(&CBm25VerifyWrap, &TextIndex, &mut VerifyCtx) -> Result<(), SiftError>,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller's; the check holds its index open.
    unsafe {
        sift_pg_base::pg::OnRelation::on_relation(
            (|| -> Result<_, sift_host::SiftError> {
                let seen = (*check.seen).as_mut().ok_or_else(|| SiftError::invariant("a check has not begun"))?;
                step(check, TextIndex::from_raw(check.index), seen)
            })(),
            check.index.cast::<sift_abi::HostRel>().as_ref(),
        )
    }
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_store_rs_entry)]
pub unsafe fn bm25_v_step_store_rs(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
    // SAFETY: as in `verify_step`; the snapshot lives as long as the check.
    unsafe {
        sift_pg_base::pg::OnRelation::on_relation(
            (|| -> Result<_, sift_host::SiftError> {
                check.snap = pg_try(|| {
                    sift_store_verify(check.index);
                    sift_dir_read(check.index)
                })?;
                *check.seen = Some(VerifyCtx::begin(TextIndex::from_raw(check.index), check.snap)?);
                Ok(())
            })(),
            check.index.cast::<sift_abi::HostRel>().as_ref(),
        )?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_seg_entry)]
pub unsafe fn bm25_v_step_seg(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
    // SAFETY: as in `verify_step`; the check sets the segment of the step.
    unsafe { verify_step(check, |check, index, seen| seen.segment(index, &*check.seg, &*check.cxt))? }
    Ok(())
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_totals_entry)]
pub unsafe fn bm25_v_step_totals(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
    // SAFETY: as in `verify_step`.
    unsafe { verify_step(check, |_, _, seen| seen.totals())? }
    Ok(())
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_heap_entry)]
pub unsafe fn bm25_v_step_heap(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
    // SAFETY: as in `verify_step`; the check has a snapshot of the table.
    unsafe { verify_step(check, |check, index, seen| seen.heap(index, &*check.snapshot))? }
    Ok(())
}
#[cfg(feature = "testing")]
pub(crate) use segment_diagnostics::mem_clear_rs as mem_clear;
#[cfg(feature = "testing")]
pub(crate) use segment_diagnostics::mem_track_rs as mem_track;
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = mem_sample_entry)]
pub unsafe fn mem_sample() -> Result<(), sift_host::SiftError> {
    (segment_diagnostics::mem_sample_rs)()?;
    Ok(())
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn mem_watch(cx: *mut sift_abi::HostMemCtx) {
    unsafe { call_void(None, || segment_diagnostics::mem_watch_rs(cx.cast(), ptr::null_mut())) };
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn mem_watch_tracker(tracker: *mut CSiftMemTrackerHead) {
    unsafe {
        let cx = (*tracker).root_cx;
        call_void(None, || segment_diagnostics::mem_watch_rs(cx.cast(), tracker.cast()));
    }
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn bm25_mem_watch_gone_cb(arg: *mut c_void) -> bool {
    segment_diagnostics::mem_watch_gone_rs(arg)
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn bm25_test_merge_term_cb(nterms: u32, df: u64) {
    unsafe { call_void(None, || segment_diagnostics::test_merge_term_rs(nterms, df)) };
}
#[cfg(not(feature = "host-embed"))]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_planner_maintenance_exports_plan: sift_pg_base::FnTable<12> = sift_pg_base::FnTable([
    reads_score_of as *const (),
    rel_secured as *const (),
    score_exprs as *const (),
    score_outputs as *const (),
    score_walker as *const (),
    sift_bm25_check as *const (),
    sift_bm25_stats as *const (),
    sift_bm25_stats_snap as *const (),
    sift_finish_plan as *const (),
    sift_index_matches_key as *const (),
    sift_is_score_expr as *const (),
    sift_maintenance_busy as *const (),
]);
use super::exports::bm25_exports;
bm25_exports! {
    pub unsafe fn sift_key_is_whole(nkey: c_int, keys: *const c_int, exprs: *const sift_abi::PgList, relid: u32, expr: *mut sift_abi::PgNode) -> bool => val(ptr::null_mut(), false, { let ks = opt_slice(keys, nkey.max(0) as usize); plan_match::key_is_whole(ks.len(), ks, PlanList::from_raw(exprs.cast()), relid, PlanNode::from_raw(expr.cast())) });
    pub unsafe fn is_partition(rel: *mut sift_abi::HostRelOptInfo) -> bool => val(ptr::null_mut(), false, plan_match::is_partition(plan_live(rel)?));
    pub unsafe fn sorted_by_score(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, pk: *mut *mut sift_abi::PgNode) -> bool => val(ptr::null_mut(), false, { if let Some(p) = plan_match::sorted_by_score(plan_live(root)?, plan_live(rel)?)? { *pk = p.as_ptr().cast(); Ok(true) } else { Ok(false) } });
    pub unsafe fn scan_limit(root: *mut sift_abi::HostPlannerInfo, ranked: bool) -> i64 => val(ptr::null_mut(), 0, plan_match::scan_limit(plan_live(root)?, ranked));
    pub unsafe fn sift_query_estimate(index: *mut sift_abi::HostIndexOptInfo, queries: *mut sift_abi::PgList, docs: *mut f64, postings: *mut f64, dict: *mut f64) -> bool => val(ptr::null_mut(), false, { if let Some((d, p, dc)) = path::query_estimate(plan_live(index)?, PlanList::from_raw(queries.cast()))? { *docs = d; *postings = p; *dict = dc; Ok(true) } else { Ok(false) } });
}
bm25_exports! {
    pub unsafe extern "C" fn sift_index_matches_key(index: *mut sift_abi::HostIndexOptInfo, expr: *mut sift_abi::PgNode) -> bool => val(ptr::null_mut(), false, { plan_match::index_matches_key(plan_live(index)?, PlanNode::from_raw(expr.cast())) });
    pub unsafe extern "C" fn sift_is_score_expr(expr: *mut sift_abi::PgNode, relid: u32, is_max: *mut bool) -> bool => val(ptr::null_mut(), false, { if let Some(m) = plan_match::is_score_expr(PlanNode::from_raw(expr.cast()), relid)? { sift_pg_base::guard::write_opt(is_max, m); Ok(true) } else { Ok(false) } });
    pub unsafe extern "C" fn rel_secured(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> bool => val(ptr::null_mut(), false, { plan_match::rel_secured(plan_live(root)?, plan_live(rel)?) });
    pub unsafe extern "C" fn score_exprs(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> *mut sift_abi::PgList => val(ptr::null_mut(), ptr::null_mut(), { plan_match::score_exprs(plan_live(root)?, plan_live(rel)?).map(|l| l.as_ptr().cast()) });
    pub unsafe extern "C" fn reads_score_of(node: *mut sift_abi::PgNode, relid: u32) -> bool => val(ptr::null_mut(), false, { plan_match::reads_score_of(PlanNode::from_raw(node.cast()), relid) });
    pub unsafe extern "C" fn score_outputs(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, tlist: *mut sift_abi::PgList) -> *mut sift_abi::PgList => val(ptr::null_mut(), ptr::null_mut(), { build::score_outputs(plan_live(root)?, plan_live(rel)?, PlanList::from_raw(tlist.cast())).map(|l| l.as_ptr().cast()) });
    #[unsafe(no_mangle)] pub unsafe extern "C" fn bm25_plan_scan_cb(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, best_path: *mut sift_pg_base::sys::pg::CustomPath, tlist: *mut sift_abi::PgList, clauses: *mut sift_abi::PgList, custom_plans: *mut sift_abi::PgList) -> *mut sift_pg_base::sys::pg::Plan => val(ptr::null_mut(), ptr::null_mut(), { build::plan_scan(plan_live(root)?, plan_live(rel)?, plan_live(best_path)?, PlanList::from_raw(tlist.cast()), PlanList::from_raw(clauses.cast()), PlanList::from_raw(custom_plans.cast())).map(|plan| plan.as_ptr().cast()) });
    #[unsafe(no_mangle)] pub unsafe extern "C" fn bm25_plan_count_cb(root: *mut sift_abi::HostPlannerInfo, _rel: *mut sift_abi::HostRelOptInfo, best_path: *mut sift_pg_base::sys::pg::CustomPath, tlist: *mut sift_abi::PgList, _clauses: *mut sift_abi::PgList, _custom_plans: *mut sift_abi::PgList) -> *mut sift_pg_base::sys::pg::Plan => val(ptr::null_mut(), ptr::null_mut(), { build::plan_count(plan_live(root)?, plan_live(best_path)?, PlanList::from_raw(tlist.cast())).map(|plan| plan.as_ptr().cast()) });
    pub unsafe extern "C" fn sift_maintenance_busy(index: *mut sift_abi::HostRel) -> bool => val(index, false, maintenance_busy(&*index));
}
bm25_exports! {
    pub unsafe extern "C-unwind" fn sift_amcostestimate(root: *mut pg::PlannerInfo, index_path: *mut pg::IndexPath, loop_count: f64, startup: *mut f64, total: *mut f64, selectivity: *mut f64, correlation: *mut f64, pages: *mut f64) => void(ptr::null_mut(), { [*startup, *total, *selectivity, *correlation, *pages] = path::amcostestimate(plan_live(root)?, plan_live(index_path)?, loop_count)?; Ok(()) });
    pub unsafe extern "C" fn sift_finish_plan(stmt: *mut sift_pg_base::sys::pg::PlannedStmt, scans: bool) => void(ptr::null_mut(), plan::finish_plan(plan_live(stmt)?, scans));
    pub unsafe extern "C" fn sift_bm25_stats_snap(index: *mut sift_abi::HostRel, snap: *const SiftDirSnapshot, st: *mut CSiftIndexStats) => void(index, { *st = stats(TextIndex::from_raw(index), &IndexDirectory::copy_of(snap.cast()))?; Ok(()) });
    pub unsafe extern "C" fn sift_bm25_stats(index: *mut sift_abi::HostRel, st: *mut CSiftIndexStats) => void(index, { let index = TextIndex::from_raw(index); *st = stats(index, &IndexDirectory::read(index)?)?; Ok(()) });
    pub unsafe extern "C" fn sift_bm25_check(ck: *mut sift_abi::handles::SiftCheck, indexoid: u32, heapallindexed: bool) => void(ptr::null_mut(), { verify_index(ck.cast(), indexoid, heapallindexed) });
}
