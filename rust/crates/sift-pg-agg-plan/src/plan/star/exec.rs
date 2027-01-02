use crate::c::{limit_of, sift_host_free, sift_host_interrupt_pending, sift_host_realloc};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::sift_distinct_f64_bits;
use crate::plan::abi::star::{
    CSiftStarRow, MAXIMUM_ALIGNOF, SIFT_STAR_NULL_KEY_HASH, SSC_F64, SSC_STR, maxalign, star_dense_shape, star_mix64,
    star_period, star_preserves_dim,
};
use sift_pg_core::sys::root::host_alloc_in;

use crate::plan::consts::{MAX_ALLOC_SIZE_WORD as MAX_ALLOC_SIZE, SSC_INT};
use crate::plan::star::dense::{
    arena_grown_of, sift_star_dense_free, sift_star_dense_put, sift_star_dense_reserve, star_dense_slots,
};
use crate::plan::star::push::sift_star_keep_exact;
use core::ffi::c_int;
use core::ptr;
use sift_cost::star::dim_cost::{
    STAR_DENSE_KEY_MAX, StarDenseEstCalcArgs, star_dense_est_calc, star_hash_table_bytes, star_min_hash_bytes_calc,
    star_table_est_calc,
};
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::zero::FromZeros;
const STAR_INDEX_ROW_BYTES: u64 = 24;
#[inline]
fn initial_hash_cap(sh: &CSiftStarShape, arena: u64, with_ht: bool) -> u32 {
    if sh.est_rows <= 64 {
        return 64;
    }
    let mut cap = sh.est_rows.next_power_of_two().min(1 << 24);
    let limit = (sh.budget / 2).min(MAX_ALLOC_SIZE);
    while cap > 64 {
        let ht = if with_ht { cap.saturating_mul(2) } else { 0 };
        if table_bytes(sh, cap, 1, arena, ht) <= limit {
            break;
        }
        cap >>= 1;
    }
    cap.max(64)
}
#[inline]
const fn ncols_of(sh: &CSiftStarShape) -> usize {
    (sh.nkeys + sh.npay) as usize
}
#[inline]
const fn cls_of(sh: &CSiftStarShape, c: usize) -> u32 {
    if c < sh.nkeys as usize { sh.kcls[c] } else { sh.pcls[c - sh.nkeys as usize] }
}
fn table_bytes(sh: &CSiftStarShape, cap: u32, nrows: u32, arena_cap: u64, ht_cap: u32) -> u64 {
    star_hash_table_bytes(
        sh.nkeys as usize,
        sh.npay as usize,
        &sh.kcls,
        &sh.pcls,
        star_period(sh.mode),
        cap,
        nrows,
        arena_cap,
        ht_cap,
    )
}
pub unsafe extern "C" fn sift_star_dim_init(d_ptr: *mut CSiftStarDim, shape_ptr: *const CSiftStarShape) {
    unsafe {
        *d_ptr = sift_pg_base::zero::FromZeros::new_zeroed();
        let (d, shape) = (&mut *d_ptr, *shape_ptr);
        d.shape = shape;
        d.dense = star_dense_shape(&shape);
        if d.dense {
            for c in 0..(shape.npay as usize) {
                if shape.pcls[c] == SSC_INT {
                    d.shape.pwidth[c] = 1;
                }
            }
        }
        d.hull_min = i64::MAX;
        d.hull_max = i64::MIN;
    }
}
pub fn sift_star_min_hash_bytes(sh_ptr: &CSiftStarShape) -> u64 {
    let sh = sh_ptr;
    star_min_hash_bytes_calc(sh.nkeys as usize, sh.npay as usize, &sh.kcls, &sh.pcls, star_period(sh.mode))
}
pub fn sift_star_table_est(sh_ptr: &CSiftStarShape, nrows: f64, str_bytes: f64) -> f64 {
    let sh = sh_ptr;
    star_table_est_calc(sh.nkeys as usize, sh.npay as usize, &sh.kcls, &sh.pcls, star_period(sh.mode), nrows, str_bytes)
}
pub fn sift_star_dense_est(sh: &CSiftStarShape, nrows: f64, span: f64, str_bytes: f64) -> f64 {
    // SAFETY: the name is a NUL-terminated string that outlives the call.
    let limit = limit_of(c"lookup_dense_max", i64::from(u32::MAX / 2));
    star_dense_est_calc(StarDenseEstCalcArgs {
        dense_shape: star_dense_shape(sh),
        npay: sh.npay as usize,
        pcls: &sh.pcls,
        pwidth: &sh.pwidth,
        budget: sh.budget,
        dense_max_limit: limit,
        nrows,
        span,
        str_bytes,
    })
}
fn grow_to(d: &mut CSiftStarDim, cap: u32) {
    let (sh, csz) = (d.shape, cap as usize);
    for c in 0..ncols_of(&sh) {
        d.col[c].grow(csz);
        d.null[c].grow(csz);
        if cls_of(&sh, c) == SSC_STR {
            d.len[c].grow(csz);
        }
    }
    if star_period(sh.mode) {
        d.lo.grow(csz);
        d.hi.grow(csz);
        d.period_ok.grow(csz);
    }
    d.cap = cap;
}
trait StarColumn {
    fn grow(&mut self, count: usize);
}
impl<T> StarColumn for *mut T {
    fn grow(&mut self, count: usize) {
        let bytes = count * size_of::<T>();
        unsafe {
            *self = if self.is_null() {
                host_alloc_in(ptr::null_mut(), bytes, 8, false)
            } else {
                sift_host_realloc(self.cast(), ptr::null_mut(), (bytes).max(1), ptr::null_mut())
            }
            .cast();
        }
    }
}
fn arena_put(d: &mut CSiftStarDim, bytes: &[u8]) -> u64 {
    let len = bytes.len() as u32;
    unsafe {
        let off = maxalign(d.arena_used);
        let cap = arena_grown_of(d, u64::from(len));
        if cap != d.arena_cap {
            d.arena = if d.arena.is_null() {
                host_alloc_in(ptr::null_mut(), cap as usize, 8, false).cast()
            } else {
                sift_host_realloc(d.arena.cast(), core::ptr::null_mut(), (cap as usize).max(1), core::ptr::null_mut())
                    .cast()
            };
            d.arena_cap = cap;
        }
        if len > 0 {
            opt_slice_mut(d.arena.cast::<u8>(), d.arena_cap as usize)[off as usize..][..len as usize]
                .copy_from_slice(bytes);
        }
        d.arena_used = off + u64::from(len);
        off
    }
}
fn put_cell(d: &mut CSiftStarDim, c: usize, row: &CSiftStarRow) {
    unsafe {
        let idx = d.nrows as usize;
        let cap = d.cap as usize;
        let nk = d.shape.nkeys as usize;
        let (v, p, len, isnull) = if c < nk {
            (row.key_i[c], row.key_p[c], row.key_len[c], row.key_null[c])
        } else {
            let j = c - nk;
            (row.pay_i[j], row.pay_p[j], row.pay_len[j], row.pay_null[j])
        };
        let cls = cls_of(&d.shape, c);
        let off = if cls == SSC_STR && !isnull { arena_put(d, opt_slice(p.cast(), len as usize)) } else { 0 };
        opt_slice_mut(d.null[c], cap)[idx] = u8::from(isnull);
        let cols = opt_slice_mut(d.col[c], cap);
        if cls == SSC_STR {
            cols[idx] = off;
            opt_slice_mut(d.len[c], cap)[idx] = if isnull { 0 } else { len };
        } else if !isnull && c < nk && cls == SSC_F64 {
            cols[idx] = sift_distinct_f64_bits(f64::from_bits(v as u64));
        } else {
            cols[idx] = if isnull { 0 } else { v as u64 };
        }
    }
}
fn hash_add(d: &mut CSiftStarDim, row: &CSiftStarRow) -> bool {
    unsafe {
        let (sh, mut strs) = (d.shape, 0u64);
        for k in 0..(sh.nkeys as usize) {
            if sh.kcls[k] == SSC_STR && !row.key_null[k] {
                strs += u64::from(row.key_len[k]);
            }
        }
        for c in 0..(sh.npay as usize) {
            if sh.pcls[c] == SSC_STR && !row.pay_null[c] {
                strs += u64::from(row.pay_len[c]);
            }
        }
        let cap = if d.nrows < d.cap {
            d.cap
        } else if d.cap == 0 {
            initial_hash_cap(&sh, d.arena_cap, false)
        } else {
            d.cap * 2
        };
        let need = maxalign(d.arena_used) + strs + (ncols_of(&sh) as u64) * MAXIMUM_ALIGNOF;
        let arena = if need <= d.arena_cap { d.arena_cap } else { (d.arena_cap * 2).max(need.max(1024)) };
        let ht_cap = if !d.head.is_null() { d.ht_cap } else { 0 };
        let bytes = table_bytes(&sh, cap, d.nrows + 1, arena, ht_cap);
        if bytes > MAX_ALLOC_SIZE || (d.nrows > 0 && bytes > sh.budget) {
            return false;
        }
        if d.nrows == d.cap {
            grow_to(d, cap);
        }
        let row_i = d.nrows;
        for c in 0..ncols_of(&sh) {
            put_cell(d, c, row);
        }
        if star_period(sh.mode) {
            let ok = !row.lo_null && !row.hi_null;
            let (ri, csz) = (row_i as usize, d.cap as usize);
            opt_slice_mut(d.lo, csz)[ri] = row.lo;
            opt_slice_mut(d.hi, csz)[ri] = row.hi;
            opt_slice_mut(d.period_ok, csz)[ri] = u8::from(ok);
            if ok {
                d.hull_min = d.hull_min.min(row.lo);
                d.hull_max = d.hull_max.max(row.hi);
            }
        } else if sh.nkeys > 0 && sh.kcls[0] == SSC_INT && !row.key_null[0] {
            d.hull_min = d.hull_min.min(row.key_i[0]);
            d.hull_max = d.hull_max.max(row.key_i[0]);
        }
        d.nrows += 1;
        let cur_ht = if !d.head.is_null() { d.ht_cap } else { 0 };
        d.bytes = table_bytes(&sh, d.cap, d.nrows, d.arena_cap, cur_ht);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
        true
    }
}
fn leave_dense(d: &mut CSiftStarDim) -> bool {
    unsafe {
        let limit = d.shape.budget.min(MAX_ALLOC_SIZE);
        let old_bytes = d.bytes;
        if d.nrows == 0 {
            sift_star_dense_free(d);
            d.dcap = 0;
            d.dbase = 0;
            d.bytes = d.arena_cap;
            d.dense = false;
            return true;
        }
        let mut h: CSiftStarDim = FromZeros::new_zeroed();
        sift_star_dim_init(&raw mut h, &d.shape);
        h.dense = false;
        let cap = d.nrows.clamp(64, 1u32 << 31).next_power_of_two();
        let hash_slots = table_bytes(&h.shape, cap, d.nrows, 0, 0);
        let (hash_total, overlap) = (hash_slots + d.arena_cap, old_bytes + hash_slots);
        if hash_total > limit || overlap > limit {
            return false;
        }
        grow_to(&mut h, cap);
        let (hcap, dcap) = (h.cap as usize, d.dcap as usize);
        for s in star_dense_slots(d) {
            let (i, su) = (h.nrows as usize, s as usize);
            h.nrows += 1;
            opt_slice_mut(h.null[0], hcap)[i] = 0;
            opt_slice_mut(h.col[0], hcap)[i] = d.dbase.wrapping_add(s as i64) as u64;
            for c in 0..(h.shape.npay as usize) {
                let isnull = d.rows().pay_null(c, su);
                opt_slice_mut(h.null[1 + c], hcap)[i] = u8::from(isnull);
                opt_slice_mut(h.col[1 + c], hcap)[i] = if isnull { 0 } else { d.rows().dense_bits(c, su) };
                if h.shape.pcls[c] == SSC_STR {
                    opt_slice_mut(h.len[1 + c], hcap)[i] = if isnull { 0 } else { opt_slice(d.dlen[c], dcap)[su] };
                }
            }
        }
        (h.arena, h.arena_used, h.arena_cap) = (d.arena, d.arena_used, d.arena_cap);
        (h.hull_min, h.hull_max, h.nnull, h.bytes) = (d.hull_min, d.hull_max, d.nnull, hash_total);
        h.peak_bytes = d.peak_bytes.max(overlap).max(hash_total);
        (d.arena, d.arena_used, d.arena_cap) = (ptr::null_mut(), 0, 0);
        sift_rs_star_dim_free_buffers(d);
        *d = h;
        true
    }
}
pub unsafe extern "C" fn sift_star_dim_add(d_ptr: *mut CSiftStarDim, row_ptr: *const CSiftStarRow) -> bool {
    unsafe {
        let (d, row) = (&mut *d_ptr, &*row_ptr);
        let dense_reserved = d.dense && sift_star_dense_reserve(d, row);
        if dense_reserved {
            let mut r = *row;
            for c in 0..(d.shape.npay as usize) {
                if d.shape.pcls[c] == SSC_STR && !r.pay_null[c] {
                    r.pay_i[c] = arena_put(d, opt_slice(r.pay_p[c].cast(), r.pay_len[c] as usize)) as i64;
                }
            }
            sift_star_dense_put(&mut *d, &r);
            return true;
        }
        if d.dense && !leave_dense(d) {
            return false;
        }
        hash_add(d, row)
    }
}
pub fn sift_star_row_hash(d: &CSiftStarDim, i: u32) -> u64 {
    if d.dense {
        return star_mix64(star_mix64(d.dbase.wrapping_add(i64::from(i)) as u64));
    }
    let mut h = 0u64;
    for k in 0..(d.shape.nkeys as usize) {
        let col = super::keys::Column::borrow(d, k);
        let kh = if col.is_null(i) { SIFT_STAR_NULL_KEY_HASH } else { col.key(i).hash() };
        h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
    }
    h
}
#[derive(Copy, Clone)]
struct PeriodEntry {
    lo: i64,
    hi: i64,
    row: u32,
}
fn range_index(d: &mut CSiftStarDim) {
    unsafe {
        let nrows = d.nrows as usize;
        let (ok, los, his) = (opt_slice(d.period_ok, nrows), opt_slice(d.lo, nrows), opt_slice(d.hi, nrows));
        let mut ps: Vec<PeriodEntry> =
            (0..nrows).filter(|&i| ok[i] != 0).map(|i| PeriodEntry { lo: los[i], hi: his[i], row: i as u32 }).collect();
        sift_host::sort::sort_unstable_by(&mut ps, &mut |a, b| {
            a.lo.cmp(&b.lo).then_with(|| a.hi.cmp(&b.hi)).then_with(|| a.row.cmp(&b.row))
        });
        let (nrng, n_alloc) = (ps.len() as u32, ps.len().max(1));
        let rng_size = nrng.max(1).next_power_of_two();
        (d.nrng, d.rng_size, d.rng_disjoint) = (nrng, rng_size, true);
        d.rng_ord = host_alloc_in(ptr::null_mut(), n_alloc * 4, 8, false).cast();
        d.rng_lo = host_alloc_in(ptr::null_mut(), n_alloc * 8, 8, false).cast();
        d.rng_hi = host_alloc_in(ptr::null_mut(), n_alloc * 8, 8, false).cast();
        d.rng_max = host_alloc_in(ptr::null_mut(), 2 * (rng_size as usize) * 8, 8, false).cast();
        let (rsize, rmax) = (rng_size as usize, opt_slice_mut(d.rng_max, 2 * (rng_size as usize)));
        let (rord, rlo, rhi) =
            (opt_slice_mut(d.rng_ord, n_alloc), opt_slice_mut(d.rng_lo, n_alloc), opt_slice_mut(d.rng_hi, n_alloc));
        for i in 0..rsize {
            rmax[rsize + i] = ps.get(i).map_or(i64::MIN, |p| p.hi);
        }
        for (i, p) in ps.iter().enumerate() {
            (rord[i], rlo[i], rhi[i]) = (p.row, p.lo, p.hi);
            d.rng_disjoint &= i + 1 == ps.len() || p.hi < ps[i + 1].lo;
        }
        for i in (1..rsize).rev() {
            rmax[i] = rmax[2 * i].max(rmax[2 * i + 1]);
        }
    }
}
fn key_index_room_n(d: &mut CSiftStarDim, need_rows: u32, rehash_n: u32) {
    unsafe {
        let min_cap = 2 * u64::from(need_rows);
        if !d.head.is_null() && u64::from(d.ht_cap) >= min_cap {
            return;
        }
        let cap = if d.head.is_null() {
            let hint = u64::from(d.cap.max(need_rows)).saturating_mul(2);
            let mut c = hint.next_power_of_two().max(16);
            let limit = d.shape.budget.min(MAX_ALLOC_SIZE);
            while c > 16 && c / 2 >= min_cap && table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, c as u32) > limit {
                c >>= 1;
            }
            c
        } else {
            (u64::from(d.ht_cap) * 2).max(16)
        }
        .max(min_cap.next_power_of_two());
        sift_host_free(d.head);
        d.head = ptr::null_mut();
        d.ht_cap = cap as u32;
        d.head = host_alloc_in(ptr::null_mut(), (d.ht_cap as usize) * 4, 8, true).cast();
        d.bytes = table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, d.ht_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
        let mask = d.ht_cap - 1;
        let head = opt_slice_mut(d.head, d.ht_cap as usize);
        if d.shape.nkeys == 1 && d.shape.kcls[0] == SSC_INT {
            let (col0, null0) = (opt_slice(d.col[0], rehash_n as usize), opt_slice(d.null[0], rehash_n as usize));
            for i in 0..(rehash_n as usize) {
                let kh = if null0[i] != 0 { SIFT_STAR_NULL_KEY_HASH } else { star_mix64(col0[i]) };
                let mut slot = (star_mix64(kh) as u32) & mask;
                while head[slot as usize] != 0 {
                    slot = (slot + 1) & mask;
                }
                head[slot as usize] = (i as u32) + 1;
            }
        } else {
            for i in 0..rehash_n {
                let mut slot = (sift_star_row_hash(d, i) as u32) & mask;
                let head = opt_slice_mut(d.head, d.ht_cap as usize);
                while head[slot as usize] != 0 {
                    slot = (slot + 1) & mask;
                }
                head[slot as usize] = i + 1;
            }
        }
    }
}
fn keep_new_key(d: &mut CSiftStarDim, arena_used: u64) {
    unsafe {
        let i = d.nrows - 1;
        key_index_room_n(d, d.nrows, i);
        let mask = d.ht_cap - 1;
        let mut slot = (sift_star_row_hash(d, i) as u32) & mask;
        loop {
            let cur = opt_slice(d.head, d.ht_cap as usize)[slot as usize];
            if cur == 0 {
                break;
            }
            if d.rows().same_keys((cur - 1) as usize, i as usize) {
                d.nrows -= 1;
                d.arena_used = arena_used;
                d.bytes = table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, d.ht_cap);
                d.peak_bytes = d.peak_bytes.max(d.bytes);
                return;
            }
            slot = (slot + 1) & mask;
        }
        opt_slice_mut(d.head, d.ht_cap as usize)[slot as usize] = i + 1;
    }
}
fn hash_add_key_int1(d: &mut CSiftStarDim, k: i64) -> bool {
    unsafe {
        let ku = k as u64;
        let h = star_mix64(star_mix64(ku));
        if d.head.is_null() && d.nrows > 0 {
            key_index_room_n(d, d.nrows, d.nrows);
        }
        if !d.head.is_null() {
            let head = opt_slice_mut(d.head, d.ht_cap as usize);
            let (col0, null0) = (opt_slice_mut(d.col[0], d.cap as usize), opt_slice_mut(d.null[0], d.cap as usize));
            let mask = d.ht_cap - 1;
            let mut slot = (h as u32) & mask;
            loop {
                let cur = head[slot as usize];
                if cur == 0 {
                    break;
                }
                let idx = (cur - 1) as usize;
                if null0[idx] == 0 && col0[idx] == ku {
                    return true;
                }
                slot = (slot + 1) & mask;
            }
            if d.nrows < d.cap && u64::from(d.ht_cap) >= 2 * u64::from(d.nrows + 1) {
                let next_bytes = d.bytes + STAR_INDEX_ROW_BYTES;
                debug_assert_eq!(next_bytes, table_bytes(&d.shape, d.cap, d.nrows + 1, d.arena_cap, d.ht_cap));
                if next_bytes > MAX_ALLOC_SIZE || (d.nrows > 0 && next_bytes > d.shape.budget) {
                    return false;
                }
                let row_i = d.nrows;
                col0[row_i as usize] = ku;
                null0[row_i as usize] = 0;
                head[slot as usize] = row_i + 1;
                d.hull_min = d.hull_min.min(k);
                d.hull_max = d.hull_max.max(k);
                d.nrows = row_i + 1;
                d.bytes = next_bytes;
                d.peak_bytes = d.peak_bytes.max(next_bytes);
                return true;
            }
        }
        let sh = d.shape;
        let cap = if d.nrows < d.cap {
            d.cap
        } else if d.cap == 0 {
            initial_hash_cap(&sh, d.arena_cap, true)
        } else {
            d.cap * 2
        };
        let cur_ht = if !d.head.is_null() { d.ht_cap } else { 0 };
        let bytes = table_bytes(&sh, cap, d.nrows + 1, d.arena_cap, cur_ht);
        if bytes > MAX_ALLOC_SIZE || (d.nrows > 0 && bytes > sh.budget) {
            return false;
        }
        if d.nrows == d.cap {
            grow_to(d, cap);
        }
        let row_i = d.nrows;
        opt_slice_mut(d.col[0], d.cap as usize)[row_i as usize] = ku;
        opt_slice_mut(d.null[0], d.cap as usize)[row_i as usize] = 0;
        d.hull_min = d.hull_min.min(k);
        d.hull_max = d.hull_max.max(k);
        d.nrows = row_i + 1;
        key_index_room_n(d, d.nrows, row_i);
        let mask = d.ht_cap - 1;
        let head = opt_slice_mut(d.head, d.ht_cap as usize);
        let mut slot = (h as u32) & mask;
        while head[slot as usize] != 0 {
            slot = (slot + 1) & mask;
        }
        head[slot as usize] = row_i + 1;
        d.bytes = table_bytes(&sh, d.cap, d.nrows, d.arena_cap, d.ht_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
        true
    }
}
pub(crate) fn star_dim_add_key(d: &mut CSiftStarDim, row: &CSiftStarRow) -> bool {
    // SAFETY: a dimension that is being filled owns its dense bitmap of `dcap` keys and its arena.
    unsafe {
        if d.dense {
            if !row.key_null[0] {
                let k = row.key_i[0];
                let s = (k as u64).wrapping_sub(d.dbase as u64);
                if s < u64::from(d.dcap) {
                    let words = opt_slice_mut(d.dhas, (d.dcap as usize).div_ceil(64));
                    let (wi, bit) = ((s >> 6) as usize, 1u64 << (s & 63));
                    if (words[wi] & bit) != 0 {
                        return true;
                    }
                    if d.nrows > 0 && d.shape.npay == 0 && (-STAR_DENSE_KEY_MAX..=STAR_DENSE_KEY_MAX).contains(&k) {
                        words[wi] |= bit;
                        d.hull_min = d.hull_min.min(k);
                        d.hull_max = d.hull_max.max(k);
                        d.nrows += 1;
                        return true;
                    }
                }
            }
        } else if d.shape.nkeys == 1
            && d.shape.kcls[0] == SSC_INT
            && d.shape.npay == 0
            && !star_period(d.shape.mode)
            && !row.key_null[0]
        {
            return hash_add_key_int1(d, row.key_i[0]);
        }
        let arena_used = d.arena_used;
        let mut keys = *row;
        for c in 0..(d.shape.npay as usize) {
            keys.pay_null[c] = true;
        }
        let added = sift_star_dim_add(d, &keys);
        if added && !d.dense {
            keep_new_key(d, arena_used);
        }
        added
    }
}
pub fn sift_rs_star_dim_finish(d: &mut CSiftStarDim) -> Result<(), SiftError> {
    unsafe {
        if star_preserves_dim(d.shape.mode) {
            let mb = (d.nrows as usize).div_ceil(64) * 8;
            d.matched = host_alloc_in(ptr::null_mut(), mb, 8, true).cast();
        }
        if !d.dense && star_period(d.shape.mode) {
            range_index(d);
            d.unique_keys = false;
            d.finished = true;
            return Ok(());
        }
        if d.dense || !d.head.is_null() {
            d.ndistinct = d.nrows;
            d.unique_keys = true;
        } else {
            let ht_cap = (2 * d.nrows).max(16).next_power_of_two();
            d.ht_cap = ht_cap;
            d.head = host_alloc_in(ptr::null_mut(), (ht_cap as usize) * 4, 8, true).cast();
            d.next = host_alloc_in(ptr::null_mut(), (d.nrows as usize).max(1) * 4, 8, true).cast();
            let (mask, mut inserted) = (ht_cap - 1, 0u32);
            for i in (0..d.nrows).rev() {
                if (i & 1023) == 0 && sift_host_interrupt_pending() {
                    sift_pg_base::pg::check_interrupts()?;
                }
                if d.rows().has_null_key(i as usize) {
                    continue;
                }
                inserted += 1;
                let mut slot = (sift_star_row_hash(d, i) as u32) & mask;
                loop {
                    let cur = opt_slice(d.head, ht_cap as usize)[slot as usize];
                    if cur == 0 || d.rows().same_keys((cur - 1) as usize, i as usize) {
                        break;
                    }
                    slot = (slot + 1) & mask;
                }
                let head = opt_slice_mut(d.head, ht_cap as usize);
                let cur = head[slot as usize];
                if cur == 0 {
                    d.ndistinct += 1;
                }
                opt_slice_mut(d.next, d.nrows as usize)[i as usize] = cur;
                head[slot as usize] = i + 1;
            }
            d.unique_keys = d.ndistinct == inserted;
        }
        sift_star_keep_exact(d)?;
        d.finished = true;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_star_dim_view(
    view_ptr: *mut CSiftStarDim,
    table_ptr: *const CSiftStarDim,
    sh_ptr: *const CSiftStarShape,
    pay_of: *const c_int,
) {
    unsafe {
        let (view, table, sh) = (&mut *view_ptr, &*table_ptr, &*sh_ptr);
        *view = *table;
        view.shape = *sh;
        let nkeys = sh.nkeys as usize;
        for (c, &pay) in opt_slice(pay_of, sh.npay as usize).iter().enumerate() {
            let (p, from) = (pay as usize, nkeys + pay as usize);
            (view.col[nkeys + c], view.len[nkeys + c], view.null[nkeys + c]) =
                (table.col[from], table.len[from], table.null[from]);
            (view.shape.pwidth[c], view.dpay[c], view.dnull[c], view.dlen[c]) =
                (table.shape.pwidth[p], table.dpay[p], table.dnull[p], table.dlen[p]);
        }
    }
}
pub fn sift_rs_star_dim_free_buffers(d: &mut CSiftStarDim) {
    unsafe {
        for c in 0..ncols_of(&d.shape) {
            for p in [d.col[c].cast(), d.null[c].cast(), d.len[c].cast::<core::ffi::c_void>()] {
                sift_host_free(p);
            }
        }
        for p in [
            d.arena.cast(),
            d.lo.cast(),
            d.hi.cast(),
            d.period_ok.cast(),
            d.head.cast(),
            d.next.cast(),
            d.exact.cast(),
            d.matched.cast::<core::ffi::c_void>(),
        ] {
            sift_host_free(p);
        }
        if !d.rng_ord.is_null() {
            for p in [d.rng_ord.cast(), d.rng_lo.cast(), d.rng_hi.cast(), d.rng_max.cast::<core::ffi::c_void>()] {
                sift_host_free(p);
            }
        }
        sift_star_dense_free(d);
        *d = FromZeros::new_zeroed();
    }
}
