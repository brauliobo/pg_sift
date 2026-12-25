#![forbid(unsafe_code)]

//! Format 2 `sift_table` DDL column-map/validation planner, VACUUM dead-TID
//! batching & chunk compaction planner, snapshot-key cache, blob extent slicer,
//! and scan/sample bitmask helpers (`src/table/f2/{ddl,vac,slot_fetch,aux,cache,dml,scan}_pg*.c`).

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use std::collections::{HashMap, HashSet};

use crate::vac_order::{SIFT_VAC_BOUND_BYTES, VacPartMeta, order_vac_chunks};

pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};

pub const SIFT_CHINT_AUTO: u8 = 0;
pub const SIFT_CHINT_F4: u8 = 10;

pub const SIFT_CMAP_DIRECT: i32 = 0;
pub const SIFT_CMAP_MISSING: i32 = 1;
pub const SIFT_CMAP_WIDEN_N64: i32 = 2;
pub const SIFT_CMAP_RECAST: i32 = 3;

pub const SIFT_TBL_ROWS_PER_VBLOCK: u16 = 291;
pub use sift_abi::format::SIFT_DV_MASK_WORDS;
pub const SIFT_TBL_WIDE_THRESHOLD: u32 = 4096;

// ============================================================================
// 1. DDL Column Map & Type-Compatibility Planner (`ddl_pg.c`)
// ============================================================================

/// Stored column identity entry (`SiftPartColIdentity`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PartColId {
    pub attnum: i16,
    pub phys_kind: u8,
    pub phys_hint: u8,
    pub phys_scale: u8,
    pub flags: u8,
    pub path_hash16: u16,
}

/// Current store column metadata used to build `SiftF2ColMap`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CurColSpec {
    pub attnum: i16,
    pub kind: u8,
    pub hint: u8,
    pub scale: u8,
    pub is_path: bool,
    pub path_flags: u8,
    pub path_hash16: u16,
}

/// Planned mapping for one logical column in `SiftF2ColMap`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColMapEntry {
    pub phys_col: i16,
    pub mode: i32,
    pub phys_kind: u8,
    pub old_scale: u8,
}

/// Matches stored part column identities against current table columns (`sift_r3_ddl_build_col_map_try`).
#[must_use]
pub fn build_col_map_plan(
    ids: &[PartColId],
    cur: &[CurColSpec],
) -> (Vec<ColMapEntry>, Vec<i16>, bool) {
    let mut lookup: HashMap<(i16, u16), Vec<usize>> = HashMap::with_capacity(ids.len());
    for (p, id) in ids.iter().enumerate() {
        lookup
            .entry((id.attnum, id.path_hash16))
            .or_default()
            .push(p);
    }
    let mut leaf_of_phys = vec![-1i16; ids.len()];
    let mut entries = Vec::with_capacity(cur.len());
    let mut has_missing = false;
    for (c, col) in cur.iter().enumerate() {
        let hs = if col.is_path { col.path_hash16 } else { 0 };
        let matched = lookup.get(&(col.attnum, hs)).and_then(|idxs| {
            idxs.iter()
                .copied()
                .find(|&p| !col.is_path || ids[p].flags == col.path_flags)
        });
        match matched {
            None => {
                has_missing = true;
                entries.push(ColMapEntry {
                    phys_col: -1,
                    mode: SIFT_CMAP_MISSING,
                    phys_kind: col.kind,
                    old_scale: col.scale,
                });
            }
            Some(p) => {
                let id = &ids[p];
                leaf_of_phys[p] = c as i16;
                let both_f4_f8 = id.phys_kind as u32 == SIFT_CELL_F8
                    && (id.phys_hint == SIFT_CHINT_AUTO || id.phys_hint == SIFT_CHINT_F4)
                    && (col.hint == SIFT_CHINT_AUTO || col.hint == SIFT_CHINT_F4);
                let mode = if id.phys_scale != col.scale {
                    SIFT_CMAP_WIDEN_N64
                } else if id.phys_hint != col.hint && !both_f4_f8 {
                    SIFT_CMAP_RECAST
                } else {
                    SIFT_CMAP_DIRECT
                };
                entries.push(ColMapEntry {
                    phys_col: p as i16,
                    mode,
                    phys_kind: id.phys_kind,
                    old_scale: id.phys_scale,
                });
            }
        }
    }
    (entries, leaf_of_phys, has_missing)
}

/// Checks whether a column type alteration preserves physical storage format without table rewrite.
#[must_use]
pub const fn ddl_type_storage_compat(
    headerless: bool,
    from_kind: u8,
    to_kind: u8,
    from_bare_bytes: bool,
    to_bare_bytes: bool,
    from_is_num64: bool,
) -> bool {
    if from_kind as u32 == SIFT_CELL_STR && to_kind as u32 == SIFT_CELL_STR {
        !headerless || from_bare_bytes == to_bare_bytes
    } else {
        from_kind == to_kind || (to_kind as u32 == SIFT_CELL_STR && from_is_num64)
    }
}

/// Checks whether a PostgreSQL type OID is a `sift_table` time-column type (`DATE`/`TIMESTAMP`/`TIMESTAMPTZ`).
#[must_use]
pub const fn ddl_is_time_oid(typid: u32) -> bool {
    matches!(typid, 1082 | 1114 | 1184)
}

// ============================================================================
// 2. F2 VACUUM Dead-TID Batcher & Chunk Compaction Planner (`vac_pg.c`)
// ============================================================================

/// Accumulates dead TIDs across granules, sorts, deduplicates, and emits
/// per-block offset runs for `TidStoreSetBlockOffsets`.
#[derive(Clone, Debug, Default)]
pub struct F2VacDeadBatch {
    pub tids: Vec<u64>,
    pub total_dead: u64,
    pub batches: i32,
}

impl F2VacDeadBatch {
    pub fn push_slice(&mut self, incoming: &[u64], max_tids: usize) -> usize {
        let room = max_tids.saturating_sub(self.tids.len());
        let take = incoming.len().min(room);
        self.tids.extend_from_slice(&incoming[..take]);
        take
    }

    /// Sorts and deduplicates pending TIDs, returning `(blockno, offsets)` groups.
    pub fn drain_block_runs(&mut self, max_per_block: usize) -> Vec<(u32, Vec<u16>)> {
        self.tids.sort_unstable();
        let n = self.tids.len();
        let mut runs = Vec::new();
        let mut i = 0usize;
        while i < n {
            let blk = (self.tids[i] >> 16) as u32;
            let mut offs = Vec::new();
            while i < n && (self.tids[i] >> 16) as u32 == blk && offs.len() < max_per_block {
                let off = (self.tids[i] & 0xFFFF) as u16;
                if offs.last().copied() != Some(off) {
                    offs.push(off);
                }
                i += 1;
            }
            runs.push((blk, offs));
        }
        self.total_dead += n as u64;
        self.batches += 1;
        self.tids.clear();
        runs
    }
}

/// Metadata of one candidate part for `sift_r3_vac_compact_chunks_try`.
#[derive(Copy, Clone, Debug)]
pub struct VacPartInput {
    pub part_gen: u64,
    pub nbytes: u64,
    pub part_mem: u64,
    pub min_xid: u64,
    pub key_lo: [u8; SIFT_VAC_BOUND_BYTES],
    pub key_hi: [u8; SIFT_VAC_BOUND_BYTES],
}

/// Planned compaction group emitted by `plan_compact_chunks`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VacCompactGroupPlan {
    pub gens: Vec<u64>,
    pub out_bytes: u64,
}

/// Filters `parts` by `wanted_gens`, sorts by `(min_xid, part_gen)`,
/// applies `vac_order::order_vac_chunks`, and groups them within `(out_budget, mem_budget)`.
#[must_use]
pub fn plan_compact_chunks(
    parts: &[VacPartInput],
    wanted_gens: &[u64],
    out_budget: u64,
    mem_budget: u64,
) -> Vec<VacCompactGroupPlan> {
    let want: HashSet<u64> = wanted_gens.iter().copied().collect();
    let mut ch: Vec<VacPartInput> = parts
        .iter()
        .copied()
        .filter(|p| want.contains(&p.part_gen))
        .collect();
    if ch.is_empty() {
        return Vec::new();
    }
    ch.sort_unstable_by(|a, b| {
        a.min_xid
            .cmp(&b.min_xid)
            .then_with(|| a.part_gen.cmp(&b.part_gen))
    });
    let metas: Vec<VacPartMeta> = ch
        .iter()
        .enumerate()
        .map(|(age, p)| VacPartMeta {
            age,
            nbytes: p.nbytes,
            key_lo: p.key_lo,
            key_hi: p.key_hi,
        })
        .collect();
    let ord = order_vac_chunks(&metas);
    let ordered: Vec<VacPartInput> = ord.order.iter().map(|&idx| ch[idx]).collect();
    let mut groups = Vec::new();
    let mut i = 0usize;
    while i < ordered.len() {
        let mut mem = 0u64;
        let mut out = 0u64;
        let mut gens = Vec::new();
        while i < ordered.len() {
            if !gens.is_empty()
                && !ord.attached[i]
                && (out.saturating_add(ordered[i].nbytes) > out_budget
                    || mem.saturating_add(ordered[i].part_mem) > mem_budget)
            {
                break;
            }
            gens.push(ordered[i].part_gen);
            mem = mem.saturating_add(ordered[i].part_mem);
            out = out.saturating_add(ordered[i].nbytes);
            i += 1;
        }
        groups.push(VacCompactGroupPlan {
            gens,
            out_bytes: out,
        });
    }
    groups
}

// ============================================================================
// 3. Snapshot Key Cache (`slot_fetch_pg.c`)
// ============================================================================

/// Snapshot identity key cached per `SiftTblF2Fetch` (`SnapKey`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct F2SnapKey {
    pub snap_type: i32,
    pub xmin: u32,
    pub xmax: u32,
    pub curcid: u32,
    pub xcnt: u32,
    pub subxcnt: i32,
    pub suboverflowed: bool,
    pub own_xid: bool,
    pub serializable: bool,
    pub subid: u32,
    pub xids: Vec<u32>,
}

/// Checks whether a new snapshot matches `prev` (for `ft_snap` reuse).
#[must_use]
pub fn snap_key_matches(
    prev: Option<&F2SnapKey>,
    cur: &F2SnapKey,
    snap_any: i32,
    snap_mvcc: i32,
) -> bool {
    let Some(k) = prev else {
        return false;
    };
    if cur.snap_type != k.snap_type {
        return false;
    }
    if k.snap_type == snap_any {
        return true;
    }
    k.snap_type == snap_mvcc && k == cur
}

// ============================================================================
// 4. Scan Bitmask, Page Binary Search, Sparse Sample & Blob Extent Helpers
// ============================================================================

/// Scans `sel` bitmask forward (`step > 0`) or backward (`step < 0`) for the
/// next set bit in `[0, nrows)` (`sc_next_sel` in `scan_pg_ext.c`).
#[must_use]
pub fn scan_next_selected(
    sel: &[u64; SIFT_DV_MASK_WORDS],
    nrows: i32,
    cur_r: i32,
    step: i32,
) -> i32 {
    if nrows <= 0 {
        return -1;
    }
    let mut p = cur_r + step;
    if step > 0 {
        while p < nrows {
            let w_idx = (p / 64) as usize;
            if w_idx >= SIFT_DV_MASK_WORDS {
                return -1;
            }
            let w = sel[w_idx] >> (p % 64);
            if w != 0 {
                return p + w.trailing_zeros() as i32;
            }
            p = (p / 64 + 1) * 64;
        }
        return -1;
    }
    p = p.min(nrows - 1);
    while p >= 0 {
        let w_idx = (p / 64) as usize;
        if w_idx >= SIFT_DV_MASK_WORDS {
            return -1;
        }
        let bit = p % 64;
        let mask = if bit == 63 {
            !0u64
        } else {
            (1u64 << (bit + 1)) - 1
        };
        let w = sel[w_idx] & mask;
        if w != 0 {
            return (p / 64) * 64 + (63 - w.leading_zeros() as i32);
        }
        p = (p / 64) * 64 - 1;
    }
    -1
}

/// Computes ANALYZE granule slice `[an_next, an_end)` for sampled block `blk` (`scan_pg_ext.c`).
#[must_use]
pub const fn analyze_block_granule_range(total: u64, blk: u32, nblocks: u32) -> (u64, u64) {
    let nb = if nblocks == 0 { 1u64 } else { nblocks as u64 };
    let b = blk as u64;
    let lo = total.saturating_mul(b).div_ceil(nb);
    let hi = total.saturating_mul(b + 1).div_ceil(nb);
    (lo, hi)
}

/// Filters `tids` matching virtual block `vb` and optional `want_offs` (`r3_pg_visit_cb` in `aux_pg_ext.c`).
#[must_use]
pub fn filter_vblock_granule_rows(
    tids: &[u64],
    tids_sorted: bool,
    vb: u32,
    want_offs: Option<&[u16]>,
) -> Vec<(u16, u16)> {
    let mut want = [false; SIFT_TBL_ROWS_PER_VBLOCK as usize + 1];
    let all = want_offs.is_none();
    if let Some(offs) = want_offs {
        for &o in offs {
            if o > 0 && o <= SIFT_TBL_ROWS_PER_VBLOCK {
                want[o as usize] = true;
            }
        }
    }
    let start = if tids_sorted {
        let addr = u64::from(vb) << 16;
        tids.partition_point(|&t| t < addr)
    } else {
        0
    };
    let mut out = Vec::new();
    for (r, &tid) in tids.iter().enumerate().skip(start) {
        let tvb = (tid >> 16) as u32;
        let off = (tid & 0xFFFF) as u16;
        if tvb != vb || off == 0 || off > SIFT_TBL_ROWS_PER_VBLOCK || (!all && !want[off as usize])
        {
            if tids_sorted && tvb > vb {
                break;
            }
            continue;
        }
        out.push((r as u16, off));
    }
    out
}

/// Slices a stream of allocated extents `(start, nblocks)` to cover `need_pages`
/// (`sift_r3_blob_spill_rows_try` in `aux_pg_ext.c`).
pub fn slice_blob_extents(
    ext: &[(u32, u32)],
    ei: &mut usize,
    off: &mut u32,
    mut need: u64,
) -> Vec<(u32, u32)> {
    let mut cut = Vec::new();
    while need > 0 && *ei < ext.len() {
        let (start, nblocks) = ext[*ei];
        let avail = u64::from(nblocks.saturating_sub(*off));
        let tk = need.min(avail) as u32;
        cut.push((start + *off, tk));
        need -= u64::from(tk);
        *off += tk;
        if *off == nblocks {
            *ei += 1;
            *off = 0;
        }
    }
    cut
}

/// Coalesces consecutive TIDs sharing the same virtual block into `(lo_tid, hi_tid)` ranges
/// (`sift_r3_dml_multi_insert_try` in `dml_pg_ext.c`).
#[must_use]
pub fn coalesce_tid_block_runs(tids: &[u64]) -> Vec<(u64, u64)> {
    let mut runs = Vec::new();
    let mut i = 0usize;
    while i < tids.len() {
        let blk = tids[i] >> 16;
        let mut j = i + 1;
        while j < tids.len() && (tids[j] >> 16) == blk {
            j += 1;
        }
        runs.push((tids[i], tids[j - 1]));
        i = j;
    }
    runs
}

/// Computes `SiftTblF2Prune` granule span / sparse sample density check (`aux_pg_ext.c`).
#[must_use]
pub const fn sample_granule_is_dense(glo: u64, ghi: u64, nrows: u32) -> bool {
    let span = ghi.saturating_sub(glo).saturating_add(1);
    let thresh = if (nrows as u64).saturating_mul(4) > 1024 {
        (nrows as u64).saturating_mul(4)
    } else {
        1024
    };
    span <= thresh
}

/// Computes required payload pages for a wide blob of `stored_len` bytes.
#[must_use]
pub const fn blob_payload_pages(stored_len: u32) -> u64 {
    if stored_len <= SIFT_TBL_WIDE_THRESHOLD {
        0
    } else {
        (stored_len as u64).div_ceil(SIFT_PAGE_PAYLOAD as u64)
    }
}
