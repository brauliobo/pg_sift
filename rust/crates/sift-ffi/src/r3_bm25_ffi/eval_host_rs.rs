//! Direct Rust-to-Rust BM25 calls replacing the former `eval_host.c` C bounces.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::analyze_api::sift_term_encode_field;
use crate::bm25_engine::query_api::{sift_query_analyze, sift_query_parse, sift_query_parse_any};
use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::bitmap_api::{
    sift_cur_and, sift_cur_andnot, sift_cur_or, sift_cur_or_heap, sift_seek_eq,
};
use crate::flip1_bm25::dict_api::CSiftTermMatcher;
use crate::flip1_bm25::dict_read_api::{
    dict_iter_next_skipping_status, matcher_create_status, sift_dict_iter_close,
    sift_dict_scan_matcher, sift_matcher_bounds, sift_matcher_match, sift_matcher_skip,
    sift_matcher_skips,
};
use crate::flip1_bm25::fielddl_api::sift_seg_field_avgdl_ref;
use crate::flip1_bm25::livebounds_api::seg_post_open_local;
use crate::flip1_bm25::phrase_api::{
    doc_pass, phrase_cursor, phrases_hold, posctx_create, posctx_group,
};
use crate::flip1_bm25::posting_api::{
    CSiftPostingCursor, sift_post_blob_cached, sift_post_blob_range, sift_post_cursor,
    sift_post_open, sift_post_open_blob,
};
use crate::flip1_bm25::posting_tf_api::sift_post_bounds;
use crate::flip1_bm25::postw_api::{
    postw_add_status, postw_end_term_mem_status, sift_postw_begin, sift_postw_field,
};
use crate::flip1_bm25::wmemo_prefix_api::{
    prefix_union_status, sift_prefix_cache_has, sift_wide_memo_check, sift_wide_memo_hint,
    sift_wide_memo_store, sift_wide_memo_warm,
};
use crate::flip1_bm25::{SIFT_OR_HEAP_MIN, SiftCur, SiftTermInfo};
use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CIterCurs, CSegCurs, CSiftIndexState, CSiftPlan, CSiftQNode, CSiftQuery, EN_AND,
    r3_eval_cs_append,
};
use crate::r3_bm25_ffi::eval_api::{bind_field_params, bind_field_totals_rs, sift_leaf_ub_weight};
use crate::r3_bm25_ffi::host::{
    DictVisitU8Wrap, dict_visit_u8_tramp, host_alloc_cur_pair, r3_host_alloc, r3_host_mcxt_create,
    r3_host_mcxt_current, r3_host_mcxt_delete, set_err,
};
use crate::r3_bm25_ffi::seg_abi::{CSiftScoreRef, CSiftSegment, r3_seg_sr_release};

const SIFT_CUR_BUF: usize = 32768;
const SIFT_SIMD_ALIGN: usize = 64;

use crate::r3_bm25_ffi::host_ops::eval_ops::r3_eval_state_open_dir_raw;
use crate::r3_bm25_ffi::host_ops::r3_pos_text_slice;

#[inline]
pub(crate) unsafe fn r3_eval_state_open_dir(
    index: *mut c_void,
    mcxt: *mut c_void,
    dir: *const c_void,
    out: *mut *mut CSiftIndexState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: opens index state via host dir/options helper.
    unsafe { r3_eval_state_open_dir_raw(index, mcxt, dir, out, err) }
}

#[inline]
pub(crate) unsafe fn r3_eval_state_query(
    st: *mut CSiftIndexState,
    q: *const c_char,
    len: c_int,
    out: *mut *mut CSiftQuery,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: parses and analyzes query directly in Rust.
    unsafe {
        let parsed = sift_query_parse(q, len);
        *out = sift_query_analyze(parsed, (*st).analyzer.cast()).cast();
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_state_query_any(
    st: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
    out: *mut *mut CSiftQuery,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: extracts text slices and parses/analyzes ANY-query directly in Rust.
    unsafe {
        let cnt = n.max(0) as usize;
        let mut s_raw: *mut c_void = ptr::null_mut();
        let mut l_raw: *mut c_void = ptr::null_mut();
        let st1 = r3_host_alloc(
            r3_host_mcxt_current(),
            cnt.max(1) * size_of::<*const c_char>(),
            false,
            false,
            &mut s_raw,
            err,
        );
        if st1 != SiftStatus::Ok {
            return st1;
        }
        let st2 = r3_host_alloc(
            r3_host_mcxt_current(),
            cnt.max(1) * size_of::<c_int>(),
            false,
            false,
            &mut l_raw,
            err,
        );
        if st2 != SiftStatus::Ok {
            crate::r3_bm25_ffi::host::r3_host_pfree(s_raw);
            return st2;
        }
        let srcs = s_raw.cast::<*const c_char>();
        let lens = l_raw.cast::<c_int>();
        for i in 0..cnt {
            r3_pos_text_slice(*texts.add(i), srcs.add(i), lens.add(i));
        }
        let parsed = sift_query_parse_any(srcs, lens, n);
        crate::r3_bm25_ffi::host::r3_host_pfree(s_raw);
        crate::r3_bm25_ffi::host::r3_host_pfree(l_raw);
        *out = sift_query_analyze(parsed, (*st).analyzer.cast()).cast();
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_term_encode_field(
    dst: *mut u8,
    field: u8,
    text: *const u8,
    len: c_int,
) -> c_int {
    // SAFETY: direct Rust call.
    unsafe { sift_term_encode_field(dst.cast(), c_int::from(field), text.cast(), len) }
}

#[inline]
pub(crate) unsafe fn r3_eval_matcher_create(
    node: *const CSiftQNode,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m: *mut CSiftTermMatcher = ptr::null_mut();
    // SAFETY: direct Rust call.
    let st = unsafe { matcher_create_status(node.cast(), &mut m, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is valid.
        unsafe { *out = m.cast() };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_eval_matcher_match(
    m: *mut c_void,
    term: *const u8,
    len: c_int,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = sift_matcher_match(m.cast(), term.cast(), len) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_matcher_bounds(
    m: *mut c_void,
    lo: *mut *const u8,
    lolen: *mut c_int,
    hi: *mut *const u8,
    hilen: *mut c_int,
) {
    // SAFETY: direct Rust call.
    unsafe { sift_matcher_bounds(m.cast(), lo.cast(), lolen, hi.cast(), hilen) };
}

#[inline]
pub(crate) unsafe fn r3_eval_matcher_skips(m: *mut c_void) -> bool {
    // SAFETY: direct Rust call.
    unsafe { sift_matcher_skips(m.cast()) }
}

#[inline]
pub(crate) unsafe fn r3_eval_dict_scan_matcher(
    dict: *mut c_void,
    m: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo) -> bool,
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wrap = DictVisitU8Wrap { cb, arg };
    // SAFETY: direct Rust call.
    unsafe {
        sift_dict_scan_matcher(
            dict.cast(),
            m.cast(),
            Some(dict_visit_u8_tramp),
            (&raw mut wrap).cast(),
        )
    };
    SiftStatus::Ok
}

unsafe extern "C" fn matcher_skip_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    next: *mut *const c_char,
    nextlen: *mut c_int,
) -> bool {
    // SAFETY: `arg` is a valid `CSiftTermMatcher`.
    unsafe { sift_matcher_skip(arg.cast(), term, len, next, nextlen) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_dict_iter_next_skipping(
    it: *mut c_void,
    hi: *const u8,
    hilen: c_int,
    matcher: *mut c_void,
    term: *mut *const u8,
    len: *mut c_int,
    info: *mut SiftTermInfo,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let skip = if !matcher.is_null() {
        Some(matcher_skip_cb as _)
    } else {
        None
    };
    // SAFETY: direct Rust call.
    unsafe {
        dict_iter_next_skipping_status(
            it.cast(),
            hi.cast(),
            hilen,
            skip,
            matcher,
            term.cast(),
            len,
            info,
            out_ok,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_dict_iter_close(it: *mut c_void) {
    // SAFETY: direct Rust call.
    unsafe { sift_dict_iter_close(it.cast()) };
}

#[inline]
pub(crate) unsafe fn r3_eval_postw_mem_begin(
    rf: *const CSiftScoreRef,
    cx: *mut c_void,
    field: c_int,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe {
        let w = sift_postw_begin(ptr::null_mut(), rf.cast(), cx);
        sift_postw_field(w, field);
        *out = w.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_postw_mem_add(
    w: *mut c_void,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { postw_add_status(w.cast(), keys, tf, dl, n, ptr::null(), ptr::null(), err) }
}

#[inline]
pub(crate) unsafe fn r3_eval_postw_mem_end(
    w: *mut c_void,
    info: *mut SiftTermInfo,
    mcxt: *mut c_void,
    out_blob: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { postw_end_term_mem_status(w.cast(), info, mcxt, out_blob, err) }
}

#[inline]
pub(crate) unsafe fn r3_eval_post_open_blob_or_seg(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
    cx: *mut c_void,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe {
        let pc = if !blob.is_null() {
            sift_post_open_blob(info, blob, cx)
        } else {
            sift_post_open(&raw mut (*seg).sr, info, cx)
        };
        *out = pc.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_post_bounds_span(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
    out_has: *mut bool,
    out_lo: *mut u32,
    out_hi: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tcxt: *mut c_void = ptr::null_mut();
    // SAFETY: creates temporary context, opens posting cursor, reads first/last SB gid.
    unsafe {
        let st = r3_host_mcxt_create(
            r3_host_mcxt_current(),
            c"sift conj sb".as_ptr(),
            false,
            &mut tcxt,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let pc = if !blob.is_null() {
            sift_post_open_blob(info, blob, tcxt)
        } else {
            seg_post_open_local(seg, info, tcxt)
        };
        let mut ngb: c_int = 0;
        let gb = sift_post_bounds(pc, &mut ngb);
        *out_has = !gb.is_null();
        if !gb.is_null() {
            if ngb == 0 {
                *out_lo = 1;
                *out_hi = 0;
            } else {
                *out_lo = (*gb).gid;
                *out_hi = (*gb.add((ngb - 1) as usize)).gid;
            }
        }
        r3_host_mcxt_delete(tcxt);
        r3_seg_sr_release(&raw mut (*seg).sr);
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_post_blob_range_uncached(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    // SAFETY: direct Rust call.
    unsafe {
        sift_post_blob_range(info, off, len) && !sift_post_blob_cached(&raw const (*seg).sr, info)
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_prefix_union(
    seg: *mut CSiftSegment,
    m: *mut c_void,
    key: *const c_char,
    keylen: c_int,
    rf: *const CSiftScoreRef,
    scoring: bool,
    min_bound: c_int,
    sb_lo: u32,
    sb_hi: u32,
    mcxt: *mut c_void,
    info: *mut SiftTermInfo,
    left_out: *mut u8,
    pinned: *mut bool,
    out_blob: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe {
        prefix_union_status(
            seg,
            m.cast(),
            key,
            keylen,
            rf,
            scoring,
            min_bound,
            sb_lo,
            sb_hi,
            mcxt,
            info,
            left_out,
            pinned,
            out_blob,
            err,
        )
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_prefix_cache_has(
    seg: *const CSiftSegment,
    key: *const c_char,
    keylen: c_int,
    scoring: bool,
    min_bound: c_int,
    sb_lo: u32,
    sb_hi: u32,
    lim: c_int,
) -> bool {
    // SAFETY: direct Rust call.
    unsafe { sift_prefix_cache_has(seg, key, keylen, scoring, min_bound, sb_lo, sb_hi, lim) }
}

#[inline]
pub(crate) unsafe fn r3_eval_wide_memo_check(
    p: *const CSiftPlan,
    key: *const c_char,
    keylen: c_int,
    lim: c_int,
) -> bool {
    // SAFETY: direct Rust call.
    unsafe { sift_wide_memo_check(p, key, keylen, lim) }
}

#[inline]
pub(crate) unsafe fn r3_eval_wide_memo_warm(
    p: *const CSiftPlan,
    l: *mut CEvalLeaf,
    df_blend: *mut f64,
) -> bool {
    // SAFETY: direct Rust call.
    unsafe { sift_wide_memo_warm(p.cast_mut(), l, df_blend) }
}

#[inline]
pub(crate) unsafe fn r3_eval_wide_memo_store(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    df_blend: f64,
    all_mb: *const u8,
    nterms: u64,
) {
    // SAFETY: direct Rust call.
    unsafe { sift_wide_memo_store(p, l, df_blend, all_mb, nterms) };
}

#[inline]
pub(crate) unsafe fn r3_eval_wide_memo_hint(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    k: i64,
    theta: f32,
) {
    // SAFETY: direct Rust call.
    unsafe { sift_wide_memo_hint(p, l, k, theta) };
}

#[inline]
pub(crate) unsafe fn r3_eval_seg_field_avgdl_ref(
    seg: *mut CSiftSegment,
    field: c_int,
    out: *mut f32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = sift_seg_field_avgdl_ref(seg, field) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_leaf_ub_weight(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    s: c_int,
    w: f32,
    out: *mut f32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = sift_leaf_ub_weight(p, l, s, w) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_bind_field_totals(
    p: *mut CSiftPlan,
    shared: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { bind_field_totals_rs(p, shared, err) }
}

#[inline]
pub(crate) unsafe fn r3_eval_bind_field_params(p: *mut CSiftPlan, k1: f32, b: f32) {
    // SAFETY: direct Rust call.
    unsafe { bind_field_params(p, k1, b) };
}

#[inline]
pub(crate) unsafe fn r3_eval_op_cursor(
    cs: *mut CSegCurs,
    cx: *mut c_void,
    kind: c_int,
    kids: *mut *mut c_void,
    k: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: constructs AND/OR cursor in `cx` and appends to `cs->ops`.
    unsafe {
        if k == 1 {
            *out = *kids;
            return SiftStatus::Ok;
        }
        let (c, buf) = match host_alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN, err)
        {
            Ok(v) => v,
            Err(st) => return st,
        };
        if kind == EN_AND {
            sift_cur_and(c, kids.cast(), k, buf.cast());
        } else {
            sift_cur_or(c, kids.cast(), k, buf.cast());
            if k > SIFT_OR_HEAP_MIN {
                let mut hraw: *mut c_void = ptr::null_mut();
                let st3 = r3_host_alloc(
                    cx,
                    (k as usize) * size_of::<*mut SiftCur>(),
                    false,
                    false,
                    &mut hraw,
                    err,
                );
                if st3 != SiftStatus::Ok {
                    return st3;
                }
                sift_cur_or_heap(c, hraw.cast());
            }
        }
        if !cs.is_null() {
            let st4 = r3_eval_cs_append(&raw mut (*cs).ops, c.cast(), cx, err);
            if st4 != SiftStatus::Ok {
                return st4;
            }
        }
        *out = c.cast();
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_andnot_cursor(
    cs: *mut CSegCurs,
    cx: *mut c_void,
    keep: *mut c_void,
    drop_c: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: constructs AND-NOT cursor in `cx` and appends to `cs->ops`.
    unsafe {
        let mut kraw: *mut c_void = ptr::null_mut();
        let st1 = r3_host_alloc(
            cx,
            2 * size_of::<*mut SiftCur>(),
            false,
            false,
            &mut kraw,
            err,
        );
        if st1 != SiftStatus::Ok {
            return st1;
        }
        let (an, buf) = match host_alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN, err)
        {
            Ok(v) => v,
            Err(st) => return st,
        };
        let kid = kraw.cast::<*mut SiftCur>();
        *kid = keep.cast();
        *kid.add(1) = drop_c.cast();
        sift_cur_andnot(an, kid, buf.cast());
        if !cs.is_null() {
            let st4 = r3_eval_cs_append(&raw mut (*cs).ops, an.cast(), cx, err);
            if st4 != SiftStatus::Ok {
                return st4;
            }
        }
        *out = an.cast();
    }
    SiftStatus::Ok
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_phrase_cursor(
    p: *mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut c_void,
    ic: *const CIterCurs,
    cx: *mut c_void,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = phrase_cursor(p, s, ph, kid.cast(), ic, cx).cast() };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_posctx_create(
    p: *mut CSiftPlan,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = posctx_create(p).cast() };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_posctx_bind_leaf(
    pos: *mut c_void,
    leaf: c_int,
    pc: *mut c_void,
    gid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: validates cursor position and binds leaf group.
    unsafe {
        let c = sift_post_cursor(pc.cast::<CSiftPostingCursor>());
        if (*c).state != 1 || (*c).g.gid != gid {
            let msg = format!("sift: a phrase term is not positioned at superblock {gid}");
            return set_err(err, SiftStatus::ErrInvariant, &msg);
        }
        posctx_group(pos.cast(), leaf, pc, &raw const (*c).g);
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_phrases_hold(
    pos: *mut c_void,
    s: c_int,
    page: c_int,
    off: c_int,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = phrases_hold(pos.cast(), s, page, off) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_cur_seek_eq(
    c: *mut c_void,
    gid: u32,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = sift_seek_eq(c.cast(), gid) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_doc_pass(
    plan: *mut CSiftPlan,
    doc: *mut c_void,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = doc_pass(plan, doc, ptr::null_mut()) };
    SiftStatus::Ok
}
