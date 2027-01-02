use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_mem_budget;
use crate::leaf::pg;
use crate::leaf::reader_hooks::col_scan_note_try;
use crate::maint::fold::{sift_rs_col_dv_fold, sift_rs_col_fold_due};
use crate::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx;
use crate::maint::merge::exec::{MergeOutput, MergeSliceC, merge_slice as merge_segments_slice};
use crate::maint::ops::{
    sift_rs_col_f1_track_step, sift_rs_col_maint_sql, sift_rs_col_maint_worker, sift_rs_scope_stamp_concurrent,
};
use crate::wbuf::arena::sift_rs_cwbuf_arena_asked_back;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftIndexStats;
use sift_abi::{HostCallInfo, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::sys::pg::IndexBulkDeleteResult;
pub extern "C" fn sift_col_maint_after_seal(index: &HostRel) {
    unsafe {
        pg_result(index.as_ptr(), || {
            pg::mops_after_seal(index.as_ptr().cast())?;
            let mut asked = false;
            sift_rs_cwbuf_arena_asked_back(index, &mut asked)?;
            if asked {
                pg::mops_promote(index.as_ptr().cast())?;
            }
            Ok(())
        });
    }
}
pub fn sift_col_maint_init() {
    unsafe { pg_global::result(|| pg::rs_f1_set_made_ring_fn()) };
}
fn col_maint_tick_kind(
    index: &HostRel,
    work_kind: i64,
    due_fn: fn(&HostRel) -> Result<bool, sift_host::SiftError>,
) -> bool {
    unsafe {
        pg_result_out(index.as_ptr(), false, |out| {
            let env = pg::worker_env();
            if !env.5 || pg::recovery_in_progress() != 0 || pg::relation_uses_local_buffers(index) {
                return Ok(());
            }
            if !due_fn(index)? {
                return Ok(());
            }
            *out = pg::maint_request_worker(index.as_ptr().cast(), work_kind)? != 0;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_fold_tick(index: &HostRel) -> bool {
    col_maint_tick_kind(index, 2, sift_rs_col_fold_due)
}
pub extern "C" fn sift_col_ambulkdelete(
    info: &mut sift_pg_base::sys::pg::IndexVacuumInfo,
    stats: Option<&mut IndexBulkDeleteResult>,
    cb: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    st: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) -> *mut IndexBulkDeleteResult {
    unsafe {
        let info = ptr::from_mut(info);
        let stats = stats.map_or(ptr::null_mut(), ptr::from_mut);
        let cb = cb.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
        let st = st.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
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
            *out = pg::mops_bulkdelete(info, stats, cb, st)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_amvacuumcleanup(
    info: &mut sift_pg_base::sys::pg::IndexVacuumInfo,
    stats: Option<&mut IndexBulkDeleteResult>,
) -> *mut IndexBulkDeleteResult {
    unsafe {
        let stats = stats.map_or(ptr::null_mut(), ptr::from_mut);
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = pg::mops_vacuumcleanup(ptr::from_mut(info), stats)?;
            Ok(())
        })
    }
}
pub fn sift_col_f1_track_step(index: &HostRel) -> c_int {
    unsafe {
        pg_global::result_out(0, |o| {
            *o = sift_rs_col_f1_track_step(&*index.as_ptr())?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_maint_worker_main(arg: usize) {
    unsafe { pg_global::result(|| sift_rs_col_maint_worker(arg, 0)) };
}
pub extern "C" fn sift_col_read_promote_worker_main(arg: usize) {
    unsafe { pg_global::result(|| sift_rs_col_maint_worker(arg, 1)) };
}
pub extern "C" fn sift_col_track_worker_main(arg: usize) {
    unsafe { pg_global::result(|| sift_rs_col_maint_worker(arg, 2)) };
}
pub extern "C" fn sift_col_dv_fold(index: &HostRel, log: &sift_abi::HostF1Log, hz: u32) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |o| {
            *o = sift_rs_col_dv_fold(index, log, hz)?;
            Ok(())
        })
    }
}
fn maint_sql_call(w: c_int, fcinfo: &HostCallInfo) -> usize {
    unsafe {
        pg_global::call_out(0usize, |d, eb| sift_rs_col_maint_sql(w, core::ptr::from_ref(fcinfo).cast_mut(), d, eb))
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_maintenance_due(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(0, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_maintenance_status(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(1, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_maintain(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(2, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_index_info(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(4, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_extents(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(5, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_space(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(6, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_shrink_history(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(7, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_segments(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(8, fcinfo)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_f1_leaves(fcinfo: &HostCallInfo) -> usize {
    maint_sql_call(9, fcinfo)
}
pub unsafe extern "C" fn sift_col_stats(index: *mut HostRel, st: *mut SiftIndexStats) {
    unsafe { pg_global::result(|| crate::maint::sql_worker::col_stats_impl(&*index, &mut *st.cast())) };
}
pub extern "C" fn sift_col_scan_note(index: &HostRel, src: &mut crate::abi::src::SiftColSourceC) {
    unsafe { sift_pg_base::pg::frame::global::result(|| col_scan_note_try(index, src)) };
}
pub extern "C" fn sift_col_reads_flush(index: &HostRel) {
    unsafe { pg_result(index.as_ptr(), || pg::reads_flush(index.as_ptr().cast())) };
}
pub extern "C" fn sift_col_promote_tick(index: &HostRel) -> bool {
    col_maint_tick_kind(index, 3, sift_rs_maint_wbuf_read_due_idx)
}
pub fn sift_col_merge_writer_budget(np: c_int) -> usize {
    unsafe { sift_cpg_mem_budget(2, np, 1) * 2 / 5 }
}
pub(crate) fn merge_slice(
    idx: &HostRel,
    input: &[SiftSegEntry],
    i: c_int,
    nslices: c_int,
    nparticipants: c_int,
    output: &mut [SiftSegEntry],
) -> Result<(), sift_host::SiftError> {
    merge_segments_slice(
        idx,
        input,
        MergeSliceC {
            i,
            nslices,
            nparticipants,
            out: MergeOutput::Slice(output),
            win: None,
            bytes: 0,
            from: None,
            nfrom: 0,
        },
    )
    .map(|_| ())
}
pub(crate) fn sift_col_merge_from(
    idx: &HostRel,
    from: &HostRel,
    in_segs: &[SiftSegEntry],
    nf: c_int,
) -> Result<Vec<SiftSegEntry>, sift_host::SiftError> {
    let mut made = Vec::new();
    let sl = MergeSliceC {
        i: 0,
        nslices: 0,
        out: MergeOutput::Rebuild(&mut made),
        win: None,
        bytes: 0,
        from: Some(from),
        nfrom: nf,
        nparticipants: 0,
    };
    merge_segments_slice(idx, in_segs, sl)?;
    Ok(made)
}
