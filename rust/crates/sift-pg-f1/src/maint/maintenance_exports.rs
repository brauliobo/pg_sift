use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mem_budget;
use crate::leaf::pg;
use crate::leaf::reader_hooks::col_scan_note_try;
use crate::maint::fold::{sift_rs_col_dv_fold, sift_rs_col_fold_due};
use crate::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx;
use crate::maint::merge::exec::{MergeSliceC, sift_rs_maint_merge_segments};
use crate::maint::ops::{
    sift_rs_col_f1_track_step, sift_rs_col_maint_sql, sift_rs_col_maint_worker, sift_rs_scope_stamp_concurrent,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::arena::sift_rs_cwbuf_arena_asked_back;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftCcPolicy, SiftIndexStats};
use sift_abi::{HostCallInfo, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::sys::pg::IndexBulkDeleteResult;
use sift_pg_core::sys::root::range::SiftBound;
pub unsafe extern "C" fn sift_col_open_index(indexoid: u32, lock: c_int) -> *mut HostRel {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = pg::run(|eb| pg::raw::mops_open(u64::from(indexoid), i64::from(lock), eb))?.cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_open_inspect(relid: u32, bm25_use: *const c_char) -> *mut sift_abi::HostRel {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let c = pg::run(|eb| pg::raw::inspect_expect(u64::from(relid), bm25_use.cast(), eb))?;
            *out = core::ptr::with_exposed_provenance_mut(c as usize);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_maint_after_seal(index: *mut HostRel) {
    unsafe {
        pg_result(index, || {
            pg::run(|eb| pg::raw::mops_after_seal(index.cast(), eb))?;
            let mut asked = false;
            sift_rs_cwbuf_arena_asked_back(&*index, &mut asked)?;
            if asked {
                pg::run(|eb| pg::raw::mops_promote(index.cast(), eb))?;
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_col_maint_init() {
    unsafe { pg_global::result(|| pg::run(|eb| pg::raw::rs_f1_set_made_ring_fn(eb))) };
}
unsafe fn col_maint_tick_kind(
    index: &HostRel,
    work_kind: i64,
    due_fn: unsafe fn(*mut HostRel, *mut bool) -> Result<(), sift_host::SiftError>,
) -> bool {
    unsafe {
        pg_result_out(index.as_ptr(), false, |out| {
            let env = pg::worker_env();
            if !env.5 || pg::recovery_in_progress() != 0 || pg::relation_uses_local_buffers(index) {
                return Ok(());
            }
            let mut due = false;
            due_fn(index.as_ptr(), &mut due)?;
            if !due {
                return Ok(());
            }
            *out = pg::run(|eb| pg::raw::maint_request_worker(index.as_ptr().cast(), work_kind, eb))? != 0;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_fold_tick(index: *mut HostRel) -> bool {
    unsafe { col_maint_tick_kind(&*index, 2, sift_rs_col_fold_due) }
}
pub unsafe extern "C" fn sift_col_ambulkdelete(
    info: *mut sift_pg_base::sys::pg::IndexVacuumInfo,
    stats: *mut IndexBulkDeleteResult,
    cb: *const c_void,
    st: *mut c_void,
) -> *mut IndexBulkDeleteResult {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let index = *info.cast::<*mut c_void>();
            if sift_pg_base::sys::pg_ivinfo_report_progress(info.cast()) {
                let rc = pg::run(|eb| pg::raw::private_relation(index, false, core::ptr::null_mut(), eb))?;
                if rc.8 > 0 {
                    sift_pg_base::pg::pg_try_call(|| sift_pg_col::scope::tramps::sift_scope_journals_validate())?;
                    sift_pg_base::host_result!(sift_rs_scope_stamp_concurrent(sift_pg_base::pg::held(
                        index.cast::<sift_abi::HostRel>()
                    )))?;
                }
            }
            *out = pg::run(|eb| pg::raw::mops_bulkdelete(info, stats, cb.cast_mut(), st, eb))?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_amvacuumcleanup(
    info: *mut sift_pg_base::sys::pg::IndexVacuumInfo,
    stats: *mut IndexBulkDeleteResult,
) -> *mut IndexBulkDeleteResult {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = pg::run(|eb| pg::raw::mops_vacuumcleanup(info, stats, eb))?;
            Ok(())
        })
    }
}
pub unsafe fn sift_col_f1_track_step(index: &HostRel) -> c_int {
    unsafe {
        pg_global::result_out(0, |o| {
            *o = sift_rs_col_f1_track_step(&*index.as_ptr())?;
            Ok(())
        })
    }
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
pub unsafe extern "C" fn sift_col_dv_fold(index: *mut HostRel, log: *mut sift_abi::HostF1Log, hz: u32) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |o| {
            *o = sift_rs_col_dv_fold(&*index, &*log, hz)?;
            Ok(())
        })
    }
}
unsafe fn maint_sql_call(w: c_int, fcinfo: &HostCallInfo) -> usize {
    unsafe {
        pg_global::call_out(0usize, |d, eb| sift_rs_col_maint_sql(w, core::ptr::from_ref(fcinfo).cast_mut(), d, eb))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintenance_due(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(0, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintenance_status(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(1, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_maintain(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(2, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_index_info(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(4, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_extents(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(5, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_space(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(6, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_shrink_history(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(7, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_segments(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(8, &*fcinfo) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_leaves(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { maint_sql_call(9, &*fcinfo) }
}
pub unsafe extern "C" fn sift_col_stats(index: *mut HostRel, st: *mut SiftIndexStats) {
    unsafe { pg_global::result(|| crate::maint::sql_worker::col_stats_impl(&*index, &mut *st.cast())) };
}
pub unsafe extern "C" fn sift_col_scan_note(index: *mut HostRel, src: *const crate::abi::src::SiftColSourceC) {
    unsafe { sift_pg_base::pg::frame::global::result(|| col_scan_note_try(&*index, &mut *src.cast_mut())) };
}
pub unsafe extern "C" fn sift_col_reads_flush(index: *mut HostRel) {
    unsafe { pg_result(index, || pg::run(|eb| pg::raw::reads_flush(index.cast(), eb))) };
}
pub unsafe extern "C" fn sift_col_promote_tick(index: *mut HostRel) -> bool {
    unsafe { col_maint_tick_kind(&*index, 3, sift_rs_maint_wbuf_read_due_idx) }
}
pub unsafe fn sift_col_merge_writer_budget(np: c_int) -> usize {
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
        pg_result(idx, || {
            let q = pg::maintenance_settings(idx.cast(), 0, 0);
            let _ = sift_rs_maint_merge_segments(
                &*idx,
                if q.8 { None } else { sc.as_ref() },
                sift_pg_base::pg::borrow::PgRef::from_raw(pol.cast_mut().cast()),
                pagg.as_ref(),
                sift_pg_base::guard::opt_slice(in_segs, n.max(0) as usize),
                fmt,
                sift_pg_base::pg::borrow::PgRef::from_raw(fr.cast_mut()),
                sift_pg_base::pg::borrow::PgRef::from_raw(fa),
                0,
                1,
                None,
            )?;
            Ok(())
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
    unsafe { merge_segments_slice(&*idx, sift_pg_base::guard::opt_slice(in_segs, n.max(0) as usize), &sl) };
}
unsafe fn merge_segments_slice(idx: &HostRel, in_segs: &[SiftSegEntry], sl: &MergeSliceC) {
    unsafe {
        pg_result(idx.as_ptr(), || {
            let _ = sift_rs_maint_merge_segments(
                idx,
                None,
                None,
                None,
                in_segs,
                sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
                None,
                None,
                0,
                1,
                Some(sl),
            )?;
            Ok(())
        });
    }
}
pub unsafe fn sift_col_merge_from(
    idx: &HostRel,
    from: &sift_abi::HostRel,
    in_segs: &[SiftSegEntry],
    nf: c_int,
    nout: &mut c_int,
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
        from: from.as_ptr().cast(),
        nfrom: nf,
        nparticipants: 0,
        nmax: 0,
    };
    unsafe { merge_segments_slice(idx, in_segs, &sl) };
    made
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_col_merge_switch(
    index: &HostRel,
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
        sift_pg_base::pg::frame::pg_result(index.as_ptr(), || {
            let known = (!known.is_null()).then(|| sift_pg_base::guard::opt_slice(known, pn.max(0) as usize));
            crate::maint::merge::driver::merge_switch_impl(
                &*index.as_ptr(),
                sift_pg_base::guard::opt_slice(in_segs, n.max(0) as usize),
                sift_pg_base::guard::opt_slice(out, nout.max(0) as usize),
                start,
                pf,
                pn,
                lo0.as_ref(),
                known,
            )
        });
    }
}
