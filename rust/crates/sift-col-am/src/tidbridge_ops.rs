//! Pure-Rust Roaring-style superblock/page TID bridge probe and indexing algorithms
//! (`src/core/tidbridge.c`, `flip7_core_root/tidbridge_probe.rs`).

pub const TIDB_OFFMASK_WORDS: usize = 8;
pub const TIDB_MAX_OFFSET: usize = TIDB_OFFMASK_WORDS * 64;
pub const TIDP_ARRAY: u8 = 0;
pub const TIDP_BITMAP: u8 = 1;
pub const TIDP_LOSSY: u8 = 2;

use sift_abi::hash::SIFT_FIB64;

/// Probe outcome matching `SiftTidProbe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TidProbeState {
    No = 0,
    Exact = 1,
    Lossy = 2,
}

/// Abstract read-only view of a `SiftTidBridgeSB` (independent of `SIFT_SB_SHIFT`).
pub trait TidBridgeSbView {
    fn sb_id(&self) -> u32;
    fn first_page_idx(&self) -> u32;
    fn page_mask(&self) -> &[u64];
    fn lossy_mask(&self) -> &[u64];
    fn sb_blk_bloom(&self) -> u64;
}

/// Abstract mutable view of a `SiftTidBridgeSB` for finalization indexing.
pub trait TidBridgeSbMut: TidBridgeSbView {
    fn set_first_page_idx(&mut self, idx: u32);
    fn add_active_pages(&mut self, n: u32);
    fn or_blk_bloom(&mut self, bit: u64);
}

/// Abstract read-only view of a `SiftTidBridgePage`.
pub trait TidBridgePageView: Copy {
    fn kind(&self) -> u8;
    fn n(&self) -> u8;
    fn payload_off(&self) -> u32;
    fn side_off(&self) -> u32;
}

#[inline]
pub const fn tid_bloom_bit(blk: u32) -> u64 {
    1u64 << (((blk as u64).wrapping_mul(SIFT_FIB64)) >> 58)
}

#[inline]
pub const fn exact_before_mask(page_mask: &[u64], lossy_mask: &[u64], page: usize) -> u32 {
    let mut n = 0u32;
    let wi = page / 64;
    let mut w = 0usize;
    while w < wi {
        n += (page_mask[w] & !lossy_mask[w]).count_ones();
        w += 1;
    }
    let bit = 1u64 << (page & 63);
    n + (page_mask[wi] & !lossy_mask[wi] & (bit - 1)).count_ones()
}

/// Binary searches sorted superblocks `sbs` for `sb`.
#[inline]
pub fn find_sb<S: TidBridgeSbView>(sbs: &[S], sb: u32) -> Option<usize> {
    sbs.binary_search_by_key(&sb, S::sb_id).ok()
}

/// Locates page index for `blk` inside finalized `sbs`.
pub fn locate_page_idx<S: TidBridgeSbView>(
    sbs: &[S],
    sb_shift: u32,
    blk: u32,
) -> (TidProbeState, usize) {
    let sb_pages = 1usize << sb_shift;
    let pg = (blk as usize) & (sb_pages - 1);
    let Some(si) = find_sb(sbs, blk >> sb_shift) else {
        return (TidProbeState::No, 0);
    };
    let s = &sbs[si];
    let bit = 1u64 << (pg & 63);
    if (s.page_mask()[pg / 64] & bit) == 0 {
        return (TidProbeState::No, 0);
    }
    if (s.lossy_mask()[pg / 64] & bit) != 0 {
        return (TidProbeState::Lossy, 0);
    }
    let idx = s.first_page_idx() + exact_before_mask(s.page_mask(), s.lossy_mask(), pg);
    (TidProbeState::Exact, idx as usize)
}

/// Tests whether `off` (1-based) is present in page `p`, returning its rank within the page.
pub fn page_has_offset<P: TidBridgePageView>(
    p: &P,
    array_pool: &[u16],
    bm_pool: &[[u64; TIDB_OFFMASK_WORDS]],
    off: usize,
) -> Option<u32> {
    if !(1..=TIDB_MAX_OFFSET).contains(&off) {
        return None;
    }
    if p.kind() == TIDP_ARRAY {
        let start = p.payload_off() as usize;
        let len = p.n() as usize;
        let a = &array_pool[start..start + len];
        for (i, &v) in a.iter().enumerate() {
            if (v as usize) > off {
                break;
            }
            if (v as usize) == off {
                return Some(i as u32);
            }
        }
        None
    } else {
        let row = &bm_pool[p.payload_off() as usize];
        let b = off - 1;
        if ((row[b / 64] >> (b & 63)) & 1) == 0 {
            return None;
        }
        let mut rank: u32 = row.iter().take(b / 64).map(|&w| w.count_ones()).sum();
        rank += (row[b / 64] & ((1u64 << (b & 63)) - 1)).count_ones();
        Some(rank)
    }
}

/// Locates exact TID `key`, returning `(state, page_idx, rank)`.
pub fn locate_tid<S: TidBridgeSbView, P: TidBridgePageView>(
    sbs: &[S],
    pages: &[P],
    array_pool: &[u16],
    bm_pool: &[[u64; TIDB_OFFMASK_WORDS]],
    sb_shift: u32,
    key: u64,
) -> (TidProbeState, usize, u32) {
    let off = (key & 0xFFFF) as usize;
    if !(1..=TIDB_MAX_OFFSET).contains(&off) {
        return (TidProbeState::No, 0, 0);
    }
    let blk = (key >> 16) as u32;
    let (st, pg_idx) = locate_page_idx(sbs, sb_shift, blk);
    if st != TidProbeState::Exact {
        return (st, 0, 0);
    }
    match page_has_offset(&pages[pg_idx], array_pool, bm_pool, off) {
        Some(rank) => (TidProbeState::Exact, pg_idx, rank),
        None => (TidProbeState::No, 0, 0),
    }
}

/// Checks if any bit in `[lo, hi]` is set in `mask`.
pub fn page_range_any(mask: &[u64], lo: u32, hi: u32) -> bool {
    let mut p = lo;
    while p <= hi {
        let word = mask[(p / 64) as usize] >> (p & 63);
        let span = (hi - p).min(63 - (p & 63)) + 1;
        let sel = if span == 64 {
            u64::MAX
        } else {
            (1u64 << span) - 1
        };
        if (word & sel) != 0 {
            return true;
        }
        let step = 64 - (p & 63);
        match p.checked_add(step) {
            Some(next) => p = next,
            None => break,
        }
    }
    false
}

/// Checks whether a granule `[tid_min, tid_max]` with block bloom `blk_bloom` may match `sbs`.
#[allow(clippy::too_many_arguments)]
pub fn granule_may_match<S: TidBridgeSbView>(
    sbs: &[S],
    sb_shift: u32,
    min_tid: u64,
    max_tid: u64,
    blk_bloom_union: u64,
    tid_min: u64,
    tid_max: u64,
    blk_bloom: u64,
) -> bool {
    if sbs.is_empty()
        || tid_max < min_tid
        || tid_min > max_tid
        || (blk_bloom & blk_bloom_union) == 0
    {
        return false;
    }
    let sb_pages = 1u32 << sb_shift;
    let blk_lo = (tid_min >> 16) as u32;
    let blk_hi = (tid_max >> 16) as u32;
    let sb_lo = blk_lo >> sb_shift;
    let sb_hi = blk_hi >> sb_shift;
    let lo = sbs.partition_point(|e| e.sb_id() < sb_lo);
    for s in &sbs[lo..] {
        if s.sb_id() > sb_hi {
            break;
        }
        if (s.sb_blk_bloom() & blk_bloom) != 0 {
            let pg_lo = if s.sb_id() == sb_lo {
                blk_lo & (sb_pages - 1)
            } else {
                0
            };
            let pg_hi = if s.sb_id() == sb_hi {
                blk_hi & (sb_pages - 1)
            } else {
                sb_pages - 1
            };
            if page_range_any(s.page_mask(), pg_lo, pg_hi) {
                return true;
            }
        }
    }
    false
}

/// Extracts scoring block `b` offset masks from `s` into `out[0..blk_pages]`.
/// Returns `(active_mask, lossy_mask)`.
#[allow(clippy::too_many_arguments)]
pub fn extract_block_mask<S: TidBridgeSbView, P: TidBridgePageView>(
    s: &S,
    pages: &[P],
    array_pool: &[u16],
    bm_pool: &[[u64; TIDB_OFFMASK_WORDS]],
    blk_pages: usize,
    b: usize,
    out: &mut [[u64; TIDB_OFFMASK_WORDS]],
) -> (u64, u64) {
    let per_word = 64 / blk_pages;
    let shift = (b % per_word) * blk_pages;
    let sel = (1u64 << blk_pages) - 1;
    let active = (s.page_mask()[b / per_word] >> shift) & sel;
    let lossy = (s.lossy_mask()[b / per_word] >> shift) & sel;
    let mut todo = active;
    let mut idx = (s.first_page_idx()
        + exact_before_mask(s.page_mask(), s.lossy_mask(), b * blk_pages))
        as usize;

    while todo != 0 {
        let pg = todo.trailing_zeros() as usize;
        todo &= todo - 1;
        if ((lossy >> pg) & 1) != 0 {
            out[pg] = [u64::MAX; TIDB_OFFMASK_WORDS];
        } else {
            let p = &pages[idx];
            idx += 1;
            if p.kind() == TIDP_BITMAP {
                out[pg] = bm_pool[p.payload_off() as usize];
            } else {
                let dst = &mut out[pg];
                *dst = [0; TIDB_OFFMASK_WORDS];
                let start = p.payload_off() as usize;
                for &raw_off in &array_pool[start..start + (p.n() as usize)] {
                    let off = (raw_off as usize) - 1;
                    dst[off / 64] |= 1u64 << (off & 63);
                }
            }
        }
    }
    (active, lossy)
}

/// Indexes sorted superblocks during finalization, returning `(min_tid, max_tid, blk_bloom_union)`.
pub fn index_superblocks<S: TidBridgeSbMut, P: TidBridgePageView>(
    sbs: &mut [S],
    pages: &[P],
    array_pool: &[u16],
    bm_pool: &[[u64; TIDB_OFFMASK_WORDS]],
    sb_shift: u32,
    mut min_tid: u64,
    mut max_tid: u64,
) -> (u64, u64, u64) {
    if sbs.len() > 1 {
        sbs.sort_unstable_by_key(S::sb_id);
    }
    let mut blk_bloom_union = 0u64;
    let mut idx = 0u32;
    for s in sbs.iter_mut() {
        let mut k = 0u32;
        s.set_first_page_idx(idx);
        let nwords = s.page_mask().len();
        let sb_id = s.sb_id();
        for w in 0..nwords {
            let pm = s.page_mask()[w];
            let lm = s.lossy_mask()[w];
            s.add_active_pages(pm.count_ones());
            let mut m = pm;
            while m != 0 {
                let pg = w * 64 + (m.trailing_zeros() as usize);
                m &= m - 1;
                let blk = (sb_id << sb_shift) | (pg as u32);
                let mut lo = ((blk as u64) << 16) | 1;
                let mut hi = ((blk as u64) << 16) | (TIDB_MAX_OFFSET as u64);
                s.or_blk_bloom(tid_bloom_bit(blk));
                if ((lm >> (pg & 63)) & 1) == 0 {
                    let p = &pages[(idx + k) as usize];
                    k += 1;
                    if p.kind() == TIDP_ARRAY {
                        let start = p.payload_off() as usize;
                        let n = p.n() as usize;
                        lo = ((blk as u64) << 16) | (array_pool[start] as u64);
                        hi = ((blk as u64) << 16) | (array_pool[start + n - 1] as u64);
                    } else {
                        let row = &bm_pool[p.payload_off() as usize];
                        let mut first = 0usize;
                        let mut last = TIDB_OFFMASK_WORDS - 1;
                        while row[first] == 0 {
                            first += 1;
                        }
                        while row[last] == 0 {
                            last -= 1;
                        }
                        let lo_off = first * 64 + (row[first].trailing_zeros() as usize) + 1;
                        let hi_off = last * 64 + (63 - row[last].leading_zeros() as usize) + 1;
                        lo = ((blk as u64) << 16) | (lo_off as u64);
                        hi = ((blk as u64) << 16) | (hi_off as u64);
                    }
                }
                min_tid = min_tid.min(lo);
                max_tid = max_tid.max(hi);
            }
        }
        blk_bloom_union |= s.sb_blk_bloom();
        idx += k;
    }
    (min_tid, max_tid, blk_bloom_union)
}

/// Filters a batch of `tids` against finalized bridge slices, writing surviving mask to `live_out`
/// and optional scores to `score_out`. Returns count of surviving rows.
#[allow(clippy::too_many_arguments)]
pub fn probe_vec_slices<S: TidBridgeSbView, P: TidBridgePageView>(
    sbs: &[S],
    pages: &[P],
    array_pool: &[u16],
    bm_pool: &[[u64; TIDB_OFFMASK_WORDS]],
    scores: Option<&[f32]>,
    sb_shift: u32,
    tids: &[u64],
    live_in: Option<&[u64]>,
    live_out: &mut [u64],
    mut score_out: Option<&mut [f32]>,
) -> i32 {
    live_out.fill(0);
    let mut kept = 0i32;
    let mut blk = u32::MAX;
    let mut page_idx = 0usize;
    let mut state = TidProbeState::No;

    for (r, &t) in tids.iter().enumerate() {
        if let Some(live) = live_in
            && ((live[r / 64] >> (r % 64)) & 1) == 0
        {
            continue;
        }
        let b = (t >> 16) as u32;
        if b != blk {
            blk = b;
            let (st, pg) = locate_page_idx(sbs, sb_shift, b);
            state = st;
            page_idx = pg;
        }
        if state == TidProbeState::Exact
            && let Some(rank) =
                page_has_offset(&pages[page_idx], array_pool, bm_pool, (t & 0xFFFF) as usize)
        {
            if let (Some(sc_in), Some(sc_out)) = (scores, score_out.as_deref_mut()) {
                sc_out[r] = sc_in[(pages[page_idx].side_off() + rank) as usize];
            }
            live_out[r / 64] |= 1u64 << (r % 64);
            kept += 1;
        }
    }
    kept
}

impl<const WORDS: usize> TidBridgeSbView for sift_abi::engine::SiftTidBridgeSB<WORDS> {
    #[inline]
    fn sb_id(&self) -> u32 {
        self.sb
    }
    #[inline]
    fn first_page_idx(&self) -> u32 {
        self.first_page_idx
    }
    #[inline]
    fn page_mask(&self) -> &[u64] {
        &self.page_mask
    }
    #[inline]
    fn lossy_mask(&self) -> &[u64] {
        &self.lossy_mask
    }
    #[inline]
    fn sb_blk_bloom(&self) -> u64 {
        self.sb_blk_bloom
    }
}

impl<const WORDS: usize> TidBridgeSbMut for sift_abi::engine::SiftTidBridgeSB<WORDS> {
    #[inline]
    fn set_first_page_idx(&mut self, idx: u32) {
        self.first_page_idx = idx;
    }
    #[inline]
    fn add_active_pages(&mut self, n: u32) {
        self.active_pages += n;
    }
    #[inline]
    fn or_blk_bloom(&mut self, bit: u64) {
        self.sb_blk_bloom |= bit;
    }
}

impl TidBridgePageView for sift_abi::engine::SiftTidBridgePage {
    #[inline]
    fn kind(&self) -> u8 {
        self.kind
    }
    #[inline]
    fn n(&self) -> u8 {
        self.n
    }
    #[inline]
    fn payload_off(&self) -> u32 {
        self.payload_off
    }
    #[inline]
    fn side_off(&self) -> u32 {
        self.side_off
    }
}
