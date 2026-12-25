//! Unique constraint enforcement (`src/col/f2/uniq/*`):
//!
//! - Exact `SEC_UNIQUE_FILTER` (`"UFLT"` `0x55464C54`, v1, 16-byte header + 64-byte/512-bit
//!   cache-line blocked Bloom filter with 5 × 9-bit probes via `fmix64`).
//! - `SbbfUniqPrefilter` powered by `sift_sketches::Sbbf` for Parquet-salt 256-bit
//!   split-block Bloom negative pruning.
//! - Lock-striped in-memory `UniqShmRegistry` for uncommitted staged keys (`SiftShmUniqEntry`).
//! - Per-L0-slab 64-bit fingerprint cache (`UniqSlabFilter`).
//! - `UniqChecker` + `UniqVerdict` probing registry, L0 slabs, and committed parts.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use sift_granule::ColKind;
use sift_host::SiftError;
use sift_sketches::{SBBF_BPK, Sbbf};

use crate::delvec::DelVec;
use crate::pend_del::PendDelIndex;
use crate::rowbuf::{Cell, RowBuf};
use crate::wire::{
    MvccSnapshot, XidOracle, XidStatus, fmix64, put_u16, put_u32, put_u64, read_u16, read_u32,
    read_u64,
};

pub const SIFT_UNIQ_FILTER_MAGIC: u32 = 0x5546_4C54; // "UFLT"
pub const SIFT_UNIQ_FILTER_VERSION: u16 = 1;
pub const SIFT_UNIQ_FILTER_HDR_SIZE: usize = 16;
pub const SIFT_UNIQ_BLOOM_BLOCK_WORDS: usize = 8; // 512 bits = 64 bytes
pub const SIFT_UNIQ_BLOOM_BLOCK_BITS: u64 = 512;
pub const SIFT_UNIQ_BLOOM_BLOCK_BYTES: usize = 64;
pub const SIFT_UNIQ_BLOOM_PROBES: u8 = 5;
pub const SIFT_UNIQ_BLOOM_BPK: u32 = 8;
pub const SIFT_UNIQ_BLOOM_MAX_BYTES: usize = 1024 * 1024;

pub const SIFT_UNIQ_INLINE_MAX: usize = 16;
pub const SIFT_UNIQ_LEN_EXTERNAL: u16 = 0xFFFF;
pub const SIFT_UNIQ_SHM_STRIPES: usize = 256;

/// Derives the non-zero 32-bit Bloom tag from a 64-bit key fingerprint (`sift_uniq_bloom_tag`).
#[inline]
pub const fn uniq_bloom_tag(fp64: u64) -> u32 {
    let tag = (fp64 >> 32) as u32;
    if tag != 0 { tag } else { 1 }
}

/// Computes block count for `nkeys` at `bpk` bits/key (`sift_uniq_bloom_nblocks`).
#[inline]
pub const fn uniq_bloom_nblocks(nkeys: u32, bpk: u32) -> u32 {
    if nkeys == 0 {
        return 1;
    }
    let bits = (nkeys as u64) * (bpk as u64);
    let mut nb = bits.div_ceil(SIFT_UNIQ_BLOOM_BLOCK_BITS) as u32;
    if nb == 0 {
        nb = 1;
    }
    let max_blocks = (SIFT_UNIQ_BLOOM_MAX_BYTES / SIFT_UNIQ_BLOOM_BLOCK_BYTES) as u32;
    if nb > max_blocks {
        nb = max_blocks;
    }
    nb
}

#[inline]
const fn uniq_bloom_hashes(tag: u32, nblocks: u32) -> (u32, u64) {
    let h1 = fmix64((tag as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let h2 = fmix64(h1 ^ 0xD6E8_FEB8_6659_FD93);
    let blk = ((((h1 as u32) as u64) * (nblocks as u64)) >> 32) as u32;
    (blk, h2)
}

/// Wire 16-byte `SiftUniqFilterHdr`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UniqFilterHdr {
    pub magic: u32,
    pub version: u16,
    pub nprobes: u8,
    pub flags: u8,
    pub nblocks: u32,
    pub nkeys: u32,
}

/// Cache-line blocked Bloom filter matching `SEC_UNIQUE_FILTER` (`"UFLT"` v1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UniqFilter {
    pub nblocks: u32,
    pub nkeys: u32,
    words: Vec<u64>,
}

impl UniqFilter {
    pub fn new(est_keys: u32) -> Self {
        let nblocks = uniq_bloom_nblocks(est_keys, SIFT_UNIQ_BLOOM_BPK);
        Self {
            nblocks,
            nkeys: 0,
            words: vec![0u64; (nblocks as usize) * SIFT_UNIQ_BLOOM_BLOCK_WORDS],
        }
    }

    pub fn insert_fp(&mut self, fp64: u64) {
        let tag = uniq_bloom_tag(fp64);
        let (blk, h2) = uniq_bloom_hashes(tag, self.nblocks);
        let base = (blk as usize) * SIFT_UNIQ_BLOOM_BLOCK_WORDS;
        for j in 0..usize::from(SIFT_UNIQ_BLOOM_PROBES) {
            let b = ((h2 >> (9 * j)) & 511) as usize;
            self.words[base + (b >> 6)] |= 1u64 << (b & 63);
        }
        self.nkeys = self.nkeys.saturating_add(1);
    }

    pub fn may_contain_fp(&self, fp64: u64) -> bool {
        if self.nblocks == 0 || self.words.is_empty() {
            return false;
        }
        let tag = uniq_bloom_tag(fp64);
        let (blk, h2) = uniq_bloom_hashes(tag, self.nblocks);
        let base = (blk as usize) * SIFT_UNIQ_BLOOM_BLOCK_WORDS;
        for j in 0..usize::from(SIFT_UNIQ_BLOOM_PROBES) {
            let b = ((h2 >> (9 * j)) & 511) as usize;
            if (self.words[base + (b >> 6)] & (1u64 << (b & 63))) == 0 {
                return false;
            }
        }
        true
    }

    /// Serializes as exact `"UFLT"` v1 wire bytes (`16 + nblocks * 64`).
    pub fn encode(&self) -> Vec<u8> {
        let total =
            SIFT_UNIQ_FILTER_HDR_SIZE + (self.nblocks as usize) * SIFT_UNIQ_BLOOM_BLOCK_BYTES;
        let mut out = vec![0u8; total];
        put_u32(&mut out, 0, SIFT_UNIQ_FILTER_MAGIC);
        put_u16(&mut out, 4, SIFT_UNIQ_FILTER_VERSION);
        out[6] = SIFT_UNIQ_BLOOM_PROBES;
        out[7] = 0;
        put_u32(&mut out, 8, self.nblocks);
        put_u32(&mut out, 12, self.nkeys);
        for (i, &w) in self.words.iter().enumerate() {
            put_u64(&mut out, SIFT_UNIQ_FILTER_HDR_SIZE + i * 8, w);
        }
        out
    }

    /// Validates and decodes `"UFLT"` v1 wire bytes (`sift_uniq_filter_parse`).
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < SIFT_UNIQ_FILTER_HDR_SIZE {
            return Err(corrupt("unique filter truncated"));
        }
        let magic = read_u32(bytes, 0)?;
        let version = read_u16(bytes, 4)?;
        let nprobes = bytes[6];
        let flags = bytes[7];
        let nblocks = read_u32(bytes, 8)?;
        let nkeys = read_u32(bytes, 12)?;
        let payload_len = (nblocks as usize).saturating_mul(SIFT_UNIQ_BLOOM_BLOCK_BYTES);
        if magic != SIFT_UNIQ_FILTER_MAGIC
            || version != SIFT_UNIQ_FILTER_VERSION
            || nprobes != SIFT_UNIQ_BLOOM_PROBES
            || flags != 0
            || nblocks == 0
            || payload_len > SIFT_UNIQ_BLOOM_MAX_BYTES
            || bytes.len() != SIFT_UNIQ_FILTER_HDR_SIZE + payload_len
        {
            return Err(corrupt("unique filter header or size invalid"));
        }
        let nwords = (nblocks as usize) * SIFT_UNIQ_BLOOM_BLOCK_WORDS;
        let mut words = Vec::with_capacity(nwords);
        for i in 0..nwords {
            words.push(read_u64(bytes, SIFT_UNIQ_FILTER_HDR_SIZE + i * 8)?);
        }
        Ok(Self {
            nblocks,
            nkeys,
            words,
        })
    }
}

/// Split-Block Bloom prefilter backed by `sift_sketches::Sbbf`.
#[derive(Clone, Debug)]
pub struct SbbfUniqPrefilter {
    sbbf: Sbbf,
}

impl SbbfUniqPrefilter {
    pub fn new(est_keys: u64) -> Self {
        Self {
            sbbf: Sbbf::with_capacity(est_keys.max(1), SBBF_BPK),
        }
    }

    #[inline]
    pub fn insert_fp(&mut self, fp64: u64) {
        self.sbbf.insert_hash(fp64);
    }

    #[inline]
    pub fn may_contain_fp(&self, fp64: u64) -> bool {
        self.sbbf.contains_hash(fp64)
    }

    #[inline]
    pub fn sbbf(&self) -> &Sbbf {
        &self.sbbf
    }
}

/// Canonical unique key representation (`SiftUniqKey`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UniqKey {
    pub rel_id: u64,
    pub hash32: u32,
    pub fp64: u64,
    pub inline_len: u16,
    pub inline_bytes: [u8; SIFT_UNIQ_INLINE_MAX],
    pub canonical: Vec<u8>,
    pub has_null: bool,
}

impl UniqKey {
    /// Hashes and canonicalizes a tuple of key column `cells` and `kinds`.
    pub fn from_cells(rel_id: u64, cells: &[Cell], kinds: &[ColKind]) -> Self {
        let mut canonical = Vec::new();
        let mut has_null = false;
        let mut h64 = 0x51F7_0123_4567_89ABu64;

        for (cell, &kind) in cells.iter().zip(kinds) {
            if cell.isnull {
                has_null = true;
                canonical.push(0);
                h64 = fmix64(h64 ^ 0xDEAD_BEEF);
                continue;
            }
            canonical.push(1);
            match kind {
                ColKind::Int => {
                    canonical.extend_from_slice(&cell.i.to_le_bytes());
                    h64 = fmix64(h64 ^ (cell.i as u64));
                }
                ColKind::F8 => {
                    let bits = if cell.f == 0.0 {
                        0u64
                    } else if cell.f.is_nan() {
                        0x7FF8_0000_0000_0000u64
                    } else {
                        cell.f.to_bits()
                    };
                    canonical.extend_from_slice(&bits.to_le_bytes());
                    h64 = fmix64(h64 ^ bits);
                }
                ColKind::Str => {
                    canonical.extend_from_slice(&(cell.s.len() as u32).to_le_bytes());
                    canonical.extend_from_slice(&cell.s);
                    let sh = sift_sketches::sbbf::hash_bytes(&cell.s);
                    h64 = fmix64(h64 ^ sh);
                }
            }
        }
        let fp64 = fmix64(h64 ^ 0x9E37_79B9_7F4A_7C15);
        let hash32 = (fp64 ^ (fp64 >> 32)) as u32;
        let mut inline_bytes = [0u8; SIFT_UNIQ_INLINE_MAX];
        let inline_len = if !has_null && canonical.len() <= SIFT_UNIQ_INLINE_MAX {
            inline_bytes[..canonical.len()].copy_from_slice(&canonical);
            canonical.len() as u16
        } else {
            SIFT_UNIQ_LEN_EXTERNAL
        };

        Self {
            rel_id,
            hash32,
            fp64,
            inline_len,
            inline_bytes,
            canonical,
            has_null,
        }
    }

    #[inline]
    pub fn is_inline(&self) -> bool {
        self.inline_len != SIFT_UNIQ_LEN_EXTERNAL
    }
}

/// Entry registered in `UniqShmRegistry` for an uncommitted staged key (`SiftShmUniqEntry`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShmUniqEntry {
    pub rel_id: u64,
    pub hash32: u32,
    pub fp64: u64,
    pub xid: u32,
    pub heap_tid: u64,
    pub inline_len: u16,
    pub inline_bytes: [u8; SIFT_UNIQ_INLINE_MAX],
    pub canonical: Vec<u8>,
}

/// Lock-striped in-memory registry of staged unique keys (`src/col/f2/uniq/shm.{h,c}`).
#[derive(Debug)]
pub struct UniqShmRegistry {
    stripes: Vec<Mutex<Vec<ShmUniqEntry>>>,
}

impl UniqShmRegistry {
    pub fn new() -> Self {
        Self::with_stripes(SIFT_UNIQ_SHM_STRIPES)
    }

    pub fn with_stripes(n: usize) -> Self {
        let count = n.max(1);
        let stripes = (0..count).map(|_| Mutex::new(Vec::new())).collect();
        Self { stripes }
    }

    #[inline]
    fn stripe_idx(&self, hash32: u32) -> usize {
        (hash32 as usize) % self.stripes.len()
    }

    /// Reserves an entry for `(key, xid, heap_tid)` (`sift_uniq_shm_reserve`).
    pub fn reserve(&self, key: &UniqKey, xid: u32, heap_tid: u64) {
        let idx = self.stripe_idx(key.hash32);
        let mut bucket = self.stripes[idx].lock().unwrap_or_else(|e| e.into_inner());
        bucket.push(ShmUniqEntry {
            rel_id: key.rel_id,
            hash32: key.hash32,
            fp64: key.fp64,
            xid,
            heap_tid,
            inline_len: key.inline_len,
            inline_bytes: key.inline_bytes,
            canonical: key.canonical.clone(),
        });
    }

    /// Probes active entries matching `key`, pruning aborted entries via `oracle`
    /// (`sift_uniq_shm_probe`).
    pub fn probe<O: XidOracle + ?Sized>(&self, key: &UniqKey, oracle: &O) -> Vec<ShmUniqEntry> {
        let idx = self.stripe_idx(key.hash32);
        let mut bucket = self.stripes[idx].lock().unwrap_or_else(|e| e.into_inner());
        bucket.retain(|e| !oracle.is_aborted(e.xid));
        bucket
            .iter()
            .filter(|e| {
                e.rel_id == key.rel_id
                    && e.hash32 == key.hash32
                    && e.fp64 == key.fp64
                    && e.canonical == key.canonical
            })
            .cloned()
            .collect()
    }

    /// Releases all entries belonging to `(rel_id, xid)` after stage flush or abort
    /// (`sift_uniq_shm_release`).
    pub fn release(&self, rel_id: u64, xid: u32) {
        for stripe in &self.stripes {
            let mut bucket = stripe.lock().unwrap_or_else(|e| e.into_inner());
            bucket.retain(|e| !(e.rel_id == rel_id && e.xid == xid));
        }
    }
}

impl Default for UniqShmRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-L0-slab 64-bit fingerprint cache pruning slabs without heap/row scans
/// (`src/col/f2/uniq/slab.{h,c}`).
#[derive(Clone, Debug, Default)]
pub struct UniqSlabFilter {
    fps: HashSet<u64>,
}

impl UniqSlabFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_fp(&mut self, fp64: u64) {
        self.fps.insert(fp64);
    }

    #[inline]
    pub fn may_contain(&self, fp64: u64) -> bool {
        self.fps.contains(&fp64)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.fps.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.fps.is_empty()
    }
}

/// Where a unique conflict was detected.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ConflictSource {
    ShmRegistry,
    L0Slab,
    CommittedPart { part_id: u32 },
}

/// Verdict returned by [`UniqChecker::check`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum UniqVerdict {
    /// Key contains NULL under SQL `NULLS DISTINCT` semantics; no conflict.
    NullDistinct,
    /// Key is guaranteed unique across registry, L0 slabs, and committed parts.
    Unique,
    /// Key conflicts with a live committed (or same-xid) row.
    Duplicate {
        conflict_tid: u64,
        conflict_xid: u32,
        source: ConflictSource,
    },
    /// Key matches an in-progress transaction's uncommitted insert; caller must wait.
    InProgressConflict {
        conflict_tid: u64,
        conflict_xid: u32,
        source: ConflictSource,
    },
}

/// In-memory view of one L0 slab probed by `UniqChecker`.
#[derive(Clone, Debug)]
pub struct UniqSlabProbe<'a> {
    pub filter: &'a UniqSlabFilter,
    pub rows: &'a RowBuf,
    pub pdel: Option<&'a PendDelIndex>,
}

/// In-memory view of one committed part probed by `UniqChecker`.
#[derive(Clone, Debug)]
pub struct UniqPartProbe<'a> {
    pub part_id: u32,
    pub uflt: Option<&'a UniqFilter>,
    pub sbbf: Option<&'a SbbfUniqPrefilter>,
    pub rows: &'a RowBuf,
    pub delvec: Option<&'a DelVec>,
    pub pdel: Option<&'a PendDelIndex>,
}

/// Unique key conflict checker across SHM registry, L0 slabs, and committed parts.
#[derive(Debug)]
pub struct UniqChecker {
    pub rel_id: u64,
    pub key_cols: Vec<usize>,
    pub key_kinds: Vec<ColKind>,
    pub nulls_not_distinct: bool,
    pub bloom_skips: u64,
    pub slab_skips: u64,
    pub exact_probes: u64,
}

impl UniqChecker {
    pub fn new(rel_id: u64, key_cols: Vec<usize>, key_kinds: Vec<ColKind>) -> Self {
        Self {
            rel_id,
            key_cols,
            key_kinds,
            nulls_not_distinct: false,
            bloom_skips: 0,
            slab_skips: 0,
            exact_probes: 0,
        }
    }

    pub fn make_key(&self, cells: &[Cell]) -> UniqKey {
        let kcells: Vec<Cell> = self.key_cols.iter().map(|&c| cells[c].clone()).collect();
        UniqKey::from_cells(self.rel_id, &kcells, &self.key_kinds)
    }

    /// Probes `registry`, `slabs`, and `parts` for a duplicate of `key`, reporting a
    /// [`UniqVerdict`] respecting MVCC visibility, `DelVec`, and `PendDelIndex`.
    #[allow(clippy::too_many_arguments)]
    pub fn check<O: XidOracle + ?Sized>(
        &mut self,
        key: &UniqKey,
        inserter_xid: u32,
        self_tid: u64,
        registry: Option<&UniqShmRegistry>,
        slabs: &[UniqSlabProbe<'_>],
        parts: &[UniqPartProbe<'_>],
        snap: &MvccSnapshot,
        oracle: &O,
    ) -> UniqVerdict {
        if key.has_null && !self.nulls_not_distinct {
            return UniqVerdict::NullDistinct;
        }

        // 1. Probe uncommitted SHM registry first.
        if let Some(reg) = registry {
            for hit in reg.probe(key, oracle) {
                if hit.heap_tid == self_tid {
                    continue;
                }
                if hit.xid == inserter_xid || oracle.status(hit.xid) == XidStatus::Committed {
                    return UniqVerdict::Duplicate {
                        conflict_tid: hit.heap_tid,
                        conflict_xid: hit.xid,
                        source: ConflictSource::ShmRegistry,
                    };
                }
                if oracle.status(hit.xid) == XidStatus::InProgress {
                    return UniqVerdict::InProgressConflict {
                        conflict_tid: hit.heap_tid,
                        conflict_xid: hit.xid,
                        source: ConflictSource::ShmRegistry,
                    };
                }
            }
        }

        // 2. Probe L0 slabs using per-slab fingerprint filter.
        for slab in slabs {
            if !slab.filter.may_contain(key.fp64) {
                self.slab_skips += 1;
                continue;
            }
            self.exact_probes += 1;
            if let Some(v) = self.scan_rowbuf_for_conflict(
                slab.rows,
                key,
                inserter_xid,
                self_tid,
                None,
                slab.pdel,
                ConflictSource::L0Slab,
                snap,
                oracle,
            ) {
                return v;
            }
        }

        // 3. Probe committed parts using UFLT / SBBF Bloom prefilters first.
        for part in parts {
            if let Some(uflt) = part.uflt
                && !uflt.may_contain_fp(key.fp64)
            {
                self.bloom_skips += 1;
                continue;
            }
            if let Some(sbbf) = part.sbbf
                && !sbbf.may_contain_fp(key.fp64)
            {
                self.bloom_skips += 1;
                continue;
            }
            self.exact_probes += 1;
            if let Some(v) = self.scan_rowbuf_for_conflict(
                part.rows,
                key,
                inserter_xid,
                self_tid,
                part.delvec,
                part.pdel,
                ConflictSource::CommittedPart {
                    part_id: part.part_id,
                },
                snap,
                oracle,
            ) {
                return v;
            }
        }

        UniqVerdict::Unique
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_rowbuf_for_conflict<O: XidOracle + ?Sized>(
        &self,
        rb: &RowBuf,
        key: &UniqKey,
        inserter_xid: u32,
        self_tid: u64,
        delvec: Option<&DelVec>,
        pdel: Option<&PendDelIndex>,
        source: ConflictSource,
        snap: &MvccSnapshot,
        oracle: &O,
    ) -> Option<UniqVerdict> {
        for r in 0..rb.len() {
            let tid = rb.tid[r];
            if tid == self_tid {
                continue;
            }
            let xmin = rb.xmin[r];
            if oracle.is_aborted(xmin) {
                continue;
            }
            if pdel.is_some_and(|px| px.contains(tid)) {
                continue;
            }
            if let Some(dv) = delvec {
                let gid = (r / sift_granule::GRANULE_ROWS) as u32;
                let grow = (r % sift_granule::GRANULE_ROWS) as u16;
                if dv
                    .granule(gid)
                    .is_some_and(|g| g.is_row_deleted(grow, Some(snap), oracle))
                {
                    continue;
                }
            }
            let kcells: Vec<Cell> = self.key_cols.iter().map(|&c| rb.cell(c, r)).collect();
            let row_key = UniqKey::from_cells(self.rel_id, &kcells, &self.key_kinds);
            if row_key.fp64 == key.fp64 && row_key.canonical == key.canonical {
                if xmin == inserter_xid || oracle.is_committed(xmin) {
                    return Some(UniqVerdict::Duplicate {
                        conflict_tid: tid,
                        conflict_xid: xmin,
                        source,
                    });
                }
                return Some(UniqVerdict::InProgressConflict {
                    conflict_tid: tid,
                    conflict_xid: xmin,
                    source,
                });
            }
        }
        None
    }
}

/// Builds a `UniqSlabFilter` + `HashMap<u64, Vec<u64>>` fingerprints from a `RowBuf`.
pub fn build_slab_uniq_filter(
    rel_id: u64,
    rb: &RowBuf,
    key_cols: &[usize],
    key_kinds: &[ColKind],
) -> (UniqSlabFilter, HashMap<u64, Vec<u64>>) {
    let mut filter = UniqSlabFilter::new();
    let mut index: HashMap<u64, Vec<u64>> = HashMap::new();
    for r in 0..rb.len() {
        let kcells: Vec<Cell> = key_cols.iter().map(|&c| rb.cell(c, r)).collect();
        let uk = UniqKey::from_cells(rel_id, &kcells, key_kinds);
        if !uk.has_null {
            filter.insert_fp(uk.fp64);
            index.entry(uk.fp64).or_default().push(rb.tid[r]);
        }
    }
    (filter, index)
}

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_data(format!("sift uniq: {msg}"))
}
