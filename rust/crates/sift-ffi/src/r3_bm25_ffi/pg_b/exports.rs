//! Direct C-ABI exports and PG callback trampolines for BM25 Slice B (wbuf, wread, maint, step).
//!
//! All fallible paths run through `pg_rs_call` / `pg_rs_call_out` (`SiftFfiFrame`
//! push/pop + `sift_pg_raise_status` only after all Rust `Drop` locals drop).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_f2_wire::page::{PgPageHeader, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use super::Bm25PgCall;
use super::maint;
use super::step;
use super::wbuf;
use super::wbuf_open;
use super::wread::{self, RsPgWbufReader, SiftWbufPageFilter};
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::{opt_slice, run_ffi};
use crate::r3_bm25_ffi::eval_abi::CSiftWbufDoc;
use crate::r3_bm25_ffi::seg_abi::CSiftScoreRef;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

const SIFT_WBUF_FORMAT_FIELDS: u8 = 8;
const SIFT_WBUF_DELETED: u16 = 0x0001;
const SIFT_WBUFPAGE_DELETED: u16 = 0x0020;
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
pub(super) unsafe fn call_void(rel: *mut c_void, f: impl FnOnce() -> Result<(), SiftError>) {
    unsafe { pg_rs_call(rel, |eb| run_ffi(eb, f)) };
}

#[inline]
pub(super) unsafe fn call_val<T>(
    rel: *mut c_void,
    init: T,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    unsafe {
        pg_rs_call_out(rel, init, |out, eb| {
            run_ffi(eb, || {
                *out = f()?;
                Ok(())
            })
        })
    }
}

/* ---- Wbuf & Wread C-ABI exports ---- */

#[unsafe(no_mangle)]
pub extern "C" fn sift_wbuf_init() {}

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
    unsafe { (*entry).format >= SIFT_WBUF_FORMAT_FIELDS }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_seal(index: *mut c_void, force: bool) -> u64 {
    unsafe { call_val(index, 0, || wbuf::wbuf_seal(index, force)) }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_rotate(index: *mut c_void) -> u64 {
    unsafe { call_val(index, 0, || wbuf::wbuf_rotate(index)) }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_seal_vacuum(index: *mut c_void) -> u64 {
    unsafe { call_val(index, 0, || wbuf::wbuf_seal_vacuum(index)) }
}

/// # Safety
/// Arguments must follow PostgreSQL `aminsert` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aminsert(
    index: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    ht_ctid: *mut CItemPointerData,
    heap: *mut c_void,
    check_unique: c_int,
    _index_unchanged: bool,
    index_info: *mut c_void,
) -> bool {
    unsafe {
        call_val(index, false, || {
            let mut c = Bm25PgCall::zeroed();
            c.p[0] = index;
            c.p[1] = values.cast();
            c.p[2] = isnull.cast();
            c.p[3] = ht_ctid.cast();
            c.p[4] = heap;
            c.p[5] = index_info;
            c.i[1] = i64::from(check_unique);
            wbuf::aminsert(&mut c)?;
            Ok(c.b[0])
        })
    }
}

/// # Safety
/// `index`, `entry`, and `mcxt` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_open(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut c_void,
    filter: Option<SiftWbufPageFilter>,
    filter_arg: *mut c_void,
) -> *mut RsPgWbufReader {
    unsafe {
        call_val(index, ptr::null_mut(), || {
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
    unsafe { call_void((*r).st.index, || wread::wbuf_note_walked(&*r)) };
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
        call_val((*r).st.index, false, || {
            wread::wbuf_next(&mut *r, &mut *doc)
        })
    }
}

/// # Safety
/// `index` and `entry` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_has_docs(
    index: *mut c_void,
    entry: *const SiftSegEntry,
) -> bool {
    unsafe { call_val(index, false, || wread::wbuf_has_docs(index, &*entry)) }
}

/// # Safety
/// Arguments must follow PG `ambulkdelete` wbuf contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_bulkdelete(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    cb: *mut c_void,
    cbstate: *mut c_void,
    stats: *mut c_void,
) -> i64 {
    unsafe {
        call_val(index, 0, || {
            wread::wbuf_bulkdelete(index, &*entry, cb, cbstate, stats)
        })
    }
}

/// # Safety
/// `index` and `entry` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_verify(index: *mut c_void, entry: *const SiftSegEntry) -> u64 {
    unsafe { call_val(index, 0, || wread::wbuf_verify(index, &*entry)) }
}

/// # Safety
/// `loc` must be a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_open_add(
    loc: *const CRelFileLocator,
    seg_gen: u64,
    ndocs: u64,
    sum_dl: u64,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            wbuf_open::wbuf_open_add(&*loc, seg_gen, ndocs, sum_dl)
        });
    }
}

/// # Safety
/// `loc` must be a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_open_clear(loc: *const CRelFileLocator, seg_gen: u64) {
    unsafe {
        call_void(ptr::null_mut(), || {
            wbuf_open::wbuf_open_clear(&*loc, seg_gen)
        });
    }
}

/// # Safety
/// `loc`, `ndocs`, and `sum_dl` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_open_totals(
    loc: *const CRelFileLocator,
    seg_gen: u64,
    ndocs: *mut u64,
    sum_dl: *mut u64,
) -> bool {
    unsafe {
        call_val(ptr::null_mut(), false, || {
            if let Some((nd, dl)) = wbuf_open::wbuf_open_totals(&*loc, seg_gen)? {
                *ndocs = nd;
                *sum_dl = dl;
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }
}

/// # Safety
/// `index` and `entry` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_stamp_summary(index: *mut c_void, entry: *const SiftSegEntry) {
    unsafe { call_void(index, || wbuf_open::wbuf_stamp_summary(index, &*entry)) };
}

/// # Safety
/// `index`, `entry`, `ndocs`, `sum_dl`, and `npages` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wbuf_summary(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    npages: *mut u64,
) {
    unsafe {
        call_void(index, || {
            let (nd, dl, np) = wbuf_open::wbuf_summary(index, &*entry)?;
            *ndocs = nd;
            *sum_dl = dl;
            *npages = np;
            Ok(())
        });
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_wbuf_fill_piece_cb(
    cp: *mut c_void,
    np: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            let (cp_data, cp_used) = page_data_used(cp);
            let mut c = Bm25PgCall::zeroed();
            c.p[0] = cp;
            c.p[1] = np;
            c.p[2] = cp_data.cast();
            c.p[3] = arg;
            c.u[0] = cp_used as u64;
            wbuf::fill_piece_cb(&mut c)
        });
    }
}

/// # Safety
/// Called by `sift_lane_link` during stage flush.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_wbuf_fill_stage_cb(
    cp: *mut c_void,
    np: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        call_void(ptr::null_mut(), || {
            let (cp_data, cp_used) = page_data_used(cp);
            let (np_data, np_used) = page_data_used(np);
            let mut c = Bm25PgCall::zeroed();
            c.p[0] = cp;
            c.p[1] = np;
            c.p[2] = cp_data.cast();
            c.p[3] = arg;
            c.p[4] = np_data.cast();
            c.u[0] = cp_used as u64;
            c.u[1] = np_used as u64;
            wbuf::fill_stage_cb(&mut c)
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
            let (data, used) = page_data_used(page);
            let mut c = Bm25PgCall::zeroed();
            c.p[0] = arg;
            c.p[1] = data.cast();
            c.u[0] = used as u64;
            wread::page_ruled_out_cb(&mut c)?;
            Ok(c.b[0])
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
        call_val(rel, 0, || {
            let (data, used) = page_data_used(page);
            let mut c = Bm25PgCall::zeroed();
            c.p[0] = arg;
            c.p[1] = data.cast();
            c.p[2] = offs.cast();
            c.p[3] = tids.cast();
            c.u[0] = used as u64;
            wread::collect_docs_cb(&mut c)?;
            Ok(c.i[1] as c_int)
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_wbuf_verify_page_cb(arg: *mut c_void, page: *mut c_void, blk: u32) {
    unsafe {
        let va = &mut *arg.cast::<Bm25PgCall>();
        let rel = (*va.p[0].cast::<RsPgWbufReader>()).st.index;
        call_void(rel, || {
            let (data, used) = page_data_used(page);
            let mut c = Bm25PgCall::zeroed();
            c.p[0] = va.p[0];
            c.p[1] = data.cast();
            c.u[0] = used as u64;
            c.u[1] = u64::from(blk);
            wread::verify_page_cb(&mut c)?;
            va.u[0] = va.u[0].wrapping_add(c.u[2]);
            Ok(())
        });
    }
}

/* ---- Maint & Step C-ABI exports + callbacks ---- */

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_wbuf_read_due(index: *mut c_void) -> bool {
    unsafe { call_val(index, false, || maint::open_buffer_due(index, true)) }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_wbuf_walked(
    index: *mut c_void,
    seg_gen: u64,
    docs: u64,
    ndocs: u64,
) {
    unsafe {
        call_void(index, || {
            maint::maint_wbuf_walked(index, seg_gen, docs, ndocs)
        });
    }
}

/// # Safety
/// Called by PostgreSQL background worker entry.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_main(main_arg: usize) {
    unsafe {
        call_void(ptr::null_mut(), || {
            maint::worker_main(main_arg as u64, false)
        })
    };
}

/// # Safety
/// Called by PostgreSQL background worker entry.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_read_promote_worker_main(main_arg: usize) {
    unsafe {
        call_void(ptr::null_mut(), || {
            maint::worker_main(main_arg as u64, true)
        })
    };
}

/// # Safety
/// Returns the parallel range worker count for BM25 merges.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_merge_range_workers() -> c_int {
    unsafe { call_val(ptr::null_mut(), 0, maint::merge_range_workers) }
}

/// # Safety
/// `index`, `wt`, `input`, `score_ref`, and `neu` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_merge_ranges(
    index: *mut c_void,
    wt: *mut c_void,
    input: *const SiftSegEntry,
    n: c_int,
    score_ref: *const CSiftScoreRef,
    neu: *mut SiftSegEntry,
) -> c_int {
    unsafe {
        call_val(index, 0, || {
            let ins = opt_slice(input, n.max(0) as usize);
            maint::merge_ranges(index, wt, ins, score_ref, neu)
        })
    }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn claim(index: *mut c_void, seg_gen: u64, wait: bool) -> bool {
    unsafe { call_val(index, false, || step::claim(index, seg_gen, wait)) }
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unclaim(index: *mut c_void, seg_gen: u64) {
    unsafe { call_void(index, || step::unclaim(index, seg_gen)) };
}

/// # Safety
/// `index` must be valid; `busy` is optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn promote_next(
    index: *mut c_void,
    propagate: bool,
    busy: *mut u64,
) -> c_int {
    unsafe {
        call_val(index, 0, || {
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
pub unsafe extern "C" fn sift_bm25_report_exhaustion(index: *mut c_void) {
    unsafe { call_void(index, || step::report_exhaustion(index)) };
}

/// # Safety
/// `index` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn merge_locked(index: *mut c_void, force: bool) -> c_int {
    unsafe { call_val(index, 0, || step::merge_locked(index, force)) }
}

/// # Safety
/// `index` must be valid; `busy` is optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn merge_next(
    index: *mut c_void,
    force: bool,
    goal: c_int,
    propagate: bool,
    busy: *mut u64,
) -> c_int {
    unsafe {
        call_val(index, 0, || {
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
    index: *mut c_void,
    entry: *const SiftSegEntry,
    cb: *mut c_void,
    state: *mut c_void,
    stats: *mut c_void,
) {
    unsafe {
        call_void(index, || {
            maint::bulkdelete_immutable(index, &*entry, cb, state, stats)
        });
    }
}

/// # Safety
/// `SiftMaintOps.refresh_dead` callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_refresh_dead_cb(index: *mut c_void) {
    unsafe { call_void(index, || maint::refresh_dead_tables(index)) };
}

/// # Safety
/// `StepFn` callback for `promote_one`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_promote_one_cb(
    index: *mut c_void,
    wt: *mut c_void,
    arg: *const c_void,
) {
    unsafe { call_void(index, || step::promote_one_cb(index, wt, &*arg.cast())) };
}

/// # Safety
/// `StepFn` callback for `merge_segments`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_merge_segments_cb(
    index: *mut c_void,
    wt: *mut c_void,
    arg: *const c_void,
) {
    unsafe { call_void(index, || step::merge_segments_cb(index, wt, arg.cast_mut())) };
}

/// # Safety
/// `sift_maint_worker_stay` promote step callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_promote_step_cb(oid: u32, start: i64, _last: bool) -> c_int {
    unsafe {
        call_val(ptr::null_mut(), 0, || {
            maint::worker_step(oid, start, 0xFFFF_FFFB, 1)
        })
    }
}

/// # Safety
/// `sift_maint_worker_stay` merge step callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_merge_step_cb(oid: u32, start: i64, _last: bool) -> c_int {
    unsafe {
        call_val(ptr::null_mut(), 0, || {
            maint::worker_step(oid, start, 0xFFFF_FFFC, 2)
        })
    }
}
