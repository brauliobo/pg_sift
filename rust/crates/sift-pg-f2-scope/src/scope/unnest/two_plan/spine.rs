use crate::abi::consts::{FSUM_COUNT_MASK, FSUM_FLAG_SHIFT, FSUM_HI_SHIFT};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two_plan::{
    STREAM_OUTER_AGGS, STREAM_OUTER_KEY_CONST, STREAM_OUTER_KEY_NULL, STREAM_OUTER_KEY_SPINE,
    StreamOuterPlan, StreamPlan, StreamSpineMap, sift_agg_genkeys_datum, sift_agg_native_datum,
    t_pg_detoast_str, t_pg_genkeys_intern, t_pg_node_pred,
};
use crate::host::sift_rs_two_fold_eval_spine;
use crate::host::sift_two_fold_direct_attno as sift_rs_two_fold_direct_attno;
use crate::host::sift_two_fold_direct_const as sift_rs_two_fold_direct_const;
use crate::host::sift_two_fold_direct_spine as sift_rs_two_fold_direct_spine;
use crate::host::sift_two_fold_empty as sift_rs_two_fold_empty;
use crate::host::{
    sift_two_hash_collid, sift_two_hash_has_match, sift_two_hash_nkeys, sift_two_hash_nrows,
    sift_two_hash_null_safe, sift_two_hash_row_at, sift_two_hash_spilled,
    sift_two_hash_spine_typid, sift_two_hash_unique_keys,
};
use crate::shared::{CSiftTwoGranCov, CSiftVec};
use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::agg::{SVEC_I32, SVEC_I64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::group::{Acc, fsum_add, fsum_combine};
use sift_f2_agg::unnest::two_stream_exec::{
    is_outer_fixed_type, is_outer_int_type, spine_ht_insert, spine_ht_probe,
};
use sift_pg_base::abi::sift_types::CAggAcc;
const SPINE_SUM_NAN: u32 = 1;
const FSUM_PINF: u32 = 2;
const FSUM_NINF: u32 = 4;
const SPINE_SUM_POS_ZERO: u32 = 8;
const FSUM_F8_SAFE_TOP: i32 = 79;
const SPINE_SUM_BITS: i32 = 26;
const SIFT_NAN_ACC8_MASK: u8 = 0; // SIFT_NAN_ACC8: quiet NaN fold mask
#[inline]
pub(crate) fn fsum_count_acc(a: &CAggAcc) -> i64 {
    ((a.n as u64) & FSUM_COUNT_MASK) as i64
}
#[inline]
fn fsum_top_acc(a: &CAggAcc) -> i32 {
    (((a.n as u64) >> FSUM_HI_SHIFT) & 0xff) as i32 - 1
}
#[inline]
fn fsum_flags_acc(a: &CAggAcc) -> u32 {
    ((a.n as u64) >> FSUM_FLAG_SHIFT) as u32
}
#[inline]
pub(crate) fn fsum_add_acc(a: &mut CAggAcc, x: f64, nan_op: u32) {
    let mut v = Acc {
        n: a.n,
        v0: a.v0,
        v1: a.v1,
        aux: a.aux,
    };
    let mask = if nan_op == 0 { SIFT_NAN_ACC8_MASK } else { 1 };
    fsum_add(&mut v, x, mask);
    a.n = v.n;
    a.v0 = v.v0;
    a.v1 = v.v1;
    a.aux = v.aux;
}
#[inline]
fn acc_to_core(a: &CAggAcc) -> Acc {
    Acc {
        n: a.n,
        v0: a.v0,
        v1: a.v1,
        aux: a.aux,
    }
}
#[inline]
pub(crate) fn fsum_combine_acc(d: &mut CAggAcc, s: &CAggAcc) {
    let mut dv = acc_to_core(d);
    let sv = acc_to_core(s);
    fsum_combine(&mut dv, &sv, SIFT_NAN_ACC8_MASK);
    (d.n, d.v0, d.v1, d.aux) = (dv.n, dv.v0, dv.v1, dv.aux);
}
#[inline]
pub(crate) fn two_stream_accumulate_acc(
    acc: &mut CAggAcc,
    avg: bool,
    score: f64,
    max_rows: i64,
) -> bool {
    acc.n += 1;
    if avg {
        fsum_add_acc(acc, score, 0);
        return fsum_top_acc(acc) < FSUM_F8_SAFE_TOP && fsum_count_acc(acc) < max_rows;
    }
    true
}
#[inline]
pub(crate) fn two_stream_combine_acc(
    dst: &mut CAggAcc,
    src: &CAggAcc,
    avg: bool,
    max_rows: i64,
) -> bool {
    if avg {
        if fsum_count_acc(src) == 0 {
            return true;
        }
        fsum_combine_acc(dst, src);
        return fsum_top_acc(dst) < FSUM_F8_SAFE_TOP && fsum_count_acc(dst) < max_rows;
    }
    dst.n += src.n;
    true
}
#[inline]
pub(crate) fn fsum_value_unchecked_acc(a: &CAggAcc) -> f64 {
    let flags = fsum_flags_acc(a);
    if (flags & SPINE_SUM_NAN) != 0 {
        let nan = f64::from_bits(a.v0);
        return if fsum_count_acc(a) == 1 {
            nan
        } else {
            f64::from_bits(a.v0 | 0x0008_0000_0000_0000)
        };
    }
    if (flags & (FSUM_PINF | FSUM_NINF)) == (FSUM_PINF | FSUM_NINF) {
        return f64::INFINITY - f64::INFINITY;
    }
    if (flags & (FSUM_PINF | FSUM_NINF)) != 0 {
        return if (flags & FSUM_PINF) != 0 {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        };
    }
    let top = fsum_top_acc(a);
    if top < 0 {
        return if (flags & SPINE_SUM_POS_ZERO) != 0 {
            0.0
        } else {
            -0.0
        };
    }
    let t = (i128::from(a.v0 as i64) << (2 * SPINE_SUM_BITS))
        + (i128::from(a.v1) << SPINE_SUM_BITS)
        + i128::from(a.aux);
    let exp = SPINE_SUM_BITS * (top - 2) - 1074;
    scale_pow2(t as f64, exp)
}
#[inline]
fn scale_pow2(mut x: f64, mut exp: i32) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    while exp > 1023 {
        x *= f64::from_bits(0x7fe0_0000_0000_0000); // 2^1023
        exp -= 1023;
    }
    while exp < -1022 {
        x *= f64::from_bits(0x0010_0000_0000_0000); // 2^-1022
        exp += 1022;
    }
    x * f64::from_bits(((exp + 1023) as u64) << 52)
}
pub(crate) unsafe fn fsum_value_acc(
    a: &CAggAcc,
    val_out: &mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sum = fsum_value_unchecked_acc(a);
    if sum.is_infinite() && (fsum_flags_acc(a) & (FSUM_PINF | FSUM_NINF)) == 0 {
        return unsafe { u_pg_float_overflow(err) };
    }
    *val_out = sum;
    SiftStatus::Ok
}
#[inline]
pub(crate) fn outer_datum_word(t: u32, d: usize) -> i64 {
    match t {
        UN_OID_INT2 => i64::from(d as i16),
        UN_OID_INT4 | UN_OID_DATE => i64::from(d as i32),
        UN_OID_BOOL => i64::from((d & 0xff) != 0),
        _ => d as i64,
    }
}
#[inline]
pub(crate) fn two_stream_word(v: &CSiftVec, typid: u32, r: u16) -> i64 {
    unsafe {
        let ru = r as usize;
        let val = if v.r#type == SVEC_I64 {
            *v.data.cast::<i64>().add(ru)
        } else if v.r#type == SVEC_I32 {
            i64::from(*v.data.cast::<i32>().add(ru))
        } else {
            i64::from(*v.data.cast::<u8>().add(ru))
        };
        match typid {
            UN_OID_INT2 => i64::from(val as i16),
            UN_OID_INT4 | UN_OID_DATE => i64::from(val as i32),
            UN_OID_BOOL => i64::from(val != 0),
            _ => val,
        }
    }
}
#[inline]
pub(crate) unsafe fn two_stream_word_datum(
    word: i64,
    typid: u32,
    codes: *const c_void,
    coded: u32,
    k: usize,
) -> usize {
    if ((coded >> k) & 1) != 0 {
        return unsafe { sift_agg_genkeys_datum(codes, k as c_int, word) };
    }
    match typid {
        UN_OID_INT2 => (word as i16 as u16) as usize,
        UN_OID_INT4 | UN_OID_DATE => (word as i32 as u32) as usize,
        UN_OID_BOOL => usize::from(word != 0),
        _ => word as usize,
    }
}
#[inline]
pub(crate) unsafe fn two_stream_key(
    v: *const CSiftVec,
    typid: u32,
    row: u16,
    codes: *const c_void,
    coded: u32,
    k: usize,
) -> usize {
    unsafe {
        if ((coded >> k) & 1) != 0 {
            let code = *(*v).data.cast::<i64>().add(row as usize);
            return sift_agg_genkeys_datum(codes, k as c_int, code);
        }
        sift_agg_native_datum(v, row, typid, 0)
    }
}
pub(crate) unsafe fn outer_add_lit(
    out: &mut StreamOuterPlan,
    t: u32,
    d: usize,
    word_out: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let is_str = t == UN_OID_TEXT || t == UN_OID_VARCHAR;
        let mut sv = crate::shared::CSiftStrView::empty();
        if is_str {
            let (mut ptr, mut len) = (ptr::null(), 0u32);
            crate::try_status!(t_pg_detoast_str(d, &mut ptr, &mut len, err));
            let bytes = slice::from_raw_parts(ptr.cast::<u8>(), len as usize);
            for (i, existing) in out.lit_sv.iter().enumerate() {
                if existing.len == len && existing.as_bytes() == bytes {
                    *word_out = -((i as i64) + 1);
                    return SiftStatus::Ok;
                }
            }
            let copy = u_pg_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                (len as usize).max(1),
                0,
                false,
                err,
            );
            if copy.is_null() {
                return status_from_err(err);
            }
            if len > 0 {
                ptr::copy_nonoverlapping(bytes.as_ptr(), copy.cast::<u8>(), len as usize);
            }
            sv = make_str_view(copy.cast::<u8>(), len);
        }
        let mut copied = 0usize;
        crate::try_status!(u_pg_datum_copy(
            ptr::null_mut(),
            d,
            false,
            -1,
            &mut copied,
            err
        ));
        let idx = out.lit_sv.len();
        out.lit_sv.push(sv);
        out.lit_datum.push(copied);
        *word_out = -((idx as i64) + 1);
        SiftStatus::Ok
    }
}
struct SpineBuildArgs<'a0, 'a1, 'a2> {
    out: &'a0 mut StreamOuterPlan,
    plan: &'a1 StreamPlan,
    inputs: *const c_void,
    fold: *mut c_void,
    spine: *mut c_void,
    spine_keys: *const sift_abi::PgList,
    codes: *mut c_void,
    coded: u32,
    ok_out: &'a2 mut bool,
    err: *mut SiftErrBuf,
}
unsafe fn spine_build(
    SpineBuildArgs {
        out,
        plan,
        inputs,
        fold,
        spine,
        spine_keys,
        codes,
        coded,
        ok_out,
        err,
    }: SpineBuildArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        let spec = &*plan.outer;
        let base = plan.base_spec();
        let nskeys = if spine_keys.is_null() {
            0
        } else {
            sift_r3_pg_list_len(spine_keys)
        };
        let nrows64 = sift_two_hash_nrows(spine.cast());
        if sift_two_hash_spilled(spine.cast())
            || !sift_two_hash_unique_keys(spine.cast())
            || sift_two_hash_has_match(spine.cast())
            || nskeys <= 0
            || nskeys > 32
            || nskeys != sift_two_hash_nkeys(spine.cast())
            || nrows64 > i64::from(u32::MAX / 2)
        {
            return SiftStatus::Ok;
        }
        let nsk = nskeys as usize;
        let nrows = nrows64 as u32;
        let mut sm = StreamSpineMap {
            nskeys: nsk,
            nproj: 0,
            proj_slot: [-1; 32],
            src: [[0; 32]; 32],
            src_const: [[0; 32]; 32],
            null_safe: 0,
            coded_keys: 0,
            nrows,
            ht_mask: 0,
            ht: Vec::new(),
            join_keys: Vec::new(),
            join_valid: Vec::new(),
            proj_keys: Vec::new(),
            proj_valid: Vec::new(),
        };
        let mut var_key = [-1i32; 32];
        for s in 0..nsk {
            let v_node = sift_r3_pg_list_nth(spine_keys, s as c_int);
            let mut vi = CUNodeInfo::default();
            u_pg_node_unpack(v_node, false, &mut vi);
            let att = (vi.i2 - 1) as usize;
            let ct = vi.oid;
            let st = sift_two_hash_spine_typid(spine.cast(), s as c_int);
            let fixed = is_outer_fixed_type(ct)
                && is_outer_fixed_type(st)
                && (ct == st || (is_outer_int_type(ct) && is_outer_int_type(st)));
            let coll = sift_two_hash_collid(spine.cast(), s as c_int);
            let is_str = !fixed
                && (ct == UN_OID_TEXT || ct == UN_OID_VARCHAR)
                && st == ct
                && t_pg_node_pred(
                    core::ptr::with_exposed_provenance(coll as usize),
                    ptr::null(),
                    8,
                );
            if !fixed && !is_str {
                return SiftStatus::Ok;
            }
            if sift_two_hash_null_safe(spine.cast(), s as c_int) {
                sm.null_safe |= 1u32 << s;
            }
            for (a, arm) in plan.arms.iter().enumerate() {
                let o = &arm.out[att];
                if !o.constant.is_null() {
                    let mut ci = CUNodeInfo::default();
                    u_pg_node_unpack(o.constant.cast(), false, &mut ci);
                    sm.src[a][s] = if ci.b1 {
                        STREAM_OUTER_KEY_NULL
                    } else {
                        STREAM_OUTER_KEY_CONST
                    };
                    if !ci.b1 && fixed {
                        sm.src_const[a][s] = outer_datum_word(ct, ci.val);
                    }
                } else {
                    let arm_nkeys = (*(*arm.state).spec).nkeys;
                    if o.slot < 0 || o.slot >= arm_nkeys {
                        return SiftStatus::Ok;
                    }
                    let j = arm.key[o.slot as usize];
                    let bk = &*base.key.add(j as usize);
                    if fixed {
                        if !is_outer_fixed_type(bk.typid) {
                            return SiftStatus::Ok;
                        }
                    } else {
                        if bk.typid != ct
                            || codes.is_null()
                            || ((coded >> j) & 1) == 0
                            || !t_pg_node_pred(
                                core::ptr::with_exposed_provenance(bk.collid as usize),
                                ptr::null(),
                                8,
                            )
                            || (var_key[s] >= 0 && var_key[s] != j)
                        {
                            return SiftStatus::Ok;
                        }
                        var_key[s] = j;
                        sm.coded_keys |= 1u32 << s;
                    }
                    sm.src[a][s] = j as i8;
                }
            }
            if is_str {
                for (a, arm) in plan.arms.iter().enumerate() {
                    if sm.src[a][s] == STREAM_OUTER_KEY_CONST {
                        let mut ci = CUNodeInfo::default();
                        u_pg_node_unpack(arm.out[att].constant.cast(), false, &mut ci);
                        if var_key[s] >= 0 {
                            crate::try_status!(t_pg_genkeys_intern(
                                codes,
                                var_key[s],
                                ci.val,
                                &mut sm.src_const[a][s],
                                err,
                            ));
                        } else {
                            crate::try_status!(outer_add_lit(
                                out,
                                ct,
                                ci.val,
                                &mut sm.src_const[a][s],
                                err
                            ));
                        }
                    }
                }
            }
        }
        for k in 0..(spec.nkeys.max(0) as usize) {
            if ((out.spine_keys >> k) & 1) != 0 {
                sm.proj_slot[k] = sm.nproj as i8;
                sm.nproj += 1;
            }
        }
        if nrows > 0 {
            let mut ht_cap = 16u32;
            while ht_cap < nrows * 2 {
                ht_cap <<= 1;
            }
            sm.ht_mask = ht_cap - 1;
            sm.ht = vec![0u32; ht_cap as usize];
            sm.join_keys = vec![0i64; (nrows as usize) * nsk];
            sm.join_valid = vec![0u32; nrows as usize];
            if sm.nproj > 0 {
                sm.proj_keys = vec![0i64; (nrows as usize) * sm.nproj];
                sm.proj_valid = vec![0u32; nrows as usize];
            }
            for r in 0..nrows {
                let mut rkeys = ptr::null();
                let mut rnulls = ptr::null();
                let slot = sift_two_hash_row_at(spine.cast(), r as i64, &mut rkeys, &mut rnulls);
                let jbase = (r as usize) * nsk;
                let mut jv = 0u32;
                let mut can_match = true;
                for s in 0..nsk {
                    if *rnulls.add(s) {
                        sm.join_keys[jbase + s] = 0;
                        if ((sm.null_safe >> s) & 1) == 0 {
                            can_match = false;
                        }
                    } else {
                        let st = sift_two_hash_spine_typid(spine.cast(), s as c_int);
                        let rk = (*rkeys.add(s)) as usize;
                        if is_outer_fixed_type(st) {
                            sm.join_keys[jbase + s] = outer_datum_word(st, rk);
                        } else if var_key[s] >= 0 {
                            crate::try_status!(t_pg_genkeys_intern(
                                codes,
                                var_key[s],
                                rk,
                                &mut sm.join_keys[jbase + s],
                                err,
                            ));
                        } else {
                            crate::try_status!(outer_add_lit(
                                out,
                                st,
                                rk,
                                &mut sm.join_keys[jbase + s],
                                err
                            ));
                        }
                        jv |= 1u32 << s;
                    }
                }
                sm.join_valid[r as usize] = jv;
                if can_match {
                    spine_ht_insert(
                        &mut sm.ht,
                        sm.ht_mask,
                        &sm.join_keys[jbase..jbase + nsk],
                        jv,
                        r,
                    );
                }
                for k in 0..(spec.nkeys.max(0) as usize) {
                    let ps = sm.proj_slot[k];
                    if ps >= 0 {
                        let sk = &*spec.key.add(k);
                        let mut d = 0usize;
                        let mut nonnull = false;
                        crate::try_status!(sift_rs_two_fold_eval_spine(
                            fold.cast(),
                            inputs.cast(),
                            sk.attno - 1,
                            slot.cast(),
                            &mut d,
                            &mut nonnull,
                            err,
                        ));
                        if nonnull {
                            sm.proj_valid[r as usize] |= 1u32 << ps;
                            let dst = &mut sm.proj_keys[(r as usize) * sm.nproj + (ps as usize)];
                            if is_outer_fixed_type(sk.typid) {
                                *dst = outer_datum_word(sk.typid, d);
                            } else {
                                crate::try_status!(outer_add_lit(out, sk.typid, d, dst, err));
                            }
                        }
                    }
                }
            }
        }
        out.spine = Some(sm);
        out.spine_hash = spine;
        *ok_out = true;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn spine_probe(
    p: &StreamOuterPlan,
    arm: u8,
    words: *const *mut CSiftVec,
    row: u16,
    direct_words: *const i64,
    key_valid: u32,
) -> i64 {
    unsafe {
        let Some(sm) = &p.spine else {
            return -1;
        };
        if sm.nrows == 0 {
            return -1;
        }
        let base = (*p.plan).base_spec();
        let mut svals = [0i64; 32];
        let mut svalid = 0u32;
        for s in 0..sm.nskeys {
            let src = sm.src[arm as usize][s];
            if src == STREAM_OUTER_KEY_NULL {
                if ((sm.null_safe >> s) & 1) == 0 {
                    return -1;
                }
            } else if src == STREAM_OUTER_KEY_CONST {
                svals[s] = sm.src_const[arm as usize][s];
                svalid |= 1u32 << s;
            } else if ((key_valid >> src) & 1) == 0 {
                if ((sm.null_safe >> s) & 1) == 0 {
                    return -1;
                }
            } else {
                let su = src as usize;
                let t = if ((sm.coded_keys >> s) & 1) != 0 {
                    UN_OID_INT8
                } else {
                    (*base.key.add(su)).typid
                };
                svals[s] = if !direct_words.is_null() {
                    *direct_words.add(su)
                } else {
                    two_stream_word(&**words.add(su), t, row)
                };
                svalid |= 1u32 << s;
            }
        }
        spine_ht_probe(
            &sm.ht,
            sm.ht_mask,
            &sm.join_keys,
            &sm.join_valid,
            sm.nskeys,
            &svals,
            svalid,
        )
    }
}
pub(crate) struct TwoStreamOuterPlanBuildArgs<'a0, 'a1> {
    pub(crate) plan: &'a0 StreamPlan,
    pub(crate) inputs: *const c_void,
    pub(crate) fold: *mut c_void,
    pub(crate) spine: *mut c_void,
    pub(crate) spine_keys: *const sift_abi::PgList,
    pub(crate) codes: *mut c_void,
    pub(crate) coded: u32,
    pub(crate) disjoint: bool,
    pub(crate) out_opt: &'a1 mut Option<StreamOuterPlan>,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn two_stream_outer_plan_build(
    TwoStreamOuterPlanBuildArgs {
        plan,
        inputs,
        fold,
        spine,
        spine_keys,
        codes,
        coded,
        disjoint,
        out_opt,
        err,
    }: TwoStreamOuterPlanBuildArgs<'_, '_>,
) -> SiftStatus {
    *out_opt = None;
    let spec = unsafe { &*plan.outer };
    let base = plan.base_spec();
    if spec.nkeys == 0
        || spec.nsets != 0
        || spec.naggs > STREAM_OUTER_AGGS as c_int
        || spec.nfilters != 0
        || !unsafe { sift_rs_two_fold_empty(fold.cast()) }
    {
        return SiftStatus::Ok;
    }
    let mut out = StreamOuterPlan {
        plan: plan as *const StreamPlan,
        inputs,
        spine_hash: ptr::null_mut(),
        spine: None,
        key: [[STREAM_OUTER_KEY_NULL; 32]; 32],
        key_source: [-1; 32],
        const_word: [[0; 32]; 32],
        lit_sv: Vec::new(),
        lit_datum: Vec::new(),
        strings: 0,
        jsonb: 0,
        spine_keys: 0,
        disjoint: 0,
        distinct: 0,
        f64_mask: 0,
        sums: 0,
        counts: 0,
        averages: 0,
    };
    let mut mixed_nonfixed_const = false;
    for (k, sk) in unsafe { sift_pg_base::guard::opt_slice(spec.key, spec.nkeys as usize) }
        .iter()
        .enumerate()
    {
        let t = sk.typid;
        let att = sk.attno - 1;
        if !unsafe {
            t_pg_node_pred(
                core::ptr::with_exposed_provenance(sk.collid as usize),
                ptr::null(),
                8,
            )
        } || (!is_outer_fixed_type(t)
            && t != UN_OID_TEXT
            && t != UN_OID_VARCHAR
            && t != UN_OID_JSONB)
        {
            return SiftStatus::Ok;
        }
        if t == UN_OID_TEXT || t == UN_OID_VARCHAR {
            out.strings |= 1u32 << k;
        } else if t == UN_OID_JSONB {
            out.jsonb |= 1u32 << k;
        }
        if unsafe { sift_rs_two_fold_direct_spine(inputs.cast(), att) } {
            if spine.is_null() {
                return SiftStatus::Ok;
            }
            out.spine_keys |= 1u32 << k;
            for a in 0..plan.arms.len() {
                out.key[a][k] = STREAM_OUTER_KEY_SPINE;
            }
            continue;
        }
        let oc = unsafe { sift_rs_two_fold_direct_const(inputs.cast(), att) };
        if !oc.is_null() {
            let mut ci = CUNodeInfo::default();
            unsafe { u_pg_node_unpack(oc.cast(), false, &mut ci) };
            let mut w = 0i64;
            if !ci.b1 {
                if is_outer_fixed_type(t) {
                    w = outer_datum_word(t, ci.val);
                } else {
                    crate::try_status!(unsafe { outer_add_lit(&mut out, t, ci.val, &mut w, err) });
                }
            }
            for a in 0..plan.arms.len() {
                out.key[a][k] = if ci.b1 {
                    STREAM_OUTER_KEY_NULL
                } else {
                    STREAM_OUTER_KEY_CONST
                };
                out.const_word[a][k] = w;
            }
            continue;
        }
        let input = unsafe { sift_rs_two_fold_direct_attno(inputs.cast(), att, true) } - 1;
        if input < 0 {
            return SiftStatus::Ok;
        }
        let mut source = -1i32;
        let mut has_var = false;
        let mut has_const = false;
        for (a, arm) in plan.arms.iter().enumerate() {
            let v = &arm.out[input as usize];
            out.key[a][k] = STREAM_OUTER_KEY_NULL;
            if !v.constant.is_null() {
                let mut ci = CUNodeInfo::default();
                unsafe { u_pg_node_unpack(v.constant.cast(), false, &mut ci) };
                if ci.b1 {
                    continue;
                }
                if ci.oid != t && !(is_outer_int_type(ci.oid) && is_outer_int_type(t)) {
                    return SiftStatus::Ok;
                }
                out.key[a][k] = STREAM_OUTER_KEY_CONST;
                if is_outer_fixed_type(t) {
                    out.const_word[a][k] = outer_datum_word(ci.oid, ci.val);
                } else {
                    let mut cw = 0i64;
                    crate::try_status!(unsafe { outer_add_lit(&mut out, t, ci.val, &mut cw, err) });
                    out.const_word[a][k] = cw;
                }
                has_const = true;
                continue;
            }
            let arm_nkeys = unsafe { (*(*arm.state).spec).nkeys };
            if v.slot >= arm_nkeys {
                return SiftStatus::Ok;
            }
            let j = arm.key[v.slot as usize];
            if (source >= 0 && source != j) || unsafe { (*base.key.add(j as usize)).typid } != t {
                return SiftStatus::Ok;
            }
            source = j;
            out.key[a][k] = j as i8;
            out.key_source[k] = j as i8;
            has_var = true;
        }
        if has_var && has_const && !is_outer_fixed_type(t) {
            mixed_nonfixed_const = true;
        }
    }
    if !spine.is_null() {
        let mut sp_ok = false;
        crate::try_status!(unsafe {
            spine_build(SpineBuildArgs {
                out: &mut out,
                plan,
                inputs,
                fold,
                spine,
                spine_keys,
                codes,
                coded,
                ok_out: &mut sp_ok,
                err,
            })
        });
        if !sp_ok {
            return SiftStatus::Ok;
        }
    }
    for (j, a) in unsafe { sift_pg_base::guard::opt_slice(spec.agg, spec.naggs as usize) }
        .iter()
        .enumerate()
    {
        let bit = 1u32 << j;
        if a.kind == sift_abi::agg::SAGG_COUNT_STAR {
            out.counts |= bit;
            continue;
        }
        let attno = unsafe { sift_rs_two_fold_direct_attno(inputs.cast(), a.arg.attno - 1, false) };
        if attno < 0 {
            return SiftStatus::Ok;
        }
        if a.kind == sift_abi::agg::SAGG_COUNT_DISTINCT {
            if a.nxcols != 0 || !is_outer_int_type(a.arg.typid) {
                return SiftStatus::Ok;
            }
            let mut fact_id = disjoint && !mixed_nonfixed_const && attno > 0;
            for arm in &plan.arms {
                if !fact_id {
                    break;
                }
                fact_id = arm.out[(attno - 1) as usize].slot == arm.id;
            }
            if fact_id {
                out.disjoint |= bit;
            } else {
                out.distinct |= bit;
            }
        } else if a.kind == sift_abi::agg::SAGG_SUM || a.kind == sift_abi::agg::SAGG_AVG {
            if a.arg.typid == UN_OID_FLOAT8 {
                out.f64_mask |= bit;
            } else if !is_outer_int_type(a.arg.typid) {
                return SiftStatus::Ok;
            }
            out.sums |= bit;
        } else if a.kind != sift_abi::agg::SAGG_COUNT {
            return SiftStatus::Ok;
        }
    }
    for j in 0..(base.naggs as usize) {
        if unsafe { (*base.agg.add(j)).kind } == sift_abi::agg::SAGG_AVG {
            out.averages |= 1u32 << j;
        }
    }
    *out_opt = Some(out);
    SiftStatus::Ok
}
#[inline]
fn two_cov_hash(part_gen: u64, granule: u32) -> u32 {
    let mut x = part_gen ^ (u64::from(granule).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    x as u32
}
unsafe fn two_cov_find_exact(
    cov: *const CUnnestCoverage,
    part_gen: u64,
    granule: u32,
) -> *const CSiftTwoGranCov {
    unsafe {
        if cov.is_null() {
            return ptr::null();
        }
        let c = &*cov;
        if c.nentries == 0 || c.ht.is_null() {
            return ptr::null();
        }
        let mut pos = two_cov_hash(part_gen, granule) & c.hmask;
        loop {
            let idx = *c.ht.add(pos as usize);
            if idx == 0 {
                return ptr::null();
            }
            let e = c.entries.add((idx - 1) as usize);
            if (*e).part_gen == part_gen && (*e).granule == granule {
                return e;
            }
            pos = (pos + 1) & c.hmask;
        }
    }
}
pub(crate) unsafe fn two_cov_find(
    cov: *const CUnnestCoverage,
    part_gen: u64,
    granule: u32,
) -> *const CSiftTwoGranCov {
    unsafe {
        let e = two_cov_find_exact(cov, part_gen, granule);
        if !e.is_null() {
            e
        } else {
            two_cov_find_exact(cov, part_gen, u32::MAX)
        }
    }
}
