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
pub fn fill_dense_sel_mask(n: u32, mask_out: &mut [u64]) {
    let words = (n as usize).div_ceil(64).min(mask_out.len());
    for (w, dst) in mask_out.iter_mut().take(words).enumerate() {
        let rem = n & 63;
        *dst = if w + 1 < words || rem == 0 {
            u64::MAX
        } else {
            (1u64 << rem) - 1
        };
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

#[derive(Debug)]
pub struct TwoPreaggGranBytesArgs {
    pub span: u64,
    pub ncells: u64,
    pub nacc: u64,
    pub nsets: u64,
    pub nvalues: u64,
    pub has_lookup: bool,
    pub lookup_entry_sz: u64,
    pub nmonth: u64,
    pub nkeys: u64,
    pub has_unshared_comp: bool,
    pub comp_mask: u32,
    pub nmatch: u64,
    pub acc_sz: u64,
    pub dist_set_sz: u64,
    pub fold_gran_sz: u64,
    pub key_val_sz: u64,
    pub init_block_sz: u64,
}
/// Computes `TwoPreaggBatch` memory charge for one granule (`two_preagg_par.c:two_preagg_batch_add`).
pub const fn two_preagg_gran_bytes(
    TwoPreaggGranBytesArgs {
        span,
        ncells,
        nacc,
        nsets,
        nvalues,
        has_lookup,
        lookup_entry_sz,
        nmonth,
        nkeys,
        has_unshared_comp,
        comp_mask,
        nmatch,
        acc_sz,
        dist_set_sz,
        fold_gran_sz,
        key_val_sz,
        init_block_sz,
    }: TwoPreaggGranBytesArgs,
) -> u64 {
    let mut bytes = span
        + ncells * 2
        + nacc * acc_sz
        + nsets * dist_set_sz
        + if nsets != 0 { nvalues * 8 } else { 0 }
        + fold_gran_sz
        + if has_lookup {
            ncells * lookup_entry_sz
        } else {
            0
        }
        + if nmonth != 0 {
            (nmonth + ncells) * 4
        } else {
            0
        }
        + if nkeys != 0 {
            nkeys * key_val_sz + ncells * 5
        } else {
            0
        };
    if has_unshared_comp {
        bytes += (comp_mask as u64 + 1) * 4;
    }
    bytes + nmatch * 4 + init_block_sz
}

/// Checks whether worker-side reduction key types and collations are supported
/// (`two_preagg_par.c:can_worker_reduce`).
pub fn can_worker_reduce_keys(
    key_types: &[u32],
    collids: &[u32],
    default_coll: u32,
    c_coll: u32,
) -> bool {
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

#[derive(Debug)]
pub struct GroupDistAggsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub start: usize,
    pub modes: &'a0 [u8],
    pub dists: &'a1 [i32],
    pub is_strs: &'a2 [bool],
    pub vtypes: &'a3 [u32],
    pub has_bins: &'a4 [bool],
    pub bin_masks: &'a5 [u8],
    pub dist_src_list: u8,
    pub seen: &'a6 mut [bool],
    pub out: &'a7 mut [i32],
}
/// Groups compatible distinct aggregates starting at `start` (`two_preagg.c:two_preagg_fold_dist`).
pub fn group_dist_aggs(
    GroupDistAggsArgs {
        start,
        modes,
        dists,
        is_strs,
        vtypes,
        has_bins,
        bin_masks,
        dist_src_list,
        seen,
        out,
    }: GroupDistAggsArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> usize {
    let n = modes
        .len()
        .min(dists.len())
        .min(is_strs.len())
        .min(vtypes.len())
        .min(has_bins.len())
        .min(bin_masks.len())
        .min(seen.len());
    if start >= n {
        return 0;
    }
    let mode = modes[start];
    let d = dists[start];
    let is_str = is_strs[start];
    let vtype = vtypes[start];
    let hb = has_bins[start];
    let bm = bin_masks[start];
    let mut ngrp = 0usize;
    for k in start..n {
        if modes[k] != mode || dists[k] != d || is_strs[k] != is_str || vtypes[k] != vtype {
            continue;
        }
        if mode != dist_src_list && (has_bins[k] != hb || (hb && bin_masks[k] != bm)) {
            continue;
        }
        seen[k] = true;
        if ngrp < out.len() {
            out[ngrp] = k as i32;
            ngrp += 1;
        }
    }
    ngrp
}

/// Filters `grp_aggs` matching bin `b` into `out` (`two_preagg.c:two_preagg_fold_dist`).
pub fn filter_bin_aggs(
    grp_aggs: &[i32],
    bin_masks: &[u8],
    cd_bin_meas: u8,
    b: usize,
    out: &mut [i32],
) -> usize {
    let mut nbin = 0usize;
    for &g in grp_aggs {
        let gu = g as usize;
        if (cd_bin_meas == 0 || (gu < bin_masks.len() && ((bin_masks[gu] >> b) & 1) != 0))
            && nbin < out.len()
        {
            out[nbin] = g;
            nbin += 1;
        }
    }
    nbin
}
