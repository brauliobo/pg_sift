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
use crate::planner_maintenance::plan::ast::{PlanList, PlanNode, plan_live};
use crate::planner_maintenance::plan::{build, path};
use crate::text_index::TextIndex;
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
#[inline]
fn opt_live<'a, T, U>(r: Option<&'a T>) -> Result<sift_pg_base::pg::borrow::PgRef<'a, U>, SiftError> {
    let p = r.map_or(ptr::null_mut(), |x| ptr::from_ref(x).cast_mut()).cast::<U>();
    unsafe { plan_live(p) }
}
#[inline]
fn opt_node<'a>(r: Option<&'a sift_abi::PgNode>) -> Option<PlanNode<'a>> {
    unsafe { PlanNode::from_raw(r.map_or(ptr::null_mut(), |x| ptr::from_ref(x).cast_mut()).cast()) }
}
#[inline]
fn opt_list<'a>(r: Option<&'a sift_abi::PgList>) -> PlanList<'a> {
    unsafe { PlanList::from_raw(r.map_or(ptr::null_mut(), |x| ptr::from_ref(x).cast_mut()).cast()) }
}
/* ---- Planner C-ABI exports + callbacks ---- */
pub extern "C" fn score_walker(node: Option<&sift_abi::PgNode>, refs: &mut CScoreRefs) -> bool {
    call_void(None, || {
        let found = unsafe { PlanList::from_raw(refs.found.cast()) };
        refs.found = plan_match::score_walker_collect(opt_node(node), refs.relid, found)?.as_ptr().cast();
        Ok(())
    });
    false
}
/* ---- Steps of the check of an index ---- */
crate::pg_safe_fns! {
/// Runs a step of the check with what the steps before it saw.
///
/// # Safety
/// `check` must belong to a running check, after its first step.
fn verify_step(
    check: &CBm25VerifyWrap,
    step: impl FnOnce(&CBm25VerifyWrap, &TextIndex, &mut VerifyCtx) -> Result<(), SiftError>,
) -> Result<(), sift_host::SiftError> {
        sift_pg_base::pg::OnRelation::on_relation(
            (|| -> Result<_, sift_host::SiftError> {
                let seen = (*check.seen).as_mut().ok_or_else(|| SiftError::invariant("a check has not begun"))?;
                step(check, TextIndex::from_rel(&*check.index), seen)
            })(),
            check.index.cast::<sift_abi::HostRel>().as_ref(),
        )
    }
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_store_rs_entry)]
pub fn bm25_v_step_store_rs(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
    // SAFETY: as in `verify_step`; the snapshot lives as long as the check.
    unsafe {
        sift_pg_base::pg::OnRelation::on_relation(
            (|| -> Result<_, sift_host::SiftError> {
                check.snap = pg_try(|| {
                    sift_store_verify(check.index);
                    sift_dir_read(check.index)
                })?;
                *check.seen = Some(VerifyCtx::begin(TextIndex::from_rel(&*check.index), &*check.snap)?);
                Ok(())
            })(),
            check.index.cast::<sift_abi::HostRel>().as_ref(),
        )?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_seg_entry)]
pub fn bm25_v_step_seg(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
    // SAFETY: as in `verify_step`; the check sets the segment of the step.
    unsafe { verify_step(check, |check, index, seen| seen.segment(index, &*check.seg, &*check.cxt))? }
    Ok(())
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_totals_entry)]
pub fn bm25_v_step_totals(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
    // SAFETY: as in `verify_step`.
    verify_step(check, |_, _, seen| seen.totals())?;
    Ok(())
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_v_step_heap_entry)]
pub fn bm25_v_step_heap(check: &mut CBm25VerifyWrap) -> Result<(), sift_host::SiftError> {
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
pub fn mem_sample() -> Result<(), sift_host::SiftError> {
    (segment_diagnostics::mem_sample_rs)()?;
    Ok(())
}
#[cfg(feature = "testing")]
pub extern "C" fn mem_watch(cx: &sift_abi::HostMemCtx) {
    call_void(None, || segment_diagnostics::mem_watch_rs(cx, None));
}
#[cfg(feature = "testing")]
pub extern "C" fn mem_watch_tracker(tracker: Option<&sift_pg_base::abi::engine::CMemTracker>) {
    let Some(tracker) = tracker else { return };
    unsafe {
        let cx = tracker.root_cx;
        call_void(None, || segment_diagnostics::mem_watch_rs(&*cx, Some(tracker)));
    }
}
#[cfg(feature = "testing")]
pub(crate) fn bm25_mem_watch_gone_cb(arg: &sift_abi::HostMemCtx) -> bool {
    segment_diagnostics::mem_watch_gone_rs(arg)
}
#[cfg(feature = "testing")]
pub extern "C" fn bm25_test_merge_term_cb(nterms: u32, df: u64) {
    call_void(None, || segment_diagnostics::test_merge_term_rs(nterms, df));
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
    pub fn is_partition(rel: Option<&sift_abi::HostRelOptInfo>) -> bool => val(None, false, plan_match::is_partition(opt_live(rel)?));
    pub fn sorted_by_score(root: Option<&sift_abi::HostPlannerInfo>, rel: Option<&sift_abi::HostRelOptInfo>, pk: &mut *mut sift_abi::PgNode) -> bool => val(None, false, { if let Some(p) = plan_match::sorted_by_score(opt_live(root)?, opt_live(rel)?)? { *pk = p.as_ptr().cast(); Ok(true) } else { Ok(false) } });
    pub fn scan_limit(root: Option<&sift_abi::HostPlannerInfo>, ranked: bool) -> i64 => val(None, 0, plan_match::scan_limit(opt_live(root)?, ranked));
    pub fn sift_query_estimate(index: Option<&sift_abi::HostIndexOptInfo>, queries: Option<&sift_abi::PgList>, docs: &mut f64, postings: &mut f64, dict: &mut f64) -> bool => val(None, false, { if let Some((d, p, dc)) = path::query_estimate(opt_live(index)?, opt_list(queries))? { *docs = d; *postings = p; *dict = dc; Ok(true) } else { Ok(false) } });
}
bm25_exports! {
    pub extern "C" fn sift_index_matches_key(index: Option<&sift_abi::HostIndexOptInfo>, expr: Option<&sift_abi::PgNode>) -> bool => val(None, false, plan_match::index_matches_key(opt_live(index)?, opt_node(expr)));
    pub extern "C" fn sift_is_score_expr(expr: Option<&sift_abi::PgNode>, relid: u32, is_max: Option<&mut bool>) -> bool => val(None, false, { if let Some(m) = plan_match::is_score_expr(opt_node(expr), relid)? { if let Some(slot) = is_max { *slot = m; } Ok(true) } else { Ok(false) } });
    pub extern "C" fn rel_secured(root: Option<&sift_abi::HostPlannerInfo>, rel: Option<&sift_abi::HostRelOptInfo>) -> bool => val(None, false, plan_match::rel_secured(opt_live(root)?, opt_live(rel)?));
    pub extern "C" fn score_exprs(root: Option<&sift_abi::HostPlannerInfo>, rel: Option<&sift_abi::HostRelOptInfo>) -> *mut sift_abi::PgList => val(None, ptr::null_mut(), plan_match::score_exprs(opt_live(root)?, opt_live(rel)?).map(|l| l.as_ptr().cast()));
    pub extern "C" fn reads_score_of(node: Option<&sift_abi::PgNode>, relid: u32) -> bool => val(None, false, plan_match::reads_score_of(opt_node(node), relid));
    pub extern "C" fn score_outputs(root: Option<&sift_abi::HostPlannerInfo>, rel: Option<&sift_abi::HostRelOptInfo>, tlist: Option<&sift_abi::PgList>) -> *mut sift_abi::PgList => val(None, ptr::null_mut(), build::score_outputs(opt_live(root)?, opt_live(rel)?, opt_list(tlist)).map(|l| l.as_ptr().cast()));
    #[unsafe(no_mangle)] pub extern "C" fn bm25_plan_scan_cb(root: Option<&sift_abi::HostPlannerInfo>, rel: Option<&sift_abi::HostRelOptInfo>, best_path: Option<&sift_pg_base::sys::pg::CustomPath>, tlist: Option<&sift_abi::PgList>, clauses: Option<&sift_abi::PgList>, custom_plans: Option<&sift_abi::PgList>) -> *mut sift_pg_base::sys::pg::Plan => val(None, ptr::null_mut(), build::plan_scan(opt_live(root)?, opt_live(rel)?, opt_live(best_path)?, opt_list(tlist), opt_list(clauses), opt_list(custom_plans)).map(|plan| plan.as_ptr().cast()));
    #[unsafe(no_mangle)] pub extern "C" fn bm25_plan_count_cb(root: Option<&sift_abi::HostPlannerInfo>, _rel: Option<&sift_abi::HostRelOptInfo>, best_path: Option<&sift_pg_base::sys::pg::CustomPath>, tlist: Option<&sift_abi::PgList>, _clauses: Option<&sift_abi::PgList>, _custom_plans: Option<&sift_abi::PgList>) -> *mut sift_pg_base::sys::pg::Plan => val(None, ptr::null_mut(), build::plan_count(opt_live(root)?, opt_live(best_path)?, opt_list(tlist)).map(|plan| plan.as_ptr().cast()));
    pub extern "C" fn sift_maintenance_busy(index: &sift_abi::HostRel) -> bool => val(Some(index), false, maintenance_busy(index));
}
bm25_exports! {
    pub unsafe extern "C-unwind" fn sift_amcostestimate(root: *mut pg::PlannerInfo, index_path: *mut pg::IndexPath, loop_count: f64, startup: *mut f64, total: *mut f64, selectivity: *mut f64, correlation: *mut f64, pages: *mut f64) => void(ptr::null_mut(), { [*startup, *total, *selectivity, *correlation, *pages] = path::amcostestimate(plan_live(root)?, plan_live(index_path)?, loop_count)?; Ok(()) });
}
bm25_exports! {
    pub extern "C" fn sift_finish_plan(stmt: Option<&sift_pg_base::sys::pg::PlannedStmt>, scans: bool) => void(None, plan::finish_plan(opt_live(stmt)?, scans));
    pub extern "C" fn sift_bm25_stats_snap(index: &sift_abi::HostRel, snap: &SiftDirSnapshot, st: &mut CSiftIndexStats) => void(Some(index), { *st = stats(TextIndex::from_rel(index), &unsafe { IndexDirectory::copy_of(&*ptr::from_ref(snap).cast()) })?; Ok(()) });
    pub extern "C" fn sift_bm25_stats(index: &sift_abi::HostRel, st: &mut CSiftIndexStats) => void(Some(index), { let index = TextIndex::from_rel(index); *st = stats(index, &IndexDirectory::read(index)?)?; Ok(()) });
    pub extern "C" fn sift_bm25_check(ck: Option<&sift_abi::handles::SiftCheck>, indexoid: u32, heapallindexed: bool) => void(None, verify_index(ck, indexoid, heapallindexed));
}
