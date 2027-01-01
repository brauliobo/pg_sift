use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mcxt_current;
use crate::guard::call_host;
use crate::keycols::report::{sift_rs_col_auto_keys_merge, sift_rs_col_auto_keys_report};
use crate::keycols::{sift_rs_col_auto_redecide, sift_rs_col_redecide_busy};
use crate::leaf::pg;
use crate::maint::merge::driver::MrgEnv;
use crate::maint::merge::hooks::*;
use crate::order::streams::sift_rs_colk_recorded;
use crate::root::verify_orch::SiftDirPartC;
use crate::store::ops::Directory;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::RelFields;

pub(crate) fn environment(index: &HostRel, workers: i64) -> Result<MrgEnv, SiftError> {
    let index_p = index.as_ptr();
    unsafe {
        let q = pg::maintenance_settings(index_p.cast(), workers.max(1), 1);
        let env = pg::worker_env();
        let (mut cut0, mut nscope) = (0i64, 0i64);
        if q.8 {
            let rc = pg::run(|eb| pg::raw::private_relation(index_p.cast(), false, ptr::null_mut(), eb))?;
            nscope = rc.8;
            if q.9 {
                cut0 = i64::from(*rc.5.cast::<c_int>());
            }
        }
        Ok(MrgEnv {
            relid: (*index_p).oid(),
            is_index: q.8,
            key_cut: q.9,
            cut_leaf: cut0 as i32,
            nscope: nscope as i32,
            vac_cap: q.1,
            vac_limit_mb: q.4 as i32,
            maint_mem: q.0 as usize,
            max_wal_mb: q.5 as i32,
            max_par_maint: q.6 as i32,
            fanin_limit: q.2 as usize,
            dead_pct: q.7 as i32,
            unit_limit: q.3 as u32,
            in_parallel: env.6,
        })
    }
}
pub(crate) struct OpenViewResult<'a> {
    pub view: crate::maint::pick_orch::RewriteViewC<'a>,
    pub units: u64,
}
pub(crate) fn open_view<'a>(
    index: &'a HostRel,
    snapshot: &Directory,
    context: &'a HostMemCtx,
) -> Result<OpenViewResult<'a>, SiftError> {
    unsafe {
        let v = view_open_rs(index, snapshot.header(), context)?;
        Ok(OpenViewResult { view: v, units: crate::seg::core_exports::sift_cseg_dir_units(snapshot.segments()) })
    }
}
#[derive(Default)]
pub(crate) struct RewriteStatsResult {
    pub scans_paid: u64,
    pub covered: u64,
    pub shared: u64,
    pub shared_listed: u64,
}
pub(crate) fn rewrite_stats(index: &HostRel, snapshot: &mut Directory) -> Result<RewriteStatsResult, SiftError> {
    unsafe {
        let scans_paid = pg::scans_paid(index.as_ptr().cast(), ptr::from_mut(snapshot.header_mut()).cast())?;
        let segs = snapshot.segments();
        let covered = crate::seg::core_exports::sift_cseg_dir_units(segs);
        let (shared_listed, shared) = crate::store::store::shared_sbs(segs);
        Ok(RewriteStatsResult { scans_paid, covered, shared, shared_listed })
    }
}
pub(crate) fn segment_context() -> Result<PgMemCtx<'static>, SiftError> {
    let cx = pg::run(|eb| unsafe { pg::raw::maint_segment_cx(eb) })?;
    // SAFETY: the context is new, only this owner has it, and its parent is current for the whole use.
    unsafe { PgMemCtx::from_owned(cx.cast()) }.ok_or_else(|| SiftError::invariant("missing segment context"))
}
pub(crate) struct DirectoryPartsResult<'a> {
    pub entries: &'a [SiftSegEntry],
    pub parts: &'a [SiftDirPartC],
    pub policy: &'a crate::bm25::merge::SiftMergePolicy,
}
pub(crate) fn directory_parts<'a>(
    index: &'a HostRel,
    snapshot: &'a mut Directory,
) -> Result<DirectoryPartsResult<'a>, SiftError> {
    unsafe {
        let pc = pg::dir_parts_read(index.as_ptr().cast(), ptr::from_mut(snapshot.header_mut()).cast())?;
        let pol = pg::merge_policy(index.as_ptr().cast())?;
        let parts = sift_pg_base::guard::opt_slice::<SiftDirPartC>(pc.2.cast(), pc.0 as usize);
        let end = parts.iter().map(|p| (p.first + p.n) as usize).max().unwrap_or(0);
        Ok(DirectoryPartsResult {
            entries: sift_pg_base::guard::opt_slice(pc.1.cast(), end),
            parts,
            policy: ptr::with_exposed_provenance::<crate::bm25::merge::SiftMergePolicy>(pol as usize)
                .as_ref()
                .ok_or_else(|| SiftError::invariant("missing merge policy"))?,
        })
    }
}
pub(crate) fn pick(
    index: &HostRel,
    snapshot: &mut Directory,
    force: bool,
    selection: &mut [SiftSegEntry],
    dead: bool,
) -> Result<i64, SiftError> {
    let index_p = index.as_ptr();
    let pc = pg::run(|eb| unsafe {
        if !dead {
            pg::raw::merge_pick(
                index_p.cast(),
                ptr::from_mut(snapshot.header_mut()).cast(),
                force,
                selection.as_mut_ptr().cast(),
                eb,
            )
        } else {
            pg::raw::merge_pick_dead(
                index_p.cast(),
                ptr::from_mut(snapshot.header_mut()).cast(),
                selection.as_mut_ptr().cast(),
                eb,
            )
        }
    })?;
    Ok(pc as i64)
}
pub(crate) fn columns_mut(dir: &mut Directory) -> &mut [SiftSegEntry] {
    let len = dir.columns().len();
    unsafe { sift_pg_base::guard::opt_slice_mut(ptr::from_mut(dir.header_mut()).add(1).cast(), len) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_inputs(
    index: &HostRel,
    inputs: &[SiftSegEntry],
    outputs: &[SiftSegEntry],
    start: i64,
    docs: i64,
    first: i64,
    parts: i64,
    low: &[[u8; SIFT_BOUND_BYTES]],
) -> Result<(), SiftError> {
    call_host(|eb| unsafe {
        pg::raw::maint_inputs(
            index.as_ptr().cast(),
            inputs.as_ptr().cast(),
            inputs.len() as i64,
            outputs.as_ptr().cast(),
            outputs.len() as i64,
            start,
            docs as u64,
            first,
            parts,
            low.as_ptr().cast_mut().cast(),
            eb,
        )
        .0
    })
}
pub(crate) fn redecide(index: &HostRel, busy: bool) -> Result<bool, SiftError> {
    if busy {
        sift_rs_col_redecide_busy(index)
    } else {
        sift_rs_col_auto_redecide(index)?;
        Ok(false)
    }
}
pub(crate) fn auto_keys(index: &HostRel, segments: &[SiftSegEntry]) -> Result<bool, SiftError> {
    sift_rs_col_auto_keys_merge(index, segments)
}
#[derive(Default)]
pub(crate) struct ParallelMergeResult {
    pub merged: bool,
    pub recorded: bool,
}
pub(crate) fn parallel_merge(
    index: &HostRel,
    selection: &[SiftSegEntry],
    workers: i64,
    total: i64,
    cut: bool,
) -> Result<ParallelMergeResult, SiftError> {
    unsafe {
        let recorded = sift_rs_colk_recorded(index, selection)?;
        let merged = if recorded {
            crate::build::pg::par_build::sift_colp_merge(
                index,
                selection,
                workers as i32,
                total as i32,
                sift_pg_sys::pg::GetCurrentTimestamp(),
                cut,
            )?
        } else {
            false
        };
        Ok(ParallelMergeResult { merged, recorded })
    }
}
pub(crate) fn refill_due(index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let Some(mut sc) = sift_pg_col::scope::stale::sift_rs_scope_stale_begin(index, &*cur)? else {
            return Ok(false);
        };
        sift_pg_base::pg::pg_try_call(|| sift_pg_col::scope::tramps::sift_scope_floor_stale(&mut sc))
    }
}
pub(crate) fn scope_leaf(index: &HostRel, scope: c_int) -> Result<c_int, SiftError> {
    unsafe {
        let rc = pg::run(|eb| pg::raw::private_relation(index.as_ptr().cast(), false, ptr::null_mut(), eb))?;
        Ok(*rc.6.cast::<c_int>().add(scope as usize))
    }
}
pub(crate) fn allocate_context(name: &'static CStr) -> Result<PgMemCtx<'static>, SiftError> {
    unsafe { Ok(PgMemCtx::small(sift_pg_base::pg::context(sift_cpg_mcxt_current()), name)?) }
}
pub(crate) fn report_keys(index: &HostRel) -> Result<(), SiftError> {
    sift_rs_col_auto_keys_report(index)
}
