#![forbid(unsafe_code)]

//! Pure maintenance merge selection, span sweep-line, settled ring,
//! overlay interval cover, DV rekey lookup, and directory stamp helpers
//! (`src/col/f1/maint/{merge_pick,overlay,dvfold,view}.c`).

use std::collections::{HashSet, VecDeque};

use crate::maint::DvMove;

/// Maximum settled segment generations tracked per index cut.
pub const SETTLED_MAX: usize = 2 * 1024;

/// Cut-budget fingerprint that invalidates settled merge generations when changed.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub struct SettledCut {
    pub part_kb: i32,
    pub work_mem_kb: i32,
    pub segment_kb: i32,
}

/// Bounded ring + set tracking recently settled segment generations for one index.
#[derive(Debug, Default)]
pub struct SettledState {
    index: u32,
    cut: SettledCut,
    ring: VecDeque<u64>,
    set: HashSet<u64>,
}

impl SettledState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `gens` as settled for `(index_oid, cut)`, clearing state on index or cut change.
    pub fn settle(&mut self, index_oid: u32, cut: SettledCut, gens: impl IntoIterator<Item = u64>) {
        if self.index != index_oid || self.cut != cut {
            self.index = index_oid;
            self.cut = cut;
            self.ring.clear();
            self.set.clear();
        }
        for seg_gen in gens {
            if self.ring.len() >= SETTLED_MAX
                && let Some(old) = self.ring.pop_front()
                && !self.ring.contains(&old)
            {
                self.set.remove(&old);
            }
            self.ring.push_back(seg_gen);
            self.set.insert(seg_gen);
        }
    }

    /// Returns true if all `gens` are settled under `(index_oid, cut)`.
    #[must_use]
    pub fn is_settled(
        &self,
        index_oid: u32,
        cut: SettledCut,
        mut gens: impl Iterator<Item = u64>,
    ) -> bool {
        if self.index != index_oid || self.cut != cut {
            return false;
        }
        gens.all(|g| self.set.contains(&g))
    }
}

/// Returns true if two sorted inclusive superblock span slices share more than `allowed` blocks.
#[must_use]
pub fn share_superblock(a: &[(u32, u32)], b: &[(u32, u32)], allowed: u64) -> bool {
    let (mut i, mut j) = (0usize, 0usize);
    let mut shared = 0u64;
    while i < a.len() && j < b.len() {
        let lo = a[i].0.max(b[j].0);
        let hi = a[i].1.min(b[j].1);
        if lo <= hi {
            shared += u64::from(hi - lo) + 1;
            if shared > allowed {
                return true;
            }
        }
        if a[i].1 <= b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    false
}

/// Sweep-line check: returns true if every pair of segments shares at most `allowed` superblocks.
#[must_use]
pub fn spans_apart(mut iv: Vec<(u32, u32, usize)>, allowed: u64) -> bool {
    iv.sort_unstable();
    let mut act: Vec<usize> = Vec::new();
    let mut share: Vec<(usize, usize, u64)> = Vec::new();
    for k in 0..iv.len() {
        let (klo, khi, kseg) = iv[k];
        let mut q = 0usize;
        while q < act.len() {
            let (_, ahi, aseg) = iv[act[q]];
            if ahi < klo {
                act.swap_remove(q);
                continue;
            }
            q += 1;
            if aseg == kseg {
                continue;
            }
            let len = u64::from(ahi.min(khi) - klo) + 1;
            if len > allowed {
                return false;
            }
            share.push((aseg.min(kseg), aseg.max(kseg), len));
        }
        act.push(k);
    }
    if share.len() > 1 {
        share.sort_unstable_by_key(|&(a, b, _)| (a, b));
        let mut s = 0usize;
        while s < share.len() {
            let mut total = 0u64;
            let mut e = s;
            while e < share.len() && share[e].0 == share[s].0 && share[e].1 == share[s].1 {
                total += share[e].2;
                e += 1;
            }
            if total > allowed {
                return false;
            }
            s = e;
        }
    }
    true
}

/// Finds the starting index of the `fan` consecutive elements with minimum saturating sum.
#[must_use]
pub fn cheapest_window_start(bytes: &[u64], fan: usize) -> usize {
    if bytes.len() <= fan || fan == 0 {
        return 0;
    }
    let mut sum = 0u64;
    let mut best = u64::MAX;
    let mut at = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        sum = sum.saturating_add(b);
        if i >= fan {
            sum = sum.saturating_sub(bytes[i - fan]);
        }
        if i + 1 >= fan && sum < best {
            best = sum;
            at = i + 1 - fan;
        }
    }
    at
}

/// Computes merged inclusive interval cover width, sorting `spans` in place by start.
#[must_use]
pub fn span_cover(spans: &mut [(i64, i64)]) -> f64 {
    if spans.is_empty() {
        return 0.0;
    }
    spans.sort_unstable_by_key(|x| x.0);
    let mut end_hi = spans[0].1;
    let mut cover = (spans[0].1 as f64) - (spans[0].0 as f64) + 1.0;
    for &(lo, hi) in &spans[1..] {
        if lo > end_hi {
            end_hi = hi;
            cover += (hi as f64) - (lo as f64) + 1.0;
        } else if hi > end_hi {
            cover += (hi as f64) - (end_hi as f64);
            end_hi = hi;
        }
    }
    cover
}

/// Binary searches sorted `moves` for the relocated destination of `(seg_gen, unit)`.
#[must_use]
pub fn dv_rekey_lookup(moves: &[DvMove], seg_gen: u64, unit: u32) -> Option<(u64, u32)> {
    let lo = moves
        .partition_point(|m| m.gen_old < seg_gen || (m.gen_old == seg_gen && m.unit_old <= unit));
    if lo == 0 {
        return None;
    }
    let m = &moves[lo - 1];
    if m.gen_old != seg_gen || unit - m.unit_old >= m.nunits {
        return None;
    }
    Some((m.gen_new, m.unit_new + (unit - m.unit_old)))
}

/// Builds the list of untouched-unit `DvMove` spans from a 64-bit recut bitmask.
#[must_use]
pub fn relocated_moves_from_recut(seg_gen: u64, gen2: u64, mut recut: u64) -> Vec<DvMove> {
    let mut out = Vec::with_capacity(65);
    let mut start: u32 = 0;
    while recut != 0 {
        let unit = recut.trailing_zeros();
        recut &= recut - 1;
        if unit > start {
            out.push(DvMove {
                gen_old: seg_gen,
                unit_old: start,
                nunits: unit - start,
                gen_new: gen2,
                unit_new: start,
            });
        }
        start = unit + 1;
    }
    out.push(DvMove {
        gen_old: seg_gen,
        unit_old: start,
        nunits: u32::MAX - start,
        gen_new: gen2,
        unit_new: start,
    });
    out
}

/// Incorporates one directory segment entry into a Format 1 relation-cache stamp.
#[inline]
#[must_use]
pub const fn dir_stamp_step(stamp: u64, seg_gen: u64, format: u8, has_roots: bool) -> u64 {
    let roots_add = if has_roots { 1_000_003 } else { 0 };
    stamp
        .wrapping_mul(31)
        .wrapping_add(seg_gen.wrapping_mul(8))
        .wrapping_add(format as u64)
        .wrapping_add(1)
        .wrapping_add(roots_add)
}
