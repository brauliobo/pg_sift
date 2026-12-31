//! How many time groups the windows of a scope summary query span.

use crate::plan::abi::scope::CScopePlan;
use crate::plan::scope::window::window_bound;
use sift_scope_plan::window::{
    BOUND_UTC_ONLY, GRAIN_DAY, GRAIN_MONTH, GRAIN_QUARTER, GRAIN_WEEK, GRAIN_YEAR, OID_DATE, OID_TIMESTAMP,
    OID_TIMESTAMPTZ, USECS_PER_DAY, pg_days_to_ymd,
};

unsafe fn bound_expr_day(exprs: *const sift_pg_sys::List, idx: usize, strat: i32, is_hi: bool) -> Option<i64> {
    let Some(e) = (unsafe { sift_pg_base::pg::ast::list_nth::<sift_abi::PgNode>(exprs, idx) }) else {
        return None;
    };
    let b = unsafe { window_bound(e.cast_const(), strat) };
    if !b.is_const || b.is_null {
        return None;
    }
    let base = b.strat & !BOUND_UTC_ONLY;
    let bump = i64::from(if is_hi { base == 2 } else { base == 5 });
    let d = match b.btype {
        OID_DATE => {
            if b.val == i64::from(i32::MIN) || b.val == i64::from(i32::MAX) {
                return None;
            }
            let Some(d) = b.val.checked_add(bump) else {
                return None;
            };
            d
        }
        OID_TIMESTAMP | OID_TIMESTAMPTZ => {
            if b.val == i64::MIN || b.val == i64::MAX {
                return None;
            }
            let Some(t) = b.val.checked_add(bump) else {
                return None;
            };
            t.div_euclid(USECS_PER_DAY) + i64::from(is_hi && t.rem_euclid(USECS_PER_DAY) != 0)
        }
        _ => return None,
    };
    Some(d)
}

pub unsafe fn window_grain_buckets(p: &CScopePlan) -> Option<f64> {
    if !p.spec.by_month || p.month_expr.is_null() || !p.spec.ranged {
        return None;
    }
    let (lower, upper) = p.spec.bounds();
    if lower.is_empty() || upper.is_empty() {
        return None;
    }
    let np = p.spec.nperiods.max(1) as usize;
    let grain = p.spec.month_grain;
    let mut max_buckets = 1i64;
    for pi in 0..np {
        let mut lo_day = i64::MIN;
        let mut hi_day = i64::MAX;
        for (i, &st) in lower.iter().enumerate() {
            let Some(d) = (unsafe { bound_expr_day(p.lo_exprs.cast(), pi * lower.len() + i, st, false) }) else {
                return None;
            };
            lo_day = lo_day.max(d);
        }
        for (i, &st) in upper.iter().enumerate() {
            let Some(d) = (unsafe { bound_expr_day(p.hi_exprs.cast(), pi * upper.len() + i, st, true) }) else {
                return None;
            };
            hi_day = hi_day.min(d);
        }
        if lo_day == i64::MIN || hi_day == i64::MAX {
            return None;
        }
        let buckets = if hi_day <= lo_day {
            1
        } else {
            let end_day = hi_day - 1;
            match grain {
                GRAIN_DAY => (hi_day - lo_day).max(1),
                GRAIN_WEEK => ((hi_day - lo_day + 6) / 7).max(1),
                GRAIN_MONTH => {
                    let (ly, lm, _) = pg_days_to_ymd(lo_day);
                    let (hy, hm, _) = pg_days_to_ymd(end_day);
                    (i64::from(hy - ly) * 12 + i64::from(hm - lm) + 1).max(1)
                }
                GRAIN_QUARTER => {
                    let (ly, lm, _) = pg_days_to_ymd(lo_day);
                    let (hy, hm, _) = pg_days_to_ymd(end_day);
                    (i64::from(hy - ly) * 4 + i64::from((hm - 1) / 3 - (lm - 1) / 3) + 1).max(1)
                }
                GRAIN_YEAR => (i64::from(pg_days_to_ymd(end_day).0 - pg_days_to_ymd(lo_day).0) + 1).max(1),
                _ => return None,
            }
        };
        max_buckets = max_buckets.max(buckets);
    }
    Some(max_buckets as f64)
}
