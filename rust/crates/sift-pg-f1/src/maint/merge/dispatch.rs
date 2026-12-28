use crate::col::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc,
    sift_cpg_rel_oid,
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
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
    let mut result = DirectoryResult::default();
    call_host(|eb| {
        let dir = match unsafe { directory_segments(index, column, eb) } {
            Ok(dir) => dir,
            Err(st) => return st,
        };
        result.snapshot = dir.snap.cast();
        result.segments = dir.segs.cast();
        result.count = i64::from(dir.nsegs);
        SiftStatus::Ok
    })?;
    Ok(result)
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
    let mut result = OpenViewResult::default();
    call_host(|eb| {
        let mut v = ptr::null_mut();
        crate::try_status!(unsafe {
            view_open_rs(index, snapshot.cast(), context.cast(), &mut v, eb)
        });
        result.view = v.cast();
        result.units = unsafe { pg::cseg_dir_units(snapshot.cast()) };
        SiftStatus::Ok
    })?;
    Ok(result)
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
    let mut result = RewriteStatsResult::default();
    call_host(|eb| {
        let pc =
            crate::pg_value!(unsafe { pg::raw::scans_paid(index.cast(), snapshot.cast(), eb) });
        let uc = unsafe { pg::cseg_dir_units(snapshot.cast()) };
        let (mut shared_listed, mut shared) = (0u64, 0u64);
        let mut nsegs = 0;
        let segs = unsafe { sift_r3_dir_segs(snapshot.cast(), &mut nsegs) };
        crate::try_status!(unsafe {
            crate::guard::run_ffi(eb, || {
                crate::store::store::sift_rs_f1_dir_shared_sbs(
                    opt_slice(segs.cast(), nsegs.max(0) as usize),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut shared_listed,
                    &mut shared,
                )
            })
        });
        result.scans_paid = pc;
        result.covered = uc;
        result.shared = shared;
        result.shared_listed = shared_listed;
        SiftStatus::Ok
    })?;
    Ok(result)
}
pub(crate) fn assert_memory(tracker: Ptr) -> Result<(), SiftError> {
    unsafe { crate::leaf::segment_callbacks::mem_assert_within(tracker.cast()) }
}
pub(crate) fn segment_context() -> Result<Ptr, SiftError> {
    let mut result = ptr::null_mut();
    call_host(|eb| {
        let (st, cxc) = unsafe { pg::raw::maint_segment_cx(eb) };
        if st == SiftStatus::Ok {
            result = cxc;
        }
        st
    })?;
    Ok(result.cast())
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
    let mut result = DirectoryPartsResult::default();
    call_host(|eb| {
        let pc =
            crate::pg_value!(unsafe { pg::raw::dir_parts_read(index.cast(), snapshot.cast(), eb) });
        let (st, polc) = unsafe { pg::raw::merge_policy(index.cast(), eb) };
        if st == SiftStatus::Ok {
            result.count = pc.0 as i64;
            result.entries = pc.1;
            result.parts = pc.2;
            result.policy = core::ptr::with_exposed_provenance_mut(polc as usize);
        }
        st
    })?;
    Ok(result)
}
pub(crate) fn pick(
    index: *mut HostRel,
    snapshot: Ptr,
    force: bool,
    selection: Ptr,
    dead: bool,
) -> Result<i64, SiftError> {
    let mut result = i64::default();
    call_host(|eb| {
        let (st, pc) = if !dead {
            unsafe {
                pg::raw::merge_pick(index.cast(), snapshot.cast(), force, selection.cast(), eb)
            }
        } else {
            unsafe { pg::raw::merge_pick_dead(index.cast(), snapshot.cast(), selection.cast(), eb) }
        };
        if st == SiftStatus::Ok {
            result = pc as i64;
        }
        st
    })?;
    Ok(result)
}
#[derive(Default)]
pub(crate) struct CopyDirectoryResult {
    pub copy: Ptr,
    pub segments: Ptr,
    pub count: Ptr,
}
pub(crate) fn copy_directory(snapshot: Ptr) -> Result<CopyDirectoryResult, SiftError> {
    let mut result = CopyDirectoryResult::default();
    call_host(|eb| {
        let mut ov = ptr::null_mut();
        let st = unsafe { sift_r3_dir_copy(snapshot.cast(), &mut ov, eb) };
        if st == SiftStatus::Ok {
            let mut nsegs = 0;
            let segs = unsafe { sift_r3_dir_segs(ov.cast(), &mut nsegs) };
            result.copy = ov;
            result.segments = segs.cast();
            result.count = unsafe {
                (&raw mut (*ov.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs).cast()
            };
        }
        st
    })?;
    Ok(result)
}
pub(crate) struct CommitInputsArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) inputs: Ptr,
    pub(crate) input_count: i64,
    pub(crate) outputs: Ptr,
    pub(crate) output_count: i64,
    pub(crate) start: i64,
    pub(crate) docs: i64,
    pub(crate) first: i64,
    pub(crate) parts: i64,
    pub(crate) low: Ptr,
}
pub(crate) fn commit_inputs(
    CommitInputsArgs {
        index,
        inputs,
        input_count,
        outputs,
        output_count,
        start,
        docs,
        first,
        parts,
        low,
    }: CommitInputsArgs,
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
    pub previous: Ptr,
}
pub(crate) fn begin_step() -> Result<BeginStepResult, SiftError> {
    let mut result = BeginStepResult::default();
    call_host(|eb| {
        let cur = unsafe { sift_cpg_mcxt_current() };
        let mut step = ptr::null_mut();
        let st = unsafe {
            sift_cpg_mcxt_create(cur, c"sift col maint step".as_ptr(), true, &mut step, eb)
        };
        if st == SiftStatus::Ok {
            let old = unsafe { sift_cpg_mcxt_switch(step) };
            result.context = step.cast();
            result.previous = old.cast();
        }
        st
    })?;
    Ok(result)
}
pub(crate) fn redecide(index: *mut HostRel, busy: bool) -> Result<bool, SiftError> {
    sift_pg_base::guard::host_out(bool::default(), |output, eb| {
        if busy {
            unsafe { crate::guard::run_ffi(eb, || sift_rs_col_redecide_busy(index, output)) }
        } else {
            unsafe { sift_rs_col_auto_redecide(index, eb) }
        }
    })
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
    let mut result = ParallelMergeResult::default();
    call_host(|eb| {
        let mut rec = false;
        crate::try_status!(unsafe {
            sift_rs_colk_recorded(index, selection.cast(), count as i32, &mut rec, eb)
        });
        result.recorded = rec;
        if rec {
            let mc = crate::pg_value!(unsafe {
                pg::raw::colp_merge(
                    index.cast(),
                    selection.cast(),
                    count,
                    workers,
                    total,
                    cut,
                    eb,
                )
            });
            result.merged = mc != 0;
        } else {
            result.merged = false;
        }
        SiftStatus::Ok
    })?;
    Ok(result)
}
pub(crate) fn refill_due(index: *mut HostRel) -> Result<bool, SiftError> {
    let mut result = bool::default();
    call_host(|eb| {
        let cur = unsafe { sift_cpg_mcxt_current() };
        let sc =
            crate::pg_value!(unsafe { pg::raw::scope_stale_begin(index.cast(), cur.cast(), eb) });
        let st_p = core::ptr::with_exposed_provenance_mut::<c_void>(sc as usize);
        if st_p.is_null() {
            result = false;
            return SiftStatus::Ok;
        }
        let (st, fc) = unsafe { pg::raw::scope_floor_stale(st_p.cast(), eb) };
        let mut eb2 = SiftErrBuf::default();
        let _ = unsafe { pg::raw::scope_stale_end(st_p.cast(), &mut eb2).0 };
        if st == SiftStatus::Ok {
            result = fc != 0;
        }
        st
    })?;
    Ok(result)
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
    let mut result = ScopeFamilyResult::default();
    call_host(|eb| {
        let s = scope as usize;
        let rc = crate::pg_value!(unsafe {
            pg::raw::private_relation(index.cast(), false, core::ptr::null_mut(), eb)
        });
        result.leaf = i64::from(unsafe { *rc.6.cast::<c_int>().add(s) });
        if !leaf_only {
            let all = directory;
            let mut ansegs = 0;
            let asegs = unsafe { sift_r3_dir_segs(all.cast(), &mut ansegs) };
            let ac = crate::pg_value!(unsafe { pg::raw::dir_alloc(i64::from(ansegs), eb) });
            let f = ac;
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
            crate::try_status!(unsafe { maint_use_partitions_rs(f.cast(), eb) });
            result.family = f.cast();
            result.segments = fsegs.cast();
            result.count = unsafe {
                (&raw mut (*f.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs).cast()
            };
        }
        SiftStatus::Ok
    })?;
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
        let mut result = AllocateResult::default();
        call_host(|eb| {
            if copy {
                let mut cp = ptr::null_mut();
                let st = sift_cpg_palloc(ptr::null_mut(), bytes as usize, false, &mut cp, eb);
                if st == SiftStatus::Ok {
                    ptr::copy_nonoverlapping(source.cast::<u8>(), cp.cast::<u8>(), bytes as usize);
                    result.allocation = cp;
                }
                st
            } else {
                let cur = sift_cpg_mcxt_current();
                let mut cx = ptr::null_mut();
                crate::try_status!(sift_cpg_mcxt_create(cur, source.cast(), true, &mut cx, eb));
                result.allocation = cx.cast();
                if track == 1 {
                    let mut mt = ptr::null_mut();
                    crate::try_status!(sift_cpg_palloc(
                        ptr::null_mut(),
                        size_of::<crate::abi::bm::SiftMemTrackerC>(),
                        true,
                        &mut mt,
                        eb,
                    ));
                    crate::try_status!(sift_r3_mem_init_sub(
                        mt.cast(),
                        c"col_rewrite".as_ptr(),
                        cx,
                        bytes as usize,
                        eb
                    ));
                    result.tracker = mt;
                }
                SiftStatus::Ok
            }
        })?;
        Ok(result)
    }
}
pub(crate) fn report_keys(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe { sift_rs_col_auto_keys_report(index) }
}
