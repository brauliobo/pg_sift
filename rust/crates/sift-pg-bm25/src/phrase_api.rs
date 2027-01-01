use super::SiftCur;
use super::pos_api::post_positions_rs;
use super::pos_driver::{sift_rs_phrase_filter_group, sift_rs_phrase_match_eval};
use super::pos_phrase::sift_rs_posctx_rank;
use crate::analyze::RsAnalyzer;
use crate::bm25_kern::SiftBm25;
use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::eval_abi::{CEvalLeaf, CIterCurs, CPhraseCheck, CSiftPlan};
use crate::host::{bm25_raise, check_interrupts_err, host_alloc_arr_checked, pg_alloc_aligned, unwrap_or_raise};
use crate::query_api::check_r3 as raise_r3_if_err;
use crate::query_api::{sift_doc_leaf_tf, sift_doc_match, sift_doc_open, sift_doc_recheck, sift_doc_term_tf};
use crate::query_match::{RsDoc, sift_doc_field_dl, sift_doc_ntokens};
use crate::{SiftPosBuf, SiftQNode, SiftQuery};
use core::ffi::{c_int, c_void};
use core::fmt::Write as _;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TF};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25::simd::SiftGrp;
/// C-ABI mirror of `PosCtx` in `src/bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPosCtx {
    pub plan: *const CSiftPlan,
    pub mcxt: *mut HostMemCtx,
    pub pc: *mut *mut c_void,
    pub g: *mut *const SiftGrp,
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
struct PhraseCur {
    c: SiftCur,
    kid: core::mem::MaybeUninit<crate::cursor_ops::CursorLink>,
    ic: *const CIterCurs,
    ph: c_int,
}
use crate::dispatch::pos_text_slice;
use crate::posting_api::{CSiftPostingCursor, sift_post_cursor};
use crate::wbind::scoring::leaf_weighed;
#[inline]
pub(crate) unsafe fn posctx_group(c: *mut CPosCtx, leaf: c_int, pc: *mut c_void, g: *const SiftGrp) {
    let i = leaf as usize;
    unsafe {
        let c = &mut *c;
        let n = (&*c.plan).nleaves.max(1) as usize;
        opt_slice_mut(c.pc, n)[i] = pc;
        opt_slice_mut(c.g, n)[i] = g;
        opt_slice_mut(c.wpage, n)[i] = 0;
        opt_slice_mut(c.widx, n)[i] = 0;
        opt_slice_mut(c.wrank, n)[i] = 0;
    }
}
pub(crate) unsafe fn posctx_create(p: *mut CSiftPlan) -> *mut CPosCtx {
    unsafe {
        let p_ref = &*p;
        let (mcxt, n) = (p_ref.mcxt.as_ref(), p_ref.nleaves.max(1) as usize);
        let c_ptr = host_alloc_arr_checked::<CPosCtx>(mcxt, 1, true, false);
        let c = &mut *c_ptr;
        c.plan = p;
        c.mcxt = p_ref.mcxt;
        c.pc = host_alloc_arr_checked::<*mut c_void>(mcxt, n, true, false);
        c.g = host_alloc_arr_checked::<*const SiftGrp>(mcxt, n, true, false);
        c.wpage = host_alloc_arr_checked::<c_int>(mcxt, n, true, false);
        c.widx = host_alloc_arr_checked::<u32>(mcxt, n, true, false);
        c.wrank = host_alloc_arr_checked::<u32>(mcxt, n, true, false);
        c.pb = host_alloc_arr_checked::<SiftPosBuf>(mcxt, n, true, false);
        c.stamp = host_alloc_arr_checked::<u64>(mcxt, n, true, false);
        for pb in opt_slice_mut(c.pb, n) {
            pb.mcxt = p_ref.mcxt;
        }
        c_ptr
    }
}
unsafe fn phrase_match_rs(c: &mut CPosCtx, ph: &CPhraseCheck) -> Result<bool, sift_host::SiftError> {
    check_interrupts_err()?;
    // SAFETY: `c` and `ph` are valid for the duration of the phrase match.
    unsafe {
        let n = (&*c.plan).nleaves.max(1) as usize;
        sift_rs_phrase_match_eval(ph.nterms, ph.order, ph.leaf, ph.offs, |leaf| {
            let idx = leaf as usize;
            let stamps = opt_slice_mut(c.stamp, n);
            let pbs = opt_slice_mut(c.pb, n);
            if stamps[idx] != c.doc {
                let g = &*opt_slice(c.g, n)[idx];
                let wpage = opt_slice_mut(c.wpage, n);
                let widx = opt_slice_mut(c.widx, n);
                let wrank = opt_slice_mut(c.wrank, n);
                let rank = sift_rs_posctx_rank(
                    g.pages.as_ptr(),
                    g.off,
                    g.w,
                    g.base,
                    c.page,
                    c.off,
                    &raw mut wpage[idx],
                    &raw mut widx[idx],
                    &raw mut wrank[idx],
                );
                post_positions_rs(
                    &mut *(opt_slice(c.pc, n)[idx]).cast::<CSiftPostingCursor>(),
                    rank,
                    &raw mut pbs[idx],
                )?;
                stamps[idx] = c.doc;
            }
            let pb = &pbs[idx];
            Ok((pb.v, pb.n as usize))
        })
    }
}
pub(crate) unsafe fn phrases_hold(c: &mut CPosCtx, s: c_int, page: c_int, off: c_int) -> bool {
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
fn raise_phrase_invariant(gid: u32) -> ! {
    struct BufFmt<'a> {
        b: &'a mut [u8],
        pos: usize,
    }
    impl core::fmt::Write for BufFmt<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let bytes = s.as_bytes();
            let take = bytes.len().min(self.b.len().saturating_sub(self.pos));
            self.b[self.pos..self.pos + take].copy_from_slice(&bytes[..take]);
            self.pos += take;
            Ok(())
        }
    }
    let mut tmp = [0u8; 128];
    let len = {
        let mut f = BufFmt { b: &mut tmp, pos: 0 };
        let _ = write!(f, "sift: a phrase term is not positioned at superblock {gid}");
        f.pos
    };
    let mut eb = SiftErrBuf::default();
    eb.status = SiftStatus::ErrInvariant as u32;
    eb.set_msg(&tmp[..len]);
    unsafe { bm25_raise(SiftStatus::ErrInvariant, &eb) };
}
unsafe fn phrase_group(pc: &mut PhraseCur, g: &SiftGrp) -> bool {
    unsafe {
        let ic = &*pc.ic;
        let ctx = &mut *ic.pos.cast::<CPosCtx>();
        let plan = &*ctx.plan;
        let ph = &opt_slice(plan.phr, plan.nphr.max(0) as usize)[pc.ph as usize];
        let leafpc = opt_slice(ic.leafpc, plan.nleaves.max(1) as usize);
        for &leaf in opt_slice(ph.leaf, ph.nterms.max(0) as usize) {
            let tc = *leafpc[leaf as usize];
            let cur = &*sift_post_cursor(tc.cast::<CSiftPostingCursor>());
            if cur.state != 1 || cur.g.gid != g.gid {
                raise_phrase_invariant(g.gid);
            }
            posctx_group(ctx, leaf, tc, &raw const cur.g);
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
unsafe extern "C" fn phrase_seek(c: *mut SiftCur, mut target: u32) -> *const SiftGrp {
    sift_pg_base::ffi_catch_keep!(core::ptr::null(), {
        unsafe {
            let pc = &mut *c.cast::<PhraseCur>();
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
pub(crate) unsafe fn phrase_cursor(
    p: &CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut SiftCur,
    ic: *const CIterCurs,
    cx: Option<&HostMemCtx>,
) -> *mut SiftCur {
    unsafe {
        let p = p;
        let phok = opt_slice(p.phok, ((s + 1).max(0) * p.nphr.max(0)) as usize)[(s * p.nphr + ph) as usize];
        if kid.is_null() || ic.is_null() || !phok {
            return if opt_slice(p.phr, p.nphr.max(0) as usize)[ph as usize].exclude { ptr::null_mut() } else { kid };
        }
        let pc_ptr = host_alloc_arr_checked::<PhraseCur>(cx, 1, true, false);
        let pc = &mut *pc_ptr;
        let mut buf = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st =
            pg_alloc_aligned(crate::host::context_ptr(cx), SIFT_CUR_BUF, SIFT_SIMD_ALIGN, false, &mut buf, &mut eb);
        raise_r3_if_err(st, &eb);
        pc.c.seek = Some(phrase_seek);
        pc.c.buf = crate::cursor_ops::CursorScratch::bind(crate::guard::opt_slice_mut(buf.cast(), SIFT_CUR_BUF));
        pc.c.ub1 = 255;
        pc.c.u.op.kids = crate::cursor_ops::CursorSlots::bind(core::slice::from_mut(&mut pc.kid));
        pc.c.u.op.kids.push(core::cell::Cell::from_mut(&mut *kid));
        pc.ic = ic;
        pc.ph = ph;
        &raw mut pc.c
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
unsafe fn doc_leaf_score(l: &CEvalLeaf, d: *mut RsDoc, kn: f32) -> f32 {
    unsafe {
        if !l.wide.is_null() {
            let tf = sift_doc_leaf_tf(d, l.node.cast::<SiftQNode>());
            if tf > 0 {
                let w = (&*leaf_weighed(l, opt_slice(l.wide, l.widelen.max(0) as usize))).w;
                return kern_bm25(w, tf.min(c_int::from(SIFT_MAX_TF)) as u8, kn);
            }
            return 0.0;
        }
        let mut best = 0.0f32;
        for &u_ptr in opt_slice(l.uniq, l.nuniq.max(0) as usize) {
            let u = &*u_ptr;
            let tf = sift_doc_term_tf(d, u.term, u.len);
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
unsafe fn doc_score(p: &CSiftPlan, d: *mut RsDoc) -> f32 {
    unsafe {
        let ntok = sift_doc_ntokens(d.as_ref()).min(c_int::from(SIFT_MAX_DL)).max(0) as u16;
        let kn = kern_knorm1(&p.bm, ntok);
        let mut score = 0.0f32;
        for l in opt_slice(p.leaves, p.nleaves.max(0) as usize) {
            if l.scoring && (l.phrase.is_null() || sift_doc_match(d, l.phrase.cast::<SiftQNode>())) {
                let lkn = if l.field != 0 && p.fscored {
                    let fdl = sift_doc_field_dl(d.as_mut(), c_int::from(l.field)).max(0) as u16;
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
pub(crate) unsafe fn doc_pass(p: &CSiftPlan, doc: *mut sift_abi::handles::Varlena, score: *mut f32) -> bool {
    let mut ptr = ptr::null();
    let mut len: c_int = 0;
    unsafe {
        let p = p;
        pos_text_slice(doc, &mut ptr, &mut len);
        let d = sift_doc_open(((&*p.st).analyzer.cast::<RsAnalyzer>()).as_ref(), ptr, len);
        for &q in opt_slice(p.queries, p.nqueries.max(0) as usize) {
            if !sift_doc_recheck(q.cast::<SiftQuery>(), d) {
                return false;
            }
        }
        if !score.is_null() && p.rescore {
            *score = doc_score(p, d);
        }
    }
    true
}
pub unsafe fn sift_plan_eval_doc(p: &CSiftPlan, doc: *mut sift_abi::handles::Varlena, score: &mut f32) -> bool {
    let mut ptr = ptr::null();
    let mut len: c_int = 0;
    unsafe {
        let p = p;
        pos_text_slice(doc, &mut ptr, &mut len);
        let d = sift_doc_open(((&*p.st).analyzer.cast::<RsAnalyzer>()).as_ref(), ptr, len);
        for &q in opt_slice(p.queries, p.nqueries.max(0) as usize) {
            if !sift_doc_match(d, (&*q).root.cast::<SiftQNode>()) {
                return false;
            }
        }
        *score = if p.scoring { doc_score(p, d) } else { 0.0 };
    }
    true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck(plan: *mut CSiftPlan, doc: *mut sift_abi::handles::Varlena) -> bool {
    unsafe { doc_pass(&*plan, doc.cast(), ptr::null_mut()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck_needed(plan: *const CSiftPlan) -> bool {
    unsafe { (&*plan).heap }
}
pub fn sift_plan_recheck_possible(plan: &CSiftPlan) -> bool {
    plan.nphr > 0 || plan.recheck
}
