use sift_abi::agg::{SAGG_AVG, SAGG_SUM, SIFT_STR_NULL};
use sift_abi::pg::FLOAT8OID;
use sift_pg_base::guard::opt_slice;
mod record;
use crate::abi::par::SIFT_PAR_GROUP_BY_KEY;
use crate::c::sift_host_limit_get;
use crate::consts::{
    SIFT_PAR_GROUP_KEY_WORDS, SIFT_PAR_GROUP_MAX_KEYS, SIFT_PAR_GROUP_MAX_SUM, SIFT_PAR_GROUP_TOPK_MAX,
};
use crate::group::cmp::{CSiftCompact, cmp_intern_h, cmp_layout, cmp_reserve};
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use core::ptr;
pub use record::*;
use sift_abi::acc::Acc;
use sift_abi::float::NanRule;
use sift_agg_vexpr::group::agg_nan_op_index;
use sift_ht::hash::{hash_lenpfx, hash1};
use sift_pg_core::sys::runtime::shm_par::CRadixOut;
use sift_simd::agg::f8_cmp;
const ROWS_HALF_SLOT_MAX: u64 = 1u64 << 31;
use crate::consts::{CMP_NO_ID, SIFT_RADIX_BITS, SIFT_RADIX_LINE};
pub use crate::par::derive::CSiftStrRef;
/// C-ABI mirror of `SiftParGroupSpec` (`src/agg/par/ffi.h`, size 80).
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
/// C-ABI mirror of `SiftParGroupRow` (`src/agg/par/ffi.h`, size 1296).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupRow {
    pub key: [u64; SIFT_PAR_GROUP_KEY_WORDS],
    pub str_vals: [CSiftStrRef; 32],
    pub count: u64,
    pub sum: [u64; 64],
}
sift_pg_base::from_zeros!(CSiftParGroupRow);
/// C-ABI mirror of `SiftParGroupKey` (`src/agg/par/group_key.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupKey {
    pub word: *const u64,
    pub str_vals: *const CSiftStrRef,
}
#[inline]
const fn pad8(len: u32) -> u32 {
    if len == SIFT_STR_NULL { 0 } else { (len + 7) & !7u32 }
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
fn cmp_str_hash(p: &[u8]) -> u64 {
    let bytes = p;
    hash1(hash_lenpfx(bytes))
}
use crate::group::cmp::cmp_key_hash as cmp_key_hash_local;
use crate::group::compact::{cmp_count, cmp_find};
use crate::group::str_keys::sstr_upsert;
pub fn float_sum_nan_rule(is_avg: bool) -> NanRule {
    crate::host::nan_rule(agg_nan_op_index(if is_avg { SAGG_AVG } else { SAGG_SUM }, FLOAT8OID))
}
pub unsafe fn pgk_layout(proto: *mut CSiftCompact, s: &CSiftParGroupSpec, rows_bound: u64) -> bool {
    unsafe {
        let alone = s.nk == 1 && s.strs == 1 && s.nsum == 0 && rows_bound < ROWS_HALF_SLOT_MAX;
        let key1_u32 = s.key1_u32 || (s.nk == 2 && is_str(s, 1));
        sift_pg_base::guard::opt_slice_mut(proto.cast::<u8>(), size_of::<CSiftCompact>()).fill(0);
        let proto = &mut *proto;
        proto.kw = c_int::from(s.nk);
        proto.strk = if alone { 0 } else { -1 };
        proto.nsum = c_int::from(s.nsum);
        cmp_layout(
            &mut *proto,
            key1_u32 && rows_bound < ROWS_HALF_SLOT_MAX,
            1 + (SIFT_PAR_GROUP_KEY_WORDS as i32) + SIFT_PAR_GROUP_MAX_SUM,
        )
    }
}
pub unsafe fn sift_par_group_spec_holds(sp: *const CSiftParGroupSpec) -> bool {
    unsafe {
        let s = &*sp;
        let nkeys = i32::from(s.nk) - i32::from(s.has_knulls);
        let mm = minmax_mask(s);
        let max_keys = sift_host_limit_get(c"par_group_keys".as_ptr(), SIFT_PAR_GROUP_MAX_KEYS as i64);
        let max_sums = sift_host_limit_get(c"par_group_sums".as_ptr(), i64::from(SIFT_PAR_GROUP_MAX_SUM));
        nkeys >= 1
            && i64::from(nkeys) <= max_keys
            && (u64::from(s.strs) >> nkeys) == 0
            && i64::from(s.nsum) <= max_sums
            && (s.float_sums & s.wide_sums) == 0
            && ((s.float_sums | s.wide_sums) & mm) == 0
            && (s.min_i64 & s.max_i64) == 0
            && ((s.min_i64 | s.max_i64) & (s.min_f64 | s.max_f64)) == 0
            && (s.min_f64 & s.max_f64) == 0
            && s.topk <= SIFT_PAR_GROUP_TOPK_MAX as u16
            && (s.order <= s.nsum || s.order == SIFT_PAR_GROUP_BY_KEY)
    }
}
pub unsafe fn pgk_slot_row(c: &CSiftCompact, sp: &CSiftParGroupSpec, s: *const u64, r: *mut CSiftParGroupRow) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(r.cast::<u8>(), size_of::<CSiftParGroupRow>()).fill(0);
        let (t, spec, row) = (c, sp, &mut *r);
        if t.strm && ptr::eq(s, t.null_group.as_ptr()) {
            row.str_vals[0].len = SIFT_STR_NULL;
        } else if t.strm {
            {
                let off = (*s >> 32) as usize;
                let len = *s.add(1) as u32;
                row.str_vals[0] = CSiftStrRef { p: t.intern.arena.add(off).cast::<u8>(), len };
            }
        } else {
            for (j, &w) in opt_slice(s, spec.nk as usize).iter().enumerate() {
                if !is_str(spec, j) {
                    row.key[j] = if j + 1 == spec.nk as usize { w & t.last_mask } else { w };
                } else if (w as u32) == CMP_NO_ID {
                    row.str_vals[j].len = SIFT_STR_NULL;
                } else {
                    {
                        let is = *t.intern.str_arr.add(w as u32 as usize);
                        row.str_vals[j] =
                            CSiftStrRef { p: t.intern.arena.add(is.off as usize).cast::<u8>(), len: is.len };
                    }
                }
            }
        }
        row.count = cmp_count(t, s);
        let sum0 = t.sum0 as usize;
        let nsum = spec.nsum as usize;
        row.sum[..nsum].copy_from_slice(opt_slice(s.add(sum0), nsum));
    }
}
pub unsafe fn pgk_add(c: *mut CSiftCompact, sp: &CSiftParGroupSpec, r: &CSiftParGroupRow, h32: *const u32) -> bool {
    unsafe {
        let (t, spec, row) = (&mut *c, sp, r);
        let slot = if t.strm && row.str_vals[0].len == SIFT_STR_NULL {
            t.null_group.as_mut_ptr()
        } else {
            if !cmp_reserve(&mut *t, 1, u64::MAX) {
                return false;
            }
            if t.strm {
                let h = if !h32.is_null() {
                    *h32
                } else {
                    cmp_h32(cmp_str_hash(opt_slice(row.str_vals[0].p, row.str_vals[0].len as usize)))
                };
                sstr_upsert(t, h, opt_slice(row.str_vals[0].p, row.str_vals[0].len as usize))
            } else {
                let mut w = [0u64; SIFT_PAR_GROUP_KEY_WORDS];
                for (j, slot_w) in w.iter_mut().enumerate().take(spec.nk as usize) {
                    if !is_str(spec, j) {
                        *slot_w = row.key[j];
                    } else if row.str_vals[j].len == SIFT_STR_NULL {
                        *slot_w = u64::from(CMP_NO_ID);
                    } else {
                        let h = if !h32.is_null() {
                            u64::from(*h32.add(j))
                        } else {
                            u64::from(cmp_h32(cmp_str_hash(opt_slice(row.str_vals[j].p, row.str_vals[j].len as usize))))
                        };
                        let id = cmp_intern_h(t, h, row.str_vals[j].p.cast(), row.str_vals[j].len);
                        if id == CMP_NO_ID {
                            return false;
                        }
                        *slot_w = u64::from(id);
                    }
                }
                let kh = cmp_key_hash_local(t, w.as_ptr());
                cmp_find(t, kh, w.as_ptr())
            }
        };
        if slot.is_null() {
            return false;
        }
        let (cw, cshift, sum0) = (t.cw as usize, t.cshift as u32, t.sum0 as usize);
        let count = &mut *slot.add(cw);
        *count = count.wrapping_add(row.count << cshift);
        let sums = crate::guard::opt_slice_mut(slot.add(sum0), spec.nsum as usize);
        combine_sums(spec, sums, &row.sum);
        true
    }
}
pub(super) fn combine_sums(spec: &CSiftParGroupSpec, sums: &mut [u64], input: &[u64]) {
    if spec.float_sums == 0 && spec.wide_sums == 0 && minmax_mask(spec) == 0 {
        for m in 0..sums.len() {
            sums[m] = sums[m].wrapping_add(input[m]);
        }
        return;
    }
    let mut m = 0usize;
    loop {
        if m >= sums.len() {
            break;
        }
        if ((spec.float_sums >> m) & 1) != 0 {
            let nan = float_sum_nan_rule((spec.avg_sums >> m) & 1 != 0);
            let words = |of: &[u64]| Acc::from_words([of[m], of[m + 1], of[m + 2], of[m + 3]]);
            let mut sum = words(sums);
            sum.fsum_merge(&words(input), nan);
            sums[m..m + 4].copy_from_slice(&sum.words());
            m += 4;
        } else if ((spec.wide_sums >> m) & 1) != 0 {
            {
                let d_lo = sums[m];
                let (lo, carry) = d_lo.overflowing_add(input[m]);
                sums[m] = lo;
                sums[m + 1] = sums[m + 1].wrapping_add(input[m + 1]).wrapping_add(u64::from(carry));
            }
            m += 2;
        } else if (((spec.min_i64 | spec.max_i64) >> m) & 1) != 0 {
            if input[m] != 0 {
                let is_min = ((spec.min_i64 >> m) & 1) != 0;
                let sv = input[m + 1] as i64;
                {
                    let cur_n = sums[m];
                    let dv = sums[m + 1] as i64;
                    if cur_n == 0 || if is_min { sv < dv } else { sv > dv } {
                        sums[m] = 1;
                        sums[m + 1] = sv as u64;
                    }
                }
            }
            m += 2;
        } else if (((spec.min_f64 | spec.max_f64) >> m) & 1) != 0 {
            if input[m] != 0 {
                let is_min = ((spec.min_f64 >> m) & 1) != 0;
                let sv = f64::from_bits(input[m + 1]);
                {
                    let cur_n = sums[m];
                    let dv = f64::from_bits(sums[m + 1]);
                    let c = f8_cmp(sv, dv);
                    if cur_n == 0 || if is_min { c < 0 } else { c > 0 } {
                        sums[m] = 1;
                        sums[m + 1] = input[m + 1];
                    }
                }
            }
            m += 2;
        } else {
            sums[m] = sums[m].wrapping_add(input[m]);
            m += 1;
        }
    }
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
