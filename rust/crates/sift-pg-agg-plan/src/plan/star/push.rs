use crate::plan::abi::star::{
    CSiftStarPush, CSiftStarRange, SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI, SIFT_STAR_EXACT_KEY_BYTES,
    SIFT_STAR_EXACT_MAX, SSC_F64, SSC_STR, SSP_EXACT, SSP_NONE, SSP_RANGE, SSP_RANGE_LIST,
    star_anti, star_exact_max, star_hash_bytes64, star_keeps_fact, star_mix64, star_period,
    star_range_list_max,
};
use crate::plan::bridge::support::host_alloc_in;
use crate::plan::consts::SSC_INT;
use crate::plan::star::dense::sift_star_dense_next;
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_planner::agg2::{star_closed_period_range, star_coalesce_ranges};
pub unsafe fn sift_star_coalesce_ranges(
    ranges: *mut CSiftStarRange,
    nr: c_int,
    max_ranges: c_int,
) -> c_int {
    unsafe {
        if nr <= max_ranges || max_ranges < 1 {
            return nr;
        }
        let n = nr as usize;
        let mut pairs: Vec<(i64, i64)> = Vec::with_capacity(n);
        for &r in sift_pg_base::guard::opt_slice(ranges, n) {
            pairs.push((r.lo, r.hi));
        }
        let out_n = star_coalesce_ranges(&mut pairs, max_ranges as usize);
        for (i, &(lo, hi)) in pairs.iter().take(out_n).enumerate() {
            *ranges.add(i) = CSiftStarRange { lo, hi };
        }
        out_n as i32
    }
}
pub unsafe fn sift_star_keep_exact(d_ptr: *mut CSiftStarDim) {
    unsafe {
        let d = &mut *d_ptr;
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
            return;
        }
        let mut vals: Vec<i64> = Vec::with_capacity(d.ndistinct as usize);
        if d.dense {
            let mut s = sift_star_dense_next(d, 0);
            while s < u64::from(d.dcap) {
                vals.push(d.dbase.wrapping_add(s as i64));
                s = sift_star_dense_next(d, s + 1);
            }
        } else {
            for &h in sift_pg_base::guard::opt_slice(d.head, d.ht_cap as usize) {
                if h != 0 {
                    vals.push((*d.col[0].add((h - 1) as usize)) as i64);
                }
            }
            vals.sort_unstable();
        }
        vals.dedup();
        let m = vals.len();
        let alloc_n = m.max(1);
        let dst = host_alloc_in(ptr::null_mut(), alloc_n * 8, false).cast::<i64>();
        if m > 0 {
            sift_pg_base::guard::copy_opt(vals.as_ptr(), dst, m);
        }
        d.exact = dst;
        d.nexact = m as u32;
        d.bytes += (alloc_n as u64) * 8;
    }
}
pub unsafe fn col_hash(d: &CSiftStarDim, k: usize, i: u32) -> u64 {
    unsafe {
        let idx = i as usize;
        if d.shape.kcls[k] == SSC_STR {
            let bytes = {
                let off = *d.col[k].add(idx) as usize;
                let len = *d.len[k].add(idx) as usize;
                if len == 0 {
                    &[]
                } else {
                    crate::guard::opt_slice(d.arena.cast::<u8>().add(off), len)
                }
            };
            star_hash_bytes64(bytes)
        } else {
            star_mix64(*d.col[k].add(idx))
        }
    }
}
fn col_eq(d: &CSiftStarDim, k: usize, a: u32, b: u32) -> bool {
    unsafe {
        let (ai, bi) = (a as usize, b as usize);
        if d.shape.kcls[k] == SSC_STR {
            let la = (*d.len[k].add(ai)) as usize;
            let lb = (*d.len[k].add(bi)) as usize;
            if la != lb {
                return false;
            }
            if la == 0 {
                return true;
            }
            let sa =
                crate::guard::opt_slice(d.arena.cast::<u8>().add(*d.col[k].add(ai) as usize), la);
            let sb =
                crate::guard::opt_slice(d.arena.cast::<u8>().add(*d.col[k].add(bi) as usize), la);
            sa == sb
        } else {
            *d.col[k].add(ai) == *d.col[k].add(bi)
        }
    }
}
fn col_cmp(d: &CSiftStarDim, k: usize, a: u32, b: u32) -> Ordering {
    unsafe {
        let (ai, bi) = (a as usize, b as usize);
        if d.shape.kcls[k] != SSC_STR {
            let va = (*d.col[k].add(ai)) as i64;
            let vb = (*d.col[k].add(bi)) as i64;
            return va.cmp(&vb);
        }
        let la = (*d.len[k].add(ai)) as usize;
        let lb = (*d.len[k].add(bi)) as usize;
        if la != lb {
            return la.cmp(&lb);
        }
        if la == 0 {
            return Ordering::Equal;
        }
        let sa = crate::guard::opt_slice(d.arena.cast::<u8>().add(*d.col[k].add(ai) as usize), la);
        let sb = crate::guard::opt_slice(d.arena.cast::<u8>().add(*d.col[k].add(bi) as usize), la);
        sa.cmp(sb)
    }
}
pub unsafe fn push_hash_col_with<F>(
    d: &CSiftStarDim,
    k: usize,
    mut pred: F,
    track_empty: bool,
) -> CSiftStarPush
where
    F: FnMut(u32, u32) -> bool,
{
    unsafe {
        let is_int = d.shape.kcls[k] == SSC_INT;
        let exact_max = star_exact_max(d.shape.budget) as usize;
        let mut push = CSiftStarPush {
            kind: if is_int { SSP_RANGE } else { SSP_NONE },
            lo: i64::MAX,
            hi: i64::MIN,
            ..CSiftStarPush::default()
        };
        let mut ht: Vec<u32> = vec![0; 256];
        let mut rows: Vec<u32> = Vec::with_capacity(exact_max.min(128));
        let (mut overflow, mut any) = (false, false);
        for slot in 0..d.ht_cap {
            let head = *d.head.add(slot as usize);
            if head == 0 {
                continue;
            }
            let i = head - 1;
            if !pred(slot, i) {
                continue;
            }
            any = true;
            if is_int {
                let v = (*d.col[k].add(i as usize)) as i64;
                push.lo = push.lo.min(v);
                push.hi = push.hi.max(v);
            }
            if overflow {
                continue;
            }
            let h = col_hash(d, k, i);
            let mut mask = (ht.len() - 1) as u32;
            let mut at = (h as u32) & mask;
            while ht[at as usize] != 0 {
                if col_eq(d, k, ht[at as usize] - 1, i) {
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
                    let mut nat = (col_hash(d, k, r) as u32) & nmask;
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
            return CSiftStarPush {
                kind: SSP_EXACT,
                empty: true,
                ..CSiftStarPush::default()
            };
        }
        if overflow {
            return push;
        }
        sift_host::sort::sort_unstable_by(&mut rows, &mut |&a, &b| col_cmp(d, k, a, b));
        let n = rows.len();
        let out_rows = host_alloc_in(ptr::null_mut(), n.max(1) * 4, false).cast::<u32>();
        if n > 0 {
            sift_pg_base::guard::copy_opt(rows.as_ptr(), out_rows, n);
        }
        push.kind = SSP_EXACT;
        push.rows = out_rows;
        push.nkeys = n as u32;
        push
    }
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
fn period_push(d: &CSiftStarDim) -> CSiftStarPush {
    unsafe {
        if d.nrng == 0 || d.hull_min > d.hull_max {
            return CSiftStarPush {
                kind: SSP_NONE,
                empty: true,
                ..CSiftStarPush::default()
            };
        }
        let mut ranges: Vec<(i64, i64)> = Vec::new();
        for i in 0..d.nrng {
            let (rlo, rhi) = (*d.rng_lo.add(i as usize), *d.rng_hi.add(i as usize));
            let Some((lo, hi)) = star_closed_period_range(rlo, rhi, d.shape.lo_inc, d.shape.hi_inc)
            else {
                continue;
            };
            if let Some(last) = ranges.last_mut()
                && (lo <= last.1 || (last.1 < i64::MAX && lo == last.1 + 1))
            {
                if hi > last.1 {
                    last.1 = hi;
                }
                continue;
            }
            ranges.push((lo, hi));
        }
        if ranges.is_empty() {
            return CSiftStarPush {
                kind: SSP_NONE,
                empty: true,
                ..CSiftStarPush::default()
            };
        }
        let max_r = star_range_list_max(d.shape.budget).max(1) as usize;
        let nr = star_coalesce_ranges(&mut ranges, max_r);
        if nr == 1 {
            return CSiftStarPush {
                kind: SSP_RANGE,
                lo: ranges[0].0,
                hi: ranges[0].1,
                ..CSiftStarPush::default()
            };
        }
        let out = host_alloc_in(
            ptr::null_mut(),
            nr * core::mem::size_of::<CSiftStarRange>(),
            false,
        )
        .cast::<CSiftStarRange>();
        for (i, &(lo, hi)) in ranges.iter().take(nr).enumerate() {
            *out.add(i) = CSiftStarRange { lo, hi };
        }
        CSiftStarPush {
            kind: SSP_RANGE_LIST,
            lo: ranges[0].0,
            hi: ranges[nr - 1].1,
            nranges: nr as i32,
            ranges: out,
            ..CSiftStarPush::default()
        }
    }
}
pub unsafe extern "C" fn sift_star_push(d_ptr: *const CSiftStarDim, k: c_int) -> CSiftStarPush {
    unsafe {
        let d = &*d_ptr;
        let (sh, mut push) = (&d.shape, CSiftStarPush::default());
        if star_keeps_fact(sh.mode)
            || star_anti(sh.mode)
            || sh.nkeys <= k
            || (star_period(sh.mode) && k > 0)
        {
            return push;
        }
        if star_period(sh.mode) {
            return period_push(d);
        }
        let ku = k as usize;
        push.empty = d.ndistinct == 0;
        if push.empty {
            push.kind = SSP_EXACT;
        } else if (((sh.null_safe | sh.date_to_ts_mask | sh.dim_date_to_ts_mask) >> ku) & 1) != 0 {
            return push;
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
            push = push_hash_col_with(d, ku, |_, _| true, false);
        }
        push
    }
}
