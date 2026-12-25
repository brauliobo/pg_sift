//! Direct C-ABI entrypoints for BM25 evaluator, plan binding, export, field params,
//! and planner estimation (replaces public trampolines of `src/bm25/bridge/eval_host.c`
//! and eval/fields section of `src/bm25/bridge/eval_par_host.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::check_r3;
use crate::flip1_bm25::SiftTermInfo;
use crate::flip1_bm25::fielddl_api::{sift_seg_field_avgdl_ref, sift_seg_live_field_sums};
use crate::r3_bm25_ffi::count::{
    sift_rs_r3_eval_count_grouped, sift_rs_r3_eval_count_ranges, sift_rs_r3_eval_pages,
};
use crate::r3_bm25_ffi::eval::{
    sift_rs_r3_plan_bind, sift_rs_r3_state_open_dir, sift_rs_r3_state_query,
    sift_rs_r3_state_query_any, sift_state_close,
};
use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CEvalNode, CSharedBind, CSiftIndexState, CSiftMatchIter, CSiftPageMatch, CSiftPlan,
    CSiftQuery, CSiftTidBridge, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_OR,
};
use crate::r3_bm25_ffi::host::{
    host_alloc_arr_checked, host_in_temp_mcxt, r3_host_alloc, r3_host_check_stack,
    r3_host_mcxt_current, r3_host_pfree,
};
use crate::r3_bm25_ffi::iter::{sift_rs_r3_iter_begin, sift_rs_r3_iter_next};
use crate::r3_bm25_ffi::kernels::{sift_kern_bm25_init, sift_kern_ub_weight};
use crate::r3_bm25_ffi::liveness::sift_rs_r3_seg_live_totals;
use crate::r3_bm25_ffi::prefix::sift_rs_r3_prefix_union_build;
use crate::r3_bm25_ffi::seg_abi::{
    CSiftScoreRef, CSiftSegment, SIFT_MAX_FIELDS, r3_seg_sr_release,
};
use crate::r3_bm25_ffi::segment::sift_rs_r3_seg_nfields;
use crate::r3_bm25_ffi::wbind::{
    sift_rs_r3_dir_export, sift_rs_r3_index_dir_export, sift_rs_r3_plan_export,
    sift_rs_r3_state_open_shared,
};
use crate::tbc_rest_ffi::bm25_eval_par::{
    CEstimate, sift_rs_eval_field_avgs, sift_rs_eval_leaf_prob,
};

const SIFT_BIND_CAPPED: c_int = 0x02;

/// C-ABI mirror of `SiftQuerySrc` in `src/bm25/eval/eval.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftQuerySrc {
    pub texts: *mut *mut c_void,
    pub ntexts: c_int,
    pub any: bool,
}

/// C-ABI mirror of `SiftEstimate` in `src/bm25/eval/eval.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftEstimate {
    pub docs: f64,
    pub postings: f64,
    pub terms: f64,
    pub range_terms: f64,
    pub ndocs: f64,
}

use crate::r3_bm25_ffi::host_ops::io_ops::r3_host_dir_version;
use crate::r3_bm25_ffi::host_ops::r3_pos_text_slice;

/* ---- Eval public C-ABI entrypoints ---- */

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_union_build(
    seg: *mut CSiftSegment,
    m: *mut c_void,
    ref_p: *const CSiftScoreRef,
    scoring: bool,
    min_bound: c_int,
    sb_lo: u32,
    sb_hi: u32,
    mcxt: *mut c_void,
    info: *mut SiftTermInfo,
    left_out: *mut u8,
    nterms_out: *mut u64,
) -> *const u8 {
    let mut b: *const u8 = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust prefix union builder.
    let st = unsafe {
        sift_rs_r3_prefix_union_build(
            seg, m, ref_p, scoring, min_bound, sb_lo, sb_hi, mcxt, info, left_out, nterms_out,
            &mut b, &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    b
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_begin(plan: *mut CSiftPlan) -> *mut CSiftMatchIter {
    let mut it: *mut CSiftMatchIter = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust iterator begin.
    let st = unsafe { sift_rs_r3_iter_begin(plan, false, &mut it, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    it
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_iter_next(it: *mut CSiftMatchIter, out: *mut CSiftPageMatch) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust iterator next.
    let st = unsafe { sift_rs_r3_iter_next(it, out, &mut ok, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    ok
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_eval_pages(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::r3_bm25_ffi::seg_abi::CItemPointerData,
            bool,
            *mut *mut c_void,
        ) -> bool,
    >,
    arg: *mut c_void,
    fn_cb: Option<unsafe extern "C" fn(*mut c_void, u32, *const u64)>,
    fnarg: *mut c_void,
) -> i64 {
    let mut n: i64 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust page evaluator.
    let st = unsafe {
        sift_rs_r3_eval_pages(
            plan,
            vis,
            verify,
            arg,
            fn_cb,
            None,
            fnarg,
            None,
            ptr::null_mut(),
            false,
            &mut n,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_eval_pages_ranges(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::r3_bm25_ffi::seg_abi::CItemPointerData,
            bool,
            *mut *mut c_void,
        ) -> bool,
    >,
    arg: *mut c_void,
    fn_cb: Option<unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool>,
    fnarg: *mut c_void,
    next: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>,
    next_arg: *mut c_void,
) -> i64 {
    let mut n: i64 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust range page evaluator.
    let st = unsafe {
        sift_rs_r3_eval_pages(
            plan, vis, verify, arg, None, fn_cb, fnarg, next, next_arg, true, &mut n, &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_eval_count_ranges(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::r3_bm25_ffi::seg_abi::CItemPointerData,
            bool,
            *mut *mut c_void,
        ) -> bool,
    >,
    arg: *mut c_void,
    next: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>,
    next_arg: *mut c_void,
) -> i64 {
    let mut n: i64 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust range counter.
    let st = unsafe {
        sift_rs_r3_eval_count_ranges(plan, vis, verify, arg, next, next_arg, &mut n, &mut eb)
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_eval_count(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    verify: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut crate::r3_bm25_ffi::seg_abi::CItemPointerData,
            bool,
            *mut *mut c_void,
        ) -> bool,
    >,
    arg: *mut c_void,
) -> i64 {
    // SAFETY: delegates to `sift_eval_count_ranges`.
    unsafe { sift_eval_count_ranges(plan, vis, verify, arg, None, ptr::null_mut()) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_eval_count_grouped(
    plan: *mut CSiftPlan,
    vis: *mut c_void,
    gcols: *const c_int,
    ngcols: c_int,
    verify: unsafe extern "C" fn(
        *mut c_void,
        *mut crate::r3_bm25_ffi::seg_abi::CItemPointerData,
        bool,
        *mut *mut c_void,
        *mut i64,
        *mut u8,
    ) -> bool,
    arg: *mut c_void,
    gc: *mut c_void,
) -> i64 {
    let mut n: i64 = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust grouped counter.
    let st = unsafe {
        sift_rs_r3_eval_count_grouped(
            plan,
            vis,
            gcols,
            ngcols,
            verify,
            arg,
            gc.cast(),
            &mut n,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    n
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open_dir(
    index: *mut c_void,
    mcxt: *mut c_void,
    dir: *const c_void,
) -> *mut CSiftIndexState {
    let mut s: *mut CSiftIndexState = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust state opener.
    let st = unsafe { sift_rs_r3_state_open_dir(index, mcxt, dir, &mut s, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    s
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open(
    index: *mut c_void,
    mcxt: *mut c_void,
) -> *mut CSiftIndexState {
    // SAFETY: delegates to `sift_state_open_dir`.
    unsafe { sift_state_open_dir(index, mcxt, ptr::null()) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_query(
    st_in: *mut CSiftIndexState,
    q: *const c_char,
    len: c_int,
) -> *mut CSiftQuery {
    let mut r: *mut CSiftQuery = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust query parser/analyzer.
    let st = unsafe { sift_rs_r3_state_query(st_in, q, len, &mut r, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    r
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_query_any(
    st_in: *mut CSiftIndexState,
    texts: *const *mut c_void,
    n: c_int,
) -> *mut CSiftQuery {
    let mut r: *mut CSiftQuery = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust ANY-query parser/analyzer.
    let st = unsafe { sift_rs_r3_state_query_any(st_in, texts, n, &mut r, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    r
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_bind(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
) -> *mut CSiftPlan {
    let mut p: *mut CSiftPlan = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust plan binder.
    let st = unsafe {
        sift_rs_r3_plan_bind(
            st_in,
            queries,
            nqueries,
            flags,
            ptr::null(),
            ptr::null(),
            &mut p,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    p
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_bind_bridge(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
    bridge: *const CSiftTidBridge,
) -> *mut CSiftPlan {
    let mut p: *mut CSiftPlan = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust plan binder.
    let st = unsafe {
        sift_rs_r3_plan_bind(
            st_in,
            queries,
            nqueries,
            flags,
            ptr::null(),
            bridge,
            &mut p,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    p
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_bind_shared(
    st_in: *mut CSiftIndexState,
    queries: *mut *mut CSiftQuery,
    nqueries: c_int,
    flags: c_int,
    shared: *const c_void,
) -> *mut CSiftPlan {
    let mut p: *mut CSiftPlan = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust plan binder.
    let st = unsafe {
        sift_rs_r3_plan_bind(
            st_in,
            queries,
            nqueries,
            flags,
            shared,
            ptr::null(),
            &mut p,
            &mut eb,
        )
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    p
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_export(p: *const CSiftPlan, len: *mut usize) -> *mut c_void {
    let mut r: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust plan exporter.
    let st = unsafe { sift_rs_r3_plan_export(p, len, &mut r, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    r
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_export(dir: *const c_void, len: *mut usize) -> *mut c_void {
    let mut r: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust dir exporter.
    let st = unsafe { sift_rs_r3_dir_export(dir, len, &mut r, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    r
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_dir_export(index: *mut c_void, len: *mut usize) -> *mut c_void {
    let mut r: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust index dir exporter.
    let st = unsafe { sift_rs_r3_index_dir_export(index, len, &mut r, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    r
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_state_open_shared(
    index: *mut c_void,
    mcxt: *mut c_void,
    shared: *const c_void,
) -> *mut CSiftIndexState {
    let mut s: *mut CSiftIndexState = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust shared state opener.
    let st = unsafe { sift_rs_r3_state_open_shared(index, mcxt, shared, &mut s, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    s
}

/* ---- Eval fields & probability estimation (`bm25/eval/fields.c`) ---- */

pub(crate) unsafe fn bind_field_totals_rs(
    p: *mut CSiftPlan,
    shared: *const c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: aggregates live per-field sums across all segments of `p`.
    unsafe {
        if !(*p).scoring || (*p).fmask == 0 {
            return SiftStatus::Ok;
        }
        if !shared.is_null() {
            let h = shared.cast::<CSharedBind>();
            (*p).seg_fdocs = (*h).seg_fdocs;
            (*p).seg_fsum = (*h).seg_fsum;
            return SiftStatus::Ok;
        }
        for s in 0..((*p).nsegs as usize) {
            let seg = (*(*p).seg.add(s)).cast::<CSiftSegment>();
            let mut nf: c_int = 0;
            let st1 = sift_rs_r3_seg_nfields(seg, &mut nf, eb);
            if st1 != SiftStatus::Ok {
                return st1;
            }
            if nf == 0 {
                r3_seg_sr_release(&raw mut (*seg).sr);
                continue;
            }
            let mut sums = [0u64; SIFT_MAX_FIELDS];
            let mut n: u64 = 0;
            let mut sum_dl: u64 = 0;
            sift_seg_live_field_sums(seg, sums.as_mut_ptr());
            let st2 = sift_rs_r3_seg_live_totals(seg, &mut n, &mut sum_dl, eb);
            r3_seg_sr_release(&raw mut (*seg).sr);
            if st2 != SiftStatus::Ok {
                return st2;
            }
            (*p).seg_fdocs += n;
            for (f, &sum_f) in sums.iter().enumerate().take(nf as usize) {
                (*p).seg_fsum[f] += sum_f;
            }
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind_field_totals(p: *mut CSiftPlan, shared: *const c_void) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { bind_field_totals_rs(p, shared, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bind_field_params(p: *mut CSiftPlan, k1: f32, b: f32) {
    let mut avgs = [0.0f32; SIFT_MAX_FIELDS];
    // SAFETY: computes field avgdls and initializes per-field BM25 parameter structs.
    unsafe {
        (*p).fscored = sift_rs_eval_field_avgs(
            (*p).seg_fdocs,
            (*p).wbuf_fdocs,
            (*p).nfields,
            (*p).seg_fsum.as_ptr(),
            (*p).wbuf_fsum.as_ptr(),
            avgs.as_mut_ptr(),
        );
        for (f, &avg) in avgs.iter().enumerate().take((*p).nfields as usize) {
            if (((*p).fmask >> f) & 1) != 0 {
                sift_kern_bm25_init((&raw mut (*p).bmf[f]).cast(), k1, b, avg);
            }
        }
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_leaf_ub_weight(
    p: *const CSiftPlan,
    l: *const CEvalLeaf,
    s: c_int,
    weight: f32,
) -> f32 {
    // SAFETY: computes quantized upper-bound weight for leaf `l` in segment `s`.
    unsafe {
        let seg = (*(*p).seg.add(s as usize)).cast::<CSiftSegment>();
        let mut avg = (*p).stats.avgdl;
        let mut ref_v = f64::from((*(*seg).hdr).avgdl_ref);
        if (*l).field != 0 {
            let mut nf: c_int = 0;
            let mut eb = SiftErrBuf::zeroed();
            check_r3(sift_rs_r3_seg_nfields(seg, &mut nf, &mut eb), &eb);
            if nf >= c_int::from((*l).field) {
                let fi = usize::from((*l).field) - 1;
                avg = f64::from((*p).bmf[fi].avgdl);
                ref_v = f64::from(sift_seg_field_avgdl_ref(seg, fi as c_int));
            }
        }
        sift_kern_ub_weight(
            weight,
            avg,
            if ref_v > 0.0 { ref_v } else { 1.0 },
            (*p).nleaves,
        )
    }
}

unsafe fn leaf_prob(p: *const CSiftPlan, l: *const CEvalLeaf, est: *mut CEstimate) -> f64 {
    // SAFETY: gathers per-segment ldfs and calls `sift_rs_eval_leaf_prob`.
    unsafe {
        let nsegs = (*p).nsegs as usize;
        let mut total: usize = 0;
        for s in 0..nsegs {
            total += (*(*l).nterms.add(s)) as usize;
        }
        let mut stack_ldfs = [0u32; 64];
        let mut heap_raw: *mut c_void = ptr::null_mut();
        let ldfs = if total <= 64 {
            stack_ldfs.as_mut_ptr()
        } else {
            let mut eb = SiftErrBuf::zeroed();
            let st = r3_host_alloc(
                r3_host_mcxt_current(),
                total * size_of::<u32>(),
                false,
                false,
                &mut heap_raw,
                &mut eb,
            );
            check_r3(st, &eb);
            heap_raw.cast::<u32>()
        };
        let mut off = 0usize;
        for s in 0..nsegs {
            let nt = (*(*l).nterms.add(s)) as usize;
            let terms = *(*l).terms.add(s);
            for i in 0..nt {
                *ldfs.add(off) = (*terms.add(i)).info.ldf;
                off += 1;
            }
        }
        let res = sift_rs_eval_leaf_prob(
            (*p).stats.ndocs,
            (*l).nterms,
            (*p).nsegs,
            ldfs,
            (*l).tail_none,
            (*l).tail_postings,
            (*l).tail_terms,
            est,
        );
        if !heap_raw.is_null() {
            r3_host_pfree(heap_raw);
        }
        res
    }
}

unsafe fn node_prob(p: *const CSiftPlan, n: *const CEvalNode, est: *mut CEstimate) -> f64 {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: checks stack depth before recursing through plan tree.
    let st = unsafe { r3_host_check_stack(&mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    // SAFETY: `p` and `n` are valid.
    unsafe {
        match (*n).kind {
            EN_ALL => 1.0,
            EN_LEAF => leaf_prob(p, (*p).leaves.add((*n).leaf as usize), est),
            EN_NOT => 1.0 - node_prob(p, *(*n).child, est),
            EN_AND => {
                let mut prob = 1.0;
                for i in 0..((*n).nchild as usize) {
                    prob *= node_prob(p, *(*n).child.add(i), est);
                }
                prob
            }
            EN_OR => {
                let mut prob = 0.0;
                for i in 0..((*n).nchild as usize) {
                    prob = 1.0 - (1.0 - prob) * (1.0 - node_prob(p, *(*n).child.add(i), est));
                }
                prob
            }
            _ => 0.0,
        }
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_dir_version(p: *const CSiftPlan) -> u32 {
    // SAFETY: reads `p->st->dir->version` via host accessor.
    unsafe { r3_host_dir_version((*(*p).st).dir) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_docs(p: *const CSiftPlan) -> f64 {
    let mut e = CEstimate {
        postings: 0.0,
        terms: 0.0,
        range_terms: 0.0,
    };
    // SAFETY: `p` is valid.
    unsafe { node_prob(p, (*p).root, &mut e) * (*p).stats.ndocs }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_est_postings(plan: *const CSiftPlan) -> f64 {
    let mut e = CEstimate {
        postings: 0.0,
        terms: 0.0,
        range_terms: 0.0,
    };
    // SAFETY: `plan` is valid.
    unsafe {
        let _ = node_prob(plan, (*plan).root, &mut e);
    }
    e.postings
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_eval_estimate_src(
    index: *mut c_void,
    srcs: *const CSiftQuerySrc,
    nqueries: c_int,
    est: *mut CSiftEstimate,
) {
    // SAFETY: runs estimate bind & probability walk inside a temporary memory context.
    unsafe {
        host_in_temp_mcxt(c"sift estimate", false, |cx, _eb| {
            let st = sift_state_open(index, cx);
            let q = host_alloc_arr_checked::<*mut CSiftQuery>(cx, nqueries as usize, false, false);
            for i in 0..(nqueries as usize) {
                let src = &*srcs.add(i);
                *q.add(i) = if src.any {
                    sift_state_query_any(st, src.texts.cast(), src.ntexts)
                } else {
                    let mut ptr_c: *const c_char = ptr::null();
                    let mut len_c: c_int = 0;
                    r3_pos_text_slice(*src.texts, &mut ptr_c, &mut len_c);
                    sift_state_query(st, ptr_c, len_c)
                };
            }
            let p = sift_plan_bind(st, q, nqueries, SIFT_BIND_CAPPED);
            let mut e = CEstimate {
                postings: 0.0,
                terms: 0.0,
                range_terms: 0.0,
            };
            (*est).docs = node_prob(p, (*p).root, &mut e) * (*p).stats.ndocs;
            (*est).postings = e.postings;
            (*est).terms = e.terms;
            (*est).range_terms = e.range_terms;
            (*est).ndocs = (*p).stats.ndocs;
            sift_state_close(st);
        });
    }
}
