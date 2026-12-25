//! Safe algorithms migrated from `src/col/f2/scope/ent.c` and `src/col/f2/scope/slot.c`:
//! Top-K newest-row min-heap selection, member run deduplication, rising-zone shape
//! accumulation, granule slot binary search, replaced-row range extraction, chunk
//! projection planning, and single-day preagg measure matching.

#![forbid(unsafe_code)]

use crate::list_meas::{MEAS_ASIDE, path_tag_exact};

/// One `(time, row)` pair for `src_tail_ring`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TailRow {
    pub time: i64,
    pub row: u32,
}

#[inline]
const fn tail_newer(a: TailRow, b: TailRow) -> bool {
    if a.time != b.time {
        a.time > b.time
    } else {
        a.row > b.row
    }
}

fn sift_down_oldest(h: &mut [TailRow], mut at: usize) {
    let n = h.len();
    let v = h[at];
    loop {
        let mut c = 2 * at + 1;
        if c >= n {
            break;
        }
        if c + 1 < n && tail_newer(h[c], h[c + 1]) {
            c += 1;
        }
        if !tail_newer(v, h[c]) {
            break;
        }
        h[at] = h[c];
        at = c;
    }
    h[at] = v;
}

/// Selects up to `max` newest non-null `(val[i], i)` rows, returned newest-first.
pub fn select_tail_ring_topk(vals: &[i64], nulls: &[u8], max: usize, out: &mut [TailRow]) -> usize {
    if max == 0 || vals.is_empty() {
        return 0;
    }
    let cap = vals.len().min(max).min(out.len());
    if cap == 0 {
        return 0;
    }
    let mut heap = Vec::with_capacity(cap);
    for (i, (&val, &nl)) in vals.iter().zip(nulls.iter()).enumerate() {
        if nl != 0 {
            continue;
        }
        let cand = TailRow {
            time: val,
            row: i as u32,
        };
        if heap.len() < cap {
            let mut at = heap.len();
            heap.push(cand);
            while at > 0 && tail_newer(heap[(at - 1) / 2], cand) {
                heap[at] = heap[(at - 1) / 2];
                at = (at - 1) / 2;
            }
            heap[at] = cand;
        } else if tail_newer(cand, heap[0]) {
            heap[0] = cand;
            sift_down_oldest(&mut heap, 0);
        }
    }
    let n = heap.len();
    for k in (1..=n).rev() {
        out[k - 1] = heap[0];
        let last = heap[k - 1];
        heap[0] = last;
        if k > 1 {
            sift_down_oldest(&mut heap[..k - 1], 0);
        }
    }
    n
}

/// Collects non-null member IDs, sorts ascending, and deduplicates in place.
pub fn dedup_nonnull_i64(vals: &[i64], nulls: &[u8]) -> Vec<i64> {
    let mut out = Vec::with_capacity(vals.len());
    for (&v, &nl) in vals.iter().zip(nulls.iter()) {
        if nl == 0 {
            out.push(v);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Binary-searches sorted `u16` slice `rows` for `row`.
#[inline]
pub fn u16_in_sorted(rows: &[u16], row: u32) -> bool {
    u16::try_from(row).is_ok_and(|r| rows.binary_search(&r).is_ok())
}

/// Marks `flags[o] = 1` for each row ordinal in `ords`.
pub fn mark_dead_flags(ords: &[u16], flags: &mut [u8]) {
    flags.fill(0);
    for &o in ords {
        if let Some(slot) = flags.get_mut(usize::from(o)) {
            *slot = 1;
        }
    }
}

/// Rewrites overflow-chunk measure null bytes using granule tags and optional `at` gather.
pub fn rewrite_overflow_nulls(orig_null: &[u8], tags: &[u8], at: Option<&[u16]>, out: &mut [u8]) {
    for (i, dst) in out.iter_mut().enumerate() {
        let row = match at {
            Some(sel) => usize::from(sel[i]),
            None => i,
        };
        *dst = if orig_null[i] != 0 {
            if !path_tag_exact(tags[row]) {
                MEAS_ASIDE
            } else {
                1
            }
        } else {
            0
        };
    }
}

/// Zone summary input for `accumulate_leaf_shape`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ZoneStep {
    pub nrows: u32,
    pub nnull: u32,
    pub flags: u32,
    pub min: i64,
    pub max: i64,
}

/// Accumulated shape metrics across granule zones.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LeafShapeAcc {
    pub nrows: u64,
    pub nnull: u64,
    pub nzones: u64,
    pub nrise: u64,
    pub min: i64,
    pub max: i64,
    pub prev: i64,
    pub has_range: bool,
    pub started: bool,
    pub present: bool,
    pub absent: bool,
}

use sift_abi::format::{
    SIFT_ZONE_FLOAT, SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_NONE,
};

impl LeafShapeAcc {
    /// Folds one granule zone into the accumulator (matches `include_zone` / `sift_f2s_leaf_shape`).
    pub fn include(&mut self, z: ZoneStep) {
        self.nrows += u64::from(z.nrows);
        self.nnull += u64::from(z.nnull);
        self.present |= z.nrows > 0 && (z.flags & SIFT_ZONE_KEY_ALL_ABSENT) == 0;
        self.absent |= z.nrows > 0 && (z.flags & SIFT_ZONE_KEY_ALL_PRESENT) == 0;
        if (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0 {
            if !self.has_range || z.min < self.min {
                self.min = z.min;
            }
            if !self.has_range || z.max > self.max {
                self.max = z.max;
            }
            self.has_range = true;
        }
        if (z.flags & SIFT_ZONE_NONE) == 0 {
            if self.started {
                self.nzones += 1;
                if z.min > self.prev {
                    self.nrise += 1;
                }
            }
            self.prev = z.min;
            self.started = true;
        }
    }
}

/// Binary-searches sorted slot `(base, ng, phys_first)` ranges for `gidx`.
/// Returns `Some((slot_idx, phys_g))` when found.
pub fn bisect_slot_range(
    n: usize,
    gidx: u32,
    mut get_slot: impl FnMut(usize) -> (usize, u32, u32, u32),
) -> Option<(usize, u32)> {
    if n == 0 {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = n - 1;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let (_, base, _, _) = get_slot(mid);
        if base <= gidx {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let (slot_idx, base, ng, phys_first) = get_slot(lo);
    if base <= gidx && gidx < base.saturating_add(ng) {
        Some((slot_idx, phys_first + (gidx - base)))
    } else {
        None
    }
}

/// Extracts all row ordinals belonging to granule `g` from sorted packed `(g << 16) | row` entries.
pub fn extract_replaced_granule_rows(replaced: &[u64], g: u32, out: &mut [u16]) -> usize {
    let g64 = u64::from(g);
    let mut lo = 0usize;
    let mut hi = replaced.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if (replaced[mid] >> 16) < g64 {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let mut n = 0usize;
    while lo < replaced.len() && (replaced[lo] >> 16) == g64 && n < out.len() {
        out[n] = replaced[lo] as u16;
        n += 1;
        lo += 1;
    }
    n
}

const SIFT_CHUNK_ELEMS: u16 = 32;
const SIFT_CHUNK_GROUP_SHIFT: u32 = 6;

/// Planned chunk byte range for `sift_f2s_project`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkProjectRange {
    pub chunk_idx: u32,
    pub off: u64,
    pub len: u32,
    pub dst_off: usize,
}

#[inline]
const fn maxalign8(x: usize) -> usize {
    (x + 7) & !7
}

/// Propagates `SIFT_CHUNK_ELEMS` group dependencies into `want`, then plans aligned byte ranges
/// for chunks that are wanted, not yet resident (`has_chunk[c] == false`), and non-empty.
pub fn plan_chunk_project(
    base_off: u64,
    chunk_off: &[u32],
    chunk_len: &[u32],
    chunk_flags: &[u16],
    has_chunk: &[bool],
    want: &mut [bool],
) -> (Vec<ChunkProjectRange>, usize) {
    let nchunks = chunk_off.len();
    for c in 1..nchunks {
        let fl = chunk_flags[c];
        let group = usize::from(fl >> SIFT_CHUNK_GROUP_SHIFT);
        if want[c - 1] && (fl & SIFT_CHUNK_ELEMS) != 0 && group + 1 < nchunks {
            want[group] = true;
        }
    }
    let mut ranges = Vec::new();
    let mut bytes = 0usize;
    for c in 1..nchunks {
        if !want[c - 1] || has_chunk[c] || chunk_len[c] == 0 {
            continue;
        }
        ranges.push(ChunkProjectRange {
            chunk_idx: c as u32,
            off: base_off + u64::from(chunk_off[c]),
            len: chunk_len[c],
            dst_off: bytes,
        });
        bytes = maxalign8(bytes + chunk_len[c] as usize);
    }
    (ranges, bytes)
}

/// Matches a 0-dim preagg cube's measure leaves to the scope's physical measure leaves.
pub fn match_single_day_measures(
    scope_phys_meas: &[i32],
    cube_meas_leaves: &[u16],
    out_idx: &mut [i32],
) -> bool {
    for (m, &phys) in scope_phys_meas.iter().enumerate() {
        if phys < 0 {
            return false;
        }
        let target = phys as u16;
        let Some(pos) = cube_meas_leaves.iter().position(|&l| l == target) else {
            return false;
        };
        out_idx[m] = pos as i32;
    }
    true
}
