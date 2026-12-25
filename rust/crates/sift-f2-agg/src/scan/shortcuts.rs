//! Format 2 scan shortcuts:
//! - Cost-only Block 0 planner cardinality synopsis (`CPSY` v1, `synopsis.{h,c}`)
//! - `SEC_AGG_TOTALS` O(1) whole-granule/whole-part aggregate shortcut (`totals.{h,c}`)
//! - Top-N granule zone pruner (`topn.c`)

use sift_agg_group::{AggCallSpec, AggKind, GroupVal};
use sift_f2_part::{
    AggTotalsReader, SIFT_AGGTOT_F_HAS_EXC, SIFT_AGGTOT_F_HAS_MINMAX, SIFT_AGGTOT_F_OVERFLOW,
    SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SiftZone,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_vec::{VecTag, f8_total_cmp};

pub const SIFT_COL_SYNOPSIS_MAGIC: u32 = 0x4350_5359; // "CPSY"
pub const SIFT_COL_SYNOPSIS_VERSION: u16 = 1;
pub const SIFT_COL_SYNOPSIS_MAX_COLS: usize = 64;
pub const SIFT_CSYN_ALL_PARTS: u16 = 1 << 0;
pub const SIFT_CSYN_HAS_PREAGG: u16 = 1 << 1;

/// Cost-only Block 0 planner synopsis header (`SiftColPlanSynopsisHdr`, 64 bytes).
///
/// Strictly cost-only: never used for correctness proofs or skipping MVCC checks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColPlanSynopsisHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
    pub njoints: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub manifest_version: u64,
    pub schema_hash: u32,
    pub nfiles: u32,
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub column_bytes: u64,
}

/// Per-column cost-only synopsis stats (`SiftColPlanSynopsisCol`, 64 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColPlanSynopsisCol {
    pub flags: u16,
    pub ndv_est: f32,
    pub avg_comp_bytes_row: f32,
    pub zone_overlap_ratio: f32,
    pub zone_monotonicity: f32,
    pub null_frac: f32,
    pub key_present_frac: f32,
    pub unheld_frac: f32,
    pub skip_cover: f32,
    pub skip_keys: f32,
    pub mean: f32,
    pub min_i64: i64,
    pub max_i64: i64,
}

/// Complete cost-only planner cardinality synopsis (`SiftColPlanSynopsis`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColPlanSynopsis {
    pub hdr: ColPlanSynopsisHdr,
    pub cols: Vec<ColPlanSynopsisCol>,
}

impl ColPlanSynopsis {
    pub const HDR_BYTES: usize = 64;
    pub const COL_BYTES: usize = 64;

    /// Encodes the synopsis with CRC32C covering bytes `16..end` (from `manifest_version`).
    pub fn encode(&self) -> Vec<u8> {
        let ncols = self.cols.len().min(SIFT_COL_SYNOPSIS_MAX_COLS);
        let mut out = vec![0u8; Self::HDR_BYTES + ncols * Self::COL_BYTES];
        out[0..4].copy_from_slice(&SIFT_COL_SYNOPSIS_MAGIC.to_le_bytes());
        out[4..6].copy_from_slice(&SIFT_COL_SYNOPSIS_VERSION.to_le_bytes());
        out[6..8].copy_from_slice(&(ncols as u16).to_le_bytes());
        out[8..10].copy_from_slice(&0u16.to_le_bytes());
        out[10..12].copy_from_slice(&self.hdr.flags.to_le_bytes());
        // bytes 12..16 = crc32c (filled after body)
        out[16..24].copy_from_slice(&self.hdr.manifest_version.to_le_bytes());
        out[24..28].copy_from_slice(&self.hdr.schema_hash.to_le_bytes());
        out[28..32].copy_from_slice(&self.hdr.nfiles.to_le_bytes());
        out[32..40].copy_from_slice(&self.hdr.total_live_rows.to_le_bytes());
        out[40..48].copy_from_slice(&self.hdr.total_granules.to_le_bytes());
        out[48..56].copy_from_slice(&self.hdr.column_bytes.to_le_bytes());

        for (i, c) in self.cols.iter().take(ncols).enumerate() {
            let b = &mut out[Self::HDR_BYTES + i * Self::COL_BYTES..];
            b[0..2].copy_from_slice(&c.flags.to_le_bytes());
            b[4..8].copy_from_slice(&c.ndv_est.to_bits().to_le_bytes());
            b[8..12].copy_from_slice(&c.avg_comp_bytes_row.to_bits().to_le_bytes());
            b[12..16].copy_from_slice(&c.zone_overlap_ratio.to_bits().to_le_bytes());
            b[16..20].copy_from_slice(&c.zone_monotonicity.to_bits().to_le_bytes());
            b[20..24].copy_from_slice(&c.null_frac.to_bits().to_le_bytes());
            b[24..28].copy_from_slice(&c.key_present_frac.to_bits().to_le_bytes());
            b[28..32].copy_from_slice(&c.unheld_frac.to_bits().to_le_bytes());
            b[32..36].copy_from_slice(&c.skip_cover.to_bits().to_le_bytes());
            b[36..40].copy_from_slice(&c.skip_keys.to_bits().to_le_bytes());
            b[40..44].copy_from_slice(&c.mean.to_bits().to_le_bytes());
            b[48..56].copy_from_slice(&c.min_i64.to_le_bytes());
            b[56..64].copy_from_slice(&c.max_i64.to_le_bytes());
        }

        let crc = crc32c(&out[16..]);
        out[12..16].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// Decodes and validates magic, version, CRC32C, `manifest_version`, and `schema_hash`.
    /// Returns `Ok(None)` if stale/mismatched so callers fall back cleanly to sampling.
    pub fn decode_validated(
        bytes: &[u8],
        expected_manifest_ver: u64,
        expected_schema_hash: u32,
    ) -> Result<Option<Self>, SiftError> {
        if bytes.len() < Self::HDR_BYTES {
            return Ok(None);
        }
        let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        let ncols = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
        let njoints = u16::from_le_bytes([bytes[8], bytes[9]]);
        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        let stored_crc = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if magic != SIFT_COL_SYNOPSIS_MAGIC
            || version != SIFT_COL_SYNOPSIS_VERSION
            || ncols > SIFT_COL_SYNOPSIS_MAX_COLS
        {
            return Ok(None);
        }
        let need = Self::HDR_BYTES + ncols * Self::COL_BYTES;
        if bytes.len() < need {
            return Ok(None);
        }
        if crc32c(&bytes[16..need]) != stored_crc {
            return Ok(None);
        }
        let manifest_version = read_u64(bytes, 16);
        let schema_hash = read_u32(bytes, 24);
        if manifest_version != expected_manifest_ver || schema_hash != expected_schema_hash {
            return Ok(None);
        }
        let hdr = ColPlanSynopsisHdr {
            magic,
            version,
            ncols: ncols as u16,
            njoints,
            flags,
            crc32c: stored_crc,
            manifest_version,
            schema_hash,
            nfiles: read_u32(bytes, 28),
            total_live_rows: read_u64(bytes, 32),
            total_granules: read_u64(bytes, 40),
            column_bytes: read_u64(bytes, 48),
        };
        let mut cols = Vec::with_capacity(ncols);
        for i in 0..ncols {
            let b = &bytes[Self::HDR_BYTES + i * Self::COL_BYTES..];
            cols.push(ColPlanSynopsisCol {
                flags: u16::from_le_bytes([b[0], b[1]]),
                ndv_est: f32::from_bits(read_u32(b, 4)),
                avg_comp_bytes_row: f32::from_bits(read_u32(b, 8)),
                zone_overlap_ratio: f32::from_bits(read_u32(b, 12)),
                zone_monotonicity: f32::from_bits(read_u32(b, 16)),
                null_frac: f32::from_bits(read_u32(b, 20)),
                key_present_frac: f32::from_bits(read_u32(b, 24)),
                unheld_frac: f32::from_bits(read_u32(b, 28)),
                skip_cover: f32::from_bits(read_u32(b, 32)),
                skip_keys: f32::from_bits(read_u32(b, 36)),
                mean: f32::from_bits(read_u32(b, 40)),
                min_i64: read_u64(b, 48) as i64,
                max_i64: read_u64(b, 56) as i64,
            });
        }
        Ok(Some(Self { hdr, cols }))
    }
}

/// Whole-granule/whole-part O(1) aggregate accumulator fed from `SEC_AGG_TOTALS`
/// (`src/col/f2/agg/totals.{h,c}`).
#[derive(Clone, Debug)]
pub struct TotalsShortcutAcc {
    aggs: Vec<AggCallSpec>,
    counts: Vec<u64>,
    sums: Vec<i128>,
    mins: Vec<Option<i64>>,
    maxs: Vec<Option<i64>>,
    granules_answered: u64,
}

impl TotalsShortcutAcc {
    /// Creates a shortcut accumulator if every aggregate in `aggs` is ungrouped,
    /// unfiltered, and supported by `SEC_AGG_TOTALS` (`COUNT(*)`, `COUNT`, `SUM`,
    /// `AVG`, `MIN`, `MAX` on integer/Num64).
    pub fn try_new(aggs: &[AggCallSpec]) -> Option<Self> {
        if aggs.is_empty() {
            return None;
        }
        for a in aggs {
            if a.filter_idx.is_some() {
                return None;
            }
            let ok = match a.kind {
                AggKind::CountStar => true,
                AggKind::Count | AggKind::Sum | AggKind::Avg | AggKind::Min | AggKind::Max => {
                    matches!(a.arg_type, VecTag::I32 | VecTag::I64 | VecTag::Num64)
                }
                _ => false,
            };
            if !ok {
                return None;
            }
        }
        let n = aggs.len();
        Some(Self {
            aggs: aggs.to_vec(),
            counts: vec![0; n],
            sums: vec![0; n],
            mins: vec![None; n],
            maxs: vec![None; n],
            granules_answered: 0,
        })
    }

    #[inline]
    pub const fn granules_answered(&self) -> u64 {
        self.granules_answered
    }

    /// Attempts to answer a clean (zero dead rows, all-visible, no WHERE) granule
    /// in O(1) from `totals` and per-column `zones`. Returns `false` if any required
    /// column has exceptions, overflow, or missing totals (caller scans normally).
    pub fn try_answer_granule(
        &mut self,
        granule: u32,
        granule_rows: u32,
        totals: &AggTotalsReader<'_>,
        zones: &[Option<SiftZone>],
        col_to_leaf: &[u16],
    ) -> Result<bool, SiftError> {
        // Validate all aggs first so partial updates never happen on refusal.
        let mut updates: Vec<(u64, i128, Option<i64>, Option<i64>)> =
            Vec::with_capacity(self.aggs.len());

        for a in &self.aggs {
            if matches!(a.kind, AggKind::CountStar) {
                updates.push((u64::from(granule_rows), 0, None, None));
                continue;
            }
            let Some(col_idx) = a.arg_col else {
                return Ok(false);
            };
            let Some(&leaf) = col_to_leaf.get(col_idx) else {
                return Ok(false);
            };
            let Some(z) = zones.get(col_idx).and_then(|z| *z) else {
                return Ok(false);
            };
            let nn = u64::from(granule_rows.saturating_sub(z.nnull));
            let Some(tc) = totals.find_col(leaf) else {
                return Ok(false);
            };
            if (tc.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW)) != 0 {
                return Ok(false);
            }
            let sum = match a.kind {
                AggKind::Sum | AggKind::Avg => {
                    let sums = totals.col_sums(tc)?;
                    let Some(gs) = sums.get(granule as usize) else {
                        return Ok(false);
                    };
                    gs.to_i128()
                }
                _ => 0,
            };
            let (mn, mx) = if nn > 0 && (z.flags & SIFT_ZONE_NONE) == 0 {
                (Some(z.min_i64()), Some(z.max_i64()))
            } else {
                (None, None)
            };
            updates.push((nn, sum, mn, mx));
        }

        for (i, (nn, sum, mn, mx)) in updates.into_iter().enumerate() {
            self.counts[i] += nn;
            self.sums[i] += sum;
            if let Some(v) = mn {
                self.mins[i] = Some(self.mins[i].map_or(v, |cur| cur.min(v)));
            }
            if let Some(v) = mx {
                self.maxs[i] = Some(self.maxs[i].map_or(v, |cur| cur.max(v)));
            }
        }
        self.granules_answered += 1;
        Ok(true)
    }

    /// Attempts to answer an entire clean part in O(1) directly from `AggTotalsCol` headers.
    pub fn try_answer_part(
        &mut self,
        part_rows: u64,
        totals: &AggTotalsReader<'_>,
        col_to_leaf: &[u16],
    ) -> bool {
        let mut updates = Vec::with_capacity(self.aggs.len());
        for a in &self.aggs {
            if matches!(a.kind, AggKind::CountStar) {
                updates.push((part_rows, 0i128, None, None));
                continue;
            }
            let Some(col_idx) = a.arg_col else {
                return false;
            };
            let Some(&leaf) = col_to_leaf.get(col_idx) else {
                return false;
            };
            let Some(tc) = totals.find_col(leaf) else {
                return false;
            };
            if (tc.flags & (SIFT_AGGTOT_F_HAS_EXC | SIFT_AGGTOT_F_OVERFLOW)) != 0 {
                return false;
            }
            let has_mm = (tc.flags & SIFT_AGGTOT_F_HAS_MINMAX) != 0 && tc.nn > 0;
            if matches!(a.kind, AggKind::Min | AggKind::Max) && tc.nn > 0 && !has_mm {
                return false;
            }
            updates.push((
                tc.nn,
                tc.sum_i128(),
                has_mm.then_some(tc.min),
                has_mm.then_some(tc.max),
            ));
        }
        for (i, (nn, sum, mn, mx)) in updates.into_iter().enumerate() {
            self.counts[i] += nn;
            self.sums[i] += sum;
            if let Some(v) = mn {
                self.mins[i] = Some(self.mins[i].map_or(v, |cur| cur.min(v)));
            }
            if let Some(v) = mx {
                self.maxs[i] = Some(self.maxs[i].map_or(v, |cur| cur.max(v)));
            }
        }
        self.granules_answered += u64::from(totals.hdr.ngranules);
        true
    }

    /// Emits finalized [`GroupVal`]s matching `AggGroup::finish()` ordering.
    pub fn finish(&self) -> Vec<GroupVal> {
        self.aggs
            .iter()
            .enumerate()
            .map(|(i, a)| match a.kind {
                AggKind::CountStar | AggKind::Count => GroupVal::I64(self.counts[i] as i64),
                AggKind::Sum => {
                    if self.counts[i] == 0 {
                        GroupVal::Null
                    } else if a.arg_type == VecTag::Num64 {
                        GroupVal::I128 {
                            val: self.sums[i],
                            scale: a.scale,
                        }
                    } else {
                        GroupVal::I128 {
                            val: self.sums[i],
                            scale: 0,
                        }
                    }
                }
                AggKind::Avg => {
                    if self.counts[i] == 0 {
                        GroupVal::Null
                    } else {
                        GroupVal::F64(self.sums[i] as f64 / self.counts[i] as f64)
                    }
                }
                AggKind::Min => self.mins[i].map_or(GroupVal::Null, GroupVal::I64),
                AggKind::Max => self.maxs[i].map_or(GroupVal::Null, GroupVal::I64),
                _ => GroupVal::Null,
            })
            .collect()
    }
}

/// Top-N granule pruner skipping granules whose zone bounds cannot beat the K-th winner
/// (`src/col/f2/agg/topn.c`).
#[derive(Clone, Copy, Debug)]
pub struct TopNGranulePruner {
    pub desc: bool,
    pub nulls_first: bool,
    pub with_ties: bool,
    pub is_float: bool,
    pub threshold_raw: Option<i64>,
    pub granules_pruned: u64,
}

impl TopNGranulePruner {
    pub const fn new(desc: bool, nulls_first: bool, with_ties: bool, is_float: bool) -> Self {
        Self {
            desc,
            nulls_first,
            with_ties,
            is_float,
            threshold_raw: None,
            granules_pruned: 0,
        }
    }

    pub fn update_threshold_i64(&mut self, kth_val: i64) {
        self.threshold_raw = Some(kth_val);
    }

    pub fn update_threshold_f64(&mut self, kth_val: f64) {
        self.threshold_raw = Some(kth_val.to_bits() as i64);
    }

    /// Returns `true` if the granule can be safely skipped because no row in `zone`
    /// can enter the Top-N set.
    pub fn can_prune_granule(&mut self, zone: &SiftZone) -> bool {
        let Some(th) = self.threshold_raw else {
            return false;
        };
        if self.nulls_first && zone.nnull > 0 {
            return false;
        }
        if (zone.flags & SIFT_ZONE_NONE) != 0 {
            if !self.nulls_first {
                self.granules_pruned += 1;
                return true;
            }
            return false;
        }
        let prune = if self.is_float || (zone.flags & SIFT_ZONE_FLOAT) != 0 {
            if (zone.flags & SIFT_ZONE_HAS_NAN) != 0 && self.desc {
                return false; // NaN sorts highest in PostgreSQL float8 order
            }
            let th_f = f64::from_bits(th as u64);
            let best = if self.desc {
                zone.max_f64()
            } else {
                zone.min_f64()
            };
            let cmp = f8_total_cmp(best, th_f);
            if self.desc {
                if self.with_ties {
                    cmp.is_lt()
                } else {
                    cmp.is_le()
                }
            } else if self.with_ties {
                cmp.is_gt()
            } else {
                cmp.is_ge()
            }
        } else {
            let best = if self.desc {
                zone.max_i64()
            } else {
                zone.min_i64()
            };
            if self.desc {
                if self.with_ties {
                    best < th
                } else {
                    best <= th
                }
            } else if self.with_ties {
                best > th
            } else {
                best >= th
            }
        };
        if prune {
            self.granules_pruned += 1;
        }
        prune
    }
}

#[inline]
fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
