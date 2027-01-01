use super::run_step::{StepFn, run_step_callback};
use super::{maint, step, wbuf, wbuf_open, wread};
use crate::SiftSegEntry;
use crate::bm25::{DeadRows, RowIsDead};

use crate::guard::run_ffi;
use crate::pg::frame::{pg_rs_call, pg_rs_call_out};
use crate::planner_maintenance::write_buffer::InsertCall;
use crate::text_index::TextIndex;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::bytes::PageBytes;
use sift_host::SiftError;
use sift_pg_base::sys::pg;
#[inline]
pub(super) unsafe fn call_void(rel: Option<&sift_abi::HostRel>, f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe { pg_rs_call(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), |eb| run_ffi(eb, f)) };
}
#[inline]
pub(super) unsafe fn call_val<T>(
    rel: Option<&sift_abi::HostRel>,
    init: T,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    unsafe {
        pg_rs_call_out(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), init, |out, eb| {
            run_ffi(eb, || {
                *out = f()?;
                Ok(())
            })
        })
    }
}
/* ---- Wbuf & Wread C-ABI exports ---- */
pub fn sift_wbuf_init() {}
/* ---- Wbuf PG callback adapters ---- */
pub unsafe extern "C" fn bm25_wbuf_dsm_init_cb(ptr_dsm: *mut c_void, bytes: usize) {
    unsafe {
        wbuf_open::init_open_table(
            crate::guard::opt_slice_mut(ptr_dsm.cast(), bytes * sift_bm25::wbuf_open_table::WBUF_OPEN_SLOTS),
            bytes,
        )
    };
}
/* ---- Maint & Step C-ABI exports + callbacks ---- */
#[unsafe(no_mangle)]
unsafe extern "C" fn bm25_stamp_failure(flags: *mut u32, total: *mut u32) {
    unsafe { (*flags, *total) = sift_bm25::planner_rules::step_stamp_failure_meta(*flags, *total) }
}
#[unsafe(no_mangle)]
#[sift_pg_base::pg::pg_entry(entry = bm25_flush_stages_entry)]
unsafe fn bm25_flush_stages() -> Result<(), sift_host::SiftError> {
    (wbuf::flush_all_stages)()
}
#[cfg(not(feature = "host-embed"))]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_planner_maintenance_exports: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    sift_bm25_report_exhaustion as *const (),
    sift_wbuf_bulkdelete as *const (),
    unclaim as *const (),
]);
macro_rules! bm25_exports {
    ($($(#[$m:meta])* $v:vis unsafe $(extern $abi:literal)? fn $n:ident($($a:ident: $t:ty),* $(,)?) => void($rel:expr, $b:expr);)*) => {
        $($(#[$m])* $v unsafe $(extern $abi)? fn $n($($a: $t),*) { unsafe { call_void({ let _h: *const sift_abi::HostRel = $rel; _h.as_ref() }, || $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe $(extern $abi:literal)? fn $n:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty => val($rel:expr, $init:expr, $b:expr);)*) => {
        $($(#[$m])* $v unsafe $(extern $abi)? fn $n($($a: $t),*) -> $r { unsafe { call_val({ let _h: *const sift_abi::HostRel = $rel; _h.as_ref() }, $init, || $b) } })*
    };
}
pub(super) use bm25_exports;
bm25_exports! {
    #[unsafe(no_mangle)] pub unsafe extern "C" fn sift_wbuf_seal(index: *mut sift_abi::HostRel, force: bool) -> u64 => val(index, 0, wbuf::wbuf_seal(TextIndex::from_rel(&*index), force));
    #[unsafe(no_mangle)] pub unsafe extern "C" fn sift_wbuf_seal_vacuum(index: *mut sift_abi::HostRel) -> u64 => val(index, 0, wbuf::wbuf_seal_vacuum(TextIndex::from_rel(&*index)));
    pub unsafe extern "C-unwind" fn sift_aminsert(index: pg::Relation, values: *mut pg::Datum, nulls: *mut bool, row: pg::ItemPointer, heap: pg::Relation, check_unique: pg::IndexUniqueCheck, _unchanged: bool, info: *mut pg::IndexInfo) -> bool => val(index.cast(), false, wbuf::aminsert(&InsertCall { index: TextIndex::from_rel(&*index.cast()), heap: &*heap.cast(), values: crate::guard::opt_slice(values.cast(), (*info).ii_NumIndexAttrs as usize), nulls: crate::guard::opt_slice(nulls, (*info).ii_NumIndexAttrs as usize), tid: &*row.cast(), info: info.cast(), check: check_unique.0 as c_int }));
    pub unsafe extern "C" fn sift_wbuf_has_docs(index: *mut sift_abi::HostRel, entry: *const SiftSegEntry) -> bool => val(index, false, wread::wbuf_has_docs(TextIndex::from_rel(&*index), &*entry));
    pub unsafe extern "C" fn sift_wbuf_bulkdelete(index: *mut sift_abi::HostRel, entry: *const SiftSegEntry, cb: RowIsDead, cbstate: *mut c_void, stats: *mut sift_pg_base::sys::pg::IndexBulkDeleteResult) -> i64 => val(index, 0, { wread::wbuf_bulkdelete(TextIndex::from_rel(&*index), &*entry, DeadRows(cb, cbstate), stats.cast::<sift_abi::handles::SiftAggScanStats>().as_mut()) });
    #[unsafe(no_mangle)] pub unsafe extern "C" fn claim(index: *mut sift_abi::HostRel, seg_gen: u64, wait: bool) -> bool => val(index, false, step::claim(&*index, seg_gen, wait));
    #[unsafe(no_mangle)] pub unsafe extern "C" fn promote_next(index: *mut sift_abi::HostRel, propagate: bool, busy: *mut u64) -> c_int => val(index, 0, { let mut b = 0u64; let rc = step::promote_next(TextIndex::from_rel(&*index), propagate, &mut b)?; if !busy.is_null() && b != 0 { *busy = b; } Ok(rc) });
    #[unsafe(no_mangle)] pub unsafe extern "C" fn merge_locked(index: *mut sift_abi::HostRel, force: bool) -> c_int => val(index, 0, step::merge_locked(TextIndex::from_rel(&*index), force));
    #[unsafe(no_mangle)] pub unsafe extern "C" fn merge_next(index: *mut sift_abi::HostRel, force: bool, goal: c_int, propagate: bool, busy: *mut u64) -> c_int => val(index, 0, { let mut b = 0u64; let rc = step::merge_next(TextIndex::from_rel(&*index), force, goal, propagate, &mut b)?; if !busy.is_null() && b != 0 { *busy = b; } Ok(rc) });
    pub(crate) unsafe extern "C" fn bm25_promote_step_cb(oid: u32, start: i64, _last: bool) -> c_int => val(ptr::null_mut(), 0, { maint::worker_step(oid, start, maint::Job::Promote) });
    pub(crate) unsafe extern "C" fn bm25_merge_step_cb(oid: u32, start: i64, _last: bool) -> c_int => val(ptr::null_mut(), 0, { maint::worker_step(oid, start, maint::Job::Merge) });
    #[unsafe(no_mangle)] unsafe extern "C" fn bm25_run_step(index: *mut sift_abi::HostRel, propagate: bool, callback: StepFn, arg: *mut c_void) -> i32 => val(index, 0, run_step_callback(&*index, propagate, super::run_step::MaintenanceStep { callback, arg }));
}
bm25_exports! {
    pub(crate) unsafe extern "C" fn bm25_wbuf_fill_piece_cb(cp: *mut c_void, _np: *mut c_void, arg: *mut c_void) => void(ptr::null_mut(), wbuf::fill_piece_cb(&mut *cp.cast::<PageBytes>(), &*arg.cast()));
    pub(crate) unsafe extern "C" fn bm25_wbuf_fill_stage_cb(cp: *mut c_void, np: *mut c_void, arg: *mut c_void) => void(ptr::null_mut(), wbuf::fill_stage_cb(&mut *cp.cast::<PageBytes>(), &mut *np.cast::<PageBytes>(), &*arg.cast()));
    pub unsafe extern "C" fn sift_maint_worker_main(main_arg: usize) => void(ptr::null_mut(), { maint::worker_main(main_arg as u64, false) });
    pub unsafe extern "C" fn sift_read_promote_worker_main(main_arg: usize) => void(ptr::null_mut(), { maint::worker_main(main_arg as u64, true) });
    pub unsafe extern "C" fn unclaim(index: *mut sift_abi::HostRel, seg_gen: u64) => void(index, step::unclaim(&*index, seg_gen));
    pub unsafe extern "C" fn sift_bm25_report_exhaustion(index: *mut sift_abi::HostRel) => void(index, step::report_exhaustion(TextIndex::from_rel(&*index)));
    #[unsafe(no_mangle)] pub unsafe extern "C" fn bm25_bd_imm_cb(index: *mut sift_abi::HostRel, entry: *const SiftSegEntry, cb: RowIsDead, state: *mut c_void, stats: *mut sift_pg_base::sys::pg::IndexBulkDeleteResult) => void(index, { let counts = maint::bulkdelete_immutable(TextIndex::from_rel(&*index), &*entry, |tid| crate::dispatch::host_try(|| cb(tid, state)))?; counts.add_to(&mut *stats); Ok(()) });
    #[unsafe(no_mangle)] pub unsafe extern "C" fn bm25_refresh_dead_cb(index: *mut sift_abi::HostRel) => void(index, maint::refresh_dead_tables(TextIndex::from_rel(&*index)));
    #[unsafe(no_mangle)] unsafe extern "C" fn bm25_stage_subxact(commit: bool, abort: bool, mine: u32, parent: u32) => void(ptr::null_mut(), { wbuf::stage_subxact(abort, commit, mine, parent); Ok(()) });
    #[unsafe(no_mangle)] unsafe extern "C" fn bm25_rel_paths(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, rti: u32, rte: *mut sift_pg_sys::pg::RangeTblEntry) => void(ptr::null_mut(), { sift_pg_base::pg::planning::planning(root.cast(), |query| super::plan::set_rel_pathlist(query.root(), query.required(rel.cast())?, rti, query.required(rte)?)) });
    #[unsafe(no_mangle)] unsafe extern "C" fn bm25_join_paths(root: *mut sift_abi::HostPlannerInfo, join: *mut sift_abi::HostRelOptInfo, outer: *mut sift_abi::HostRelOptInfo, inner: *mut sift_abi::HostRelOptInfo, kind: i32, extra: *mut sift_pg_sys::pg::JoinPathExtraData) => void(ptr::null_mut(), { sift_pg_base::pg::planning::planning(root.cast(), |query| super::plan::set_join_pathlist(query.root(), query.required(join.cast())?, query.required(outer.cast())?, query.required(inner.cast())?, kind, query.given(extra))) });
}
unsafe extern "C-unwind" {
    pub fn sift_ambulkdelete(
        info: *mut pg::IndexVacuumInfo,
        stats: *mut pg::IndexBulkDeleteResult,
        callback: pg::IndexBulkDeleteCallback,
        callback_state: *mut c_void,
    ) -> *mut pg::IndexBulkDeleteResult;
    pub fn sift_amvacuumcleanup(
        info: *mut pg::IndexVacuumInfo,
        stats: *mut pg::IndexBulkDeleteResult,
    ) -> *mut pg::IndexBulkDeleteResult;
}
