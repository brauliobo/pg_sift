//! Live C-ABI exports for `src/agg/par/group_key.h`, replacing `src/agg/par/group_key.c` (371 LOC).
//!
//! Pure worker-thread group key layout, slot/row conversion, record pack/parse, and comparison.

use sift_abi::agg::SIFT_STR_NULL;
mod record;

pub use record::*;

use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_ht::hash::{hash_lenpfx, hash1};
use sift_simd::agg::f8_cmp;
use sift_vec::float_ord::{NanFoldTable, NanOp};

use crate::c_host::sift_host_limit_get;
use crate::core_runtime::shm_par::CRadixOut;

use super::group_cmp::{CSiftCompact, cmp_intern_h, cmp_layout, cmp_reserve};

const SIFT_PAR_GROUP_MAX_KEYS: i32 = 32;
const SIFT_PAR_GROUP_KEY_WORDS: usize = 33;
const SIFT_PAR_GROUP_MAX_SUM: i32 = 64;
const SIFT_PAR_GROUP_TOPK_MAX: u16 = 1024;
const SIFT_PAR_GROUP_BY_KEY: u8 = 255;
const ROWS_HALF_SLOT_MAX: u64 = 1u64 << 31;
use crate::agg_core::exec::consts::CMP_NO_ID;
const SIFT_RADIX_LINE: u32 = 64;
const SIFT_RADIX_BITS: u32 = 6;

// `fsum` packed `AggAcc` constants (`src/agg/fsum.h`).
#[allow(unused_imports)]
use crate::abi::consts::FSUM_COUNT_MASK;
#[allow(unused_imports)]
use crate::abi::consts::FSUM_FLAG_SHIFT;
#[allow(unused_imports)]
use crate::abi::consts::FSUM_TOP_SHIFT;
const FSUM_FLAG_NAN: u64 = 1;
const FSUM_FLAG_MASK: u64 = 15u64 << FSUM_FLAG_SHIFT;

/// C-ABI mirror of `SiftStrRef` (`src/agg/par/group.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrRef {
    pub p: *const u8,
    pub len: u32,
}

/// C-ABI mirror of `SiftParGroupSpec` (`src/agg/par/group.h`, size 80).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupSpec {
    pub nk: u8,
    pub strs: u32,
    pub nsum: u8,
    pub float_sums: u64,
    pub avg_sums: u64,
    pub wide_sums: u64,
    pub min_i64: u64,
    pub max_i64: u64,
    pub min_f64: u64,
    pub max_f64: u64,
    pub key1_u32: bool,
    pub str_nulls_last: bool,
    pub has_knulls: bool,
    pub topk: u16,
    pub order: u8,
    pub desc: bool,
}

/// C-ABI mirror of `SiftParGroupRow` (`src/agg/par/group.h`, size 1296).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupRow {
    pub key: [u64; SIFT_PAR_GROUP_KEY_WORDS],
    pub str_vals: [CSiftStrRef; 32],
    pub count: u64,
    pub sum: [u64; 64],
}

/// C-ABI mirror of `SiftParGroupKey` (`src/agg/par/group_key.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupKey {
    pub word: *const u64,
    pub str_vals: *const CSiftStrRef,
}

unsafe extern "C" {
    static sift_nan_next: [u8; 4];
}

#[inline]
const fn pad8(len: u32) -> u32 {
    if len == SIFT_STR_NULL {
        0
    } else {
        (len + 7) & !7u32
    }
}

#[inline]
const fn is_str(sp: &CSiftParGroupSpec, j: usize) -> bool {
    j < 32 && ((sp.strs >> j) & 1) != 0
}

#[inline]
const fn minmax_mask(sp: &CSiftParGroupSpec) -> u64 {
    sp.min_i64 | sp.max_i64 | sp.min_f64 | sp.max_f64
}

#[inline]
const fn cmp_slot_words(need: i32) -> u32 {
    let v = if need < 2 { 2u32 } else { need as u32 };
    v.next_power_of_two()
}

#[inline]
const fn cmp_h32(h: u64) -> u32 {
    let lo = h as u32;
    if lo != 0 { lo } else { 1 }
}

#[inline]
unsafe fn cmp_str_hash(p: *const u8, len: u32) -> u64 {
    // SAFETY: caller guarantees `p` holds `len as usize` readable elements when non-null.
    let bytes = unsafe { crate::guard::opt_slice(p, len as usize) };
    hash1(hash_lenpfx(bytes))
}

#[inline]
unsafe fn cmp_key_hash_local(c: &CSiftCompact, k: *const u64) -> u64 {
    // SAFETY: `k` has `c.kw` readable words.
    unsafe { super::group_cmp::cmp_key_hash(c, k) }
}

#[inline]
unsafe fn cmp_count_of(c: &CSiftCompact, s: *const u64) -> u64 {
    // SAFETY: `s` has at least `c.cw + 1` readable words.
    (unsafe { *s.add(c.cw as usize) }) >> (c.cshift as u32)
}

#[inline]
unsafe fn cmp_find_local(c: &mut CSiftCompact, h: u64, key: *const u64) -> *mut u64 {
    let kw = c.kw as usize;
    let sw = c.sw as usize;
    let mut i = h & c.mask;
    loop {
        // SAFETY: `i < c.cap`.
        let s = unsafe { c.tab.add((i as usize) * sw) };
        // SAFETY: checks slot count.
        if unsafe { cmp_count_of(c, s) } == 0 {
            // SAFETY: writes `kw` key words into empty slot.
            unsafe { ptr::copy_nonoverlapping(key, s, kw) };
            c.count += 1;
            return s;
        }
        let mut w = 0usize;
        // SAFETY: compares key words `0..kw-1`.
        while w + 1 < kw && unsafe { *s.add(w) == *key.add(w) } {
            w += 1;
        }
        // SAFETY: compares final masked key word.
        if w + 1 == kw && (unsafe { *s.add(w) ^ *key.add(w) } & c.last_mask) == 0 {
            return s;
        }
        i = (i + 1) & c.mask;
    }
}

#[inline]
unsafe fn sstr_upsert_local(c: &mut CSiftCompact, h32: u32, p: *const u8, len: u32) -> *mut u64 {
    // SAFETY: caller guarantees `p` holds `len as usize` readable elements when non-null.
    let probe = unsafe { crate::guard::opt_slice(p, len as usize) };
    // SAFETY: delegates to shared `group_str::sstr_upsert`.
    unsafe { super::group_str::sstr_upsert(c, h32, probe) }
}

#[inline]
pub(crate) fn fsum_combine_words(d: &mut [u64; 4], s: &[u64; 4], is_avg: bool) {
    let d_n = d[0];
    let s_n = s[0];
    let d_top = (((d_n >> FSUM_TOP_SHIFT) & 0xff) as i32) - 1;
    let s_top = (((s_n >> FSUM_TOP_SHIFT) & 0xff) as i32) - 1;
    let d_fl = (d_n >> FSUM_FLAG_SHIFT) & 15;
    let s_fl = (s_n >> FSUM_FLAG_SHIFT) & 15;
    let count = (d_n & FSUM_COUNT_MASK).wrapping_add(s_n & FSUM_COUNT_MASK);
    let flags = (d_fl | s_fl) << FSUM_FLAG_SHIFT;

    if (s_fl & FSUM_FLAG_NAN) != 0 {
        let s_nan_raw = f64::from_bits(s[1]);
        let s_nan = if (s_n & FSUM_COUNT_MASK) == 1 {
            s_nan_raw
        } else {
            f64::from_bits(s[1] | 0x0008_0000_0000_0000)
        };
        let out_nan = if (d_fl & FSUM_FLAG_NAN) != 0 {
            let d_nan = if (d_n & FSUM_COUNT_MASK) == 1 {
                f64::from_bits(d[1])
            } else {
                f64::from_bits(d[1] | 0x0008_0000_0000_0000)
            };
            let op = NanOp::for_agg(is_avg, false);
            // SAFETY: reads process-global `sift_nan_next` initialized once at load.
            let next_mask = unsafe { sift_nan_next };
            let table = NanFoldTable { next_mask };
            table.fold(op, d_nan, s_nan)
        } else {
            s_nan_raw
        };
        d[1] = out_nan.to_bits();
        d[2] = 0;
        d[3] = 0;
        d[0] = (d[0] & !(0xffu64 << FSUM_TOP_SHIFT)) | flags;
    } else if (d_fl & FSUM_FLAG_NAN) == 0 && s_top >= 0 {
        let mut dc = [d[1] as i64, d[2] as i64, d[3] as i64];
        let mut sc = [s[1] as i64, s[2] as i64, s[3] as i64];
        let mut cur_top = d_top;
        if s_top > cur_top {
            let shift = s_top - cur_top;
            if cur_top >= 0 {
                if shift >= 3 {
                    dc = [0, 0, 0];
                } else if shift == 2 {
                    dc = [0, 0, dc[0]];
                } else if shift == 1 {
                    dc = [0, dc[0], dc[1]];
                }
            }
            cur_top = s_top;
            d[0] =
                (d[0] & !(0xffu64 << FSUM_TOP_SHIFT)) | (((cur_top + 1) as u64) << FSUM_TOP_SHIFT);
        }
        let diff = cur_top - s_top;
        if diff >= 3 {
            sc = [0, 0, 0];
        } else if diff == 2 {
            sc = [0, 0, sc[0]];
        } else if diff == 1 {
            sc = [0, sc[0], sc[1]];
        }
        for k in 0..3 {
            dc[k] = dc[k].wrapping_add(sc[k]);
        }
        d[1] = dc[0] as u64;
        d[2] = dc[1] as u64;
        d[3] = dc[2] as u64;
    }
    d[0] = (d[0] & !(FSUM_COUNT_MASK | FSUM_FLAG_MASK)) | count | flags;
}

/// Computes compact table layout for parallel group spec (`pgk_layout`).
///
/// # Safety
/// `proto` and `sp` must be valid pointers.
pub unsafe extern "C" fn pgk_layout(
    proto: *mut CSiftCompact,
    sp: *const CSiftParGroupSpec,
    rows_bound: u64,
) -> bool {
    // SAFETY: `sp` is valid.
    let s = unsafe { &*sp };
    let alone = s.nk == 1 && s.strs == 1 && s.nsum == 0 && rows_bound < ROWS_HALF_SLOT_MAX;
    let key1_u32 = s.key1_u32 || (s.nk == 2 && is_str(s, 1));
    // SAFETY: zeroes `proto` and sets layout inputs.
    unsafe {
        ptr::write_bytes(proto, 0, 1);
        (*proto).kw = c_int::from(s.nk);
        (*proto).strk = if alone { 0 } else { -1 };
        (*proto).nsum = c_int::from(s.nsum);
        cmp_layout(
            proto,
            key1_u32 && rows_bound < ROWS_HALF_SLOT_MAX,
            1 + (SIFT_PAR_GROUP_KEY_WORDS as c_int) + SIFT_PAR_GROUP_MAX_SUM,
        )
    }
}

/// Validates a `SiftParGroupSpec` (`sift_par_group_spec_holds`).
///
/// # Safety
/// `sp` must be a valid pointer.
pub(crate) unsafe extern "C" fn sift_par_group_spec_holds(sp: *const CSiftParGroupSpec) -> bool {
    // SAFETY: `sp` is valid.
    let s = unsafe { &*sp };
    let nkeys = i32::from(s.nk) - i32::from(s.has_knulls);
    let mm = minmax_mask(s);
    // SAFETY: queries optional limits.
    let max_keys = unsafe {
        sift_host_limit_get(
            c"par_group_keys".as_ptr(),
            i64::from(SIFT_PAR_GROUP_MAX_KEYS),
        )
    };
    // SAFETY: queries optional limits.
    let max_sums = unsafe {
        sift_host_limit_get(
            c"par_group_sums".as_ptr(),
            i64::from(SIFT_PAR_GROUP_MAX_SUM),
        )
    };
    nkeys >= 1
        && i64::from(nkeys) <= max_keys
        && (u64::from(s.strs) >> nkeys) == 0
        && i64::from(s.nsum) <= max_sums
        && (s.float_sums & s.wide_sums) == 0
        && ((s.float_sums | s.wide_sums) & mm) == 0
        && (s.min_i64 & s.max_i64) == 0
        && ((s.min_i64 | s.max_i64) & (s.min_f64 | s.max_f64)) == 0
        && (s.min_f64 & s.max_f64) == 0
        && s.topk <= SIFT_PAR_GROUP_TOPK_MAX
        && (s.order <= s.nsum || s.order == SIFT_PAR_GROUP_BY_KEY)
}

/// Extracts a `SiftParGroupRow` from a `SiftCompact` slot (`pgk_slot_row`).
///
/// # Safety
/// `c`, `sp`, `s`, and `r` must be valid pointers.
pub unsafe extern "C" fn pgk_slot_row(
    c: *const CSiftCompact,
    sp: *const CSiftParGroupSpec,
    s: *const u64,
    r: *mut CSiftParGroupRow,
) {
    // SAFETY: zeroes `r`.
    unsafe { ptr::write_bytes(r, 0, 1) };
    // SAFETY: `c` is valid.
    let t = unsafe { &*c };
    // SAFETY: `sp` is valid.
    let spec = unsafe { &*sp };
    // SAFETY: `r` is valid.
    let row = unsafe { &mut *r };
    if t.strm && ptr::eq(s, t.null_group.as_ptr()) {
        row.str_vals[0].len = SIFT_STR_NULL;
    } else if t.strm {
        // SAFETY: reads string offset and length from 2-word slot.
        unsafe {
            let off = (*s >> 32) as usize;
            let len = *s.add(1) as u32;
            row.str_vals[0] = CSiftStrRef {
                p: t.intern.arena.add(off).cast::<u8>(),
                len,
            };
        }
    } else {
        for j in 0..spec.nk as usize {
            // SAFETY: reads slot word `j`.
            let w = unsafe { *s.add(j) };
            if !is_str(spec, j) {
                row.key[j] = if j + 1 == spec.nk as usize {
                    w & t.last_mask
                } else {
                    w
                };
            } else if (w as u32) == CMP_NO_ID {
                row.str_vals[j].len = SIFT_STR_NULL;
            } else {
                // SAFETY: looks up interned string `(w as u32)`.
                unsafe {
                    let is = *t.intern.str_arr.add(w as u32 as usize);
                    row.str_vals[j] = CSiftStrRef {
                        p: t.intern.arena.add(is.off as usize).cast::<u8>(),
                        len: is.len,
                    };
                }
            }
        }
    }
    // SAFETY: reads slot count.
    row.count = unsafe { cmp_count_of(t, s) };
    let sum0 = t.sum0 as usize;
    for m in 0..spec.nsum as usize {
        // SAFETY: reads sum word `sum0 + m`.
        row.sum[m] = unsafe { *s.add(sum0 + m) };
    }
}

/// Folds `r` into `SiftCompact` `c` (`pgk_add`).
///
/// # Safety
/// `c`, `sp`, `r`, and optional `h32` must be valid pointers.
pub unsafe extern "C" fn pgk_add(
    c: *mut CSiftCompact,
    sp: *const CSiftParGroupSpec,
    r: *const CSiftParGroupRow,
    h32: *const u32,
) -> bool {
    // SAFETY: `c` is valid.
    let t = unsafe { &mut *c };
    // SAFETY: `sp` is valid.
    let spec = unsafe { &*sp };
    // SAFETY: `r` is valid.
    let row = unsafe { &*r };

    let slot = if t.strm && row.str_vals[0].len == SIFT_STR_NULL {
        t.null_group.as_mut_ptr()
    } else {
        // SAFETY: reserves space for 1 group.
        if !unsafe { cmp_reserve(t, 1, u64::MAX) } {
            return false;
        }
        if t.strm {
            let h = if !h32.is_null() {
                // SAFETY: `h32` covers key 0.
                unsafe { *h32 }
            } else {
                // SAFETY: hashes string key 0.
                cmp_h32(unsafe { cmp_str_hash(row.str_vals[0].p, row.str_vals[0].len) })
            };
            // SAFETY: upserts single-string slot.
            unsafe { sstr_upsert_local(t, h, row.str_vals[0].p, row.str_vals[0].len) }
        } else {
            let mut w = [0u64; SIFT_PAR_GROUP_KEY_WORDS];
            for (j, slot_w) in w.iter_mut().enumerate().take(spec.nk as usize) {
                if !is_str(spec, j) {
                    *slot_w = row.key[j];
                } else if row.str_vals[j].len == SIFT_STR_NULL {
                    *slot_w = u64::from(CMP_NO_ID);
                } else {
                    let h = if !h32.is_null() {
                        // SAFETY: `h32` covers key `j`.
                        u64::from(unsafe { *h32.add(j) })
                    } else {
                        // SAFETY: hashes string key `j`.
                        u64::from(cmp_h32(unsafe {
                            cmp_str_hash(row.str_vals[j].p, row.str_vals[j].len)
                        }))
                    };
                    // SAFETY: interns string key `j`.
                    let id = unsafe {
                        cmp_intern_h(t, h, row.str_vals[j].p.cast(), row.str_vals[j].len)
                    };
                    if id == CMP_NO_ID {
                        return false;
                    }
                    *slot_w = u64::from(id);
                }
            }
            // SAFETY: hashes and finds/inserts composite key.
            let kh = unsafe { cmp_key_hash_local(t, w.as_ptr()) };
            // SAFETY: finds or creates slot for `w`.
            unsafe { cmp_find_local(t, kh, w.as_ptr()) }
        }
    };
    if slot.is_null() {
        return false;
    }

    let cw = t.cw as usize;
    let cshift = t.cshift as u32;
    let sum0 = t.sum0 as usize;
    // SAFETY: updates count word in `slot`.
    unsafe { *slot.add(cw) = (*slot.add(cw)).wrapping_add(row.count << cshift) };

    if spec.float_sums == 0 && spec.wide_sums == 0 && minmax_mask(spec) == 0 {
        for m in 0..spec.nsum as usize {
            // SAFETY: adds integer sum word `m`.
            unsafe { *slot.add(sum0 + m) = (*slot.add(sum0 + m)).wrapping_add(row.sum[m]) };
        }
        return true;
    }

    let mut m = 0usize;
    while m < spec.nsum as usize {
        if ((spec.float_sums >> m) & 1) != 0 {
            let mut dst = [0u64; 4];
            let mut src = [0u64; 4];
            // SAFETY: reads 4-word `AggAcc` from `slot`.
            unsafe { ptr::copy_nonoverlapping(slot.add(sum0 + m), dst.as_mut_ptr(), 4) };
            src.copy_from_slice(&row.sum[m..m + 4]);
            fsum_combine_words(&mut dst, &src, ((spec.avg_sums >> m) & 1) != 0);
            // SAFETY: writes updated 4-word `AggAcc` back into `slot`.
            unsafe { ptr::copy_nonoverlapping(dst.as_ptr(), slot.add(sum0 + m), 4) };
            m += 4;
        } else if ((spec.wide_sums >> m) & 1) != 0 {
            // SAFETY: 128-bit sum combine.
            unsafe {
                let d_lo = *slot.add(sum0 + m);
                let (lo, carry) = d_lo.overflowing_add(row.sum[m]);
                *slot.add(sum0 + m) = lo;
                *slot.add(sum0 + m + 1) = (*slot.add(sum0 + m + 1))
                    .wrapping_add(row.sum[m + 1])
                    .wrapping_add(u64::from(carry));
            }
            m += 2;
        } else if (((spec.min_i64 | spec.max_i64) >> m) & 1) != 0 {
            if row.sum[m] != 0 {
                let is_min = ((spec.min_i64 >> m) & 1) != 0;
                let sv = row.sum[m + 1] as i64;
                // SAFETY: updates min/max i64 state.
                unsafe {
                    let cur_n = *slot.add(sum0 + m);
                    let dv = *slot.add(sum0 + m + 1) as i64;
                    if cur_n == 0 || if is_min { sv < dv } else { sv > dv } {
                        *slot.add(sum0 + m) = 1;
                        *slot.add(sum0 + m + 1) = sv as u64;
                    }
                }
            }
            m += 2;
        } else if (((spec.min_f64 | spec.max_f64) >> m) & 1) != 0 {
            if row.sum[m] != 0 {
                let is_min = ((spec.min_f64 >> m) & 1) != 0;
                let sv = f64::from_bits(row.sum[m + 1]);
                // SAFETY: updates min/max f64 state.
                unsafe {
                    let cur_n = *slot.add(sum0 + m);
                    let dv = f64::from_bits(*slot.add(sum0 + m + 1));
                    let c = f8_cmp(sv, dv);
                    if cur_n == 0 || if is_min { c < 0 } else { c > 0 } {
                        *slot.add(sum0 + m) = 1;
                        *slot.add(sum0 + m + 1) = row.sum[m + 1];
                    }
                }
            }
            m += 2;
        } else {
            // SAFETY: adds plain integer sum word `m`.
            unsafe { *slot.add(sum0 + m) = (*slot.add(sum0 + m)).wrapping_add(row.sum[m]) };
            m += 1;
        }
    }
    true
}

const _: () = {
    assert!(size_of::<CSiftStrRef>() == 16);
    assert!(size_of::<CSiftParGroupSpec>() == 80);
    assert!(offset_of!(CSiftParGroupSpec, nk) == 0);
    assert!(offset_of!(CSiftParGroupSpec, strs) == 4);
    assert!(offset_of!(CSiftParGroupSpec, nsum) == 8);
    assert!(offset_of!(CSiftParGroupSpec, float_sums) == 16);
    assert!(offset_of!(CSiftParGroupSpec, topk) == 76);
    assert!(size_of::<CSiftParGroupRow>() == 1296);
    assert!(offset_of!(CSiftParGroupRow, count) == 776);
    assert!(size_of::<CSiftParGroupKey>() == 16);
    assert!(offset_of!(CRadixOut, st) == 16);
    assert!(offset_of!(CRadixOut, fill) == 1552);
    assert!(offset_of!(CRadixOut, line) == 1664);
};
