//! Sort-tie clustering & space-filling ordering helpers (`src/col/f2/rowbuf/cluster.c`,
//! `src/col/f2/cluster.c`, `src/col/f2/order.c`).
//!
//! Within runs of rows that tie on their sort key columns (or all rows for an unkeyed
//! part), groups rows by low-cardinality columns in snake order or by 2D/3D Morton
//! space-filling order to improve compression and zone-map pruning.

use core::cmp::Ordering;
use std::collections::HashMap;

use sift_granule::{ColKind, CompressTier, GRANULE_ROWS};

use crate::rowbuf::{ColValues, PartSpec, RowBuf};

/// Trial gate for streaming granule clustering (`SiftClusterGate`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ClusterGate {
    pub probes: u32,
    pub since: u32,
    pub moved: bool,
}

/// Interleaves two 32-bit coordinates into a 64-bit 2D Morton (Z-order) code.
#[inline]
pub fn morton2d(x: u32, y: u32) -> u64 {
    part1by1(u64::from(x)) | (part1by1(u64::from(y)) << 1)
}

/// Interleaves three 21-bit coordinates into a 63-bit 3D Morton (Z-order) code.
#[inline]
pub fn morton3d(x: u32, y: u32, z: u32) -> u64 {
    part1by2(u64::from(x & 0x1F_FFFF))
        | (part1by2(u64::from(y & 0x1F_FFFF)) << 1)
        | (part1by2(u64::from(z & 0x1F_FFFF)) << 2)
}

#[inline]
fn part1by1(mut n: u64) -> u64 {
    n &= 0x0000_0000_FFFF_FFFF;
    n = (n | (n << 16)) & 0x0000_FFFF_0000_FFFF;
    n = (n | (n << 8)) & 0x00FF_00FF_00FF_00FF;
    n = (n | (n << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    n = (n | (n << 2)) & 0x3333_3333_3333_3333;
    (n | (n << 1)) & 0x5555_5555_5555_5555
}

#[inline]
fn part1by2(mut n: u64) -> u64 {
    n &= 0x001F_FFFF;
    n = (n | (n << 32)) & 0x001F_0000_0000_FFFF;
    n = (n | (n << 16)) & 0x001F_0000_FF00_00FF;
    n = (n | (n << 8)) & 0x100F_00F0_0F00_F00F;
    n = (n | (n << 4)) & 0x10C3_0C30_C30C_30C3;
    (n | (n << 2)) & 0x1249_2492_4924_9249
}

/// Computes a 2D Hilbert curve index for coordinates `(x, y)` in `[0, 1 << order)`.
pub fn hilbert2d(mut x: u32, mut y: u32, order: u32) -> u64 {
    let n = 1u32 << order.min(16);
    let mut d = 0u64;
    let mut s = n >> 1;
    while s > 0 {
        let rx = u32::from((x & s) != 0);
        let ry = u32::from((y & s) != 0);
        d += u64::from(s) * u64::from(s) * u64::from((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x = n - 1 - x;
                y = n - 1 - y;
            }
            core::mem::swap(&mut x, &mut y);
        }
        s >>= 1;
    }
    d
}

/// Checks if two rows tie on all sort columns of `spec`.
fn rows_tie_on_sort_cols(rb: &RowBuf, spec: &PartSpec, r1: usize, r2: usize) -> bool {
    for &col_u16 in &spec.sort_cols {
        let c = usize::from(col_u16);
        let n1 = rb.cols[c].isnull[r1];
        let n2 = rb.cols[c].isnull[r2];
        if n1 != n2 {
            return false;
        }
        if !n1 && rb.cmp_val(c, r1, r2) != Ordering::Equal {
            return false;
        }
    }
    true
}

/// Picks up to 3 non-sort, non-child columns with low distinct cardinality (`2..=256`).
fn pick_snake_cols(rb: &RowBuf, spec: &PartSpec) -> Vec<usize> {
    let sample_n = rb.len().min(GRANULE_ROWS);
    let mut cands: Vec<(usize, usize)> = Vec::new();
    for c in 0..rb.ncols() {
        if rb.is_child(c) || spec.sort_cols.contains(&(c as u16)) {
            continue;
        }
        let mut seen: HashMap<u64, ()> = HashMap::new();
        let mut too_many = false;
        for r in 0..sample_n {
            let h = cell_order_hash(rb, c, r);
            seen.insert(h, ());
            if seen.len() > 256 {
                too_many = true;
                break;
            }
        }
        if !too_many && seen.len() >= 2 {
            cands.push((seen.len(), c));
        }
    }
    cands.sort_unstable();
    cands.into_iter().take(3).map(|(_, c)| c).collect()
}

fn cell_order_hash(rb: &RowBuf, c: usize, r: usize) -> u64 {
    if rb.cols[c].isnull[r] {
        return 0;
    }
    match &rb.cols[c].values {
        ColValues::Int(v) => v[r] as u64,
        ColValues::F8(v) => v[r].to_bits(),
        ColValues::Str(v) => sift_sketches::sbbf::hash_bytes(&v[r]),
    }
}

/// Estimates run transitions in `[0..n)` under permutation `perm` on `cols`.
fn score_transitions(rb: &RowBuf, perm: &[usize], cols: &[usize]) -> usize {
    if perm.len() <= 1 {
        return 0;
    }
    let mut transitions = 0usize;
    for i in 1..perm.len() {
        let a = perm[i - 1];
        let b = perm[i];
        for &c in cols {
            if rb.cols[c].isnull[a] != rb.cols[c].isnull[b]
                || (!rb.cols[c].isnull[a] && rb.cmp_val(c, a, b) != Ordering::Equal)
            {
                transitions += 1;
            }
        }
    }
    transitions
}

fn build_tie_runs(rb: &RowBuf, spec: &PartSpec) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let n = rb.len();
    if n == 0 {
        return runs;
    }
    if spec.sort_cols.is_empty() {
        runs.push((0, n));
        return runs;
    }
    let mut start = 0usize;
    for r in 1..n {
        if !rows_tie_on_sort_cols(rb, spec, start, r) {
            runs.push((start, r));
            start = r;
        }
    }
    runs.push((start, n));
    runs
}

fn quantize_col(rb: &RowBuf, c: usize, range: (usize, usize)) -> Vec<u32> {
    let (lo, hi) = range;
    let mut out = vec![0u32; hi - lo];
    if rb.kinds[c] != ColKind::Int {
        return out;
    }
    let ColValues::Int(ref vals) = rb.cols[c].values else {
        return out;
    };
    let mut vmin = i64::MAX;
    let mut vmax = i64::MIN;
    for (r, &v) in vals.iter().enumerate().take(hi).skip(lo) {
        if !rb.cols[c].isnull[r] {
            vmin = vmin.min(v);
            vmax = vmax.max(v);
        }
    }
    if vmin >= vmax {
        return out;
    }
    let span = (vmax as i128 - vmin as i128).max(1);
    for (idx, r) in (lo..hi).enumerate() {
        if rb.cols[c].isnull[r] {
            out[idx] = u32::MAX;
        } else {
            let scaled = ((vals[r] as i128 - vmin as i128) * 65_535) / span;
            out[idx] = scaled as u32;
        }
    }
    out
}

/// Clusters rows within sort-key tie runs (`sift_rowbuf_cluster`).
///
/// Only runs on `WarmL1` / `ColdL2` tiers and keeps the reordered layout only when
/// it strictly reduces column value transitions.
pub fn cluster_rows(rb: &mut RowBuf, spec: &PartSpec, tier: CompressTier) -> bool {
    if !tier.is_cold() || rb.len() < 16 {
        return false;
    }
    let snake_cols = pick_snake_cols(rb, spec);
    let runs = build_tie_runs(rb, spec);
    let mut perm: Vec<usize> = (0..rb.len()).collect();

    if !snake_cols.is_empty() {
        for &(lo, hi) in &runs {
            if hi - lo < 4 {
                continue;
            }
            let slice = &mut perm[lo..hi];
            slice.sort_by(|&a, &b| {
                for &c in &snake_cols {
                    let ord = match (rb.cols[c].isnull[a], rb.cols[c].isnull[b]) {
                        (true, true) => Ordering::Equal,
                        (true, false) => Ordering::Greater,
                        (false, true) => Ordering::Less,
                        (false, false) => rb.cmp_val(c, a, b),
                    };
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                rb.tid[a].cmp(&rb.tid[b])
            });
        }
        let before: Vec<usize> = (0..rb.len()).collect();
        let t_before = score_transitions(rb, &before, &snake_cols);
        let t_after = score_transitions(rb, &perm, &snake_cols);
        if t_after < t_before && perm != before {
            rb.permute(&perm);
            return true;
        }
        return false;
    }

    // Fallback for unkeyed parts: 2D Morton curve over first two integer columns.
    let int_cols: Vec<usize> = (0..rb.ncols())
        .filter(|&c| {
            !rb.is_child(c) && rb.kinds[c] == ColKind::Int && !spec.sort_cols.contains(&(c as u16))
        })
        .take(2)
        .collect();
    if int_cols.len() < 2 {
        return false;
    }
    for &(lo, hi) in &runs {
        if hi - lo < 4 {
            continue;
        }
        let qx = quantize_col(rb, int_cols[0], (lo, hi));
        let qy = quantize_col(rb, int_cols[1], (lo, hi));
        let mut keys: Vec<(u64, usize)> = (lo..hi)
            .enumerate()
            .map(|(i, r)| (morton2d(qx[i], qy[i]), r))
            .collect();
        keys.sort_unstable();
        for (dst, (_, r)) in perm[lo..hi].iter_mut().zip(keys) {
            *dst = r;
        }
    }
    let before: Vec<usize> = (0..rb.len()).collect();
    if perm != before {
        rb.permute(&perm);
        true
    } else {
        false
    }
}

/// Gated streaming clustering (`sift_rowbuf_cluster_gated`): probes the first 2 granules
/// and then 1 in 128, applying the last winning decision in between.
pub fn cluster_rows_gated(
    rb: &mut RowBuf,
    spec: &PartSpec,
    tier: CompressTier,
    gate: &mut ClusterGate,
) -> bool {
    if gate.probes < 2 || gate.since >= 128 {
        gate.probes += 1;
        gate.since = 0;
        gate.moved = cluster_rows(rb, spec, tier);
        gate.moved
    } else {
        gate.since += 1;
        if gate.moved {
            cluster_rows(rb, spec, tier)
        } else {
            false
        }
    }
}
