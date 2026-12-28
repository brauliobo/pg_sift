use super::abi::{CPgInterval, SIFT_SCOPE_KEY_REL_MAX_KEYS, key_rel_group_at};
use crate::abi::consts::{DT_NOBEGIN, DT_NOEND, END_TIMESTAMP, MIN_TIMESTAMP};
use crate::f2::scope::common::{DATEVAL_NOBEGIN, DATEVAL_NOEND};
use crate::f2::scope::common::{Datum, Oid};
use crate::scope::exec::run::core::{scope_key_code, sort_dedup_key_idx};
use crate::scope::exec::run::pg::{
    F2sPgDatumOpArgs, F2sPgTzOpArgs, child_next, datum_copy, deconstruct_array_raw, eq2_coll,
    eval_expr, f2s_pg_datum_op, f2s_pg_tz_op, hash1_coll, list_len, list_nth, pg_alloc, slot_col,
    type_ops, tz_is_utc,
};
use crate::shared::CScopeSpec;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{
    GRAIN_DAY, GRAIN_WEEK, bucket_end, bucket_start, check_date_utc_bucket_safe,
    eval_date_col_bound, eval_inf_bound, eval_tz_to_ts_dst, intersect_sorted_keys, sort_dedup_i64,
};
use sift_f2_agg::scope::merge_lookup::fmix64;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{scope_day_of, scope_month_of};
const MONTH_WINDOW_MAX: i64 = 600;
const BOUND_OK: i32 = 0;
const BOUND_EMPTY: i32 = 1;
const BOUND_FALLBACK: i32 = 2;
const UTC_ONLY_BOUND: i32 = 1 << 8;
const PG_DATE_MIN: i32 = -2_451_545;
const PG_DATE_MAX: i32 = 2_147_483_494;
const BT_LESS_EQUAL_STRAT: i32 = 2;
use crate::abi::consts::BT_GREATER_STRATEGY;
#[inline]
const fn is_valid_date(d: i32) -> bool {
    d >= PG_DATE_MIN && d <= PG_DATE_MAX
}
#[derive(Debug)]
pub struct ScopeKeyListOut {
    pub keys: Vec<i64>,
    pub kr_vals: Vec<*mut Datum>,
    pub kr_nulls: Vec<*mut bool>,
}
#[derive(Debug)]
pub struct ScopeKeyListArgs<'a0> {
    pub key_es: *mut c_void,
    pub key_type: Oid,
    pub array: bool,
    pub rel_ps: *mut c_void,
    pub km: *mut c_void,
    pub ec: *mut c_void,
    pub n_group_cols: i32,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn scope_key_list(
    ScopeKeyListArgs {
        key_es,
        key_type,
        array,
        rel_ps,
        km,
        ec,
        n_group_cols,
        err,
    }: ScopeKeyListArgs<'_>,
) -> Result<Option<ScopeKeyListOut>, SiftStatus> {
    unsafe {
        let mut named: Vec<i64> = Vec::new();
        let has_key = !key_es.is_null();
        if has_key {
            let (d, isnull) = eval_expr(key_es, ec, err)?;
            if !isnull {
                if !array {
                    named.push(scope_key_code(key_type, km, d, err)?);
                } else {
                    let (_, elems, nulls, n_d) = deconstruct_array_raw(d, err)?;
                    for i in 0..n_d {
                        if !*nulls.add(i) {
                            let v = *elems.add(i);
                            named.push(scope_key_code(key_type, km, v, err)?);
                        }
                    }
                    let u = sort_dedup_i64(&mut named);
                    named.truncate(u);
                }
            }
        }
        if rel_ps.is_null() {
            return Ok(Some(ScopeKeyListOut {
                keys: named,
                kr_vals: Vec::new(),
                kr_nulls: Vec::new(),
            }));
        }
        let ng = n_group_cols.max(0) as usize;
        let mut raw_keys: Vec<i64> = Vec::with_capacity(64);
        let mut raw_v: Vec<*mut Datum> = Vec::new();
        let mut raw_n: Vec<*mut bool> = Vec::new();
        loop {
            let sl = child_next(rel_ps, err)?;
            if sl.is_null() {
                break;
            }
            let (d, isnull, typid, _, _) = slot_col(sl.cast(), 1, err)?;
            if isnull {
                continue;
            }
            if raw_keys.len() == SIFT_SCOPE_KEY_REL_MAX_KEYS {
                return Ok(None);
            }
            raw_keys.push(scope_key_code(typid, km, d, err)?);
            if ng > 0 {
                let gv = (pg_alloc(ng * size_of::<Datum>(), false, err)?).cast::<Datum>();
                let gn = (pg_alloc(ng * size_of::<bool>(), false, err)?).cast::<bool>();
                for c in 0..ng {
                    let (cv, cn, _, len, byval) = slot_col(sl.cast(), (c + 2) as i32, err)?;
                    *gn.add(c) = cn;
                    *gv.add(c) = if cn {
                        0
                    } else {
                        datum_copy(cv, byval, len, err)?.0
                    };
                }
                raw_v.push(gv);
                raw_n.push(gn);
            }
        }
        let (got, mut gvals, mut gnulls) = if ng == 0 {
            let u = sort_dedup_i64(&mut raw_keys);
            raw_keys.truncate(u);
            (raw_keys, Vec::new(), Vec::new())
        } else {
            let (u_keys, ord) = sort_dedup_key_idx(&raw_keys);
            let gv = ord.iter().map(|&i| raw_v[i as usize]).collect();
            let gn = ord.iter().map(|&i| raw_n[i as usize]).collect();
            (u_keys, gv, gn)
        };
        if !has_key {
            return Ok(Some(ScopeKeyListOut {
                keys: got,
                kr_vals: gvals,
                kr_nulls: gnulls,
            }));
        }
        let cap = named.len().min(got.len());
        let mut out_keys = vec![0i64; cap];
        let mut gidx = if ng > 0 {
            vec![0usize; cap]
        } else {
            Vec::new()
        };
        let n = intersect_sorted_keys(
            &named,
            &got,
            &mut out_keys,
            if ng > 0 { Some(&mut gidx) } else { None },
        );
        out_keys.truncate(n);
        if ng > 0 {
            gvals = gidx[..n].iter().map(|&i| gvals[i]).collect();
            gnulls = gidx[..n].iter().map(|&i| gnulls[i]).collect();
        }
        Ok(Some(ScopeKeyListOut {
            keys: out_keys,
            kr_vals: gvals,
            kr_nulls: gnulls,
        }))
    }
}
#[derive(Debug)]
pub struct KrGroup {
    pub vals: *mut Datum,
    pub nulls: *mut bool,
    pub keys: Vec<i64>,
}
pub unsafe fn scope_group_kr(
    sp: &CScopeSpec,
    keys: &[i64],
    kr_vals: &[*mut Datum],
    kr_nulls: &[*mut bool],
    err: &mut SiftErrBuf,
) -> Result<Vec<KrGroup>, SiftStatus> {
    unsafe {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let nkg = sp.nkey_rel_key_groups.max(0) as usize;
        let mut eq_f = Vec::with_capacity(nkg);
        let mut hash_f = Vec::with_capacity(nkg);
        let mut colls = Vec::with_capacity(nkg);
        for c in 0..nkg {
            let kg = key_rel_group_at(sp, c);
            let (eq, hash, _, _, _) = type_ops(kg.r#type, err)?;
            eq_f.push(eq);
            hash_f.push(hash);
            colls.push(kg.coll);
        }
        let ht_cap = (keys.len() * 2).next_power_of_two().max(16);
        let mask = ht_cap - 1;
        let mut ht = vec![0u32; ht_cap];
        let mut groups: Vec<KrGroup> = Vec::new();
        for (i, &k) in keys.iter().enumerate() {
            let mut hv = 0u32;
            for c in 0..nkg {
                let is_null = *kr_nulls[i].add(c);
                let ch = if is_null {
                    0x9e37_79b9u32
                } else {
                    let v = *kr_vals[i].add(c);
                    hash1_coll(hash_f[c], colls[c], v, err)?
                };
                hv ^= fmix64(
                    u64::from(ch).wrapping_add((c as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)),
                ) as u32;
            }
            let (mut h, mut found) = ((hv as usize) & mask, None);
            while ht[h] != 0 {
                let gi = (ht[h] - 1) as usize;
                let mut same = true;
                for c in 0..nkg {
                    let (n_a, n_b) = (*groups[gi].nulls.add(c), *kr_nulls[i].add(c));
                    if n_a != n_b {
                        same = false;
                        break;
                    }
                    if !n_b {
                        let (va, vb) = (*groups[gi].vals.add(c), *kr_vals[i].add(c));
                        if !eq2_coll(eq_f[c], colls[c], va, vb, err)? {
                            same = false;
                            break;
                        }
                    }
                }
                if same {
                    found = Some(gi);
                    break;
                }
                h = (h + 1) & mask;
            }
            let gi = match found {
                Some(g) => g,
                None => {
                    let g = groups.len();
                    groups.push(KrGroup {
                        vals: kr_vals[i],
                        nulls: kr_nulls[i],
                        keys: Vec::new(),
                    });
                    ht[h] = (g + 1) as u32;
                    g
                }
            };
            groups[gi].keys.push(k);
        }
        Ok(groups)
    }
}
unsafe fn tz_op_call(
    op: i32,
    a: i64,
    b: i32,
    c: i32,
    o0_in: i64,
    err: *mut SiftErrBuf,
) -> Result<(i64, i64, i64, i32), SiftStatus> {
    let (mut o0, mut o1, mut o2, mut oi) = (o0_in, 0i64, 0i64, 0i32);
    let st = unsafe {
        f2s_pg_tz_op(F2sPgTzOpArgs {
            op,
            a_in: a,
            b_in: b,
            c_in: c,
            o0: &mut o0,
            o1: &mut o1,
            o2: &mut o2,
            oi: &mut oi,
            err,
        })
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((o0, o1, o2, oi))
    }
}
#[inline]
fn finish_dst_bound(v: i32, val: i64, clr: bool, out: &mut i64, hi_max: Option<&mut bool>) -> i32 {
    if v == BOUND_OK {
        *out = val;
        if clr {
            if let Some(hmp) = hi_max {
                *hmp = false;
            }
        }
    }
    v
}
#[inline]
fn finish_conv_bound(
    t: i64,
    ovf: i32,
    strat: i32,
    upper: bool,
    out: &mut i64,
    hi_max: Option<&mut bool>,
) -> i32 {
    if ovf != 0 {
        *out = if ovf < 0 { i64::MIN + 1 } else { i64::MAX };
        if upper {
            if let Some(hmp) = hi_max {
                *hmp = false;
            }
        }
        return BOUND_OK;
    }
    let (v, val, clr) = eval_tz_to_ts_dst(t, 1, 0, 0, 0, strat, upper);
    finish_dst_bound(v, val, clr, out, hi_max)
}
struct EvalBoundArgs<'a0, 'a1, 'a2> {
    ec: *mut c_void,
    coltype: Oid,
    e: *mut c_void,
    btype: Oid,
    strat: i32,
    upper: bool,
    out: &'a0 mut i64,
    hi_max: Option<&'a1 mut bool>,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn eval_bound(
    EvalBoundArgs {
        ec,
        coltype,
        e,
        btype,
        mut strat,
        upper,
        out,
        hi_max,
        err,
    }: EvalBoundArgs<'_, '_, '_>,
) -> Result<i32, SiftStatus> {
    unsafe {
        if (strat & UTC_ONLY_BOUND) != 0 {
            if !tz_is_utc() {
                return Ok(BOUND_FALLBACK);
            }
            strat &= !UTC_ONLY_BOUND;
        }
        let (d, isnull) = eval_expr(e, ec, err)?;
        if isnull {
            return Ok(BOUND_EMPTY);
        }
        let neg_inf = if btype == DATEOID {
            (d as i32) == DATEVAL_NOBEGIN
        } else {
            (d as i64) == DT_NOBEGIN
        };
        let pos_inf = if btype == DATEOID {
            (d as i32) == DATEVAL_NOEND
        } else {
            (d as i64) == DT_NOEND
        };
        if neg_inf || pos_inf {
            let (v, val, hm) = eval_inf_bound(neg_inf, coltype == DATEOID, strat, upper);
            if v == BOUND_OK {
                *out = val;
                if upper {
                    if let Some(hmp) = hi_max {
                        *hmp = hm;
                    }
                }
            }
            return Ok(v);
        }
        if coltype == DATEOID {
            if btype == DATEOID || btype == TIMESTAMPOID {
                let raw = if btype == DATEOID {
                    i64::from(d as i32)
                } else {
                    d as i64
                };
                let (v, val) = eval_date_col_bound(btype == DATEOID, raw, strat);
                return Ok(finish_dst_bound(v, val, upper, out, hi_max));
            }
            let t = d as i64;
            if t <= MIN_TIMESTAMP + 2 * USECS_PER_DAY || t >= END_TIMESTAMP - 2 * USECS_PER_DAY {
                return Ok(BOUND_FALLBACK);
            }
            let mut day = tz_op_call(3, t, 0, 0, 0, err)?.0 as i32;
            while is_valid_date(day - 1) && tz_op_call(0, i64::from(day), 0, 0, 0, err)?.0 > t {
                day -= 1;
            }
            while is_valid_date(day + 1) && tz_op_call(0, i64::from(day + 1), 0, 0, 0, err)?.0 <= t
            {
                day += 1;
            }
            let day_bound = if strat == BT_GREATER_STRATEGY || strat == BT_LESS_EQUAL_STRAT {
                i64::from(day) + 1
            } else if tz_op_call(0, i64::from(day), 0, 0, 0, err)?.0 == t {
                i64::from(day)
            } else {
                i64::from(day) + 1
            };
            let Some(mul) = day_bound.checked_mul(USECS_PER_DAY) else {
                return Ok(BOUND_FALLBACK);
            };
            return Ok(finish_dst_bound(BOUND_OK, mul, upper, out, hi_max));
        }
        if coltype == TIMESTAMPOID {
            if btype == TIMESTAMPTZOID {
                let tz_b = d as i64;
                let (v, val, clr) = if tz_is_utc() {
                    eval_tz_to_ts_dst(tz_b, 1, 0, 0, 0, strat, upper)
                } else {
                    if tz_b <= MIN_TIMESTAMP + 2 * USECS_PER_DAY
                        || tz_b >= END_TIMESTAMP - 2 * USECS_PER_DAY
                    {
                        return Ok(BOUND_FALLBACK);
                    }
                    let (from1, off0, off1, nz) = tz_op_call(5, tz_b, 0, 0, 0, err)?;
                    if nz < 0 {
                        return Ok(BOUND_FALLBACK);
                    }
                    eval_tz_to_ts_dst(tz_b, nz, from1, off0, off1, strat, upper)
                };
                return Ok(finish_dst_bound(v, val, clr, out, hi_max));
            }
            let (t, ovf) = if btype == TIMESTAMPOID {
                (d as i64, 0)
            } else {
                let (r, _, _, o) = tz_op_call(1, i64::from(d as i32), 0, 0, 0, err)?;
                (r, o)
            };
            return Ok(finish_conv_bound(t, ovf, strat, upper, out, hi_max));
        }
        let (t, ovf) = if btype == TIMESTAMPTZOID {
            (d as i64, 0)
        } else if btype == DATEOID {
            let (r, _, _, o) = tz_op_call(0, i64::from(d as i32), 0, 0, 0, err)?;
            (r, o)
        } else {
            let (r, _, _, o) = tz_op_call(2, d as i64, 0, 0, 0, err)?;
            (r, o)
        };
        Ok(finish_conv_bound(t, ovf, strat, upper, out, hi_max))
    }
}
pub unsafe fn bucket_ok(
    sp: &CScopeSpec,
    grain: u32,
    bucket: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let start = bucket_start(grain, bucket);
    if sp.time_type == DATEOID && start >= END_TIMESTAMP {
        return Ok(false);
    }
    if !sp.month_shifted || start == DT_NOBEGIN || start == DT_NOEND {
        return Ok(true);
    }
    let (_, ts, _, ok_i) =
        unsafe { tz_op_call(4, sp.shift_time, sp.shift_days, sp.shift_months, start, err)? };
    Ok(ok_i != 0
        && (!sp.month_zoned
            || (ts >= MIN_TIMESTAMP + 2 * USECS_PER_DAY && ts < END_TIMESTAMP - 2 * USECS_PER_DAY)))
}
pub unsafe fn bucket_datum(
    sp: &CScopeSpec,
    grain: u32,
    bucket: i32,
    err: *mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    unsafe {
        let start = bucket_start(grain, bucket);
        let mut out = 0usize;
        let st = if sp.month_shifted {
            if start == DT_NOBEGIN || start == DT_NOEND {
                return Ok(if sp.month_type == DATEOID {
                    let d = if start == DT_NOBEGIN {
                        DATEVAL_NOBEGIN
                    } else {
                        DATEVAL_NOEND
                    };
                    (d as u32) as Datum
                } else {
                    start as Datum
                });
            }
            let (op, arg) = if sp.month_type == DATEOID {
                if sp.month_zoned {
                    (9, start)
                } else {
                    (10, start / USECS_PER_DAY)
                }
            } else if sp.month_type == TIMESTAMPTZOID {
                if sp.time_type == DATEOID && !sp.month_utc {
                    (12, start / USECS_PER_DAY)
                } else {
                    (11, start)
                }
            } else {
                (14, start)
            };
            f2s_pg_datum_op(F2sPgDatumOpArgs {
                op,
                fval: 0.0,
                lo: 0,
                hi: arg,
                i0: sp.shift_months,
                i1: sp.shift_days,
                k0: sp.shift_time,
                s: ptr::null(),
                out: &mut out,
                err,
            })
        } else if sp.month_type == DATEOID {
            let d = if start == DT_NOBEGIN {
                DATEVAL_NOBEGIN
            } else if start == DT_NOEND {
                DATEVAL_NOEND
            } else {
                (start / USECS_PER_DAY) as i32
            };
            return Ok((d as u32) as Datum);
        } else if sp.month_type == TIMESTAMPTZOID && sp.time_type == DATEOID && !sp.month_utc {
            let d = if start == DT_NOBEGIN {
                DATEVAL_NOBEGIN
            } else if start == DT_NOEND {
                DATEVAL_NOEND
            } else {
                (start / USECS_PER_DAY) as i32
            };
            f2s_pg_datum_op(F2sPgDatumOpArgs {
                op: 8,
                fval: 0.0,
                lo: 0,
                hi: i64::from(d),
                i0: 0,
                i1: 0,
                k0: 0,
                s: ptr::null(),
                out: &mut out,
                err,
            })
        } else {
            return Ok(start as Datum);
        };
        if st != SiftStatus::Ok {
            Err(st)
        } else {
            Ok(out)
        }
    }
}
pub unsafe fn date_utc_bucket_safe(
    grain: u32,
    bucket: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if tz_is_utc() {
            return Ok(true);
        }
        if grain == GRAIN_DAY {
            if bucket <= scope_day_of(i64::MIN) || bucket >= scope_day_of(i64::MAX) {
                return Ok(true);
            }
            let (t0, _, _, ovf0) = tz_op_call(0, i64::from(bucket), 0, 0, 0, err)?;
            return Ok(ovf0 == 0 && check_date_utc_bucket_safe(grain, bucket, t0, t0));
        }
        if grain == GRAIN_WEEK {
            if bucket <= scope_day_of(i64::MIN) || bucket >= scope_day_of(i64::MAX) - 7 {
                return Ok(true);
            }
            let (t0, _, _, ovf0) = tz_op_call(0, i64::from(bucket), 0, 0, 0, err)?;
            let (t1, _, _, ovf1) = tz_op_call(0, i64::from(bucket + 6), 0, 0, 0, err)?;
            return Ok(ovf0 == 0 && ovf1 == 0 && check_date_utc_bucket_safe(grain, bucket, t0, t1));
        }
        let start = bucket_start(grain, bucket);
        let end = bucket_end(grain, bucket);
        if start <= i64::MIN || start >= END_TIMESTAMP || end > END_TIMESTAMP {
            return Ok(start <= i64::MIN || start >= END_TIMESTAMP);
        }
        let (t0, _, _, ovf0) = tz_op_call(0, start / USECS_PER_DAY, 0, 0, 0, err)?;
        let (t1, _, _, ovf1) = tz_op_call(0, end / USECS_PER_DAY - 1, 0, 0, 0, err)?;
        Ok(ovf0 == 0 && ovf1 == 0 && check_date_utc_bucket_safe(grain, bucket, t0, t1))
    }
}
#[derive(Debug)]
pub struct MonthWindowArgs<'a0, 'a1, 'a2> {
    pub ec: *mut c_void,
    pub spec: &'a0 CScopeSpec,
    pub lo: *const *mut c_void,
    pub lo_type: *const Oid,
    pub hi: *const *mut c_void,
    pub hi_type: *const Oid,
    pub w: &'a1 mut ScopeMonthWindowC,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn month_window(
    MonthWindowArgs {
        ec,
        spec,
        lo,
        lo_type,
        hi,
        hi_type,
        w,
        err,
    }: MonthWindowArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        *w = ScopeMonthWindowC {
            ranged: false,
            empty: false,
            has_lo: false,
            hi_max: true,
            lo: i64::MIN,
            hi: i64::MAX,
            first: i32::MIN,
            last: i32::MAX,
        };
        if !spec.ranged {
            return Ok(true);
        }
        w.ranged = true;
        for i in 0..(spec.nlo.max(0) as usize) {
            let mut v = 0i64;
            let strat = *spec.bound_strat.add(i);
            let bv = eval_bound(EvalBoundArgs {
                ec,
                coltype: spec.time_type,
                e: *lo.add(i),
                btype: *lo_type.add(i),
                strat,
                upper: false,
                out: &mut v,
                hi_max: None,
                err,
            })?;
            if bv == BOUND_FALLBACK {
                return Ok(false);
            }
            if bv == BOUND_EMPTY {
                w.empty = true;
            } else {
                w.lo = w.lo.max(v);
            }
        }
        for i in 0..(spec.nhi.max(0) as usize) {
            let (mut v, mut hm) = (0i64, false);
            let strat = *spec.bound_strat.add(spec.nlo as usize + i);
            let bv = eval_bound(EvalBoundArgs {
                ec,
                coltype: spec.time_type,
                e: *hi.add(i),
                btype: *hi_type.add(i),
                strat,
                upper: true,
                out: &mut v,
                hi_max: Some(&mut hm),
                err,
            })?;
            if bv == BOUND_FALLBACK {
                return Ok(false);
            }
            if bv == BOUND_EMPTY {
                w.empty = true;
            } else if !hm {
                w.hi = if w.hi_max { v } else { w.hi.min(v) };
                w.hi_max = false;
            }
        }
        if w.empty || (!w.hi_max && w.lo >= w.hi) {
            w.empty = true;
            return Ok(true);
        }
        w.has_lo = w.lo > i64::MIN;
        if w.has_lo {
            w.first = scope_month_of(w.lo);
        }
        if !w.hi_max {
            w.last = scope_month_of(w.hi - 1);
        }
        Ok(spec.by_month
            || !w.has_lo
            || w.hi_max
            || i64::from(w.last) - i64::from(w.first) < MONTH_WINDOW_MAX)
    }
}
pub unsafe fn apply_period_shift(scopes: *const c_void, spec0: *mut CScopeSpec, period: i32) {
    unsafe {
        let sp0 = &mut *spec0;
        if !sp0.has_period_shift || period < 0 || period >= sp0.nperiods {
            return;
        }
        let iv = *sp0.period_shift.cast::<CPgInterval>().add(period as usize);
        sp0.month_shifted = true;
        sp0.shift_months = iv.month;
        sp0.shift_days = iv.day;
        sp0.shift_time = iv.time;
        let n = list_len(scopes.cast());
        for i in 0..n {
            let sp = &mut *list_nth(scopes.cast(), i).cast::<CScopeSpec>();
            let piv = *sp.period_shift.cast::<CPgInterval>().add(period as usize);
            sp.month_shifted = true;
            sp.shift_months = piv.month;
            sp.shift_days = piv.day;
            sp.shift_time = piv.time;
        }
    }
}
#[inline]
pub unsafe fn switch_cx(cx: *mut sift_abi::HostMemCtx) -> *mut c_void {
    unsafe { crate::host::pg_mcxt_switch(cx).cast() }
}
