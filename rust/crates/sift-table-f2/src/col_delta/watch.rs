//! Incremental column-delta chain watcher (`watch.c`), ref-counted settled
//! overlay cache (`mapcache.c`), scan/point overlay (`point.c`/`scan.c`), and
//! EPQ / foreign-key verdicts (`epq.c`/`foreign.c`).

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::mvcc::SiftTblVis;
use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_l0::{INVALID_XID, MvccSnapshot, XidOracle, XidStatus};
use sift_f2_manifest::{
    ColDeltaChain, ColDeltaGranMap, ColDeltaPartMap, ColDeltaPatch, ColDeltaPrune,
    DecodedColDeltaPage, SiftColDeltaAnchor, cd_att_bit, read_col_delta_chain,
};
use sift_host::{
    BlockNo, Host, RelHandle, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_SPECIAL_OFFSET, SiftError,
};
use sift_shred::crc32c;

const WATCH_PAGE_DATA_OFF: usize = SIFT_PAGE_DATA_OFFSET as usize;
const WATCH_COL_DELTA_PAGE_HDR_SIZE: usize = 64;
const WATCH_OPAQUE_GEN_OFF: usize = SIFT_PAGE_SPECIAL_OFFSET as usize + 8;

/// Raw-page head snapshot matching C `SiftColDeltaHeadSeen`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchHeadSeenRaw {
    pub generation: u64,
    pub used: u32,
    pub sum: u32,
    pub chain_pages: u16,
    pub prev_blk: u32,
}

/// Extracts `SiftPageGetUsed(page)` from an 8192-byte page slice.
#[inline]
pub fn watch_page_used(page: &[u8]) -> u32 {
    if page.len() < 14 {
        return 0;
    }
    let pd_lower = u16_at(page, 12) as usize;
    pd_lower.saturating_sub(WATCH_PAGE_DATA_OFF) as u32
}

/// Computes a [`WatchHeadSeenRaw`] snapshot for `page[..used]`.
pub fn watch_compute_head_seen(page: &[u8], used: u32) -> Option<WatchHeadSeenRaw> {
    if page.len() < SIFT_RS_BLCKSZ {
        return None;
    }
    let first_off = WATCH_PAGE_DATA_OFF + WATCH_COL_DELTA_PAGE_HDR_SIZE;
    let end_off = (WATCH_PAGE_DATA_OFF + used as usize).min(SIFT_RS_BLCKSZ);
    let rec_slice = if end_off >= first_off {
        &page[first_off..end_off]
    } else {
        &[]
    };
    Some(WatchHeadSeenRaw {
        generation: u64_at(page, WATCH_OPAQUE_GEN_OFF),
        used,
        sum: crc32c(rec_slice),
        chain_pages: u16_at(page, WATCH_PAGE_DATA_OFF + 18),
        prev_blk: u32_at(page, WATCH_PAGE_DATA_OFF + 12),
    })
}

/// Validates that raw 8192-byte page `now` still matches `held` (same generation,
/// depth, predecessor link, monotonic `used`, and identical prefix CRC32C).
pub fn watch_same_page_bytes(held: &WatchHeadSeenRaw, now: &[u8]) -> bool {
    if now.len() < SIFT_RS_BLCKSZ {
        return false;
    }
    let now_used = watch_page_used(now);
    let now_gen = u64_at(now, WATCH_OPAQUE_GEN_OFF);
    let now_prev = u32_at(now, WATCH_PAGE_DATA_OFF + 12);
    let now_chain_pages = u16_at(now, WATCH_PAGE_DATA_OFF + 18);
    if held.generation != now_gen
        || held.chain_pages != now_chain_pages
        || held.prev_blk != now_prev
        || now_used < held.used
    {
        return false;
    }
    let first_off = WATCH_PAGE_DATA_OFF + WATCH_COL_DELTA_PAGE_HDR_SIZE;
    let end_off = WATCH_PAGE_DATA_OFF + held.used as usize;
    let slice = if end_off >= first_off && end_off <= SIFT_RS_BLCKSZ {
        &now[first_off..end_off]
    } else {
        &[]
    };
    crc32c(slice) == held.sum
}

/// Checks whether a watch tuple matches the current manifest/tail/anchor tuple.
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn watch_matches_fields(
    w_npages: i32,
    w_manifest_blk: u32,
    w_manifest_gen: u64,
    w_tail_blk: u32,
    w_delta_head_blkno: u32,
    manifest_blk: u32,
    manifest_gen: u64,
    tail_blk: u32,
    delta_head_blkno: u32,
    npages: i32,
) -> bool {
    w_npages == npages
        && w_manifest_blk == manifest_blk
        && w_manifest_gen == manifest_gen
        && w_tail_blk == tail_blk
        && w_delta_head_blkno == delta_head_blkno
}

/// Decision for visiting a single directory entry during `sift_col_delta_watch_read`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WatchEntryAction {
    /// Entry is the previously watched head page: verify `blkno == watch.blk` and read head.
    ReadHead,
    /// Entry is pruned out before the newest page; caller accumulates `skipped_bloom`.
    Skip { add_skipped_bloom: u64 },
    /// Entry must be read, link-checked against `(depth = i + 1, prev_blk)`, and visited from 0.
    ReadNew {
        expected_depth: i32,
        expected_prev: u32,
    },
    /// Watch mismatch: abort incremental read.
    Mismatch,
}

/// Computes the exact action for directory entry `i` during an incremental watch walk
/// (`watch_walk_entry` in `pg_bridge.c`).
#[allow(clippy::too_many_arguments)]
pub const fn watch_decide_entry(
    i: i32,
    watch_npages: i32,
    watch_blk: u32,
    anchor_npages: i32,
    entry_blkno: u32,
    entry_part_gen: u64,
    entry_attnum_bloom: u64,
    entry_wanted: bool,
    prune_present: bool,
    prune_part_gen: u64,
    prev_blk: u32,
) -> WatchEntryAction {
    if i < watch_npages {
        if entry_blkno == watch_blk {
            WatchEntryAction::ReadHead
        } else {
            WatchEntryAction::Mismatch
        }
    } else if i < anchor_npages - 1 && !entry_wanted {
        let add = if prune_present
            && (prune_part_gen == 0 || entry_part_gen == 0 || entry_part_gen == prune_part_gen)
        {
            entry_attnum_bloom
        } else {
            0
        };
        WatchEntryAction::Skip {
            add_skipped_bloom: add,
        }
    } else {
        WatchEntryAction::ReadNew {
            expected_depth: i + 1,
            expected_prev: prev_blk,
        }
    }
}

/// Validates reverse-walk step invariants for `sift_col_delta_walk_reverse`.
pub const fn walk_reverse_check_data_blk(
    indexed: bool,
    prev: u32,
    expected_entry_blk: u32,
) -> bool {
    prev != u32::MAX && (!indexed || prev == expected_entry_blk)
}

/// Snapshot of the head page seen by a [`ColDeltaWatch`] (`SiftColDeltaHeadSeen`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColDeltaHeadSeen {
    pub gen_id: u64,
    pub nentries: u16,
    pub chain_pages: u16,
    pub prev_blk: u32,
}

/// Incremental tail watcher for a partition's column-delta chain (`SiftColDeltaWatch`).
///
/// Validates `prev_blk`, `head_gen`, `chain_pages`, and monotonic `nentries` so
/// readers only scan newly appended records/pages on subsequent probes.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColDeltaWatch {
    pub part_id: u32,
    pub manifest_gen: u64,
    pub delta_head_blkno: u32,
    pub npages: u32,
    pub head: ColDeltaHeadSeen,
}

/// Result of an incremental [`ColDeltaWatch::read_incremental`] pass.
#[derive(Clone, Debug)]
pub struct ColDeltaWatchRead {
    pub incremental: bool,
    pub new_pages: Vec<DecodedColDeltaPage>,
    pub skipped_bloom: u64,
    pub new_watch: ColDeltaWatch,
}

impl ColDeltaWatch {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn matches_anchor(&self, part_id: u32, anchor: &SiftColDeltaAnchor) -> bool {
        self.part_id == part_id
            && self.delta_head_blkno == anchor.delta_head_blkno
            && self.npages == u32::from(anchor.npages)
    }

    /// Reads the chain from `host`, validating continuity with `self` and returning
    /// only pages/records appended since the previous watch position when the prefix
    /// still matches (`sift_col_delta_watch_read`).
    pub fn read_incremental<H: Host>(
        &self,
        host: &H,
        rel: RelHandle,
        part_id: u32,
        manifest_gen: u64,
        anchor: &SiftColDeltaAnchor,
        prune: &ColDeltaPrune,
    ) -> Result<ColDeltaWatchRead, SiftError> {
        let chain = read_col_delta_chain(host, rel, part_id, anchor, Some(prune), 1024)?;
        let last_page = chain.pages.last();
        let new_head = last_page.map_or_else(ColDeltaHeadSeen::default, |p| ColDeltaHeadSeen {
            gen_id: p.page_gen,
            nentries: p.hdr.nentries,
            chain_pages: p.hdr.chain_pages,
            prev_blk: p.hdr.prev_blk,
        });
        let new_watch = Self {
            part_id,
            manifest_gen,
            delta_head_blkno: anchor.delta_head_blkno,
            npages: u32::from(anchor.npages),
            head: new_head,
        };

        // Check whether previous head page still exists in `chain` with matching gen & prev_blk.
        if self.part_id == part_id
            && self.delta_head_blkno != BlockNo::INVALID.as_u32()
            && self.npages > 0
            && let Some(pos) = chain.pages.iter().position(|p| {
                p.blk.as_u32() == self.delta_head_blkno
                    && p.page_gen == self.head.gen_id
                    && p.hdr.prev_blk == self.head.prev_blk
                    && p.hdr.chain_pages == self.head.chain_pages
                    && p.hdr.nentries >= self.head.nentries
            })
        {
            let mut delta_pages = Vec::new();
            let mut tail_head = chain.pages[pos].clone();
            let seen_n = usize::from(self.head.nentries);
            if tail_head.records.len() > seen_n {
                tail_head.records = tail_head.records.split_off(seen_n);
                delta_pages.push(tail_head);
            }
            delta_pages.extend(chain.pages[pos + 1..].iter().cloned());
            return Ok(ColDeltaWatchRead {
                incremental: true,
                new_pages: delta_pages,
                skipped_bloom: 0,
                new_watch,
            });
        }

        Ok(ColDeltaWatchRead {
            incremental: false,
            new_pages: chain.pages,
            skipped_bloom: 0,
            new_watch,
        })
    }
}

// ---------------------------------------------------------------------------
// Reference-counted settled overlay cache (`mapcache.c`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct MapCacheKey {
    part_id: u32,
    part_gen: u64,
}

#[derive(Clone, Debug)]
struct CachedMapEntry {
    head_blk: u32,
    npages: u32,
    covered_bloom: u64,
    est_bytes: usize,
    map: Arc<ColDeltaPartMap>,
}

/// Reference-counted `Arc<ColDeltaPartMap>` overlay cache with explicit byte-budget
/// accounting and lazy `attnum_bloom` hydration (`table/f2/col_delta/mapcache.c`).
#[derive(Debug)]
pub struct ColDeltaMapCache {
    budget_bytes: usize,
    used_bytes: usize,
    entries: HashMap<MapCacheKey, CachedMapEntry>,
    lru: VecDeque<MapCacheKey>,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

impl ColDeltaMapCache {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes: budget_bytes.max(4096),
            used_bytes: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Returns a cached settled overlay for `(part_id, part_gen)` if the anchor
    /// matches and `covered_bloom` covers all requested `attnum_bloom` bits
    /// (with `0` meaning all columns).
    pub fn get_settled(
        &mut self,
        part_id: u32,
        part_gen: u64,
        anchor: &SiftColDeltaAnchor,
        attnum_bloom: u64,
    ) -> Option<Arc<ColDeltaPartMap>> {
        let key = MapCacheKey { part_id, part_gen };
        let hit = self.entries.get(&key).and_then(|e| {
            let anchor_ok =
                e.head_blk == anchor.delta_head_blkno && e.npages == u32::from(anchor.npages);
            let bloom_ok = e.covered_bloom == u64::MAX
                || (attnum_bloom != 0 && (e.covered_bloom & attnum_bloom) == attnum_bloom);
            if anchor_ok && bloom_ok {
                Some(Arc::clone(&e.map))
            } else {
                None
            }
        });
        if let Some(map) = hit {
            self.hits += 1;
            self.lru.retain(|&k| k != key);
            self.lru.push_back(key);
            Some(map)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Builds (or returns cached) overlay for `part_gen` from `host` and `vis`.
    #[allow(clippy::too_many_arguments)]
    pub fn get_or_load<H: Host, O: XidOracle + ?Sized>(
        &mut self,
        host: &H,
        rel: RelHandle,
        part_id: u32,
        part_gen: u64,
        anchor: &SiftColDeltaAnchor,
        attnum_bloom: u64,
        vis: &mut SiftTblVis,
        oracle: &O,
        settled: bool,
    ) -> Result<Arc<ColDeltaPartMap>, SiftError> {
        if settled && let Some(cached) = self.get_settled(part_id, part_gen, anchor, attnum_bloom) {
            return Ok(cached);
        }
        let prune = ColDeltaPrune {
            part_gen,
            granule_range: None,
            attnum_bloom,
        };
        let chain = read_col_delta_chain(host, rel, part_id, anchor, Some(&prune), 1024)?;
        let map = Arc::new(ColDeltaPartMap::build_from_chain(
            &chain,
            part_gen,
            |x, c| vis.delta_visible(x, c, oracle),
        ));
        if settled {
            let covered = if attnum_bloom == 0 {
                u64::MAX
            } else {
                attnum_bloom
            };
            self.insert_settled(part_id, part_gen, anchor, covered, Arc::clone(&map));
        }
        Ok(map)
    }

    /// Inserts a settled overlay under the configured memory budget.
    pub fn insert_settled(
        &mut self,
        part_id: u32,
        part_gen: u64,
        anchor: &SiftColDeltaAnchor,
        covered_bloom: u64,
        map: Arc<ColDeltaPartMap>,
    ) {
        let est = estimate_map_bytes(&map);
        if est > self.budget_bytes {
            return;
        }
        let key = MapCacheKey { part_id, part_gen };
        if let Some(old) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.est_bytes);
            self.lru.retain(|&k| k != key);
        }
        while self.used_bytes + est > self.budget_bytes {
            let Some(victim) = self.lru.pop_front() else {
                break;
            };
            if let Some(old) = self.entries.remove(&victim) {
                self.used_bytes = self.used_bytes.saturating_sub(old.est_bytes);
                self.evictions += 1;
            }
        }
        self.used_bytes += est;
        self.entries.insert(
            key,
            CachedMapEntry {
                head_blk: anchor.delta_head_blkno,
                npages: u32::from(anchor.npages),
                covered_bloom,
                est_bytes: est,
                map,
            },
        );
        self.lru.push_back(key);
    }

    pub fn invalidate_part(&mut self, part_id: u32, part_gen: u64) {
        let key = MapCacheKey { part_id, part_gen };
        if let Some(old) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.est_bytes);
            self.lru.retain(|&k| k != key);
        }
    }
}

fn estimate_map_bytes(map: &ColDeltaPartMap) -> usize {
    let mut bytes = 128usize;
    for g in map.granules.values() {
        bytes += 64 + g.patches.len() * 64;
        for p in g.patches.values() {
            if let sift_f2_manifest::ColDeltaValue::Bytes(b) = &p.value {
                bytes += b.len();
            }
        }
    }
    bytes
}

/// Per-scan column-delta overlay state (`SiftColDeltaScan`).
#[derive(Clone, Debug, Default)]
pub struct ColDeltaScanOverlay {
    pub attnum_bloom: u64,
    pub current_part_gen: u64,
    pub current_map: Option<Arc<ColDeltaPartMap>>,
    pub saw_col_delta: bool,
}

impl ColDeltaScanOverlay {
    pub fn set_attnums(&mut self, attnums: &[i16]) {
        let mut bloom = 0u64;
        for &a in attnums {
            bloom |= cd_att_bit(a);
        }
        self.attnum_bloom = bloom;
    }

    pub fn attach_part_map(&mut self, map: Arc<ColDeltaPartMap>) {
        self.current_part_gen = map.part_gen;
        if !map.granules.is_empty() {
            self.saw_col_delta = true;
        }
        self.current_map = Some(map);
    }

    pub fn granule_map(&self, granule_id: u32) -> Option<&ColDeltaGranMap> {
        self.current_map
            .as_ref()
            .and_then(|m| m.granules.get(&granule_id))
    }

    pub fn patch_for(
        &self,
        granule_id: u32,
        attnum: i16,
        row_ordinal: u16,
    ) -> Option<&ColDeltaPatch> {
        self.current_map
            .as_ref()
            .and_then(|m| m.find_cell(granule_id, attnum, row_ordinal))
    }

    pub fn reset(&mut self) {
        self.current_part_gen = 0;
        self.current_map = None;
    }
}

// ---------------------------------------------------------------------------
// EvalPlanQual & Foreign-Key Recheck (`epq.c`, `foreign.c`)
// ---------------------------------------------------------------------------

/// Modification verdict produced by examining a row's column-delta chain (`SiftColDeltaVerdict`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ColDeltaVerdict {
    /// No conflicting delta exists for `(cur_xid, cid)`.
    Ok,
    /// Modified by the current transaction at `>= cid`.
    SelfModified { xmax: u32, cmax: u32 },
    /// Modified by a committed concurrent transaction invisible to `snap` (triggers EPQ).
    Updated { xmax: u32, cmax: u32 },
    /// Modified by an in-progress concurrent transaction (must wait on `xmax`).
    BeingModified { xmax: u32, cmax: u32 },
}

/// Evaluates the latest non-aborted column-delta record for `tid` in `chain`
/// (`sift_col_delta_modify_verdict` in `epq.c`).
pub fn epq_modify_verdict<O: XidOracle + ?Sized>(
    chain: &ColDeltaChain,
    tid: u64,
    cur_xid: u32,
    cid: u32,
    snap: &MvccSnapshot,
    oracle: &O,
) -> ColDeltaVerdict {
    let mut latest: Option<(u32, u32)> = None;
    for page in &chain.pages {
        for rec in &page.records {
            if rec.hdr.tid() != tid {
                continue;
            }
            if oracle.is_aborted(rec.hdr.xmin) {
                continue;
            }
            latest = Some((rec.hdr.xmin, rec.hdr.cid));
        }
    }
    let Some((dxid, dcid)) = latest else {
        return ColDeltaVerdict::Ok;
    };
    if dxid == cur_xid {
        if dcid >= cid {
            return ColDeltaVerdict::SelfModified {
                xmax: dxid,
                cmax: dcid,
            };
        }
        return ColDeltaVerdict::Ok;
    }
    match oracle.status(dxid) {
        XidStatus::InProgress => ColDeltaVerdict::BeingModified {
            xmax: dxid,
            cmax: dcid,
        },
        XidStatus::Committed => {
            if snap.sees_xid(dxid, dcid, oracle) {
                ColDeltaVerdict::Ok
            } else {
                ColDeltaVerdict::Updated {
                    xmax: dxid,
                    cmax: dcid,
                }
            }
        }
        XidStatus::Aborted => ColDeltaVerdict::Ok,
    }
}

/// Outcome of foreign-key key-column delta recheck (`foreign.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FkRecheckOutcome {
    /// None of the FK key columns were patched by a committed concurrent delta.
    KeyUnchanged,
    /// At least one FK key column was patched concurrently: re-verify FK constraint.
    KeyModified { writer_xid: u32 },
}

/// Checks whether any column delta on `tid` visible to the latest committed state
/// touched any of `fk_attnums` (`foreign.c`).
pub fn fk_recheck_row<O: XidOracle + ?Sized>(
    chain: &ColDeltaChain,
    tid: u64,
    fk_attnums: &[i16],
    oracle: &O,
) -> FkRecheckOutcome {
    let mut key_bloom = 0u64;
    for &a in fk_attnums {
        key_bloom |= cd_att_bit(a);
    }
    let mut last_writer = INVALID_XID;
    for page in &chain.pages {
        if (page.hdr.attnum_bloom & key_bloom) == 0 {
            continue;
        }
        for rec in &page.records {
            if rec.hdr.tid() != tid || !oracle.is_committed(rec.hdr.xmin) {
                continue;
            }
            if rec.cols.iter().any(|c| fk_attnums.contains(&c.attnum)) {
                last_writer = rec.hdr.xmin;
            }
        }
    }
    if last_writer != INVALID_XID {
        FkRecheckOutcome::KeyModified {
            writer_xid: last_writer,
        }
    } else {
        FkRecheckOutcome::KeyUnchanged
    }
}
