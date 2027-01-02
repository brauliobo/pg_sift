use super::SiftCur;
use super::pos_api::post_positions_rs;
use super::pos_driver::{sift_rs_phrase_filter_group, sift_rs_phrase_match_eval};
use super::pos_phrase::sift_rs_posctx_rank;
use crate::bm25_kern::SiftBm25;
use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::eval_abi::{CEvalLeaf, CIterCurs, CPhraseCheck, CSiftPlan};
use crate::host::{check_interrupts_err, host_alloc_arr_checked, pg_alloc_aligned, unwrap_or_raise};
use crate::query_api::check_r3 as raise_r3_if_err;
use crate::query_api::{sift_doc_leaf_tf, sift_doc_match, sift_doc_open, sift_doc_recheck, sift_doc_term_tf};
use crate::query_match::{RsDoc, sift_doc_field_dl, sift_doc_ntokens};
use crate::{SiftPosBuf, SiftQNode, SiftQuery};
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TF};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25::simd::SiftGrp;
/// C-ABI mirror of `PosCtx` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPosCtx<'p> {
    pub plan: *const CSiftPlan,
    pub mcxt: *mut HostMemCtx,
    pc: *mut Option<RankPosting<'p>>,
    g: *mut *const SiftGrp,
    pub wpage: *mut c_int,
    pub widx: *mut u32,
    pub wrank: *mut u32,
    pub pb: *mut SiftPosBuf,
    pub stamp: *mut u64,
    pub doc: u64,
    pub page: c_int,
    pub off: c_int,
    pub start: *mut u32,
    pub startcap: u32,
}
#[repr(C)]
struct PhraseCur<'p> {
    c: SiftCur<'p>,
    kid: core::mem::MaybeUninit<crate::cursor_ops::CursorLink<'p>>,
    ic: *const CIterCurs<'p>,
    ph: c_int,
}
use crate::dispatch::pos_text_slice;
use crate::posting_api::{CSiftPostingCursor, RankPosting};
use crate::wbind::scoring::leaf_weighed;
#[inline]
pub(crate) fn posctx_group<'p>(c: &mut CPosCtx<'p>, leaf: c_int, pc: RankPosting<'p>, g: &SiftGrp) {
    let i = leaf as usize;
    unsafe {
        let n = (&*c.plan).nleaves.max(1) as usize;
        opt_slice_mut(c.pc, n)[i] = Some(pc);
        opt_slice_mut(c.g, n)[i] = g;
        opt_slice_mut(c.wpage, n)[i] = 0;
        opt_slice_mut(c.widx, n)[i] = 0;
        opt_slice_mut(c.wrank, n)[i] = 0;
    }
}
pub(crate) fn posctx_create<'cx>(p_ref: &mut CSiftPlan) -> &'cx mut CPosCtx<'cx> {
    unsafe {
        let (mcxt, n) = (p_ref.mcxt.as_ref(), p_ref.nleaves.max(1) as usize);
        let c_ptr = host_alloc_arr_checked::<CPosCtx<'_>>(mcxt, 1, true, false).as_mut_ptr().cast::<CPosCtx<'_>>();
        let c = &mut *c_ptr;
        c.plan = p_ref;
        c.mcxt = p_ref.mcxt;
        c.pc = host_alloc_arr_checked::<Option<RankPosting<'_>>>(mcxt, n, true, false)
            .as_mut_ptr()
            .cast::<Option<RankPosting<'_>>>();
        c.g = host_alloc_arr_checked::<*const SiftGrp>(mcxt, n, true, false).as_mut_ptr().cast::<*const SiftGrp>();
        c.wpage = host_alloc_arr_checked::<c_int>(mcxt, n, true, false).as_mut_ptr().cast::<c_int>();
        c.widx = host_alloc_arr_checked::<u32>(mcxt, n, true, false).as_mut_ptr().cast::<u32>();
        c.wrank = host_alloc_arr_checked::<u32>(mcxt, n, true, false).as_mut_ptr().cast::<u32>();
        c.pb = host_alloc_arr_checked::<SiftPosBuf>(mcxt, n, true, false).as_mut_ptr().cast::<SiftPosBuf>();
        c.stamp = host_alloc_arr_checked::<u64>(mcxt, n, true, false).as_mut_ptr().cast::<u64>();
        for pb in opt_slice_mut(c.pb, n) {
            pb.mcxt = p_ref.mcxt;
        }
        c
    }
}
fn phrase_match_rs(c: &mut CPosCtx<'_>, ph: &CPhraseCheck) -> Result<bool, sift_host::SiftError> {
    check_interrupts_err()?;
    // SAFETY: `c` and `ph` are valid for the duration of the phrase match.
    unsafe {
        let n = (&*c.plan).nleaves.max(1) as usize;
        let nt = ph.nterms.max(0) as usize;
        sift_rs_phrase_match_eval(
            opt_slice(ph.order, nt),
            opt_slice(ph.leaf, nt),
            (!ph.offs.is_null()).then(|| opt_slice(ph.offs, nt)),
            |leaf| {
                let idx = leaf as usize;
                let stamps = opt_slice_mut(c.stamp, n);
                let pbs = opt_slice_mut(c.pb, n);
                if stamps[idx] != c.doc {
                    let posting = opt_slice_mut(c.pc, n)[idx]
                        .as_mut()
                        .ok_or_else(|| sift_host::SiftError::invariant("sift: missing phrase posting"))?;
                    let g = &*opt_slice(c.g, n)[idx];
                    let wpage = opt_slice_mut(c.wpage, n);
                    let widx = opt_slice_mut(c.widx, n);
                    let wrank = opt_slice_mut(c.wrank, n);
                    let rank = sift_rs_posctx_rank(g, c.page, c.off, &mut wpage[idx], &mut widx[idx], &mut wrank[idx]);
                    post_positions_rs(posting.write(), rank, &mut pbs[idx])?;
                    stamps[idx] = c.doc;
                }
                let pb = &pbs[idx];
                Ok(opt_slice(pb.v, pb.n as usize).to_vec())
            },
        )
    }
}
pub(crate) fn phrases_hold(c: &mut CPosCtx<'_>, s: c_int, page: c_int, off: c_int) -> bool {
    unsafe {
        let c = &mut *c;
        let p = &*c.plan;
        c.doc = c.doc.wrapping_add(1);
        c.page = page;
        c.off = off;
        let nphr = p.nphr;
        let phrases = opt_slice(p.phr, nphr.max(0) as usize);
        let phok = opt_slice(p.phok, ((s + 1).max(0) * nphr.max(0)) as usize);
        for (i, ph) in phrases.iter().enumerate() {
            if ph.required && phok[(s * nphr) as usize + i] {
                if !unwrap_or_raise(phrase_match_rs(c, ph)) {
                    return false;
                }
            }
        }
    }
    true
}
pub(crate) fn bind_leaf<'p>(
    ctx: &mut CPosCtx<'p>,
    leaf: c_int,
    pc: &mut CSiftPostingCursor<'p>,
    gid: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let posting = RankPosting::bind(pc);
        let cursor = &posting.read().cur;
        if cursor.state != 1 || cursor.g.gid != gid {
            return Err(sift_host::SiftError::invariant(format!(
                "sift: a phrase term is not positioned at superblock {gid}"
            )));
        }
        posctx_group(ctx, leaf, posting, &cursor.g);
        Ok(())
    }
}
fn phrase_group(pc: &mut PhraseCur<'_>, g: &SiftGrp) -> bool {
    unsafe {
        let ic = &*pc.ic;
        let ctx = &mut *ic.pos;
        let plan = &*ctx.plan;
        let ph = &opt_slice(plan.phr, plan.nphr.max(0) as usize)[pc.ph as usize];
        let leafpc = opt_slice(ic.leafpc, plan.nleaves.max(1) as usize);
        for &leaf in opt_slice(ph.leaf, ph.nterms.max(0) as usize) {
            unwrap_or_raise(bind_leaf(ctx, leaf, &mut *(*leafpc[leaf as usize]).cast(), g.gid));
        }
        unwrap_or_raise(sift_rs_phrase_filter_group(
            g,
            pc.c.buf.bytes(),
            |page, off| {
                ctx.doc = ctx.doc.wrapping_add(1);
                ctx.page = page;
                ctx.off = off;
                phrase_match_rs(ctx, ph)
            },
            &mut pc.c.g,
        ))
    }
}
unsafe extern "C" fn phrase_seek(c: *mut SiftCur<'_>, mut target: u32) -> *const SiftGrp {
    sift_pg_base::ffi_catch_keep!(core::ptr::null(), {
        unsafe {
            let pc = &mut *c.cast::<PhraseCur<'_>>();
            if pc.c.state == 2 {
                return ptr::null();
            }
            if pc.c.state == 1 && pc.c.g.gid >= target {
                return &raw const pc.c.g;
            }
            let kid = pc.c.children()[0].0.as_ptr();
            let Some(seek_fn) = (&*kid).seek else {
                pc.c.state = 2;
                return ptr::null();
            };
            loop {
                let g = seek_fn(kid, target);
                if g.is_null() {
                    break;
                }
                unwrap_or_raise(check_interrupts_err());
                if phrase_group(pc, &*g) {
                    pc.c.state = 1;
                    return &raw const pc.c.g;
                }
                target = (&*g).gid.wrapping_add(1);
            }
            pc.c.state = 2;
            ptr::null()
        }
    })
}
pub(crate) fn phrase_cursor<'a>(
    p: &CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: Option<crate::cursor_ops::PostingCursorRef<'a>>,
    ic: Option<&CIterCurs<'a>>,
    cx: Option<&'a HostMemCtx>,
) -> Option<crate::cursor_ops::PostingCursorRef<'a>> {
    unsafe {
        let kid = kid?;
        let phok = opt_slice(p.phok, ((s + 1).max(0) * p.nphr.max(0)) as usize)[(s * p.nphr + ph) as usize];
        let Some(ic) = ic.filter(|_| phok) else {
            return if opt_slice(p.phr, p.nphr.max(0) as usize)[ph as usize].exclude { None } else { Some(kid) };
        };
        let pc_ptr = host_alloc_arr_checked::<PhraseCur<'a>>(cx, 1, true, false).as_mut_ptr().cast::<PhraseCur<'a>>();
        let pc = &mut *pc_ptr;
        let mut buf = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st =
            pg_alloc_aligned(crate::host::context_ptr(cx), SIFT_CUR_BUF, SIFT_SIMD_ALIGN, false, &mut buf, &mut eb);
        raise_r3_if_err(st, &eb);
        pc.c.seek = Some(phrase_seek);
        pc.c.buf = crate::cursor_ops::CursorScratch::new(crate::guard::opt_slice_mut(buf.cast(), SIFT_CUR_BUF));
        pc.c.ub1 = 255;
        pc.c.u.op.kids = crate::cursor_ops::CursorSlots::bind(core::slice::from_mut(&mut pc.kid));
        pc.c.u.op.kids.push(kid.0);
        pc.ic = ic;
        pc.ph = ph;
        Some(crate::cursor_ops::CurRef(core::cell::Cell::from_mut(&mut pc.c)))
    }
}
#[inline]
fn kern_knorm1(bm: &SiftBm25, dl: u16) -> f32 {
    bm.c0 + bm.c1 * f32::from(dl)
}
#[inline]
fn kern_bm25(w: f32, tf: u8, knorm: f32) -> f32 {
    let t = f32::from(tf);
    w * (t / (t + knorm))
}
fn doc_leaf_score(l: &CEvalLeaf, d: &mut RsDoc, kn: f32) -> f32 {
    unsafe {
        if !l.wide.is_null() {
            let tf = sift_doc_leaf_tf(d, &*l.node.cast::<SiftQNode>());
            if tf > 0 {
                let w = crate::host::unwrap_or_raise(
                    leaf_weighed(l, opt_slice(l.wide, l.widelen.max(0) as usize))
                        .ok_or_else(|| sift_host::SiftError::invariant("missing weight for matching term")),
                )
                .w;
                return kern_bm25(w, tf.min(c_int::from(SIFT_MAX_TF)) as u8, kn);
            }
            return 0.0;
        }
        let mut best = 0.0f32;
        for &u_ptr in opt_slice(l.uniq, l.nuniq.max(0) as usize) {
            let u = &*u_ptr;
            let tf = sift_doc_term_tf(d, opt_slice(u.term.cast(), u.len.max(0) as usize));
            if tf > 0 {
                let sc = kern_bm25(u.w, tf.min(c_int::from(SIFT_MAX_TF)) as u8, kn);
                if sc > best {
                    best = sc;
                }
            }
        }
        best
    }
}
fn doc_score(p: &CSiftPlan, d: &mut RsDoc) -> f32 {
    unsafe {
        let ntok = sift_doc_ntokens(Some(&*d)).min(c_int::from(SIFT_MAX_DL)).max(0) as u16;
        let kn = kern_knorm1(&p.bm, ntok);
        let mut score = 0.0f32;
        for l in opt_slice(p.leaves, p.nleaves.max(0) as usize) {
            if l.scoring && (l.phrase.is_null() || sift_doc_match(d, &*l.phrase.cast::<SiftQNode>())) {
                let lkn = if l.field != 0 && p.fscored {
                    let fdl = sift_doc_field_dl(Some(&mut *d), c_int::from(l.field)).max(0) as u16;
                    kern_knorm1(&p.bmf[(l.field - 1) as usize], fdl)
                } else {
                    kn
                };
                score += doc_leaf_score(l, d, lkn);
            }
        }
        score
    }
}
fn eval_doc_queries(p: &CSiftPlan, doc: &sift_abi::handles::Varlena, recheck: bool, score: Option<&mut f32>) -> bool {
    unsafe {
        let bytes = pos_text_slice(doc);
        let d = sift_doc_open(Some((&*p.st).analyzer()), bytes);
        for &q in opt_slice(p.queries, p.nqueries.max(0) as usize) {
            let ok = if recheck {
                sift_doc_recheck(&*q.cast::<SiftQuery>(), d)
            } else {
                sift_doc_match(d, &*(&*q).root.cast::<SiftQNode>())
            };
            if !ok {
                return false;
            }
        }
        if let Some(score) = score {
            if recheck {
                if p.rescore {
                    *score = doc_score(p, d);
                }
            } else {
                *score = if p.scoring { doc_score(p, d) } else { 0.0 };
            }
        }
    }
    true
}
pub(crate) fn doc_pass(p: &CSiftPlan, doc: &sift_abi::handles::Varlena, score: Option<&mut f32>) -> bool {
    eval_doc_queries(p, doc, true, score)
}
pub fn sift_plan_eval_doc(p: &CSiftPlan, doc: &sift_abi::handles::Varlena, score: &mut f32) -> bool {
    eval_doc_queries(p, doc, false, Some(score))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck(plan: *mut CSiftPlan, doc: *mut sift_abi::handles::Varlena) -> bool {
    unsafe { doc_pass(&*plan, &*doc, None) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck_needed(plan: *const CSiftPlan) -> bool {
    unsafe { (&*plan).heap }
}
pub fn sift_plan_recheck_possible(plan: &CSiftPlan) -> bool {
    plan.nphr > 0 || plan.recheck
}
