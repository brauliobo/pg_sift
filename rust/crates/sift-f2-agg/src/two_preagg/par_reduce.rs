//! Safe Rust worker reduction, key hashing/equality, accumulator scaling, and batch sizing
//! for `src/col/f2/agg/two_preagg_par.c` and `src/col/f2/agg/two_preagg.c`.

use crate::scan::sink_pull::{SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_STRVIEW};

/// Binary search for `month` in ascending `months` (`two_preagg.c:month_in_plan`).
#[inline]
pub fn month_in_plan(months: &[i32], m: i32) -> bool {
    months.binary_search(&m).is_ok()
}

/// Initializes a dense active-row selection bitmap for `n` rows (`two_preagg.c:prep_batch_sel`).
#[inline]
pub fn fill_dense_sel_mask(n: u32, mask_dst: &mut [u64]) {
    let words = (n as usize).div_ceil(64).min(mask_dst.len());
    for (w, dst) in mask_dst.iter_mut().take(words).enumerate() {
        let rem = n & 63;
        *dst = if w + 1 < words || rem == 0 { u64::MAX } else { (1u64 << rem) - 1 };
    }
}

/// Scales a 128-bit integer sum `(lo, hi)` by `mult` (`two_preagg_par.c:two_preagg_scale_accs`).
#[inline]
pub const fn scale_i128_parts(lo: u64, hi: i64, mult: u64) -> (u64, i64) {
    let s = ((hi as i128) << 64) | (lo as u128 as i128);
    let p = s.wrapping_mul(mult as i128);
    (p as u64, (p >> 64) as i64)
}

/// Scales a compensated float64 accumulator `(v0, v1)` by `mult`, returning `None` on overflow.
#[inline]
pub fn scale_f64_acc(v0: f64, v1: f64, exact_float: bool, mult: u64) -> Option<(f64, f64)> {
    let m = mult as f64;
    let nv0 = v0 * m;
    if !nv0.is_finite() {
        return None;
    }
    let nv1 = if exact_float { v1 } else { v1 * m };
    Some((nv0, nv1))
}

/// Computes `TwoPreaggBatch` memory charge for one granule (`two_preagg_par.c:two_preagg_batch_add`).
pub const fn two_preagg_gran_bytes(
    span: u64,
    ncells: u64,
    nacc: u64,
    nsets: u64,
    nvalues: u64,
    has_lookup: bool,
    lookup_entry_sz: u64,
    nmonth: u64,
    nkeys: u64,
    has_unshared_comp: bool,
    comp_mask: u32,
    nmatch: u64,
    acc_sz: u64,
    dist_set_sz: u64,
    fold_gran_sz: u64,
    key_val_sz: u64,
    init_block_sz: u64,
) -> u64 {
    let mut bytes = span
        + ncells * 2
        + nacc * acc_sz
        + nsets * dist_set_sz
        + if nsets != 0 { nvalues * 8 } else { 0 }
        + fold_gran_sz
        + if has_lookup { ncells * lookup_entry_sz } else { 0 }
        + if nmonth != 0 { (nmonth + ncells) * 4 } else { 0 }
        + if nkeys != 0 { nkeys * key_val_sz + ncells * 5 } else { 0 };
    if has_unshared_comp {
        bytes += (comp_mask as u64 + 1) * 4;
    }
    bytes + nmatch * 4 + init_block_sz
}

/// Checks whether worker-side reduction key types and collations are supported
/// (`two_preagg_par.c:can_worker_reduce`).
pub fn can_worker_reduce_keys(key_types: &[u32], collids: &[u32], default_coll: u32, c_coll: u32) -> bool {
    for (&t, &coll) in key_types.iter().zip(collids.iter()) {
        if t != SVEC_I32 && t != SVEC_I64 && t != SVEC_BOOL && t != SVEC_STRVIEW {
            return false;
        }
        if t == SVEC_STRVIEW && coll != 0 && coll != default_coll && coll != c_coll {
            return false;
        }
    }
    true
}
