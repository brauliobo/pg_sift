//! Safe Rust execution engine for `src/col/f2/agg/two_preagg.c` and
//! `src/col/f2/agg/two_preagg_par.c` (`#![forbid(unsafe_code)]`).
//!
//! Drives batched cell emission, Cartesian lookup/period/spine expansion,
//! distinct-value folding, granule cube evaluation, and worker batch flushing
//! through the safe [`TwoFoldHost`] trait.

pub(crate) use crate::map_preagg::emit_cost::DIST_SRC_LIST;
use crate::two_preagg::par_reduce::{
    GroupDistAggsArgs, filter_bin_aggs, group_dist_aggs, scale_f64_acc, scale_i128_parts,
};

pub(crate) const VEC_LEN: u32 = sift_vec::VEC_LEN as u32;

pub use sift_abi::agg::{SAGG_C_F64, SAGG_COUNT_DISTINCT, SAGG_SUM};

pub(crate) const DIST_SRC_NONE: u8 = 0;
pub(crate) const DIST_SRC_ZONE_CONST: u8 = 2;

pub const SIFT_AGG_FSUM_COUNT_MASK: u64 = (1u64 << 48) - 1;

/// Pure 24-byte accumulator value matching C `AggAcc`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TwoAcc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
}

/// Agg-level descriptor needed to compute or scale cell accumulators in pure Rust.
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoAggDesc {
    pub src: u8,
    pub outer_kind: u32,
    pub arg_cls: u32,
    pub ecol: i32,
    pub meas: i32,
    pub fclause: i32,
    pub bin_mask: u8,
    pub rewrite_dist_id: bool,
}

/// Host callbacks provided by the C/FFI bridge for `two_preagg.c` / `two_preagg_par.c`.
pub trait TwoFoldHost {
    fn has_err(&self) -> bool;

    // ---- Batch lifecycle ----
    fn batch_reset(&mut self);
    fn emit_cells(&mut self, n: u32);
    fn emit_dist_batch(&mut self, aggs: &[i32], n: u32);
    fn clear_period_row(&mut self);

    // ---- Reduced group emission ----
    fn copy_reduced_group(&mut self, g: u32, n: u32);

    // ---- Cell matching & expansion ----
    /// Matches cell `c`: sets `first_out`, `cmatch_out`, and returns `true` if the cell survives.
    fn match_cell(&mut self, c: u32, cmatch_out: &mut u32) -> bool;
    /// Attempts cached spine probe; returns `Some(count)` if cache hit, `None` if uncached.
    fn spine_probe_cached(&mut self, c: u32) -> Option<u32>;
    /// Begins uncached spine probe for current cell/period/lookup state.
    fn spine_probe_begin(&mut self, c: u32);
    /// Advances uncached spine probe; returns `true` while a spine slot is active.
    fn spine_probe_next(&mut self) -> bool;
    /// Sets current period row index `p` (0..cmatch).
    fn set_period_idx(&mut self, p: u32);
    /// Advances lookup iterator for the current cell; returns `true` if another lookup combo exists.
    fn lookup_next(&mut self) -> bool;
    fn has_spine(&self) -> bool;
    fn spine_depends_expand(&self) -> bool;

    // ---- Cell push operations ----
    /// Writes dimensions + accumulator (with lookup scaling) for cell `c` at batch slot `n`
    /// using cached spine match `spine_idx` (`u32::MAX` for uncached/no spine).
    fn push_cell_row(&mut self, c: u32, spine_idx: u32, n: u32);
    /// Writes `take` distinct values starting at `val_off` for cell `c` at batch slot `n`.
    fn push_dist_chunk(&mut self, c: u32, spine_idx: u32, n: u32, val_off: u32, take: u32);

    // ---- Distinct-fold helpers ----
    fn dist_set_vtype(&mut self, vtype: u32);
    fn dist_zone_const(&mut self, agg_j: usize) -> Option<i64>;
    fn dist_prepare_list(&mut self, agg_j: usize) -> u32;
    /// Prepares single dim/zone value for cell `c`; returns `false` if cell is skipped.
    fn dist_prep_scalar_cell(
        &mut self,
        c: u32,
        mode: u8,
        d: i32,
        has_bin: bool,
        bin_mask: u8,
        zval: i64,
    ) -> bool;
    /// Prepares list values for `(cell c, dim d, bin b, cap)`; returns count of decoded values (0 = skip).
    fn dist_prep_list_cell(&mut self, c: u32, d: i32, bin: i32, is_str: bool, cap: u32) -> u32;
}

/// Emits worker-reduced groups in `VEC_LEN`-sized batches (`two_preagg_emit_reduced`).
pub fn run_emit_reduced<H: TwoFoldHost>(host: &mut H, ngroups: u32) {
    let mut n = 0u32;
    host.batch_reset();
    for g in 0..ngroups {
        if host.has_err() {
            return;
        }
        host.copy_reduced_group(g, n);
        n += 1;
        if n == VEC_LEN {
            host.emit_cells(n);
            if host.has_err() {
                return;
            }
            host.batch_reset();
            n = 0;
        }
    }
    if n > 0 && !host.has_err() {
        host.emit_cells(n);
    }
}

/// Expands one matched cell across period rows, lookup chains, and spine matches,
/// invoking `push_one(host, spine_idx, n) -> n`.
#[inline(always)]
fn expand_cell_matches<H: TwoFoldHost>(
    host: &mut H,
    has_spine: bool,
    spine_depends_expand: bool,
    c: u32,
    cmatch: u32,
    mut n: u32,
    mut push_one: impl FnMut(&mut H, u32, u32) -> u32,
) -> u32 {
    if !has_spine {
        for p in 0..cmatch {
            if host.has_err() {
                return n;
            }
            host.set_period_idx(p);
            loop {
                if host.has_err() {
                    return n;
                }
                n = push_one(host, u32::MAX, n);
                if host.has_err() || !host.lookup_next() {
                    break;
                }
            }
        }
        return n;
    }
    let pre_cached = if !spine_depends_expand {
        host.spine_probe_cached(c)
    } else {
        None
    };
    if let Some(0) = pre_cached {
        return n;
    }
    for p in 0..cmatch {
        if host.has_err() {
            return n;
        }
        host.set_period_idx(p);
        loop {
            if host.has_err() {
                return n;
            }
            if let Some(pre_n) = pre_cached {
                for m in 0..pre_n {
                    n = push_one(host, m, n);
                    if host.has_err() {
                        return n;
                    }
                }
            } else if let Some(mn) = host.spine_probe_cached(c) {
                for m in 0..mn {
                    n = push_one(host, m, n);
                    if host.has_err() {
                        return n;
                    }
                }
            } else {
                host.spine_probe_begin(c);
                while !host.has_err() && host.spine_probe_next() {
                    n = push_one(host, u32::MAX, n);
                }
            }
            if host.has_err() || !host.lookup_next() {
                break;
            }
        }
    }
    n
}

/// Folds all selected cells of a granule into `outer_group` (`two_preagg_fold_cells`).
pub fn run_fold_cells<H: TwoFoldHost>(host: &mut H, sel: &[u32], has_period: bool) {
    let mut n = 0u32;
    let has_spine = host.has_spine();
    let spine_depends_expand = has_spine && host.spine_depends_expand();
    host.batch_reset();
    for &c in sel {
        if host.has_err() {
            return;
        }
        let mut cmatch = 1u32;
        if !host.match_cell(c, &mut cmatch) {
            continue;
        }
        n = expand_cell_matches(
            host,
            has_spine,
            spine_depends_expand,
            c,
            cmatch,
            n,
            |h, sp_idx, mut cur_n| {
                h.push_cell_row(c, sp_idx, cur_n);
                if h.has_err() {
                    return cur_n;
                }
                cur_n += 1;
                if cur_n == VEC_LEN {
                    h.emit_cells(cur_n);
                    if h.has_err() {
                        return 0;
                    }
                    h.batch_reset();
                    cur_n = 0;
                }
                cur_n
            },
        );
    }
    if n > 0 && !host.has_err() {
        host.emit_cells(n);
    }
    if has_period {
        host.clear_period_row();
    }
}

fn push_dist_values<H: TwoFoldHost>(
    host: &mut H,
    c: u32,
    sp_idx: u32,
    aggs: &[i32],
    nv: u32,
    mut n: u32,
) -> u32 {
    let mut off = 0u32;
    let mut rem = nv;
    while rem > 0 && !host.has_err() {
        let take = rem.min(VEC_LEN - n);
        host.push_dist_chunk(c, sp_idx, n, off, take);
        if host.has_err() {
            return n;
        }
        off += take;
        rem -= take;
        n += take;
        if n == VEC_LEN {
            host.emit_dist_batch(aggs, n);
            if host.has_err() {
                return 0;
            }
            host.batch_reset();
            n = 0;
        }
    }
    n
}

/// Folds all `COUNT(DISTINCT)` aggregates of a granule (`two_preagg_fold_dist`).
pub fn run_fold_dist<H: TwoFoldHost>(
    host: &mut H,
    sel: &[u32],
    nbins: usize,
    bin_meas: u8,
    has_period: bool,
    dist_mode: &[u8],
    dist_idx: &[i32],
    dist_str: &[bool],
    vtypes: &[u32],
    has_bins: &[bool],
    bin_mask: &[u8],
) {
    let naggs = dist_mode.len();
    let has_spine = host.has_spine();
    let spine_depends_expand = has_spine && host.spine_depends_expand();
    let mut seen = vec![false; naggs];
    let mut grp_aggs = vec![0i32; naggs];
    let mut bin_aggs = vec![0i32; naggs];

    for j in 0..naggs {
        if host.has_err() {
            return;
        }
        let mode = dist_mode[j];
        if mode == DIST_SRC_NONE || seen[j] {
            continue;
        }
        let zval = if mode == DIST_SRC_ZONE_CONST {
            match host.dist_zone_const(j) {
                Some(v) => v,
                None => continue,
            }
        } else {
            0
        };
        let d = dist_idx[j];
        let is_str = dist_str[j];
        host.dist_set_vtype(vtypes[j]);
        let ngrp = group_dist_aggs(GroupDistAggsArgs {
            start: j,
            modes: dist_mode,
            dists: dist_idx,
            is_strs: dist_str,
            vtypes,
            has_bins,
            bin_masks: bin_mask,
            dist_src_list: DIST_SRC_LIST,
            seen: &mut seen,
            out: &mut grp_aggs,
        });
        if mode != DIST_SRC_LIST {
            host.batch_reset();
            let mut n = 0u32;
            for &c in sel {
                if host.has_err() {
                    return;
                }
                let mut cmatch = 1u32;
                if !host.match_cell(c, &mut cmatch) {
                    continue;
                }
                if !host.dist_prep_scalar_cell(c, mode, d, has_bins[j], bin_mask[j], zval) {
                    continue;
                }
                n = expand_cell_matches(
                    host,
                    has_spine,
                    spine_depends_expand,
                    c,
                    cmatch,
                    n,
                    |h, sp_idx, cur_n| push_dist_values(h, c, sp_idx, &grp_aggs[..ngrp], 1, cur_n),
                );
            }
            if n > 0 && !host.has_err() {
                host.emit_dist_batch(&grp_aggs[..ngrp], n);
            }
            continue;
        }
        let cap = host.dist_prepare_list(j);
        if host.has_err() {
            return;
        }
        for b in 0..nbins {
            let nbin = filter_bin_aggs(&grp_aggs[..ngrp], bin_mask, bin_meas, b, &mut bin_aggs);
            if nbin == 0 {
                continue;
            }
            host.batch_reset();
            let mut n = 0u32;
            for &c in sel {
                if host.has_err() {
                    return;
                }
                let mut cmatch = 1u32;
                if !host.match_cell(c, &mut cmatch) {
                    continue;
                }
                let nv = host.dist_prep_list_cell(c, d, b as i32, is_str, cap);
                if host.has_err() || nv == 0 {
                    continue;
                }
                n = expand_cell_matches(
                    host,
                    has_spine,
                    spine_depends_expand,
                    c,
                    cmatch,
                    n,
                    |h, sp_idx, cur_n| push_dist_values(h, c, sp_idx, &bin_aggs[..nbin], nv, cur_n),
                );
            }
            if n > 0 && !host.has_err() {
                host.emit_dist_batch(&bin_aggs[..nbin], n);
            }
        }
    }
    if has_period {
        host.clear_period_row();
    }
}

/// Scales a slice of `TwoAcc` accumulators by lookup multiplicity `mult` (`two_preagg_scale_accs`).
/// Returns `false` if a float sum overflowed.
pub fn scale_two_accs(
    descs: &[TwoAggDesc],
    accs: &mut [TwoAcc],
    exact_float: bool,
    mult: u64,
) -> bool {
    use crate::two_preagg::comp_exec::{
        STWO_AGG_ELEM_CNT_COL, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_ELEM_SUM, STWO_AGG_ELEM_SUM_AVG,
    };

    for (d, acc) in descs.iter().zip(accs.iter_mut()) {
        match d.src {
            STWO_AGG_ELEM_CNT_STAR | STWO_AGG_ELEM_CNT_COL => {
                acc.v0 = acc.v0.wrapping_mul(mult);
            }
            STWO_AGG_ELEM_SUM | STWO_AGG_ELEM_SUM_AVG => {
                if acc.n == 0 {
                    continue;
                }
                if d.arg_cls == SAGG_C_F64 {
                    let v0 = f64::from_bits(acc.v0);
                    let v1 = if exact_float {
                        0.0
                    } else {
                        f64::from_bits(acc.v1 as u64)
                    };
                    let Some((nv0, nv1)) = scale_f64_acc(v0, v1, exact_float, mult) else {
                        return false;
                    };
                    acc.v0 = nv0.to_bits();
                    if !exact_float {
                        acc.v1 = nv1.to_bits() as i64;
                    }
                } else {
                    let (lo, hi) = scale_i128_parts(acc.v0, acc.v1, mult);
                    acc.v0 = lo;
                    acc.v1 = hi;
                }
            }
            _ => {}
        }
    }
    true
}

/// Applies the `COUNT(DISTINCT id)` rewrite post-processing to a computed `TwoAcc`.
#[inline]
pub fn finalize_two_cell_acc(desc: &TwoAggDesc, zero_dist_id: bool, acc: &mut TwoAcc) {
    if desc.outer_kind == SAGG_COUNT_DISTINCT && desc.rewrite_dist_id {
        if zero_dist_id {
            acc.n = 0;
            acc.v0 = 0;
        } else {
            acc.v0 = acc.n as u64;
        }
    }
}
