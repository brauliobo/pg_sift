//! Direct C-ABI entrypoints for BM25 phrase evaluation and document scoring/recheck
//! (replaces section 3 of `src/bm25/bridge/pos.c`).

use core::ffi::{c_char, c_int, c_void};
use core::fmt::Write as _;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TF};

use crate::bm25_engine::analyze::RsAnalyzer;
use crate::bm25_engine::query_api::{
    sift_doc_leaf_tf, sift_doc_match, sift_doc_open, sift_doc_recheck, sift_doc_term_tf,
};
use crate::bm25_engine::query_match::{RsDoc, sift_doc_field_dl, sift_doc_ntokens};
use crate::bm25_engine::{SiftPosBuf, SiftQNode, SiftQuery};
use crate::bm25_simd::SiftGrp;
use crate::r3_bm25_ffi::eval_abi::{CEvalLeaf, CIterCurs, CPhraseCheck, CSiftPlan};
use crate::r3_bm25_ffi::host::{
    bm25_raise, check_interrupts, r3_host_alloc, r3_host_alloc_aligned,
};
use crate::simd_ffi::bm25_kern::SiftBm25;

use super::pos_api::{post_positions_rs, raise_r3_if_err};
use super::pos_driver::{sift_rs_phrase_filter_group, sift_rs_phrase_match_eval};
use super::pos_phrase::sift_rs_posctx_rank;
use super::{SIFT_GRP_BYTES, SiftCur};

const SIFT_CUR_BUF: usize = 2 * SIFT_GRP_BYTES;
const SIFT_SIMD_ALIGN: usize = 64;

/// C-ABI mirror of `PosCtx` in `src/bm25/eval/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPosCtx {
    pub plan: *const CSiftPlan,
    pub mcxt: *mut c_void,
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

use crate::flip1_bm25::posting_api::{CSiftPostingCursor, sift_post_cursor};

use crate::r3_bm25_ffi::host_ops::r3_pos_text_slice;

use crate::r3_bm25_ffi::wbind::scoring::leaf_weighed;

unsafe fn alloc_zero_array<T>(mcxt: *mut c_void, count: usize) -> *mut T {
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates zeroed array in `mcxt`.
    let st = unsafe { r3_host_alloc(mcxt, count * size_of::<T>(), true, false, &mut raw, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_r3_if_err(st, &eb) };
    raw.cast::<T>()
}

/// Binds leaf `leaf` to `(pc, g)` in `CPosCtx` (matching `posctx_group` in `bm25/eval/int.h`).
#[inline]
pub(crate) unsafe fn posctx_group(
    c: *mut CPosCtx,
    leaf: c_int,
    pc: *mut c_void,
    g: *const SiftGrp,
) {
    let i = leaf as usize;
    // SAFETY: `c` and its arrays are valid for `leaf`.
    unsafe {
        *(*c).pc.add(i) = pc;
        *(*c).g.add(i) = g;
        *(*c).wpage.add(i) = 0;
        *(*c).widx.add(i) = 0;
        *(*c).wrank.add(i) = 0;
    }
}

/// Allocates a `PosCtx` for `p` (`posctx_create`).
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posctx_create(p: *mut CSiftPlan) -> *mut CPosCtx {
    // SAFETY: `p` is valid.
    let (mcxt, n) = unsafe { ((*p).mcxt, (*p).nleaves.max(1) as usize) };
    // SAFETY: allocates `CPosCtx` and its per-leaf arrays in `mcxt`.
    unsafe {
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
            (*(*c).pb.add(i)).mcxt = mcxt.cast();
        }
        c
    }
}

unsafe extern "C" fn pm_get_pos_rs(
    arg: *mut c_void,
    leaf: c_int,
    v_out: *mut *const u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let c = arg.cast::<CPosCtx>();
    let idx = leaf as usize;
    // SAFETY: `c` and its leaf arrays are valid for `idx`.
    unsafe {
        if *(*c).stamp.add(idx) != (*c).doc {
            let g = *(*c).g.add(idx);
            let rank = sift_rs_posctx_rank(
                (*g).pages.as_ptr(),
                (*g).off,
                (*g).w,
                (*g).base,
                (*c).page,
                (*c).off,
                (*c).wpage.add(idx),
                (*c).widx.add(idx),
                (*c).wrank.add(idx),
            );
            let st = post_positions_rs(*(*c).pc.add(idx), rank, (*c).pb.add(idx), err);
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
    ph: *const CPhraseCheck,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if let Err(st) = check_interrupts(err) {
        return st;
    }
    // SAFETY: `c` and `ph` are valid.
    unsafe {
        sift_rs_phrase_match_eval(
            c.cast::<c_void>(),
            (*ph).nterms,
            (*ph).order,
            (*ph).leaf,
            (*ph).offs,
            Some(pm_get_pos_rs),
            ok_out,
            err,
        )
    }
}

/// Checks whether all required phrases of segment `s` hold at `(page, off)` (`phrases_hold`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn phrases_hold(c: *mut CPosCtx, s: c_int, page: c_int, off: c_int) -> bool {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `c` and `(*c).plan` are valid.
    unsafe {
        let p = (*c).plan;
        (*c).doc = (*c).doc.wrapping_add(1);
        (*c).page = page;
        (*c).off = off;
        let nphr = (*p).nphr;
        for i in 0..nphr {
            let ph = (*p).phr.add(i as usize);
            if (*ph).required && *(*p).phok.add((s * nphr + i) as usize) {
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
    // SAFETY: `pc` and its `ctx`/`ph` pointers are valid.
    unsafe {
        let ctx = (*pc).ctx;
        (*ctx).doc = (*ctx).doc.wrapping_add(1);
        (*ctx).page = page;
        (*ctx).off = off;
        let mut matched = false;
        let st = phrase_match_rs(ctx, (*pc).ph, &mut matched, err);
        *ok = matched;
        st
    }
}

unsafe fn raise_phrase_invariant(gid: u32) -> ! {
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
    let mut eb = SiftErrBuf::zeroed();
    eb.status = SiftStatus::ErrInvariant as u32;
    eb.msg[..len].copy_from_slice(&tmp[..len]);
    eb.msg_len = len as u32;
    // SAFETY: zero live `Drop` locals; `bm25_raise` diverges.
    unsafe { bm25_raise(SiftStatus::ErrInvariant, &eb) };
}

unsafe fn phrase_group(pc: *mut PhraseCur, g: *const SiftGrp) -> bool {
    let mut matched = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `pc`, `ic`, `pos`, and `plan` are valid.
    let st = unsafe {
        let ctx = (*(*pc).ic).pos.cast::<CPosCtx>();
        let ph = (*(*ctx).plan).phr.add((*pc).ph as usize);
        for i in 0..(*ph).nterms as usize {
            let leaf = *(*ph).leaf.add(i) as usize;
            let tc = *(*(*(*pc).ic).leafpc.add(leaf));
            let cur = sift_post_cursor(tc.cast::<CSiftPostingCursor>());
            if (*cur).state != 1 || (*cur).g.gid != (*g).gid {
                raise_phrase_invariant((*g).gid);
            }
            *(*ctx).pc.add(leaf) = tc;
            *(*ctx).g.add(leaf) = &raw const (*cur).g;
            *(*ctx).wpage.add(leaf) = 0;
            *(*ctx).widx.add(leaf) = 0;
            *(*ctx).wrank.add(leaf) = 0;
        }
        let mut pctx = PhrasePredCtx { ctx, ph };
        sift_rs_phrase_filter_group(
            g,
            (*pc).c.buf,
            Some(phrase_pred_rs),
            (&raw mut pctx).cast::<c_void>(),
            &raw mut (*pc).c.g,
            &mut matched,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { raise_r3_if_err(st, &eb) };
    matched
}

unsafe extern "C" fn phrase_seek(c: *mut SiftCur, mut target: u32) -> *const SiftGrp {
    let pc = c.cast::<PhraseCur>();
    // SAFETY: `c` is a `PhraseCur`.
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
            let mut eb = SiftErrBuf::zeroed();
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

/// Creates a phrase-filtering cursor (`phrase_cursor`).
///
/// # Safety
/// `p` and `cx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn phrase_cursor(
    p: *mut CSiftPlan,
    s: c_int,
    ph: c_int,
    kid: *mut SiftCur,
    ic: *const CIterCurs,
    cx: *mut c_void,
) -> *mut SiftCur {
    // SAFETY: `p` is valid.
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
        let mut buf: *mut c_void = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = r3_host_alloc_aligned(cx, SIFT_CUR_BUF, SIFT_SIMD_ALIGN, false, &mut buf, &mut eb);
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
    if !l.wide.is_null() {
        // SAFETY: `d` and `l.node` are valid.
        let tf = unsafe { sift_doc_leaf_tf(d, l.node.cast::<SiftQNode>()) };
        if tf > 0 {
            // SAFETY: `l` and `l.wide[..l.widelen]` are valid.
            let w = unsafe { (*leaf_weighed(l, l.wide, l.widelen)).w };
            return kern_bm25(w, tf.min(c_int::from(SIFT_MAX_TF)) as u8, kn);
        }
        return 0.0;
    }
    let mut best = 0.0f32;
    for j in 0..l.nuniq.max(0) as usize {
        // SAFETY: `l.uniq[..l.nuniq]` holds valid `CLeafTerm` pointers.
        let u = unsafe { &*(*l.uniq.add(j)) };
        // SAFETY: `d` and `u.term[..u.len]` are valid.
        let tf = unsafe { sift_doc_term_tf(d, u.term, u.len) };
        if tf > 0 {
            let sc = kern_bm25(u.w, tf.min(c_int::from(SIFT_MAX_TF)) as u8, kn);
            if sc > best {
                best = sc;
            }
        }
    }
    best
}

unsafe fn doc_score(p: *mut CSiftPlan, d: *mut RsDoc) -> f32 {
    // SAFETY: `p` and `d` are valid.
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

/// Rechecks `doc` against `p` and optionally rescores (`doc_pass`).
///
/// # Safety
/// `p` and `doc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn doc_pass(p: *mut CSiftPlan, doc: *mut c_void, score: *mut f32) -> bool {
    let mut ptr: *const c_char = ptr::null();
    let mut len: c_int = 0;
    // SAFETY: `p` and `doc` are valid.
    unsafe {
        r3_pos_text_slice(doc, &mut ptr, &mut len);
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

/// Evaluates `p` against raw `doc` text and writes `*score` (`sift_plan_eval_doc`).
///
/// # Safety
/// `p`, `doc`, and `score` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_eval_doc(
    p: *mut CSiftPlan,
    doc: *mut c_void,
    score: *mut f32,
) -> bool {
    let mut ptr: *const c_char = ptr::null();
    let mut len: c_int = 0;
    // SAFETY: `p`, `doc`, and `score` are valid.
    unsafe {
        r3_pos_text_slice(doc, &mut ptr, &mut len);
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

/// Rechecks `doc` without rescoring (`sift_plan_recheck`).
///
/// # Safety
/// `plan` and `doc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck(plan: *mut CSiftPlan, doc: *mut c_void) -> bool {
    // SAFETY: delegates to `doc_pass`.
    unsafe { doc_pass(plan, doc, ptr::null_mut()) }
}

/// Returns whether heap recheck is needed (`sift_plan_recheck_needed`).
///
/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck_needed(plan: *const CSiftPlan) -> bool {
    // SAFETY: `plan` is valid.
    unsafe { (*plan).heap }
}

/// Returns whether heap recheck may be needed (`sift_plan_recheck_possible`).
///
/// # Safety
/// `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_recheck_possible(plan: *const CSiftPlan) -> bool {
    // SAFETY: `plan` is valid.
    unsafe { (*plan).nphr > 0 || (*plan).recheck }
}
