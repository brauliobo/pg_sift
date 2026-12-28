use super::SiftCur;
use super::pos_api::{post_positions_rs, raise_r3_if_err};
use super::pos_driver::{sift_rs_phrase_filter_group, sift_rs_phrase_match_eval};
use super::pos_phrase::{SiftRsPosctxRankArgs, sift_rs_posctx_rank};
use crate::analyze::RsAnalyzer;
use crate::bm25_kern::SiftBm25;
use crate::consts::{SIFT_CUR_BUF, SIFT_SIMD_ALIGN};
use crate::eval_abi::{CEvalLeaf, CIterCurs, CPhraseCheck, CSiftPlan};
use crate::host::{bm25_raise, check_interrupts, pg_alloc, pg_alloc_aligned};
use crate::query_api::{
    sift_doc_leaf_tf, sift_doc_match, sift_doc_open, sift_doc_recheck, sift_doc_term_tf,
};
use crate::query_match::{RsDoc, sift_doc_field_dl, sift_doc_ntokens};
use crate::{SiftPosBuf, SiftQNode, SiftQuery};
use core::ffi::{c_int, c_void};
use core::fmt::Write as _;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TF};
use sift_pg_base::guard::opt_slice;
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
    kidp: [*mut SiftCur; 1],
    ic: *const CIterCurs,
    ph: c_int,
}
#[repr(C)]
struct PhrasePredCtx {
    ctx: *mut CPosCtx,
    ph: *const CPhraseCheck,
}
use crate::dispatch::pos_text_slice;
use crate::posting_api::{CSiftPostingCursor, sift_post_cursor};
use crate::wbind::scoring::leaf_weighed;
unsafe fn alloc_zero_array<T>(mcxt: *mut HostMemCtx, count: usize) -> *mut T {
    let mut raw = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { pg_alloc(mcxt, count * size_of::<T>(), true, false, &mut raw, &mut eb) };
    raise_r3_if_err(st, &eb);
    raw.cast::<T>()
}
#[inline]
pub(crate) unsafe fn posctx_group(
    c: *mut CPosCtx,
    leaf: c_int,
    pc: *mut c_void,
    g: *const SiftGrp,
) {
    let i = leaf as usize;
    unsafe {
        *(*c).pc.add(i) = pc;
        *(*c).g.add(i) = g;
        *(*c).wpage.add(i) = 0;
        *(*c).widx.add(i) = 0;
        *(*c).wrank.add(i) = 0;
    }
}
pub(crate) unsafe fn posctx_create(p: *mut CSiftPlan) -> *mut CPosCtx {
    unsafe {
        let (mcxt, n) = ((*p).mcxt, (*p).nleaves.max(1) as usize);
        {
            let c = alloc_zero_array::<CPosCtx>(mcxt, 1);
            (*c).plan = p;
            (*c).mcxt = mcxt;
            (*c).pc = alloc_zero_array::<*mut c_void>(mcxt, n);
            (*c).g = alloc_zero_array::<*const SiftGrp>(mcxt, n);
            (*c).wpage = alloc_zero_array::<c_int>(mcxt, n);
            (*c).widx = alloc_zero_array::<u32>(mcxt, n);
            (*c).wrank = alloc_zero_array::<u32>(mcxt, n);
            (*c).pb = alloc_zero_array::<SiftPosBuf>(mcxt, n);
            (*c).stamp = alloc_zero_array::<u64>(mcxt, n);
            for i in 0..n {
                (*(*c).pb.add(i)).mcxt = mcxt;
            }
            c
        }
    }
}
unsafe fn pm_get_pos_rs(
    arg: *mut c_void,
    leaf: c_int,
    v_out: *mut *const u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c = arg.cast::<CPosCtx>();
    let idx = leaf as usize;
    unsafe {
        if *(*c).stamp.add(idx) != (*c).doc {
            let g = *(*c).g.add(idx);
            let rank = sift_rs_posctx_rank(SiftRsPosctxRankArgs {
                pages: (*g).pages.as_ptr(),
                off_bytes: (*g).off,
                w: (*g).w,
                base: (*g).base,
                page: (*c).page,
                off: (*c).off,
                wpage_io: (*c).wpage.add(idx),
                widx_io: (*c).widx.add(idx),
                wrank_io: (*c).wrank.add(idx),
            });
            let st = post_positions_rs(*(*c).pc.add(idx), rank, (*c).pb.add(idx), &mut *err);
            crate::try_status!(st);
            *(*c).stamp.add(idx) = (*c).doc;
        }
        let pb = (*c).pb.add(idx);
        *v_out = (*pb).v;
        *n_out = (*pb).n;
    }
    SiftStatus::Ok
}
unsafe fn phrase_match_rs(
    c: *mut CPosCtx,
    ph: &CPhraseCheck,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if let Err(st) = check_interrupts(err) {
        return st;
    }
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_phrase_match_eval(
                c.cast(),
                ph.nterms,
                ph.order,
                ph.leaf,
                ph.offs,
                Some(pm_get_pos_rs),
                ok_out,
            )
        })
    }
}
pub(crate) unsafe fn phrases_hold(c: *mut CPosCtx, s: c_int, page: c_int, off: c_int) -> bool {
    let mut eb = SiftErrBuf::default();
    unsafe {
        let p = (*c).plan;
        (*c).doc = (*c).doc.wrapping_add(1);
        (*c).page = page;
        (*c).off = off;
        let nphr = (*p).nphr;
        let phrases = crate::guard::opt_slice((*p).phr, nphr.max(0) as usize);
        for (i, ph) in phrases.iter().enumerate() {
            if ph.required && *(*p).phok.add((s * nphr) as usize + i) {
                let mut ok = false;
                let st = phrase_match_rs(c, ph, &mut ok, &mut eb);
                raise_r3_if_err(st, &eb);
                if !ok {
                    return false;
                }
            }
        }
    }
    true
}
unsafe extern "C" fn phrase_pred_rs(
    arg: *mut c_void,
    page: c_int,
    off: c_int,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let pc = arg.cast::<PhrasePredCtx>();
    unsafe {
        let ctx = (*pc).ctx;
        (*ctx).doc = (*ctx).doc.wrapping_add(1);
        (*ctx).page = page;
        (*ctx).off = off;
        let mut matched = false;
        let st = phrase_match_rs(ctx, &*((*pc).ph), &mut matched, &mut *err);
        *ok = matched;
        st
    }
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
        let mut f = BufFmt {
            b: &mut tmp,
            pos: 0,
        };
        let _ = write!(
            f,
            "sift: a phrase term is not positioned at superblock {gid}"
        );
        f.pos
    };
    let mut eb = SiftErrBuf::default();
    eb.status = SiftStatus::ErrInvariant as u32;
    eb.msg[..len].copy_from_slice(&tmp[..len]);
    eb.msg_len = len as u32;
    unsafe { bm25_raise(SiftStatus::ErrInvariant, &eb) };
}
unsafe fn phrase_group(pc: *mut PhraseCur, g: *const SiftGrp) -> bool {
    let mut matched = false;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        let ctx = (*(*pc).ic).pos.cast::<CPosCtx>();
        let ph = (*(*ctx).plan).phr.add((*pc).ph as usize);
        for &leaf in crate::guard::opt_slice((*ph).leaf, (*ph).nterms as usize) {
            let tc = *(*(*(*pc).ic).leafpc.add(leaf as usize));
            let cur = sift_post_cursor(tc.cast::<CSiftPostingCursor>());
            if (*cur).state != 1 || (*cur).g.gid != (*g).gid {
                raise_phrase_invariant((*g).gid);
            }
            posctx_group(ctx, leaf, tc, &raw const (*cur).g);
        }
        let mut pctx = PhrasePredCtx { ctx, ph };
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_phrase_filter_group(
                g,
                (*pc).c.buf,
                Some(phrase_pred_rs),
                (&raw mut pctx).cast(),
                &raw mut (*pc).c.g,
                &mut matched,
            )
        })
    };
    raise_r3_if_err(st, &eb);
    matched
}
unsafe extern "C" fn phrase_seek(c: *mut SiftCur, mut target: u32) -> *const SiftGrp {
    let pc = c.cast::<PhraseCur>();
    unsafe {
        if (*c).state == 2 {
            return ptr::null();
        }
        if (*c).state == 1 && (*c).g.gid >= target {
            return &raw const (*c).g;
        }
        let kid = (*pc).kidp[0];
        let Some(seek_fn) = (*kid).seek else {
            (*c).state = 2;
            return ptr::null();
        };
        loop {
            let g = seek_fn(kid, target);
            if g.is_null() {
                break;
            }
            let mut eb = SiftErrBuf::default();
            if let Err(st) = check_interrupts(&mut eb) {
                raise_r3_if_err(st, &eb);
            }
            if phrase_group(pc, g) {
                (*c).state = 1;
                return &raw const (*c).g;
            }
            target = (*g).gid.wrapping_add(1);
        }
        (*c).state = 2;
        ptr::null()
    }
}
pub(crate) unsafe fn phrase_cursor(
    p: *mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut SiftCur,
    ic: *const CIterCurs,
    cx: *mut HostMemCtx,
) -> *mut SiftCur {
    unsafe {
        let phok = *(*p).phok.add((s * (*p).nphr + ph) as usize);
        if kid.is_null() || ic.is_null() || !phok {
            return if (*(*p).phr.add(ph as usize)).exclude {
                ptr::null_mut()
            } else {
                kid
            };
        }
        let pc = alloc_zero_array::<PhraseCur>(cx, 1);
        let mut buf = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc_aligned(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN, false, &mut buf, &mut eb);
        raise_r3_if_err(st, &eb);
        (*pc).c.seek = Some(phrase_seek);
        (*pc).c.buf = buf.cast::<u8>();
        (*pc).c.ub1 = 255;
        (*pc).kidp[0] = kid;
        (*pc).c.u.op.kid = (*pc).kidp.as_mut_ptr();
        (*pc).c.u.op.k = 1;
        (*pc).ic = ic;
        (*pc).ph = ph;
        &raw mut (*pc).c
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
                let w = (*leaf_weighed(l, opt_slice(l.wide, l.widelen.max(0) as usize))).w;
                return kern_bm25(w, tf.min(c_int::from(SIFT_MAX_TF)) as u8, kn);
            }
            return 0.0;
        }
        let mut best = 0.0f32;
        for j in 0..l.nuniq.max(0) as usize {
            let u = &*(*l.uniq.add(j));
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
unsafe fn doc_score(p: *mut CSiftPlan, d: *mut RsDoc) -> f32 {
    unsafe {
        let ntok = sift_doc_ntokens(d).min(c_int::from(SIFT_MAX_DL)).max(0) as u16;
        let kn = kern_knorm1(&(*p).bm, ntok);
        let mut score = 0.0f32;
        for i in 0..(*p).nleaves.max(0) as usize {
            let l = &*(*p).leaves.add(i);
            if l.scoring && (l.phrase.is_null() || sift_doc_match(d, l.phrase.cast::<SiftQNode>()))
            {
                let lkn = if l.field != 0 && (*p).fscored {
                    let fdl = sift_doc_field_dl(d, c_int::from(l.field)).max(0) as u16;
                    kern_knorm1(&(*p).bmf[(l.field - 1) as usize], fdl)
                } else {
                    kn
                };
                score += doc_leaf_score(l, d, lkn);
            }
        }
        score
    }
}
pub(crate) unsafe fn doc_pass(
    p: *mut CSiftPlan,
    doc: *mut sift_abi::handles::Varlena,
    score: *mut f32,
) -> bool {
    let mut ptr = ptr::null();
    let mut len: c_int = 0;
    unsafe {
        pos_text_slice(doc, &mut ptr, &mut len);
        let d = sift_doc_open((*(*p).st).analyzer.cast::<RsAnalyzer>(), ptr, len);
        for i in 0..(*p).nqueries.max(0) as usize {
            if !sift_doc_recheck((*(*p).queries.add(i)).cast::<SiftQuery>(), d) {
                return false;
            }
        }
        if !score.is_null() && (*p).rescore {
            *score = doc_score(p, d);
        }
    }
    true
}
pub unsafe fn sift_plan_eval_doc(
    p: *mut CSiftPlan,
    doc: *mut sift_abi::handles::Varlena,
    score: &mut f32,
) -> bool {
    let mut ptr = ptr::null();
    let mut len: c_int = 0;
    unsafe {
        pos_text_slice(doc, &mut ptr, &mut len);
        let d = sift_doc_open((*(*p).st).analyzer.cast::<RsAnalyzer>(), ptr, len);
        for i in 0..(*p).nqueries.max(0) as usize {
            let q = *(*p).queries.add(i);
            if !sift_doc_match(d, (*q).root.cast::<SiftQNode>()) {
                return false;
            }
        }
        *score = if (*p).scoring { doc_score(p, d) } else { 0.0 };
    }
    true
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck(
    plan: *mut CSiftPlan,
    doc: *mut sift_abi::handles::Varlena,
) -> bool {
    unsafe { doc_pass(plan, doc.cast(), ptr::null_mut()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck_needed(plan: *const CSiftPlan) -> bool {
    unsafe { (*plan).heap }
}
pub fn sift_plan_recheck_possible(plan: &CSiftPlan) -> bool {
    plan.nphr > 0 || plan.recheck
}
