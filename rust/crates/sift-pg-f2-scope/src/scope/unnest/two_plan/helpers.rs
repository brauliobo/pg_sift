//! Pure-Rust replacements for all former `r3_pg_two_outer_*` and `r3_pg_two_par_*` C hooks.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::f2::scope::common::Datum;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two_outer::{
    COuterPlanMeta, CStreamParValue, CTwoCovBatchView, SIFT_AGG_MAX_KEYS, STREAM_MAX_AGGS,
};
use crate::f2::scope::unnest::two_par_fold::{CStreamParPlanInfo, vec_valid_at};
use crate::f2::scope::unnest::two_plan::spine::{
    fsum_add_acc, fsum_count_acc, fsum_value_unchecked_acc, outer_datum_word, spine_probe,
    two_cov_find, two_stream_accumulate_acc, two_stream_combine_acc, two_stream_word,
};
use crate::f2::scope::unnest::two_plan::{
    StreamOuterPlan, StreamPlan, sift_agg_genkeys_datum, t_pg_detoast_str,
};
use crate::f2::scope::unnest::two_stream_core::sift_two_stream_outer_int_type;
use crate::host::sift_clause_eval;
use crate::host::sift_gather_width;
use crate::host::sift_par_pool_drain;
use crate::host::sift_par_pool_start;
use crate::host::sift_par_pool_threads;
use crate::host::sift_rs_two_fold_merge_vecs;
use crate::host::sift_two_fold_direct_value as sift_rs_two_fold_direct_value;
use crate::host::sift_two_fold_partials as sift_rs_two_fold_partials;
use crate::host::sift_two_hash_left;
use crate::host::sift_two_hash_mark_matched;
use crate::shared::CSiftBatchSel;
use crate::shared::CSiftF2ExtBatch;
use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_BOOL;
use sift_abi::agg::SVEC_I32;
use sift_abi::agg::SVEC_STRVIEW;
use sift_pg_base::abi::sift_types::CAggAcc;

pub(crate) unsafe fn two_outer_plan_meta(
    p_raw: *const c_void,
    meta: &mut COuterPlanMeta,
    key_map: &mut [[i8; SIFT_AGG_MAX_KEYS]; 32],
    const_word: &mut [[i64; SIFT_AGG_MAX_KEYS]; 32],
) {
    let p = unsafe { &*p_raw.cast::<StreamOuterPlan>() };
    let plan = unsafe { &*p.plan };
    let spec = unsafe { &*plan.outer };
    *meta = COuterPlanMeta::default();
    meta.outer_nkeys = spec.nkeys;
    meta.outer_naggs = spec.naggs;
    meta.narms = plan.arms.len() as i32;
    meta.nout = plan.nout as i32;
    meta.strings = p.strings;
    meta.jsonb = p.jsonb;
    meta.disjoint = p.disjoint;
    meta.distinct = p.distinct;
    meta.f64_mask = p.f64_mask;
    meta.sums = p.sums;
    meta.counts = p.counts;
    meta.averages = p.averages;
    if let Some(sp) = &p.spine {
        meta.has_spine = true;
        meta.spine_nrows = sp.nrows;
        meta.spine_nproj = sp.nproj as i32;
        meta.spine_proj_slot = sp.proj_slot;
        meta.spine_proj_keys = sp.proj_keys.as_ptr();
        meta.spine_proj_valid = sp.proj_valid.as_ptr();
    }
    for k in 0..(spec.nkeys.max(0) as usize) {
        meta.outer_key_type[k] = unsafe { (*spec.key.add(k)).typid };
        meta.key_source[k] = p.key_source[k];
    }
    for j in 0..(spec.naggs.max(0) as usize) {
        let a = unsafe { &*spec.agg.add(j) };
        meta.outer_agg_arg_attno[j] = a.arg.attno;
        meta.outer_agg_arg_type[j] = a.arg.typid;
        // SAGG_SUM / SAGG_AVG on float8 use SIFT_NAN_ACC8 = 0
        meta.outer_agg_nan_op[j] = 0;
    }
    meta.lit_sv = p.lit_sv.as_ptr();
    meta.lit_datum = p.lit_datum.as_ptr();
    *key_map = p.key;
    *const_word = p.const_word;
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_outer_spine_probe(
    p_raw: *const c_void,
    arm: u8,
    words: *const *mut CSiftVec,
    row: u16,
    dw: *const i64,
    kv: u32,
) -> i64 {
    unsafe { spine_probe(&*p_raw.cast::<StreamOuterPlan>(), arm, words, row, dw, kv) }
}

#[derive(Debug)]
pub(crate) struct OuterOutputs {
    pub values: [Datum; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
    pub nulls: [bool; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
    dynamic: u64,
}

impl OuterOutputs {
    pub(crate) unsafe fn for_plan(p_raw: *const c_void) -> Box<[Self]> {
        // SAFETY: the plan and all arm constants live through batch execution.
        let plan = unsafe { &*(*p_raw.cast::<StreamOuterPlan>()).plan };
        plan.arms
            .iter()
            .map(|arm| {
                let mut out = Self {
                    values: [0; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
                    nulls: [false; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
                    dynamic: 0,
                };
                for (i, v) in arm.out.iter().enumerate().take(plan.nout) {
                    if v.constant.is_null() {
                        out.dynamic |= 1u64 << i;
                    } else {
                        let mut ci = CUNodeInfo::default();
                        unsafe { u_pg_node_unpack(v.constant, false, &mut ci) };
                        out.nulls[i] = ci.b1;
                        out.values[i] = ci.val;
                    }
                }
                out
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_outer_fill_outputs(
    p_raw: *const c_void,
    arm_idx: u8,
    words: *const *mut CSiftVec,
    row: u16,
    dw: *const i64,
    kv: u32,
    av: *const CStreamParValue,
    av_valid: u32,
    out: &mut OuterOutputs,
) {
    let p = unsafe { &*p_raw.cast::<StreamOuterPlan>() };
    let plan = unsafe { &*p.plan };
    let arm = &plan.arms[usize::from(arm_idx)];
    let nkeys_arm = unsafe { (*(*arm.state).spec).nkeys };
    let base = plan.base_spec();
    let mut dynamic = out.dynamic;
    while dynamic != 0 {
        let i = dynamic.trailing_zeros() as usize;
        dynamic &= dynamic - 1;
        let v = &arm.out[i];
        if v.slot < nkeys_arm {
            let k = arm.key[v.slot as usize] as usize;
            let t = unsafe { (*base.key.add(k)).typid };
            let is_n = ((kv >> k) & 1) == 0;
            out.nulls[i] = is_n;
            if !is_n && sift_two_stream_outer_int_type(t) {
                let w = if !dw.is_null() {
                    unsafe { *dw.add(k) }
                } else {
                    unsafe { two_stream_word(&**words.add(k), t, row) }
                };
                out.values[i] = w as usize;
            }
        } else {
            let j = (v.slot - nkeys_arm) as usize;
            let is_n = ((av_valid >> j) & 1) == 0;
            let val = if ((p.averages >> j) & 1) != 0 {
                unsafe { (*av.add(j)).avg.to_bits() as usize }
            } else {
                unsafe { (*av.add(j)).count as usize }
            };
            out.nulls[i] = is_n;
            out.values[i] = val;
        }
    }
}

pub(crate) unsafe fn two_outer_direct_val(
    p_raw: *const c_void,
    att_idx: i32,
    vals: *const Datum,
    nulls: *const bool,
    out_v: *mut Datum,
) -> bool {
    let p = unsafe { &*p_raw.cast::<StreamOuterPlan>() };
    unsafe { sift_rs_two_fold_direct_value(p.inputs.cast(), att_idx, vals, nulls, out_v) }
}

pub(crate) fn two_outer_fsum_add(acc: &mut CAggAcc, v: Datum, nan_op: u32) {
    fsum_add_acc(acc, f64::from_bits(v as u64), nan_op);
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_kvecs(
    p: &StreamOuterPlan,
    gkeys: &[i64],
    gvalid: &[u32],
    gidx: Option<&[u16]>,
    n: usize,
    codes: *const c_void,
    kvecs: &mut [CSiftVec; SIFT_AGG_MAX_KEYS],
    kptrs: &mut [*mut c_void; SIFT_AGG_MAX_KEYS],
    storage: &mut [core::mem::MaybeUninit<CSiftStrView>],
    kvalid: &mut [[u64; VEC_WORDS]; SIFT_AGG_MAX_KEYS],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &*(*p.plan).outer };
    assert!(n <= VEC_LEN);
    for k in 0..(s.nkeys.max(0) as usize) {
        let t = unsafe { (*s.key.add(k)).typid };
        let vt = vec_type_of_oid(t);
        let src = p.key_source[k];
        let mut av = true;
        let data = storage[k * VEC_LEN..][..VEC_LEN]
            .as_mut_ptr()
            .cast::<c_void>();
        kvalid[k][..n.div_ceil(64)].fill(0);
        for r in 0..n {
            let gi = gidx.map_or(r, |g| usize::from(g[r]));
            if ((gvalid[gi] >> k) & 1) == 0 {
                av = false;
                // SAFETY: vector consumers may load null lanes before applying the validity mask.
                unsafe {
                    match vt {
                        SVEC_I32 => data.cast::<i32>().add(r).write(0),
                        SVEC_BOOL => data.cast::<u8>().add(r).write(0),
                        SVEC_STRVIEW => data
                            .cast::<CSiftStrView>()
                            .add(r)
                            .write(CSiftStrView::empty()),
                        SVEC_DATUM => data.cast::<Datum>().add(r).write(0),
                        _ => data.cast::<i64>().add(r).write(0),
                    }
                }
                continue;
            }
            kvalid[k][r >> 6] |= 1u64 << (r & 63);
            let w = gkeys[gi * SIFT_AGG_MAX_KEYS + k];
            // SAFETY: each column reserves VEC_LEN aligned string views, the widest lane.
            unsafe {
                match vt {
                    SVEC_I32 => data.cast::<i32>().add(r).write(w as i32),
                    SVEC_BOOL => data.cast::<u8>().add(r).write(u8::from(w != 0)),
                    SVEC_STRVIEW => {
                        let view = if w < 0 {
                            p.lit_sv[(-w - 1) as usize]
                        } else {
                            let d = sift_agg_genkeys_datum(codes, c_int::from(src), w);
                            let mut ptr = ptr::null();
                            let mut len = 0u32;
                            crate::try_status!(t_pg_detoast_str(d, &mut ptr, &mut len, err));
                            make_str_view(ptr.cast::<u8>(), len)
                        };
                        data.cast::<CSiftStrView>().add(r).write(view);
                    }
                    SVEC_DATUM => {
                        let datum = if w < 0 {
                            p.lit_datum[(-w - 1) as usize]
                        } else {
                            sift_agg_genkeys_datum(codes, c_int::from(src), w)
                        };
                        data.cast::<Datum>().add(r).write(datum);
                    }
                    _ => data.cast::<i64>().add(r).write(w),
                }
            }
        }
        kvecs[k] = CSiftVec {
            data,
            valid: if av {
                ptr::null_mut()
            } else {
                kvalid[k].as_mut_ptr()
            },
            sel: ptr::null_mut(),
            len: n as u16,
            all_valid: av,
            dense: true,
            r#type: vt,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: if vt == SVEC_DATUM { t } else { 0 },
            typlen: if vt == SVEC_DATUM { -1 } else { 0 },
            typbyval: false,
        };
        kptrs[k] = (&raw mut kvecs[k]).cast();
    }
    SiftStatus::Ok
}

pub(crate) struct OuterKvecScratch {
    kvecs: [CSiftVec; SIFT_AGG_MAX_KEYS],
    kptrs: [*mut c_void; SIFT_AGG_MAX_KEYS],
    storage: Box<[core::mem::MaybeUninit<CSiftStrView>]>,
    kvalid: [[u64; VEC_WORDS]; SIFT_AGG_MAX_KEYS],
}

impl OuterKvecScratch {
    unsafe fn new(nkeys: usize) -> Self {
        const { assert!(align_of::<CSiftStrView>() >= align_of::<i64>()) };
        Self {
            kvecs: unsafe { core::mem::zeroed() },
            kptrs: [ptr::null_mut(); SIFT_AGG_MAX_KEYS],
            storage: Box::new_uninit_slice(nkeys * VEC_LEN),
            kvalid: [[0u64; VEC_WORDS]; SIFT_AGG_MAX_KEYS],
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn merge_into(
        &mut self,
        p: &StreamOuterPlan,
        fold: *mut c_void,
        gkeys: &[i64],
        gvalid: &[u32],
        gidx: Option<&[u16]>,
        n: usize,
        codes: *const c_void,
        acc: *const c_void,
        dist_agg: c_int,
        dv: *mut c_void,
        cells: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        crate::try_status!(unsafe {
            build_kvecs(
                p,
                gkeys,
                gvalid,
                gidx,
                n,
                codes,
                &mut self.kvecs,
                &mut self.kptrs,
                &mut self.storage,
                &mut self.kvalid,
                err,
            )
        });
        unsafe {
            sift_rs_two_fold_merge_vecs(
                fold.cast(),
                self.kptrs.as_ptr(),
                acc,
                n as u16,
                dist_agg,
                dv,
                cells,
                err,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_outer_emit_table(
    scratch: &mut Option<Box<OuterKvecScratch>>,
    fold: *mut c_void,
    p_raw: *const c_void,
    codes: *const c_void,
    gkeys: &[i64],
    gvalid: &[u32],
    acc: *const CAggAcc,
    ngroups: u16,
    cells: u32,
    dvals: &[Datum],
    dgrps: &[u16],
    daggs: &[u8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_raw.cast::<StreamOuterPlan>() };
    let s = unsafe { &*(*p.plan).outer };
    let nkeys = s.nkeys.max(0) as usize;
    if scratch
        .as_ref()
        .is_none_or(|sc| sc.storage.len() < nkeys * VEC_LEN)
    {
        *scratch = Some(Box::new(unsafe { OuterKvecScratch::new(nkeys) }));
    }
    let sc = scratch.as_mut().unwrap_or_else(|| unreachable!());
    crate::try_status!(unsafe {
        sc.merge_into(
            p,
            fold,
            gkeys,
            gvalid,
            None,
            usize::from(ngroups),
            codes,
            acc.cast(),
            -1,
            ptr::null_mut(),
            u64::from(cells),
            err,
        )
    });
    let mut m = p.distinct;
    let mut dbuf_i64 = [0i64; VEC_LEN];
    let mut dbuf_i32 = [0i32; VEC_LEN];
    let mut gidx = [0u16; VEC_LEN];
    let nvalues = dvals.len();
    while m != 0 {
        let j = m.trailing_zeros() as usize;
        m &= m - 1;
        let dt = unsafe { (*s.agg.add(j)).arg.typid };
        let dvt = vec_type_of_oid(dt);
        let mut n = 0usize;
        for i in 0..nvalues {
            if usize::from(daggs[i]) == j {
                gidx[n] = dgrps[i];
                let w = outer_datum_word(dt, dvals[i]);
                if dvt == SVEC_I32 {
                    dbuf_i32[n] = w as i32;
                } else {
                    dbuf_i64[n] = w;
                }
                n += 1;
            }
            if n > 0 && (n == VEC_LEN || i + 1 == nvalues) {
                let mut dv: CSiftVec = unsafe { core::mem::zeroed() };
                dv.data = if dvt == SVEC_I32 {
                    dbuf_i32.as_mut_ptr().cast()
                } else {
                    dbuf_i64.as_mut_ptr().cast()
                };
                dv.len = n as u16;
                dv.all_valid = true;
                dv.dense = true;
                dv.r#type = dvt;
                crate::try_status!(unsafe {
                    sc.merge_into(
                        p,
                        fold,
                        gkeys,
                        gvalid,
                        Some(&gidx[..n]),
                        n,
                        codes,
                        ptr::null(),
                        j as c_int,
                        (&raw mut dv).cast(),
                        0,
                        err,
                    )
                });
                n = 0;
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn two_outer_mark_spine(p_raw: *const c_void, matched: &[u64]) {
    let p = unsafe { &*p_raw.cast::<StreamOuterPlan>() };
    if p.spine.is_some()
        && !p.spine_hash.is_null()
        && unsafe { sift_two_hash_left(p.spine_hash.cast()) }
    {
        for (w, &mw) in matched.iter().enumerate() {
            let mut bits = mw;
            while bits != 0 {
                let b = bits.trailing_zeros() as i64;
                bits &= bits - 1;
                unsafe { sift_two_hash_mark_matched(p.spine_hash.cast(), (w as i64) * 64 + b) };
            }
        }
    }
}

pub(crate) unsafe fn two_cov_batch_view(
    u_raw: *mut c_void,
    b_raw: *const c_void,
    out: &mut CTwoCovBatchView,
) {
    *out = CTwoCovBatchView::default();
    let u = unsafe { &mut *u_raw.cast::<CUnRun>() };
    let b = unsafe { &*b_raw.cast::<CSiftF2ExtBatch>() };
    if u.two_cov.is_null() || b.part.is_null() || u.cov_date_col < 0 {
        return;
    }
    let pgen = unsafe { (*b.part).part_gen };
    if !u.cov_cache_valid || u.cov_cache_gen != pgen || u.cov_cache_g != b.granule {
        u.cov_cache_gen = pgen;
        u.cov_cache_g = b.granule;
        u.cov_cache_entry = unsafe { two_cov_find(u.two_cov, pgen, b.granule) };
        u.cov_cache_valid = true;
    }
    let e_p = u.cov_cache_entry;
    if e_p.is_null() {
        return;
    }
    let e = unsafe { &*e_p };
    let all_mask = unsafe { (*u.two_cov).all_arms_mask };
    if e.whole_granule || e.nmonths == 0 {
        out.whole_skip = e.whole_granule && (e.arm_mask & all_mask) == all_mask;
        return;
    }
    out.active = true;
    let pcol = unsafe { *u.pcol.add(u.cov_date_col as usize) } as usize;
    out.date_vec = unsafe { b.col.add(pcol) };
    out.day_lo = e.day_lo;
    out.day_hi = e.day_hi;
    out.nmonths = e.nmonths;
    out.bs_mask = u.bs.mask.as_mut_ptr();
}

/* ---- Replacements for `r3_pg_two_par_*` ---- */

pub(crate) unsafe fn two_par_plan_info(
    plan_raw: *const c_void,
    op_raw: *const c_void,
    out: &mut CStreamParPlanInfo,
) {
    let plan = unsafe { &*plan_raw.cast::<StreamPlan>() };
    let spec = plan.base_spec();
    let outer = unsafe { &*plan.outer };
    *out = CStreamParPlanInfo::default();
    out.narms = plan.arms.len() as i32;
    out.nkeys = spec.nkeys;
    out.naggs = spec.naggs;
    out.base_id = plan.base().id;
    out.nroots = plan.nroots as i32;
    out.nchildren = plan.nchildren as i32;
    out.available_threads = sift_par_pool_threads();
    let (mut wm_kb, mut hm_b, mut ef) = (0, 0, false);
    unsafe { u_pg_globals(&mut wm_kb, &mut hm_b, &mut ef) };
    out.exact_float = ef;
    out.work_mem_bytes = wm_kb * 1024;
    out.hash_mem_bytes = hm_b;
    out.max_rows =
        unsafe { crate::c_host::sift_host_limit_get(c"float_sum_rows".as_ptr(), 137_438_953_472) };
    out.outer_aggs_ok = true;
    for j in 0..(outer.naggs.max(0) as usize) {
        let k = unsafe { (*outer.agg.add(j)).kind };
        if k != sift_abi::agg::SAGG_AVG
            && k != sift_abi::agg::SAGG_SUM
            && k != sift_abi::agg::SAGG_COUNT
            && k != sift_abi::agg::SAGG_COUNT_STAR
            && k != sift_abi::agg::SAGG_COUNT_DISTINCT
        {
            out.outer_aggs_ok = false;
        }
    }
    for j in 0..(spec.naggs.max(0) as usize) {
        if unsafe { (*spec.agg.add(j)).kind } == sift_abi::agg::SAGG_AVG {
            out.averages |= 1u32 << j;
        }
    }
    if !op_raw.is_null() {
        out.outer_disjoint = unsafe { (*op_raw.cast::<StreamOuterPlan>()).disjoint };
    }
    for k in 0..(spec.nkeys.max(0) as usize) {
        out.key_typid[k] = unsafe { (*spec.key.add(k)).typid };
    }
    out.roots = plan.roots;
    out.children = plan.children;
    out.rollup_parent = plan.rollup_parent;
    for (a, arm) in plan.arms.iter().enumerate() {
        out.arm_notnull[a] = arm.notnull;
        out.arm_key_mask[a] = arm.key_mask;
    }
}

pub(crate) unsafe fn two_par_clone_outer_plan(op_raw: *const c_void) -> *mut c_void {
    let cp = unsafe { (*op_raw.cast::<StreamOuterPlan>()).clone() };
    Box::into_raw(Box::new(cp)).cast()
}

pub(crate) unsafe fn two_par_drop_outer_plan(op_raw: *mut c_void) {
    if !op_raw.is_null() {
        drop(unsafe { Box::from_raw(op_raw.cast::<StreamOuterPlan>()) });
    }
}

pub(crate) unsafe fn two_par_fold_partials(fold: *mut c_void, disjoint: u32) {
    unsafe { sift_rs_two_fold_partials(fold.cast(), disjoint) };
}

pub(crate) unsafe fn two_par_pool_start(
    threads: i32,
    wf: unsafe extern "C" fn(i32, *mut c_void),
    sf: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) {
    unsafe { sift_par_pool_start(threads, wf, sf, arg) };
}

pub(crate) unsafe fn two_par_pool_drain() {
    sift_par_pool_drain();
}

pub(crate) fn two_par_accumulate(acc: &mut CAggAcc, avg: bool, score: f64, mr: i64) -> bool {
    two_stream_accumulate_acc(acc, avg, score, mr)
}

pub(crate) fn two_par_combine(dst: &mut CAggAcc, src: &CAggAcc, avg: bool, mr: i64) -> bool {
    two_stream_combine_acc(dst, src, avg, mr)
}

pub(crate) fn two_par_vec_width(vt: u32) -> usize {
    sift_gather_width(vt)
}

pub(crate) fn two_par_finalize(
    acc: &[CAggAcc],
    naggs: usize,
    averages: u32,
    out_agg: &mut [CStreamParValue],
    out_valid: &mut u32,
) {
    let mut av = 0u32;
    for j in 0..naggs {
        let avg = ((averages >> j) & 1) != 0;
        let n = if avg {
            fsum_count_acc(&acc[j])
        } else {
            acc[j].n
        };
        if avg {
            out_agg[j] = CStreamParValue {
                avg: if n == 0 {
                    0.0
                } else {
                    (fsum_value_unchecked_acc(&acc[j]) + 0.0) / (n as f64)
                },
            };
        } else {
            out_agg[j] = CStreamParValue { count: n };
        }
        av |= u32::from(!avg || n > 0) << j;
    }
    *out_valid = av;
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_par_eval_filters(
    plan_raw: *const c_void,
    bs_raw: *const c_void,
    args: *const *mut CSiftVec,
    keep_out: *mut u64,
    nraw_out: &mut u16,
    rows_out: *mut u16,
    fstart_out: *mut u16,
    fid_out: *mut i64,
    fvalid_out: *mut bool,
    coded: u32,
    keys: *const *mut CSiftVec,
    n_out: &mut u16,
    nf_out: &mut u16,
) {
    let plan = unsafe { &*plan_raw.cast::<StreamPlan>() };
    let bs = unsafe { &*bs_raw.cast::<CSiftBatchSel>() };
    let spec = plan.base_spec();
    let fvec_off = (2 * spec.naggs) as usize;
    for j in 0..(spec.naggs.max(0) as usize) {
        let dst = unsafe { keep_out.add(j * VEC_WORDS) };
        if plan.filter[j].npred > 0 {
            unsafe {
                sift_clause_eval(
                    &plan.filter[j],
                    args.add(fvec_off).cast(),
                    u32::from(bs.n_raw),
                    bs.mask.as_ptr(),
                    dst,
                );
            }
        } else {
            unsafe { ptr::copy_nonoverlapping(bs.mask.as_ptr(), dst, VEC_WORDS) };
        }
    }
    let id_k = plan.base().id as usize;
    let id_v = unsafe { &**keys.add(id_k) };
    let id_type = if ((coded >> id_k) & 1) != 0 {
        UN_OID_INT8
    } else {
        unsafe { (*spec.key.add(id_k)).typid }
    };
    let mut n = 0usize;
    let mut nf = 0usize;
    let mut push_row = |row: u16| {
        let v = vec_valid_at(id_v, row);
        let id = if v {
            unsafe { two_stream_word(id_v, id_type, row) }
        } else {
            0
        };
        if nf == 0
            || v != unsafe { *fvalid_out.add(nf - 1) }
            || id != unsafe { *fid_out.add(nf - 1) }
        {
            unsafe {
                *fstart_out.add(nf) = n as u16;
                *fid_out.add(nf) = id;
                *fvalid_out.add(nf) = v;
            }
            nf += 1;
        }
        unsafe { *rows_out.add(n) = row };
        n += 1;
    };
    if bs.has_sel {
        for i in 0..usize::from(bs.n_active) {
            push_row(bs.sel[i]);
        }
    } else if bs.all_active {
        for r in 0..bs.n_raw {
            push_row(r);
        }
    } else {
        let words = usize::from(bs.n_raw).div_ceil(64);
        for w in 0..words {
            let mut bits = bs.mask[w];
            while bits != 0 {
                let b = bits.trailing_zeros() as u16;
                bits &= bits - 1;
                push_row((w as u16) * 64 + b);
            }
        }
    }
    unsafe { *fstart_out.add(nf) = n as u16 };
    *nraw_out = bs.n_raw;
    *n_out = n as u16;
    *nf_out = nf as u16;
}

pub(crate) unsafe fn r3_pg_two_par_plan_info(
    plan: *const c_void,
    outer_plan: *const c_void,
    out: *mut crate::f2::scope::unnest::two_par_fold::CStreamParPlanInfo,
) {
    unsafe {
        crate::f2::scope::unnest::two_plan::helpers::two_par_plan_info(plan, outer_plan, &mut *out)
    };
}
pub(crate) unsafe fn r3_pg_two_par_clone_outer_plan(
    outer_plan: *const c_void,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2::scope::unnest::two_plan::helpers::two_par_clone_outer_plan(outer_plan)
    };
    SiftStatus::Ok
}
pub(crate) unsafe fn r3_pg_two_par_fold_partials(
    fold: *mut c_void,
    disjoint: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::scope::unnest::two_plan::helpers::two_par_fold_partials(fold, disjoint) };
    SiftStatus::Ok
}
pub(crate) unsafe fn r3_pg_two_par_pool_start(
    threads: i32,
    work_fn: unsafe extern "C" fn(i32, *mut c_void),
    stop_fn: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::scope::unnest::two_plan::helpers::two_par_pool_start(
            threads, work_fn, stop_fn, arg,
        )
    };
    SiftStatus::Ok
}
pub(crate) unsafe fn r3_pg_two_par_pool_drain() {
    unsafe { crate::f2::scope::unnest::two_plan::helpers::two_par_pool_drain() };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_two_par_eval_filters(
    plan: *const c_void,
    bs: *const c_void,
    args: *const *mut CSiftVec,
    keep_out: *mut u64,
    nraw_out: *mut u16,
    rows_out: *mut u16,
    fstart_out: *mut u16,
    fid_out: *mut i64,
    fvalid_out: *mut bool,
    coded: u32,
    keys: *const *mut CSiftVec,
    n_out: *mut u16,
    nf_out: *mut u16,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::scope::unnest::two_plan::helpers::two_par_eval_filters(
            plan,
            bs,
            args,
            keep_out,
            &mut *nraw_out,
            rows_out,
            fstart_out,
            fid_out,
            fvalid_out,
            coded,
            keys,
            &mut *n_out,
            &mut *nf_out,
        );
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn r3_pg_two_par_accumulate(
    acc: *mut CAggAcc,
    avg: bool,
    score: f64,
    max_rows: i64,
) -> bool {
    crate::f2::scope::unnest::two_plan::helpers::two_par_accumulate(
        unsafe { &mut *acc },
        avg,
        score,
        max_rows,
    )
}
pub(crate) unsafe fn r3_pg_two_par_combine(
    dst: *mut CAggAcc,
    src: *const CAggAcc,
    avg: bool,
    max_rows: i64,
) -> bool {
    crate::f2::scope::unnest::two_plan::helpers::two_par_combine(
        unsafe { &mut *dst },
        unsafe { &*src },
        avg,
        max_rows,
    )
}
pub(crate) unsafe fn r3_pg_two_par_finalize(
    acc: *const CAggAcc,
    naggs: i32,
    averages: u32,
    out_agg: *mut CStreamParValue,
    out_valid: *mut u32,
) {
    let na = naggs.max(0) as usize;
    crate::f2::scope::unnest::two_plan::helpers::two_par_finalize(
        unsafe { core::slice::from_raw_parts(acc, na) },
        na,
        averages,
        unsafe { core::slice::from_raw_parts_mut(out_agg, na) },
        unsafe { &mut *out_valid },
    );
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_two_par_emit_result(
    emit_cb: unsafe extern "C" fn(
        *mut c_void,
        i32,
        u16,
        *const *mut CSiftVec,
        u32,
        *const usize,
        u32,
    ),
    emit_words_cb: unsafe extern "C" fn(*mut c_void, i32, *const i64, u32, *const usize, u32),
    arg: *mut c_void,
    naggs: i32,
    averages: u32,
    is_words: bool,
    arm: i32,
    row: u16,
    keys_vecs: *const *mut CSiftVec,
    words: *const i64,
    key_valid: u32,
    agg_vals: *const CStreamParValue,
    agg_valid: u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut agg = [0usize; crate::f2::scope::unnest::two_plan::STREAM_MAX_AGGS];
    for j in 0..(naggs.max(0) as usize) {
        agg[j] = if ((averages >> j) & 1) != 0 {
            unsafe { (*agg_vals.add(j)).avg.to_bits() as usize }
        } else {
            unsafe { (*agg_vals.add(j)).count as usize }
        };
    }
    if is_words {
        unsafe { emit_words_cb(arg, arm, words, key_valid, agg.as_ptr(), agg_valid) };
    } else {
        unsafe { emit_cb(arg, arm, row, keys_vecs, key_valid, agg.as_ptr(), agg_valid) };
    }
    SiftStatus::Ok
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_two_par_call_serial(
    serial_cb: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
        *const [u64; VEC_WORDS],
    ),
    finish_fact_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    nraw: u16,
    rows: *const u16,
    first: u16,
    end: u16,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
    keep: *const u64,
    do_finish: bool,
    rejected: *const bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut fs: crate::shared::CSiftBatchSel = unsafe { core::mem::zeroed() };
    fs.n_raw = nraw;
    fs.n_active = end - first;
    fs.has_sel = true;
    for i in first..end {
        let r = unsafe { *rows.add(usize::from(i)) };
        fs.sel[usize::from(i - first)] = r;
        fs.mask[usize::from(r >> 6)] |= 1u64 << (r & 63);
    }
    unsafe { serial_cb(arg, (&raw const fs).cast(), keys, args, keep.cast()) };
    if do_finish && !unsafe { *rejected } {
        unsafe { finish_fact_cb(arg) };
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn r3_pg_two_outer_word(v: *const CSiftVec, typid: u32, row: u16) -> i64 {
    unsafe { crate::f2::scope::unnest::two_plan::spine::two_stream_word(&*v, typid, row) }
}
pub(crate) unsafe fn r3_pg_two_par_vec_width(vtype: u32) -> usize {
    crate::f2::scope::unnest::two_plan::helpers::two_par_vec_width(vtype)
}
