use crate::c::{sift_host_check_interrupts, sift_host_interrupt_pending, sift_host_limit_get};
use crate::hooks::sift_distinct_f64_bits;
use crate::plan::abi::star::{
    CSiftStarRow, MAXIMUM_ALIGNOF, SIFT_STAR_NULL_KEY_HASH, SSC_F64, SSC_STR, maxalign,
    star_dense_bits, star_dense_shape, star_mix64, star_pay_null, star_period, star_preserves_dim,
    star_row_null_key, star_rows_equal,
};
use crate::plan::bridge::support::{host_alloc_in, host_free_ptr, host_realloc_ptr};
use crate::plan::consts::{MAX_ALLOC_SIZE_WORD as MAX_ALLOC_SIZE, SSC_INT};
use crate::plan::star::dense::{
    arena_grown_of, sift_star_dense_finish, sift_star_dense_free, sift_star_dense_next,
    sift_star_dense_put, sift_star_dense_reserve,
};
use crate::plan::star::push::sift_star_keep_exact;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::star::dim_cost::{
    STAR_DENSE_KEY_MAX, StarDenseEstCalcArgs, star_dense_est_calc, star_hash_table_bytes,
    star_min_hash_bytes_calc, star_table_est_calc,
};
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
    if c < sh.nkeys as usize {
        sh.kcls[c]
    } else {
        sh.pcls[c - sh.nkeys as usize]
    }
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
pub unsafe extern "C" fn sift_star_dim_init(
    d_ptr: *mut CSiftStarDim,
    shape_ptr: *const CSiftStarShape,
) {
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
    star_min_hash_bytes_calc(
        sh.nkeys as usize,
        sh.npay as usize,
        &sh.kcls,
        &sh.pcls,
        star_period(sh.mode),
    )
}
pub fn sift_star_table_est(sh_ptr: &CSiftStarShape, nrows: f64, str_bytes: f64) -> f64 {
    let sh = sh_ptr;
    star_table_est_calc(
        sh.nkeys as usize,
        sh.npay as usize,
        &sh.kcls,
        &sh.pcls,
        star_period(sh.mode),
        nrows,
        str_bytes,
    )
}
pub unsafe fn sift_star_dense_est(
    sh: &CSiftStarShape,
    nrows: f64,
    span: f64,
    str_bytes: f64,
) -> f64 {
    let limit =
        unsafe { sift_host_limit_get(c"lookup_dense_max".as_ptr(), i64::from(u32::MAX / 2)) };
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
    unsafe {
        let (sh, csz) = (d.shape, cap as usize);
        for c in 0..ncols_of(&sh) {
            d.col[c] = if d.col[c].is_null() {
                host_alloc_in(ptr::null_mut(), csz * 8, false).cast()
            } else {
                host_realloc_ptr(d.col[c].cast(), csz * 8).cast()
            };
            d.null[c] = if d.null[c].is_null() {
                host_alloc_in(ptr::null_mut(), csz, false).cast()
            } else {
                host_realloc_ptr(d.null[c].cast(), csz).cast()
            };
            if cls_of(&sh, c) == SSC_STR {
                d.len[c] = if d.len[c].is_null() {
                    host_alloc_in(ptr::null_mut(), csz * 4, false).cast()
                } else {
                    host_realloc_ptr(d.len[c].cast(), csz * 4).cast()
                };
            }
        }
        if star_period(sh.mode) {
            d.lo = alloc_or_realloc(d.lo, csz * 8);
            d.hi = alloc_or_realloc(d.hi, csz * 8);
            d.period_ok = alloc_or_realloc(d.period_ok, csz);
        }
        d.cap = cap;
    }
}
#[inline]
unsafe fn alloc_or_realloc<T>(p: *mut T, bytes: usize) -> *mut T {
    unsafe {
        if p.is_null() {
            host_alloc_in(ptr::null_mut(), bytes, false).cast()
        } else {
            host_realloc_ptr(p.cast(), bytes).cast()
        }
    }
}
unsafe fn arena_put(d: &mut CSiftStarDim, p: *const core::ffi::c_char, len: u32) -> u64 {
    unsafe {
        let off = maxalign(d.arena_used);
        let cap = arena_grown_of(d, u64::from(len));
        if cap != d.arena_cap {
            d.arena = if d.arena.is_null() {
                host_alloc_in(ptr::null_mut(), cap as usize, false).cast()
            } else {
                host_realloc_ptr(d.arena.cast(), cap as usize).cast()
            };
            d.arena_cap = cap;
        }
        if len > 0 {
            sift_pg_base::guard::copy_opt(
                p.cast::<u8>(),
                d.arena.cast::<u8>().add(off as usize),
                len as usize,
            );
        }
        d.arena_used = off + u64::from(len);
        off
    }
}
unsafe fn put_cell(
    d: &mut CSiftStarDim,
    c: usize,
    i: u32,
    v: i64,
    p: *const core::ffi::c_char,
    len: u32,
    isnull: bool,
) {
    unsafe {
        let idx = i as usize;
        *d.null[c].add(idx) = u8::from(isnull);
        let cls = cls_of(&d.shape, c);
        if cls == SSC_STR {
            let off = if isnull { 0 } else { arena_put(d, p, len) };
            *d.col[c].add(idx) = off;
            *d.len[c].add(idx) = if isnull { 0 } else { len };
        } else if !isnull && c < d.shape.nkeys as usize && cls == SSC_F64 {
            let f = f64::from_bits(v as u64);
            *d.col[c].add(idx) = sift_distinct_f64_bits(f);
        } else {
            *d.col[c].add(idx) = if isnull { 0 } else { v as u64 };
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
        let arena = if need <= d.arena_cap {
            d.arena_cap
        } else {
            (d.arena_cap * 2).max(need.max(1024))
        };
        let ht_cap = if !d.head.is_null() { d.ht_cap } else { 0 };
        let bytes = table_bytes(&sh, cap, d.nrows + 1, arena, ht_cap);
        if bytes > MAX_ALLOC_SIZE || (d.nrows > 0 && bytes > sh.budget) {
            return false;
        }
        if d.nrows == d.cap {
            grow_to(d, cap);
        }
        let row_i = d.nrows;
        for k in 0..(sh.nkeys as usize) {
            put_cell(
                d,
                k,
                row_i,
                row.key_i[k],
                row.key_p[k],
                row.key_len[k],
                row.key_null[k],
            );
        }
        for c in 0..(sh.npay as usize) {
            put_cell(
                d,
                sh.nkeys as usize + c,
                row_i,
                row.pay_i[c],
                row.pay_p[c],
                row.pay_len[c],
                row.pay_null[c],
            );
        }
        if star_period(sh.mode) {
            let ok = !row.lo_null && !row.hi_null;
            *d.lo.add(row_i as usize) = row.lo;
            *d.hi.add(row_i as usize) = row.hi;
            *d.period_ok.add(row_i as usize) = u8::from(ok);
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
        let mut cap = 64u32;
        while cap < d.nrows && cap <= u32::MAX / 2 {
            cap *= 2;
        }
        let hash_slots = table_bytes(&h.shape, cap, d.nrows, 0, 0);
        let (hash_total, overlap) = (hash_slots + d.arena_cap, old_bytes + hash_slots);
        if hash_total > limit || overlap > limit {
            return false;
        }
        grow_to(&mut h, cap);
        let mut s = sift_star_dense_next(d, 0);
        while s < u64::from(d.dcap) {
            let i = h.nrows as usize;
            h.nrows += 1;
            *h.null[0].add(i) = 0;
            *h.col[0].add(i) = d.dbase.wrapping_add(s as i64) as u64;
            for c in 0..(h.shape.npay as usize) {
                let isnull = star_pay_null(d, c, s as u32);
                *h.null[1 + c].add(i) = u8::from(isnull);
                *h.col[1 + c].add(i) = if isnull {
                    0
                } else {
                    star_dense_bits(d, c, s as u32)
                };
                if h.shape.pcls[c] == SSC_STR {
                    *h.len[1 + c].add(i) = if isnull {
                        0
                    } else {
                        *d.dlen[c].add(s as usize)
                    };
                }
            }
            s = sift_star_dense_next(d, s + 1);
        }
        h.arena = d.arena;
        h.arena_used = d.arena_used;
        h.arena_cap = d.arena_cap;
        h.hull_min = d.hull_min;
        h.hull_max = d.hull_max;
        h.nnull = d.nnull;
        h.bytes = hash_total;
        h.peak_bytes = d.peak_bytes.max(overlap).max(hash_total);
        d.arena = ptr::null_mut();
        d.arena_used = 0;
        d.arena_cap = 0;
        sift_rs_star_dim_free_buffers(d);
        *d = h;
        true
    }
}
pub unsafe extern "C" fn sift_star_dim_add(
    d_ptr: *mut CSiftStarDim,
    row_ptr: *const CSiftStarRow,
) -> bool {
    unsafe {
        let (d, row) = (&mut *d_ptr, &*row_ptr);
        let dense_reserved = d.dense && sift_star_dense_reserve(d, row);
        if dense_reserved {
            let mut r = *row;
            for c in 0..(d.shape.npay as usize) {
                if d.shape.pcls[c] == SSC_STR && !r.pay_null[c] {
                    r.pay_i[c] = arena_put(d, r.pay_p[c], r.pay_len[c]) as i64;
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
pub unsafe fn sift_star_row_hash(d: &CSiftStarDim, i: u32) -> u64 {
    unsafe {
        if d.dense {
            return star_mix64(star_mix64(d.dbase.wrapping_add(i64::from(i)) as u64));
        }
        let (idx, mut h) = (i as usize, 0u64);
        for k in 0..(d.shape.nkeys as usize) {
            let is_null = *d.null[k].add(idx) != 0;
            let kh = if is_null {
                SIFT_STAR_NULL_KEY_HASH
            } else {
                crate::plan::star::push::col_hash(d, k, idx as u32)
            };
            h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
        }
        h
    }
}
#[derive(Copy, Clone)]
struct PeriodEntry {
    lo: i64,
    hi: i64,
    row: u32,
}
fn range_index(d: &mut CSiftStarDim) {
    unsafe {
        let mut ps: Vec<PeriodEntry> = Vec::with_capacity(d.nrows as usize);
        for i in 0..d.nrows {
            if *d.period_ok.add(i as usize) != 0 {
                let (lo, hi) = (*d.lo.add(i as usize), *d.hi.add(i as usize));
                ps.push(PeriodEntry { lo, hi, row: i });
            }
        }
        sift_host::sort::sort_unstable_by(&mut ps, &mut |a, b| {
            a.lo.cmp(&b.lo)
                .then_with(|| a.hi.cmp(&b.hi))
                .then_with(|| a.row.cmp(&b.row))
        });
        let nrng = ps.len() as u32;
        d.nrng = nrng;
        let mut rng_size = 1u32;
        while rng_size < nrng {
            rng_size *= 2;
        }
        d.rng_size = rng_size;
        let n_alloc = (nrng as usize).max(1);
        d.rng_ord = host_alloc_in(ptr::null_mut(), n_alloc * 4, false).cast();
        d.rng_lo = host_alloc_in(ptr::null_mut(), n_alloc * 8, false).cast();
        d.rng_hi = host_alloc_in(ptr::null_mut(), n_alloc * 8, false).cast();
        d.rng_max = host_alloc_in(ptr::null_mut(), 2 * (rng_size as usize) * 8, false).cast();
        d.rng_disjoint = true;
        for i in 0..(rng_size as usize) {
            let v = if i < ps.len() { ps[i].hi } else { i64::MIN };
            *d.rng_max.add((rng_size as usize) + i) = v;
        }
        for i in 0..ps.len() {
            *d.rng_ord.add(i) = ps[i].row;
            *d.rng_lo.add(i) = ps[i].lo;
            *d.rng_hi.add(i) = ps[i].hi;
            d.rng_disjoint &= i + 1 == ps.len() || ps[i].hi < ps[i + 1].lo;
        }
        for i in (1..(rng_size as usize)).rev() {
            let l = *d.rng_max.add(2 * i);
            let r = *d.rng_max.add(2 * i + 1);
            *d.rng_max.add(i) = l.max(r);
        }
    }
}
fn key_index_room_n(d: &mut CSiftStarDim, need_rows: u32, rehash_n: u32) {
    unsafe {
        let min_cap = 2 * u64::from(need_rows);
        if !d.head.is_null() && u64::from(d.ht_cap) >= min_cap {
            return;
        }
        let mut cap = if d.head.is_null() {
            let hint = u64::from(d.cap.max(need_rows)).saturating_mul(2);
            let mut c = hint.next_power_of_two().max(16);
            let limit = d.shape.budget.min(MAX_ALLOC_SIZE);
            while c > 16
                && c / 2 >= min_cap
                && table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, c as u32) > limit
            {
                c >>= 1;
            }
            c
        } else {
            (u64::from(d.ht_cap) * 2).max(16)
        };
        while cap < min_cap {
            cap *= 2;
        }
        host_free_ptr(d.head);
        d.head = ptr::null_mut();
        d.ht_cap = cap as u32;
        d.head = host_alloc_in(ptr::null_mut(), (d.ht_cap as usize) * 4, true).cast();
        d.bytes = table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, d.ht_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
        let mask = d.ht_cap - 1;
        if d.shape.nkeys == 1 && d.shape.kcls[0] == SSC_INT {
            let (head, col0, null0) = (d.head, d.col[0], d.null[0]);
            for i in 0..(rehash_n as usize) {
                let kh = if *null0.add(i) != 0 {
                    SIFT_STAR_NULL_KEY_HASH
                } else {
                    star_mix64(*col0.add(i))
                };
                let mut slot = (star_mix64(kh) as u32) & mask;
                while *head.add(slot as usize) != 0 {
                    slot = (slot + 1) & mask;
                }
                *head.add(slot as usize) = (i as u32) + 1;
            }
        } else {
            for i in 0..rehash_n {
                let mut slot = (sift_star_row_hash(d, i) as u32) & mask;
                while *d.head.add(slot as usize) != 0 {
                    slot = (slot + 1) & mask;
                }
                *d.head.add(slot as usize) = i + 1;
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
            let cur = *d.head.add(slot as usize);
            if cur == 0 {
                break;
            }
            if star_rows_equal(d, cur - 1, i) {
                d.nrows -= 1;
                d.arena_used = arena_used;
                d.bytes = table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, d.ht_cap);
                d.peak_bytes = d.peak_bytes.max(d.bytes);
                return;
            }
            slot = (slot + 1) & mask;
        }
        *d.head.add(slot as usize) = i + 1;
    }
}
unsafe fn hash_add_key_int1(d: &mut CSiftStarDim, k: i64) -> bool {
    unsafe {
        let ku = k as u64;
        let h = star_mix64(star_mix64(ku));
        if d.head.is_null() && d.nrows > 0 {
            key_index_room_n(d, d.nrows, d.nrows);
        }
        if !d.head.is_null() {
            let (head, col0, null0) = (d.head, d.col[0], d.null[0]);
            let mask = d.ht_cap - 1;
            let mut slot = (h as u32) & mask;
            loop {
                let cur = *head.add(slot as usize);
                if cur == 0 {
                    break;
                }
                let idx = (cur - 1) as usize;
                if *null0.add(idx) == 0 && *col0.add(idx) == ku {
                    return true;
                }
                slot = (slot + 1) & mask;
            }
            if d.nrows < d.cap && u64::from(d.ht_cap) >= 2 * u64::from(d.nrows + 1) {
                let next_bytes = d.bytes + STAR_INDEX_ROW_BYTES;
                debug_assert_eq!(
                    next_bytes,
                    table_bytes(&d.shape, d.cap, d.nrows + 1, d.arena_cap, d.ht_cap)
                );
                if next_bytes > MAX_ALLOC_SIZE || (d.nrows > 0 && next_bytes > d.shape.budget) {
                    return false;
                }
                let row_i = d.nrows;
                *col0.add(row_i as usize) = ku;
                *null0.add(row_i as usize) = 0;
                *head.add(slot as usize) = row_i + 1;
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
        *d.col[0].add(row_i as usize) = ku;
        *d.null[0].add(row_i as usize) = 0;
        d.hull_min = d.hull_min.min(k);
        d.hull_max = d.hull_max.max(k);
        d.nrows = row_i + 1;
        key_index_room_n(d, d.nrows, row_i);
        let mask = d.ht_cap - 1;
        let mut slot = (h as u32) & mask;
        while *d.head.add(slot as usize) != 0 {
            slot = (slot + 1) & mask;
        }
        *d.head.add(slot as usize) = row_i + 1;
        d.bytes = table_bytes(&sh, d.cap, d.nrows, d.arena_cap, d.ht_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
        true
    }
}
pub unsafe extern "C" fn sift_star_dim_add_key(
    d_ptr: *mut CSiftStarDim,
    row_ptr: *const CSiftStarRow,
) -> bool {
    unsafe {
        let (d, row) = (&mut *d_ptr, &*row_ptr);
        if d.dense {
            if !row.key_null[0] {
                let k = row.key_i[0];
                let s = (k as u64).wrapping_sub(d.dbase as u64);
                if s < u64::from(d.dcap) {
                    let w_ptr = d.dhas.add((s >> 6) as usize);
                    let bit = 1u64 << (s & 63);
                    let w = *w_ptr;
                    if (w & bit) != 0 {
                        return true;
                    }
                    if d.nrows > 0
                        && d.shape.npay == 0
                        && (-STAR_DENSE_KEY_MAX..=STAR_DENSE_KEY_MAX).contains(&k)
                    {
                        *w_ptr = w | bit;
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
pub unsafe fn sift_rs_star_dim_finish(
    d_ptr: *mut CSiftStarDim,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let d = &mut *d_ptr;
        if star_preserves_dim(d.shape.mode) {
            let mb = (d.nrows as usize).div_ceil(64) * 8;
            d.matched = host_alloc_in(ptr::null_mut(), mb, true).cast();
        }
        if d.dense {
            sift_star_dense_finish(d);
            return SiftStatus::Ok;
        }
        if star_period(d.shape.mode) {
            range_index(d);
            d.unique_keys = false;
            d.finished = true;
            return SiftStatus::Ok;
        }
        if !d.head.is_null() {
            d.ndistinct = d.nrows;
            d.unique_keys = true;
            sift_star_keep_exact(d);
            d.finished = true;
            return SiftStatus::Ok;
        }
        let mut ht_cap = 16u32;
        while ht_cap < 2 * d.nrows {
            ht_cap *= 2;
        }
        d.ht_cap = ht_cap;
        d.head = host_alloc_in(ptr::null_mut(), (ht_cap as usize) * 4, true).cast();
        d.next = host_alloc_in(ptr::null_mut(), (d.nrows as usize).max(1) * 4, true).cast();
        let (mask, mut inserted) = (ht_cap - 1, 0u32);
        for i in (0..d.nrows).rev() {
            if (i & 1023) == 0 && sift_host_interrupt_pending() {
                crate::try_status!(sift_host_check_interrupts(err));
            }
            if star_row_null_key(d, i) {
                continue;
            }
            inserted += 1;
            let mut slot = (sift_star_row_hash(d, i) as u32) & mask;
            loop {
                let cur = *d.head.add(slot as usize);
                if cur == 0 || star_rows_equal(d, cur - 1, i) {
                    break;
                }
                slot = (slot + 1) & mask;
            }
            {
                let cur = *d.head.add(slot as usize);
                if cur == 0 {
                    d.ndistinct += 1;
                }
                *d.next.add(i as usize) = cur;
                *d.head.add(slot as usize) = i + 1;
            }
        }
        d.unique_keys = d.ndistinct == inserted;
        sift_star_keep_exact(d);
        d.finished = true;
        SiftStatus::Ok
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
        for c in 0..(sh.npay as usize) {
            let p = (*pay_of.add(c)) as usize;
            let from = nkeys + p;
            view.col[nkeys + c] = table.col[from];
            view.len[nkeys + c] = table.len[from];
            view.null[nkeys + c] = table.null[from];
            view.shape.pwidth[c] = table.shape.pwidth[p];
            view.dpay[c] = table.dpay[p];
            view.dnull[c] = table.dnull[p];
            view.dlen[c] = table.dlen[p];
        }
    }
}
pub unsafe fn sift_rs_star_dim_free_buffers(d_ptr: *mut CSiftStarDim) {
    unsafe {
        let d = &mut *d_ptr;
        for c in 0..ncols_of(&d.shape) {
            host_free_ptr(d.col[c]);
            host_free_ptr(d.null[c]);
            host_free_ptr(d.len[c]);
        }
        host_free_ptr(d.arena);
        host_free_ptr(d.lo);
        host_free_ptr(d.hi);
        host_free_ptr(d.period_ok);
        if !d.rng_ord.is_null() {
            host_free_ptr(d.rng_ord);
            host_free_ptr(d.rng_lo);
            host_free_ptr(d.rng_hi);
            host_free_ptr(d.rng_max);
        }
        host_free_ptr(d.head);
        host_free_ptr(d.next);
        host_free_ptr(d.exact);
        host_free_ptr(d.matched);
        sift_star_dense_free(d);
        *d_ptr = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
