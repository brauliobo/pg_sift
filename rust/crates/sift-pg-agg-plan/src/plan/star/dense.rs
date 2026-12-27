//! Thin C-ABI FFI bridge for `src/agg/star/dense.h`, backed by
//! `#![forbid(unsafe_code)]` `sift_cost::star_dim_cost`.

use core::ffi::c_void;
use core::ptr;

use sift_cost::star::dim_cost::STAR_DENSE_KEY_MAX;
use sift_cost::star::dim_cost::star_arena_grown_calc;
use sift_cost::star::dim_cost::star_dense_bytes_calc;
use sift_cost::star::dim_cost::star_dense_cap_slots;
use sift_cost::star::dim_cost::star_dense_next_slot;
use sift_cost::star::dim_cost::star_dense_plan_reserve;
use sift_cost::star::dim_cost::star_payload_width;

use crate::c::sift_host_limit_get;

use crate::plan::abi::star::{
    CSiftStarRow, MAXIMUM_ALIGNOF, SIFT_STAR_MAX_PAY, SSC_STR, star_bitmap_bytes, star_dense_bits,
    star_dense_has, star_dense_row, star_pay_width, star_period,
};
use crate::plan::bridge::support::host_alloc_in;
use crate::plan::bridge::support::host_free_ptr;
use crate::plan::bridge::support::host_realloc_ptr;
use crate::plan::common::c_slice;
use crate::plan::consts::SSC_INT;
use crate::plan::star::push::sift_star_keep_exact;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};

#[inline]
pub fn dense_bytes_of(sh: &CSiftStarShape, cap: u64, arena_cap: u64) -> u64 {
    star_dense_bytes_calc(sh.npay as usize, &sh.pcls, &sh.pwidth, cap, arena_cap)
}

#[inline]
pub fn arena_grown_of(d: &CSiftStarDim, len: u64) -> u64 {
    star_arena_grown_calc(d.arena_used, d.arena_cap, len)
}

#[inline]
unsafe fn set_bit(m: *mut u64, s: u64, on: bool) {
    if on {
        // SAFETY: caller guarantees `m` covers bit `s`.
        unsafe { *m.add((s >> 6) as usize) |= 1u64 << (s & 63) };
    }
}

#[inline]
unsafe fn put_value(pay: *mut c_void, width: u32, s: u64, v: u64) {
    let idx = s as usize;
    // SAFETY: `pay` holds `width`-byte elements covering `idx`.
    unsafe {
        match width {
            1 => *pay.cast::<i8>().add(idx) = v as i8,
            2 => *pay.cast::<i16>().add(idx) = v as i16,
            4 => *pay.cast::<i32>().add(idx) = v as i32,
            _ => *pay.cast::<u64>().add(idx) = v,
        }
    }
}

#[inline]
unsafe fn extend_bitmap(bits: *mut u64, old_cap: u64, cap: u64) -> *mut u64 {
    let old = star_bitmap_bytes(old_cap) as usize;
    let new = star_bitmap_bytes(cap) as usize;
    // SAFETY: `bits` is a live host allocation; zero-fills newly added tail bytes.
    unsafe {
        let nb = host_realloc_ptr(bits.cast(), new).cast::<u64>();
        if new > old {
            ptr::write_bytes(nb.cast::<u8>().add(old), 0, new - old);
        }
        nb
    }
}

fn extend_grid(d: &mut CSiftStarDim, cap: u64) {
    let old_cap = u64::from(d.dcap);
    // SAFETY: `d.dhas`, `d.dpay`, `d.dnull`, `d.dlen` are live host allocations.
    unsafe {
        d.dhas = extend_bitmap(d.dhas, old_cap, cap);
        for c in 0..(d.shape.npay as usize) {
            let w = star_pay_width(&d.shape, c) as usize;
            d.dpay[c] = host_realloc_ptr(d.dpay[c], (cap as usize) * w);
            d.dnull[c] = extend_bitmap(d.dnull[c], old_cap, cap);
            if !d.dlen[c].is_null() {
                d.dlen[c] = host_realloc_ptr(d.dlen[c].cast(), (cap as usize) * 4).cast();
            }
        }
    }
    d.dcap = cap as u32;
}

fn regrid(d: &mut CSiftStarDim, base: i64, cap: u64) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sh = d.shape;
        let bbytes = star_bitmap_bytes(cap) as usize;
        let mut pay: [*mut c_void; SIFT_STAR_MAX_PAY] = [ptr::null_mut(); SIFT_STAR_MAX_PAY];
        let mut nul: [*mut u64; SIFT_STAR_MAX_PAY] = [ptr::null_mut(); SIFT_STAR_MAX_PAY];
        let mut len: [*mut u32; SIFT_STAR_MAX_PAY] = [ptr::null_mut(); SIFT_STAR_MAX_PAY];

        let has = {
            let h = host_alloc_in(ptr::null_mut(), bbytes, true).cast::<u64>();
            for c in 0..(sh.npay as usize) {
                let w = star_pay_width(&sh, c) as usize;
                pay[c] = host_alloc_in(ptr::null_mut(), (cap as usize) * w, false);
                nul[c] = host_alloc_in(ptr::null_mut(), bbytes, true).cast::<u64>();
                if sh.pcls[c] == SSC_STR {
                    len[c] = host_alloc_in(ptr::null_mut(), (cap as usize) * 4, false).cast();
                }
            }
            h
        };

        let old_dcap = u64::from(d.dcap);
        let old_words = old_dcap.div_ceil(64) as usize;
        let dhas_s = c_slice(d.dhas, old_words);
        let mut s = star_dense_next_slot(dhas_s, old_dcap, 0);
        while s < old_dcap {
            let t = (d.dbase.wrapping_add(s as i64).wrapping_sub(base)) as u64;

            set_bit(has, t, true);
            for c in 0..(sh.npay as usize) {
                let w = star_pay_width(&sh, c) as usize;
                ptr::copy_nonoverlapping(
                    d.dpay[c].cast::<u8>().add((s as usize) * w),
                    pay[c].cast::<u8>().add((t as usize) * w),
                    w,
                );
                let is_null = ((*d.dnull[c].add((s >> 6) as usize) >> (s & 63)) & 1) != 0;
                set_bit(nul[c], t, is_null);
                if !len[c].is_null() {
                    *len[c].add(t as usize) = *d.dlen[c].add(s as usize);
                }
            }

            s = star_dense_next_slot(dhas_s, old_dcap, s + 1);
        }
        let cur_b = dense_bytes_of(&sh, old_dcap, d.arena_cap);
        let new_b = dense_bytes_of(&sh, cap, 0);
        d.peak_bytes = d.peak_bytes.max(cur_b + new_b);
        sift_star_dense_free(d);
        d.dhas = has;
        let npay = sh.npay as usize;
        d.dpay[..npay].copy_from_slice(&pay[..npay]);
        d.dnull[..npay].copy_from_slice(&nul[..npay]);
        d.dlen[..npay].copy_from_slice(&len[..npay]);
        d.dbase = base;
        d.dcap = cap as u32;
    }
}

/// Returns the first occupied slot `>= s`, or `d.dcap` if none (`sift_star_dense_next`).
///
/// # Safety
/// `d_ptr` must be valid and `d.dhas` valid when `d.dcap > 0`.
pub unsafe extern "C" fn sift_star_dense_next(d_ptr: *const CSiftStarDim, s: u64) -> u64 {
    // SAFETY: `d_ptr` is valid and `d.dhas` covers `ceil(d.dcap / 64)` words.
    let (d, dhas_s) = unsafe {
        let d = &*d_ptr;
        (d, c_slice(d.dhas, u64::from(d.dcap).div_ceil(64) as usize))
    };
    star_dense_next_slot(dhas_s, u64::from(d.dcap), s)
}

fn widen_payload(d: &mut CSiftStarDim, shape: &CSiftStarShape) {
    for c in 0..(shape.npay as usize) {
        if shape.pwidth[c] != d.shape.pwidth[c] && d.dcap > 0 {
            let new_w = u32::from(shape.pwidth[c]);
            // SAFETY: reallocates `d.dpay[c]` and widens occupied slots in reverse order.
            unsafe {
                d.dpay[c] = host_realloc_ptr(d.dpay[c], (d.dcap as usize) * (new_w as usize));
                for s in (0..d.dcap).rev() {
                    if star_dense_has(d, u64::from(s)) {
                        let v = star_dense_bits(d, c, s);
                        put_value(d.dpay[c], new_w, u64::from(s), v);
                    }
                }
            }
        }
    }
    d.shape = *shape;
    if d.dcap > 0 {
        d.bytes = dense_bytes_of(&d.shape, u64::from(d.dcap), d.arena_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
    }
}

/// Reserves room in dense form for `row`, widening grid/payloads as needed; returns false if the
/// table must transition to hash form (`sift_star_dense_reserve`).
///
/// # Safety
/// `d_ptr` and `row_ptr` must be valid pointers.
pub unsafe extern "C" fn sift_star_dense_reserve(
    d_ptr: *mut CSiftStarDim,
    row_ptr: *const CSiftStarRow,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (d, row) = (&mut *d_ptr, &*row_ptr);
        let k = row.key_i[0];
        if row.key_null[0] || !(-STAR_DENSE_KEY_MAX..=STAR_DENSE_KEY_MAX).contains(&k) {
            return false;
        }
        if star_dense_row(d, k) != 0 {
            return false;
        }
        let mut shape = d.shape;
        let npay = shape.npay as usize;
        let mut strs = 0u64;
        for c in 0..npay {
            if shape.pcls[c] == SSC_INT && !row.pay_null[c] {
                shape.pwidth[c] = shape.pwidth[c].max(star_payload_width(row.pay_i[c]));
            } else if shape.pcls[c] == SSC_STR && !row.pay_null[c] {
                strs += u64::from(row.pay_len[c]) + MAXIMUM_ALIGNOF;
            }
        }
        let grown_arena = if strs == 0 {
            d.arena_cap
        } else {
            arena_grown_of(d, strs)
        };
        let slots =
            star_dense_cap_slots(npay, &shape.pcls, &shape.pwidth, shape.budget, grown_arena);
        let cap_lim =
            slots.min(sift_host_limit_get(c"lookup_dense_max".as_ptr(), slots as i64) as u64);
        let Some(plan) = star_dense_plan_reserve(
            shape.nkeys as usize,
            npay,
            &shape.kcls,
            &shape.pcls,
            &d.shape.pwidth,
            &shape.pwidth,
            star_period(shape.mode),
            shape.dense_span,
            shape.est_rows,
            shape.budget,
            d.dcap,
            d.dbase,
            d.nrows,
            d.hull_min,
            d.hull_max,
            d.arena_cap,
            grown_arena,
            strs,
            k,
            cap_lim,
        ) else {
            return false;
        };
        if plan.pay_grows {
            widen_payload(d, &shape);
        }
        if plan.need_widen {
            if d.dcap > 0 && plan.new_base == d.dbase {
                extend_grid(d, plan.new_cap);
            } else {
                regrid(d, plan.new_base, plan.new_cap);
            }
        }
        true
    }
}

/// Inserts `row` into its reserved dense slot (`sift_star_dense_put`).
///
/// # Safety
/// `d_ptr` and `row_ptr` must be valid, and `row.key_i[0]` must lie within `[d.dbase, d.dbase + d.dcap)`.
pub unsafe extern "C" fn sift_star_dense_put(
    d_ptr: *mut CSiftStarDim,
    row_ptr: *const CSiftStarRow,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (d, row) = (&mut *d_ptr, &*row_ptr);
        let sh = d.shape;
        let k = row.key_i[0];
        let s = (k - d.dbase) as u64;

        set_bit(d.dhas, s, true);
        for c in 0..(sh.npay as usize) {
            let isnull = row.pay_null[c];
            set_bit(d.dnull[c], s, isnull);
            put_value(
                d.dpay[c],
                star_pay_width(&sh, c),
                s,
                if isnull { 0 } else { row.pay_i[c] as u64 },
            );
            if sh.pcls[c] == SSC_STR {
                *d.dlen[c].add(s as usize) = if isnull { 0 } else { row.pay_len[c] };
            }
        }

        d.hull_min = d.hull_min.min(k);
        d.hull_max = d.hull_max.max(k);
        d.nrows += 1;
        d.bytes = dense_bytes_of(&sh, u64::from(d.dcap), d.arena_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
    }
}

/// Finalizes a dense table (`sift_star_dense_finish`).
///
/// # Safety
/// `d_ptr` must be valid.
pub unsafe extern "C" fn sift_star_dense_finish(d_ptr: *mut CSiftStarDim) {
    // SAFETY: `d_ptr` is valid.
    let d = unsafe { &mut *d_ptr };
    d.unique_keys = true;
    d.ndistinct = d.nrows;
    // SAFETY: `d` is valid.
    unsafe { sift_star_keep_exact(d) };
    d.finished = true;
}

/// Frees dense table buffers (`sift_star_dense_free`).
///
/// # Safety
/// `d_ptr` must be valid.
pub unsafe extern "C" fn sift_star_dense_free(d_ptr: *mut CSiftStarDim) {
    // SAFETY: `d_ptr` is valid; frees host allocations owned by `d`.
    unsafe {
        let d = &mut *d_ptr;
        host_free_ptr(d.dhas);
        d.dhas = ptr::null_mut();
        for c in 0..(d.shape.npay as usize) {
            host_free_ptr(d.dpay[c]);
            host_free_ptr(d.dnull[c]);
            host_free_ptr(d.dlen[c]);
            d.dpay[c] = ptr::null_mut();
            d.dnull[c] = ptr::null_mut();
            d.dlen[c] = ptr::null_mut();
        }
    }
}
