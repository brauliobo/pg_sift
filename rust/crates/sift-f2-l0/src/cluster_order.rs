//! Pure-Rust space-filling curve (Hilbert / Morton) and snake row clustering
//! algorithms for Format 2 L0 rowbufs.

use crate::rowbuf::cmp_f8;
use core::cmp::Ordering;
use core::ffi::c_int;

pub const SIFT_CLUSTER_MIN_ROWS: c_int = 256;
pub const SIFT_CLUSTER_SAMPLE: usize = 1024;
pub const SIFT_CLUSTER_MORTON_SAMPLE: usize = 2048;
pub const SIFT_CLUSTER_MAX_NDV: c_int = 256;
pub const SIFT_CLUSTER_MAX_COLS: usize = 3;
pub const SIFT_CLUSTER_MIN_RUN: f64 = 4.0;
pub const SIFT_CLUSTER_MORTON_MIN_NDV: c_int = 4;
pub const SIFT_CLUSTER_HASH_SLOTS: usize = 2048;
pub const SIFT_CLUSTER_RANKS: u32 = 65536;
pub const SIFT_CLUSTER_MORTON3_MAX: u32 = (1u32 << 21) - 1;
pub const SIFT_CLUSTER_PRUNE_WEIGHT: f64 = 16.0;
pub const SIFT_CLUSTER_MIN_SCORE: f64 = 0.5;
pub const SIFT_CLUSTER_PROBES: u32 = 2;
pub const SIFT_CLUSTER_REPROBE: u32 = 128;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ClusterKind {
    Snake,
    Hilbert,
    Morton,
}

/// Pre-sliced numeric column values for hoisting out of clustering inner loops.
#[derive(Debug)]
pub enum AxisValues<'a> {
    Int { nulls: &'a [bool], vals: &'a [i64] },
    Float { nulls: &'a [bool], vals: &'a [f64] },
    Other,
}

/// Pure host abstraction for comparing row cells and groups during clustering.
pub trait ClusterRows {
    fn same_cell(&self, col: usize, r1: c_int, r2: c_int) -> bool;
    fn cell_cmp(&self, col: usize, r1: c_int, r2: c_int) -> Ordering;
    fn same_group(&self, r1: c_int, r2: c_int) -> bool;
    fn tid_cmp(&self, r1: c_int, r2: c_int) -> Ordering;
    #[inline]
    fn axis_values(&self, _col: usize) -> AxisValues<'_> {
        AxisValues::Other
    }
}

#[inline]
fn cmp_axis<T: Copy>(nulls: &[bool], vals: &[T], r1: c_int, r2: c_int, cmp: impl Fn(T, T) -> Ordering) -> Ordering {
    let (a, b) = (r1 as usize, r2 as usize);
    let (n1, n2) = (nulls[a], nulls[b]);
    if n1 | n2 { n1.cmp(&n2) } else { cmp(vals[a], vals[b]) }
}

#[derive(Debug)]
pub struct ClusterOrderPlan<'a> {
    pub kind: ClusterKind,
    pub ncols: usize,
    pub g0: usize,
    pub cols: [usize; SIFT_CLUSTER_MAX_COLS],
    pub hilbert: &'a [u32],
    pub morton: &'a [u64],
}

impl ClusterOrderPlan<'_> {
    #[inline]
    fn snake_cmp<R: ClusterRows>(&self, rows: &R, r1: c_int, r2: c_int) -> Ordering {
        for k in 0..self.ncols {
            let ord = rows.cell_cmp(self.cols[k], r1, r2);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        rows.tid_cmp(r1, r2)
    }

    #[inline]
    fn hilbert_cmp<R: ClusterRows>(&self, rows: &R, r1: c_int, r2: c_int) -> Ordering {
        self.hilbert[r1 as usize].cmp(&self.hilbert[r2 as usize]).then_with(|| rows.tid_cmp(r1, r2))
    }

    #[inline]
    fn morton_cmp<R: ClusterRows>(&self, rows: &R, r1: c_int, r2: c_int) -> Ordering {
        self.morton[r1 as usize].cmp(&self.morton[r2 as usize]).then_with(|| rows.tid_cmp(r1, r2))
    }

    fn reverse_runs<R: ClusterRows>(&self, rows: &R, perm: &mut [c_int], c: usize) {
        perm.reverse();
        for run in perm.chunk_by_mut(|&a, &b| rows.same_cell(c, a, b)) {
            run.reverse();
        }
    }

    fn snake<R: ClusterRows>(&self, rows: &R, perm: &mut [c_int], level: usize, reverse: bool) {
        if reverse {
            self.reverse_runs(rows, perm, self.cols[level]);
        }
        if level + 1 >= self.ncols {
            return;
        }
        for (j, run) in perm.chunk_by_mut(|&x, &y| rows.same_cell(self.cols[level], x, y)).enumerate() {
            self.snake(rows, run, level + 1, (j & 1) != 0);
        }
    }

    #[inline]
    fn morton_nth_by<R: ClusterRows>(
        &self,
        rows: &R,
        perm: &mut [c_int],
        mut lo: usize,
        mut hi: usize,
        target: usize,
        cell_cmp: impl Fn(c_int, c_int) -> Ordering,
    ) {
        let cmp = |r1: c_int, r2: c_int| cell_cmp(r1, r2).then_with(|| self.morton_cmp(rows, r1, r2));
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if cmp(perm[mid], perm[lo]) == Ordering::Less {
                perm.swap(lo, mid);
            }
            if cmp(perm[hi - 1], perm[lo]) == Ordering::Less {
                perm.swap(lo, hi - 1);
            }
            if cmp(perm[hi - 1], perm[mid]) == Ordering::Less {
                perm.swap(mid, hi - 1);
            }
            let piv = perm[mid];
            let (mut lt, mut i, mut gt) = (lo, lo, hi - 1);
            while i <= gt {
                match cmp(perm[i], piv) {
                    Ordering::Less => {
                        perm.swap(lt, i);
                        lt += 1;
                        i += 1;
                    }
                    Ordering::Greater => {
                        perm.swap(i, gt);
                        if gt == 0 {
                            break;
                        }
                        gt -= 1;
                    }
                    Ordering::Equal => i += 1,
                }
            }
            if target < lt {
                hi = lt;
            } else if target > gt {
                lo = gt + 1;
            } else {
                return;
            }
        }
    }

    fn morton_nth<R: ClusterRows>(
        &self,
        rows: &R,
        perm: &mut [c_int],
        lo: usize,
        hi: usize,
        target: usize,
        axis: usize,
    ) {
        let col = self.cols[axis];
        match rows.axis_values(col) {
            AxisValues::Int { nulls, vals } => {
                self.morton_nth_by(rows, perm, lo, hi, target, |a, b| cmp_axis(nulls, vals, a, b, |x, y| x.cmp(&y)));
            }
            AxisValues::Float { nulls, vals } => {
                self.morton_nth_by(rows, perm, lo, hi, target, |a, b| cmp_axis(nulls, vals, a, b, cmp_f8));
            }
            AxisValues::Other => self.morton_nth_by(rows, perm, lo, hi, target, |a, b| rows.cell_cmp(col, a, b)),
        }
    }

    fn morton_order_run<R: ClusterRows>(&self, rows: &R, perm: &mut [c_int], lo: usize, hi: usize, depth: usize) {
        let g_lo = (lo / self.g0) + 1;
        let g_hi = (hi - 1) / self.g0;
        if g_lo > g_hi {
            if hi - lo >= 2 {
                sift_host::sort::sort_by(&mut perm[lo..hi], &mut |&a, &b| self.morton_cmp(rows, a, b));
            }
            return;
        }
        let mid = (g_lo + (g_hi - g_lo) / 2) * self.g0;
        self.morton_nth(rows, perm, lo, hi, mid, depth % self.ncols);
        self.morton_order_run(rows, perm, lo, mid, depth + 1);
        self.morton_order_run(rows, perm, mid, hi, depth + 1);
    }

    pub fn order_rows<R: ClusterRows>(&self, rows: &R, perm: &mut [c_int], limit: usize) {
        let (mut lo, mut g) = (0usize, 0usize);
        while lo != limit {
            let hi = (lo + 1..limit).find(|&h| !rows.same_group(lo as i32, h as i32)).unwrap_or(limit);
            if hi - lo >= 2 {
                if self.kind == ClusterKind::Morton && self.g0 > 0 {
                    self.morton_order_run(rows, perm, lo, hi, 0);
                } else if self.kind == ClusterKind::Hilbert {
                    sift_host::sort::sort_by(&mut perm[lo..hi], &mut |&a, &b| self.hilbert_cmp(rows, a, b));
                } else {
                    sift_host::sort::sort_by(&mut perm[lo..hi], &mut |&a, &b| self.snake_cmp(rows, a, b));
                    self.snake(rows, &mut perm[lo..hi], 0, (g & 1) != 0);
                }
            }
            lo = hi;
            g += 1;
        }
    }
}

#[inline]
pub fn sample_rank_scaled_val(is_null: bool, v: i64, sample: &[i64], max_rank: u32) -> u32 {
    if is_null || sample.is_empty() {
        return max_rank;
    }
    let ns = sample.len();
    let lo = sample.partition_point(|&x| x < v);
    if lo >= ns {
        return max_rank;
    }
    if sample[lo] == v {
        let eq_hi = sample.partition_point(|&x| x <= v);
        return ((((lo + eq_hi - 1) as u64) * (max_rank as u64)) / (2 * ns as u64)) as u32;
    }
    if lo == 0 {
        return 0;
    }
    let base = ((lo as u64) * (max_rank as u64)) / (ns as u64);
    let span = (sample[lo] as u64).wrapping_sub(sample[lo - 1] as u64);
    let off = (v as u64).wrapping_sub(sample[lo - 1] as u64);
    let prev = (((lo - 1) as u64) * (max_rank as u64)) / (ns as u64);
    if span > 0 && base > prev {
        let interp = (((off as f64) / (span as f64)) * ((base - prev) as f64)) as u64;
        return (prev + interp).min(max_rank as u64) as u32;
    }
    base.min(max_rank as u64) as u32
}

#[inline]
pub fn hilbert_pos(mut x: u32, mut y: u32) -> u32 {
    let (mut d, mut s) = (0u64, SIFT_CLUSTER_RANKS / 2);
    while s > 0 {
        let rx = u32::from((x & s) != 0);
        let ry = u32::from((y & s) != 0);
        d += (s as u64) * (s as u64) * (((3 * rx) ^ ry) as u64);
        if ry == 0 {
            if rx == 1 {
                x = SIFT_CLUSTER_RANKS - 1 - x;
                y = SIFT_CLUSTER_RANKS - 1 - y;
            }
            core::mem::swap(&mut x, &mut y);
        }
        s >>= 1;
    }
    d as u32
}

#[inline]
pub fn morton_split2(v: u32) -> u64 {
    let mut x = v as u64;
    x = (x | (x << 16)) & 0x0000_FFFF_0000_FFFFu64;
    x = (x | (x << 8)) & 0x00FF_00FF_00FF_00FFu64;
    x = (x | (x << 4)) & 0x0F0F_0F0F_0F0F_0F0Fu64;
    x = (x | (x << 2)) & 0x3333_3333_3333_3333u64;
    x = (x | (x << 1)) & 0x5555_5555_5555_5555u64;
    x
}

#[inline]
pub fn morton_split3(v: u32) -> u64 {
    let mut x = (v & SIFT_CLUSTER_MORTON3_MAX) as u64;
    x = (x | (x << 32)) & 0x001F_0000_0000_FFFFu64;
    x = (x | (x << 16)) & 0x001F_0000_FF00_00FFu64;
    x = (x | (x << 8)) & 0x100F_00F0_0F00_F00Fu64;
    x = (x | (x << 4)) & 0x10C3_0C30_C30C_30C3u64;
    x = (x | (x << 2)) & 0x1249_2492_4924_9249u64;
    x
}

/// Where each of `n` rows lies on the Z-order curve of its ranks in two or three columns.
pub fn morton_positions(ranks: &[u32], n: usize, ncols: usize) -> impl Iterator<Item = u64> + '_ {
    (0..n).map(move |row| {
        let rank = |col: usize| ranks[col * n + row];
        if ncols == 2 {
            (morton_split2(rank(0)) << 1) | morton_split2(rank(1))
        } else {
            (morton_split3(rank(0)) << 2) | (morton_split3(rank(1)) << 1) | morton_split3(rank(2))
        }
    })
}

pub fn compute_group_stats(n: usize, same_group: impl Fn(c_int, c_int) -> bool) -> (usize, usize, usize, usize) {
    let (mut groups, mut run_lo, mut best_lo, mut best_hi) = (1usize, 0usize, 0usize, 1usize);
    for r in 1..n {
        if !same_group((r - 1) as i32, r as i32) {
            if r - run_lo > best_hi - best_lo {
                best_lo = run_lo;
                best_hi = r;
            }
            run_lo = r;
            groups += 1;
        }
    }
    if n - run_lo > best_hi - best_lo {
        best_lo = run_lo;
        best_hi = n;
    }
    (groups, best_hi - best_lo, best_lo, best_hi)
}

pub fn perm_change_flags(perm: &[c_int], g0: usize) -> (bool, bool) {
    let (mut any_moved, mut cross) = (false, false);
    for (r, &p) in perm.iter().enumerate() {
        if p as usize != r {
            any_moved = true;
        }
        if (p as usize) / g0 != r / g0 {
            cross = true;
        }
    }
    (any_moved, cross)
}
