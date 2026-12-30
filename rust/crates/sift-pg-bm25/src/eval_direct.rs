use crate::analyze_api::sift_term_encode_field;
use crate::bitmap_api::{
    sift_cur_and, sift_cur_andnot, sift_cur_or, sift_cur_or_heap, sift_seek_eq,
};
use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::dict_read_api::{
    dict_iter_next_skipping, matcher_create, sift_dict_scan_matcher, sift_matcher_match,
    sift_matcher_skip,
};
use crate::dispatch::pos_text_slice;
use crate::eval_abi::{
    CEvalLeaf, CIterCurs, CSegCurs, CSiftIndexState, CSiftPlan, CSiftQNode, CSiftQuery, EN_AND,
    eval_cs_append,
};
use crate::eval_api::sift_leaf_ub_weight;
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::{
    DictVisitU8Wrap, alloc_cur_pair, alloc_typed, dict_visit_u8_tramp, mcxt_create,
    pg_mcxt_current, pg_mcxt_delete, pg_pfree, res_to_status, set_err,
};
use crate::livebounds_api::seg_post_open_local;
use crate::phrase_api::{doc_pass, phrase_cursor, phrases_hold, posctx_create, posctx_group};
use crate::posting_api::{
    CSiftPostingCursor, sift_post_blob_cached, sift_post_blob_range, sift_post_cursor,
    sift_post_open, sift_post_open_blob,
};
use crate::posting_tf_api::sift_post_bounds;
use crate::postw_api::{postw_add, sift_postw_begin, sift_postw_field};
use crate::query_api::{sift_query_analyze, sift_query_parse, sift_query_parse_any};
use crate::seg_abi::{CSiftScoreRef, CSiftSegment, seg_sr_release};
use crate::{SIFT_OR_HEAP_MIN, SiftCur, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25::simd::SiftGrp;
#[inline]
pub(crate) unsafe fn eval_state_query(
    st: *mut CSiftIndexState,
    q: *const c_char,
    len: c_int,
) -> *mut CSiftQuery {
    unsafe {
        let parsed = sift_query_parse(q, len);
        sift_query_analyze(parsed, (&*st).analyzer.cast()).cast()
    }
}
pub(crate) unsafe fn eval_state_query_any(
    st: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
    out: &mut *mut CSiftQuery,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), sift_host::SiftError> {
                let cnt = n.max(0) as usize;
                let srcs =
                    alloc_typed::<*const c_char>(pg_mcxt_current(), cnt.max(1), false, false)?;
                let lens = match alloc_typed::<c_int>(pg_mcxt_current(), cnt.max(1), false, false) {
                    Ok(p) => p,
                    Err(e) => {
                        pg_pfree(srcs);
                        return Err(e);
                    }
                };
                let srcs_sl = opt_slice_mut(srcs, cnt);
                let lens_sl = opt_slice_mut(lens, cnt);
                for ((&txt, s_slot), l_slot) in opt_slice(texts, cnt)
                    .iter()
                    .zip(srcs_sl.iter_mut())
                    .zip(lens_sl.iter_mut())
                {
                    pos_text_slice(txt.cast(), s_slot, l_slot);
                }
                let parsed = sift_query_parse_any(srcs, lens, n);
                pg_pfree(srcs);
                pg_pfree(lens);
                *out = sift_query_analyze(parsed, (&*st).analyzer.cast()).cast();
                Ok(())
            })(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn eval_term_encode_field(
    dst: *mut u8,
    field: u8,
    text: *const u8,
    len: c_int,
) -> c_int {
    unsafe { sift_term_encode_field(dst.cast(), c_int::from(field), text.cast(), len) }
}
#[inline]
pub(crate) unsafe fn eval_matcher_create(
    node: *const CSiftQNode,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match matcher_create(node.cast()) {
            Ok(m) => {
                *out = m.cast();
                SiftStatus::Ok
            }
            Err(e) => sift_pg_base::guard::write_error(err, &e),
        }
    }
}
#[inline]
pub(crate) unsafe fn eval_matcher_match(m: *mut c_void, term: *const u8, len: c_int) -> bool {
    unsafe { sift_matcher_match(m.cast(), term.cast(), len) }
}
#[inline]
pub(crate) unsafe fn eval_dict_scan_matcher(
    dict: *mut c_void,
    m: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo) -> bool,
    arg: *mut c_void,
) {
    let mut wrap = DictVisitU8Wrap { cb, arg };
    unsafe {
        sift_dict_scan_matcher(
            dict.cast(),
            m.cast(),
            Some(dict_visit_u8_tramp),
            (&raw mut wrap).cast(),
        )
    };
}
unsafe extern "C" fn matcher_skip_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    next: *mut *const c_char,
    nextlen: *mut c_int,
) -> bool {
    unsafe { sift_matcher_skip(arg.cast(), term, len, next, nextlen) }
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn eval_dict_iter_next_skipping(
    it: *mut c_void,
    hi: *const u8,
    hilen: c_int,
    matcher: *mut c_void,
    term: *mut *const u8,
    len: *mut c_int,
    info: *mut SiftTermInfo,
    out_ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let skip = if !matcher.is_null() {
        Some(matcher_skip_cb as _)
    } else {
        None
    };
    unsafe {
        match dict_iter_next_skipping(
            it.cast(),
            hi.cast(),
            hilen,
            skip,
            matcher,
            term.cast(),
            len,
            info,
        ) {
            Ok(v) => {
                *out_ok = v;
                SiftStatus::Ok
            }
            Err(e) => sift_pg_base::guard::write_error(err, &e),
        }
    }
}
#[inline]
pub(crate) unsafe fn eval_postw_mem_begin(
    rf: *const CSiftScoreRef,
    cx: *mut HostMemCtx,
    field: c_int,
) -> *mut c_void {
    unsafe {
        let w = sift_postw_begin(ptr::null_mut(), rf, cx);
        sift_postw_field(w, field);
        w.cast()
    }
}
#[inline]
pub(crate) unsafe fn eval_postw_mem_add(
    w: *mut c_void,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::host::res_to_status(
            postw_add(w.cast(), keys, tf, dl, n, ptr::null(), ptr::null()),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn eval_post_open_blob_or_seg(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        let pc = if !blob.is_null() {
            sift_post_open_blob(info, blob, cx)
        } else {
            sift_post_open(&raw mut (&mut *seg).sr, info, cx)
        };
        pc.cast()
    }
}
pub(crate) unsafe fn eval_post_bounds_span(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
    out_has: *mut bool,
    out_lo: *mut u32,
    out_hi: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), sift_host::SiftError> {
                let tcxt = mcxt_create(pg_mcxt_current(), c"sift conj sb", false)?;
                let pc = if !blob.is_null() {
                    sift_post_open_blob(info, blob, tcxt)
                } else {
                    seg_post_open_local(seg, info, tcxt)
                };
                let mut ngb: c_int = 0;
                let gb = sift_post_bounds(pc, &mut ngb);
                *out_has = !gb.is_null();
                if !gb.is_null() {
                    let gbs = opt_slice(gb, ngb.max(0) as usize);
                    if gbs.is_empty() {
                        *out_lo = 1;
                        *out_hi = 0;
                    } else {
                        *out_lo = gbs[0].gid;
                        *out_hi = gbs[gbs.len() - 1].gid;
                    }
                }
                pg_mcxt_delete(tcxt);
                seg_sr_release(&raw mut (&mut *seg).sr);
                Ok(())
            })(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn eval_post_blob_range_uncached(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    unsafe {
        sift_post_blob_range(info, off, len) && !sift_post_blob_cached(&raw const (&*seg).sr, info)
    }
}
#[inline]
pub(crate) unsafe fn eval_seg_field_avgdl_ref(seg: *mut CSiftSegment, field: c_int) -> f32 {
    unsafe { sift_seg_field_avgdl_ref(seg, field) }
}
#[inline]
pub(crate) unsafe fn eval_leaf_ub_weight(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    s: c_int,
    w: f32,
) -> f32 {
    unsafe { sift_leaf_ub_weight(p, l, s, w) }
}
unsafe fn finish_op_cursor(
    cs: *mut CSegCurs,
    cx: *mut HostMemCtx,
    c: *mut SiftCur,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    if !cs.is_null() {
        unsafe { eval_cs_append(&raw mut (&mut *cs).ops, c.cast(), cx)? };
    }
    unsafe { *out = c.cast() };
    Ok(())
}
pub(crate) unsafe fn eval_op_cursor(
    cs: *mut CSegCurs,
    cx: *mut HostMemCtx,
    kind: c_int,
    kids: *mut *mut c_void,
    k: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if k == 1 {
            *out = *kids;
            return SiftStatus::Ok;
        }
        res_to_status(
            (|| -> Result<(), sift_host::SiftError> {
                let (c, buf) = alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN)?;
                if kind == EN_AND {
                    sift_cur_and(c, kids.cast(), k, buf);
                } else {
                    sift_cur_or(c, kids.cast(), k, buf);
                    if k > SIFT_OR_HEAP_MIN {
                        let hraw = alloc_typed::<*mut SiftCur>(cx, k as usize, false, false)?;
                        sift_cur_or_heap(c, hraw);
                    }
                }
                finish_op_cursor(cs, cx, c, out)
            })(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn eval_andnot_cursor(
    cs: *mut CSegCurs,
    cx: *mut HostMemCtx,
    keep: *mut c_void,
    drop_c: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), sift_host::SiftError> {
                let kid = alloc_typed::<*mut SiftCur>(cx, 2, false, false)?;
                let (an, buf) = alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN)?;
                let kid_sl = opt_slice_mut(kid, 2);
                kid_sl[0] = keep.cast();
                kid_sl[1] = drop_c.cast();
                sift_cur_andnot(an, kid, buf);
                finish_op_cursor(cs, cx, an, out)
            })(),
            err,
        )
    }
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn eval_phrase_cursor(
    p: *mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut c_void,
    ic: *const CIterCurs,
    cx: *mut HostMemCtx,
) -> *mut c_void {
    unsafe { phrase_cursor(p, s, ph, kid.cast(), ic, cx).cast() }
}
#[inline]
pub(crate) unsafe fn eval_posctx_create(p: *mut CSiftPlan) -> *mut c_void {
    unsafe { posctx_create(p).cast() }
}
#[inline]
pub(crate) unsafe fn eval_posctx_bind_leaf(
    pos: *mut c_void,
    leaf: c_int,
    pc: *mut CSiftPostingCursor,
    gid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = &*sift_post_cursor(pc);
        if c.state != 1 || c.g.gid != gid {
            let msg = format!("sift: a phrase term is not positioned at superblock {gid}");
            return set_err(err, SiftStatus::ErrInvariant, &msg);
        }
        posctx_group(pos.cast(), leaf, pc.cast(), &raw const c.g);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_phrases_hold(
    pos: *mut c_void,
    s: c_int,
    page: c_int,
    off: c_int,
) -> bool {
    unsafe { phrases_hold(pos.cast(), s, page, off) }
}
#[inline]
pub(crate) unsafe fn eval_cur_seek_eq(c: *mut c_void, gid: u32) -> *const SiftGrp {
    unsafe { sift_seek_eq(c.cast(), gid) }
}
#[inline]
pub(crate) unsafe fn eval_doc_pass(plan: *mut CSiftPlan, doc: *mut c_void) -> bool {
    unsafe { doc_pass(plan, doc.cast(), ptr::null_mut()) }
}
