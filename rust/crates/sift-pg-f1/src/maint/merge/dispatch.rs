use crate::col::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_rel_oid,
};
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
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
type Ptr = *mut c_void;
pub(crate) fn environment(index: *mut HostRel, workers: i64) -> Result<MrgEnv, SiftError> {
    let p = workers.max(1);
    let q = unsafe { pg::maintenance_settings(index.cast(), p, 1) };
    let bud = q.0;
    let env = unsafe { pg::worker_env() };
    let (mut cut0, mut nscope) = (0i64, 0i64);
    if q.8 {
        let rc = pg::run(|eb| unsafe {
            pg::raw::private_relation(index.cast(), false, ptr::null_mut(), eb)
        })?;
        nscope = rc.8;
        if q.9 {
            cut0 = i64::from(unsafe { *rc.5.cast::<c_int>() });
        }
    }
    Ok(MrgEnv {
        relid: unsafe { sift_cpg_rel_oid(index) },
        is_index: q.8,
        key_cut: q.9,
        cut_leaf: cut0 as i32,
        nscope: nscope as i32,
        vac_cap: q.1,
        vac_limit_mb: q.4 as i32,
        maint_mem: bud as usize,
        max_wal_mb: q.5 as i32,
        max_par_maint: q.6 as i32,
        fanin_limit: q.2 as usize,
        dead_pct: q.7 as i32,
        unit_limit: q.3 as u32,
        in_parallel: env.6,
    })
}
#[derive(Default)]
pub(crate) struct DirectoryResult {
    pub snapshot: Ptr,
    pub segments: Ptr,
    pub count: i64,
}
pub(crate) fn directory(index: *mut HostRel, column: bool) -> Result<DirectoryResult, SiftError> {
    let dir = unsafe { directory_segments(index, column)? };
    Ok(DirectoryResult {
        snapshot: dir.snap.cast(),
        segments: dir.segs.cast(),
        count: i64::from(dir.nsegs),
    })
}
#[derive(Default)]
pub(crate) struct OpenViewResult {
    pub view: Ptr,
    pub units: u64,
}
pub(crate) fn open_view(
    index: *mut HostRel,
    snapshot: Ptr,
    context: Ptr,
) -> Result<OpenViewResult, SiftError> {
    let v = sift_pg_base::guard::host_out(ptr::null_mut(), |o, eb| unsafe {
        view_open_rs(index, snapshot.cast(), context.cast(), o, eb)
    })?;
    Ok(OpenViewResult {
        view: v.cast(),
        units: unsafe { pg::cseg_dir_units(snapshot.cast()) },
    })
}
#[derive(Default)]
pub(crate) struct RewriteStatsResult {
    pub scans_paid: u64,
    pub covered: u64,
    pub shared: u64,
    pub shared_listed: u64,
}
pub(crate) fn rewrite_stats(
    index: *mut HostRel,
    snapshot: Ptr,
) -> Result<RewriteStatsResult, SiftError> {
    let scans_paid =
        pg::run(|eb| unsafe { pg::raw::scans_paid(index.cast(), snapshot.cast(), eb) })?;
    let covered = unsafe { pg::cseg_dir_units(snapshot.cast()) };
    let (mut shared_listed, mut shared) = (0u64, 0u64);
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs(snapshot.cast(), &mut nsegs) };
    unsafe {
        crate::store::store::sift_rs_f1_dir_shared_sbs(
            opt_slice(segs.cast(), nsegs.max(0) as usize),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut shared_listed,
            &mut shared,
        )?;
    }
    Ok(RewriteStatsResult {
        scans_paid,
        covered,
        shared,
        shared_listed,
    })
}
pub(crate) fn assert_memory(tracker: Ptr) -> Result<(), SiftError> {
    unsafe { crate::leaf::segment_callbacks::mem_assert_within(tracker.cast()) }
}
pub(crate) fn segment_context() -> Result<Ptr, SiftError> {
    Ok(pg::run(|eb| unsafe { pg::raw::maint_segment_cx(eb) })?.cast())
}
#[derive(Default)]
pub(crate) struct DirectoryPartsResult {
    pub count: i64,
    pub entries: Ptr,
    pub parts: Ptr,
    pub policy: Ptr,
}
pub(crate) fn directory_parts(
    index: *mut HostRel,
    snapshot: Ptr,
) -> Result<DirectoryPartsResult, SiftError> {
    let pc = pg::run(|eb| unsafe { pg::raw::dir_parts_read(index.cast(), snapshot.cast(), eb) })?;
    let polc = pg::run(|eb| unsafe { pg::raw::merge_policy(index.cast(), eb) })?;
    Ok(DirectoryPartsResult {
        count: pc.0 as i64,
        entries: pc.1,
        parts: pc.2,
        policy: core::ptr::with_exposed_provenance_mut(polc as usize),
    })
}
pub(crate) fn pick(
    index: *mut HostRel,
    snapshot: Ptr,
    force: bool,
    selection: Ptr,
    dead: bool,
) -> Result<i64, SiftError> {
    let pc = pg::run(|eb| unsafe {
        if !dead {
            pg::raw::merge_pick(index.cast(), snapshot.cast(), force, selection.cast(), eb)
        } else {
            pg::raw::merge_pick_dead(index.cast(), snapshot.cast(), selection.cast(), eb)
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
pub(crate) fn copy_directory(snapshot: Ptr) -> Result<CopyDirectoryResult, SiftError> {
    // SAFETY: `snapshot` is a valid directory snapshot pointer.
    let ov = unsafe { sift_r3_dir_copy(snapshot.cast()) }?;
    let mut nsegs = 0;
    // SAFETY: `ov` is a valid copied `CSiftDirSnapshot`.
    let segs = unsafe { sift_r3_dir_segs(ov.cast(), &mut nsegs) };
    Ok(CopyDirectoryResult {
        copy: ov,
        segments: segs.cast(),
        // SAFETY: `ov` points to a valid `CSiftDirSnapshot`.
        count: unsafe {
            (&raw mut (*ov.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs).cast()
        },
    })
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_inputs(
    index: *mut HostRel,
    inputs: Ptr,
    input_count: i64,
    outputs: Ptr,
    output_count: i64,
    start: i64,
    docs: i64,
    first: i64,
    parts: i64,
    low: Ptr,
) -> Result<(), SiftError> {
    call_host(|eb| unsafe {
        pg::raw::maint_inputs(
            index.cast(),
            inputs.cast(),
            input_count,
            outputs.cast(),
            output_count,
            start,
            docs as u64,
            first,
            parts,
            low,
            eb,
        )
        .0
    })
}
#[derive(Default)]
pub(crate) struct BeginStepResult {
    pub context: Ptr,
    pub guard: Option<sift_pg_base::pg::PgMcxtGuard>,
}
pub(crate) fn begin_step() -> Result<BeginStepResult, SiftError> {
    let cur = unsafe { sift_cpg_mcxt_current() };
    let step = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| unsafe {
        sift_cpg_mcxt_create(cur, c"sift col maint step".as_ptr(), true, out, eb)
    })?;
    let guard = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(step) };
    Ok(BeginStepResult {
        context: step.cast(),
        guard: Some(guard),
    })
}
pub(crate) fn redecide(index: *mut HostRel, busy: bool) -> Result<bool, SiftError> {
    if busy {
        let mut out = false;
        unsafe { sift_rs_col_redecide_busy(index, &mut out)? };
        Ok(out)
    } else {
        unsafe { host_result!(sift_rs_col_auto_redecide(index))? };
        Ok(false)
    }
}
pub(crate) fn auto_keys(index: *mut HostRel, segments: Ptr, count: i64) -> Result<bool, SiftError> {
    let mut result = bool::default();
    unsafe { sift_rs_col_auto_keys_merge(index, segments.cast(), count as i32, &mut result) }?;
    Ok(result)
}
#[derive(Default)]
pub(crate) struct ParallelMergeResult {
    pub merged: bool,
    pub recorded: bool,
}
pub(crate) fn parallel_merge(
    index: *mut HostRel,
    selection: Ptr,
    count: i64,
    workers: i64,
    total: i64,
    cut: bool,
) -> Result<ParallelMergeResult, SiftError> {
    let recorded = sift_pg_base::guard::host_out(false, |rec, eb| unsafe {
        sift_rs_colk_recorded(index, selection.cast(), count as i32, rec, eb)
    })?;
    let merged = if recorded {
        pg::run(|eb| unsafe {
            pg::raw::colp_merge(
                index.cast(),
                selection.cast(),
                count,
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
pub(crate) fn refill_due(index: *mut HostRel) -> Result<bool, SiftError> {
    let cur = unsafe { sift_cpg_mcxt_current() };
    let sc = pg::run(|eb| unsafe { pg::raw::scope_stale_begin(index.cast(), cur.cast(), eb) })?;
    let st_p = core::ptr::with_exposed_provenance_mut::<c_void>(sc as usize);
    if st_p.is_null() {
        return Ok(false);
    }
    let res = pg::run(|eb| unsafe { pg::raw::scope_floor_stale(st_p.cast(), eb) });
    let _ = pg::run(|eb| unsafe { pg::raw::scope_stale_end(st_p.cast(), eb) });
    Ok(res? != 0)
}
#[derive(Default)]
pub(crate) struct ScopeFamilyResult {
    pub leaf: i64,
    pub family: Ptr,
    pub segments: Ptr,
    pub count: Ptr,
}
pub(crate) fn scope_family(
    index: *mut HostRel,
    scope: i64,
    directory: Ptr,
    leaf_only: bool,
) -> Result<ScopeFamilyResult, SiftError> {
    let s = scope as usize;
    let rc = pg::run(|eb| unsafe {
        pg::raw::private_relation(index.cast(), false, core::ptr::null_mut(), eb)
    })?;
    let mut result = ScopeFamilyResult {
        leaf: i64::from(unsafe { *rc.6.cast::<c_int>().add(s) }),
        ..ScopeFamilyResult::default()
    };
    if !leaf_only {
        let all = directory;
        let mut ansegs = 0;
        let asegs = unsafe { sift_r3_dir_segs(all.cast(), &mut ansegs) };
        let f = pg::run(|eb| unsafe { pg::raw::dir_alloc(i64::from(ansegs), eb) })?;
        let mut fnsegs = 0;
        let fsegs = unsafe { sift_r3_dir_segs(f.cast(), &mut fnsegs) };
        let mut n = 0usize;
        for &e in unsafe { opt_slice(asegs, ansegs.max(0) as usize) } {
            if (e.flags & SIFT_SEG_SCOPE) != 0 && ((e.flags >> 8) & 3) as usize == s {
                unsafe { *fsegs.add(n) = e };
                n += 1;
            }
        }
        unsafe { (*f.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs = n as i32 };
        unsafe { maint_use_partitions_rs(f.cast()) };
        result.family = f.cast();
        result.segments = fsegs.cast();
        result.count =
            unsafe { (&raw mut (*f.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs).cast() };
    }
    Ok(result)
}
#[derive(Default)]
pub(crate) struct AllocateResult {
    pub allocation: Ptr,
    pub tracker: Ptr,
}
pub(crate) fn allocate(
    source: Ptr,
    bytes: u64,
    track: i64,
    copy: bool,
) -> Result<AllocateResult, SiftError> {
    unsafe {
        if copy {
            let cp = crate::common::pg_alloc_aligned(ptr::null_mut(), bytes as usize, 8, false)?;
            sift_pg_base::guard::copy_opt(source.cast::<u8>(), cp, bytes as usize);
            return Ok(AllocateResult {
                allocation: cp.cast(),
                tracker: ptr::null_mut(),
            });
        }
        let cur = sift_cpg_mcxt_current();
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(cur, source.cast(), true, out, eb)
        })?;
        let tracker = if track == 1 {
            let mt = crate::common::pg_alloc_aligned(
                ptr::null_mut(),
                size_of::<crate::abi::bm::SiftMemTrackerC>(),
                8,
                true,
            )?
            .cast();
            host_result!(sift_r3_mem_init_sub(
                mt,
                c"col_rewrite".as_ptr(),
                cx,
                bytes as usize
            ))?;
            mt.cast()
        } else {
            ptr::null_mut()
        };
        Ok(AllocateResult {
            allocation: cx.cast(),
            tracker,
        })
    }
}
pub(crate) fn report_keys(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe { sift_rs_col_auto_keys_report(index) }
}
