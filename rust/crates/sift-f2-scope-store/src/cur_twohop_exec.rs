//! Safe Rust state machines for scope currency caches (`ScopeWatermark`,
//! `ScopeRangeResume`), AM root ring cache (`ScopeRootRingCache`), part/row
//! matching, two-hop group-run joins, bridge coverage walk, and scope open/layout
//! helpers (`cur.c`, `twohop.c`, `am.c`, `scope.c`, `bridge.c`).

use std::collections::HashSet;

use sift_f2_cube::SiftMeasMask;

pub const SCOPE_JOURNALS: usize = 3;
pub const CONN_STAMP_BYTES: usize = 16;
pub(crate) const SCOPE_ROOT_CACHE_SIZE: usize = 32;

pub type JournalStamps = [[u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];

pub fn journal_stamps_from_meta(meta: &[[u8; 24]]) -> JournalStamps {
    let mut stamps = JournalStamps::default();
    for (dst, src) in stamps.iter_mut().zip(meta) {
        dst.copy_from_slice(&src[..CONN_STAMP_BYTES]);
    }
    stamps
}

/// RelFileLocator key `(spc_oid, db_oid, rel_number)`.
pub use sift_abi::ffi::CRelFileLocator as LocatorKey;

/// Safe backend-local journal watermark cache (`watermark` in `cur.c`).
#[derive(Clone, Debug, Default)]
pub struct WatermarkState {
    pub locator: LocatorKey,
    pub gen_id: u64,
    pub stamps: JournalStamps,
}

impl WatermarkState {
    pub fn matches(&self, loc: LocatorKey, gen_id: u64) -> bool {
        gen_id != 0 && self.gen_id == gen_id && self.locator == loc
    }

    pub fn ahead_of_meta(
        &self,
        loc: LocatorKey,
        gen_id: u64,
        meta_stamps: &JournalStamps,
        nj: usize,
    ) -> bool {
        if !self.matches(loc, gen_id) {
            return false;
        }
        let n = nj.min(SCOPE_JOURNALS);
        (0..n).any(|j| self.stamps[j] != meta_stamps[j])
    }

    pub fn resolve_stamps(
        &self,
        loc: LocatorKey,
        gen_id: u64,
        meta_stamps: &JournalStamps,
        nj: usize,
    ) -> JournalStamps {
        if self.matches(loc, gen_id) {
            return self.stamps;
        }
        let mut out = [[0u8; CONN_STAMP_BYTES]; SCOPE_JOURNALS];
        let n = nj.min(SCOPE_JOURNALS);
        out[..n].copy_from_slice(&meta_stamps[..n]);
        out
    }

    pub fn update(&mut self, loc: LocatorKey, gen_id: u64, stamps: JournalStamps) {
        self.locator = loc;
        self.gen_id = gen_id;
        self.stamps = stamps;
    }
}

/// Safe backend-local range-resume cursor (`range_resume` in `cur.c`).
#[derive(Clone, Debug, Default)]
pub struct RangeResumeState {
    pub locator: LocatorKey,
    pub ord: i32,
    pub gen_id: u64,
    pub after_member: i64,
    pub stamps: JournalStamps,
}

impl RangeResumeState {
    pub fn record(
        &mut self,
        loc: LocatorKey,
        ord: i32,
        gen_id: u64,
        after_member: i64,
        stamps: Option<JournalStamps>,
    ) {
        if gen_id != 0
            && after_member < i64::MAX
            && let Some(st) = stamps
        {
            self.locator = loc;
            self.ord = ord;
            self.gen_id = gen_id;
            self.after_member = after_member;
            self.stamps = st;
        } else {
            self.gen_id = 0;
        }
    }

    pub fn clear(&mut self, loc: LocatorKey, ord: i32) {
        if self.gen_id != 0 && self.ord == ord && self.locator == loc {
            self.gen_id = 0;
        }
    }

    pub fn match_start(
        &self,
        loc: LocatorKey,
        ord: i32,
        meta_gen: u64,
    ) -> Option<(i64, JournalStamps)> {
        if self.gen_id == 0
            || self.ord != ord
            || self.gen_id != meta_gen
            || self.locator != loc
            || self.after_member == i64::MAX
        {
            return None;
        }
        Some((self.after_member + 1, self.stamps))
    }

    pub fn invalidate(&mut self) {
        self.gen_id = 0;
    }
}

#[derive(Clone, Debug)]
struct ScopeRootSlot<H, R> {
    locator: LocatorKey,
    link_blk: u32,
    nlinks: u32,
    link_gen: u64,
    header: H,
    root: Option<R>,
}

#[derive(Clone, Debug)]
pub struct ScopeRootRingCache<H, R> {
    slots: Vec<ScopeRootSlot<H, R>>,
    next_slot: usize,
}

impl<H, R> Default for ScopeRootRingCache<H, R> {
    fn default() -> Self {
        Self {
            slots: Vec::with_capacity(SCOPE_ROOT_CACHE_SIZE),
            next_slot: 0,
        }
    }
}

impl<H: Copy, R: Copy> ScopeRootRingCache<H, R> {
    pub fn lookup(
        &self,
        loc: LocatorKey,
        link_blk: u32,
        nlinks: u32,
        link_gen: u64,
    ) -> Option<(H, Option<R>)> {
        self.slots
            .iter()
            .find(|s| {
                s.locator == loc
                    && s.link_blk == link_blk
                    && s.nlinks == nlinks
                    && s.link_gen == link_gen
            })
            .map(|s| (s.header, s.root))
    }

    pub fn insert(
        &mut self,
        locator: LocatorKey,
        link_blk: u32,
        nlinks: u32,
        link_gen: u64,
        header: H,
        root: Option<R>,
    ) {
        let slot = ScopeRootSlot {
            locator,
            link_blk,
            nlinks,
            link_gen,
            header,
            root,
        };
        if let Some(existing) = self.slots.iter_mut().find(|s| s.locator == locator) {
            *existing = slot;
        } else if self.slots.len() < SCOPE_ROOT_CACHE_SIZE {
            self.slots.push(slot);
        } else {
            self.slots[self.next_slot] = slot;
            self.next_slot = (self.next_slot + 1) % SCOPE_ROOT_CACHE_SIZE;
        }
    }
}

/// Compacts `keys` in place, keeping entries where `nkeys_filter == 0 || kept[i] == false`
/// (`sift_f2s_pair_edits` in `cur.c`). Returns the new length.
pub fn filter_unkept_edits(keys: &mut [i64], kept: Option<&[bool]>, nkeys_filter: u32) -> usize {
    if nkeys_filter == 0 {
        return keys.len();
    }
    let Some(ksl) = kept else {
        return keys.len();
    };
    let mut n = 0usize;
    for i in 0..keys.len() {
        if !ksl[i] {
            keys[n] = keys[i];
            n += 1;
        }
    }
    n
}

/// Walks the compaction bridge graph for `retired`, returning `Some((covered_gens, unnamed_rows))`
/// or `None` if any chain fails to reach a live part (`sift_f2s_bridge_coverage` in `bridge.c`).
#[derive(Debug)]
pub struct BridgeLookupRec {
    pub old_gens: Vec<(u64, u64)>, // (part_gen, live_rows)
    pub new_gens: Vec<u64>,
}

pub fn walk_bridge_coverage<E>(
    retired: &[u64],
    live: &HashSet<u64>,
    named: &HashSet<u64>,
    max_hops: u32,
    mut lookup: impl FnMut(u64) -> Result<Option<BridgeLookupRec>, E>,
) -> Result<Option<(Vec<u64>, u64)>, E> {
    let mut covered = Vec::new();
    let mut walked: HashSet<u64> = HashSet::new();
    let mut replacements: HashSet<u64> = HashSet::new();
    let mut seen_inputs: HashSet<u64> = HashSet::new();
    let mut inputs: Vec<(u64, u64)> = Vec::new();

    fn visit<E>(
        gen_id: u64,
        hop: u32,
        max_hops: u32,
        live: &HashSet<u64>,
        named: &HashSet<u64>,
        covered: &mut Vec<u64>,
        walked: &mut HashSet<u64>,
        replacements: &mut HashSet<u64>,
        seen_inputs: &mut HashSet<u64>,
        inputs: &mut Vec<(u64, u64)>,
        lookup: &mut impl FnMut(u64) -> Result<Option<BridgeLookupRec>, E>,
    ) -> Result<bool, E> {
        if live.contains(&gen_id) {
            covered.push(gen_id);
            return Ok(true);
        }
        if hop == max_hops {
            return Ok(false);
        }
        let Some(rec) = lookup(gen_id)? else {
            return Ok(false);
        };
        let Some(&(first_old, _)) = rec.old_gens.first() else {
            return Ok(false);
        };
        if !walked.insert(first_old) {
            return Ok(true);
        }
        for &ng in &rec.new_gens {
            replacements.insert(ng);
            if !visit(
                ng,
                hop + 1,
                max_hops,
                live,
                named,
                covered,
                walked,
                replacements,
                seen_inputs,
                inputs,
                lookup,
            )? {
                return Ok(false);
            }
        }
        for &(og, live_rows) in &rec.old_gens {
            if !named.contains(&og) && seen_inputs.insert(og) {
                inputs.push((og, live_rows));
            }
        }
        Ok(true)
    }

    for &rg in retired {
        if !visit(
            rg,
            0,
            max_hops,
            live,
            named,
            &mut covered,
            &mut walked,
            &mut replacements,
            &mut seen_inputs,
            &mut inputs,
            &mut lookup,
        )? {
            return Ok(None);
        }
    }
    let unnamed_rows: u64 = inputs
        .iter()
        .filter(|(g, _)| !replacements.contains(g))
        .map(|(_, rows)| *rows)
        .sum();
    Ok(Some((covered, unnamed_rows)))
}

/// Applies base-bins mask overrides onto `bin_meas` and `bin_cuts` for
/// `sift_f2_scope_layout_storage` (`scope.c`).
pub fn apply_layout_base_bins(
    base_nmeas: usize,
    has_base_bins: bool,
    meta_bin_meas: SiftMeasMask,
    meta_bin_cuts: &[[f64; 2]],
    cfg_bin_meas: &mut SiftMeasMask,
    cfg_bin_cuts: &mut [[f64; 2]],
) {
    let base_mask = SiftMeasMask::low_bits(base_nmeas as u32);
    *cfg_bin_meas = cfg_bin_meas.andnot(base_mask);
    for c in cfg_bin_cuts.iter_mut().take(base_nmeas) {
        *c = [0.0, 0.0];
    }
    if has_base_bins {
        let bins = meta_bin_meas.and(base_mask);
        *cfg_bin_meas = cfg_bin_meas.or(bins);
        for m in 0..base_nmeas {
            if bins.test(m as u32) {
                cfg_bin_cuts[m] = meta_bin_cuts[m];
            }
        }
    }
}
