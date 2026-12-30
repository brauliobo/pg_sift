#![forbid(unsafe_code)]

//! Visibility Map span planning, sweep-line bitmask assembly, and orphan-gap
//! indexing (`src/table/f2/vm/pg.c` and `f1_tbl_dml_ffi/f2_lock_vm_vac.rs`).

use sift_abi::xid::xid_follows;
/// Number of heap/virtual blocks covered by one 8 KiB PostgreSQL VM page.
pub const SIFT_VM_BLOCKS_PER_PAGE: u64 = 32_672;
/// Number of virtual blocks packed into one 64-bit VM word (2 bits per block).
pub(crate) const SIFT_VM_BLOCKS_PER_WORD: u64 = 32;
/// Number of 64-bit words per VM page (`32_672 / 32`).
pub const SIFT_VM_WORDS_PER_PAGE: usize = 1021;
/// Mask of all even (all-visible) bit positions in a 64-bit VM word.
pub(crate) const SIFT_VM_EVEN_BITS: u64 = 0x5555_5555_5555_5555;
/// Number of VM bits per virtual block (`VISIBILITYMAP_ALL_VISIBLE` + `ALL_FROZEN`).
pub(crate) const SIFT_VM_BITS_PER_BLOCK: u64 = 2;
/// Maximum row offsets per Format 2 virtual block (`SIFT_TBL_ROWS_PER_VBLOCK`).
pub(crate) const SIFT_TBL_ROWS_PER_VBLOCK: u16 = 291;
/// Number of 64-bit words per per-vblock offset bitmap (`ceil(292 / 64)`).
pub const SIFT_TBL_OFFMASK_WORDS: usize = 5;

/// Inclusive virtual block range `[lo, hi]` representing an uncovered VM gap.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VmGapRange {
    pub lo: u32,
    pub hi: u32,
}

impl VmGapRange {
    #[must_use]
    pub const fn new(lo: u32, hi: u32) -> Self {
        Self { lo, hi }
    }

    #[must_use]
    pub const fn contains(self, blk: u32) -> bool {
        blk >= self.lo && blk <= self.hi
    }
}

/// Extracts virtual block numbers `(tid & mask) >> 16`, sorts them, and
/// coalesces contiguous runs into inclusive `[lo, hi]` spans (`vm_sp_tids`).
#[must_use]
pub fn tids_to_vblock_spans(tids: &[u64], tid_mask: u64) -> Vec<(u64, u64)> {
    if tids.is_empty() {
        return Vec::new();
    }
    let mut vbs: Vec<u64> = tids.iter().map(|&t| (t & tid_mask) >> 16).collect();
    vbs.sort_unstable();
    let mut spans = Vec::new();
    let mut lo = vbs[0];
    let mut hi = lo;
    for &vb in &vbs[1..] {
        if vb <= hi.saturating_add(1) {
            hi = vb;
        } else {
            spans.push((lo, hi));
            lo = vb;
            hi = vb;
        }
    }
    spans.push((lo, hi));
    spans
}

/// Sorts and coalesces overlapping or adjacent inclusive `(lo, hi)` ranges in
/// place, returning the new logical length (`vm_coal`).
pub fn coalesce_u64_ranges(ranges: &mut [(u64, u64)]) -> usize {
    if ranges.len() < 2 {
        return ranges.len();
    }
    sift_host::sort::sort_unstable_by(&mut ranges[..], &mut |a, b| {
        a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1))
    });
    let mut k = 0usize;
    for i in 1..ranges.len() {
        if ranges[k].1 == u64::MAX || ranges[i].0 <= ranges[k].1.saturating_add(1) {
            ranges[k].1 = ranges[k].1.max(ranges[i].1);
        } else {
            k += 1;
            ranges[k] = ranges[i];
        }
    }
    k + 1
}

/// Computes the number of virtual blocks in one VM row-count window (`vm_win_mk`).
#[must_use]
pub fn vm_count_window_vblocks(budget_bytes: usize, max_alloc_size: usize, limit: u64) -> u64 {
    let cap_bytes = (budget_bytes / 4).min(max_alloc_size) as u64;
    let by_mem = cap_bytes / 2 / SIFT_VM_BLOCKS_PER_PAGE;
    let by_lim = limit.div_ceil(SIFT_VM_BLOCKS_PER_PAGE);
    let pages = by_mem.min(by_lim).max(1);
    pages.saturating_mul(SIFT_VM_BLOCKS_PER_PAGE)
}

/// Computes the next VM-page-aligned base `>= from` that overlaps either an
/// active/upcoming clean span or an upcoming unfit span, or `limit` if none
/// remain (`vm_next_base`).
#[must_use]
pub fn vm_next_sweep_base(
    clean: &[(u64, u64)],
    active: &[usize],
    clean_next: usize,
    unfit: &[(u64, u64)],
    unfit_pos: usize,
    limit: u64,
    from: u64,
) -> u64 {
    if from >= limit {
        return limit;
    }
    for &idx in active {
        if let Some(&(_, hi)) = clean.get(idx)
            && hi >= from
        {
            return from;
        }
    }
    let mut next = u64::MAX;
    if let Some(&(lo, _)) = clean.get(clean_next) {
        next = next.min(from.max(lo));
    }
    for &(lo, hi) in unfit.iter().skip(unfit_pos) {
        if hi >= from {
            next = next.min(from.max(lo));
            break;
        }
    }
    if next >= limit {
        limit
    } else {
        (next / SIFT_VM_BLOCKS_PER_PAGE) * SIFT_VM_BLOCKS_PER_PAGE
    }
}

/// Determines whether the entire relation below the cursor was swept without
/// budget truncation or unfit spans (`vm_all_swept`).
#[must_use]
pub const fn vm_all_swept(
    incomplete: bool,
    unfit_count: usize,
    floor: u64,
    lease_cursor: u64,
    meta_next_vblock: u64,
) -> bool {
    let target = if lease_cursor != u64::MAX {
        lease_cursor
    } else {
        meta_next_vblock
    };
    !incomplete && unfit_count == 0 && floor >= target
}

/// Marks the even (all-visible) bits of `[lo, hi]` overlapping
/// `[base, base + SIFT_VM_BLOCKS_PER_PAGE)` in `words` (`sift_rs_vm_words_mark`).
pub fn vm_words_mark(words: &mut [u64], base: u64, lo: u64, hi: u64) {
    let last = base.saturating_add(SIFT_VM_BLOCKS_PER_PAGE - 1);
    if hi < base || lo > last || words.is_empty() {
        return;
    }
    let lo_rel = lo.max(base) - base;
    let hi_rel = hi.min(last) - base;
    let w_start = (lo_rel / SIFT_VM_BLOCKS_PER_WORD) as usize;
    let w_end = ((hi_rel / SIFT_VM_BLOCKS_PER_WORD) as usize).min(words.len() - 1);
    for (w, slot) in words.iter_mut().enumerate().take(w_end + 1).skip(w_start) {
        let mut m = SIFT_VM_EVEN_BITS;
        if w == w_start {
            m &= !0u64 << ((lo_rel % SIFT_VM_BLOCKS_PER_WORD) * SIFT_VM_BITS_PER_BLOCK);
        }
        if w == w_end {
            m &= !0u64
                >> ((SIFT_VM_BLOCKS_PER_WORD - 1 - (hi_rel % SIFT_VM_BLOCKS_PER_WORD))
                    * SIFT_VM_BITS_PER_BLOCK);
        }
        *slot |= m;
    }
}

/// Computes uncovered virtual block gaps in `[0, limit)` given sorted `clean`
/// and `unfit` inclusive `(lo, hi)` span lists (`sift_vm_orphan_gaps`).
#[must_use]
pub fn vm_compute_orphan_gaps(
    clean: &[(u64, u64)],
    unfit: &[(u64, u64)],
    limit: u64,
) -> Vec<VmGapRange> {
    let mut gaps = Vec::new();
    let mut next = 0u64;
    let mut c = 0usize;
    let mut u = 0usize;
    loop {
        if next >= limit || (c >= clean.len() && u >= unfit.len()) {
            break;
        }
        let (lo, hi) = if c < clean.len() && (u == unfit.len() || clean[c].0 <= unfit[u].0) {
            let cur = clean[c];
            c += 1;
            cur
        } else {
            let cur = unfit[u];
            u += 1;
            cur
        };
        if lo >= limit {
            break;
        }
        if next < lo {
            gaps.push(VmGapRange::new(next as u32, (lo - 1) as u32));
        }
        next = if hi >= limit {
            limit
        } else {
            next.max(hi.saturating_add(1))
        };
    }
    if next < limit {
        gaps.push(VmGapRange::new(next as u32, (limit - 1) as u32));
    }
    gaps
}

/// Binary-searches sorted disjoint `gaps` for `blk` (`sift_vm_orphan_gap`).
#[must_use]
pub fn vm_orphan_gap_contains(gaps: &[VmGapRange], blk: u32) -> bool {
    let idx = gaps.partition_point(|g| g.hi < blk);
    idx < gaps.len() && gaps[idx].contains(blk)
}

/// Binary-searches sorted `vblocks` for `blk` (`sift_vm_swept_find`).
#[must_use]
pub fn vm_swept_find_idx(vblocks: &[u32], blk: u32) -> Option<usize> {
    vblocks.binary_search(&blk).ok()
}

/// Tests whether `(blk, off)` is reaped according to the partial-vblock live
/// bitmap and uncovered gap ranges (`sift_vm_orphan_reaped`).
#[must_use]
pub fn vm_orphan_reaped_check(
    blk: u32,
    off: u16,
    swept_idx: Option<usize>,
    live_words: Option<&[u64]>,
    gaps: &[VmGapRange],
) -> bool {
    let Some(idx) = swept_idx else {
        return vm_orphan_gap_contains(gaps, blk);
    };
    let off_u = usize::from(off);
    if off_u < 1 || off_u > usize::from(SIFT_TBL_ROWS_PER_VBLOCK) {
        return true;
    }
    let Some(live) = live_words else {
        return true;
    };
    let word_idx = idx * SIFT_TBL_OFFMASK_WORDS + (off_u / 64);
    let Some(&word) = live.get(word_idx) else {
        return true;
    };
    (word & (1u64 << (off_u % 64))) == 0
}

pub const SIFT_VM_LOCK_SLOTS: usize = 32;
pub(crate) const SIFT_ROCOMPAT_TTL: u64 = 1 << 4;
pub(crate) const SIFT_ROCOMPAT_TABLE_VM: u64 = 1 << 5;
pub(crate) const SIFT_META_FLAG_VM_ORPHANS: u32 = 1 << 4;
pub(crate) const SIFT_PD_TID_MASK: u64 = (1u64 << 48) - 1;
pub(crate) const SIFT_VM_ALL_VISIBLE: u8 = 0x01;
pub(crate) const SIFT_VM_ALL_FROZEN: u8 = 0x02;
pub(crate) const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;
const XID_SPAN: u64 = 1u64 << 31;

/// Newer of two 32-bit XIDs under wraparound order (`vm_newx`).
#[must_use]
pub const fn xid_newest(a: u32, b: u32) -> u32 {
    if xid_follows(b, a) { b } else { a }
}

/// 32-bit horizon XID for a VM WAL record (`sift_vm_horizon_xid`).
#[must_use]
pub const fn vm_horizon_xid(fx: u64, next: u64) -> u32 {
    let age = next.saturating_sub(fx);
    if fx != 0 && age < XID_SPAN {
        fx as u32
    } else {
        0
    }
}

/// VM lock stripe index for a virtual block (`sift_vm_stripe`).
#[must_use]
pub const fn vm_stripe(vblock: u32) -> usize {
    ((vblock as u64 / SIFT_VM_BLOCKS_PER_WORD) as usize) % SIFT_VM_LOCK_SLOTS
}
