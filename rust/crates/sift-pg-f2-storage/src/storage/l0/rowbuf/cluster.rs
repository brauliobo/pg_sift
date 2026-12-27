//! Live C-ABI cutover replacing `src/col/f2/rowbuf/cluster.c`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_hash_bytes, sift_host_hash_u32_ext};
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::granule::{CChunkOpts, CChunkRef, CStringInfoData};
use crate::f2::storage::abi::granule_gp::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CHINT_AUTO, SIFT_CHINT_UUID, SIFT_TIER_WARM_L1,
};
use crate::f2::storage::common::{col_f8_key, err_from_buf};
use crate::f2::storage::granule::enc::{chunk_put_impl, sb_free, sb_init};
use crate::f2::storage::l0::rowbuf::{
    CPartSpec, CRowBuf, SIFT_CHINT_ASTEXT, rowbuf_is_child, rowbuf_is_group,
    sift_r3_rb_chunk_put_tids_try,
};
use crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_permute;
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_cmp_val;

pub(super) const SIFT_CLUSTER_MIN_ROWS: c_int = 256;
pub(super) const SIFT_CLUSTER_SAMPLE: usize = 1024;
pub(super) const SIFT_CLUSTER_MORTON_SAMPLE: usize = 2048;
pub(super) const SIFT_CLUSTER_MAX_NDV: c_int = 256;
pub(super) const SIFT_CLUSTER_MAX_COLS: usize = 3;
pub(super) const SIFT_CLUSTER_MIN_RUN: f64 = 4.0;
pub(super) const SIFT_CLUSTER_MORTON_MIN_NDV: c_int = 4;
pub(super) const SIFT_CLUSTER_HASH_SLOTS: usize = 2048;
pub(super) const SIFT_CLUSTER_RANKS: u32 = 65536;
pub(super) const SIFT_CLUSTER_MORTON3_MAX: u32 = (1u32 << 21) - 1;
pub(super) const SIFT_CLUSTER_PRUNE_WEIGHT: f64 = 16.0;
pub(super) const SIFT_CLUSTER_MIN_SCORE: f64 = 0.5;
pub(super) const SIFT_CLUSTER_PROBES: u32 = 2;
pub(super) const SIFT_CLUSTER_REPROBE: u32 = 128;

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) enum ClusterKind {
    Snake,
    Hilbert,
    Morton,
}

pub(super) struct ClusterPlan<'a> {
    pub(super) rb: &'a CRowBuf,
    pub(super) spec: &'a CPartSpec,
    pub(super) kind: ClusterKind,
    pub(super) ncols: usize,
    pub(super) g0: usize,
    pub(super) cols: [usize; SIFT_CLUSTER_MAX_COLS],
    pub(super) hilbert: &'a [u32],
    pub(super) morton: &'a [u64],
}

#[inline]
fn cmp_val(rb: &CRowBuf, c: usize, r1: c_int, r2: c_int) -> c_int {
    // SAFETY: `sift_rowbuf_cmp_val` is a pure Rust FFI function.
    unsafe { sift_rowbuf_cmp_val((rb as *const CRowBuf).cast(), c as c_int, r1, r2) }
}

#[inline]
fn same_cell(rb: &CRowBuf, c: usize, r1: c_int, r2: c_int) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let n1 = unsafe { *(*rb.isnull.add(c)).add(r1 as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let n2 = unsafe { *(*rb.isnull.add(c)).add(r2 as usize) };
    if n1 || n2 {
        return n1 == n2;
    }
    cmp_val(rb, c, r1, r2) == 0
}

#[inline]
fn cell_cmp(rb: &CRowBuf, c: usize, r1: c_int, r2: c_int) -> Ordering {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let n1 = unsafe { *(*rb.isnull.add(c)).add(r1 as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let n2 = unsafe { *(*rb.isnull.add(c)).add(r2 as usize) };
    if n1 || n2 {
        return if n1 == n2 {
            Ordering::Equal
        } else if n1 {
            Ordering::Greater
        } else {
            Ordering::Less
        };
    }
    cmp_val(rb, c, r1, r2).cmp(&0)
}

fn same_group(rb: &CRowBuf, spec: &CPartSpec, r1: c_int, r2: c_int) -> bool {
    for k in 0..spec.nsort as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { *spec.sort_cols.add(k) } as usize;
        if !same_cell(rb, col, r1, r2) {
            return false;
        }
    }
    true
}

#[inline]
fn tid_cmp(rb: &CRowBuf, r1: c_int, r2: c_int) -> Ordering {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let t1 = unsafe { *rb.tid.add(r1 as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let t2 = unsafe { *rb.tid.add(r2 as usize) };
    t1.cmp(&t2)
}

fn snake_cmp(p: &ClusterPlan<'_>, r1: c_int, r2: c_int) -> Ordering {
    for k in 0..p.ncols {
        let ord = cell_cmp(p.rb, p.cols[k], r1, r2);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    tid_cmp(p.rb, r1, r2)
}

fn hilbert_cmp(p: &ClusterPlan<'_>, r1: c_int, r2: c_int) -> Ordering {
    p.hilbert[r1 as usize]
        .cmp(&p.hilbert[r2 as usize])
        .then_with(|| tid_cmp(p.rb, r1, r2))
}

fn morton_cmp(p: &ClusterPlan<'_>, r1: c_int, r2: c_int) -> Ordering {
    p.morton[r1 as usize]
        .cmp(&p.morton[r2 as usize])
        .then_with(|| tid_cmp(p.rb, r1, r2))
}

fn reverse_runs(p: &ClusterPlan<'_>, perm: &mut [c_int], lo: usize, hi: usize, c: usize) {
    perm[lo..hi].reverse();
    let mut a = lo;
    while a < hi {
        let mut b = a + 1;
        while b < hi && same_cell(p.rb, c, perm[a], perm[b]) {
            b += 1;
        }
        perm[a..b].reverse();
        a = b;
    }
}

fn snake(
    p: &ClusterPlan<'_>,
    perm: &mut [c_int],
    lo: usize,
    hi: usize,
    level: usize,
    reverse: bool,
) {
    if reverse {
        reverse_runs(p, perm, lo, hi, p.cols[level]);
    }
    if level + 1 >= p.ncols {
        return;
    }
    let mut a = lo;
    let mut j = 0usize;
    while a < hi {
        let mut b = a + 1;
        while b < hi && same_cell(p.rb, p.cols[level], perm[a], perm[b]) {
            b += 1;
        }
        snake(p, perm, a, b, level + 1, (j & 1) != 0);
        a = b;
        j += 1;
    }
}

fn morton_axis_cmp(p: &ClusterPlan<'_>, axis: usize, r1: c_int, r2: c_int) -> Ordering {
    cell_cmp(p.rb, p.cols[axis], r1, r2).then_with(|| morton_cmp(p, r1, r2))
}

fn morton_nth(
    p: &ClusterPlan<'_>,
    perm: &mut [c_int],
    mut lo: usize,
    mut hi: usize,
    target: usize,
    axis: usize,
) {
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if morton_axis_cmp(p, axis, perm[mid], perm[lo]) == Ordering::Less {
            perm.swap(lo, mid);
        }
        if morton_axis_cmp(p, axis, perm[hi - 1], perm[lo]) == Ordering::Less {
            perm.swap(lo, hi - 1);
        }
        if morton_axis_cmp(p, axis, perm[hi - 1], perm[mid]) == Ordering::Less {
            perm.swap(mid, hi - 1);
        }
        let piv = perm[mid];
        let mut lt = lo;
        let mut i = lo;
        let mut gt = hi - 1;
        while i <= gt {
            match morton_axis_cmp(p, axis, perm[i], piv) {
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

fn morton_order_run(p: &ClusterPlan<'_>, perm: &mut [c_int], lo: usize, hi: usize, depth: usize) {
    let g_lo = (lo / p.g0) + 1;
    let g_hi = (hi - 1) / p.g0;
    if g_lo > g_hi {
        if hi - lo >= 2 {
            perm[lo..hi].sort_by(|&a, &b| morton_cmp(p, a, b));
        }
        return;
    }
    let mid = (g_lo + (g_hi - g_lo) / 2) * p.g0;
    morton_nth(p, perm, lo, hi, mid, depth % p.ncols);
    morton_order_run(p, perm, lo, mid, depth + 1);
    morton_order_run(p, perm, mid, hi, depth + 1);
}

pub(super) fn order_rows(p: &ClusterPlan<'_>, perm: &mut [c_int], limit: usize) {
    let mut lo = 0;
    let mut g = 0usize;
    while lo < limit {
        let mut hi = lo + 1;
        while hi < limit && same_group(p.rb, p.spec, lo as c_int, hi as c_int) {
            hi += 1;
        }
        if hi - lo >= 2 {
            if p.kind == ClusterKind::Morton && p.g0 > 0 {
                morton_order_run(p, perm, lo, hi, 0);
            } else if p.kind == ClusterKind::Hilbert {
                perm[lo..hi].sort_by(|&a, &b| hilbert_cmp(p, a, b));
            } else {
                perm[lo..hi].sort_by(|&a, &b| snake_cmp(p, a, b));
                snake(p, perm, lo, hi, 0, (g & 1) != 0);
            }
        }
        lo = hi;
        g += 1;
    }
}

fn cell_hash(rb: &CRowBuf, c: usize, r: usize) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *(*rb.isnull.add(c)).add(r) } {
        return 0x9E37_79B9_7F4A_7C15u64;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let kind = unsafe { *rb.kinds.add(c) };
    if kind == SIFT_CELL_INT as c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let v = unsafe { *(*rb.i.add(c)).add(r) };
        let seed = (v >> 32) as u64;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        return unsafe { sift_host_hash_u32_ext(v as u32, seed) } | 1;
    }
    if kind == SIFT_CELL_F8 as c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let v = unsafe { *(*rb.f.add(c)).add(r) }.to_bits();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        return unsafe { sift_host_hash_u32_ext(v as u32, v >> 32) } | 1;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let s = unsafe { *(*rb.s.add(c)).add(r) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let sl = unsafe { *(*rb.slen.add(c)).add(r) } as usize;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    ((unsafe { sift_host_hash_bytes(s.cast::<u8>(), sl) } as u64) << 1) | 1
}

fn sample_ndv(rb: &CRowBuf, c: usize) -> c_int {
    let mut seen = [0u64; SIFT_CLUSTER_HASH_SLOTS];
    let sn = (rb.n as usize).min(SIFT_CLUSTER_SAMPLE);
    let mut ndv = 0;
    for i in 0..sn {
        if ndv > SIFT_CLUSTER_MAX_NDV {
            break;
        }
        let r = ((i as u64) * (rb.n as u64) / (sn as u64)) as usize;
        let h = cell_hash(rb, c, r);
        let mut slot = ((h >> 7) as usize) % SIFT_CLUSTER_HASH_SLOTS;
        while seen[slot] != 0 && seen[slot] != h {
            slot = (slot + 1) % SIFT_CLUSTER_HASH_SLOTS;
        }
        if seen[slot] == 0 {
            seen[slot] = h;
            ndv += 1;
        }
    }
    ndv
}

fn clusterable(rb: &CRowBuf, spec: &CPartSpec, c: usize) -> bool {
    if rowbuf_is_child(rb, c)
        || rowbuf_is_group(rb, c)
        || (!spec.hints.is_null()
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            && (unsafe { *spec.hints.add(c) } & !SIFT_CHINT_ASTEXT) == SIFT_CHINT_UUID)
    {
        return false;
    }
    for k in 0..spec.nsort as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *spec.sort_cols.add(k) } as usize == c {
            return false;
        }
    }
    true
}

pub(super) fn low_cardinality_cols(
    rb: &CRowBuf,
    spec: &CPartSpec,
    ndv_cap: c_int,
    cols: &mut [usize; SIFT_CLUSTER_MAX_COLS],
) -> usize {
    let mut ndv = [0i32; SIFT_CLUSTER_MAX_COLS];
    let mut k = 0usize;
    for c in 0..rb.ncols as usize {
        if !clusterable(rb, spec, c) {
            continue;
        }
        let d = sample_ndv(rb, c);
        if d < 2 || d > ndv_cap || (k == SIFT_CLUSTER_MAX_COLS && d >= ndv[k - 1]) {
            continue;
        }
        let mut j = if k < SIFT_CLUSTER_MAX_COLS {
            let cur = k;
            k += 1;
            cur
        } else {
            k - 1
        };
        while j > 0 && ndv[j - 1] > d {
            ndv[j] = ndv[j - 1];
            cols[j] = cols[j - 1];
            j -= 1;
        }
        ndv[j] = d;
        cols[j] = c;
    }
    k
}

#[inline]
fn cell_rank_key(rb: &CRowBuf, c: usize, r: usize) -> i64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *rb.kinds.add(c) } == SIFT_CELL_INT as c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *(*rb.i.add(c)).add(r) }
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        col_f8_key(unsafe { *(*rb.f.add(c)).add(r) })
    }
}

fn sample_column(rb: &CRowBuf, c: usize, sn: usize) -> Vec<i64> {
    let mut sample = Vec::with_capacity(sn);
    for i in 0..sn {
        let r = ((i as u64) * (rb.n as u64) / (sn as u64)) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !unsafe { *(*rb.isnull.add(c)).add(r) } {
            sample.push(cell_rank_key(rb, c, r));
        }
    }
    sample.sort_unstable();
    sample
}

fn sample_rank_scaled(rb: &CRowBuf, c: usize, r: usize, sample: &[i64], max_rank: u32) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *(*rb.isnull.add(c)).add(r) } || sample.is_empty() {
        return max_rank;
    }
    let ns = sample.len();
    let v = cell_rank_key(rb, c, r);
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

fn hilbert_pos(mut x: u32, mut y: u32) -> u32 {
    let mut d: u64 = 0;
    let mut s = SIFT_CLUSTER_RANKS / 2;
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

pub(super) fn curve_cols(
    rb: &CRowBuf,
    spec: &CPartSpec,
    cols: &mut [usize; SIFT_CLUSTER_MAX_COLS],
) -> bool {
    let mut k = 0;
    for pass in 0..2 {
        for c in 0..rb.ncols as usize {
            if k >= 2 {
                break;
            }
            let first = spec.time_col > 0 && c == (spec.time_col - 1) as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let kind = unsafe { *rb.kinds.add(c) };
            if (kind != SIFT_CELL_INT as c_int && kind != SIFT_CELL_F8 as c_int)
                || !clusterable(rb, spec, c)
                || first != (pass == 0)
            {
                continue;
            }
            if sample_ndv(rb, c) > SIFT_CLUSTER_MAX_NDV {
                cols[k] = c;
                k += 1;
            }
        }
    }
    k == 2
}

pub(super) fn curve_positions(rb: &CRowBuf, cols: &[usize]) -> Vec<u32> {
    let n = rb.n as usize;
    let sn = n.min(SIFT_CLUSTER_SAMPLE);
    let mut pos = vec![0u32; n];
    let mut xy = vec![0u32; n];
    for (k, &col) in cols.iter().enumerate().take(2) {
        let sample = sample_column(rb, col, sn);
        for r in 0..n {
            let rk = sample_rank_scaled(rb, col, r, &sample, SIFT_CLUSTER_RANKS - 1);
            if k == 0 {
                xy[r] = rk;
            } else {
                pos[r] = hilbert_pos(xy[r], rk);
            }
        }
    }
    pos
}

#[inline]
fn morton_split2(v: u32) -> u64 {
    let mut x = v as u64;
    x = (x | (x << 16)) & 0x0000_FFFF_0000_FFFFu64;
    x = (x | (x << 8)) & 0x00FF_00FF_00FF_00FFu64;
    x = (x | (x << 4)) & 0x0F0F_0F0F_0F0F_0F0Fu64;
    x = (x | (x << 2)) & 0x3333_3333_3333_3333u64;
    x = (x | (x << 1)) & 0x5555_5555_5555_5555u64;
    x
}

#[inline]
fn morton_split3(v: u32) -> u64 {
    let mut x = (v & SIFT_CLUSTER_MORTON3_MAX) as u64;
    x = (x | (x << 32)) & 0x001F_0000_0000_FFFFu64;
    x = (x | (x << 16)) & 0x001F_0000_FF00_00FFu64;
    x = (x | (x << 8)) & 0x100F_00F0_0F00_F00Fu64;
    x = (x | (x << 4)) & 0x10C3_0C30_C30C_30C3u64;
    x = (x | (x << 2)) & 0x1249_2492_4924_9249u64;
    x
}

pub(super) fn morton_cols(
    rb: &CRowBuf,
    spec: &CPartSpec,
    orig_kinds: *const c_int,
    cols: &mut [usize; SIFT_CLUSTER_MAX_COLS],
) -> usize {
    let mut ndv = [0i32; SIFT_CLUSTER_MAX_COLS];
    let mut is_time = [false; SIFT_CLUSTER_MAX_COLS];
    let mut k = 0usize;
    for c in 0..rb.ncols as usize {
        let ok = if !orig_kinds.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *orig_kinds.add(c) }
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *rb.kinds.add(c) }
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rk = unsafe { *rb.kinds.add(c) };
        if (ok != SIFT_CELL_INT as c_int && ok != SIFT_CELL_F8 as c_int)
            || (rk != SIFT_CELL_INT as c_int && rk != SIFT_CELL_F8 as c_int)
            || !clusterable(rb, spec, c)
        {
            continue;
        }
        let d = sample_ndv(rb, c);
        if d < SIFT_CLUSTER_MORTON_MIN_NDV {
            continue;
        }
        let tm = spec.time_col > 0 && c == (spec.time_col - 1) as usize;
        if k == SIFT_CLUSTER_MAX_COLS && !tm && (is_time[k - 1] || d <= ndv[k - 1]) {
            continue;
        }
        let mut j = if k < SIFT_CLUSTER_MAX_COLS {
            let cur = k;
            k += 1;
            cur
        } else {
            k - 1
        };
        while j > 0 {
            let better = if tm {
                !is_time[j - 1]
            } else {
                !is_time[j - 1] && d > ndv[j - 1]
            };
            if !better {
                break;
            }
            ndv[j] = ndv[j - 1];
            is_time[j] = is_time[j - 1];
            cols[j] = cols[j - 1];
            j -= 1;
        }
        ndv[j] = d;
        is_time[j] = tm;
        cols[j] = c;
    }
    k
}

pub(super) fn morton_positions(
    rb: &CRowBuf,
    cols: &[usize],
    max_rank: u32,
) -> (Vec<u64>, Vec<u32>) {
    let n = rb.n as usize;
    let sn = n.min(SIFT_CLUSTER_MORTON_SAMPLE);
    let ncols = cols.len();
    let mut pos = vec![0u64; n];
    let mut ranks = vec![0u32; n * ncols];
    for (k, &col) in cols.iter().enumerate() {
        let sample = sample_column(rb, col, sn);
        let dst = &mut ranks[k * n..(k + 1) * n];
        for (r, d) in dst.iter_mut().enumerate().take(n) {
            *d = sample_rank_scaled(rb, col, r, &sample, max_rank);
        }
    }
    if ncols == 2 {
        for r in 0..n {
            pos[r] = (morton_split2(ranks[r]) << 1) | morton_split2(ranks[n + r]);
        }
    } else {
        for r in 0..n {
            pos[r] = (morton_split3(ranks[r]) << 2)
                | (morton_split3(ranks[n + r]) << 1)
                | morton_split3(ranks[2 * n + r]);
        }
    }
    (pos, ranks)
}

pub(super) fn measure_pruning(
    rb: &CRowBuf,
    cols: &[usize],
    ranks: &[u32],
    max_rank: u32,
    perm: Option<&[c_int]>,
    g0: usize,
) -> f64 {
    let n = rb.n as usize;
    let ng = n.div_ceil(g0);
    let ncols = cols.len();
    if ng <= 1 || ncols == 0 || max_rank == 0 {
        return 1.0;
    }
    let mut sum = 0.0f64;
    for g in 0..ng {
        let lo = g * g0;
        let hi = (lo + g0).min(n);
        for (k, &c) in cols.iter().enumerate() {
            let rk = &ranks[k * n..(k + 1) * n];
            let mut rmin = max_rank;
            let mut rmax = 0u32;
            let mut any = false;
            for i in lo..hi {
                let r = match perm {
                    Some(pm) => pm[i] as usize,
                    None => i,
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { *(*rb.isnull.add(c)).add(r) } {
                    continue;
                }
                if !any {
                    rmin = rk[r];
                    rmax = rk[r];
                    any = true;
                } else {
                    rmin = rmin.min(rk[r]);
                    rmax = rmax.max(rk[r]);
                }
            }
            if any {
                sum += ((rmax - rmin) as f64) / (max_rank as f64);
            }
        }
    }
    sum / ((ng * ncols) as f64)
}

pub(super) fn measure_cols(
    rb: &CRowBuf,
    spec: &CPartSpec,
    cols: &[usize],
    perm: Option<&[c_int]>,
    off: usize,
    n: usize,
) -> Result<u64, SiftError> {
    let opt = CChunkOpts {
        tier: SIFT_TIER_WARM_L1,
        alg: spec.compress_alg,
        dict: ptr::null(),
        fsst: ptr::null(),
        cdict: ptr::null(),
        framed: false,
        framed_large: false,
        _pad: [0; 6],
    };
    let mut s = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    sb_init(&mut s)?;
    let res: Result<u64, SiftError> = (|| {
        let mut tid = vec![0u64; n];
        for (i, slot) in tid.iter_mut().enumerate() {
            let r = match perm {
                Some(pm) => pm[off + i] as usize,
                None => off + i,
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            *slot = unsafe { *rb.tid.add(r) };
        }
        let mut rf = CChunkRef::default();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st = unsafe {
            sift_r3_rb_chunk_put_tids_try(&mut s, tid.as_ptr(), n as c_int, &mut rf, &opt, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let mut iv = vec![0i64; n];
        let mut fv = vec![0.0f64; n];
        let mut sv = vec![ptr::null::<c_char>(); n];
        let mut slen = vec![0u32; n];
        let mut isnull = vec![false; n];
        for &c in cols {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let kind = unsafe { *rb.kinds.add(c) };
            for i in 0..n {
                let r = match perm {
                    Some(pm) => pm[off + i] as usize,
                    None => off + i,
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                isnull[i] = unsafe { *(*rb.isnull.add(c)).add(r) };
                if kind == SIFT_CELL_INT as c_int {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    iv[i] = unsafe { *(*rb.i.add(c)).add(r) };
                } else if kind == SIFT_CELL_F8 as c_int {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    fv[i] = unsafe { *(*rb.f.add(c)).add(r) };
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    sv[i] = unsafe { *(*rb.s.add(c)).add(r) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    slen[i] = unsafe { *(*rb.slen.add(c)).add(r) };
                }
            }
            let raw_h = if !spec.hints.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *spec.hints.add(c) }
            } else {
                SIFT_CHINT_AUTO
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let key_leaf = !spec.key_leaf.is_null() && unsafe { *spec.key_leaf.add(c) };
            let col = CColIn {
                kind,
                _pad0: 0,
                i: iv.as_ptr(),
                f: fv.as_ptr(),
                s: sv.as_ptr(),
                slen: slen.as_ptr(),
                isnull: isnull.as_ptr(),
                tag: ptr::null(),
                hint: raw_h & !SIFT_CHINT_ASTEXT,
                _pad1: u8::from(key_leaf),
                scale: if !spec.scales.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *spec.scales.add(c) as i8 }
                } else {
                    0
                },
                _pad2: 0,
                group1: 0,
                _pad3: 0,
                eoff: ptr::null(),
                _res0: ptr::null(),
                _res1: ptr::null(),
                dcode: ptr::null(),
                pdict: ptr::null(),
                astext: !spec.hints.is_null() && (raw_h & SIFT_CHINT_ASTEXT) != 0,
                _tail: [0; 15],
            };
            let mut cref = CChunkRef::default();
            chunk_put_impl(&mut s, &col, n as c_int, &mut cref, &opt)?;
        }
        Ok(s.len as u64)
    })();
    sb_free(&mut s);
    res
}

pub(super) fn group_stats(rb: &CRowBuf, spec: &CPartSpec) -> (usize, usize, usize, usize) {
    let mut groups = 1usize;
    let mut run_lo = 0usize;
    let mut best_lo = 0usize;
    let mut best_hi = 1usize;
    for r in 1..rb.n as usize {
        if !same_group(rb, spec, (r - 1) as c_int, r as c_int) {
            if r - run_lo > best_hi - best_lo {
                best_lo = run_lo;
                best_hi = r;
            }
            run_lo = r;
            groups += 1;
        }
    }
    let n = rb.n as usize;
    if n - run_lo > best_hi - best_lo {
        best_lo = run_lo;
        best_hi = n;
    }
    (groups, best_hi - best_lo, best_lo, best_hi)
}

pub(super) fn perm_apply(
    rb: &mut CRowBuf,
    perm: &[c_int],
    g0: usize,
    cross_out: *mut bool,
) -> bool {
    let mut any_moved = false;
    let mut cross = false;
    for (r, &p) in perm.iter().enumerate() {
        if p as usize != r {
            any_moved = true;
        }
        if (p as usize) / g0 != r / g0 {
            cross = true;
        }
    }
    if any_moved {
        // SAFETY: `sift_rowbuf_permute` is a pure Rust FFI function.
        unsafe { sift_rowbuf_permute((rb as *mut CRowBuf).cast(), perm.as_ptr()) };
    }
    if !cross_out.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *cross_out = cross };
    }
    any_moved
}
