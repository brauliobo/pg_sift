//! Safe Rust worker reduction, key hashing/equality, accumulator scaling, and batch sizing
//! for `src/col/f2/agg/two_preagg_par.c` and `src/col/f2/agg/two_preagg.c`.

use sift_shred::sift_fmix64;

use crate::scan::sink_pull::{SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_STRVIEW};

pub const TWO_PAR_REDUCE_HT_CAP: usize = 1024;
pub const TWO_PAR_REDUCE_MAX_GROUPS: usize = 512;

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

/// Computes `TwoPreaggBatch` memory charge for one granule (`two_preagg_par.c:two_preagg_batch_add`).
#[allow(clippy::too_many_arguments)]
#[inline]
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

/// Combines one key hash component into the worker reduction hash (`two_preagg_par.c:reduce_key_hash`).
#[inline]
pub const fn reduce_hash_step(h: u64, v: u64, idx: usize) -> u64 {
    sift_fmix64(h ^ v).wrapping_add(idx as u64)
}

/// Probes open-addressing 1024-slot worker reduction table `ht` for `hash`, returning
/// `Ok(group_idx)` on hit or `Err(empty_slot)` on miss.
#[inline]
pub fn worker_ht_probe(
    ht: &[i32],
    hashes: &[u64],
    hash: u64,
    mut eq_group: impl FnMut(usize) -> bool,
) -> Result<usize, usize> {
    let mask = (ht.len() - 1) as u32;
    let mut at = (hash as u32) & mask;
    loop {
        let g = ht[at as usize];
        if g < 0 {
            return Err(at as usize);
        }
        let gu = g as usize;
        if hashes[gu] == hash && eq_group(gu) {
            return Ok(gu);
        }
        at = (at + 1) & mask;
    }
}

/// Groups compatible distinct aggregates starting at `start` (`two_preagg.c:two_preagg_fold_dist`).
#[allow(clippy::too_many_arguments)]
pub fn group_dist_aggs(
    start: usize,
    modes: &[u8],
    dists: &[i32],
    is_strs: &[bool],
    vtypes: &[u32],
    has_bins: &[bool],
    bin_masks: &[u8],
    dist_src_list: u8,
    seen: &mut [bool],
    out: &mut [i32],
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
