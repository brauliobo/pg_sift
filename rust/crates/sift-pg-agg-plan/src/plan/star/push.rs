use super::keys::Column;
use crate::plan::abi::star::{
    CSiftStarPush, CSiftStarRange, SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI, SIFT_STAR_EXACT_KEY_BYTES,
    SIFT_STAR_EXACT_MAX, SSC_F64, SSP_EXACT, SSP_NONE, SSP_RANGE, SSP_RANGE_LIST, star_anti,
    star_exact_max, star_keeps_fact, star_period, star_range_list_max,
};
use crate::plan::bridge::support::output_slots;
use crate::plan::consts::SSC_INT;
use crate::plan::star::dense::star_dense_slots;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::{McxtRef, frame::global::result_out};
use sift_planner::agg2::{star_closed_period_range, star_coalesce_ranges, star_period_ranges};
pub unsafe fn sift_star_coalesce_ranges(
    ranges: *mut CSiftStarRange,
    nr: c_int,
    max_ranges: c_int,
) -> c_int {
    if nr <= max_ranges || max_ranges < 1 {
        return nr;
    }
    let ranges = unsafe { crate::guard::opt_slice_mut(ranges, nr as usize) };
    let mut pairs: Vec<_> = ranges.iter().map(|r| (r.lo, r.hi)).collect();
    let n = star_coalesce_ranges(&mut pairs, max_ranges as usize);
    for (r, (lo, hi)) in ranges.iter_mut().zip(pairs).take(n) {
        *r = CSiftStarRange { lo, hi };
    }
    n as i32
}
pub(super) unsafe fn sift_star_keep_exact(d: &mut CSiftStarDim) -> Result<(), SiftError> {
    unsafe {
        let half = d.shape.budget / 2;
        let room = if d.shape.budget == 0 {
            u64::from(SIFT_STAR_EXACT_MAX) * SIFT_STAR_EXACT_KEY_BYTES
        } else {
            half.saturating_sub(d.bytes)
        };
        if (d.shape.mode != SAGG_J_INNER_EQUI && d.shape.mode != SAGG_J_SEMI_EQUI)
            || d.shape.nkeys == 0
            || d.shape.kcls[0] != SSC_INT
            || d.ndistinct == 0
            || (d.shape.null_safe & 1) != 0
            || (d.shape.date_to_ts_mask & 1) != 0
            || (d.shape.dim_date_to_ts_mask & 1) != 0
            || u64::from(d.ndistinct) * SIFT_STAR_EXACT_KEY_BYTES > room
        {
            return Ok(());
        }
        let mut vals: Vec<i64> = Vec::with_capacity(d.ndistinct as usize);
        if d.dense {
            for s in star_dense_slots(d) {
                vals.push(d.dbase.wrapping_add(s as i64));
            }
        } else {
            let keys = crate::guard::opt_slice(d.col[0], d.nrows as usize);
            for &h in sift_pg_base::guard::opt_slice(d.head, d.ht_cap as usize) {
                if h != 0 {
                    vals.push(keys[(h - 1) as usize] as i64);
                }
            }
            vals.sort_unstable();
        }
        vals.dedup();
        let m = vals.len();
        let alloc_n = m.max(1);
        d.exact = McxtRef::from_raw(ptr::null_mut()).copy_slice(&vals)?.leak().as_mut_ptr();
        d.nexact = m as u32;
        d.bytes += (alloc_n as u64) * 8;
        Ok(())
    }
}
pub(super) fn push_hash_col_with<F>(
    cx: McxtRef<'_>,
    col: &Column<'_>,
    heads: &[u32],
    is_int: bool,
    budget: u64,
    mut pred: F,
    track_empty: bool,
) -> Result<CSiftStarPush, SiftError>
where
    F: FnMut(u32, u32) -> bool,
{
    let exact_max = star_exact_max(budget) as usize;
    let mut push = CSiftStarPush {
        kind: if is_int { SSP_RANGE } else { SSP_NONE },
        lo: i64::MAX,
        hi: i64::MIN,
        ..CSiftStarPush::default()
    };
    let mut ht: Vec<u32> = vec![0; 256];
    let mut rows: Vec<u32> = Vec::with_capacity(exact_max.min(128));
    let (mut overflow, mut any) = (false, false);
    for (slot, &head) in heads.iter().enumerate() {
        if head == 0 {
            continue;
        }
        let i = head - 1;
        if !pred(slot as u32, i) {
            continue;
        }
        any = true;
        if is_int {
            let v = col.value(i);
            push.lo = push.lo.min(v);
            push.hi = push.hi.max(v);
        }
        if overflow {
            continue;
        }
        let h = col.key(i).hash();
        let mut mask = (ht.len() - 1) as u32;
        let mut at = (h as u32) & mask;
        while ht[at as usize] != 0 {
            if col.key(ht[at as usize] - 1) == col.key(i) {
                break;
            }
            at = (at + 1) & mask;
        }
        if ht[at as usize] != 0 {
            continue;
        }
        if rows.len() >= exact_max {
            overflow = true;
            if !is_int {
                break;
            }
            continue;
        }
        if rows.len() * 10 >= ht.len() * 7 {
            let ncap = ht.len() * 2;
            let mut nht = vec![0u32; ncap];
            let nmask = (ncap - 1) as u32;
            for &r in &rows {
                let mut nat = (col.key(r).hash() as u32) & nmask;
                while nht[nat as usize] != 0 {
                    nat = (nat + 1) & nmask;
                }
                nht[nat as usize] = r + 1;
            }
            ht = nht;
            mask = nmask;
            at = (h as u32) & mask;
            while ht[at as usize] != 0 {
                at = (at + 1) & mask;
            }
        }
        ht[at as usize] = i + 1;
        rows.push(i);
    }
    if track_empty && !any {
        return Ok(CSiftStarPush {
            kind: SSP_EXACT,
            empty: true,
            ..CSiftStarPush::default()
        });
    }
    if overflow {
        return Ok(push);
    }
    sift_host::sort::sort_unstable_by(&mut rows, &mut |&a, &b| col.key(a).cmp(&col.key(b)));
    let n = rows.len();
    push.kind = SSP_EXACT;
    push.rows = cx.copy_slice(&rows)?.leak().as_ptr();
    push.nkeys = n as u32;
    Ok(push)
}
pub unsafe fn sift_star_dim_range(
    dim_ptr: *const CSiftStarDim,
    r: u32,
    lo_out: &mut i64,
    hi_out: &mut i64,
) -> bool {
    unsafe {
        let dim = &*dim_ptr;
        let (lo, hi) = (*dim.rng_lo.add(r as usize), *dim.rng_hi.add(r as usize));
        let Some((clo, chi)) = star_closed_period_range(lo, hi, dim.shape.lo_inc, dim.shape.hi_inc)
        else {
            return false;
        };
        *lo_out = clo;
        *hi_out = chi;
        true
    }
}
fn period_push(ranges: &[(i64, i64)]) -> Result<CSiftStarPush, SiftError> {
    let Some(&(lo, _)) = ranges.first() else {
        return Ok(CSiftStarPush {
            empty: true,
            ..Default::default()
        });
    };
    let nr = ranges.len();
    let hi = ranges[nr - 1].1;
    if nr == 1 {
        return Ok(CSiftStarPush {
            kind: SSP_RANGE,
            lo,
            hi,
            ..Default::default()
        });
    }
    let out = crate::plan::host::pg::alloc((nr * core::mem::size_of::<CSiftStarRange>()) as u64)?
        .cast::<CSiftStarRange>();
    // SAFETY: the checked allocation above supplies nr fresh, aligned range slots.
    let slots = unsafe { output_slots(out, nr) };
    for (slot, &(lo, hi)) in slots.iter_mut().zip(ranges) {
        slot.write(CSiftStarRange { lo, hi });
    }
    Ok(CSiftStarPush {
        kind: SSP_RANGE_LIST,
        lo,
        hi,
        nranges: nr as i32,
        ranges: out,
        ..Default::default()
    })
}

pub unsafe extern "C" fn sift_star_push(d_ptr: *const CSiftStarDim, k: c_int) -> CSiftStarPush {
    unsafe {
        result_out(CSiftStarPush::default(), |out| {
            *out = star_push(&*d_ptr, k)?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn star_push(d: &CSiftStarDim, k: c_int) -> Result<CSiftStarPush, SiftError> {
    unsafe {
        let (sh, mut push) = (&d.shape, CSiftStarPush::default());
        if star_keeps_fact(sh.mode)
            || star_anti(sh.mode)
            || sh.nkeys <= k
            || (star_period(sh.mode) && k > 0)
        {
            return Ok(push);
        }
        if star_period(sh.mode) {
            if d.nrng == 0 || d.hull_min > d.hull_max {
                return period_push(&[]);
            }
            let n = d.nrng as usize;
            return period_push(&star_period_ranges(
                crate::guard::opt_slice(d.rng_lo, n),
                crate::guard::opt_slice(d.rng_hi, n),
                sh.lo_inc,
                sh.hi_inc,
                star_range_list_max(sh.budget).max(1) as usize,
            ));
        }
        let ku = k as usize;
        push.empty = d.ndistinct == 0;
        if push.empty {
            push.kind = SSP_EXACT;
        } else if (((sh.null_safe | sh.date_to_ts_mask | sh.dim_date_to_ts_mask) >> ku) & 1) != 0 {
            return Ok(push);
        } else if k == 0 && sh.kcls[0] == SSC_INT && (!d.exact.is_null() || d.dense) {
            push.kind = if !d.exact.is_null() {
                SSP_EXACT
            } else {
                SSP_RANGE
            };
            push.keys = d.exact;
            push.nkeys = d.nexact;
            push.lo = d.hull_min;
            push.hi = d.hull_max;
        } else if sh.kcls[ku] != SSC_F64 && !d.dense {
            return push_hash_col_with(
                McxtRef::from_raw(ptr::null_mut()),
                &Column::borrow(d, ku),
                crate::guard::opt_slice(d.head, d.ht_cap as usize),
                sh.kcls[ku] == SSC_INT,
                sh.budget,
                |_, _| true,
                false,
            );
        }
        Ok(push)
    }
}
