//! Multi-row batch JSONB shredder and scalar columnar summary kernels matching
//! `src/col/shred/kern.c` and batch-level Dremel repetition assembly.

use sift_host::SiftError;

use crate::jsonb::JsonbContainer;
use crate::schema::{ColTag, ShredSpec, ShredState};
use crate::shred::{ColData, KeyDict, ShredCol, ShredGroup, ShredLimits, Shredder};

/// Exception / raw-fallback entry captured for a row in a `ShredBatch`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchException {
    pub row: u32,
    pub key: i32,
    pub slot: u32,
    pub bytes: Vec<u8>,
    pub tag: ColTag,
}

/// Multi-row columnar output produced by `BatchShredder`.
#[derive(Clone, Debug, PartialEq)]
pub struct ShredBatch {
    pub nrows: usize,
    pub cols: Vec<ShredCol>,
    pub groups: Vec<ShredGroup>,
    pub text: Vec<u8>,
    pub keys: KeyDict,
    pub exceptions: Vec<BatchException>,
}

impl ShredBatch {
    fn new(spec: &ShredSpec) -> Self {
        let cols = spec.cols.iter().map(|c| ShredCol::new(c.ty)).collect();
        let groups = (0..spec.groups.len())
            .map(|_| ShredGroup::default())
            .collect();
        Self {
            nrows: 0,
            cols,
            groups,
            text: Vec::new(),
            keys: KeyDict::new(),
            exceptions: Vec::new(),
        }
    }

    /// Reads the text slice for column `col` at element `slot`, if its state is `Value`.
    pub fn text_bytes(&self, col: usize, slot: usize) -> Option<&[u8]> {
        let c = self.cols.get(col)?;
        if *c.state.get(slot)? != ShredState::Value {
            return None;
        }
        let &(off, len) = c.data.as_text_spans()?.get(slot)?;
        self.text.get(off as usize..(off as usize) + (len as usize))
    }

    /// Reads the UTF-8 string for column `col` at element `slot`, if its state is `Value`.
    pub fn text_str(&self, col: usize, slot: usize) -> Option<&str> {
        core::str::from_utf8(self.text_bytes(col, slot)?).ok()
    }

    /// Computes `(nulls_bitmap, overflow_bitmap)` for column `col` (`state_bits`).
    pub fn col_bitmaps(&self, col: usize) -> Option<(Vec<u64>, Vec<u64>)> {
        let c = self.cols.get(col)?;
        let nwords = c.state.len().div_ceil(64);
        let mut nulls = vec![0u64; nwords];
        let mut ovf = vec![0u64; nwords];
        state_bits(&c.state, &mut nulls, &mut ovf);
        Some((nulls, ovf))
    }
}

/// Batch JSONB shredder accumulating multiple rows into contiguous typed columnar
/// arrays with Dremel/LIST repetition offsets and raw exception fallbacks.
#[derive(Clone, Debug)]
pub struct BatchShredder {
    shredder: Shredder,
    batch: ShredBatch,
}

impl BatchShredder {
    pub fn new(spec: ShredSpec, limits: ShredLimits, keep_payloads: bool) -> Self {
        let batch = ShredBatch::new(&spec);
        let mut shredder = Shredder::new(spec, limits);
        shredder.set_keep_payloads(keep_payloads);
        Self { shredder, batch }
    }

    /// Appends a SQL NULL document row (root leaves `Absent`, child lists empty & `Absent`).
    pub fn add_null_row(&mut self) {
        self.shredder.begin();
        self.append_current_doc();
    }

    /// Shreds and appends a raw `JsonbContainer` document.
    pub fn add_jsonb(&mut self, container: &JsonbContainer<'_>) -> Result<(), SiftError> {
        self.shredder.shred_jsonb(container)?;
        self.append_current_doc();
        Ok(())
    }

    /// Shreds and appends a PostgreSQL varlena `Jsonb` datum.
    pub fn add_jsonb_varlena(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.shredder.shred_jsonb_varlena(bytes)?;
        self.append_current_doc();
        Ok(())
    }

    /// Consumes the batch shredder and returns the finalized `ShredBatch`.
    pub fn finish(mut self) -> ShredBatch {
        self.batch.keys = self.shredder.into_dict();
        self.batch
    }

    fn append_current_doc(&mut self) {
        let row_idx = self.batch.nrows as u32;
        let doc = self.shredder.doc();
        let spec = self.shredder.spec();
        let text_base = self.batch.text.len() as u32;
        self.batch.text.extend_from_slice(&doc.text);

        let group_bases: Vec<u32> = self.batch.groups.iter().map(|g| g.n).collect();

        for (c_idx, src_col) in doc.cols.iter().enumerate() {
            let dst_col = &mut self.batch.cols[c_idx];
            dst_col.state.extend_from_slice(&src_col.state);
            dst_col.tag.extend_from_slice(&src_col.tag);
            dst_col.ovf |= src_col.ovf;
            match (&mut dst_col.data, &src_col.data) {
                (ColData::Int(dst), ColData::Int(src)) => dst.extend_from_slice(src),
                (ColData::Float(dst), ColData::Float(src)) => dst.extend_from_slice(src),
                (ColData::Text(dst), ColData::Text(src)) => {
                    for (slot, &(off, len)) in src.iter().enumerate() {
                        if src_col.state[slot] == ShredState::Value {
                            dst.push((text_base + off, len));
                        } else {
                            dst.push((0, 0));
                        }
                    }
                }
                _ => {}
            }
        }

        for (g_idx, src_g) in doc.groups.iter().enumerate() {
            let dst_g = &mut self.batch.groups[g_idx];
            let base = group_bases[g_idx];
            for &e in &src_g.end {
                dst_g.end.push(base + e);
            }
            dst_g.lstate.extend_from_slice(&src_g.lstate);
            dst_g.ltag.extend_from_slice(&src_g.ltag);
            dst_g.keyid.extend_from_slice(&src_g.keyid);
            dst_g.n += src_g.n;
            dst_g.pn += src_g.pn;
        }

        for pay in &doc.payloads {
            let shifted_slot = if pay.key >= 0 {
                let g = spec.cols[pay.key as usize].group;
                group_bases[g] + pay.slot
            } else {
                let g = (-pay.key - 1) as usize;
                let pg = spec.groups[g].parent.unwrap_or(0);
                group_bases[pg] + pay.slot
            };
            self.batch.exceptions.push(BatchException {
                row: row_idx,
                key: pay.key,
                slot: shifted_slot,
                bytes: pay.bytes.clone(),
                tag: pay.tag,
            });
        }

        self.batch.nrows += 1;
    }
}

/// Counts occurrences of each `ShredState` (`[Absent, Null, Value, Overflow]`).
pub fn state_counts(state: &[ShredState]) -> [u32; 4] {
    let mut counts = [0u32; 4];
    for &s in state {
        counts[s as usize] += 1;
    }
    counts
}

/// Builds `nulls` (bit `i` set iff `state[i] != Value`) and `ovf` (bit `i` set iff
/// `state[i] == Overflow`) bitmaps (`state_bits_scalar` in `src/col/shred/kern.c`).
pub fn state_bits(state: &[ShredState], nulls: &mut [u64], ovf: &mut [u64]) {
    let nwords = state.len().div_ceil(64);
    nulls[..nwords].fill(0);
    ovf[..nwords].fill(0);
    for (i, &s) in state.iter().enumerate() {
        let w = i / 64;
        let b = i % 64;
        if s != ShredState::Value {
            nulls[w] |= 1u64 << b;
        }
        if s == ShredState::Overflow {
            ovf[w] |= 1u64 << b;
        }
    }
}

fn minmax_by<T: Copy + PartialOrd>(state: &[ShredState], val: &[T]) -> Option<(T, T)> {
    let mut acc: Option<(T, T)> = None;
    for (&s, &v) in state.iter().zip(val.iter()) {
        if s != ShredState::Value {
            continue;
        }
        acc = Some(match acc {
            None => (v, v),
            Some((lo, hi)) => (if v < lo { v } else { lo }, if v > hi { v } else { hi }),
        });
    }
    acc
}

/// Computes `(min, max)` over `val[i]` where `state[i] == ShredState::Value`.
pub fn minmax_i64(state: &[ShredState], val: &[i64]) -> Option<(i64, i64)> {
    minmax_by(state, val)
}

/// Computes `(min, max)` over `val[i]` where `state[i] == ShredState::Value`.
pub fn minmax_f64(state: &[ShredState], val: &[f64]) -> Option<(f64, f64)> {
    minmax_by(state, val)
}

/// Expands cumulative `end[0..pn]` offsets into parent ordinal array `parent[0..n]`.
pub fn expand_parents(end: &[u32]) -> Vec<u32> {
    let total = end.last().copied().unwrap_or(0) as usize;
    let mut parent = Vec::with_capacity(total);
    let mut prev = 0u32;
    for (p, &hi) in end.iter().enumerate() {
        let cnt = hi.saturating_sub(prev) as usize;
        parent.extend(core::iter::repeat_n(p as u32, cnt));
        prev = hi;
    }
    parent
}
