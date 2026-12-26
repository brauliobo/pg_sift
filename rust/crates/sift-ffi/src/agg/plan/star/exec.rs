//! Live C-ABI exports for `src/agg/star/star.h`, replacing `src/agg/star/exec.c` (552 LOC).

use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::star_dim_cost::{
    star_dense_est_calc, star_hash_table_bytes, star_min_hash_bytes_calc, star_table_est_calc,
};

use crate::agg_core::exec::distinct_key::sift_distinct_f64_bits;
use crate::c_host::{sift_host_check_interrupts, sift_host_interrupt_pending, sift_host_limit_get};

use crate::agg::plan::abi::star::{
    CSiftStarDim, CSiftStarRow, CSiftStarShape, MAX_ALLOC_SIZE, MAXIMUM_ALIGNOF,
    SIFT_STAR_NULL_KEY_HASH, SSC_F64, SSC_INT, SSC_STR, maxalign, star_dense_bits, star_dense_row,
    star_dense_shape, star_mix64, star_pay_null, star_period, star_preserves_dim,
    star_row_null_key, star_rows_equal,
};
use crate::agg::plan::bridge::pg_common::{host_alloc_in, host_free_ptr, host_realloc_ptr};
use crate::agg::plan::star::dense::{
    arena_grown_of, sift_star_dense_finish, sift_star_dense_free, sift_star_dense_next,
    sift_star_dense_put, sift_star_dense_reserve,
};
use crate::agg::plan::star::push::sift_star_keep_exact;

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

/// Initializes a `SiftStarDim` for `shape` (`sift_star_dim_init`).
///
/// # Safety
/// `d_ptr` and `shape_ptr` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_init(
    d_ptr: *mut CSiftStarDim,
    shape_ptr: *const CSiftStarShape,
) {
    // SAFETY: `d_ptr` is writable for `sizeof(CSiftStarDim)`.
    unsafe { ptr::write_bytes(d_ptr, 0, 1) };
    // SAFETY: `d_ptr` and `shape_ptr` are valid.
    let d = unsafe { &mut *d_ptr };
    // SAFETY: `shape_ptr` is valid.
    let shape = unsafe { *shape_ptr };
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

/// Minimum hash-table bytes for 1 row (`sift_star_min_hash_bytes`).
///
/// # Safety
/// `sh_ptr` must be valid.
pub(crate) unsafe extern "C" fn sift_star_min_hash_bytes(sh_ptr: *const CSiftStarShape) -> u64 {
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
    star_min_hash_bytes_calc(
        sh.nkeys as usize,
        sh.npay as usize,
        &sh.kcls,
        &sh.pcls,
        star_period(sh.mode),
    )
}

/// Planner estimate of hash-form bytes (`sift_star_table_est`).
///
/// # Safety
/// `sh_ptr` must be valid.
pub(crate) unsafe extern "C" fn sift_star_table_est(
    sh_ptr: *const CSiftStarShape,
    nrows: f64,
    str_bytes: f64,
) -> f64 {
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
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

/// Planner estimate of dense-form bytes, or -1 if ineligible (`sift_star_dense_est`).
///
/// # Safety
/// `sh_ptr` must be valid.
pub(crate) unsafe fn sift_star_dense_est(
    sh_ptr: *const CSiftStarShape,
    nrows: f64,
    span: f64,
    str_bytes: f64,
) -> f64 {
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
    // SAFETY: static C string for `sift_host_limit_get`.
    let limit =
        unsafe { sift_host_limit_get(c"lookup_dense_max".as_ptr(), i64::from(u32::MAX / 2)) };
    star_dense_est_calc(
        star_dense_shape(sh),
        sh.npay as usize,
        &sh.pcls,
        &sh.pwidth,
        sh.budget,
        limit,
        nrows,
        span,
        str_bytes,
    )
}

unsafe fn grow_to(d: &mut CSiftStarDim, cap: u32) {
    let sh = d.shape;
    let csz = cap as usize;
    for c in 0..ncols_of(&sh) {
        // SAFETY: allocates or reallocates column arrays in `CurrentMemoryContext`.
        unsafe {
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
    }
    if star_period(sh.mode) {
        // SAFETY: allocates or reallocates period arrays in `CurrentMemoryContext`.
        unsafe {
            d.lo = alloc_or_realloc(d.lo, csz * 8);
            d.hi = alloc_or_realloc(d.hi, csz * 8);
            d.period_ok = alloc_or_realloc(d.period_ok, csz);
        }
    }
    d.cap = cap;
}

#[inline]
unsafe fn alloc_or_realloc<T>(p: *mut T, bytes: usize) -> *mut T {
    // SAFETY: allocates or grows `p` in `CurrentMemoryContext`.
    unsafe {
        if p.is_null() {
            host_alloc_in(ptr::null_mut(), bytes, false).cast()
        } else {
            host_realloc_ptr(p.cast(), bytes).cast()
        }
    }
}

unsafe fn arena_put(d: &mut CSiftStarDim, p: *const core::ffi::c_char, len: u32) -> u64 {
    let off = maxalign(d.arena_used);
    let cap = arena_grown_of(d, u64::from(len));
    if cap != d.arena_cap {
        // SAFETY: allocates/reallocates arena in `CurrentMemoryContext`.
        d.arena = unsafe {
            if d.arena.is_null() {
                host_alloc_in(ptr::null_mut(), cap as usize, false).cast()
            } else {
                host_realloc_ptr(d.arena.cast(), cap as usize).cast()
            }
        };
        d.arena_cap = cap;
    }
    if len > 0 {
        // SAFETY: `p` has `len` readable bytes and `d.arena + off` has `len` writable bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                p.cast::<u8>(),
                d.arena.cast::<u8>().add(off as usize),
                len as usize,
            );
        }
    }
    d.arena_used = off + u64::from(len);
    off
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
    let idx = i as usize;
    // SAFETY: `null[c]` covers `idx`.
    unsafe {
        *d.null[c].add(idx) = u8::from(isnull);
    }
    let cls = cls_of(&d.shape, c);
    if cls == SSC_STR {
        let off = if isnull {
            0
        } else {
            // SAFETY: copies string payload into `d.arena`.
            unsafe { arena_put(d, p, len) }
        };
        // SAFETY: `col[c]` and `len[c]` cover `idx`.
        unsafe {
            *d.col[c].add(idx) = off;
            *d.len[c].add(idx) = if isnull { 0 } else { len };
        }
    } else if !isnull && c < d.shape.nkeys as usize && cls == SSC_F64 {
        let f = f64::from_bits(v as u64);
        // SAFETY: `col[c]` covers `idx`.
        unsafe {
            *d.col[c].add(idx) = sift_distinct_f64_bits(f);
        }
    } else {
        // SAFETY: `col[c]` covers `idx`.
        unsafe {
            *d.col[c].add(idx) = if isnull { 0 } else { v as u64 };
        }
    }
}

unsafe fn hash_add(d: &mut CSiftStarDim, row: &CSiftStarRow) -> bool {
    let sh = d.shape;
    let mut strs = 0u64;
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
        64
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
        // SAFETY: grows `d` arrays.
        unsafe { grow_to(d, cap) };
    }
    let row_i = d.nrows;
    for k in 0..(sh.nkeys as usize) {
        // SAFETY: `row_i < d.cap`.
        unsafe {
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
    }
    for c in 0..(sh.npay as usize) {
        // SAFETY: `row_i < d.cap`.
        unsafe {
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
    }
    if star_period(sh.mode) {
        let ok = !row.lo_null && !row.hi_null;
        // SAFETY: `row_i < d.cap`.
        unsafe {
            *d.lo.add(row_i as usize) = row.lo;
            *d.hi.add(row_i as usize) = row.hi;
            *d.period_ok.add(row_i as usize) = u8::from(ok);
        }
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

unsafe fn leave_dense(d: &mut CSiftStarDim) -> bool {
    let limit = d.shape.budget.min(MAX_ALLOC_SIZE);
    let old_bytes = d.bytes;
    if d.nrows == 0 {
        // SAFETY: frees empty dense arrays.
        unsafe { sift_star_dense_free(d) };
        d.dcap = 0;
        d.dbase = 0;
        d.bytes = d.arena_cap;
        d.dense = false;
        return true;
    }
    let mut h = core::mem::MaybeUninit::<CSiftStarDim>::zeroed();
    // SAFETY: initializes `h` with `d.shape`.
    unsafe { sift_star_dim_init(h.as_mut_ptr(), &d.shape) };
    // SAFETY: initialized by `sift_star_dim_init`.
    let mut h = unsafe { h.assume_init() };
    h.dense = false;
    let mut cap = 64u32;
    while cap < d.nrows && cap <= u32::MAX / 2 {
        cap *= 2;
    }
    let hash_slots = table_bytes(&h.shape, cap, d.nrows, 0, 0);
    let hash_total = hash_slots + d.arena_cap;
    let overlap = old_bytes + hash_slots;
    if hash_total > limit || overlap > limit {
        return false;
    }
    // SAFETY: allocates hash arrays for `h`.
    unsafe { grow_to(&mut h, cap) };
    // SAFETY: iterates occupied slots of `d`.
    let mut s = unsafe { sift_star_dense_next(d, 0) };
    while s < u64::from(d.dcap) {
        let i = h.nrows as usize;
        h.nrows += 1;
        // SAFETY: `i < cap`.
        unsafe {
            *h.null[0].add(i) = 0;
            *h.col[0].add(i) = d.dbase.wrapping_add(s as i64) as u64;
        }
        for c in 0..(h.shape.npay as usize) {
            // SAFETY: `s < d.dcap`.
            let isnull = unsafe { star_pay_null(d, c, s as u32) };
            // SAFETY: `i < cap`.
            unsafe {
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
        }
        // SAFETY: advances to next occupied slot.
        s = unsafe { sift_star_dense_next(d, s + 1) };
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
    // SAFETY: frees old buffers of `d` (arena moved to `h`).
    unsafe { sift_rs_star_dim_free_buffers(d) };
    *d = h;
    true
}

/// Appends one row to `d`, returning false if it would exceed budget (`sift_star_dim_add`).
///
/// # Safety
/// `d_ptr` and `row_ptr` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_add(
    d_ptr: *mut CSiftStarDim,
    row_ptr: *const CSiftStarRow,
) -> bool {
    // SAFETY: `d_ptr` and `row_ptr` are valid.
    let d = unsafe { &mut *d_ptr };
    // SAFETY: `row_ptr` is valid.
    let row = unsafe { &*row_ptr };
    // SAFETY: `d` and `row` are valid for dense reserve check.
    let dense_reserved = d.dense && unsafe { sift_star_dense_reserve(d, row) };
    if dense_reserved {
        let mut r = *row;
        for c in 0..(d.shape.npay as usize) {
            if d.shape.pcls[c] == SSC_STR && !r.pay_null[c] {
                // SAFETY: copies payload string into arena.
                r.pay_i[c] = unsafe { arena_put(d, r.pay_p[c], r.pay_len[c]) } as i64;
            }
        }
        // SAFETY: slot reserved by `sift_star_dense_reserve`.
        unsafe { sift_star_dense_put(d, &r) };
        return true;
    }
    // SAFETY: transitions `d` from dense form to hash form.
    if d.dense && !unsafe { leave_dense(d) } {
        return false;
    }
    // SAFETY: `d` is now in hash form.
    unsafe { hash_add(d, row) }
}

/// Computes hash of 0-based row `i` in `d` (`sift_star_row_hash`).
///
/// # Safety
/// `d_ptr` must be valid for row `i`.
pub unsafe extern "C" fn sift_star_row_hash(d_ptr: *const CSiftStarDim, i: u32) -> u64 {
    // SAFETY: `d_ptr` is valid.
    let d = unsafe { &*d_ptr };
    if d.dense {
        return star_mix64(star_mix64(d.dbase.wrapping_add(i64::from(i)) as u64));
    }
    let idx = i as usize;
    let mut h = 0u64;
    for k in 0..(d.shape.nkeys as usize) {
        // SAFETY: `null[k]` covers `idx`.
        let is_null = unsafe { *d.null[k].add(idx) != 0 };
        let kh = if is_null {
            SIFT_STAR_NULL_KEY_HASH
        } else {
            // SAFETY: `col[k]`, `len[k]`, `arena` cover `idx`.
            unsafe { crate::agg::plan::star::push::col_hash(d, k, idx as u32) }
        };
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

unsafe fn range_index(d: &mut CSiftStarDim) {
    let mut ps: Vec<PeriodEntry> = Vec::with_capacity(d.nrows as usize);
    for i in 0..d.nrows {
        // SAFETY: `period_ok`, `lo`, `hi` cover `i < nrows`.
        if unsafe { *d.period_ok.add(i as usize) != 0 } {
            // SAFETY: `lo` and `hi` cover `i`.
            let lo = unsafe { *d.lo.add(i as usize) };
            // SAFETY: `hi` covers `i`.
            let hi = unsafe { *d.hi.add(i as usize) };
            ps.push(PeriodEntry { lo, hi, row: i });
        }
    }
    ps.sort_unstable_by(|a, b| {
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
    // SAFETY: allocates period index arrays in `CurrentMemoryContext`.
    unsafe {
        d.rng_ord = host_alloc_in(ptr::null_mut(), n_alloc * 4, false).cast();
        d.rng_lo = host_alloc_in(ptr::null_mut(), n_alloc * 8, false).cast();
        d.rng_hi = host_alloc_in(ptr::null_mut(), n_alloc * 8, false).cast();
        d.rng_max = host_alloc_in(ptr::null_mut(), 2 * (rng_size as usize) * 8, false).cast();
    }
    d.rng_disjoint = true;
    for i in 0..(rng_size as usize) {
        let v = if i < ps.len() { ps[i].hi } else { i64::MIN };
        // SAFETY: `rng_max` has `2 * rng_size` entries.
        unsafe {
            *d.rng_max.add((rng_size as usize) + i) = v;
        }
    }
    for i in 0..ps.len() {
        // SAFETY: `rng_ord`, `rng_lo`, `rng_hi` have `nrng` entries.
        unsafe {
            *d.rng_ord.add(i) = ps[i].row;
            *d.rng_lo.add(i) = ps[i].lo;
            *d.rng_hi.add(i) = ps[i].hi;
        }
        d.rng_disjoint &= i + 1 == ps.len() || ps[i].hi < ps[i + 1].lo;
    }
    for i in (1..(rng_size as usize)).rev() {
        // SAFETY: `2 * i + 1 < 2 * rng_size`.
        unsafe {
            let l = *d.rng_max.add(2 * i);
            let r = *d.rng_max.add(2 * i + 1);
            *d.rng_max.add(i) = l.max(r);
        }
    }
}

unsafe fn key_index_room(d: &mut CSiftStarDim) {
    let mut cap = (u64::from(d.ht_cap) * 2).max(16);
    if !d.head.is_null() && u64::from(d.ht_cap) >= 2 * u64::from(d.nrows) {
        return;
    }
    while cap < 2 * u64::from(d.nrows) {
        cap *= 2;
    }
    // SAFETY: frees old `head` and allocates new zeroed `head`.
    unsafe {
        host_free_ptr(d.head.cast());
        d.head = ptr::null_mut();
        d.ht_cap = cap as u32;
        d.head = host_alloc_in(ptr::null_mut(), (d.ht_cap as usize) * 4, true).cast();
    }
    d.bytes = table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, d.ht_cap);
    d.peak_bytes = d.peak_bytes.max(d.bytes);
    let mask = d.ht_cap - 1;
    for i in 0..(d.nrows.saturating_sub(1)) {
        // SAFETY: `i < nrows - 1`.
        let mut slot = (unsafe { sift_star_row_hash(d, i) } as u32) & mask;
        // SAFETY: `slot < ht_cap`.
        while unsafe { *d.head.add(slot as usize) } != 0 {
            slot = (slot + 1) & mask;
        }
        // SAFETY: `slot < ht_cap`.
        unsafe {
            *d.head.add(slot as usize) = i + 1;
        }
    }
}

unsafe fn keep_new_key(d: &mut CSiftStarDim, arena_used: u64) {
    let i = d.nrows - 1;
    // SAFETY: ensures hash table room.
    unsafe { key_index_room(d) };
    let mask = d.ht_cap - 1;
    // SAFETY: `i < nrows`.
    let mut slot = (unsafe { sift_star_row_hash(d, i) } as u32) & mask;
    loop {
        // SAFETY: `slot < ht_cap`.
        let cur = unsafe { *d.head.add(slot as usize) };
        if cur == 0 {
            break;
        }
        // SAFETY: `cur - 1 < nrows`.
        if unsafe { star_rows_equal(d, cur - 1, i) } {
            d.nrows -= 1;
            d.arena_used = arena_used;
            d.bytes = table_bytes(&d.shape, d.cap, d.nrows, d.arena_cap, d.ht_cap);
            d.peak_bytes = d.peak_bytes.max(d.bytes);
            return;
        }
        slot = (slot + 1) & mask;
    }
    // SAFETY: `slot < ht_cap`.
    unsafe {
        *d.head.add(slot as usize) = i + 1;
    }
}

/// Adds distinct keys of `row` (ignoring payload) (`sift_star_dim_add_key`).
///
/// # Safety
/// `d_ptr` and `row_ptr` must be valid.
pub(crate) unsafe extern "C" fn sift_star_dim_add_key(
    d_ptr: *mut CSiftStarDim,
    row_ptr: *const CSiftStarRow,
) -> bool {
    // SAFETY: `d_ptr` and `row_ptr` are valid.
    let d = unsafe { &mut *d_ptr };
    // SAFETY: `row_ptr` is valid.
    let row = unsafe { &*row_ptr };
    let arena_used = d.arena_used;
    // SAFETY: `d` is valid dense dim when `d.dense`.
    let already_dense =
        d.dense && !row.key_null[0] && unsafe { star_dense_row(d, row.key_i[0]) } != 0;
    if already_dense {
        return true;
    }
    let mut keys = *row;
    for c in 0..(d.shape.npay as usize) {
        keys.pay_null[c] = true;
    }
    // SAFETY: `d` is valid.
    let added = unsafe { sift_star_dim_add(d, &keys) };
    if added && !d.dense {
        // SAFETY: `d` is in hash form.
        unsafe { keep_new_key(d, arena_used) };
    }
    added
}

/// Finishes building `d`'s hash or range index, handling pending PG interrupts via
/// `sift_host_check_interrupts` (which runs `CHECK_FOR_INTERRUPTS()` inside `SIFT_HOST_TRY`
/// so benign signals like `PROCSIG_PARALLEL_MESSAGE` are processed without aborting the loop).
///
/// # Safety
/// `d_ptr` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_star_dim_finish(
    d_ptr: *mut CSiftStarDim,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `d_ptr` is valid.
    let d = unsafe { &mut *d_ptr };
    if star_preserves_dim(d.shape.mode) {
        let mb = (d.nrows as usize).div_ceil(64) * 8;
        // SAFETY: allocates matched bitmap in `CurrentMemoryContext`.
        d.matched = unsafe { host_alloc_in(ptr::null_mut(), mb, true) }.cast();
    }
    if d.dense {
        // SAFETY: `d` is dense.
        unsafe { sift_star_dense_finish(d) };
        return SiftStatus::Ok;
    }
    if star_period(d.shape.mode) {
        // SAFETY: builds range index.
        unsafe { range_index(d) };
        d.unique_keys = false;
        d.finished = true;
        return SiftStatus::Ok;
    }
    if !d.head.is_null() {
        d.ndistinct = d.nrows;
        d.unique_keys = true;
        // SAFETY: builds exact key array if under budget.
        unsafe { sift_star_keep_exact(d) };
        d.finished = true;
        return SiftStatus::Ok;
    }
    let mut ht_cap = 16u32;
    while ht_cap < 2 * d.nrows {
        ht_cap *= 2;
    }
    d.ht_cap = ht_cap;
    // SAFETY: allocates `head` and `next`.
    unsafe {
        d.head = host_alloc_in(ptr::null_mut(), (ht_cap as usize) * 4, true).cast();
        d.next = host_alloc_in(ptr::null_mut(), (d.nrows as usize).max(1) * 4, true).cast();
    }
    let mask = ht_cap - 1;
    let mut inserted = 0u32;
    for i in (0..d.nrows).rev() {
        // SAFETY: reads volatile PG interrupt flag without throwing.
        if (i & 1023) == 0 && unsafe { sift_host_interrupt_pending() } {
            // SAFETY: `sift_host_check_interrupts` runs `CHECK_FOR_INTERRUPTS()` inside `SIFT_HOST_TRY`.
            crate::try_status!(unsafe { sift_host_check_interrupts(err) });
        }
        // SAFETY: `i < nrows`.
        if unsafe { star_row_null_key(d, i) } {
            continue;
        }
        inserted += 1;
        // SAFETY: `i < nrows`.
        let mut slot = (unsafe { sift_star_row_hash(d, i) } as u32) & mask;
        loop {
            // SAFETY: `slot < ht_cap`.
            let cur = unsafe { *d.head.add(slot as usize) };
            if cur == 0 {
                break;
            }
            // SAFETY: `cur - 1 < nrows`.
            if unsafe { star_rows_equal(d, cur - 1, i) } {
                break;
            }
            slot = (slot + 1) & mask;
        }
        // SAFETY: `slot < ht_cap` and `i < nrows`.
        unsafe {
            let cur = *d.head.add(slot as usize);
            if cur == 0 {
                d.ndistinct += 1;
            }
            *d.next.add(i as usize) = cur;
            *d.head.add(slot as usize) = i + 1;
        }
    }
    d.unique_keys = d.ndistinct == inserted;
    // SAFETY: `d` is valid.
    unsafe { sift_star_keep_exact(d) };
    d.finished = true;
    SiftStatus::Ok
}

/// Constructs a non-owning view of `table` with remapped payload columns (`sift_star_dim_view`).
///
/// # Safety
/// `view_ptr`, `table_ptr`, `sh_ptr`, and `pay_of` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_view(
    view_ptr: *mut CSiftStarDim,
    table_ptr: *const CSiftStarDim,
    sh_ptr: *const CSiftStarShape,
    pay_of: *const c_int,
) {
    // SAFETY: pointers are valid.
    let view = unsafe { &mut *view_ptr };
    // SAFETY: `table_ptr` is valid.
    let table = unsafe { &*table_ptr };
    // SAFETY: `sh_ptr` is valid.
    let sh = unsafe { &*sh_ptr };
    *view = *table;
    view.shape = *sh;
    let nkeys = sh.nkeys as usize;
    for c in 0..(sh.npay as usize) {
        // SAFETY: `pay_of` has `sh.npay` entries.
        let p = unsafe { *pay_of.add(c) } as usize;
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

/// Frees all host-allocated buffers of `d` (caller closes `d.lazy` first) and zeroes `d`.
///
/// # Safety
/// `d_ptr` must be valid.
pub(crate) unsafe fn sift_rs_star_dim_free_buffers(d_ptr: *mut CSiftStarDim) {
    // SAFETY: `d_ptr` is valid.
    let d = unsafe { &mut *d_ptr };
    // SAFETY: frees all host allocations owned by `d`.
    unsafe {
        for c in 0..ncols_of(&d.shape) {
            host_free_ptr(d.col[c].cast());
            host_free_ptr(d.null[c].cast());
            host_free_ptr(d.len[c].cast());
        }
        host_free_ptr(d.arena.cast());
        host_free_ptr(d.lo.cast());
        host_free_ptr(d.hi.cast());
        host_free_ptr(d.period_ok.cast());
        if !d.rng_ord.is_null() {
            host_free_ptr(d.rng_ord.cast());
            host_free_ptr(d.rng_lo.cast());
            host_free_ptr(d.rng_hi.cast());
            host_free_ptr(d.rng_max.cast());
        }
        host_free_ptr(d.head.cast());
        host_free_ptr(d.next.cast());
        host_free_ptr(d.exact.cast());
        host_free_ptr(d.matched.cast());
        sift_star_dense_free(d);
        ptr::write_bytes(d_ptr, 0, 1);
    }
}
