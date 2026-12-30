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
use crate::host::{
    alloc_typed, pg_mcxt_current, pg_pfree, raise_sift_err, rs_register_drop, unwrap_or_raise,
};
use crate::query_api::{sift_query_leaf_dead_prefix, sift_query_leaf_match};
use crate::seg_abi::{CSiftSegHeaderData, CSiftStreamReader};
use crate::{SiftQNode, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub(crate) unsafe fn dict_open(
    sr: *mut CSiftStreamReader,
    hdr: *const CSiftSegHeaderData,
    fmt64: bool,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*mut CSiftDict, SiftError> {
    unsafe {
        let d_ptr = alloc_typed::<CSiftDict>(mcxt, 1, true, false)?;
        let d = &mut *d_ptr;
        let hdr = &*hdr;
        d.sr = sr;
        d.mcxt = mcxt;
        let dict = &hdr.sections[SIFT_SEC_DICT];
        let idx = &hdr.sections[SIFT_SEC_DICTIDX];
        let stream_end = u64::from((&*sr).npages) * (SIFT_PAGE_PAYLOAD as u64);
        let mut host = StreamDictHost(sr);
        d.rs = sift_rs_dr_open(
            &mut host,
            dict.off,
            dict.len,
            idx.off,
            idx.len,
            hdr.dictroot_off,
            hdr.dictroot_n,
            hdr.nterms,
            fmt64,
            stream_end,
        )?;
        rs_register_drop(mcxt, d.rs.cast(), dr_drop_void);
        Ok(d_ptr)
    }
}
pub(crate) unsafe fn sift_dict_set_fmt11(d: &CSiftDict) {
    unsafe { sift_rs_dr_set_fmt11(&mut *d.rs) };
}
pub(crate) unsafe fn sift_dict_track_slots(d: &CSiftDict) {
    unsafe { sift_rs_dr_track_slots(&mut *d.rs) };
}
pub(crate) unsafe fn dict_lookup(
    d: *mut CSiftDict,
    term: *const c_char,
    len: c_int,
    info: *mut SiftTermInfo,
) -> Result<bool, SiftError> {
    let mut found = false;
    unsafe {
        let d = &*d;
        let mut host = StreamDictHost(d.sr);
        sift_rs_dr_lookup(&mut *d.rs, &mut host, term, len, info, &mut found)?;
    }
    Ok(found)
}
pub(crate) unsafe fn dict_iter_open(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<*mut CSiftDictIter, SiftError> {
    unsafe {
        let it_ptr = alloc_typed::<CSiftDictIter>(mcxt, 1, true, false)?;
        let it = &mut *it_ptr;
        let d_ref = &*d;
        let mut host = StreamDictHost(d_ref.sr);
        it.rs = sift_rs_di_open(&mut *d_ref.rs, &mut host, lo, lolen)?;
        it.d = d;
        it.drop_handle = rs_register_drop_handle(mcxt, it.rs.cast(), di_drop_void);
        Ok(it_ptr)
    }
}
pub unsafe fn sift_dict_iter(
    d: *mut CSiftDict,
    lo: *const c_char,
    lolen: c_int,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftDictIter {
    unwrap_or_raise(unsafe { dict_iter_open(d, lo, lolen, mcxt) })
}
pub(crate) unsafe fn sift_dict_iter_close(it: *mut CSiftDictIter) {
    unsafe {
        rs_drop_handle_now((&*it).drop_handle);
        pg_pfree(it);
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dict_iter_next_skipping(
    it: *mut CSiftDictIter,
    hi: *const c_char,
    hilen: c_int,
    skip: SiftDictSkipFn,
    arg: *mut c_void,
    term: *mut *const c_char,
    len: *mut c_int,
    info: *mut SiftTermInfo,
) -> Result<bool, SiftError> {
    let mut has = false;
    // SAFETY: `it` and `it.d` are valid open handles.
    unsafe {
        let it = &*it;
        let d = &*it.d;
        let mut host = StreamDictHost(d.sr);
        let skip_cb = skip.map(|_| {
            move |t: &[u8]| -> Result<Option<Vec<u8>>, SiftError> {
                let mut next_p = ptr::null();
                let mut next_len: c_int = 0;
                let did_skip = sift_bm25_host_dict_skip_try(
                    skip,
                    arg,
                    t.as_ptr().cast::<c_char>(),
                    t.len() as i32,
                    &mut next_p,
                    &mut next_len,
                )?;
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
            &mut *it.rs,
            &mut *d.rs,
            &mut host,
            hi,
            hilen,
            skip_cb,
            term,
            len,
            info,
            &mut has,
        )?;
    }
    Ok(has)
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
    unwrap_or_raise(unsafe { dict_iter_next_skipping(it, hi, hilen, skip, arg, term, len, info) })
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
        let it = unwrap_or_raise(dict_iter_open(d, lo, lolen, pg_mcxt_current()));
        let mut term = ptr::null();
        let mut len: c_int = 0;
        let mut info = SiftTermInfo::default();
        let res = (|| -> Result<(), SiftError> {
            while dict_iter_next_skipping(
                it,
                hi,
                hilen,
                skip,
                arg,
                &mut term,
                &mut len,
                &raw mut info,
            )? {
                if !sift_bm25_host_dict_visit_try(visit, arg, term, len, &raw const info)? {
                    break;
                }
            }
            Ok(())
        })();
        sift_dict_iter_close(it);
        unwrap_or_raise(res);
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
        let d = &*d;
        let mut host = StreamDictHost(d.sr);
        crate::query_api::checked_result(|| {
            sift_rs_dr_samples(&mut *d.rs, &mut host, max_samples, |t, post, cnt| {
                sift_bm25_host_dict_sample_try(
                    sample,
                    arg,
                    t.as_ptr().cast::<c_char>(),
                    t.len() as i32,
                    post,
                    cnt,
                )
            })
        })
    };
}
/* ---- Term Matcher & FST Scan ---- */
pub(crate) unsafe fn matcher_create(
    leaf: *const SiftQNode,
) -> Result<*mut CSiftTermMatcher, SiftError> {
    unsafe {
        let m_ptr = alloc_typed::<CSiftTermMatcher>(pg_mcxt_current(), 1, true, false)?;
        let m = &mut *m_ptr;
        let leaf_ref = &*leaf;
        let (mut raw_pfx, mut owned_pfx, mut raw_len) = (ptr::null(), ptr::null_mut(), 0 as c_int);
        m.leaf = leaf;
        let kind = leaf_ref.kind;
        if kind == SQ_FUZZY || kind == SQ_REGEX {
            (raw_pfx, owned_pfx, raw_len) =
                sift_bm25_host_matcher_raw_pfx(kind, leaf_ref.text, leaf_ref.textlen, leaf_ref.re)?;
        }
        let res = sift_rs_tm_new(
            kind as i32,
            leaf_ref.text,
            leaf_ref.textlen,
            leaf_ref.field,
            raw_pfx,
            raw_len,
            &mut m.rs,
        );
        if !owned_pfx.is_null() {
            pg_pfree(owned_pfx);
        }
        res?;
        rs_register_drop(pg_mcxt_current(), m.rs.cast(), tm_drop_void);
        Ok(m_ptr)
    }
}
pub(crate) unsafe fn sift_matcher_bounds(
    m: *const CSiftTermMatcher,
    lo: *mut *const c_char,
    lolen: *mut c_int,
    hi: *mut *const c_char,
    hilen: *mut c_int,
) {
    unsafe { sift_rs_tm_bounds((&*m).rs, lo, lolen, hi, hilen) };
}
pub(crate) unsafe fn sift_matcher_skips(m: *const CSiftTermMatcher) -> bool {
    unsafe { sift_rs_tm_skips(&*(&*m).rs) }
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
        let m = &*m;
        if !sift_rs_tm_strip(&*m.rs, term, len, &mut stripped, &mut slen) {
            return false;
        }
        let dead = sift_query_leaf_dead_prefix(m.leaf, stripped, slen);
        sift_rs_tm_finish_skip(m.rs, term, len, dead, next, nextlen)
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
        let m = &*m;
        sift_rs_tm_strip(&*m.rs, term, len, &mut stripped, &mut slen)
            && sift_query_leaf_match(m.leaf, stripped, slen)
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
    err: Option<SiftError>,
}
unsafe extern "C" fn fst_visit_block_cb(arg: *mut c_void, block_id: u64) -> bool {
    // SAFETY: `ctx` points to `FstScanCtx` owned by `sift_dict_scan_matcher`.
    unsafe {
        let ctx = &mut *arg.cast::<FstScanCtx>();
        let d = &*ctx.d;
        let m = &*ctx.m;
        let visit = ctx.visit;
        let visit_arg = ctx.arg;
        let mut host = StreamDictHost(d.sr);
        match sift_rs_dr_visit_block(
            &*d.rs,
            &mut host,
            block_id,
            |t| {
                let mut stripped = ptr::null();
                let mut slen: c_int = 0;
                if !sift_rs_tm_strip(
                    &*m.rs,
                    t.as_ptr().cast::<c_char>(),
                    t.len() as i32,
                    &mut stripped,
                    &mut slen,
                ) {
                    return Ok(false);
                }
                let (mut ok, mut eb) = (false, SiftErrBuf::default());
                let st = crate::query_match::sift_rs_query_leaf_match(
                    m.leaf,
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
                sift_bm25_host_dict_visit_try(
                    visit,
                    visit_arg,
                    t.as_ptr().cast::<c_char>(),
                    t.len() as i32,
                    info,
                )
            },
        ) {
            Ok(cont) => cont,
            Err(e) => {
                ctx.err = Some(e);
                false
            }
        }
    }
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
    unsafe { sift_matcher_skip((&*arg.cast::<FallbackCtx>()).m, term, len, next, nextlen) }
}
unsafe extern "C" fn fallback_visit_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> bool {
    unsafe {
        let fc = &*arg.cast::<FallbackCtx>();
        if let Some(f) = fc.visit {
            f(fc.arg, term, len, info)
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
        sift_rs_dr_fst_meta(&*(&*d).rs, &mut fst_off, &mut fst_len, &mut nblocks);
        if fst_len > 0 && nblocks > 0 {
            let mut ctx = FstScanCtx {
                d,
                m,
                visit,
                arg,
                err: None,
            };
            let d_fst = {
                let dm = &mut *d;
                if dm.fst.is_null() {
                    dm.fst = sift_fst_open_stream(dm.sr.cast(), fst_off, fst_len, dm.mcxt);
                }
                dm.fst
            };
            let m_ref = &*m;
            let handled = sift_fst_scan_blocks(
                d_fst,
                m_ref.leaf,
                sift_rs_tm_field(&*m_ref.rs),
                Some(fst_visit_block_cb),
                (&raw mut ctx).cast(),
            );
            if let Some(e) = ctx.err {
                raise_sift_err(e);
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
