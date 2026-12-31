use super::abi::{SIFT_SCOPE_KEY_REL_MAX_KEYS, SpecView};
use crate::abi::consts::{BT_GREATER_STRATEGY, DT_NOBEGIN, DT_NOEND, END_TIMESTAMP, MIN_TIMESTAMP};
use crate::f2::scope::common::{DATEVAL_NOBEGIN, DATEVAL_NOEND, Datum, Oid};
use crate::scope::exec::run::core::{scope_key_code, sort_dedup_key_idx};
use crate::scope::exec::run::pg::{
    child_next, datum_copy, deconstruct_array_raw, eq2_coll, eval_expr, f2s_pg_datum_op, f2s_pg_tz_op, hash1_coll,
    pg_alloc, slot_col, type_ops, tz_is_utc,
};
use crate::scope::leaf::call_host_init;
use crate::shared::CScopeSpec;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
use sift_abi::sorted::sort_dedup;
use sift_abi::{PgExprContext, PgList};
use sift_f2_agg::scope::exec::{
    GRAIN_DAY, GRAIN_WEEK, bucket_end, bucket_start, check_date_utc_bucket_safe, eval_date_col_bound, eval_inf_bound,
    eval_tz_to_ts_dst, intersect_sorted_keys,
};
use sift_f2_agg::scope::merge_lookup::fmix64;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{scope_day_of, scope_month_of};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_sys::pg::{ExprState, FmgrInfo, PlanState};
use sift_scope_plan::window::shift_ts_safe;

const MONTH_WINDOW_MAX: i64 = 600;
const BOUND_OK: i32 = 0;
const BOUND_EMPTY: i32 = 1;
const BOUND_FALLBACK: i32 = 2;
const UTC_ONLY_BOUND: i32 = 1 << 8;
const PG_DATE_MIN: i32 = -2_451_545;
const PG_DATE_MAX: i32 = 2_147_483_494;
const BT_LESS_EQUAL_STRAT: i32 = 2;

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

pub unsafe fn scope_key_list(
    key_es: *mut c_void,
    key_type: Oid,
    array: bool,
    rel_ps: *mut c_void,
    km: *mut c_void,
    ec: *mut c_void,
    n_group_cols: i32,
) -> Result<Option<ScopeKeyListOut>, SiftError> {
    unsafe {
        let mut named: Vec<i64> = Vec::new();
        let has_key = !key_es.is_null();
        if let Some(es) = key_es.cast::<ExprState>().as_mut() {
            let (d, isnull) = eval_expr(es, &mut *ec.cast::<PgExprContext>())?;
            if !isnull {
                if !array {
                    named.push(scope_key_code(key_type, km.cast::<CSiftKeyMap>().as_mut(), d)?);
                } else {
                    let (_, elems, nulls, n_d) = deconstruct_array_raw(d)?;
                    for i in 0..n_d {
                        if !*nulls.add(i) {
                            let v = *elems.add(i);
                            named.push(scope_key_code(key_type, km.cast::<CSiftKeyMap>().as_mut(), v)?);
                        }
                    }
                    let u = sort_dedup(&mut named);
                    named.truncate(u);
                }
            }
        }
        let Some(rel_plan) = rel_ps.cast::<PlanState>().as_mut() else {
            return Ok(Some(ScopeKeyListOut { keys: named, kr_vals: Vec::new(), kr_nulls: Vec::new() }));
        };
        let ng = n_group_cols.max(0) as usize;
        let mut raw_keys: Vec<i64> = Vec::with_capacity(64);
        let mut raw_v: Vec<*mut Datum> = Vec::new();
        let mut raw_n: Vec<*mut bool> = Vec::new();
        while let Some(sl) = child_next(rel_plan)? {
            let (d, isnull, typid, _, _) = slot_col(sl, 1)?;
            if isnull {
                continue;
            }
            if raw_keys.len() == SIFT_SCOPE_KEY_REL_MAX_KEYS {
                return Ok(None);
            }
            raw_keys.push(scope_key_code(typid, km.cast::<CSiftKeyMap>().as_mut(), d)?);
            if ng > 0 {
                let gv = pg_alloc(ng * size_of::<Datum>(), false)?.cast::<Datum>();
                let gn = pg_alloc(ng * size_of::<bool>(), false)?.cast::<bool>();
                for c in 0..ng {
                    let (cv, cn, _, len, byval) = slot_col(sl, (c + 2) as i32)?;
                    *gn.add(c) = cn;
                    *gv.add(c) = if cn { 0 } else { datum_copy(cv, byval, len)?.0 };
                }
                raw_v.push(gv);
                raw_n.push(gn);
            }
        }
        let (got, mut gvals, mut gnulls) = if ng == 0 {
            let u = sort_dedup(&mut raw_keys);
            raw_keys.truncate(u);
            (raw_keys, Vec::new(), Vec::new())
        } else {
            let (u_keys, ord) = sort_dedup_key_idx(&raw_keys);
            let gv = ord.iter().map(|&i| raw_v[i as usize]).collect();
            let gn = ord.iter().map(|&i| raw_n[i as usize]).collect();
            (u_keys, gv, gn)
        };
        if !has_key {
            return Ok(Some(ScopeKeyListOut { keys: got, kr_vals: gvals, kr_nulls: gnulls }));
        }
        let (out_keys, gidx) = intersect_sorted_keys(&named, &got, ng > 0);
        if ng > 0 {
            gvals = gidx.iter().map(|&i| gvals[i]).collect();
            gnulls = gidx.iter().map(|&i| gnulls[i]).collect();
        }
        Ok(Some(ScopeKeyListOut { keys: out_keys, kr_vals: gvals, kr_nulls: gnulls }))
    }
}

#[derive(Copy, Clone, Debug)]
pub struct KrRow<'a> {
    pub vals: &'a [Datum],
    pub nulls: &'a [bool],
}

#[derive(Debug)]
pub struct KrGroup<'a> {
    pub vals: &'a [Datum],
    pub nulls: &'a [bool],
    pub keys: Vec<i64>,
}

pub unsafe fn scope_group_kr<'a>(
    sp: &CScopeSpec,
    keys: &[i64],
    kr_rows: &[KrRow<'a>],
) -> Result<Vec<KrGroup<'a>>, SiftError> {
    unsafe {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let nkg = sp.nkey_rel_key_groups.max(0) as usize;
        let mut eq_f = Vec::with_capacity(nkg);
        let mut hash_f = Vec::with_capacity(nkg);
        let mut colls = Vec::with_capacity(nkg);
        let key_rel_groups = SpecView::new(sp).key_rel_groups();
        for kg in key_rel_groups.iter().take(nkg) {
            let (eq, hash, _, _, _) = type_ops(kg.r#type)?;
            eq_f.push(eq.cast::<FmgrInfo>());
            hash_f.push(hash.cast::<FmgrInfo>());
            colls.push(kg.coll);
        }
        let ht_cap = (keys.len() * 2).next_power_of_two().max(16);
        let mask = ht_cap - 1;
        let mut ht = vec![0u32; ht_cap];
        let mut groups: Vec<KrGroup<'a>> = Vec::new();
        for (i, &k) in keys.iter().enumerate() {
            let row = kr_rows[i];
            let mut hv = 0u32;
            for c in 0..nkg {
                let is_null = row.nulls[c];
                let ch = if is_null { 0x9e37_79b9u32 } else { hash1_coll(&mut *hash_f[c], colls[c], row.vals[c])? };
                hv ^= fmix64(u64::from(ch).wrapping_add((c as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))) as u32;
            }
            let (mut h, mut found) = ((hv as usize) & mask, None);
            while ht[h] != 0 {
                let gi = (ht[h] - 1) as usize;
                let mut same = true;
                for c in 0..nkg {
                    let (n_a, n_b) = (groups[gi].nulls[c], row.nulls[c]);
                    if n_a != n_b {
                        same = false;
                        break;
                    }
                    if !n_b && !eq2_coll(&mut *eq_f[c], colls[c], groups[gi].vals[c], row.vals[c])? {
                        same = false;
                        break;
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
                    groups.push(KrGroup { vals: row.vals, nulls: row.nulls, keys: Vec::new() });
                    ht[h] = (g + 1) as u32;
                    g
                }
            };
            groups[gi].keys.push(k);
        }
        Ok(groups)
    }
}

unsafe fn tz_op_call(op: i32, a: i64) -> Result<(i64, i64, i64, i32), SiftError> {
    call_host_init((0i64, 0i64, 0i64, 0i32), |out, err| unsafe {
        f2s_pg_tz_op(op, a, &mut out.0, &mut out.1, &mut out.2, &mut out.3, err)
    })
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
fn finish_conv_bound(t: i64, ovf: i32, strat: i32, upper: bool, out: &mut i64, hi_max: Option<&mut bool>) -> i32 {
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

unsafe fn eval_bound(
    ec: &mut PgExprContext,
    coltype: Oid,
    e: &mut ExprState,
    btype: Oid,
    mut strat: i32,
    upper: bool,
    out: &mut i64,
    hi_max: Option<&mut bool>,
) -> Result<i32, SiftError> {
    unsafe {
        if (strat & UTC_ONLY_BOUND) != 0 {
            if !tz_is_utc() {
                return Ok(BOUND_FALLBACK);
            }
            strat &= !UTC_ONLY_BOUND;
        }
        let (d, isnull) = eval_expr(e, ec)?;
        if isnull {
            return Ok(BOUND_EMPTY);
        }
        let neg_inf = if btype == DATEOID { (d as i32) == DATEVAL_NOBEGIN } else { (d as i64) == DT_NOBEGIN };
        let pos_inf = if btype == DATEOID { (d as i32) == DATEVAL_NOEND } else { (d as i64) == DT_NOEND };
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
                let raw = if btype == DATEOID { i64::from(d as i32) } else { d as i64 };
                let (v, val) = eval_date_col_bound(btype == DATEOID, raw, strat);
                return Ok(finish_dst_bound(v, val, upper, out, hi_max));
            }
            let t = d as i64;
            if t <= MIN_TIMESTAMP + 2 * USECS_PER_DAY || t >= END_TIMESTAMP - 2 * USECS_PER_DAY {
                return Ok(BOUND_FALLBACK);
            }
            let mut day = tz_op_call(3, t)?.0 as i32;
            while is_valid_date(day - 1) && tz_op_call(0, i64::from(day))?.0 > t {
                day -= 1;
            }
            while is_valid_date(day + 1) && tz_op_call(0, i64::from(day + 1))?.0 <= t {
                day += 1;
            }
            let day_bound = if strat == BT_GREATER_STRATEGY || strat == BT_LESS_EQUAL_STRAT {
                i64::from(day) + 1
            } else if tz_op_call(0, i64::from(day))?.0 == t {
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
                    if tz_b <= MIN_TIMESTAMP + 2 * USECS_PER_DAY || tz_b >= END_TIMESTAMP - 2 * USECS_PER_DAY {
                        return Ok(BOUND_FALLBACK);
                    }
                    let (from1, off0, off1, nz) = tz_op_call(5, tz_b)?;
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
                let (r, _, _, o) = tz_op_call(1, i64::from(d as i32))?;
                (r, o)
            };
            return Ok(finish_conv_bound(t, ovf, strat, upper, out, hi_max));
        }
        let (t, ovf) = if btype == TIMESTAMPTZOID {
            (d as i64, 0)
        } else if btype == DATEOID {
            let (r, _, _, o) = tz_op_call(0, i64::from(d as i32))?;
            (r, o)
        } else {
            let (r, _, _, o) = tz_op_call(2, d as i64)?;
            (r, o)
        };
        Ok(finish_conv_bound(t, ovf, strat, upper, out, hi_max))
    }
}

pub unsafe fn bucket_ok(sp: &CScopeSpec, grain: u32, bucket: i32) -> Result<bool, SiftError> {
    let start = bucket_start(grain, bucket);
    if sp.time_type == DATEOID && start >= END_TIMESTAMP {
        return Ok(false);
    }
    if !sp.month_shifted || start == DT_NOBEGIN || start == DT_NOEND {
        return Ok(true);
    }
    Ok(shift_ts_safe(start, sp.shift_months, sp.shift_days, sp.shift_time).is_some_and(|ts| {
        !sp.month_zoned || (ts >= MIN_TIMESTAMP + 2 * USECS_PER_DAY && ts < END_TIMESTAMP - 2 * USECS_PER_DAY)
    }))
}

pub unsafe fn bucket_datum(sp: &CScopeSpec, grain: u32, bucket: i32) -> Result<Datum, SiftError> {
    unsafe {
        let start = bucket_start(grain, bucket);
        if sp.month_shifted {
            if start == DT_NOBEGIN || start == DT_NOEND {
                return Ok(if sp.month_type == DATEOID {
                    let d = if start == DT_NOBEGIN { DATEVAL_NOBEGIN } else { DATEVAL_NOEND };
                    sift_abi::datum::from_i32(d)
                } else {
                    start as Datum
                });
            }
            let (op, arg) = if sp.month_type == DATEOID {
                if sp.month_zoned { (9, start) } else { (10, start / USECS_PER_DAY) }
            } else if sp.month_type == TIMESTAMPTZOID {
                if sp.time_type == DATEOID && !sp.month_utc { (12, start / USECS_PER_DAY) } else { (11, start) }
            } else {
                (14, start)
            };
            call_host_init(0usize, |out, err| {
                f2s_pg_datum_op(op, 0.0, 0, arg, sp.shift_months, sp.shift_days, sp.shift_time, ptr::null(), out, err)
            })
        } else if sp.month_type == DATEOID {
            let d = if start == DT_NOBEGIN {
                DATEVAL_NOBEGIN
            } else if start == DT_NOEND {
                DATEVAL_NOEND
            } else {
                (start / USECS_PER_DAY) as i32
            };
            Ok(sift_abi::datum::from_i32(d))
        } else if sp.month_type == TIMESTAMPTZOID && sp.time_type == DATEOID && !sp.month_utc {
            let d = if start == DT_NOBEGIN {
                DATEVAL_NOBEGIN
            } else if start == DT_NOEND {
                DATEVAL_NOEND
            } else {
                (start / USECS_PER_DAY) as i32
            };
            call_host_init(0usize, |out, err| f2s_pg_datum_op(8, 0.0, 0, i64::from(d), 0, 0, 0, ptr::null(), out, err))
        } else {
            Ok(start as Datum)
        }
    }
}

pub unsafe fn date_utc_bucket_safe(grain: u32, bucket: i32) -> Result<bool, SiftError> {
    unsafe {
        if tz_is_utc() {
            return Ok(true);
        }
        if grain == GRAIN_DAY {
            if bucket <= scope_day_of(i64::MIN) || bucket >= scope_day_of(i64::MAX) {
                return Ok(true);
            }
            let (t0, _, _, ovf0) = tz_op_call(0, i64::from(bucket))?;
            return Ok(ovf0 == 0 && check_date_utc_bucket_safe(grain, bucket, t0, t0));
        }
        if grain == GRAIN_WEEK {
            if bucket <= scope_day_of(i64::MIN) || bucket >= scope_day_of(i64::MAX) - 7 {
                return Ok(true);
            }
            let (t0, _, _, ovf0) = tz_op_call(0, i64::from(bucket))?;
            let (t1, _, _, ovf1) = tz_op_call(0, i64::from(bucket + 6))?;
            return Ok(ovf0 == 0 && ovf1 == 0 && check_date_utc_bucket_safe(grain, bucket, t0, t1));
        }
        let start = bucket_start(grain, bucket);
        let end = bucket_end(grain, bucket);
        if start <= i64::MIN || start >= END_TIMESTAMP || end > END_TIMESTAMP {
            return Ok(start <= i64::MIN || start >= END_TIMESTAMP);
        }
        let (t0, _, _, ovf0) = tz_op_call(0, start / USECS_PER_DAY)?;
        let (t1, _, _, ovf1) = tz_op_call(0, end / USECS_PER_DAY - 1)?;
        Ok(ovf0 == 0 && ovf1 == 0 && check_date_utc_bucket_safe(grain, bucket, t0, t1))
    }
}

pub unsafe fn month_window(
    mut ec: Option<&mut PgExprContext>,
    spec: &CScopeSpec,
    st: &super::abi::CScopeStateTail,
    period: usize,
    w: &mut ScopeMonthWindowC,
) -> Result<bool, SiftError> {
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
        let (lower, upper) = spec.bounds();
        for (i, &strat) in lower.iter().enumerate() {
            let mut v = 0i64;
            let at = period * lower.len() + i;
            let Some(expr) = (*st.lo.add(at)).cast::<ExprState>().as_mut() else { return Ok(false) };
            let Some(cx) = ec.as_deref_mut() else { return Ok(false) };
            let bv = eval_bound(cx, spec.time_type, expr, *st.lo_type.add(at), strat, false, &mut v, None)?;
            if bv == BOUND_FALLBACK {
                return Ok(false);
            }
            if bv == BOUND_EMPTY {
                w.empty = true;
            } else {
                w.lo = w.lo.max(v);
            }
        }
        for (i, &strat) in upper.iter().enumerate() {
            let (mut v, mut hm) = (0i64, false);
            let at = period * upper.len() + i;
            let Some(expr) = (*st.hi.add(at)).cast::<ExprState>().as_mut() else { return Ok(false) };
            let Some(cx) = ec.as_deref_mut() else { return Ok(false) };
            let bv = eval_bound(cx, spec.time_type, expr, *st.hi_type.add(at), strat, true, &mut v, Some(&mut hm))?;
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
        Ok(spec.by_month || !w.has_lo || w.hi_max || i64::from(w.last) - i64::from(w.first) < MONTH_WINDOW_MAX)
    }
}

pub unsafe fn apply_period_shift(scopes: Option<&PgList>, spec0: &mut CScopeSpec, period: i32) {
    let scopes_p = scopes.map_or(ptr::null(), ptr::from_ref);
    let scopes_it = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<CScopeSpec>(scopes_p.cast()) };
    for spec in core::iter::once(ptr::from_mut(spec0)).chain(scopes_it) {
        let spec = unsafe { &mut *spec };
        let Some(&shift) = usize::try_from(period).ok().and_then(|at| spec.period_shifts().get(at)) else {
            return;
        };
        spec.month_shifted = true;
        spec.shift_months = shift.month;
        spec.shift_days = shift.day;
        spec.shift_time = shift.time;
    }
}
