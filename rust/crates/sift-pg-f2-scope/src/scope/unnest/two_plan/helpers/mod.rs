//! Pure-Rust replacements for all former `pg_two_outer_*` and `pg_two_par_*` C hooks.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::f2::scope::common::Datum;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two::outer::{
    COuterPlanMeta, CStreamParValue, CTwoCovBatchView, SIFT_AGG_MAX_KEYS, STREAM_MAX_AGGS,
    StreamOuterDistinct, StreamOuterGroup,
};
use crate::f2::scope::unnest::two::par_fold::{CStreamParPlanInfo, vec_valid_at};
use crate::f2::scope::unnest::two_plan::spine::{
    fsum_add_acc, fsum_count_acc, fsum_value_unchecked_acc, outer_datum_word, spine_probe,
    two_cov_find, two_stream_word,
};
use crate::f2::scope::unnest::two_plan::{
    StreamOuterPlan, StreamPlan, sift_agg_genkeys_datum, t_pg_detoast_str,
};
use crate::host::sift_clause_eval;
use sift_f2_agg::unnest::two_stream_exec::is_outer_int_type;

use crate::host::sift_par_pool_start;
use crate::host::sift_par_pool_threads;
use crate::host::sift_two_fold_direct_value as sift_rs_two_fold_direct_value;
use crate::host::sift_two_fold_partials as sift_rs_two_fold_partials;
use crate::host::sift_two_hash_left;
use crate::host::sift_two_hash_mark_matched;
use crate::host::{SiftRsTwoFoldMergeVecsArgs, sift_rs_two_fold_merge_vecs};
use crate::shared::CSiftBatchSel;
use crate::shared::CSiftF2ExtBatch;
use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_BOOL;
use sift_abi::agg::SVEC_I32;
use sift_abi::agg::SVEC_STRVIEW;
use sift_pg_base::abi::sift_types::CAggAcc;

pub(crate) unsafe fn two_outer_plan_meta(
    p_raw: &StreamOuterPlan,
    meta: &mut COuterPlanMeta,
    key_map: &mut [[i8; SIFT_AGG_MAX_KEYS]; 32],
    const_word: &mut [[i64; SIFT_AGG_MAX_KEYS]; 32],
) {
    let p = p_raw;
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
    for (j, a) in unsafe { opt_slice(spec.agg, spec.naggs.max(0) as usize) }
        .iter()
        .enumerate()
    {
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

pub(crate) unsafe fn two_outer_spine_probe(
    p_raw: &StreamOuterPlan,
    arm: u8,
    words: *const *mut CSiftVec,
    row: u16,
    dw: *const i64,
    kv: u32,
) -> i64 {
    unsafe { spine_probe(p_raw, arm, words, row, dw, kv) }
}

#[derive(Copy, Clone, Debug, Default)]
struct OuterDynOut {
    out_idx: u8,
    src_idx: u8,
    is_key: bool,
    is_int: bool,
    is_avg: bool,
    typid: u32,
}

#[derive(Debug)]
pub(crate) struct OuterOutputs {
    pub values: [Datum; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
    pub nulls: [bool; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
    dyn_outs: Box<[OuterDynOut]>,
}

impl OuterOutputs {
    pub(crate) unsafe fn for_plan(p_raw: *const StreamOuterPlan) -> Box<[Self]> {
        // SAFETY: the plan and all arm constants live through batch execution.
        let p = unsafe { &*p_raw };
        let plan = unsafe { &*p.plan };
        let base = plan.base_spec();
        plan.arms
            .iter()
            .map(|arm| {
                let nkeys_arm = unsafe { (*(*arm.state).spec).nkeys };
                let mut out = Self {
                    values: [0; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
                    nulls: [false; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS],
                    dyn_outs: Box::new([]),
                };
                let mut dyn_vec = Vec::new();
                for (i, v) in arm.out.iter().enumerate().take(plan.nout) {
                    if v.constant.is_null() {
                        if v.slot < nkeys_arm {
                            let k = arm.key[v.slot as usize] as usize;
                            let t = unsafe { (*base.key.add(k)).typid };
                            dyn_vec.push(OuterDynOut {
                                out_idx: i as u8,
                                src_idx: k as u8,
                                is_key: true,
                                is_int: is_outer_int_type(t),
                                is_avg: false,
                                typid: t,
                            });
                        } else {
                            let j = (v.slot - nkeys_arm) as usize;
                            dyn_vec.push(OuterDynOut {
                                out_idx: i as u8,
                                src_idx: j as u8,
                                is_key: false,
                                is_int: false,
                                is_avg: ((p.averages >> j) & 1) != 0,
                                typid: 0,
                            });
                        }
                    } else {
                        let mut ci = CUNodeInfo::default();
                        unsafe { u_pg_node_unpack(v.constant.cast(), false, &mut ci) };
                        out.nulls[i] = ci.b1;
                        out.values[i] = ci.val;
                    }
                }
                out.dyn_outs = dyn_vec.into_boxed_slice();
                out
            })
            .collect()
    }
}

#[inline(always)]
pub(crate) unsafe fn two_outer_fill_outputs(
    _p_raw: &StreamOuterPlan,
    _arm_idx: u8,
    words: *const *mut CSiftVec,
    row: u16,
    dw: *const i64,
    kv: u32,
    av: *const CStreamParValue,
    av_valid: u32,
    out: &mut OuterOutputs,
) {
    let vals_ptr = out.values.as_mut_ptr();
    let nulls_ptr = out.nulls.as_mut_ptr();
    // SAFETY: `d.out_idx < SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS` and `d.src_idx` is in-bounds.
    unsafe {
        for d in &out.dyn_outs {
            let i = usize::from(d.out_idx);
            let s = usize::from(d.src_idx);
            if d.is_key {
                let is_n = ((kv >> s) & 1) == 0;
                *nulls_ptr.add(i) = is_n;
                if !is_n && d.is_int {
                    let w = if !dw.is_null() {
                        *dw.add(s)
                    } else {
                        two_stream_word(&**words.add(s), d.typid, row)
                    };
                    *vals_ptr.add(i) = w as usize;
                }
            } else {
                let is_n = ((av_valid >> s) & 1) == 0;
                let val = if d.is_avg {
                    (*av.add(s)).avg.to_bits() as usize
                } else {
                    (*av.add(s)).count as usize
                };
                *nulls_ptr.add(i) = is_n;
                *vals_ptr.add(i) = val;
            }
        }
    }
}

pub(crate) unsafe fn two_outer_direct_val(
    p_raw: &StreamOuterPlan,
    att_idx: i32,
    vals: *const Datum,
    nulls: *const bool,
    out_v: &mut Datum,
) -> bool {
    let p = p_raw;
    unsafe { sift_rs_two_fold_direct_value(p.inputs.cast(), att_idx, vals, nulls, out_v) }
}

pub(crate) fn two_outer_fsum_add(acc: &mut CAggAcc, v: Datum, nan_op: u32) {
    fsum_add_acc(acc, f64::from_bits(v as u64), nan_op);
}

unsafe fn build_kvecs(
    p: &StreamOuterPlan,
    groups: &[StreamOuterGroup],
    gidx: Option<&[u16]>,
    n: usize,
    codes: *const u8,
    kvecs: &mut [CSiftVec; SIFT_AGG_MAX_KEYS],
    kptrs: &mut [*mut c_void; SIFT_AGG_MAX_KEYS],
    storage: &mut [core::mem::MaybeUninit<CSiftStrView>],
    kvalid: &mut [[u64; VEC_WORDS]; SIFT_AGG_MAX_KEYS],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*(*p.plan).outer;
        assert!(n <= VEC_LEN);
        for k in 0..(s.nkeys.max(0) as usize) {
            let t = (*s.key.add(k)).typid;
            let vt = vec_type_of_oid(t);
            let src = p.key_source[k];
            let mut av = true;
            let data = storage[k * VEC_LEN..][..VEC_LEN]
                .as_mut_ptr()
                .cast::<c_void>();
            let gp = groups.as_ptr();
            let gidx_ptr = gidx.map_or(ptr::null(), |g| g.as_ptr());
            #[inline(always)]
            unsafe fn fill_kvec_col<T: Copy>(
                gp: *const StreamOuterGroup,
                gidx_ptr: *const u16,
                n: usize,
                k: usize,
                kvalid: &mut [u64; VEC_WORDS],
                av: &mut bool,
                out: *mut T,
                zero: T,
                mut map_word: impl FnMut(i64) -> Result<T, SiftStatus>,
            ) -> SiftStatus {
                // SAFETY: caller guarantees `gp`, `gidx_ptr`, and `out` cover `n` rows, and `k < SIFT_AGG_MAX_KEYS`.
                unsafe {
                    let (kv_ptr, kbit, has_gidx) =
                        (kvalid.as_mut_ptr(), 1u32 << k, !gidx_ptr.is_null());
                    for r in 0..n {
                        let gi = if has_gidx {
                            usize::from(*gidx_ptr.add(r))
                        } else {
                            r
                        };
                        let group = &*gp.add(gi);
                        if (group.key_valid & kbit) == 0 {
                            if *av {
                                kvalid[..n.div_ceil(64)].fill(u64::MAX);
                                if n & 63 != 0 {
                                    *kv_ptr.add(n >> 6) = (1u64 << (n & 63)) - 1;
                                }
                                *av = false;
                            }
                            *kv_ptr.add(r >> 6) &= !(1u64 << (r & 63));
                            out.add(r).write(zero);
                        } else {
                            match map_word(*group.key.as_ptr().add(k)) {
                                Ok(v) => out.add(r).write(v),
                                Err(st) => return st,
                            }
                        }
                    }
                }
                SiftStatus::Ok
            }
            let st = match vt {
                SVEC_I32 => fill_kvec_col(
                    gp,
                    gidx_ptr,
                    n,
                    k,
                    &mut kvalid[k],
                    &mut av,
                    data.cast::<i32>(),
                    0,
                    |w| Ok(w as i32),
                ),
                SVEC_BOOL => fill_kvec_col(
                    gp,
                    gidx_ptr,
                    n,
                    k,
                    &mut kvalid[k],
                    &mut av,
                    data.cast::<u8>(),
                    0,
                    |w| Ok(u8::from(w != 0)),
                ),
                SVEC_STRVIEW => {
                    let mut codes_seen = [-1i64; 64];
                    let mut views = [core::mem::MaybeUninit::<CSiftStrView>::uninit(); 64];
                    fill_kvec_col(
                        gp,
                        gidx_ptr,
                        n,
                        k,
                        &mut kvalid[k],
                        &mut av,
                        data.cast::<CSiftStrView>(),
                        CSiftStrView::empty(),
                        |w| {
                            let slot = w as usize & 63;
                            if w < 0 {
                                Ok(p.lit_sv[(-w - 1) as usize])
                            } else if codes_seen[slot] == w {
                                Ok(views[slot].assume_init())
                            } else {
                                let d = sift_agg_genkeys_datum(codes.cast(), c_int::from(src), w);
                                let mut ptr = ptr::null();
                                let mut len = 0u32;
                                let st =
                                    crate::status_of(err, t_pg_detoast_str(d, &mut ptr, &mut len));
                                st.into_result()?;
                                let view = make_str_view(ptr.cast::<u8>(), len);
                                codes_seen[slot] = w;
                                views[slot].write(view);
                                Ok(view)
                            }
                        },
                    )
                }
                SVEC_DATUM => fill_kvec_col(
                    gp,
                    gidx_ptr,
                    n,
                    k,
                    &mut kvalid[k],
                    &mut av,
                    data.cast::<Datum>(),
                    0,
                    |w| {
                        Ok(if w < 0 {
                            p.lit_datum[(-w - 1) as usize]
                        } else {
                            sift_agg_genkeys_datum(codes.cast(), c_int::from(src), w)
                        })
                    },
                ),
                _ => fill_kvec_col(
                    gp,
                    gidx_ptr,
                    n,
                    k,
                    &mut kvalid[k],
                    &mut av,
                    data.cast::<i64>(),
                    0,
                    Ok,
                ),
            };
            crate::try_status!(st);
            kvecs[k] = CSiftVec {
                data: data.cast(),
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
            kvecs: FromZeros::new_zeroed(),
            kptrs: [ptr::null_mut(); SIFT_AGG_MAX_KEYS],
            storage: Box::new_uninit_slice(nkeys * VEC_LEN),
            kvalid: [[0u64; VEC_WORDS]; SIFT_AGG_MAX_KEYS],
        }
    }

    unsafe fn merge_into(
        &mut self,
        p: &StreamOuterPlan,
        fold: *mut u8,
        groups: &[StreamOuterGroup],
        gidx: Option<&[u16]>,
        n: usize,
        codes: *const u8,
        acc: *const u8,
        dist_agg: c_int,
        dv: *mut u8,
        cells: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            crate::try_status!(build_kvecs(
                p,
                groups,
                gidx,
                n,
                codes,
                &mut self.kvecs,
                &mut self.kptrs,
                &mut self.storage,
                &mut self.kvalid,
                err
            ));

            sift_rs_two_fold_merge_vecs(SiftRsTwoFoldMergeVecsArgs {
                f: fold.cast(),
                keyvec: self.kptrs.as_ptr(),
                acc: acc.cast(),
                n: n as u16,
                distinct: dist_agg,
                dist_arg: dv.cast(),
                cells,
                err,
            })
        }
    }
}

pub(crate) unsafe fn two_outer_emit_table(
    scratch: &mut Option<Box<OuterKvecScratch>>,
    fold: *mut u8,
    p_raw: *const StreamOuterPlan,
    codes: *const u8,
    groups: &[StreamOuterGroup],
    acc: &[CAggAcc],
    cells: u32,
    values: &[StreamOuterDistinct],
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            if groups.is_empty() {
                return SiftStatus::Ok;
            }
            let p = &*p_raw;
            let s = &*(*p.plan).outer;
            let nkeys = s.nkeys.max(0) as usize;
            if scratch
                .as_ref()
                .is_none_or(|sc| sc.storage.len() < nkeys * VEC_LEN)
            {
                *scratch = Some(Box::new(OuterKvecScratch::new(nkeys)));
            }
            let sc = scratch.as_mut().unwrap_or_else(|| unreachable!());
            crate::try_status!(sc.merge_into(
                p,
                fold,
                groups,
                None,
                groups.len(),
                codes,
                acc.as_ptr().cast(),
                -1,
                ptr::null_mut(),
                u64::from(cells),
                err
            ));
            if values.is_empty() {
                return SiftStatus::Ok;
            }
            let mut m = p.distinct;
            let mut dbuf_i64 = [core::mem::MaybeUninit::<i64>::uninit(); VEC_LEN];
            let mut dbuf_i32 = [core::mem::MaybeUninit::<i32>::uninit(); VEC_LEN];
            let mut gidx = [core::mem::MaybeUninit::<u16>::uninit(); VEC_LEN];
            let nvalues = values.len();
            let single_dist = p.distinct.count_ones() == 1;
            let gidx_ptr = gidx.as_mut_ptr().cast::<u16>();
            let d32_ptr = dbuf_i32.as_mut_ptr().cast::<i32>();
            let d64_ptr = dbuf_i64.as_mut_ptr().cast::<i64>();
            while m != 0 {
                let j = m.trailing_zeros() as usize;
                m &= m - 1;
                let dt = (*s.agg.add(j)).arg.typid;
                let dvt = vec_type_of_oid(dt);
                let is_i32 = dvt == SVEC_I32;
                let mut n = 0usize;
                for (i, d) in values.iter().enumerate() {
                    if single_dist || usize::from(d.agg) == j {
                        *gidx_ptr.add(n) = d.group;
                        let w = outer_datum_word(dt, d.value);
                        if is_i32 {
                            *d32_ptr.add(n) = w as i32;
                        } else {
                            *d64_ptr.add(n) = w;
                        }
                        n += 1;
                    }
                    if n > 0 && (n == VEC_LEN || i + 1 == nvalues) {
                        let mut dv = CSiftVec::default();
                        dv.data = if is_i32 {
                            d32_ptr.cast()
                        } else {
                            d64_ptr.cast()
                        };
                        dv.len = n as u16;
                        dv.all_valid = true;
                        dv.dense = true;
                        dv.r#type = dvt;
                        let gidx_init = core::slice::from_raw_parts(gidx_ptr, n);
                        crate::try_status!(sc.merge_into(
                            p,
                            fold,
                            groups,
                            Some(gidx_init),
                            n,
                            codes,
                            ptr::null(),
                            j as i32,
                            (&raw mut dv).cast(),
                            0,
                            err
                        ));
                        n = 0;
                    }
                }
            }
            SiftStatus::Ok
        }
    })
}

pub(crate) unsafe fn two_outer_mark_spine(p_raw: *const StreamOuterPlan, matched: &[u64]) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &*p_raw;
        if p.spine.is_some() && !p.spine_hash.is_null() && sift_two_hash_left(p.spine_hash.cast()) {
            for (w, &mw) in matched.iter().enumerate() {
                let mut bits = mw;
                while bits != 0 {
                    let b = bits.trailing_zeros() as i64;
                    bits &= bits - 1;
                    sift_two_hash_mark_matched(p.spine_hash.cast(), (w as i64) * 64 + b);
                }
            }
        }
    }
}

pub(crate) unsafe fn two_cov_batch_view(
    u_raw: *mut CUnRun,
    b_raw: *const CSiftF2ExtBatch,
    out: &mut CTwoCovBatchView,
) {
    *out = CTwoCovBatchView::default();
    let (u, b) = unsafe { (&mut *u_raw, &*b_raw) };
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
    let (e, all_mask) = unsafe { (&*e_p, (*u.two_cov).all_arms_mask) };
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

pub(crate) unsafe fn two_par_plan_info(
    plan_raw: *const StreamPlan,
    op_raw: *const StreamOuterPlan,
    out: &mut CStreamParPlanInfo,
) {
    let plan = unsafe { &*plan_raw };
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
    u_pg_globals(&mut wm_kb, &mut hm_b, &mut ef);
    out.exact_float = ef;
    out.work_mem_bytes = wm_kb * 1024;
    out.hash_mem_bytes = hm_b;
    out.max_rows =
        unsafe { crate::c::sift_host_limit_get(c"float_sum_rows".as_ptr(), 137_438_953_472) };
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
        out.outer_disjoint = unsafe { (*op_raw).disjoint };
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

pub(crate) fn two_par_clone_outer_plan(op_raw: &StreamOuterPlan) -> *mut c_void {
    let cp = (*op_raw).clone();
    Box::into_raw(Box::new(cp)).cast()
}

pub(crate) unsafe fn two_par_drop_outer_plan(op_raw: *mut StreamOuterPlan) {
    if !op_raw.is_null() {
        drop(unsafe { Box::from_raw(op_raw) });
    }
}

pub(crate) unsafe fn two_par_fold_partials(fold: *mut u8, disjoint: u32) {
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

pub(crate) use crate::host::sift_par_pool_drain as two_par_pool_drain;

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

pub(crate) unsafe fn two_par_eval_filters(
    plan_raw: *const StreamPlan,
    bs_raw: *const CSiftBatchSel,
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (plan, bs) = (&*plan_raw, &*bs_raw);
        let spec = plan.base_spec();
        let fvec_off = (2 * spec.naggs) as usize;
        for j in 0..(spec.naggs.max(0) as usize) {
            let dst = keep_out.add(j * VEC_WORDS);
            if plan.filter[j].npred > 0 {
                sift_clause_eval(
                    &plan.filter[j],
                    args.add(fvec_off),
                    u32::from(bs.n_raw),
                    bs.mask.as_ptr(),
                    dst,
                );
            } else {
                ptr::copy_nonoverlapping(bs.mask.as_ptr(), dst, VEC_WORDS);
            }
        }
        let id_k = plan.base().id as usize;
        let id_v = &**keys.add(id_k);
        let id_type = if ((coded >> id_k) & 1) != 0 {
            UN_OID_INT8
        } else {
            (*spec.key.add(id_k)).typid
        };
        let mut n = 0usize;
        let mut nf = 0usize;
        let mut push_row = |row: u16| {
            let v = vec_valid_at(id_v, row);
            let id = if v {
                two_stream_word(id_v, id_type, row)
            } else {
                0
            };
            if nf == 0 || v != *fvalid_out.add(nf - 1) || id != *fid_out.add(nf - 1) {
                *fstart_out.add(nf) = n as u16;
                *fid_out.add(nf) = id;
                *fvalid_out.add(nf) = v;

                nf += 1;
            }
            *rows_out.add(n) = row;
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
        *fstart_out.add(nf) = n as u16;
        *nraw_out = bs.n_raw;
        *n_out = n as u16;
        *nf_out = nf as u16;
    }
}

pub(crate) unsafe fn pg_two_par_clone_outer_plan(
    outer_plan: *const u8,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = crate::f2::scope::unnest::two_plan::helpers::two_par_clone_outer_plan(
            &*outer_plan.cast::<StreamOuterPlan>(),
        )
    };
    Ok(())
}
pub(crate) unsafe fn pg_two_par_fold_partials(
    fold: *mut u8,
    disjoint: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::f2::scope::unnest::two_plan::helpers::two_par_fold_partials(fold, disjoint) };
    Ok(())
}
pub(crate) unsafe fn pg_two_par_pool_start(
    threads: i32,
    work_fn: unsafe extern "C" fn(i32, *mut c_void),
    stop_fn: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::scope::unnest::two_plan::helpers::two_par_pool_start(
            threads, work_fn, stop_fn, arg,
        )
    };
    Ok(())
}

pub(crate) unsafe fn pg_two_par_eval_filters(
    plan: *const u8,
    bs: *const u8,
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
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|_err| {
        unsafe {
            crate::f2::scope::unnest::two_plan::helpers::two_par_eval_filters(
                plan.cast(),
                bs.cast(),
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
    })
}
pub(crate) fn pg_two_par_finalize(
    acc: &[CAggAcc],
    naggs: i32,
    averages: u32,
    out_agg: &mut [CStreamParValue],
    out_valid: &mut u32,
) {
    let na = naggs.max(0) as usize;
    crate::f2::scope::unnest::two_plan::helpers::two_par_finalize(
        acc,
        na,
        averages,
        out_agg,
        &mut *out_valid,
    );
}
pub(crate) unsafe fn pg_two_par_emit_result(
    emit_cb: unsafe extern "C" fn(
        *mut c_void,
        i32,
        u16,
        *const *mut CSiftVec,
        u32,
        *const usize,
        u32,
    ),
    emit_words_cb: unsafe fn(*mut c_void, i32, *const i64, u32, *const usize, u32),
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
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|_err| {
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
    })
}
pub(crate) unsafe fn pg_two_par_call_serial(
    serial_cb: unsafe fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
        *const [u64; VEC_WORDS],
    ),
    finish_fact_cb: unsafe fn(*mut c_void),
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
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|_err| {
        let mut fs: crate::shared::CSiftBatchSel = FromZeros::new_zeroed();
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
    })
}
