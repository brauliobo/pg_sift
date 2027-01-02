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
pub(super) fn call_void(rel: Option<&sift_abi::HostRel>, f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe { pg_rs_call(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), |eb| run_ffi(eb, f)) };
}
crate::pg_safe_fns! {
#[inline]
pub(super) fn call_val<T>(rel: Option<&sift_abi::HostRel>, init: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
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
pub(crate) extern "C" fn bm25_stamp_failure(flags: &mut u32, total: &mut u32) {
    (*flags, *total) = sift_bm25::planner_rules::step_stamp_failure_meta(*flags, *total);
}
#[cfg(not(feature = "host-embed"))]
#[unsafe(no_mangle)]
pub static sift_vtbl_bm25_planner_maintenance_exports: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    sift_bm25_report_exhaustion as *const (),
    sift_wbuf_bulkdelete as *const (),
    unclaim as *const (),
]);
macro_rules! bm25_exports {
    ($($(#[$m:meta])* $v:vis $(extern $abi:literal)? fn $n:ident($($a:ident: $t:ty),* $(,)?) => void($rel:expr, $b:expr);)*) => {
        $($(#[$m])* $v $(extern $abi)? fn $n($($a: $t),*) { call_void($rel, || $b) })*
    };
    ($($(#[$m:meta])* $v:vis $(extern $abi:literal)? fn $n:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty => val($rel:expr, $init:expr, $b:expr);)*) => {
        $($(#[$m])* $v $(extern $abi)? fn $n($($a: $t),*) -> $r { call_val($rel, $init, || $b) })*
    };
    ($($(#[$m:meta])* $v:vis unsafe $(extern $abi:literal)? fn $n:ident($($a:ident: $t:ty),* $(,)?) => void($rel:expr, $b:expr);)*) => {
        $($(#[$m])* $v unsafe $(extern $abi)? fn $n($($a: $t),*) { unsafe { call_void({ let _h: *const sift_abi::HostRel = $rel; _h.as_ref() }, || $b) } })*
    };
    ($($(#[$m:meta])* $v:vis unsafe $(extern $abi:literal)? fn $n:ident($($a:ident: $t:ty),* $(,)?) -> $r:ty => val($rel:expr, $init:expr, $b:expr);)*) => {
        $($(#[$m])* $v unsafe $(extern $abi)? fn $n($($a: $t),*) -> $r { unsafe { call_val({ let _h: *const sift_abi::HostRel = $rel; _h.as_ref() }, $init, || $b) } })*
    };
}
pub(super) use bm25_exports;
bm25_exports! {
    #[unsafe(no_mangle)] pub extern "C" fn sift_wbuf_seal(index: &sift_abi::HostRel, force: bool) -> u64 => val(Some(index), 0, wbuf::wbuf_seal(TextIndex::from_rel(index), force));
    #[unsafe(no_mangle)] pub extern "C" fn sift_wbuf_seal_vacuum(index: &sift_abi::HostRel) -> u64 => val(Some(index), 0, wbuf::wbuf_seal_vacuum(TextIndex::from_rel(index)));
    pub extern "C" fn sift_wbuf_bulkdelete(index: &sift_abi::HostRel, entry: &SiftSegEntry, cb: RowIsDead, cbstate: *mut c_void, stats: Option<&mut sift_abi::handles::SiftAggScanStats>) -> i64 => val(Some(index), 0, wread::wbuf_bulkdelete(TextIndex::from_rel(index), entry, DeadRows(cb, cbstate), stats));
    #[unsafe(no_mangle)] pub extern "C" fn claim(index: &sift_abi::HostRel, seg_gen: u64, wait: bool) -> bool => val(Some(index), false, step::claim(index, seg_gen, wait));
    #[unsafe(no_mangle)] pub extern "C" fn promote_next(index: &sift_abi::HostRel, propagate: bool, busy: Option<&mut u64>) -> c_int => val(Some(index), 0, { let mut b = 0u64; let rc = step::promote_next(TextIndex::from_rel(index), propagate, &mut b)?; if let Some(slot) = busy && b != 0 { *slot = b; } Ok(rc) });
    #[unsafe(no_mangle)] pub extern "C" fn merge_locked(index: &sift_abi::HostRel, force: bool) -> c_int => val(Some(index), 0, step::merge_locked(TextIndex::from_rel(index), force));
    #[unsafe(no_mangle)] pub extern "C" fn merge_next(index: &sift_abi::HostRel, force: bool, goal: c_int, propagate: bool, busy: Option<&mut u64>) -> c_int => val(Some(index), 0, { let mut b = 0u64; let rc = step::merge_next(TextIndex::from_rel(index), force, goal, propagate, &mut b)?; if let Some(slot) = busy && b != 0 { *slot = b; } Ok(rc) });
    pub(crate) extern "C" fn bm25_promote_step_cb(oid: u32, start: i64, _last: bool) -> c_int => val(None, 0, maint::worker_step(oid, start, maint::Job::Promote));
    pub(crate) extern "C" fn bm25_merge_step_cb(oid: u32, start: i64, _last: bool) -> c_int => val(None, 0, maint::worker_step(oid, start, maint::Job::Merge));
    #[unsafe(no_mangle)] pub extern "C" fn bm25_run_step(index: &sift_abi::HostRel, propagate: bool, callback: StepFn, arg: *mut c_void) -> i32 => val(Some(index), 0, run_step_callback(index, propagate, super::run_step::MaintenanceStep { callback, arg }));
}
bm25_exports! {
    pub unsafe extern "C-unwind" fn sift_aminsert(index: pg::Relation, values: *mut pg::Datum, nulls: *mut bool, row: pg::ItemPointer, heap: pg::Relation, check_unique: pg::IndexUniqueCheck, _unchanged: bool, info: *mut pg::IndexInfo) -> bool => val(index.cast(), false, wbuf::aminsert(&InsertCall { index: TextIndex::from_rel(&*index.cast()), heap: &*heap.cast(), values: crate::guard::opt_slice(values.cast(), (*info).ii_NumIndexAttrs as usize), nulls: crate::guard::opt_slice(nulls, (*info).ii_NumIndexAttrs as usize), tid: &*row.cast(), info: info.cast(), check: check_unique.0 as c_int }));
}
bm25_exports! {
    pub extern "C" fn sift_maint_worker_main(main_arg: usize) => void(None, maint::worker_main(main_arg as u64, false));
    pub extern "C" fn sift_read_promote_worker_main(main_arg: usize) => void(None, maint::worker_main(main_arg as u64, true));
    pub extern "C" fn unclaim(index: &sift_abi::HostRel, seg_gen: u64) => void(Some(index), step::unclaim(index, seg_gen));
    pub extern "C" fn sift_bm25_report_exhaustion(index: &sift_abi::HostRel) => void(Some(index), step::report_exhaustion(TextIndex::from_rel(index)));
    #[unsafe(no_mangle)] pub extern "C" fn bm25_bd_imm_cb(index: &sift_abi::HostRel, entry: &SiftSegEntry, cb: RowIsDead, state: *mut c_void, stats: &mut sift_pg_base::sys::pg::IndexBulkDeleteResult) => void(Some(index), { let counts = maint::bulkdelete_immutable(TextIndex::from_rel(index), entry, |tid| crate::dispatch::host_try(|| unsafe { cb(tid, state) }))?; counts.add_to(stats); Ok(()) });
    #[unsafe(no_mangle)] pub extern "C" fn bm25_refresh_dead_cb(index: &sift_abi::HostRel) => void(Some(index), maint::refresh_dead_tables(TextIndex::from_rel(index)));
    #[unsafe(no_mangle)] pub(crate) extern "C" fn bm25_stage_subxact(commit: bool, abort: bool, mine: u32, parent: u32) => void(None, { wbuf::stage_subxact(abort, commit, mine, parent); Ok(()) });
    #[unsafe(no_mangle)] pub(crate) extern "C" fn bm25_rel_paths(root: Option<&sift_abi::HostPlannerInfo>, rel: Option<&sift_abi::HostRelOptInfo>, rti: u32, rte: Option<&sift_pg_sys::pg::RangeTblEntry>) => void(None, unsafe { sift_pg_base::pg::planning::planning(root.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast(), |query| super::plan::set_rel_pathlist(query.root(), query.required(rel.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast())?, rti, query.required(rte.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()))?)) });
    #[unsafe(no_mangle)] pub(crate) extern "C" fn bm25_join_paths(root: Option<&sift_abi::HostPlannerInfo>, join: Option<&sift_abi::HostRelOptInfo>, outer: Option<&sift_abi::HostRelOptInfo>, inner: Option<&sift_abi::HostRelOptInfo>, kind: i32, extra: Option<&sift_pg_sys::pg::JoinPathExtraData>) => void(None, unsafe { sift_pg_base::pg::planning::planning(root.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast(), |query| super::plan::set_join_pathlist(query.root(), query.required(join.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast())?, query.required(outer.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast())?, query.required(inner.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast())?, kind, query.given(extra.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut())))) });
}
bm25_exports! {
    pub(crate) unsafe extern "C" fn bm25_wbuf_fill_piece_cb(cp: *mut c_void, _np: *mut c_void, arg: *mut c_void) => void(ptr::null_mut(), wbuf::fill_piece_cb(&mut *cp.cast::<PageBytes>(), &*arg.cast()));
    pub(crate) unsafe extern "C" fn bm25_wbuf_fill_stage_cb(cp: *mut c_void, np: *mut c_void, arg: *mut c_void) => void(ptr::null_mut(), wbuf::fill_stage_cb(&mut *cp.cast::<PageBytes>(), &mut *np.cast::<PageBytes>(), &*arg.cast()));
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
