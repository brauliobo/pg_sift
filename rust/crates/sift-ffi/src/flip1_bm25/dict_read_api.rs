//! Direct C-ABI entrypoints for `SiftDict`, `SiftDictIter`, and `SiftTermMatcher`
//! (split from `dict_api.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::SiftQNode;
use crate::bm25_engine::fst_api::{CSiftFstHeader, sift_fst_open_stream, sift_fst_scan_blocks};
use crate::bm25_engine::query_api::{check_r3, sift_query_leaf_dead_prefix, sift_query_leaf_match};
use crate::flip1_bm25::SiftTermInfo;
use crate::flip1_bm25::dict_api::{
    CSiftDict, CSiftDictIter, CSiftTermMatcher, DR_OPS, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SQ_FUZZY,
    SQ_REGEX, SiftDictSampleFn, SiftDictSkipFn, SiftDictVisitFn, di_drop_void, dr_drop_void,
    r3_host_dict_stat, rs_drop_handle_now, rs_register_drop_handle, sift_bm25_host_dict_sample_try,
    sift_bm25_host_dict_skip_try, sift_bm25_host_dict_visit_try, sift_bm25_host_matcher_raw_pfx,
    tm_drop_void,
};
use crate::flip1_bm25::dict_driver::{
    sift_rs_di_next, sift_rs_di_open, sift_rs_dr_fst_meta, sift_rs_dr_lookup, sift_rs_dr_open,
    sift_rs_dr_samples, sift_rs_dr_set_fmt11, sift_rs_dr_track_slots, sift_rs_dr_visit_block,
    sift_rs_tm_bounds, sift_rs_tm_field, sift_rs_tm_finish_skip, sift_rs_tm_new, sift_rs_tm_skips,
    sift_rs_tm_strip,
};
use crate::r3_bm25_ffi::host::{
    host_alloc_typed, r3_host_mcxt_current, r3_host_pfree, rs_register_drop,
};
use crate::r3_bm25_ffi::seg_abi::{CSiftSegHeaderData, CSiftStreamReader};

pub(crate) unsafe fn dict_open_status(
    sr: *mut CSiftStreamReader,
    hdr: *const CSiftSegHeaderData,
    fmt64: bool,
    mcxt: *mut c_void,
    out: *mut *mut CSiftDict,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed `CSiftDict` in `mcxt`.
    let d = match unsafe { host_alloc_typed::<CSiftDict>(mcxt, 1, true, false, eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    // SAFETY: opens Rust dict reader and registers drop callback on `mcxt`.
    unsafe {
        (*d).sr = sr;
        (*d).mcxt = mcxt;
        let dict = &(*hdr).sections[SIFT_SEC_DICT];
        let idx = &(*hdr).sections[SIFT_SEC_DICTIDX];
        let stream_end = u64::from((*sr).npages) * (SIFT_PAGE_PAYLOAD as u64);
        let st2 = sift_rs_dr_open(
            sr.cast(),
            &DR_OPS,
            dict.off,
            dict.len,
            idx.off,
            idx.len,
            (*hdr).dictroot_off,
            (*hdr).dictroot_n,
            (*hdr).nterms,
            fmt64,
            stream_end,
            &mut (*d).rs,
            eb,
        );
        if st2 != SiftStatus::Ok {
            return st2;
        }
        rs_register_drop(mcxt, (*d).rs.cast(), dr_drop_void);
        *out = d;
    }
    SiftStatus::Ok
}

/// Opens a segment dictionary (`sift_dict_open_fmt`).
///
/// # Safety
/// `sr`, `hdr`, and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_open_fmt(
    sr: *mut CSiftStreamReader,
    hdr: *const CSiftSegHeaderData,
    fmt64: bool,
    mcxt: *mut c_void,
) -> *mut CSiftDict {
    let mut d: *mut CSiftDict = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { dict_open_status(sr, hdr, fmt64, mcxt, &mut d, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    d
}

/// Marks dictionary as Format 11 (`sift_dict_set_fmt11`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_set_fmt11(d: *mut CSiftDict) {
    // SAFETY: `d` and `(*d).rs` are valid.
    unsafe { sift_rs_dr_set_fmt11((*d).rs) };
}

/// Enables slot tracking on dictionary `d` (`sift_dict_track_slots`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_track_slots(d: *mut CSiftDict) {
    // SAFETY: `d` and `(*d).rs` are valid.
    unsafe { sift_rs_dr_track_slots((*d).rs) };
}

pub(crate) unsafe fn dict_lookup_status(
    d: *mut CSiftDict,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
    found_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust dict reader lookup.
    unsafe {
        sift_rs_dr_lookup(
            (*d).rs,
            (*d).sr.cast(),
            &DR_OPS,
            term,
            len,
            info,
            found_out,
            eb,
        )
    }
}

/// Looks up exact `term[..len]` in dictionary `d` (`sift_dict_lookup`).
///
/// # Safety
/// `d`, `term[..len]`, and `info` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_lookup(
    d: *mut CSiftDict,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
) -> bool {
    let mut found = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { dict_lookup_status(d, term, len, info, &mut found, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    found
}

pub(crate) unsafe fn dict_iter_open_status(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    mcxt: *mut c_void,
    out: *mut *mut CSiftDictIter,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed `CSiftDictIter` in `mcxt`.
    let it = match unsafe { host_alloc_typed::<CSiftDictIter>(mcxt, 1, true, false, eb) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    // SAFETY: opens Rust dict iter and registers drop callback.
    unsafe {
        let st2 = sift_rs_di_open(
            (*d).rs,
            (*d).sr.cast(),
            &DR_OPS,
            lo,
            lolen,
            &mut (*it).rs,
            eb,
        );
        if st2 != SiftStatus::Ok {
            return st2;
        }
        (*it).d = d;
        (*it).drop_handle = rs_register_drop_handle(mcxt, (*it).rs.cast(), di_drop_void);
        *out = it;
    }
    SiftStatus::Ok
}

/// Opens a dictionary iterator starting at `lo[..lolen]` (`sift_dict_iter`).
///
/// # Safety
/// `d` and `mcxt` must be valid; `lo` may be null if `lolen == 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_iter(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    mcxt: *mut c_void,
) -> *mut CSiftDictIter {
    let mut it: *mut CSiftDictIter = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { dict_iter_open_status(d, lo, lolen, mcxt, &mut it, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    it
}

/// Closes a dictionary iterator (`sift_dict_iter_close`).
///
/// # Safety
/// `it` must be valid and not reused after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_iter_close(it: *mut CSiftDictIter) {
    // SAFETY: drops Rust iter and frees `it`.
    unsafe {
        rs_drop_handle_now((*it).drop_handle);
        r3_host_pfree(it.cast());
    }
}

struct SkipWrap {
    cb: SiftDictSkipFn,
    arg: *mut c_void,
}

unsafe extern "C" fn di_skip_wrap_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    next: *mut *const c_char,
    nextlen: *mut c_int,
    did_skip: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sw = ctx.cast::<SkipWrap>();
    // SAFETY: invokes C `SiftDictSkip` callback inside `BM25_TRY_RET`.
    unsafe {
        sift_bm25_host_dict_skip_try((*sw).cb, (*sw).arg, term, len, next, nextlen, did_skip, eb)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dict_iter_next_skipping_status(
    it: *mut CSiftDictIter,
    hi: *const c_char,
    hilen: c_int,
    skip: SiftDictSkipFn,
    arg: *mut c_void,
    term: *mut *const c_char,
    len: *mut c_int,
    info: *mut SiftTermInfo,
    has_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sw = SkipWrap { cb: skip, arg };
    let skip_fn: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *mut *const c_char,
            *mut c_int,
            *mut bool,
            *mut SiftErrBuf,
        ) -> SiftStatus,
    > = skip.map(|_| di_skip_wrap_cb as _);
    // SAFETY: advances Rust dict iterator.
    unsafe {
        sift_rs_di_next(
            (*it).rs,
            (*(*it).d).rs,
            (*(*it).d).sr.cast(),
            &DR_OPS,
            hi,
            hilen,
            skip_fn,
            (&raw mut sw).cast(),
            term,
            len,
            info,
            has_out,
            eb,
        )
    }
}

/// Advances `it` up to `hi[..hilen]` with optional `skip` callback (`sift_dict_iter_next_skipping`).
///
/// # Safety
/// `it`, `term`, `len`, and `info` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_iter_next_skipping(
    it: *mut CSiftDictIter,
    hi: *const c_char,
    hilen: c_int,
    skip: SiftDictSkipFn,
    arg: *mut c_void,
    term: *mut *const c_char,
    len: *mut c_int,
    info: *mut SiftTermInfo,
) -> bool {
    let mut has = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe {
        dict_iter_next_skipping_status(it, hi, hilen, skip, arg, term, len, info, &mut has, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    has
}

/// Advances `it` to the next dictionary entry (`sift_dict_iter_next`).
///
/// # Safety
/// `it`, `term`, `len`, and `info` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_iter_next(
    it: *mut CSiftDictIter,
    term: *mut *const c_char,
    len: *mut c_int,
    info: *mut SiftTermInfo,
) -> bool {
    // SAFETY: delegates to `sift_dict_iter_next_skipping`.
    unsafe {
        sift_dict_iter_next_skipping(it, ptr::null(), 0, None, ptr::null_mut(), term, len, info)
    }
}

/// Scans dictionary `d` in `[lo, hi)` with optional skip callback (`sift_dict_scan_skipping`).
///
/// # Safety
/// `d` and `visit` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_scan_skipping(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    hi: *const c_char,
    hilen: c_int,
    skip: SiftDictSkipFn,
    visit: SiftDictVisitFn,
    arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    let mut it: *mut CSiftDictIter = ptr::null_mut();
    // SAFETY: opens iterator in `CurrentMemoryContext`.
    let st =
        unsafe { dict_iter_open_status(d, lo, lolen, r3_host_mcxt_current(), &mut it, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    let mut term: *const c_char = ptr::null();
    let mut len: c_int = 0;
    let mut info = core::mem::MaybeUninit::<SiftTermInfo>::zeroed();
    let mut loop_st;
    loop {
        let mut has = false;
        // SAFETY: advances iterator.
        loop_st = unsafe {
            dict_iter_next_skipping_status(
                it,
                hi,
                hilen,
                skip,
                arg,
                &mut term,
                &mut len,
                info.as_mut_ptr(),
                &mut has,
                &mut eb,
            )
        };
        if loop_st != SiftStatus::Ok || !has {
            break;
        }
        let mut keep = false;
        // SAFETY: invokes C visitor callback inside `BM25_TRY_RET`.
        loop_st = unsafe {
            sift_bm25_host_dict_visit_try(visit, arg, term, len, info.as_ptr(), &mut keep, &mut eb)
        };
        if loop_st != SiftStatus::Ok || !keep {
            break;
        }
    }
    // SAFETY: closes iterator before raising any error.
    unsafe { sift_dict_iter_close(it) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(loop_st, &eb) };
}

/// Scans dictionary `d` in `[lo, hi)` (`sift_dict_scan`).
///
/// # Safety
/// `d` and `visit` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_scan(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    hi: *const c_char,
    hilen: c_int,
    visit: SiftDictVisitFn,
    arg: *mut c_void,
) {
    // SAFETY: delegates to `sift_dict_scan_skipping`.
    unsafe { sift_dict_scan_skipping(d, lo, lolen, hi, hilen, None, visit, arg) };
}

struct SampleWrap {
    cb: SiftDictSampleFn,
    arg: *mut c_void,
}

unsafe extern "C" fn dr_sample_wrap_cb(
    ctx: *mut c_void,
    term: *const c_char,
    len: c_int,
    post: u64,
    cnt: u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let sw = ctx.cast::<SampleWrap>();
    // SAFETY: invokes C sample callback inside `BM25_TRY_RET`.
    unsafe { sift_bm25_host_dict_sample_try((*sw).cb, (*sw).arg, term, len, post, cnt, eb) }
}

/// Collects up to `max_samples` evenly spaced terms from `d` (`sift_dict_samples`).
///
/// # Safety
/// `d` and `sample` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_samples(
    d: *mut CSiftDict,
    max_samples: c_int,
    sample: SiftDictSampleFn,
    arg: *mut c_void,
) {
    let mut sw = SampleWrap { cb: sample, arg };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust dict sampler.
    let st = unsafe {
        sift_rs_dr_samples(
            (*d).rs,
            (*d).sr.cast(),
            &DR_OPS,
            max_samples,
            Some(dr_sample_wrap_cb),
            (&raw mut sw).cast(),
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/* ---- Term Matcher & FST Scan ---- */

pub(crate) unsafe fn matcher_create_status(
    leaf: *const SiftQNode,
    out: *mut *mut CSiftTermMatcher,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed `CSiftTermMatcher` in `CurrentMemoryContext`.
    let m = match unsafe {
        host_alloc_typed::<CSiftTermMatcher>(r3_host_mcxt_current(), 1, true, false, eb)
    } {
        Ok(p) => p,
        Err(st) => return st,
    };
    let mut raw_pfx: *const c_char = ptr::null();
    let mut owned_pfx: *mut c_char = ptr::null_mut();
    let mut raw_len: c_int = 0;
    // SAFETY: extracts fuzzy/regex prefix via host helper and creates `RsTermMatcher`.
    unsafe {
        (*m).leaf = leaf;
        let kind = (*leaf).kind;
        if kind == SQ_FUZZY || kind == SQ_REGEX {
            let pst = sift_bm25_host_matcher_raw_pfx(
                kind,
                (*leaf).text,
                (*leaf).textlen,
                (*leaf).re,
                &mut raw_pfx,
                &mut owned_pfx,
                &mut raw_len,
                eb,
            );
            if pst != SiftStatus::Ok {
                return pst;
            }
        }
        let st2 = sift_rs_tm_new(
            kind as c_int,
            (*leaf).text,
            (*leaf).textlen,
            (*leaf).field,
            raw_pfx,
            raw_len,
            &mut (*m).rs,
            eb,
        );
        if !owned_pfx.is_null() {
            r3_host_pfree(owned_pfx.cast());
        }
        if st2 != SiftStatus::Ok {
            return st2;
        }
        rs_register_drop(r3_host_mcxt_current(), (*m).rs.cast(), tm_drop_void);
        *out = m;
    }
    SiftStatus::Ok
}

/// Creates a `SiftTermMatcher` for `leaf` (`sift_matcher_create`).
///
/// # Safety
/// `leaf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_matcher_create(leaf: *const SiftQNode) -> *mut CSiftTermMatcher {
    let mut m: *mut CSiftTermMatcher = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { matcher_create_status(leaf, &mut m, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    m
}

/// Returns lexicographic scan bounds `[lo, hi)` of `m` (`sift_matcher_bounds`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_matcher_bounds(
    m: *const CSiftTermMatcher,
    lo: *mut *const c_char,
    lolen: *mut c_int,
    hi: *mut *const c_char,
    hilen: *mut c_int,
) {
    // SAFETY: delegates to Rust matcher.
    unsafe { sift_rs_tm_bounds((*m).rs, lo, lolen, hi, hilen) };
}

/// Returns whether `m` supports dead-prefix skipping (`sift_matcher_skips`).
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_matcher_skips(m: *const CSiftTermMatcher) -> bool {
    // SAFETY: delegates to Rust matcher.
    unsafe { sift_rs_tm_skips((*m).rs) }
}

/// Computes dead-prefix skip target for `term[..len]` (`sift_matcher_skip`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_matcher_skip(
    m: *mut CSiftTermMatcher,
    term: *const c_char,
    len: c_int,
    next: *mut *const c_char,
    nextlen: *mut c_int,
) -> bool {
    let mut stripped: *const c_char = ptr::null();
    let mut slen: c_int = 0;
    // SAFETY: strips field byte and checks dead prefix directly in Rust.
    unsafe {
        if !sift_rs_tm_strip((*m).rs, term, len, &mut stripped, &mut slen) {
            return false;
        }
        let dead = sift_query_leaf_dead_prefix((*m).leaf, stripped, slen);
        sift_rs_tm_finish_skip((*m).rs, term, len, dead, next, nextlen)
    }
}

/// Tests whether `term[..len]` matches `m` (`sift_matcher_match`).
///
/// # Safety
/// `m` and `term[..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_matcher_match(
    m: *const CSiftTermMatcher,
    term: *const c_char,
    len: c_int,
) -> bool {
    let mut stripped: *const c_char = ptr::null();
    let mut slen: c_int = 0;
    // SAFETY: strips field byte and matches leaf directly in Rust.
    unsafe {
        sift_rs_tm_strip((*m).rs, term, len, &mut stripped, &mut slen)
            && sift_query_leaf_match((*m).leaf, stripped, slen)
    }
}

/// Returns total on-disk FST bytes (header + payload) or 0 (`sift_dict_fst_bytes`).
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_fst_bytes(d: *const CSiftDict) -> u64 {
    let mut fst_len: u64 = 0;
    // SAFETY: reads FST length from `RsDictReader`.
    unsafe { sift_rs_dr_fst_meta((*d).rs, ptr::null_mut(), &mut fst_len, ptr::null_mut()) };
    if fst_len > 0 {
        (core::mem::size_of::<CSiftFstHeader>() as u64) + fst_len
    } else {
        0
    }
}

struct FstScanCtx {
    d: *mut CSiftDict,
    m: *mut CSiftTermMatcher,
    visit: SiftDictVisitFn,
    arg: *mut c_void,
    err_st: SiftStatus,
    eb: SiftErrBuf,
}

unsafe extern "C" fn fst_match_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = arg.cast::<FstScanCtx>();
    let mut stripped: *const c_char = ptr::null();
    let mut slen: c_int = 0;
    // SAFETY: strips field byte and checks leaf match without longjmp.
    unsafe {
        if !sift_rs_tm_strip((*(*ctx).m).rs, term, len, &mut stripped, &mut slen) {
            *ok = false;
            return SiftStatus::Ok;
        }
        crate::bm25_engine::query_match::sift_rs_query_leaf_match(
            (*(*ctx).m).leaf,
            stripped,
            slen,
            crate::bm25_engine::query_api::is_utf8(),
            ok,
            eb,
        )
    }
}

unsafe extern "C" fn fst_visit_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    keep: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = arg.cast::<FstScanCtx>();
    // SAFETY: invokes C visitor callback inside `BM25_TRY_RET`.
    unsafe { sift_bm25_host_dict_visit_try((*ctx).visit, (*ctx).arg, term, len, info, keep, eb) }
}

unsafe extern "C" fn fst_visit_block_cb(arg: *mut c_void, block_id: u64) -> bool {
    let ctx = arg.cast::<FstScanCtx>();
    let mut cont = true;
    // SAFETY: visits one dictionary block via Rust dict reader; stashes any error in `ctx`.
    unsafe {
        let st = sift_rs_dr_visit_block(
            (*(*ctx).d).rs,
            (*(*ctx).d).sr.cast(),
            &DR_OPS,
            block_id,
            Some(fst_match_cb),
            Some(fst_visit_cb),
            arg,
            &mut cont,
            &mut (*ctx).eb,
        );
        if st != SiftStatus::Ok {
            (*ctx).err_st = st;
            return false;
        }
    }
    cont
}

struct FallbackCtx {
    m: *mut CSiftTermMatcher,
    visit: SiftDictVisitFn,
    arg: *mut c_void,
}

unsafe extern "C" fn fallback_skip_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    next: *mut *const c_char,
    nextlen: *mut c_int,
) -> bool {
    // SAFETY: `arg` points to `FallbackCtx`.
    unsafe { sift_matcher_skip((*arg.cast::<FallbackCtx>()).m, term, len, next, nextlen) }
}

unsafe extern "C" fn fallback_visit_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    let fc = arg.cast::<FallbackCtx>();
    // SAFETY: invokes caller's visit callback.
    unsafe {
        if let Some(f) = (*fc).visit {
            f((*fc).arg, term, len, info)
        } else {
            false
        }
    }
}

/// Scans dictionary `d` using matcher `m` (FST-accelerated when available) (`sift_dict_scan_matcher`).
///
/// # Safety
/// `d`, `m`, and `visit` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dict_scan_matcher(
    d: *mut CSiftDict,
    m: *mut CSiftTermMatcher,
    visit: SiftDictVisitFn,
    arg: *mut c_void,
) {
    let mut fst_off: u64 = 0;
    let mut fst_len: u64 = 0;
    let mut nblocks: u64 = 0;
    // SAFETY: queries FST metadata from `RsDictReader`.
    unsafe { sift_rs_dr_fst_meta((*d).rs, &mut fst_off, &mut fst_len, &mut nblocks) };
    if fst_len > 0 && nblocks > 0 {
        let mut ctx = FstScanCtx {
            d,
            m,
            visit,
            arg,
            err_st: SiftStatus::Ok,
            eb: SiftErrBuf::zeroed(),
        };
        // SAFETY: opens FST stream lazily and intersects with leaf automaton.
        unsafe {
            if (*d).fst.is_null() {
                (*d).fst = sift_fst_open_stream((*d).sr.cast(), fst_off, fst_len, (*d).mcxt);
            }
            let handled = sift_fst_scan_blocks(
                (*d).fst,
                (*m).leaf,
                sift_rs_tm_field((*m).rs),
                Some(fst_visit_block_cb),
                (&raw mut ctx).cast(),
            );
            if ctx.err_st != SiftStatus::Ok {
                check_r3(ctx.err_st, &ctx.eb);
            }
            if handled {
                r3_host_dict_stat(3, 1);
                return;
            }
        }
    }
    let mut lo: *const c_char = ptr::null();
    let mut hi: *const c_char = ptr::null();
    let mut lolen: c_int = 0;
    let mut hilen: c_int = 0;
    let mut fc = FallbackCtx { m, visit, arg };
    // SAFETY: falls back to bounded range scan with optional dead-prefix skipping.
    unsafe {
        sift_matcher_bounds(m, &mut lo, &mut lolen, &mut hi, &mut hilen);
        let skip: SiftDictSkipFn = if sift_matcher_skips(m) {
            Some(fallback_skip_cb)
        } else {
            None
        };
        sift_dict_scan_skipping(
            d,
            lo,
            lolen,
            hi,
            hilen,
            skip,
            Some(fallback_visit_cb),
            (&raw mut fc).cast(),
        );
    }
}
