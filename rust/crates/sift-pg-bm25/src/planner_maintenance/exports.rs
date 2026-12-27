//! Direct C-ABI exports and PG callback trampolines for BM25 (wbuf, wread, maint, step).
//!
//! All fallible paths run through `pg_rs_call` / `pg_rs_call_out` (`SiftFfiFrame`
//! push/pop + `sift_pg_raise_status` only after all Rust `Drop` locals drop).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_f2_wire::page::{PgPageHeader, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use super::wread::{self, RsPgWbufReader, SiftWbufPageFilter};
use super::{maint, step, wbuf, wbuf_open};
use crate::SiftSegEntry;
use crate::eval_abi::CSiftWbufDoc;
use crate::guard::{opt_slice, run_ffi};
use crate::pg::frame::{pg_rs_call, pg_rs_call_out};

use crate::consts::{SIFT_WBUF_FORMAT_FIELDS, SIFT_WBUFPAGE_DELETED};
const SIFT_WBUF_DELETED: u16 = 0x0001;
const WBUF_PAGE_FLAGS_OFF: usize = 6;
const WBUF_DOC_FLAGS_OFF: usize = 6;

#[inline]
unsafe fn page_data_used(page: *mut c_void) -> (*mut u8, usize) {
    let hdr = unsafe { &*page.cast::<PgPageHeader>() };
    let used = usize::from(hdr.pd_lower).saturating_sub(SIFT_PAGE_DATA_OFFSET);
    (
        unsafe { page.cast::<u8>().add(SIFT_PAGE_DATA_OFFSET) },
        used,
    )
}

#[inline]
pub(super) unsafe fn call_void(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce() -> Result<(), SiftError>,
) {
    unsafe { pg_rs_call(rel.cast(), |eb| run_ffi(eb, f)) };
}

#[inline]
pub(super) unsafe fn call_val<T>(
    rel: *mut sift_abi::HostRel,
    init: T,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    unsafe {
        pg_rs_call_out(rel.cast(), init, |out, eb| {
            run_ffi(eb, || {
                *out = f()?;
                Ok(())
            })
        })
    }
}

/* ---- Wbuf & Wread C-ABI exports ---- */

pub fn sift_wbuf_init() {}

/// # Safety
/// `bloom` must point to at least `nwords` readable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_bloom_has(bloom: *const u64, nwords: c_int, hash: u32) -> bool {
    let words = unsafe { opt_slice(bloom, nwords.max(0) as usize) };
    sift_bm25::wbuf_codec::wbuf_bloom_has(words, hash)
}

/// # Safety
/// `entry` must be a valid `SiftSegEntry` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_has_field_totals(entry: *const SiftSegEntry) -> bool {
    unsafe { (*entry).format >= SIFT_WBUF_FORMAT_FIELDS as u8 }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_seal(index: *mut sift_abi::HostRel, force: bool) -> u64 {
    unsafe { call_val(index.cast(), 0, || wbuf::wbuf_seal(index, force)) }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_seal_vacuum(index: *mut sift_abi::HostRel) -> u64 {
    unsafe { call_val(index.cast(), 0, || wbuf::wbuf_seal_vacuum(index)) }
}

/// # Safety
/// Arguments must follow PostgreSQL `aminsert` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aminsert(
    index: *mut sift_abi::HostRel,
    values: *mut usize,
    isnull: *mut bool,
    ht_ctid: *mut CItemPointerData,
    heap: *mut sift_abi::HostRel,
    check_unique: c_int,
    _index_unchanged: bool,
    index_info: *mut c_void,
) -> bool {
    unsafe {
        call_val(index, false, || {
            wbuf::aminsert(
                index,
                values.cast(),
                isnull.cast(),
                ht_ctid.cast(),
                heap,
                index_info,
                i64::from(check_unique),
            )
        })
    }
}

/// # Safety
/// `index`, `entry`, and `mcxt` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_open(
    index: *mut sift_abi::HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut c_void,
    filter: Option<SiftWbufPageFilter>,
    filter_arg: *mut c_void,
) -> *mut RsPgWbufReader {
    unsafe {
        call_val(index.cast(), ptr::null_mut(), || {
            wread::wbuf_open(index, &*entry, mcxt, filter, filter_arg)
        })
    }
}

/// # Safety
/// `r` must be a reader returned by `sift_wbuf_open` or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_close(r: *mut RsPgWbufReader) {
    unsafe { wread::wbuf_close(r) };
}

/// # Safety
/// `r` must be a valid `RsPgWbufReader`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_note_walked(r: *const RsPgWbufReader) {
    unsafe { call_void((*r).st.index.cast(), || wread::wbuf_note_walked(&*r)) };
}

/// # Safety
/// `r`, `ndocs`, and `sum_dl` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_totals(
    r: *const RsPgWbufReader,
    ndocs: *mut u64,
    sum_dl: *mut u64,
) {
    let (nd, dl) = wread::wbuf_totals(unsafe { &*r });
    unsafe {
        *ndocs = nd;
        *sum_dl = dl;
    }
}

/// # Safety
/// `r`, `ndocs`, and `sum` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_skipped_fields(
    r: *const RsPgWbufReader,
    ndocs: *mut u64,
    sum: *mut u64,
) {
    unsafe { wread::wbuf_skipped_fields(&*r, ndocs, sum) };
}

/// # Safety
/// `r` and `doc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_next(r: *mut RsPgWbufReader, doc: *mut CSiftWbufDoc) -> bool {
    unsafe {
        call_val((*r).st.index.cast(), false, || {
            wread::wbuf_next(&mut *r, &mut *doc)
        })
    }
}

/// # Safety
/// `index` and `entry` must be valid pointers.
pub unsafe extern "C" fn sift_wbuf_has_docs(
    index: *mut sift_abi::HostRel,
    entry: *const SiftSegEntry,
) -> bool {
    unsafe { call_val(index.cast(), false, || wread::wbuf_has_docs(index, &*entry)) }
}

/// # Safety
/// Arguments must follow PG `ambulkdelete` wbuf contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_bulkdelete(
    index: *mut sift_abi::HostRel,
    entry: *const SiftSegEntry,
    cb: *mut c_void,
    cbstate: *mut c_void,
    stats: *mut c_void,
) -> i64 {
    unsafe {
        call_val(index.cast(), 0, || {
            wread::wbuf_bulkdelete(index, &*entry, cb, cbstate, stats)
        })
    }
}

/* ---- Wbuf PG callback adapters ---- */

/// # Safety
/// Called by `sift_dsm_join` with aligned DSM segment pointer and size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_wbuf_dsm_init_cb(ptr_dsm: *mut c_void, bytes: usize) {
    unsafe { wbuf_open::init_open_table_raw(ptr_dsm.cast(), bytes) };
}

/// # Safety
/// Called by `sift_lane_link` during piece append.
pub(crate) unsafe extern "C" fn bm25_wbuf_fill_piece_cb(
    cp: *mut c_void,
    _np: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            let (cp_data, cp_used) = page_data_used(cp);
            wbuf::fill_piece_cb(cp, cp_data.cast(), arg, cp_used as u64)
        });
    }
}

/// # Safety
/// Called by `sift_lane_link` during stage flush.
pub(crate) unsafe extern "C" fn bm25_wbuf_fill_stage_cb(
    cp: *mut c_void,
    np: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            let (cp_data, _) = page_data_used(cp);
            let (np_data, np_used) = page_data_used(np);
            wbuf::fill_stage_cb(np, cp_data.cast(), arg, np_data.cast(), np_used as u64)
        });
    }
}

/// # Safety
/// Called by `sift_lane_iter_next` to test page bloom filter.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_wbuf_page_skip_cb(arg: *mut c_void, page: *mut c_void) -> bool {
    unsafe {
        let rel = (*arg.cast::<RsPgWbufReader>()).st.index;
        call_val(rel, false, || {
            let (data, _) = page_data_used(page);
            wread::page_ruled_out_cb(arg, data.cast())
        })
    }
}

/// # Safety
/// Called by `sift_lane_bulkdelete` to collect document offsets and TIDs on a page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_wbuf_collect_docs_cb(
    arg: *mut c_void,
    page: *mut c_void,
    offs: *mut usize,
    tids: *mut CItemPointerData,
) -> c_int {
    unsafe {
        let rel = (*arg.cast::<RsPgWbufReader>()).st.index;
        call_val(rel.cast(), 0, || {
            let (data, used) = page_data_used(page);
            wread::collect_docs_cb(arg, data.cast(), offs.cast(), tids.cast(), used as u64)
        })
    }
}

/// # Safety
/// Called by `sift_lane_bulkdelete` to mark a document record deleted in-place.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_wbuf_flag_doc_cb(page: *mut c_void, off: usize) {
    unsafe {
        let base = page.cast::<u8>().add(SIFT_PAGE_DATA_OFFSET);
        let doc_flags = base.add(off + WBUF_DOC_FLAGS_OFF).cast::<u16>();
        *doc_flags |= SIFT_WBUF_DELETED;
        let page_flags = base.add(WBUF_PAGE_FLAGS_OFF).cast::<u16>();
        *page_flags |= SIFT_WBUFPAGE_DELETED;
    }
}

/// # Safety
/// Called by `sift_lane_verify` for each wbuf page.
pub(crate) unsafe extern "C" fn bm25_wbuf_verify_page_cb(
    arg: *mut c_void,
    page: *mut c_void,
    blk: u32,
) {
    unsafe {
        let va = &mut *arg.cast::<VerifyLane>();
        let rel = (*va.reader.cast::<RsPgWbufReader>()).st.index;
        call_void(rel, || {
            let (data, used) = page_data_used(page);
            va.live = va.live.wrapping_add(wread::verify_page_cb(
                va.reader,
                data.cast(),
                used as u64,
                u64::from(blk),
            )?);
            Ok(())
        });
    }
}

/* ---- Maint & Step C-ABI exports + callbacks ---- */

/// # Safety
/// Called by PostgreSQL background worker entry.
pub unsafe extern "C" fn sift_maint_worker_main(main_arg: usize) {
    unsafe {
        call_void(ptr::null_mut(), || {
            maint::worker_main(main_arg as u64, false)
        })
    };
}

/// # Safety
/// Called by PostgreSQL background worker entry.
pub unsafe extern "C" fn sift_read_promote_worker_main(main_arg: usize) {
    unsafe {
        call_void(ptr::null_mut(), || {
            maint::worker_main(main_arg as u64, true)
        })
    };
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn claim(index: *mut sift_abi::HostRel, seg_gen: u64, wait: bool) -> bool {
    unsafe { call_val(index.cast(), false, || step::claim(index, seg_gen, wait)) }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unclaim(index: *mut sift_abi::HostRel, seg_gen: u64) {
    unsafe { call_void(index.cast(), || step::unclaim(index, seg_gen)) };
}

/// # Safety
/// `index` must be valid; `busy` is optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn promote_next(
    index: *mut sift_abi::HostRel,
    propagate: bool,
    busy: *mut u64,
) -> c_int {
    unsafe {
        call_val(index.cast(), 0, || {
            let mut b = 0u64;
            let rc = step::promote_next(index, propagate, &mut b)?;
            if !busy.is_null() && b != 0 {
                *busy = b;
            }
            Ok(rc)
        })
    }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bm25_report_exhaustion(index: *mut sift_abi::HostRel) {
    unsafe { call_void(index.cast(), || step::report_exhaustion(index)) };
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn merge_locked(index: *mut sift_abi::HostRel, force: bool) -> c_int {
    unsafe { call_val(index.cast(), 0, || step::merge_locked(index, force)) }
}

/// # Safety
/// `index` must be valid; `busy` is optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn merge_next(
    index: *mut sift_abi::HostRel,
    force: bool,
    goal: c_int,
    propagate: bool,
    busy: *mut u64,
) -> c_int {
    unsafe {
        call_val(index.cast(), 0, || {
            let mut b = 0u64;
            let rc = step::merge_next(index, force, goal, propagate, &mut b)?;
            if !busy.is_null() && b != 0 {
                *busy = b;
            }
            Ok(rc)
        })
    }
}

/// # Safety
/// `SiftMaintOps.bulkdelete_imm` callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_bd_imm_cb(
    index: *mut sift_abi::HostRel,
    entry: *const SiftSegEntry,
    cb: *mut c_void,
    state: *mut c_void,
    stats: *mut c_void,
) {
    unsafe {
        call_void(index.cast(), || {
            maint::bulkdelete_immutable(index, &*entry, cb, state, stats)
        });
    }
}

/// # Safety
/// `SiftMaintOps.refresh_dead` callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_refresh_dead_cb(index: *mut sift_abi::HostRel) {
    unsafe { call_void(index.cast(), || maint::refresh_dead_tables(index)) };
}

/// # Safety
/// `StepFn` callback for `promote_one`.
pub(crate) unsafe extern "C" fn bm25_promote_one_cb(
    index: *mut sift_abi::HostRel,
    wt: *mut c_void,
    arg: *const c_void,
) {
    unsafe {
        call_void(index.cast(), || {
            step::promote_one_cb(index, wt, &*arg.cast())
        })
    };
}

/// # Safety
/// `StepFn` callback for `merge_segments`.
pub(crate) unsafe extern "C" fn bm25_merge_segments_cb(
    index: *mut sift_abi::HostRel,
    wt: *mut c_void,
    arg: *const c_void,
) {
    unsafe {
        call_void(index.cast(), || {
            step::merge_segments_cb(index, wt, arg.cast_mut())
        })
    };
}

/// # Safety
/// `sift_maint_worker_stay` promote step callback.
pub(crate) unsafe extern "C" fn bm25_promote_step_cb(oid: u32, start: i64, _last: bool) -> c_int {
    unsafe {
        call_val(ptr::null_mut(), 0, || {
            maint::worker_step(oid, start, 0xFFFF_FFFB, 1)
        })
    }
}

/// # Safety
/// `sift_maint_worker_stay` merge step callback.
pub(crate) unsafe extern "C" fn bm25_merge_step_cb(oid: u32, start: i64, _last: bool) -> c_int {
    unsafe {
        call_val(ptr::null_mut(), 0, || {
            maint::worker_step(oid, start, 0xFFFF_FFFC, 2)
        })
    }
}

pub(super) struct VerifyLane {
    pub reader: *mut c_void,
    pub live: u64,
}
#[unsafe(no_mangle)]
unsafe extern "C" fn bm25_stamp_failure(flags: *mut u32, total: *mut u32) {
    unsafe { (*flags, *total) = sift_bm25::planner_rules::step_stamp_failure_meta(*flags, *total) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn bm25_flush_stages() {
    unsafe { call_void(ptr::null_mut(), wbuf::flush_all_stages) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn bm25_stage_subxact(commit: bool, abort: bool, mine: u32, parent: u32) {
    unsafe {
        call_void(ptr::null_mut(), || {
            wbuf::stage_subxact(abort, commit, mine, parent);
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn bm25_run_step(
    index: *mut sift_abi::HostRel,
    propagate: bool,
    callback: *mut c_void,
    arg: *mut c_void,
    rethrow: *mut *mut c_void,
) -> i32 {
    unsafe {
        call_val(index, 0, || {
            maint::run_step(index, propagate, callback, arg, &mut *rethrow)
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn bm25_rel_paths(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rti: u32,
    rte: *mut c_void,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            super::plan::set_rel_pathlist(root, rel, rti, rte)
        })
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn bm25_join_paths(
    root: *mut sift_abi::HostPlannerInfo,
    join: *mut c_void,
    outer: *mut c_void,
    inner: *mut c_void,
    kind: i32,
    extra: *mut c_void,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            super::plan::set_join_pathlist(root, join.cast(), outer, inner, kind, extra)
        })
    }
}
