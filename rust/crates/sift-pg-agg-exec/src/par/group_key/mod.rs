use sift_abi::agg::{SAGG_AVG, SAGG_SUM, SIFT_STR_NULL};
use sift_abi::pg::FLOAT8OID;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
mod record;
use crate::abi::par::SIFT_PAR_GROUP_BY_KEY;
use crate::c::sift_host_limit_get;
use crate::consts::{
    SIFT_PAR_GROUP_KEY_WORDS, SIFT_PAR_GROUP_MAX_KEYS, SIFT_PAR_GROUP_MAX_SUM, SIFT_PAR_GROUP_TOPK_MAX,
};
use crate::group::compact_table::{CompactLayout, CompactTable};
use core::mem::{offset_of, size_of};
pub use record::*;
use sift_abi::acc::Acc;
use sift_abi::float::NanRule;
use sift_agg_vexpr::group::agg_nan_op_index;
use sift_ht::hash::{hash_lenpfx, hash1};
use sift_simd::agg::f8_cmp;
const ROWS_HALF_SLOT_MAX: u64 = 1u64 << 31;
use crate::consts::CMP_NO_ID;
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
pub fn float_sum_nan_rule(is_avg: bool) -> NanRule {
    crate::host::nan_rule(agg_nan_op_index(if is_avg { SAGG_AVG } else { SAGG_SUM }, FLOAT8OID))
}
/// The slots of the threads' tables, `None` when a group takes more words than a slot has.
pub fn pgk_layout(s: &CSiftParGroupSpec, rows_bound: u64) -> Option<CompactLayout> {
    let few_rows = rows_bound < ROWS_HALF_SLOT_MAX;
    let text_alone = s.nk == 1 && s.strs == 1 && s.nsum == 0 && few_rows;
    let key1_u32 = s.key1_u32 || (s.nk == 2 && is_str(s, 1));
    let max_words = 1 + SIFT_PAR_GROUP_KEY_WORDS + SIFT_PAR_GROUP_MAX_SUM as usize;
    CompactLayout::new(s.nk.into(), s.nsum.into(), text_alone, key1_u32 && few_rows, max_words)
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
/// The group in the slot `at`. Its texts point into the table.
pub fn pgk_slot_row(c: &CompactTable, spec: &CSiftParGroupSpec, at: usize, row: &mut CSiftParGroupRow) {
    *row = CSiftParGroupRow::new_zeroed();
    let (layout, slot, nk) = (&c.layout, c.slot(at), usize::from(spec.nk));
    if layout.strm {
        row.str_vals[0] = CSiftStrRef::of((at != c.null_group()).then(|| c.own_text(at)));
    } else {
        for (j, &word) in slot[..nk].iter().enumerate() {
            if is_str(spec, j) {
                let id = word as u32;
                row.str_vals[j] = CSiftStrRef::of((id != CMP_NO_ID).then(|| c.text(id)));
            } else {
                row.key[j] = if j + 1 == nk { word & layout.last_mask } else { word };
            }
        }
    }
    row.count = layout.count(slot);
    let nsum = usize::from(spec.nsum);
    row.sum[..nsum].copy_from_slice(&slot[layout.sum0..][..nsum]);
}
/// Adds a group to its slot. `h32` has the hashes of its texts when they are known. `false`: the memory is used up.
///
/// # Safety
/// The texts of `row` point to their bytes.
pub unsafe fn pgk_add<const RESERVED: bool>(
    t: &mut CompactTable,
    spec: &CSiftParGroupSpec,
    row: &CSiftParGroupRow,
    h32: Option<&[u32; SIFT_PAR_GROUP_MAX_KEYS]>,
) -> bool {
    let text = |j: usize| {
        let text = row.str_vals[j];
        (text.len != SIFT_STR_NULL).then(|| unsafe { opt_slice(text.p, text.len as usize) })
    };
    let hash = |j: usize, text: &[u8]| h32.map_or_else(|| cmp_h32(cmp_str_hash(text)), |h32| h32[j]);
    if !RESERVED && !(t.layout.strm && text(0).is_none()) && !t.reserve(1, u64::MAX) {
        return false;
    }
    if t.layout.strm {
        let at = if let Some(bytes) = text(0) {
            let Some(at) = t.find_text(hash(0, bytes), bytes) else { return false };
            at
        } else {
            t.null_group()
        };
        t.add_rows(at, row.count);
        return true;
    }
    let slot = {
        let word = |t: &mut CompactTable, j: usize| {
            if !is_str(spec, j) {
                Some(row.key[j])
            } else if let Some(bytes) = text(j) {
                t.intern(hash(j, bytes).into(), bytes).map(u64::from)
            } else {
                Some(CMP_NO_ID.into())
            }
        };
        let nk = usize::from(spec.nk);
        if RESERVED && nk == 1 {
            let Some(key) = word(t, 0) else { return false };
            t.count_word(key)
        } else {
            let mut key = [0u64; SIFT_PAR_GROUP_KEY_WORDS];
            for (j, dst) in key[..nk].iter_mut().enumerate() {
                let Some(value) = word(t, j) else { return false };
                *dst = value;
            }
            let at = t.find(t.layout.key_hash(&key[..nk]), &key[..nk]);
            t.add_rows(at, row.count);
            at
        }
    };
    let sum0 = t.layout.sum0;
    combine_sums(spec, &mut t.slot_mut(slot)[sum0..][..spec.nsum.into()], &row.sum);
    true
}
#[inline]
pub(super) fn merge_float(state: &mut [u64], input: [u64; 4], nan: NanRule) {
    let words = &mut state[..4].as_chunks_mut::<4>().0[0];
    let mut sum = Acc::from_words(*words);
    sum.fsum_merge(&Acc::from_words(input), nan);
    *words = sum.words();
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
            merge_float(&mut sums[m..], input[m..m + 4].as_chunks::<4>().0[0], nan);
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
};
