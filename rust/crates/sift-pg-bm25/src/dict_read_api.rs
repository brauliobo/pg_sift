use crate::dict_api::{
    CSiftDict, CSiftDictIter, CSiftTermMatcher, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SQ_FUZZY,
    SQ_REGEX, SiftDictSampleFn, SiftDictSkipFn, SiftDictVisitFn, StreamDictHost, di_drop_void,
    dr_drop_void, pg_dict_stat, rs_drop_handle_now, rs_register_drop_handle,
    sift_bm25_host_dict_sample_try, sift_bm25_host_dict_skip_try, sift_bm25_host_dict_visit_try,
    sift_bm25_host_matcher_raw_pfx, tm_drop_void,
};
use crate::dict_driver::{
    sift_rs_di_next, sift_rs_di_open, sift_rs_dr_fst_meta, sift_rs_dr_lookup, sift_rs_dr_open,
    sift_rs_dr_samples, sift_rs_dr_set_fmt11, sift_rs_dr_track_slots, sift_rs_dr_visit_block,
    sift_rs_tm_bounds, sift_rs_tm_field, sift_rs_tm_finish_skip, sift_rs_tm_new, sift_rs_tm_skips,
    sift_rs_tm_strip,
};
use crate::fst_api::{CSiftFstHeader, sift_fst_open_stream, sift_fst_scan_blocks};
use crate::host::{host_alloc_typed, pg_mcxt_current, pg_pfree, rs_register_drop};
use crate::query_api::checked_call;
use crate::query_api::{check_r3, sift_query_leaf_dead_prefix, sift_query_leaf_match};
use crate::seg_abi::{CSiftSegHeaderData, CSiftStreamReader};
use crate::{SiftQNode, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub(crate) unsafe fn dict_open_status(
    sr: *mut CSiftStreamReader,
    hdr: *const CSiftSegHeaderData,
    fmt64: bool,
    mcxt: *mut sift_abi::HostMemCtx,
    out: &mut *mut CSiftDict,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let d = match host_alloc_typed::<CSiftDict>(mcxt, 1, true, false, eb) {
            Ok(p) => p,
            Err(st) => return st,
        };
        {
            (*d).sr = sr;
            (*d).mcxt = mcxt;
            let dict = &(*hdr).sections[SIFT_SEC_DICT];
            let idx = &(*hdr).sections[SIFT_SEC_DICTIDX];
            let stream_end = u64::from((*sr).npages) * (SIFT_PAGE_PAYLOAD as u64);
            let mut host = StreamDictHost(sr);
            crate::try_status!(crate::guard::run_ffi(eb, || {
                (*d).rs = sift_rs_dr_open(
                    &mut host,
                    dict.off,
                    dict.len,
                    idx.off,
                    idx.len,
                    (*hdr).dictroot_off,
                    (*hdr).dictroot_n,
                    (*hdr).nterms,
                    fmt64,
                    stream_end,
                )?;
                Ok(())
            }));
            rs_register_drop(mcxt, (*d).rs.cast(), dr_drop_void);
            *out = d;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_dict_set_fmt11(d: &CSiftDict) {
    unsafe { sift_rs_dr_set_fmt11(&mut *d.rs) };
}
pub(crate) unsafe fn sift_dict_track_slots(d: &CSiftDict) {
    unsafe { sift_rs_dr_track_slots(&mut *d.rs) };
}
pub(crate) unsafe fn dict_lookup_status(
    d: *mut CSiftDict,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
    found_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut host = StreamDictHost((*d).sr);
        crate::guard::run_ffi(eb, || {
            sift_rs_dr_lookup(&mut *(*d).rs, &mut host, term, len, info, found_out)
        })
    }
}
pub(crate) unsafe fn dict_iter_open_status(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    mcxt: *mut sift_abi::HostMemCtx,
    out: &mut *mut CSiftDictIter,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let it = match host_alloc_typed::<CSiftDictIter>(mcxt, 1, true, false, eb) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let mut host = StreamDictHost((*d).sr);
        crate::try_status!(crate::guard::run_ffi(eb, || {
            (*it).rs = sift_rs_di_open(&mut *(*d).rs, &mut host, lo, lolen)?;
            Ok(())
        }));
        (*it).d = d;
        (*it).drop_handle = rs_register_drop_handle(mcxt, (*it).rs.cast(), di_drop_void);
        *out = it;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_dict_iter(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftDictIter {
    let mut it = ptr::null_mut();
    unsafe { checked_call(|eb| dict_iter_open_status(d, lo, lolen, mcxt, &mut it, eb)) };
    it
}
pub(crate) unsafe fn sift_dict_iter_close(it: *mut CSiftDictIter) {
    unsafe {
        rs_drop_handle_now((*it).drop_handle);
        pg_pfree(it);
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
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `it` and `(*it).d` are valid open handles.
    unsafe {
        let mut host = StreamDictHost((*(*it).d).sr);
        crate::guard::run_ffi(eb, || {
            let skip_cb = skip.map(|_| {
                move |t: &[u8]| -> Result<Option<Vec<u8>>, SiftError> {
                    let mut next_p = ptr::null();
                    let mut next_len: c_int = 0;
                    let (mut did_skip, mut seb) = (false, SiftErrBuf::default());
                    let st = sift_bm25_host_dict_skip_try(
                        skip,
                        arg,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as i32,
                        &mut next_p,
                        &mut next_len,
                        &mut did_skip,
                        &mut seb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(SiftError::from_err_buf(st, &seb));
                    }
                    if !did_skip {
                        return Ok(None);
                    }
                    if next_len <= 0 || next_p.is_null() {
                        return Ok(Some(Vec::new()));
                    }
                    Ok(Some(
                        opt_slice(next_p.cast::<u8>(), next_len.max(0) as usize).to_vec(),
                    ))
                }
            });
            sift_rs_di_next(
                &mut *(*it).rs,
                &mut *(*(*it).d).rs,
                &mut host,
                hi,
                hilen,
                skip_cb,
                term,
                len,
                info,
                has_out,
            )
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_dict_iter_next_skipping(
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
    unsafe {
        checked_call(|eb| {
            dict_iter_next_skipping_status(it, hi, hilen, skip, arg, term, len, info, &mut has, eb)
        })
    };
    has
}
pub unsafe fn sift_dict_iter_next(
    it: *mut CSiftDictIter,
    term: *mut *const c_char,
    len: *mut c_int,
    info: *mut SiftTermInfo,
) -> bool {
    unsafe {
        sift_dict_iter_next_skipping(it, ptr::null(), 0, None, ptr::null_mut(), term, len, info)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_dict_scan_skipping(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    hi: *const c_char,
    hilen: c_int,
    skip: SiftDictSkipFn,
    visit: SiftDictVisitFn,
    arg: *mut c_void,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut it = ptr::null_mut();
        let st = dict_iter_open_status(d, lo, lolen, pg_mcxt_current(), &mut it, &mut eb);
        check_r3(st, &eb);
        let mut term = ptr::null();
        let mut len: c_int = 0;
        let mut info = SiftTermInfo::default();
        let mut loop_st;
        loop {
            let mut has = false;
            loop_st = dict_iter_next_skipping_status(
                it,
                hi,
                hilen,
                skip,
                arg,
                &mut term,
                &mut len,
                &raw mut info,
                &mut has,
                &mut eb,
            );
            if loop_st != SiftStatus::Ok || !has {
                break;
            }
            let mut keep = false;
            loop_st = sift_bm25_host_dict_visit_try(
                visit,
                arg,
                term,
                len,
                &raw const info,
                &mut keep,
                &mut eb,
            );
            if loop_st != SiftStatus::Ok || !keep {
                break;
            }
        }
        sift_dict_iter_close(it);
        check_r3(loop_st, &eb);
    }
}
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
    unsafe { sift_dict_scan_skipping(d, lo, lolen, hi, hilen, None, visit, arg) };
}
pub(crate) unsafe fn sift_dict_samples(
    d: *mut CSiftDict,
    max_samples: c_int,
    sample: SiftDictSampleFn,
    arg: *mut c_void,
) {
    // SAFETY: `d` is valid and `sample` is valid for `arg`.
    unsafe {
        let mut host = StreamDictHost((*d).sr);
        crate::query_api::checked_result(|| {
            sift_rs_dr_samples(&mut *(*d).rs, &mut host, max_samples, |t, post, cnt| {
                let mut eb = SiftErrBuf::default();
                let st = sift_bm25_host_dict_sample_try(
                    sample,
                    arg,
                    t.as_ptr().cast::<c_char>(),
                    t.len() as i32,
                    post,
                    cnt,
                    &mut eb,
                );
                if st != SiftStatus::Ok {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                Ok(())
            })
        })
    };
}
/* ---- Term Matcher & FST Scan ---- */
pub(crate) unsafe fn matcher_create_status(
    leaf: *const SiftQNode,
    out: &mut *mut CSiftTermMatcher,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let m = match host_alloc_typed::<CSiftTermMatcher>(pg_mcxt_current(), 1, true, false, eb) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let (mut raw_pfx, mut owned_pfx) = (ptr::null(), ptr::null_mut());
        let mut raw_len: c_int = 0;
        (*m).leaf = leaf;
        let kind = (*leaf).kind;
        if kind == SQ_FUZZY || kind == SQ_REGEX {
            crate::try_status!(sift_bm25_host_matcher_raw_pfx(
                kind,
                (*leaf).text,
                (*leaf).textlen,
                (*leaf).re,
                &mut raw_pfx,
                &mut owned_pfx,
                &mut raw_len,
                eb
            ));
        }
        let st2 = crate::guard::run_ffi(eb, || {
            sift_rs_tm_new(
                kind as i32,
                (*leaf).text,
                (*leaf).textlen,
                (*leaf).field,
                raw_pfx,
                raw_len,
                &mut (*m).rs,
            )
        });
        if !owned_pfx.is_null() {
            pg_pfree(owned_pfx);
        }
        sift_pg_base::try_status!(st2);
        rs_register_drop(pg_mcxt_current(), (*m).rs.cast(), tm_drop_void);
        *out = m;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_matcher_bounds(
    m: *const CSiftTermMatcher,
    lo: *mut *const c_char,
    lolen: *mut c_int,
    hi: *mut *const c_char,
    hilen: *mut c_int,
) {
    unsafe { sift_rs_tm_bounds((*m).rs, lo, lolen, hi, hilen) };
}
pub(crate) unsafe fn sift_matcher_skips(m: *const CSiftTermMatcher) -> bool {
    unsafe { sift_rs_tm_skips(&*(*m).rs) }
}
pub(crate) unsafe fn sift_matcher_skip(
    m: *mut CSiftTermMatcher,
    term: *const c_char,
    len: c_int,
    next: *mut *const c_char,
    nextlen: *mut c_int,
) -> bool {
    let mut stripped = ptr::null();
    let mut slen: c_int = 0;
    unsafe {
        if !sift_rs_tm_strip(&*(*m).rs, term, len, &mut stripped, &mut slen) {
            return false;
        }
        let dead = sift_query_leaf_dead_prefix((*m).leaf, stripped, slen);
        sift_rs_tm_finish_skip((*m).rs, term, len, dead, next, nextlen)
    }
}
pub(crate) unsafe fn sift_matcher_match(
    m: *const CSiftTermMatcher,
    term: *const c_char,
    len: c_int,
) -> bool {
    let mut stripped = ptr::null();
    let mut slen: c_int = 0;
    unsafe {
        sift_rs_tm_strip(&*(*m).rs, term, len, &mut stripped, &mut slen)
            && sift_query_leaf_match((*m).leaf, stripped, slen)
    }
}
pub(crate) unsafe fn sift_dict_fst_bytes(d: &CSiftDict) -> u64 {
    let mut fst_len = 0u64;
    unsafe { sift_rs_dr_fst_meta(&*d.rs, ptr::null_mut(), &mut fst_len, ptr::null_mut()) };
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
unsafe extern "C" fn fst_visit_block_cb(arg: *mut c_void, block_id: u64) -> bool {
    let ctx = arg.cast::<FstScanCtx>();
    let mut cont = true;
    // SAFETY: `ctx` points to `FstScanCtx` owned by `sift_dict_scan_matcher`.
    unsafe {
        let mut host = StreamDictHost((*(*ctx).d).sr);
        let st = crate::guard::run_ffi(&mut (*ctx).eb, || {
            cont = sift_rs_dr_visit_block(
                &*(*(*ctx).d).rs,
                &mut host,
                block_id,
                |t| {
                    let mut stripped = ptr::null();
                    let mut slen: c_int = 0;
                    if !sift_rs_tm_strip(
                        &*(*(*ctx).m).rs,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as i32,
                        &mut stripped,
                        &mut slen,
                    ) {
                        return Ok(false);
                    }
                    let (mut ok, mut eb) = (false, SiftErrBuf::default());
                    let st = crate::query_match::sift_rs_query_leaf_match(
                        (*(*ctx).m).leaf,
                        stripped,
                        slen,
                        crate::query_api::is_utf8(),
                        &mut ok,
                        &mut eb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(SiftError::from_err_buf(st, &eb));
                    }
                    Ok(ok)
                },
                |t, info| {
                    let (mut keep, mut eb) = (true, SiftErrBuf::default());
                    let st = sift_bm25_host_dict_visit_try(
                        (*ctx).visit,
                        (*ctx).arg,
                        t.as_ptr().cast::<c_char>(),
                        t.len() as i32,
                        info,
                        &mut keep,
                        &mut eb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(SiftError::from_err_buf(st, &eb));
                    }
                    Ok(keep)
                },
            )?;
            Ok(())
        });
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
    unsafe { sift_matcher_skip((*arg.cast::<FallbackCtx>()).m, term, len, next, nextlen) }
}
unsafe extern "C" fn fallback_visit_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    let fc = arg.cast::<FallbackCtx>();
    unsafe {
        if let Some(f) = (*fc).visit {
            f((*fc).arg, term, len, info)
        } else {
            false
        }
    }
}
pub(crate) unsafe fn sift_dict_scan_matcher(
    d: *mut CSiftDict,
    m: *mut CSiftTermMatcher,
    visit: SiftDictVisitFn,
    arg: *mut c_void,
) {
    unsafe {
        let (mut fst_off, mut fst_len, mut nblocks) = (0u64, 0u64, 0u64);
        sift_rs_dr_fst_meta(&*(*d).rs, &mut fst_off, &mut fst_len, &mut nblocks);
        if fst_len > 0 && nblocks > 0 {
            let mut ctx = FstScanCtx {
                d,
                m,
                visit,
                arg,
                err_st: SiftStatus::Ok,
                eb: SiftErrBuf::default(),
            };
            if (*d).fst.is_null() {
                (*d).fst = sift_fst_open_stream((*d).sr.cast(), fst_off, fst_len, (*d).mcxt);
            }
            let handled = sift_fst_scan_blocks(
                (*d).fst,
                (*m).leaf,
                sift_rs_tm_field(&*(*m).rs),
                Some(fst_visit_block_cb),
                (&raw mut ctx).cast(),
            );
            if ctx.err_st != SiftStatus::Ok {
                check_r3(ctx.err_st, &ctx.eb);
            }
            if handled {
                pg_dict_stat(3, 1);
                return;
            }
        }
        let (mut lo, mut hi) = (ptr::null(), ptr::null());
        let mut lolen: c_int = 0;
        let mut hilen: c_int = 0;
        let mut fc = FallbackCtx { m, visit, arg };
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
