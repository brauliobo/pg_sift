#![forbid(unsafe_code)]

//! BM25 `TidBridge` hybrid narrowing (`store_ops_bridge.c`, `store_ops_hybrid.c`)
//! and Format 1 cardinality statistics view (`store_card.c`).

use std::collections::{HashMap, HashSet};

use sift_col_api::{ColIndexStats, ColKind, ColLeafStats, ColSchema, ColStore, ColUnit};
use sift_f1_store::tomb::TombLog;
use sift_f1_store::wire::{SiftKey, sift_block_sb, sift_key_block};

/// One BM25 scored hit bridged into an F1 analytical scan.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TidHit {
    pub tid: SiftKey,
    pub score: f64,
}

/// BM25 `TidBridge` holding sorted/indexed `(tid -> bm25_score)` hits and superblock bloom
/// for unit-level skipping (`sift_f1_src_bridge_*`).
#[derive(Clone, Debug, Default)]
pub struct TidBridge {
    hits: HashMap<SiftKey, f64>,
    superblocks: HashSet<u32>,
}

impl TidBridge {
    pub fn from_hits(hits: &[TidHit]) -> Self {
        let mut map = HashMap::with_capacity(hits.len());
        let mut sbs = HashSet::new();
        for &h in hits {
            map.insert(h.tid, h.score);
            sbs.insert(sift_block_sb(sift_key_block(h.tid)));
        }
        Self {
            hits: map,
            superblocks: sbs,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.hits.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    /// Returns true if a non-key-cut unit's superblock may contain a BM25 hit
    /// (`sift_col_unit_bridge_may`).
    #[inline]
    pub fn may_hit_unit(&self, unit: &ColUnit, is_key_cut: bool) -> bool {
        if self.hits.is_empty() {
            return false;
        }
        if is_key_cut || unit.in_wbuf {
            return true;
        }
        self.superblocks.contains(&unit.sb)
    }

    /// Probes a batch of row TIDs against the bridge (resolving HOT update chain roots
    /// through `hot_tomb` when present), returning `(kept_indices, scores)` (`sift_f1_src_bridge_narrow`).
    pub fn narrow_batch(
        &self,
        tids: &[SiftKey],
        hot_tomb: Option<&TombLog>,
    ) -> (Vec<usize>, Vec<f64>) {
        let mut kept = Vec::new();
        let mut scores = Vec::new();
        for (idx, &tid) in tids.iter().enumerate() {
            let root = hot_tomb.map_or(tid, |t| t.hot_root(tid));
            if let Some(&sc) = self.hits.get(&root) {
                kept.push(idx);
                scores.push(sc);
            }
        }
        (kept, scores)
    }
}

/// Cardinality & cost statistics view for one column (`SiftColCardStats` in `store_card.c`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CardColStats {
    pub col: u16,
    pub total_rows: u64,
    pub null_rows: u64,
    pub ndv_est: Option<f64>,
    pub min_i64: Option<i64>,
    pub max_i64: Option<i64>,
    pub avg_comp_bytes_row: f64,
    pub avg_dec_bytes_row: f64,
    pub zone_overlap_ratio: f64,
}

/// Format 1 cardinality statistics view (`SiftCardStatsView` in `store_card.c`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardStatsView {
    pub total_rows: u64,
    pub total_bytes: u64,
    pub cols: Vec<CardColStats>,
}

impl CardStatsView {
    /// Derives per-column cardinality and per-row compressed byte estimates from F1 index/leaf stats.
    pub fn from_f1_stats(schema: &ColSchema, idx: &ColIndexStats, leaves: &[ColLeafStats]) -> Self {
        let ncols = schema.ncols();
        let mut raw_widths = vec![0.0f64; ncols];
        let mut width_sum = 0.0f64;
        for (i, def) in schema.cols.iter().enumerate() {
            let ls = leaves.get(i);
            let bits = if def.kind != ColKind::Scalar {
                8.0
            } else {
                match def.store {
                    ColStore::F4 | ColStore::F8 => 64.0,
                    ColStore::Str => {
                        let d = ls.map_or(2.0, |s| f64::from(s.dict_n).max(2.0));
                        d.log2().ceil().max(1.0)
                    }
                    ColStore::Int => {
                        if let Some(s) = ls
                            && s.has_range
                            && s.max > s.min
                        {
                            let span = (s.max as f64 - s.min as f64 + 2.0).max(2.0);
                            span.log2().ceil().max(1.0)
                        } else {
                            64.0
                        }
                    }
                    ColStore::Var => 128.0,
                }
            };
            raw_widths[i] = bits / 8.0;
            width_sum += raw_widths[i];
        }

        let nrows_f = (idx.nrows as f64).max(1.0);
        let bytes_per_row_total = if idx.bytes > 0 {
            (idx.bytes as f64) / nrows_f
        } else {
            width_sum
        };

        let mut cols = Vec::with_capacity(ncols);
        for (i, def) in schema.cols.iter().enumerate() {
            let ls = leaves.get(i);
            let share = if width_sum > 0.0 {
                (raw_widths[i] * bytes_per_row_total / width_sum).min(raw_widths[i])
            } else {
                raw_widths[i]
            };
            let total_rows = ls.map_or(idx.nrows, |s| s.nvals as u64);
            let null_rows = ls.map_or(0, |s| s.nnull as u64);
            let ndv_est = ls.and_then(|s| {
                if def.store == ColStore::Str && s.dict_n > 0 {
                    Some(f64::from(s.dict_n))
                } else if s.set_keys > 0.0 {
                    Some(s.set_keys)
                } else {
                    None
                }
            });
            let (min_i64, max_i64, overlap) = match ls {
                Some(s) if s.has_range && s.max > s.min => {
                    let full_span = (s.max as f64 - s.min as f64).max(1.0);
                    let avg_unit_span = if s.nzone > 0.0 {
                        s.span / s.nzone
                    } else {
                        full_span
                    };
                    (
                        Some(s.min),
                        Some(s.max),
                        (avg_unit_span / full_span).clamp(0.0, 1.0),
                    )
                }
                _ => (None, None, 1.0),
            };
            cols.push(CardColStats {
                col: i as u16,
                total_rows,
                null_rows,
                ndv_est,
                min_i64,
                max_i64,
                avg_comp_bytes_row: share,
                avg_dec_bytes_row: share.max(8.0),
                zone_overlap_ratio: overlap,
            });
        }

        Self {
            total_rows: idx.nrows,
            total_bytes: idx.bytes,
            cols,
        }
    }
}
