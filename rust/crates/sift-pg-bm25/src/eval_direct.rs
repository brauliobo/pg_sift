use crate::analyze_api::field_term;
use crate::bitmap_api::{sift_cur_and, sift_cur_andnot, sift_cur_or, sift_cur_or_heap, sift_seek_eq};
use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::dispatch::pos_text_slice;
use crate::eval_abi::{CEvalLeaf, CSegCurs, CSiftIndexState, CSiftPlan, CSiftQuery, EN_AND, eval_cs_append};
use crate::eval_api::sift_leaf_ub_weight;
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::pg_alloc_res;
use crate::host::{alloc_cur_pair, alloc_typed, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_pfree};
use crate::livebounds_api::seg_post_open_local;
use crate::phrase_api::{doc_pass, phrases_hold, posctx_create, posctx_group};
use crate::posting_api::{
    CSiftPostingCursor, sift_post_blob_cached, sift_post_blob_range, sift_post_cursor, sift_post_open,
    sift_post_open_blob,
};
use crate::posting_tf_api::sift_post_bounds;
use crate::postw_api::{postw_add, sift_postw_begin, sift_postw_field};
use crate::query_api::{sift_query_analyze, sift_query_parse, sift_query_parse_any};
use crate::seg_abi::{CSiftScoreRef, CSiftSegment, seg_sr_release};
use crate::{SIFT_OR_HEAP_MIN, SiftCur, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25::simd::SiftGrp;
#[inline]
pub(crate) unsafe fn eval_state_query(st: *mut CSiftIndexState, q: *const c_char, len: c_int) -> *mut CSiftQuery {
    unsafe {
        let parsed = sift_query_parse(q, len);
        sift_query_analyze(parsed, (&*st).analyzer.cast()).cast()
    }
}
pub(crate) unsafe fn eval_state_query_any(
    st: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
) -> Result<*mut CSiftQuery, SiftError> {
    unsafe {
        let cnt = n.max(0) as usize;
        let srcs = alloc_typed::<*const c_char>(None, cnt.max(1), false, false)?;
        let lens = match alloc_typed::<c_int>(None, cnt.max(1), false, false) {
            Ok(p) => p,
            Err(e) => {
                pg_pfree(srcs);
                return Err(e);
            }
        };
        let srcs_sl = opt_slice_mut(srcs, cnt);
        let lens_sl = opt_slice_mut(lens, cnt);
        for ((&txt, s_slot), l_slot) in opt_slice(texts, cnt).iter().zip(srcs_sl.iter_mut()).zip(lens_sl.iter_mut()) {
            pos_text_slice(txt.cast(), s_slot, l_slot);
        }
        let parsed = sift_query_parse_any(srcs, lens, n);
        pg_pfree(srcs);
        pg_pfree(lens);
        Ok(sift_query_analyze(parsed, (&*st).analyzer.cast()).cast())
    }
}
/// The term of `word` in the section `field`, in the context of the plan.
///
/// # Safety
/// `cx` must be a memory context.
pub(crate) unsafe fn field_term_in(
    cx: Option<&HostMemCtx>,
    field: u8,
    word: &[u8],
) -> Result<(*mut c_char, c_int), SiftError> {
    let term = field_term(field, word);
    // SAFETY: the allocation holds the whole term.
    unsafe {
        let copy = pg_alloc_res::<u8>(cx, term.len(), false, false)?;
        crate::guard::write_slice(copy, &term);
        Ok((copy.cast(), term.len() as c_int))
    }
}
#[inline]
pub(crate) unsafe fn eval_postw_mem_begin(
    rf: *const CSiftScoreRef,
    cx: Option<&HostMemCtx>,
    field: c_int,
) -> *mut c_void {
    unsafe {
        let w = sift_postw_begin(ptr::null_mut(), rf, crate::host::context_ptr(cx));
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
) -> Result<(), SiftError> {
    unsafe { postw_add(w.cast(), keys, tf, dl, n, ptr::null(), ptr::null()) }
}
#[inline]
pub(crate) unsafe fn eval_post_open_blob_or_seg(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
    cx: Option<&HostMemCtx>,
) -> *mut c_void {
    unsafe {
        let pc = if !blob.is_null() {
            sift_post_open_blob(info, blob, cx)
        } else {
            sift_post_open(&raw mut (&mut *seg).sr, info, crate::host::context_ptr(cx))
        };
        pc.cast()
    }
}
pub(crate) unsafe fn eval_post_bounds_span(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    blob: *const u8,
) -> Result<Option<(u32, u32)>, SiftError> {
    unsafe {
        let tcxt = mcxt_create(pg_mcxt_current().as_ref(), c"sift conj sb", false)?;
        let pc = if !blob.is_null() {
            sift_post_open_blob(info, blob, tcxt.as_ref())
        } else {
            seg_post_open_local(seg, info, tcxt.as_ref())
        };
        let mut ngb = 0;
        let gb = sift_post_bounds(pc, &mut ngb);
        let span = (!gb.is_null()).then(|| match opt_slice(gb, ngb.max(0) as usize) {
            [] => (1, 0),
            bounds => (bounds[0].gid, bounds[bounds.len() - 1].gid),
        });
        pg_mcxt_delete(tcxt);
        seg_sr_release(&raw mut (&mut *seg).sr);
        Ok(span)
    }
}
#[inline]
pub(crate) unsafe fn eval_post_blob_range_uncached(
    seg: *mut CSiftSegment,
    info: *const SiftTermInfo,
    off: *mut u64,
    len: *mut u64,
) -> bool {
    unsafe { sift_post_blob_range(info, off, len) && !sift_post_blob_cached(&raw const (&*seg).sr, info) }
}
#[inline]
pub(crate) unsafe fn eval_seg_field_avgdl_ref(seg: *mut CSiftSegment, field: c_int) -> f32 {
    unsafe { sift_seg_field_avgdl_ref(seg, field) }
}
#[inline]
pub(crate) unsafe fn eval_leaf_ub_weight(p: *const CSiftPlan, l: *const CEvalLeaf, s: c_int, w: f32) -> f32 {
    unsafe { sift_leaf_ub_weight(p, l, s, w) }
}
unsafe fn finish_op_cursor(
    cs: *mut CSegCurs,
    cx: Option<&HostMemCtx>,
    c: *mut SiftCur,
) -> Result<*mut SiftCur, SiftError> {
    if !cs.is_null() {
        unsafe { eval_cs_append(&raw mut (*cs).ops, c.cast(), cx)? };
    }
    Ok(c)
}
pub(crate) unsafe fn eval_op_cursor(
    cs: *mut CSegCurs,
    cx: Option<&HostMemCtx>,
    kind: c_int,
    kids: *mut *mut SiftCur,
    k: c_int,
) -> Result<*mut SiftCur, SiftError> {
    unsafe {
        if k == 1 {
            return Ok(*kids);
        }
        let (c, buf) = alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN)?;
        if kind == EN_AND {
            sift_cur_and(c, kids, k, buf);
        } else {
            sift_cur_or(c, kids, k, buf);
            if k > SIFT_OR_HEAP_MIN {
                let heap = alloc_typed::<*mut SiftCur>(cx, k as usize, false, false)?;
                sift_cur_or_heap(c, heap);
            }
        }
        finish_op_cursor(cs, cx, c)
    }
}
pub(crate) unsafe fn eval_andnot_cursor(
    cs: *mut CSegCurs,
    cx: Option<&HostMemCtx>,
    keep: *mut SiftCur,
    drop_c: *mut SiftCur,
) -> Result<*mut SiftCur, SiftError> {
    unsafe {
        let kids = alloc_typed::<[*mut SiftCur; 2]>(cx, 1, false, false)?;
        kids.write([keep, drop_c]);
        let (an, buf) = alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN)?;
        sift_cur_andnot(an, kids.cast(), buf);
        finish_op_cursor(cs, cx, an)
    }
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
) -> Result<(), SiftError> {
    unsafe {
        let c = &*sift_post_cursor(pc);
        if c.state != 1 || c.g.gid != gid {
            let msg = format!("sift: a phrase term is not positioned at superblock {gid}");
            return Err(SiftError::invariant(msg));
        }
        posctx_group(pos.cast(), leaf, pc.cast(), &raw const c.g);
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn eval_phrases_hold(pos: *mut c_void, s: c_int, page: c_int, off: c_int) -> bool {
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
