//! Visibility-map dirty-block set (`vacuum/vm.{h,c}`) and hoisted sparse VACUUM
//! discovery + hash-bucket ordered `SEC_TID_HASH` probing (`vac_sparse.{h,c}`).

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_l0::{INVALID_XID, PartSpec, PendDelRec, XidOracle, pack_tid, tid_block_bit};
use sift_f2_manifest::{BoundBytes, ManifestEngine, SiftPartDesc};
use sift_f2_part::{Part, PartHost, TidHashReader};
use sift_granule::GranuleView;
use sift_host::{Host, RelHandle, SiftError};

use crate::alloc::read_part_granules;

use crate::dead::{CompactAction, CompactResult};
use crate::merge::{CompactExecOpts, execute_compaction};

pub const SIFT_VM_BLOCKS_PER_WORD: u32 = 32;
pub const SIFT_VM_ALL_VISIBLE_BITS: u64 = 0x5555_5555_5555_5555;
pub const SIFT_SPARSE_VACUUM_BLOCKS: usize = 250_000;
pub const SIFT_SPARSE_DIRTY_SHARE: usize = 16;
pub const SIFT_SPARSE_HASH_BATCH: usize = 16_384;
pub const SIFT_SPARSE_DENSITY_WARMUP: usize = 32;
pub const MAX_HEAP_TUPLES_PER_PAGE: u16 = 291;

/// 64-bit Bloom bit for a heap block (`sift_vm_blk_bit`).
#[inline]
pub const fn vm_blk_bit(blk: u32) -> u64 {
    1u64 << (((blk as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58)
}

#[inline]
const fn range_mask(lo: u32, hi: u32) -> u64 {
    (u64::MAX << (lo % 64)) & (u64::MAX >> (63 - (hi % 64)))
}

/// 2-level bitmap of heap blocks not marked all-visible in PostgreSQL's visibility map
/// (`SiftVmDirtySet`).
#[derive(Clone, Debug, Default)]
pub struct VmDirtySet {
    pub nheap_blocks: u32,
    pub blocks: Vec<u64>,
    pub nonempty: Vec<u64>,
    pub all_dirty: bool,
}

impl VmDirtySet {
    /// Initializes an empty (all-visible) dirty set for a heap of `nheap_blocks` blocks
    /// (`sift_vm_dirty_init`).
    pub fn new(nheap_blocks: u32) -> Self {
        let nwords = (nheap_blocks as usize).div_ceil(64);
        let nnonempty = nwords.div_ceil(64);
        Self {
            nheap_blocks,
            blocks: vec![0u64; nwords],
            nonempty: vec![0u64; nnonempty],
            all_dirty: false,
        }
    }

    /// Conservative fallback set treating every block as dirty.
    pub fn all_dirty(nheap_blocks: u32) -> Self {
        Self {
            nheap_blocks,
            blocks: Vec::new(),
            nonempty: Vec::new(),
            all_dirty: true,
        }
    }

    fn add_bits(&mut self, word_idx: usize, bits: u64) {
        if bits == 0 || word_idx >= self.blocks.len() {
            return;
        }
        self.blocks[word_idx] |= bits;
        self.nonempty[word_idx / 64] |= 1u64 << (word_idx % 64);
    }

    /// Marks one heap block dirty.
    pub fn mark_dirty(&mut self, blk: u32) {
        if self.all_dirty || blk >= self.nheap_blocks {
            return;
        }
        let w = (blk / 64) as usize;
        self.add_bits(w, 1u64 << (blk % 64));
    }

    /// Scans raw 2-bits-per-block PostgreSQL VM words for `[base, base + 32 * words.len())`
    /// (`sift_vm_dirty_scan_words`). `base` must be a multiple of 32.
    pub fn scan_words(&mut self, base: u32, words: &[u64]) {
        if self.all_dirty {
            return;
        }
        for (w, &word) in words.iter().enumerate() {
            let b = u64::from(base) + (w as u64) * u64::from(SIFT_VM_BLOCKS_PER_WORD);
            if b >= u64::from(self.nheap_blocks) {
                break;
            }
            let mut clear = !word & SIFT_VM_ALL_VISIBLE_BITS;
            clear = (clear | (clear >> 1)) & 0x3333_3333_3333_3333;
            clear = (clear | (clear >> 2)) & 0x0F0F_0F0F_0F0F_0F0F;
            clear = (clear | (clear >> 4)) & 0x00FF_00FF_00FF_00FF;
            clear = (clear | (clear >> 8)) & 0x0000_FFFF_0000_FFFF;
            clear = (clear | (clear >> 16)) & 0xFFFF_FFFF;
            self.add_bits((b / 64) as usize, clear << (b % 64));
        }
    }

    /// Returns `true` if `blk` may contain dead tuples (`sift_vm_dirty_contains`).
    #[inline]
    pub fn contains(&self, blk: u32) -> bool {
        self.all_dirty
            || blk >= self.nheap_blocks
            || (self.blocks[(blk / 64) as usize] & (1u64 << (blk % 64))) != 0
    }

    fn next_nonempty(&self, first: u32, last: u32) -> u32 {
        if first > last {
            return last + 1;
        }
        for w in (first / 64)..=(last / 64) {
            let lo = first.max(w * 64);
            let hi = last.min(w * 64 + 63);
            let bits = self.nonempty[w as usize] & range_mask(lo, hi);
            if bits != 0 {
                return w * 64 + bits.trailing_zeros();
            }
        }
        last + 1
    }

    fn dirty_in_word(&self, w: u32, lo: u32, hi: u32) -> u64 {
        let rlo = lo.max(w * 64);
        let rhi = hi.min(w * 64 + 63);
        self.blocks[w as usize] & range_mask(rlo, rhi)
    }

    fn overlaps_impl(&self, lo: u32, hi: u32, bloom: u64) -> bool {
        if self.all_dirty || hi >= self.nheap_blocks {
            return true;
        }
        if lo > hi || bloom == 0 {
            return false;
        }
        let last = hi / 64;
        let mut w = self.next_nonempty(lo / 64, last);
        while w <= last {
            let mut bits = self.dirty_in_word(w, lo, hi);
            if bloom == u64::MAX && bits != 0 {
                return true;
            }
            while bits != 0 {
                let blk = w * 64 + bits.trailing_zeros();
                if (bloom & vm_blk_bit(blk)) != 0 {
                    return true;
                }
                bits &= bits - 1;
            }
            w = self.next_nonempty(w + 1, last);
        }
        false
    }

    /// Returns `true` if any block in `[lo, hi]` may hold a dead item (`sift_vm_dirty_overlaps`).
    #[inline]
    pub fn overlaps(&self, lo: u32, hi: u32) -> bool {
        self.overlaps_impl(lo, hi, u64::MAX)
    }

    /// Bloom-filtered range overlap check (`sift_vm_dirty_overlaps_bloom`).
    #[inline]
    pub fn overlaps_bloom(&self, lo: u32, hi: u32, bloom: u64) -> bool {
        self.overlaps_impl(lo, hi, bloom)
    }

    /// Collects all dirty block numbers in `[lo, hi]` up to `max_out`.
    /// Returns `None` if `all_dirty`, `hi >= nheap_blocks`, or count exceeds `max_out`
    /// (`sift_vm_dirty_collect`).
    pub fn collect(&self, lo: u32, hi: u32, max_out: usize) -> Option<Vec<u32>> {
        if self.all_dirty || hi >= self.nheap_blocks {
            return None;
        }
        if lo > hi {
            return Some(Vec::new());
        }
        let mut out = Vec::new();
        let last = hi / 64;
        let mut w = self.next_nonempty(lo / 64, last);
        while w <= last {
            let mut bits = self.dirty_in_word(w, lo, hi);
            while bits != 0 {
                if out.len() >= max_out {
                    return None;
                }
                out.push(w * 64 + bits.trailing_zeros());
                bits &= bits - 1;
            }
            w = self.next_nonempty(w + 1, last);
        }
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// Hoisted Global Sparse VACUUM (`vac_sparse.{h,c}`)
// ---------------------------------------------------------------------------

/// Returns `true` when the projected dead TID density exceeds `max_dead` after warmup
/// (`sparse_too_dense`).
#[inline]
pub fn sparse_too_dense(ndead: usize, scanned: usize, ndirty: usize, max_dead: usize) -> bool {
    scanned >= SIFT_SPARSE_DENSITY_WARMUP
        && (ndead as u128) * (ndirty as u128) > (max_dead as u128) * (scanned as u128)
}

/// Binary-searches sorted `tids` for the half-open slice `[from..to)` within `[lo..=hi]`
/// (`sift_vac_sparse_range`).
pub fn sparse_range(tids: &[u64], lo: u64, hi: u64) -> (usize, usize) {
    let from = tids.partition_point(|&t| t < lo);
    let to = from + tids[from..].partition_point(|&t| t <= hi);
    (from, to)
}

/// Globally collects sorted dead TIDs across all dirty VM blocks when the dirty fraction
/// is at most `1 / SIFT_SPARSE_DIRTY_SHARE` and dead TIDs stay within `max_dead`
/// (`sift_vac_sparse_collect`).
pub fn sparse_collect<F>(vm: &VmDirtySet, max_dead: usize, mut is_dead_tid: F) -> Option<Vec<u64>>
where
    F: FnMut(u32, u16) -> bool,
{
    if vm.all_dirty || vm.nheap_blocks == 0 {
        return None;
    }
    let max_dirty = SIFT_SPARSE_VACUUM_BLOCKS
        .min((vm.nheap_blocks as usize) / SIFT_SPARSE_DIRTY_SHARE)
        .max(64);
    let dirty_blks = vm.collect(0, vm.nheap_blocks - 1, max_dirty)?;
    if dirty_blks.is_empty() {
        return Some(Vec::new());
    }
    let ndirty = dirty_blks.len();
    let cap = max_dead.max(64);
    let mut dead_tids = Vec::new();
    for (b_idx, &blk) in dirty_blks.iter().enumerate() {
        if sparse_too_dense(dead_tids.len(), b_idx, ndirty, cap) {
            return None;
        }
        for off in 1..=MAX_HEAP_TUPLES_PER_PAGE {
            if is_dead_tid(blk, off) {
                if dead_tids.len() >= cap {
                    return None;
                }
                dead_tids.push(pack_tid(blk, off));
            }
        }
    }
    Some(dead_tids)
}

/// Returns `true` if a granule with `[tid_min, tid_max]` + `blk_bloom` may hold any TID in
/// sorted `part_tids` (`sift_vac_sparse_granule_hits`).
pub fn sparse_granule_hits(tid_min: u64, tid_max: u64, blk_bloom: u64, part_tids: &[u64]) -> bool {
    if part_tids.is_empty() {
        return false;
    }
    let (from, to) = sparse_range(part_tids, tid_min, tid_max);
    for &tid in &part_tids[from..to] {
        if (blk_bloom & tid_block_bit(tid)) != 0 {
            return true;
        }
    }
    false
}

/// Batch-probes `SEC_TID_HASH` of `part` for sorted `tids` and verifies each candidate against
/// the granule's actual TID stream, returning matching [`PendDelRec`]s
/// (`sift_vac_sparse_probe_hash`).
pub fn sparse_probe_tid_hash<H: Host + PartHost>(
    host: &H,
    rel: RelHandle,
    part: &Part,
    tids: &[u64],
) -> Result<(Vec<PendDelRec>, u64), SiftError> {
    if tids.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let Some(reader) = TidHashReader::open(host, rel, part, part.hdr.nrows)? else {
        return Ok((Vec::new(), 0));
    };
    let pg = read_part_granules(host, rel, part, "sparse probe")?;
    let (gdescs, data_bytes) = (pg.gdescs, pg.data);

    let mut verify: Vec<(u32, u32, u64)> = Vec::new();
    let mut probes_done = 0u64;
    for chunk in tids.chunks(SIFT_SPARSE_HASH_BATCH) {
        for &tid in chunk {
            probes_done += 1;
            for hit in reader.find(host, rel, part, tid)? {
                let g = hit.granule_id;
                let Some(gd) = gdescs.get(g as usize) else {
                    continue;
                };
                let row = hit.row_idx.saturating_sub(gd.row_base as u32);
                if row < u32::from(gd.nrows) {
                    verify.push((g, row, tid));
                }
            }
        }
    }
    verify.sort_unstable();
    verify.dedup();

    let mut matched = Vec::new();
    let mut i = 0usize;
    while i < verify.len() {
        let g = verify[i].0;
        let mut end = i + 1;
        while end < verify.len() && verify[end].0 == g {
            end += 1;
        }
        let gd = &gdescs[g as usize];
        let start = gd.data_off as usize;
        let stop = start + gd.data_len as usize;
        let gv = GranuleView::open(&data_bytes[start..stop], Some(gd), None)?;
        let gtids = gv.decode_tids(host)?;
        for &(_, row, tid) in &verify[i..end] {
            if gtids.get(row as usize).copied() == Some(tid) {
                matched.push(PendDelRec {
                    tid,
                    xmax: INVALID_XID,
                    cmax: 0,
                });
            }
        }
        i = end;
    }
    Ok((matched, probes_done))
}

/// Sparse-part vacuum rewrite: rewrites a single sparse-dead part, physically dropping all
/// settled dead rows and publishing atomically via [`ManifestEngine`].
#[allow(clippy::too_many_arguments)]
pub fn sparse_vacuum_rewrite<
    H: Host + PartHost,
    L: BlockLifecycleHooks + Copy,
    O: XidOracle + ?Sized,
>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    part_gen: u64,
    spec: &PartSpec,
    horizon: u64,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<(Vec<SiftPartDesc>, CompactResult), SiftError> {
    let opts = CompactExecOpts {
        action: CompactAction::DropDead,
        horizon,
        keep_level: true,
        ..CompactExecOpts::default()
    };
    execute_compaction(
        engine,
        part_id,
        key_lo,
        &[part_gen],
        spec,
        &opts,
        horizons,
        oracle,
    )
}
