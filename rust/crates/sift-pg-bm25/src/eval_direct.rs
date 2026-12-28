use crate::analyze_api::sift_term_encode_field;
use crate::bitmap_api::{
    sift_cur_and, sift_cur_andnot, sift_cur_or, sift_cur_or_heap, sift_seek_eq,
};
use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::dict_read_api::{
    DictIterNextSkippingStatusArgs, dict_iter_next_skipping_status, matcher_create_status,
    sift_dict_scan_matcher, sift_matcher_match, sift_matcher_skip,
};
use crate::dispatch::pos_text_slice;
use crate::eval_abi::{
    CEvalLeaf, CIterCurs, CSegCurs, CSiftIndexState, CSiftPlan, CSiftQNode, CSiftQuery, EN_AND,
    eval_cs_append,
};
use crate::eval_api::sift_leaf_ub_weight;
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::{
    DictVisitU8Wrap, dict_visit_u8_tramp, host_alloc_cur_pair, pg_alloc, pg_mcxt_create,
    pg_mcxt_current, pg_mcxt_delete, set_err,
};
use crate::livebounds_api::seg_post_open_local;
use crate::phrase_api::{doc_pass, phrase_cursor, phrases_hold, posctx_create, posctx_group};
use crate::posting_api::{
    CSiftPostingCursor, sift_post_blob_cached, sift_post_blob_range, sift_post_cursor,
    sift_post_open, sift_post_open_blob,
};
use crate::posting_tf_api::sift_post_bounds;
use crate::postw_api::{PostwAddStatusArgs, postw_add_status, sift_postw_begin, sift_postw_field};
use crate::query_api::{sift_query_analyze, sift_query_parse, sift_query_parse_any};
use crate::seg_abi::{CSiftScoreRef, CSiftSegment, seg_sr_release};
use crate::{SIFT_OR_HEAP_MIN, SiftCur, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_core::bm25::simd::SiftGrp;
#[inline]
pub(crate) unsafe fn eval_state_query(
    st: *mut CSiftIndexState,
    q: *const c_char,
    len: c_int,
    out: *mut *mut CSiftQuery,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let parsed = sift_query_parse(q, len);
        *out = sift_query_analyze(parsed, (*st).analyzer.cast()).cast();
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn eval_state_query_any(
    st: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
    out: &mut *mut CSiftQuery,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cnt = n.max(0) as usize;
        let (mut s_raw, mut l_raw) = (ptr::null_mut(), ptr::null_mut());
        crate::try_status!(pg_alloc(
            pg_mcxt_current(),
            cnt.max(1) * size_of::<*const c_char>(),
            false,
            false,
            &mut s_raw,
            err,
        ));
        let st2 = pg_alloc(
            pg_mcxt_current(),
            cnt.max(1) * size_of::<c_int>(),
            false,
            false,
            &mut l_raw,
            err,
        );
        if st2 != SiftStatus::Ok {
            crate::host::pg_pfree(s_raw);
            return st2;
        }
        let srcs = s_raw.cast::<*const c_char>();
        let lens = l_raw.cast::<c_int>();
        for i in 0..cnt {
            pos_text_slice((*texts.add(i)).cast(), srcs.add(i), lens.add(i));
        }
        let parsed = sift_query_parse_any(srcs, lens, n);
        crate::host::pg_pfree(s_raw);
        crate::host::pg_pfree(l_raw);
        *out = sift_query_analyze(parsed, (*st).analyzer.cast()).cast();
    }
    SiftStatus::Ok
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
        let mut m = ptr::null_mut();
        let st = matcher_create_status(node.cast(), &mut m, err);
        if st == SiftStatus::Ok {
            *out = m.cast();
        }
        st
    }
}
#[inline]
pub(crate) unsafe fn eval_matcher_match(
    m: *mut c_void,
    term: *const u8,
    len: c_int,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_matcher_match(m.cast(), term.cast(), len) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_dict_scan_matcher(
    dict: *mut c_void,
    m: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo) -> bool,
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wrap = DictVisitU8Wrap { cb, arg };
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
    unsafe { sift_matcher_skip(arg.cast(), term, len, next, nextlen) }
}
pub(crate) struct EvalDictIterNextSkippingArgs<'a0> {
    pub(crate) it: *mut c_void,
    pub(crate) hi: *const u8,
    pub(crate) hilen: c_int,
    pub(crate) matcher: *mut c_void,
    pub(crate) term: *mut *const u8,
    pub(crate) len: *mut c_int,
    pub(crate) info: *mut SiftTermInfo,
    pub(crate) out_ok: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn eval_dict_iter_next_skipping(
    EvalDictIterNextSkippingArgs {
        it,
        hi,
        hilen,
        matcher,
        term,
        len,
        info,
        out_ok,
        err,
    }: EvalDictIterNextSkippingArgs<'_>,
) -> SiftStatus {
    let skip = if !matcher.is_null() {
        Some(matcher_skip_cb as _)
    } else {
        None
    };
    unsafe {
        dict_iter_next_skipping_status(DictIterNextSkippingStatusArgs {
            it: it.cast(),
            hi: hi.cast(),
            hilen,
            skip,
            arg: matcher,
            term: term.cast(),
            len,
            info,
            has_out: out_ok,
            eb: err,
        })
    }
}
#[inline]
pub(crate) unsafe fn eval_postw_mem_begin(
    rf: *const CSiftScoreRef,
    cx: *mut HostMemCtx,
    field: c_int,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = sift_postw_begin(ptr::null_mut(), rf, cx);
        sift_postw_field(w, field);
        *out = w.cast();
    }
    SiftStatus::Ok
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
        postw_add_status(PostwAddStatusArgs {
            w: w.cast(),
            keys,
            tf,
            dl,
            n,
            pos: ptr::null(),
            poslen: ptr::null(),
            eb: err,
        })
    }
}
#[inline]
pub(crate) unsafe fn eval_post_open_blob_or_seg(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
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
pub(crate) unsafe fn eval_post_bounds_span(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
    out_has: *mut bool,
    out_lo: *mut u32,
    out_hi: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tcxt = ptr::null_mut();
    unsafe {
        crate::try_status!(pg_mcxt_create(
            pg_mcxt_current(),
            c"sift conj sb".as_ptr(),
            false,
            &mut tcxt,
            err,
        ));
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
        pg_mcxt_delete(tcxt);
        seg_sr_release(&raw mut (*seg).sr);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_post_blob_range_uncached(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    unsafe {
        sift_post_blob_range(info, off, len) && !sift_post_blob_cached(&raw const (*seg).sr, info)
    }
}
#[inline]
pub(crate) unsafe fn eval_seg_field_avgdl_ref(
    seg: *mut CSiftSegment,
    field: c_int,
    out: *mut f32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_seg_field_avgdl_ref(seg, field) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_leaf_ub_weight(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    s: c_int,
    w: f32,
    out: *mut f32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_leaf_ub_weight(p, l, s, w) };
    SiftStatus::Ok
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
        let (c, buf) = match host_alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN, err)
        {
            Ok(v) => v,
            Err(st) => return st,
        };
        if kind == EN_AND {
            sift_cur_and(c, kids.cast(), k, buf);
        } else {
            sift_cur_or(c, kids.cast(), k, buf);
            if k > SIFT_OR_HEAP_MIN {
                let mut hraw = ptr::null_mut();
                crate::try_status!(pg_alloc(
                    cx,
                    (k as usize) * size_of::<*mut SiftCur>(),
                    false,
                    false,
                    &mut hraw,
                    err,
                ));
                sift_cur_or_heap(c, hraw.cast());
            }
        }
        if !cs.is_null() {
            crate::try_status!(eval_cs_append(&raw mut (*cs).ops, c.cast(), cx, err));
        }
        *out = c.cast();
    }
    SiftStatus::Ok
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
        let mut kraw = ptr::null_mut();
        crate::try_status!(pg_alloc(
            cx,
            2 * size_of::<*mut SiftCur>(),
            false,
            false,
            &mut kraw,
            err,
        ));
        let (an, buf) = match host_alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN, err)
        {
            Ok(v) => v,
            Err(st) => return st,
        };
        let kid = kraw.cast::<*mut SiftCur>();
        *kid = keep.cast();
        *kid.add(1) = drop_c.cast();
        sift_cur_andnot(an, kid, buf);
        if !cs.is_null() {
            crate::try_status!(eval_cs_append(&raw mut (*cs).ops, an.cast(), cx, err));
        }
        *out = an.cast();
    }
    SiftStatus::Ok
}
pub(crate) struct EvalPhraseCursorArgs {
    pub(crate) p: *mut CSiftPlan,
    pub(crate) s: c_int,
    pub(crate) ph: c_int,
    pub(crate) kid: *mut c_void,
    pub(crate) ic: *const CIterCurs,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) out: *mut *mut c_void,
    pub(crate) _err: *mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn eval_phrase_cursor(
    EvalPhraseCursorArgs {
        p,
        s,
        ph,
        kid,
        ic,
        cx,
        out,
        _err,
    }: EvalPhraseCursorArgs,
) -> SiftStatus {
    unsafe { *out = phrase_cursor(p, s, ph, kid.cast(), ic, cx).cast() };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_posctx_create(
    p: *mut CSiftPlan,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = posctx_create(p).cast() };
    SiftStatus::Ok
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
        let c = sift_post_cursor(pc);
        if (*c).state != 1 || (*c).g.gid != gid {
            let msg = format!("sift: a phrase term is not positioned at superblock {gid}");
            return set_err(err, SiftStatus::ErrInvariant, &msg);
        }
        posctx_group(pos.cast(), leaf, pc.cast(), &raw const (*c).g);
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_phrases_hold(
    pos: *mut c_void,
    s: c_int,
    page: c_int,
    off: c_int,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = phrases_hold(pos.cast(), s, page, off) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_cur_seek_eq(
    c: *mut c_void,
    gid: u32,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = sift_seek_eq(c.cast(), gid) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn eval_doc_pass(
    plan: *mut CSiftPlan,
    doc: *mut c_void,
    out: *mut bool,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = doc_pass(plan, doc.cast(), ptr::null_mut()) };
    SiftStatus::Ok
}
