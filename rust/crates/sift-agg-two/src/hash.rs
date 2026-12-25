//! Spillable `TwoHash` spine/dimension hash table (`src/agg/two/hash.h`,
//! `src/agg/two/hash.c`).
//!
//! Supports `INNER`, `SPINE_LEFT`, `DIM_LEFT`, `SEMI`, and `ANTI` joins,
//! null-safe (`IS NOT DISTINCT FROM`) keys, spine key uniqueness checks,
//! unmatched `SPINE_LEFT` emission, and memory-bounded 16-partition radix spill
//! & replay over `MemSpillStore`.

use std::collections::HashMap;

use sift_agg_exec::par::{decode_group_row_record, encode_group_row_record};
use sift_agg_exec::{ChildId, ParRecHdr, ParWireRecord, TupleBatch, encode_join_key};
use sift_agg_group::{GroupRow, GroupVal};
use sift_host::SiftError;
use sift_ht::{MemBufFile, MemSpillStore, SpillFile};
use sift_vec::VecTag;

use crate::spine::{SpineUniqueness, SpineUniquenessVerifier};

pub const TWO_HASH_SPILL_PARTS: usize = 16;

/// Join kind for one dimension/spine in a two-level aggregate (`TwoDimKind`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum TwoDimKind {
    #[default]
    Inner = 0,
    /// `spine LEFT JOIN arms`: unmatched spine rows emit at the end with NULL cell cols.
    SpineLeft = 1,
    /// `arms LEFT JOIN dim`: unmatched arm cells emit with NULL dim cols.
    DimLeft = 2,
    Semi = 3,
    Anti = 4,
}

/// Plan specification for one dimension/spine [`TwoHash`] stage.
#[derive(Clone, Debug)]
pub struct TwoDimSpec {
    pub child_id: ChildId,
    pub kind: TwoDimKind,
    /// Column indices on the cell (arm) side forming the equi-join key.
    pub cell_key_cols: Vec<usize>,
    /// Column indices on the dim/spine side forming the equi-join key.
    pub dim_key_cols: Vec<usize>,
    /// Null-safe (`IS NOT DISTINCT FROM`) flags per join key.
    pub null_safe: Vec<bool>,
    pub dim_col_tags: Vec<VecTag>,
    pub allow_spill: bool,
    pub budget_bytes: usize,
}

impl TwoDimSpec {
    pub fn new(
        child_id: ChildId,
        kind: TwoDimKind,
        cell_key_cols: Vec<usize>,
        dim_key_cols: Vec<usize>,
        dim_col_tags: Vec<VecTag>,
    ) -> Self {
        let nk = cell_key_cols.len();
        Self {
            child_id,
            kind,
            cell_key_cols,
            dim_key_cols,
            null_safe: vec![false; nk],
            dim_col_tags,
            allow_spill: true,
            budget_bytes: 4 * 1024 * 1024,
        }
    }

    pub const fn with_budget(mut self, budget_bytes: usize) -> Self {
        self.budget_bytes = budget_bytes;
        self
    }

    pub fn with_null_safe(mut self, null_safe: Vec<bool>) -> Self {
        self.null_safe = null_safe;
        self
    }
}

/// Spillable dimension/spine hash table (`TwoHash`).
#[derive(Debug)]
pub struct TwoHash {
    pub spec: TwoDimSpec,
    /// Resident dimension rows when not spilled.
    rows: Vec<Vec<GroupVal>>,
    /// Hash index `canonical_key_bytes -> matching dim row indices`.
    index: HashMap<Vec<u8>, Vec<u32>>,
    matched: Vec<bool>,
    unique_keys: bool,
    approx_bytes: usize,
    spilled: bool,
    /// 16 hash-partitioned spill files for dimension rows when `spilled == true`.
    dim_spill: Vec<Option<MemBufFile>>,
    /// 16 hash-partitioned spill files for incoming arm cells when `spilled == true`.
    cell_spill: Vec<Option<MemBufFile>>,
    /// Rows with non-null-safe NULL keys on `SpineLeft` (never match any cell, always unmatched).
    null_key_spine_rows: Vec<Vec<GroupVal>>,
    /// Cells with non-null-safe NULL keys on `DimLeft`/`Anti` buffered during spill.
    null_key_cells: Vec<Vec<GroupVal>>,
    store: MemSpillStore,
    pub spill_bytes: u64,
    pub total_dim_rows: u64,
}

impl TwoHash {
    pub fn new(spec: TwoDimSpec) -> Self {
        Self {
            spec,
            rows: Vec::new(),
            index: HashMap::new(),
            matched: Vec::new(),
            unique_keys: true,
            approx_bytes: 0,
            spilled: false,
            dim_spill: Vec::new(),
            cell_spill: Vec::new(),
            null_key_spine_rows: Vec::new(),
            null_key_cells: Vec::new(),
            store: MemSpillStore::new(),
            spill_bytes: 0,
            total_dim_rows: 0,
        }
    }

    #[inline]
    pub const fn is_spilled(&self) -> bool {
        self.spilled
    }

    #[inline]
    pub const fn is_left_spine(&self) -> bool {
        matches!(self.spec.kind, TwoDimKind::SpineLeft)
    }

    #[inline]
    pub const fn unique_keys(&self) -> bool {
        self.unique_keys
    }

    #[inline]
    pub const fn total_rows(&self) -> u64 {
        self.total_dim_rows
    }

    /// Inserts all active rows of a deformed child [`TupleBatch`] into this `TwoHash`.
    pub fn insert_batch(&mut self, batch: &TupleBatch) -> Result<(), SiftError> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut key_vals = Vec::with_capacity(self.spec.dim_key_cols.len());
        let mut key_buf = Vec::with_capacity(32);

        for row in batch.to_rows() {
            self.total_dim_rows += 1;
            key_vals.clear();
            for &kc in &self.spec.dim_key_cols {
                key_vals.push(row.get(kc).cloned().unwrap_or(GroupVal::Null));
            }
            let hash_opt = encode_join_key(&key_vals, &self.spec.null_safe, &mut key_buf);

            if !self.spilled {
                let est = 64usize.saturating_add(row.len().saturating_mul(24));
                if self.spec.allow_spill
                    && self.approx_bytes.saturating_add(est) > self.spec.budget_bytes
                    && !self.rows.is_empty()
                {
                    self.transition_to_spill()?;
                }
            }

            if self.spilled {
                match hash_opt {
                    Some(h) => self.write_dim_spill(h, &row)?,
                    None if self.spec.kind == TwoDimKind::SpineLeft => {
                        self.null_key_spine_rows.push(row);
                    }
                    None => {}
                }
                continue;
            }

            let est = 64usize.saturating_add(row.len().saturating_mul(24));
            self.approx_bytes = self.approx_bytes.saturating_add(est);
            let rid = self.rows.len() as u32;
            self.rows.push(row);
            self.matched.push(false);
            if hash_opt.is_some() {
                let entry = self.index.entry(key_buf.clone()).or_default();
                if !entry.is_empty() {
                    self.unique_keys = false;
                }
                entry.push(rid);
            }
        }
        Ok(())
    }

    fn transition_to_spill(&mut self) -> Result<(), SiftError> {
        self.spilled = true;
        self.dim_spill = (0..TWO_HASH_SPILL_PARTS).map(|_| None).collect();
        self.cell_spill = (0..TWO_HASH_SPILL_PARTS).map(|_| None).collect();
        self.index.clear();
        self.matched.clear();

        let existing = core::mem::take(&mut self.rows);
        let mut key_vals = Vec::with_capacity(self.spec.dim_key_cols.len());
        let mut key_buf = Vec::with_capacity(32);
        for row in existing {
            key_vals.clear();
            for &kc in &self.spec.dim_key_cols {
                key_vals.push(row.get(kc).cloned().unwrap_or(GroupVal::Null));
            }
            match encode_join_key(&key_vals, &self.spec.null_safe, &mut key_buf) {
                Some(h) => self.write_dim_spill(h, &row)?,
                None if self.spec.kind == TwoDimKind::SpineLeft => {
                    self.null_key_spine_rows.push(row);
                }
                None => {}
            }
        }
        self.approx_bytes = 0;
        Ok(())
    }

    fn write_dim_spill(&mut self, hash: u64, row: &[GroupVal]) -> Result<(), SiftError> {
        let file = sift_agg_group::spill_part_file(
            &mut self.dim_spill,
            &mut self.store,
            hash,
            "TwoHash dim spill file missing",
        )?;
        let bytes = write_row_to_file(file, row)?;
        self.spill_bytes = self.spill_bytes.saturating_add(bytes);
        Ok(())
    }

    /// Probes resident (non-spilled) rows matching `cell_row`.
    pub fn probe_resident(&self, cell_row: &[GroupVal], scratch: &mut Vec<u8>) -> Option<&[u32]> {
        let mut kvals = Vec::with_capacity(self.spec.cell_key_cols.len());
        for &c in &self.spec.cell_key_cols {
            kvals.push(cell_row.get(c).cloned().unwrap_or(GroupVal::Null));
        }
        encode_join_key(&kvals, &self.spec.null_safe, scratch)?;
        self.index.get(scratch.as_slice()).map(Vec::as_slice)
    }

    #[inline]
    pub fn row(&self, id: u32) -> Option<&[GroupVal]> {
        self.rows.get(id as usize).map(Vec::as_slice)
    }

    #[inline]
    pub fn mark_matched(&mut self, id: u32) {
        if let Some(m) = self.matched.get_mut(id as usize) {
            *m = true;
        }
    }

    /// Returns all unmatched resident spine rows (`SpineLeft`).
    pub fn unmatched_resident_rows(&self) -> Vec<&[GroupVal]> {
        self.matched
            .iter()
            .enumerate()
            .filter(|&(_, &m)| !m)
            .map(|(i, _)| self.rows[i].as_slice())
            .collect()
    }

    /// Verifies uniqueness of resident rows across an arbitrary column projection.
    pub fn verify_unique_for_cols(&self, cols: &[usize], null_safe: &[bool]) -> SpineUniqueness {
        if self.spilled {
            return if self.unique_keys {
                SpineUniqueness::Unique
            } else {
                SpineUniqueness::Duplicate {
                    first_row: 0,
                    dup_row: 1,
                }
            };
        }
        let mut v = SpineUniquenessVerifier::new();
        v.verify_rows(&self.rows, cols, null_safe)
    }

    /// Buffers one arm cell into the matching spill partition when `self.spilled == true`
    /// (`sift_two_hash_put_cell`).
    pub fn put_cell_spilled(&mut self, cell_row: &[GroupVal]) -> Result<(), SiftError> {
        let mut kvals = Vec::with_capacity(self.spec.cell_key_cols.len());
        for &c in &self.spec.cell_key_cols {
            kvals.push(cell_row.get(c).cloned().unwrap_or(GroupVal::Null));
        }
        let mut kbuf = Vec::with_capacity(32);
        let Some(h) = encode_join_key(&kvals, &self.spec.null_safe, &mut kbuf) else {
            if matches!(self.spec.kind, TwoDimKind::DimLeft | TwoDimKind::Anti) {
                self.null_key_cells.push(cell_row.to_vec());
            }
            return Ok(());
        };
        let file = sift_agg_group::spill_part_file(
            &mut self.cell_spill,
            &mut self.store,
            h,
            "TwoHash cell spill file missing",
        )?;
        let bytes = write_row_to_file(file, cell_row)?;
        self.spill_bytes = self.spill_bytes.saturating_add(bytes);
        Ok(())
    }

    /// Replays all 16 spilled partitions (`sift_two_hash_join_spilled`), invoking `emit` for
    /// every joined `(Option<cell_row>, Option<dim_row>)` pair according to `self.spec.kind`.
    pub fn replay_spilled_join<F>(&mut self, mut emit: F) -> Result<(), SiftError>
    where
        F: FnMut(Option<&[GroupVal]>, Option<&[GroupVal]>) -> Result<(), SiftError>,
    {
        if !self.spilled {
            return Ok(());
        }

        // Emit cells with NULL keys for DimLeft/Anti first.
        for cell in core::mem::take(&mut self.null_key_cells) {
            emit(Some(&cell), None)?;
        }

        // Emit spine rows with NULL keys for SpineLeft.
        for sp in core::mem::take(&mut self.null_key_spine_rows) {
            emit(None, Some(&sp))?;
        }

        let mut kvals = Vec::new();
        let mut kbuf = Vec::with_capacity(32);

        for p in 0..TWO_HASH_SPILL_PARTS {
            let dim_file = self.dim_spill[p].take();
            let cell_file = self.cell_spill[p].take();

            let dim_rows = match dim_file {
                Some(mut f) => read_all_rows(&mut f)?,
                None => Vec::new(),
            };
            let cell_rows = match cell_file {
                Some(mut f) => read_all_rows(&mut f)?,
                None => Vec::new(),
            };

            let mut part_idx: HashMap<Vec<u8>, Vec<usize>> = HashMap::with_capacity(dim_rows.len());
            let mut part_matched = vec![false; dim_rows.len()];
            for (di, drow) in dim_rows.iter().enumerate() {
                kvals.clear();
                for &kc in &self.spec.dim_key_cols {
                    kvals.push(drow.get(kc).cloned().unwrap_or(GroupVal::Null));
                }
                if encode_join_key(&kvals, &self.spec.null_safe, &mut kbuf).is_some() {
                    let entry = part_idx.entry(kbuf.clone()).or_default();
                    if !entry.is_empty() {
                        self.unique_keys = false;
                    }
                    entry.push(di);
                }
            }

            for cell in &cell_rows {
                kvals.clear();
                for &kc in &self.spec.cell_key_cols {
                    kvals.push(cell.get(kc).cloned().unwrap_or(GroupVal::Null));
                }
                let matched = encode_join_key(&kvals, &self.spec.null_safe, &mut kbuf)
                    .and_then(|_| part_idx.get(kbuf.as_slice()));

                match (self.spec.kind, matched) {
                    (
                        TwoDimKind::Inner | TwoDimKind::SpineLeft | TwoDimKind::DimLeft,
                        Some(ids),
                    ) => {
                        for &di in ids {
                            part_matched[di] = true;
                            emit(Some(cell), Some(&dim_rows[di]))?;
                        }
                    }
                    (TwoDimKind::DimLeft | TwoDimKind::Anti, None) => {
                        emit(Some(cell), None)?;
                    }
                    (TwoDimKind::Semi, Some(ids)) => {
                        if let Some(&first) = ids.first() {
                            part_matched[first] = true;
                            emit(Some(cell), Some(&dim_rows[first]))?;
                        }
                    }
                    (TwoDimKind::Inner | TwoDimKind::SpineLeft | TwoDimKind::Semi, None)
                    | (TwoDimKind::Anti, Some(_)) => {}
                }
            }

            if self.spec.kind == TwoDimKind::SpineLeft {
                for (di, drow) in dim_rows.iter().enumerate() {
                    if !part_matched[di] {
                        emit(None, Some(drow))?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn write_row_to_file<F: SpillFile>(f: &mut F, row: &[GroupVal]) -> Result<u64, SiftError> {
    let gr = GroupRow {
        keys: Vec::new(),
        aggs: row.to_vec(),
        set_idx: 0,
    };
    let wire = encode_group_row_record(&gr);
    let plen = wire.payload.len() as u32;
    f.write_all(&plen.to_le_bytes())?;
    f.write_all(&wire.payload)?;
    Ok(4u64.saturating_add(u64::from(plen)))
}

fn read_all_rows<F: SpillFile>(f: &mut F) -> Result<Vec<Vec<GroupVal>>, SiftError> {
    f.seek(0)?;
    let mut rows = Vec::new();
    let mut len_buf = [0u8; 4];
    while f.read_maybe_eof(&mut len_buf)? > 0 {
        let plen = u32::from_le_bytes(len_buf) as usize;
        let mut payload = vec![0u8; plen];
        f.read_exact(&mut payload)?;
        let wire = ParWireRecord {
            hdr: ParRecHdr::default(),
            payload,
        };
        let gr = decode_group_row_record(&wire)?;
        rows.push(gr.aggs);
    }
    Ok(rows)
}
