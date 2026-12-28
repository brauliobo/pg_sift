use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mem_budget;
use crate::leaf::pg;
use crate::leaf::reader_hooks::col_scan_note_try;
use crate::maint::fold::{sift_rs_col_dv_fold, sift_rs_col_fold_due};
use crate::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx;
use crate::maint::merge::exec::{
    MergeSliceC, SiftRsMaintMergeSegmentsArgs, sift_rs_maint_merge_segments,
};
use crate::maint::ops::{
    sift_rs_col_f1_track_step, sift_rs_col_maint_sql, sift_rs_col_maint_worker,
    sift_rs_scope_stamp_concurrent,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::arena::sift_rs_cwbuf_arena_asked_back;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{IndexBulkDeleteResult, SiftCcPolicy, SiftIndexStats};
use sift_abi::{HostCallInfo, HostRel, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_core::sys::root::range::SiftBound;
pub unsafe extern "C" fn sift_col_open_index(indexoid: u32, lock: c_int) -> *mut HostRel {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            let (s, c) = pg::raw::mops_open(u64::from(indexoid), i64::from(lock), eb);
            out = c;
            s
        });
    }
    out.cast()
}
pub unsafe extern "C" fn sift_col_open_inspect(
    relid: u32,
    bm25_use: *const c_char,
) -> *mut sift_abi::HostRel {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            let c;
            let s = {
                let (status, value) =
                    pg::raw::inspect_expect(u64::from(relid), bm25_use.cast_mut().cast(), eb);
                c = value;
                status
            };
            out = core::ptr::with_exposed_provenance_mut(c as usize);
            s
        });
    }
    out
}
pub unsafe extern "C" fn sift_col_maint_after_seal(index: *mut HostRel) {
    unsafe {
        pg_rs_call(index, |eb| {
            crate::try_status!(pg::raw::mops_after_seal(index.cast(), eb).0);
            let mut asked = false;
            let s = crate::guard::run_ffi(eb, || sift_rs_cwbuf_arena_asked_back(index, &mut asked));
            if s != SiftStatus::Ok || !asked {
                return s;
            }
            pg::raw::mops_promote(index.cast(), eb).0
        });
    }
}
pub unsafe fn sift_col_maint_init() {
    unsafe { pg_global::call(|eb| pg::raw::rs_f1_set_made_ring_fn(eb).0) };
}
unsafe fn col_maint_tick_kind(
    index: *mut HostRel,
    work_kind: i64,
    due_fn: unsafe fn(*mut HostRel, *mut bool) -> Result<(), sift_host::SiftError>,
) -> bool {
    unsafe {
        let mut out = false;
        let tick = |eb: &mut sift_abi::SiftErrBuf| {
            let env = pg::worker_env();
            if !env.5 || {
                pg::recovery_in_progress() != 0 || pg::relpersistence(index.cast()) != 0
            } {
                return SiftStatus::Ok;
            }
            let mut due = false;
            let s = crate::guard::run_ffi(eb, || due_fn(index, &mut due));
            if s != SiftStatus::Ok || !due {
                return s;
            }
            let (s, rc) = pg::raw::maint_request_worker(index.cast(), work_kind, eb);
            out = rc != 0;
            s
        };
        pg_rs_call(index, tick);
        out
    }
}
pub unsafe extern "C" fn sift_col_fold_tick(index: *mut HostRel) -> bool {
    unsafe { col_maint_tick_kind(index, 2, sift_rs_col_fold_due) }
}
pub unsafe extern "C" fn sift_col_ambulkdelete(
    info: *mut sift_abi::handles::IndexVacuumInfo,
    stats: *mut IndexBulkDeleteResult,
    cb: *const c_void,
    st: *mut c_void,
) -> *mut IndexBulkDeleteResult {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            let index = *info.cast::<*mut c_void>();
            let report_progress = sift_pg_base::sys::pg_ivinfo_report_progress(info.cast());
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
pub unsafe extern "C" fn sift_col_amvacuumcleanup(
    info: *mut sift_abi::handles::IndexVacuumInfo,
    stats: *mut IndexBulkDeleteResult,
) -> *mut IndexBulkDeleteResult {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            let (s, c) = pg::raw::mops_vacuumcleanup(info, stats, eb);
            out = c;
            s
        });
    }
    out
}
pub unsafe extern "C" fn sift_col_f1_track_step(index: *mut HostRel) -> c_int {
    unsafe { pg_global::result_out(0, |o| sift_rs_col_f1_track_step(index, o)) }
}
pub unsafe extern "C" fn sift_col_maint_worker_main(arg: usize) {
    unsafe { pg_global::result(|| sift_rs_col_maint_worker(arg, 0)) };
}
pub unsafe extern "C" fn sift_col_read_promote_worker_main(arg: usize) {
    unsafe { pg_global::result(|| sift_rs_col_maint_worker(arg, 1)) };
}
pub unsafe extern "C" fn sift_col_track_worker_main(arg: usize) {
    unsafe { pg_global::result(|| sift_rs_col_maint_worker(arg, 2)) };
}
pub unsafe extern "C" fn sift_col_dv_fold(
    index: *mut HostRel,
    log: *mut sift_abi::HostF1Log,
    hz: u32,
) -> u64 {
    unsafe { pg_global::result_out(0u64, |o| sift_rs_col_dv_fold(index, log, hz, o)) }
}
unsafe fn maint_sql_call(w: c_int, fcinfo: *mut HostCallInfo) -> usize {
    unsafe { pg_global::call_out(0usize, |d, eb| sift_rs_col_maint_sql(w, fcinfo, d, eb)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintenance_due(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(0, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintenance_status(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(1, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintain(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(2, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_index_info(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(4, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_extents(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(5, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_space(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(6, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_shrink_history(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(7, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_segments(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(8, fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_leaves(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(9, fcinfo) }
}
pub unsafe extern "C" fn sift_col_stats(index: *mut HostRel, st: *mut SiftIndexStats) {
    unsafe { pg_global::result(|| crate::maint::sql_worker::col_stats_impl(index, st.cast())) };
}
pub unsafe extern "C" fn sift_col_scan_note(
    index: *mut HostRel,
    src: *const crate::abi::src::SiftColSourceC,
) {
    unsafe { pg_rs_call(index, |eb| col_scan_note_try(index, src.cast_mut(), eb)) };
}
pub unsafe extern "C" fn sift_col_reads_flush(index: *mut HostRel) {
    unsafe { pg_rs_call(index, |eb| pg::raw::reads_flush(index.cast(), eb).0) };
}
pub unsafe extern "C" fn sift_col_promote_tick(index: *mut HostRel) -> bool {
    unsafe { col_maint_tick_kind(index, 3, sift_rs_maint_wbuf_read_due_idx) }
}
pub unsafe extern "C" fn sift_col_merge_writer_budget(np: c_int) -> usize {
    unsafe { sift_cpg_mem_budget(2, np, 1) * 2 / 5 }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_col_merge_segments(
    idx: *mut HostRel,
    sc: *const SiftColSchema,
    pol: *const SiftCcPolicy,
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
            sift_rs_maint_merge_segments(SiftRsMaintMergeSegmentsArgs {
                index: idx,
                schema: if q.8 { ptr::null() } else { sc },
                policy: pol.cast(),
                pagg: pagg,
                in_segs: in_segs,
                n: n,
                format: fmt,
                freeze: fr,
                freeze_arg: fa,
                part_bytes: 0,
                window_parts: 1,
                slice: ptr::null(),
                out_n: ptr::null_mut(),
                eb: eb,
            })
        });
    }
}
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
            sift_rs_maint_merge_segments(SiftRsMaintMergeSegmentsArgs {
                index: idx,
                schema: ptr::null(),
                policy: ptr::null(),
                pagg: ptr::null(),
                in_segs,
                n,
                format: sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
                freeze: ptr::null(),
                freeze_arg: ptr::null_mut(),
                part_bytes: 0,
                window_parts: 1,
                slice: sl,
                out_n: ptr::null_mut(),
                eb,
            })
        });
    }
}
pub unsafe extern "C" fn sift_col_merge_from(
    idx: *mut HostRel,
    from: *mut sift_abi::HostRel,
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
        from: from.cast(),
        nfrom: nf,
        nparticipants: 0,
        nmax: 0,
    };
    unsafe { merge_segments_slice(idx, in_segs, n, &sl) };
    made
}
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
        sift_pg_base::pg::frame::pg_result(index, || {
            crate::maint::merge::driver::merge_switch_impl(
                crate::maint::merge::driver::MergeSwitchImplArgs {
                    index,
                    in_segs,
                    n,
                    out_segs: out,
                    nout,
                    start,
                    pf,
                    pn,
                    lo0,
                    known,
                },
            )
        });
    }
}
