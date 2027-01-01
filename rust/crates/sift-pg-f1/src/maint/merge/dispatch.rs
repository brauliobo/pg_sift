use crate::abi::bm::SiftMemTrackerC;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_mcxt_create, sift_cpg_mcxt_current};
use crate::guard::call_host;
use crate::keycols::report::{sift_rs_col_auto_keys_merge, sift_rs_col_auto_keys_report};
use crate::keycols::{sift_rs_col_auto_redecide, sift_rs_col_redecide_busy};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{sift_r3_dir_copy, sift_r3_dir_segs, sift_r3_mem_init_sub};
use crate::maint::maintenance_hooks::maint_use_partitions_rs;
use crate::maint::merge::driver::MrgEnv;
use crate::maint::merge::hooks::*;
use crate::maint::worker_dispatch::directory_segments;
use crate::order::streams::sift_rs_colk_recorded;
use crate::root::verify_orch::SiftDirPartC;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
type Ptr = *mut c_void;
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
#[derive(Default)]
pub(crate) struct DirectoryResult {
    pub snapshot: Ptr,
    pub segments: Ptr,
    pub count: i64,
}
pub(crate) fn directory(index: &HostRel, column: bool) -> Result<DirectoryResult, SiftError> {
    let dir = unsafe { directory_segments(index, column)? };
    Ok(DirectoryResult { snapshot: dir.snap.cast(), segments: dir.segs.cast(), count: i64::from(dir.nsegs) })
}
#[derive(Default)]
pub(crate) struct OpenViewResult {
    pub view: Ptr,
    pub units: u64,
}
pub(crate) fn open_view(
    index: &HostRel,
    snapshot: PgRef<'_, CSiftDirSnapshot>,
    context: &HostMemCtx,
) -> Result<OpenViewResult, SiftError> {
    unsafe {
        let v = view_open_rs(index, &*snapshot.as_ptr(), context)?;
        Ok(OpenViewResult { view: v.cast(), units: pg::cseg_dir_units(snapshot.as_ptr().cast()) })
    }
}
#[derive(Default)]
pub(crate) struct RewriteStatsResult {
    pub scans_paid: u64,
    pub covered: u64,
    pub shared: u64,
    pub shared_listed: u64,
}
pub(crate) fn rewrite_stats(
    index: &HostRel,
    snapshot: PgRef<'_, CSiftDirSnapshot>,
) -> Result<RewriteStatsResult, SiftError> {
    unsafe {
        let scans_paid = pg::run(|eb| pg::raw::scans_paid(index.as_ptr().cast(), snapshot.as_ptr().cast(), eb))?;
        let covered = pg::cseg_dir_units(snapshot.as_ptr().cast());
        let (mut shared_listed, mut shared, mut nsegs) = (0u64, 0u64, 0);
        let segs = sift_r3_dir_segs(snapshot.as_ptr().cast(), &mut nsegs);
        crate::store::store::sift_rs_f1_dir_shared_sbs(
            opt_slice(segs.cast(), nsegs.max(0) as usize),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut shared_listed,
            &mut shared,
        )?;
        Ok(RewriteStatsResult { scans_paid, covered, shared, shared_listed })
    }
}
pub(crate) fn assert_memory(tracker: PgRef<'_, SiftMemTrackerC>) -> Result<(), SiftError> {
    unsafe { crate::leaf::segment_callbacks::mem_assert_within(tracker.as_ptr().cast()) }
}
pub(crate) fn segment_context() -> Result<Ptr, SiftError> {
    Ok(pg::run(|eb| unsafe { pg::raw::maint_segment_cx(eb) })?.cast())
}
#[derive(Default)]
pub(crate) struct DirectoryPartsResult {
    pub count: i64,
    pub entries: Ptr,
    pub parts: *mut SiftDirPartC,
    pub policy: Ptr,
}
pub(crate) fn directory_parts(
    index: &HostRel,
    snapshot: PgRef<'_, CSiftDirSnapshot>,
) -> Result<DirectoryPartsResult, SiftError> {
    let index_p = index.as_ptr();
    unsafe {
        let pc = pg::run(|eb| pg::raw::dir_parts_read(index_p.cast(), snapshot.as_ptr().cast(), eb))?;
        let polc = pg::run(|eb| pg::raw::merge_policy(index_p.cast(), eb))?;
        Ok(DirectoryPartsResult {
            count: pc.0 as i64,
            entries: pc.1,
            parts: pc.2.cast(),
            policy: ptr::with_exposed_provenance_mut(polc as usize),
        })
    }
}
pub(crate) fn pick(
    index: &HostRel,
    snapshot: PgRef<'_, CSiftDirSnapshot>,
    force: bool,
    selection: &mut [SiftSegEntry],
    dead: bool,
) -> Result<i64, SiftError> {
    let index_p = index.as_ptr();
    let pc = pg::run(|eb| unsafe {
        if !dead {
            pg::raw::merge_pick(index_p.cast(), snapshot.as_ptr().cast(), force, selection.as_mut_ptr().cast(), eb)
        } else {
            pg::raw::merge_pick_dead(index_p.cast(), snapshot.as_ptr().cast(), selection.as_mut_ptr().cast(), eb)
        }
    })?;
    Ok(pc as i64)
}
#[derive(Default)]
pub(crate) struct CopyDirectoryResult {
    pub copy: Ptr,
    pub segments: Ptr,
    pub count: Ptr,
}
pub(crate) fn copy_directory(snapshot: PgRef<'_, CSiftDirSnapshot>) -> Result<CopyDirectoryResult, SiftError> {
    unsafe {
        let ov = sift_r3_dir_copy(&*snapshot.as_ptr().cast::<sift_abi::HostSnap>())?;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(ov.cast(), &mut nsegs);
        Ok(CopyDirectoryResult {
            copy: ov,
            segments: segs.cast(),
            count: (&raw mut (*ov.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs).cast(),
        })
    }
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
#[derive(Default)]
pub(crate) struct BeginStepResult {
    pub context: Ptr,
    pub guard: Option<PgMcxtGuard>,
}
pub(crate) fn begin_step() -> Result<BeginStepResult, SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let step = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(cur, c"sift col maint step".as_ptr(), true, out, eb)
        })?;
        Ok(BeginStepResult { context: step.cast(), guard: Some(PgMcxtGuard::switch(step)) })
    }
}
pub(crate) fn redecide(index: &HostRel, busy: bool) -> Result<bool, SiftError> {
    unsafe {
        if busy {
            sift_rs_col_redecide_busy(index)
        } else {
            sift_rs_col_auto_redecide(index)?;
            Ok(false)
        }
    }
}
pub(crate) fn auto_keys(index: &HostRel, segments: &[SiftSegEntry]) -> Result<bool, SiftError> {
    unsafe { sift_rs_col_auto_keys_merge(index, segments) }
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
    let index_p = index.as_ptr();
    unsafe {
        let recorded = host_out(false, |rec, eb| {
            sift_rs_colk_recorded(&*index_p, selection.as_ptr(), selection.len() as i32, rec, eb)
        })?;
        let merged = if recorded {
            pg::run(|eb| {
                pg::raw::colp_merge(
                    index_p.cast(),
                    selection.as_ptr().cast_mut().cast(),
                    selection.len() as i64,
                    workers,
                    total,
                    cut,
                    eb,
                )
            })? != 0
        } else {
            false
        };
        Ok(ParallelMergeResult { merged, recorded })
    }
}
pub(crate) fn refill_due(index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let sc = pg::run(|eb| pg::raw::scope_stale_begin(index.as_ptr().cast(), cur.cast(), eb))?;
        let st_p = ptr::with_exposed_provenance_mut::<c_void>(sc as usize);
        if st_p.is_null() {
            return Ok(false);
        }
        let res = pg::run(|eb| pg::raw::scope_floor_stale(st_p.cast(), eb));
        let _ = pg::run(|eb| pg::raw::scope_stale_end(st_p.cast(), eb));
        Ok(res? != 0)
    }
}
#[derive(Default)]
pub(crate) struct ScopeFamilyResult {
    pub leaf: i64,
    pub family: Ptr,
    pub segments: Ptr,
    pub count: Ptr,
}
pub(crate) fn scope_family(
    index: &HostRel,
    scope: i64,
    directory: PgRef<'_, CSiftDirSnapshot>,
    leaf_only: bool,
) -> Result<ScopeFamilyResult, SiftError> {
    unsafe {
        let s = scope as usize;
        let rc = pg::run(|eb| pg::raw::private_relation(index.as_ptr().cast(), false, ptr::null_mut(), eb))?;
        let mut result = ScopeFamilyResult { leaf: i64::from(*rc.6.cast::<c_int>().add(s)), ..Default::default() };
        if !leaf_only {
            let mut ansegs = 0;
            let asegs = sift_r3_dir_segs(directory.as_ptr().cast(), &mut ansegs);
            let f = pg::run(|eb| pg::raw::dir_alloc(i64::from(ansegs), eb))?;
            let mut fnsegs = 0;
            let fsegs = sift_r3_dir_segs(f.cast(), &mut fnsegs);
            let mut n = 0usize;
            for &e in opt_slice(asegs, ansegs.max(0) as usize) {
                if (e.flags & SIFT_SEG_SCOPE) != 0 && ((e.flags >> 8) & 3) as usize == s {
                    *fsegs.add(n) = e;
                    n += 1;
                }
            }
            let hdr = f.cast::<crate::store::ops::CSiftDirSnapshot>();
            (*hdr).nsegs = n as i32;
            maint_use_partitions_rs(&*hdr);
            result.family = f.cast();
            result.segments = fsegs.cast();
            result.count = (&raw mut (*hdr).nsegs).cast();
        }
        Ok(result)
    }
}
#[derive(Default)]
pub(crate) struct AllocateResult {
    pub allocation: Ptr,
    pub tracker: Ptr,
}
pub(crate) fn allocate_copy(source: &[u8]) -> Result<Ptr, SiftError> {
    unsafe {
        let cp = crate::common::pg_alloc_aligned(ptr::null_mut(), source.len(), 8, false)?;
        sift_pg_base::guard::copy_opt(source.as_ptr(), cp, source.len());
        Ok(cp.cast())
    }
}
pub(crate) fn allocate_context(name: &CStr, bytes: u64, track: bool) -> Result<AllocateResult, SiftError> {
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let cx = host_out(ptr::null_mut(), |out, eb| sift_cpg_mcxt_create(cur, name.as_ptr(), true, out, eb))?;
        let tracker = if track {
            let mt = crate::common::pg_alloc_aligned(ptr::null_mut(), size_of::<SiftMemTrackerC>(), 8, true)?.cast();
            host_result!(sift_r3_mem_init_sub(
                mt,
                c"col_rewrite".as_ptr(),
                sift_pg_base::pg::context(cx),
                bytes as usize
            ))?;
            mt.cast()
        } else {
            ptr::null_mut()
        };
        Ok(AllocateResult { allocation: cx.cast(), tracker })
    }
}
pub(crate) fn report_keys(index: &HostRel) -> Result<(), SiftError> {
    unsafe { sift_rs_col_auto_keys_report(index) }
}
