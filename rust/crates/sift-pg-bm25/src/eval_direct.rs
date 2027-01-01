use crate::analyze_api::field_term;
use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::cursor_ops::{CursorScratch, CursorSlots, Op, PostingCursorRef, init_op};
use crate::eval_abi::{CEvalLeaf, CLeafTerm, CSegCurs, CSiftIndexState, CSiftPlan};
use crate::eval_api::sift_leaf_ub_weight;
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::pg_alloc_res;
use crate::host::{alloc_cur_pair, alloc_typed, mcxt_create, pg_mcxt_current, pg_mcxt_delete};
use crate::livebounds_api::seg_post_open_local;
use crate::posting_api::{RankPosting, sift_post_open};
use crate::posting_tf_api::post_bounds;
use crate::query_api::{sift_query_analyze, sift_query_parse};
use crate::seg_abi::{CSiftSegment, seg_sr_release};
use crate::{SIFT_OR_HEAP_MIN, SiftCur};
use core::ffi::{c_char, c_int};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
impl CSiftIndexState {
    pub(crate) unsafe fn query(&mut self, q: &[u8]) -> &mut crate::SiftQuery {
        unsafe {
            let parsed = sift_query_parse(q.as_ptr().cast(), q.len() as c_int);
            &mut *sift_query_analyze(parsed, core::ptr::from_ref(self.analyzer()).cast_mut())
        }
    }
    #[cfg(feature = "host-pg")]
    pub(crate) unsafe fn query_any(&mut self, texts: &[&[u8]]) -> &mut crate::SiftQuery {
        unsafe {
            &mut *sift_query_analyze(
                core::ptr::from_ref(crate::query_api::sift_query_parse_any(texts)),
                core::ptr::from_ref(self.analyzer()).cast_mut(),
            )
        }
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
pub(crate) unsafe fn eval_post_open_blob_or_seg(
    seg: &mut CSiftSegment,
    term: &CLeafTerm,
    cx: Option<&HostMemCtx>,
) -> RankPosting {
    unsafe {
        term.open_resident(cx).unwrap_or_else(|| {
            let pc = sift_post_open(&raw mut seg.sr, &term.info, crate::host::context_ptr(cx));
            RankPosting::bind(&mut *pc)
        })
    }
}
pub(crate) unsafe fn eval_post_bounds_span(
    seg: &mut CSiftSegment,
    term: &CLeafTerm,
) -> Result<Option<(u32, u32)>, SiftError> {
    unsafe {
        let tcxt = mcxt_create(pg_mcxt_current().as_ref(), c"sift conj sb", false)?;
        let mut pc = term
            .open_resident(tcxt.as_ref())
            .unwrap_or_else(|| RankPosting::bind(&mut *seg_post_open_local(seg, &term.info, tcxt.as_ref())));
        let span = post_bounds(pc.write()).map(|gb| match &*gb {
            [] => (1, 0),
            bounds => (bounds[0].gid, bounds[bounds.len() - 1].gid),
        });
        pg_mcxt_delete(tcxt.as_ref());
        seg_sr_release(&mut seg.sr);
        Ok(span)
    }
}
#[inline]
pub(crate) unsafe fn eval_seg_field_avgdl_ref(seg: &mut CSiftSegment, field: c_int) -> f32 {
    unsafe { sift_seg_field_avgdl_ref(seg, field) }
}
#[inline]
pub(crate) unsafe fn eval_leaf_ub_weight(p: &mut CSiftPlan, l: &CEvalLeaf, s: c_int, w: f32) -> f32 {
    unsafe { sift_leaf_ub_weight(p, l, s, w) }
}
pub(crate) unsafe fn eval_op_cursor<'a>(
    cs: Option<&mut CSegCurs>,
    cx: Option<&'a HostMemCtx>,
    op: Op,
    kids: &mut [PostingCursorRef<'a>],
) -> Result<PostingCursorRef<'a>, SiftError> {
    if let [only] = kids {
        return Ok(*only);
    }
    unsafe {
        let (raw, buf) = alloc_cur_pair::<SiftCur>(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN)?;
        let cur = &mut *raw;
        cur.buf = CursorScratch::bind(crate::guard::opt_slice_mut(buf.cast(), SIFT_CUR_BUF));
        let heap = matches!(op, Op::Or) && kids.len() > SIFT_OR_HEAP_MIN as usize;
        init_op(cur, kids, op);
        if heap {
            let slots = alloc_typed(cx, kids.len(), false, false)?;
            cur.u.op.heap = CursorSlots::bind(crate::guard::opt_slice_mut(slots, kids.len()));
        }
        if let Some(cs) = cs {
            cs.track(cur);
        }
        Ok(PostingCursorRef(core::cell::Cell::from_mut(cur)))
    }
}
pub(crate) unsafe fn eval_andnot_cursor<'a>(
    cs: Option<&mut CSegCurs>,
    cx: Option<&'a HostMemCtx>,
    keep: &'a mut SiftCur,
    exclude: &'a mut SiftCur,
) -> Result<PostingCursorRef<'a>, SiftError> {
    unsafe {
        let kids = alloc_typed::<[PostingCursorRef<'a>; 2]>(cx, 1, false, false)?;
        kids.write([
            PostingCursorRef(core::cell::Cell::from_mut(keep)),
            PostingCursorRef(core::cell::Cell::from_mut(exclude)),
        ]);
        eval_op_cursor(cs, cx, Op::AndNot, &mut *kids)
    }
}
