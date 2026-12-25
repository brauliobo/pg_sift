#![forbid(unsafe_code)]

//! External row sorting, spill/run merging, and key-cut (`COLK`) / superblock-cut
//! (`COLU`) unit streaming (`src/col/f1/order/*`).

use core::cmp::Ordering;
use std::collections::BinaryHeap;

use sift_col_api::{ColRow, ColSchema, ColStore, ColValue, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_f1_store::wire::{SiftBound, sift_block_sb, sift_key_block};
use sift_host::SiftError;

/// One key-cut sort column specification (`leaf_id` + `SIFT_KEY_*` flags).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SortKeySpec {
    pub leaf: usize,
    pub flags: u8,
}

impl SortKeySpec {
    #[inline]
    pub const fn asc(leaf: usize) -> Self {
        Self { leaf, flags: 0 }
    }

    #[inline]
    pub const fn desc(leaf: usize) -> Self {
        Self {
            leaf,
            flags: (SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST) as u8,
        }
    }

    #[inline]
    pub const fn is_desc(self) -> bool {
        (self.flags & (SIFT_KEY_DESC as u8)) != 0
    }

    #[inline]
    pub const fn is_nulls_first(self) -> bool {
        (self.flags & (SIFT_KEY_NULLS_FIRST as u8)) != 0
    }
}

/// Compares two rows by `specs` with TID tie-breaker for deterministic key-cut order.
pub fn cmp_rows_by_keys(
    a: &ColRow,
    b: &ColRow,
    schema: &ColSchema,
    specs: &[SortKeySpec],
) -> Ordering {
    for &sp in specs {
        let va = &a.vals[sp.leaf];
        let vb = &b.vals[sp.leaf];
        let ord = cmp_col_values(va, vb, schema.cols[sp.leaf].store, sp.flags);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.tid.cmp(&b.tid)
}

fn cmp_col_values(a: &ColValue, b: &ColValue, store: ColStore, flags: u8) -> Ordering {
    let nulls_first = (flags & (SIFT_KEY_NULLS_FIRST as u8)) != 0;
    let desc = (flags & (SIFT_KEY_DESC as u8)) != 0;
    match (a.is_null(), b.is_null()) {
        (true, true) => return Ordering::Equal,
        (true, false) => {
            return if nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        (false, true) => {
            return if nulls_first {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        (false, false) => {}
    }
    let base = match store {
        ColStore::Int | ColStore::F4 | ColStore::F8 => a.key_i64().cmp(&b.key_i64()),
        ColStore::Str | ColStore::Var => a.as_bytes().cmp(&b.as_bytes()),
    };
    if desc { base.reverse() } else { base }
}

/// Builds a 40-byte `SiftBound` from a row's key-cut columns (`src/col/f1/order/bound.c`).
pub fn row_to_bound(row: &ColRow, specs: &[SortKeySpec], include_tid: bool) -> SiftBound {
    let mut b = SiftBound::empty();
    for &sp in specs.iter().take(3) {
        let v = &row.vals[sp.leaf];
        if v.is_null() {
            let _ = b.push_key_null(u32::from(sp.flags));
        } else if let Some(k) = v.key_i64() {
            let _ = b.push_key_i64(k, u32::from(sp.flags));
        } else if let Some(s) = v.as_bytes() {
            let _ = b.push_key_i64(sift_col_api::str_prefix_key(s), u32::from(sp.flags));
        }
    }
    if include_tid {
        let _ = b.push_tid(row.tid);
    }
    b
}

/// Memory-bounded external row sorter with spill runs and k-way merge (`col/f1/order/sort.c`).
#[derive(Debug)]
pub struct ExternalRowSorter {
    schema: ColSchema,
    specs: Vec<SortKeySpec>,
    run_limit: usize,
    staging: Vec<ColRow>,
    runs: Vec<Vec<ColRow>>,
}

impl ExternalRowSorter {
    pub fn new(schema: ColSchema, specs: Vec<SortKeySpec>, run_limit: usize) -> Self {
        Self {
            schema,
            specs,
            run_limit: run_limit.max(16),
            staging: Vec::new(),
            runs: Vec::new(),
        }
    }

    pub fn push(&mut self, row: ColRow) {
        self.staging.push(row);
        if self.staging.len() >= self.run_limit {
            self.spill();
        }
    }

    pub fn spill_count(&self) -> usize {
        self.runs.len()
    }

    fn spill(&mut self) {
        if self.staging.is_empty() {
            return;
        }
        let mut run = core::mem::take(&mut self.staging);
        run.sort_by(|a, b| cmp_rows_by_keys(a, b, &self.schema, &self.specs));
        self.runs.push(run);
    }

    /// Performs k-way merge of all spilled runs and returns sorted rows.
    pub fn finish(mut self) -> Vec<ColRow> {
        self.spill();
        if self.runs.is_empty() {
            return Vec::new();
        }
        if self.runs.len() == 1 {
            return self.runs.pop().unwrap_or_default();
        }
        let total: usize = self.runs.iter().map(Vec::len).sum();
        let mut cursors: Vec<std::vec::IntoIter<ColRow>> =
            self.runs.into_iter().map(Vec::into_iter).collect();
        let mut heap: BinaryHeap<HeapItem<'_>> = BinaryHeap::with_capacity(cursors.len());
        for (run_idx, it) in cursors.iter_mut().enumerate() {
            if let Some(row) = it.next() {
                heap.push(HeapItem {
                    run_idx,
                    row,
                    schema: &self.schema,
                    specs: &self.specs,
                });
            }
        }
        let mut out = Vec::with_capacity(total);
        while let Some(top) = heap.pop() {
            let run_idx = top.run_idx;
            out.push(top.row);
            if let Some(next_row) = cursors[run_idx].next() {
                heap.push(HeapItem {
                    run_idx,
                    row: next_row,
                    schema: &self.schema,
                    specs: &self.specs,
                });
            }
        }
        out
    }
}

struct HeapItem<'a> {
    run_idx: usize,
    row: ColRow,
    schema: &'a ColSchema,
    specs: &'a [SortKeySpec],
}

impl PartialEq for HeapItem<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for HeapItem<'_> {}

impl PartialOrd for HeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap via reverse ordering.
        cmp_rows_by_keys(&other.row, &self.row, self.schema, self.specs)
    }
}

/// One cut unit ready for encoding into `COLU` or `COLK`.
#[derive(Clone, Debug)]
pub struct CutUnit {
    /// Superblock ID for `COLU`, or sequential unit index for `COLK`.
    pub unit_id: u32,
    pub keyed: bool,
    pub lo_bound: SiftBound,
    pub rows: Vec<ColRow>,
}

/// Cuts sorted rows into `COLK` (key-cut) or `COLU` (superblock-cut) units.
pub fn cut_rows_into_units(
    rows: Vec<ColRow>,
    specs: &[SortKeySpec],
    target_unit_rows: usize,
) -> Result<Vec<CutUnit>, SiftError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let unit_cap = target_unit_rows.max(1);
    if specs.is_empty() {
        // Superblock-cut (`COLU`): group by ascending superblock, sort by TID inside each SB.
        let mut by_sb: std::collections::BTreeMap<u32, Vec<ColRow>> =
            std::collections::BTreeMap::new();
        for r in rows {
            let sb = sift_block_sb(sift_key_block(r.tid));
            by_sb.entry(sb).or_default().push(r);
        }
        let mut units = Vec::with_capacity(by_sb.len());
        for (sb, mut urows) in by_sb {
            urows.sort_by_key(|r| r.tid);
            units.push(CutUnit {
                unit_id: sb,
                keyed: false,
                lo_bound: SiftBound::empty(),
                rows: urows,
            });
        }
        return Ok(units);
    }

    // Key-cut (`COLK`): slice sorted rows into units of `unit_cap` rows, then sort each unit's
    // rows by ascending TID as required by `COLK` wire encoding while preserving `lo_bound`.
    let mut units = Vec::new();
    let mut idx = 0u32;
    let mut iter = rows.into_iter().peekable();
    while iter.peek().is_some() {
        let mut chunk: Vec<ColRow> = Vec::with_capacity(unit_cap);
        for _ in 0..unit_cap {
            if let Some(r) = iter.next() {
                chunk.push(r);
            } else {
                break;
            }
        }
        let lo_bound = row_to_bound(&chunk[0], specs, false);
        chunk.sort_by_key(|r| r.tid);
        units.push(CutUnit {
            unit_id: idx,
            keyed: true,
            lo_bound,
            rows: chunk,
        });
        idx += 1;
    }
    Ok(units)
}
