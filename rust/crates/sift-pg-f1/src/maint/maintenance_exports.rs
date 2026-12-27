//! Rust orchestration for Format 1 merge PG hooks (`sift_cpg_mrg_op`,
//! `sift_cpg_mrg_exec_op`, `sift_cpg_mrg_rel_info`, `view_open`, `sift_cpg_mrg_*`)
//! and direct C-ABI maint/merge exports moved out of `f1_pg_maint.c` and
//! `f1_pg_maint_fold.c`.

use crate::leaf::pg;
use crate::leaf::reader_hooks::col_scan_note_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::frame::pg_rs_call_out;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mem_budget;

use crate::maint::fold::{sift_rs_col_dv_fold, sift_rs_col_fold_due};
use crate::maint::merge_driver::sift_rs_maint_wbuf_read_due_idx;
use crate::maint::merge_exec::{MergeSliceC, sift_rs_maint_merge_segments};
use crate::maint::merge_step::sift_rs_col_merge_switch_idx;
use crate::maint::ops::{
    sift_rs_col_adopt_partitions, sift_rs_col_build_merge, sift_rs_col_f1_track_step,
    sift_rs_col_maint_sql, sift_rs_col_maint_worker, sift_rs_col_stats,
    sift_rs_scope_stamp_concurrent,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::arena::sift_rs_cwbuf_arena_asked_back;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_core::sys::root::range::SiftBound;

// =========================================================================
// Direct C-ABI exports (replacing C trampolines in `f1_pg_maint*.c`)
// =========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_open_index(indexoid: u32, lock: c_int) -> *mut HostRel {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let (s, c) = pg::raw::mops_open(u64::from(indexoid), i64::from(lock), eb);
            out = c;
            s
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_open_inspect(relid: u32, bm25_use: *const c_char) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let c;
            let s = {
                let (status, value) =
                    pg::raw::inspect_expect(u64::from(relid), bm25_use.cast_mut().cast(), eb);
                c = value;
                status
            };
            out = c as usize as *mut c_void;
            s
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_maint_after_seal(index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            crate::try_status!(pg::raw::mops_after_seal(index.cast(), eb).0);
            let mut asked = false;
            let s = sift_rs_cwbuf_arena_asked_back(index, &mut asked, eb);
            if s != SiftStatus::Ok || !asked {
                return s;
            }
            pg::raw::mops_promote(index.cast(), eb).0
        });
    }
}

pub unsafe fn sift_col_maint_init() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| pg::raw::rs_f1_set_made_ring_fn(eb).0);
    }
}

unsafe fn col_maint_tick_kind(
    index: *mut HostRel,
    work_kind: i64,
    due_fn: unsafe extern "C" fn(*mut HostRel, *mut bool, *mut SiftErrBuf) -> SiftStatus,
) -> bool {
    let mut out = false;
    let tick = |eb| {
        let env = unsafe { pg::worker_env() };

        if !env.5
            || unsafe { pg::recovery_in_progress() != 0 || pg::relpersistence(index.cast()) != 0 }
        {
            return SiftStatus::Ok;
        }
        let mut due = false;
        let s = unsafe { due_fn(index.cast(), &mut due, eb) };
        if s != SiftStatus::Ok || !due {
            return s;
        }
        let (s, rc) = unsafe { pg::raw::maint_request_worker(index.cast(), work_kind, eb) };
        out = rc != 0;
        s
    };
    unsafe { pg_rs_call(index, tick) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_fold_tick(index: *mut HostRel) -> bool {
    unsafe { col_maint_tick_kind(index, 2, sift_rs_col_fold_due) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_ambulkdelete(
    info: *mut c_void,
    stats: *mut c_void,
    cb: *const c_void,
    st: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            // IndexVacuumInfo: index @ 0, heaprel @ 8, analyze_only @ 16, report_progress @ 17
            let index = *info.cast::<*mut c_void>();
            let report_progress = *info.cast::<u8>().add(17) != 0;
            if report_progress {
                let rc;
                crate::try_status!({
                    let (status, value) =
                        pg::raw::private_relation(index, false, core::ptr::null_mut(), eb);
                    rc = value;
                    status
                });
                if rc.8 > 0 {
                    crate::try_status!(pg::raw::scope_journals_validate(eb).0);
                    crate::try_status!(sift_rs_scope_stamp_concurrent(index.cast(), eb));
                }
            }
            let (s, bc) = pg::raw::mops_bulkdelete(info, stats, cb.cast_mut(), st, eb);
            out = bc;
            s
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_amvacuumcleanup(
    info: *mut c_void,
    stats: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let (s, c) = pg::raw::mops_vacuumcleanup(info, stats, eb);
            out = c;
            s
        });
    }
    out
}

pub unsafe fn sift_col_adopt_partitions(index: *mut HostRel) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            sift_rs_col_adopt_partitions(index, o, eb)
        })
    }
}

pub unsafe fn sift_col_build_merge(index: *mut HostRel, gap: u32, gapn: u32, workers: c_int) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_build_merge(index, gap, gapn, workers, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_track_step(index: *mut HostRel) -> c_int {
    unsafe { pg_result_out(ptr::null_mut(), 0, |o| sift_rs_col_f1_track_step(index, o)) }
}

pub unsafe extern "C" fn sift_col_maint_worker_main(arg: usize) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_maint_worker(arg, 0, eb)) };
}

pub unsafe extern "C" fn sift_col_read_promote_worker_main(arg: usize) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_maint_worker(arg, 1, eb)) };
}

pub unsafe extern "C" fn sift_col_track_worker_main(arg: usize) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_maint_worker(arg, 2, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dv_fold(index: *mut HostRel, log: *mut c_void, hz: u32) -> u64 {
    unsafe {
        pg_result_out(ptr::null_mut(), 0u64, |o| {
            sift_rs_col_dv_fold(index, log, hz, o)
        })
    }
}

unsafe fn maint_sql_call(w: c_int, fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |d, eb| {
            sift_rs_col_maint_sql(w, fcinfo, d, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintenance_due(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(0, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintenance_status(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> usize {
    unsafe { maint_sql_call(1, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintain(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(2, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_index_info(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(4, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_extents(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(5, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_space(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(6, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_shrink_history(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(7, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_segments(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(8, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_leaves(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe { maint_sql_call(9, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_stats(index: *mut HostRel, st: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_stats(index, st, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_scan_note(index: *mut HostRel, src: *const c_void) {
    unsafe {
        pg_rs_call(index, |eb| col_scan_note_try(index, src.cast_mut(), eb));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_reads_flush(index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| pg::raw::reads_flush(index.cast(), eb).0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_promote_tick(index: *mut HostRel) -> bool {
    unsafe { col_maint_tick_kind(index, 3, sift_rs_maint_wbuf_read_due_idx) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_merge_writer_budget(np: c_int) -> usize {
    unsafe { sift_cpg_mem_budget(2, np, 1) * 2 / 5 }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_merge_segments(
    idx: *mut HostRel,
    sc: *const SiftColSchema,
    pol: *const c_void,
    pagg: *const SiftCPaggSpecC,
    in_segs: *const SiftSegEntry,
    n: c_int,
    fmt: c_int,
    fr: *const c_void,
    fa: *mut c_void,
) {
    unsafe {
        pg_rs_call(idx, |eb| {
            let q = pg::maintenance_settings(idx.cast(), 0, 0);
            sift_rs_maint_merge_segments(
                idx,
                if q.8 { ptr::null() } else { sc },
                pol,
                pagg,
                in_segs,
                n,
                fmt,
                fr,
                fa,
                0,
                1,
                ptr::null(),
                ptr::null_mut(),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_merge_slice(
    idx: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    i: c_int,
    ns: c_int,
    np: c_int,
    nm: c_int,
    out: *mut SiftSegEntry,
) {
    let sl = MergeSliceC {
        i,
        nslices: ns,
        out,
        win: ptr::null(),
        bytes: 0,
        nout: ptr::null_mut(),
        made: ptr::null_mut(),
        from: ptr::null_mut(),
        nfrom: 0,
        nparticipants: np,
        nmax: nm,
    };
    unsafe { merge_segments_slice(idx, in_segs, n, &sl) };
}

unsafe fn merge_segments_slice(
    idx: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    sl: &MergeSliceC,
) {
    unsafe {
        pg_rs_call(idx, |eb| {
            sift_rs_maint_merge_segments(
                idx,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                in_segs,
                n,
                sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
                ptr::null(),
                ptr::null_mut(),
                0,
                1,
                sl,
                ptr::null_mut(),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_merge_from(
    idx: *mut HostRel,
    from: *mut c_void,
    in_segs: *const SiftSegEntry,
    n: c_int,
    nf: c_int,
    nout: *mut c_int,
) -> *mut SiftSegEntry {
    let mut made = ptr::null_mut();
    let sl = MergeSliceC {
        i: 0,
        nslices: 0,
        out: ptr::null_mut(),
        win: ptr::null(),
        bytes: 0,
        nout,
        made: &mut made,
        from,
        nfrom: nf,
        nparticipants: 0,
        nmax: 0,
    };
    unsafe { merge_segments_slice(idx, in_segs, n, &sl) };
    made
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_merge_switch(
    index: *mut HostRel,
    in_segs: *const SiftSegEntry,
    n: c_int,
    out: *const SiftSegEntry,
    nout: c_int,
    start: i64,
    pf: c_int,
    pn: c_int,
    lo0: *const SiftBound,
    known: *const [u8; 40],
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_col_merge_switch_idx(
                index, in_segs, n, out, nout, start, pf, pn, lo0, known, eb,
            )
        });
    }
}
