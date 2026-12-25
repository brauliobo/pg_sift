//! Map/JSONB-element pre-aggregate engine (`src/col/f2/agg/map_preagg*.c`).
//!
//! Includes:
//! - Hybrid month/day range-dim splitting & stitching ([`month_day`])
//! - Safe `'static` entity-keyed & map-key LEFT JOIN dimension lookup caches.

pub mod contract_emit;
pub mod emit_cost;
pub mod fold_cover;
pub mod kmap;
pub mod month_day;

pub use month_day::{
    MapRangeMonthDaySplit, MapRangeSubSpan, RangeZoneDecision, classify_range_zone,
    split_range_dim_month_day, stitch_month_day_cells,
};

use std::collections::HashMap;
use std::sync::Arc;

use sift_agg_group::AggGroup;
use sift_f2_preagg::{PreaggCell, PreaggCubeDesc};
use sift_host::{Host, SiftError};
use sift_vec::{BatchSel, BitMask2048, ColData, ColVec, OwnedColVec, VEC_LEN, Validity};

use crate::preagg::{PreaggAggSource, PreaggFoldStats};

/// Safe, `'static` LEFT JOIN dimension lookup cache for entity-keyed (`i64`) and
/// map-keyed (`Vec<u8>`) lookups (`map_preagg_dim.c`, `map_preagg_kmap.c`).
#[derive(Clone, Debug, Default)]
pub struct MapDimLookupCache {
    entity_i64: HashMap<i64, i64>,
    entity_str: HashMap<i64, Arc<[u8]>>,
    map_key_i64: HashMap<Vec<u8>, i64>,
    map_key_str: HashMap<Vec<u8>, Arc<[u8]>>,
}

impl MapDimLookupCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_entity_i64(&mut self, entity_id: i64, dim_val: i64) {
        self.entity_i64.insert(entity_id, dim_val);
    }

    pub fn insert_entity_str(&mut self, entity_id: i64, dim_val: impl Into<Arc<[u8]>>) {
        self.entity_str.insert(entity_id, dim_val.into());
    }

    pub fn insert_map_key_i64(&mut self, map_key: Vec<u8>, dim_val: i64) {
        self.map_key_i64.insert(map_key, dim_val);
    }

    pub fn insert_map_key_str(&mut self, map_key: Vec<u8>, dim_val: impl Into<Arc<[u8]>>) {
        self.map_key_str.insert(map_key, dim_val.into());
    }

    #[inline]
    pub fn probe_entity_i64(&self, entity_id: i64) -> Option<i64> {
        self.entity_i64.get(&entity_id).copied()
    }

    #[inline]
    pub fn probe_entity_str(&self, entity_id: i64) -> Option<&[u8]> {
        self.entity_str.get(&entity_id).map(Arc::as_ref)
    }

    #[inline]
    pub fn probe_map_key_i64(&self, map_key: &[u8]) -> Option<i64> {
        self.map_key_i64.get(map_key).copied()
    }

    #[inline]
    pub fn probe_map_key_str(&self, map_key: &[u8]) -> Option<&[u8]> {
        self.map_key_str.get(map_key).map(Arc::as_ref)
    }

    /// Probes a batch of `entity_ids` via LEFT JOIN (missing keys produce SQL NULL),
    /// returning an owned `'static` [`OwnedColVec`] of string dimension values.
    pub fn probe_entity_str_batch(
        &self,
        entity_ids: &[Option<i64>],
    ) -> Result<OwnedColVec, SiftError> {
        let refs: Vec<Option<&[u8]>> = entity_ids
            .iter()
            .map(|id| id.and_then(|k| self.probe_entity_str(k)))
            .collect();
        OwnedColVec::from_str_options(&refs)
    }
}

/// Folds stitched `(period_row, &PreaggCell)` pairs from [`stitch_month_day_cells`]
/// into an [`AggGroup`] whose first key is `period_row` (`i64`) and optional second
/// key is an entity-joined dimension (`i64`) resolved via `dim_cache`.
pub fn fold_stitched_month_day<H: Host>(
    host: &H,
    cd: &PreaggCubeDesc,
    stitched: &[(u32, &PreaggCell)],
    entity_dim: Option<usize>,
    dim_cache: Option<&MapDimLookupCache>,
    agg_sources: &[PreaggAggSource],
    group: &mut AggGroup,
) -> Result<PreaggFoldStats, SiftError> {
    let mut stats = PreaggFoldStats {
        cells_seen: stitched.len() as u64,
        ..PreaggFoldStats::default()
    };
    if stitched.is_empty() {
        return Ok(stats);
    }
    let aggs = group.spec().aggs.clone();
    let has_entity_key = entity_dim.is_some();

    let mut off = 0usize;
    while off < stitched.len() {
        let len = (stitched.len() - off).min(VEC_LEN);
        let mut period_vals = Vec::with_capacity(len);
        let mut dim_vals = Vec::with_capacity(len);
        let mut dim_valid = BitMask2048::ZERO;
        let mut dim_has_null = false;
        let mut cell_states = Vec::with_capacity(len);

        for r in 0..len {
            let (period_row, cell) = stitched[off + r];
            period_vals.push(i64::from(period_row));

            if let Some(edim) = entity_dim {
                if ((cell.hdr.dim_null_mask >> edim) & 1) != 0 {
                    dim_vals.push(0);
                    dim_has_null = true;
                } else {
                    let eid = cell.hdr.keys[edim];
                    let mapped = match dim_cache {
                        Some(cache) => cache.probe_entity_i64(eid),
                        None => Some(eid),
                    };
                    match mapped {
                        Some(v) => {
                            dim_vals.push(v);
                            dim_valid.set(r);
                        }
                        None => {
                            dim_vals.push(0);
                            dim_has_null = true;
                        }
                    }
                }
            }

            let mut row_states = Vec::with_capacity(aggs.len());
            for (ai, a) in aggs.iter().enumerate() {
                row_states.push(crate::preagg::soa::cell_agg_state(
                    cd,
                    cell,
                    a,
                    agg_sources[ai],
                )?);
            }
            cell_states.push(row_states);
        }

        let mut key_cols = vec![ColVec::all_valid(
            ColData::I64(period_vals.as_slice()),
            len as u16,
        )];
        if has_entity_key {
            let valid = if dim_has_null {
                Validity::Bitmap(&dim_valid.words)
            } else {
                Validity::AllValid
            };
            key_cols.push(ColVec::new(
                ColData::I64(dim_vals.as_slice()),
                valid,
                len as u16,
            ));
        }
        let cb = sift_agg_group::CellBatch {
            sel: BatchSel::all(len as u16),
            cell_states,
        };
        group.merge_cells(host, &key_cols, &cb)?;
        stats.cells_folded += len as u64;
        stats.batches_merged += 1;
        off += len;
    }

    Ok(stats)
}
