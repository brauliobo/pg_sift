//! In-memory partition sorting (`PartSort`) and spillable external run merger
//! (`WinSpill`) for `SiftWindow` (`src/agg/win/partsort.c`, `src/agg/win/spill.c`).

use core::cmp::Ordering;

use sift_agg_group::GroupVal;
use sift_host::SiftError;
use sift_ht::{MemBufFile, MemSpillStore, SpillFile, SpillStore};

use crate::par::radix::{decode_group_row_record, encode_group_row_record};

/// Sort key specification for partition ordering (`ORDER BY` within a window partition).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WinSortKey {
    pub col_idx: usize,
    pub desc: bool,
    pub nulls_first: bool,
}

impl WinSortKey {
    pub const fn asc(col_idx: usize) -> Self {
        Self {
            col_idx,
            desc: false,
            nulls_first: false,
        }
    }

    pub const fn desc(col_idx: usize) -> Self {
        Self {
            col_idx,
            desc: true,
            nulls_first: true,
        }
    }
}

/// Compares two row slices according to `keys`.
pub fn cmp_row_by_keys(a: &[GroupVal], b: &[GroupVal], keys: &[WinSortKey]) -> Ordering {
    for k in keys {
        let av = a.get(k.col_idx).unwrap_or(&GroupVal::Null);
        let bv = b.get(k.col_idx).unwrap_or(&GroupVal::Null);
        let ord = crate::step::cmp_nullable_order(
            av.is_null(),
            bv.is_null(),
            k.nulls_first,
            k.desc,
            || av.cmp_non_null(bv),
        );
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Checks whether two rows share the exact same key columns (with SQL `NULL == NULL` for
/// window partitions and peer groups).
pub fn rows_same_keys(a: &[GroupVal], b: &[GroupVal], cols: &[usize]) -> bool {
    for &c in cols {
        let av = a.get(c).unwrap_or(&GroupVal::Null);
        let bv = b.get(c).unwrap_or(&GroupVal::Null);
        if av != bv {
            return false;
        }
    }
    true
}

/// Memory-bounded partition sorter with automatic external run spilling (`MemSpillStore`).
#[derive(Debug)]
pub struct PartSort {
    keys: Vec<WinSortKey>,
    budget_bytes: usize,
    mem_bytes: usize,
    in_mem: Vec<(u64, Vec<GroupVal>)>,
    runs: Vec<MemBufFile>,
    store: MemSpillStore,
    pub spilled_runs: u32,
    pub spilled_rows: u64,
    pub spill_bytes: u64,
}

impl PartSort {
    pub fn new(keys: Vec<WinSortKey>, budget_bytes: usize) -> Self {
        Self {
            keys,
            budget_bytes: budget_bytes.max(4096),
            mem_bytes: 0,
            in_mem: Vec::new(),
            runs: Vec::new(),
            store: MemSpillStore::new(),
            spilled_runs: 0,
            spilled_rows: 0,
            spill_bytes: 0,
        }
    }

    /// Pushes one row `(seq_no, cols)` into the partition sorter, spilling a sorted run
    /// to a temporary [`MemBufFile`] when resident bytes exceed `budget_bytes`.
    pub fn push(&mut self, seq: u64, row: Vec<GroupVal>) -> Result<(), SiftError> {
        let est = 48usize.saturating_add(row.len().saturating_mul(24));
        if self.mem_bytes.saturating_add(est) > self.budget_bytes && !self.in_mem.is_empty() {
            self.flush_run()?;
        }
        self.mem_bytes = self.mem_bytes.saturating_add(est);
        self.in_mem.push((seq, row));
        Ok(())
    }

    fn flush_run(&mut self) -> Result<(), SiftError> {
        let keys = &self.keys;
        self.in_mem
            .sort_by(|(sa, a), (sb, b)| cmp_row_by_keys(a, b, keys).then_with(|| sa.cmp(sb)));
        let mut f = self.store.create_temp()?;
        for (seq, row) in self.in_mem.drain(..) {
            let gr = sift_agg_group::GroupRow {
                keys: vec![GroupVal::I64(seq as i64)],
                aggs: row,
                set_idx: 0,
            };
            let wire = encode_group_row_record(&gr);
            let plen = wire.payload.len() as u32;
            f.write_all(&plen.to_le_bytes())?;
            f.write_all(&wire.payload)?;
            self.spill_bytes = self
                .spill_bytes
                .saturating_add(4u64.saturating_add(u64::from(plen)));
            self.spilled_rows += 1;
        }
        self.mem_bytes = 0;
        self.runs.push(f);
        self.spilled_runs += 1;
        Ok(())
    }

    /// Finishes sorting and returns all rows in exact `(keys, seq)` order, performing
    /// k-way merge if any runs spilled.
    pub fn finish(&mut self) -> Result<Vec<Vec<GroupVal>>, SiftError> {
        let keys = &self.keys;
        if self.runs.is_empty() {
            self.in_mem
                .sort_by(|(sa, a), (sb, b)| cmp_row_by_keys(a, b, keys).then_with(|| sa.cmp(sb)));
            self.mem_bytes = 0;
            return Ok(self.in_mem.drain(..).map(|(_, r)| r).collect());
        }

        if !self.in_mem.is_empty() {
            self.flush_run()?;
        }

        let mut streams: Vec<Vec<(u64, Vec<GroupVal>)>> = Vec::with_capacity(self.runs.len());
        for mut f in self.runs.drain(..) {
            f.seek(0)?;
            let mut run = Vec::new();
            let mut len_buf = [0u8; 4];
            while f.read_maybe_eof(&mut len_buf)? > 0 {
                let plen = u32::from_le_bytes(len_buf) as usize;
                let mut payload = vec![0u8; plen];
                f.read_exact(&mut payload)?;
                let wire = crate::par::radix::ParWireRecord {
                    hdr: crate::par::dsm::ParRecHdr::default(),
                    payload,
                };
                let gr = decode_group_row_record(&wire)?;
                let seq = gr.keys.first().and_then(GroupVal::as_i64).unwrap_or(0) as u64;
                run.push((seq, gr.aggs));
            }
            streams.push(run);
        }

        // K-way merge across sorted runs.
        let mut cursors = vec![0usize; streams.len()];
        let total: usize = streams.iter().map(Vec::len).sum();
        let mut out = Vec::with_capacity(total);
        loop {
            let mut best_stream: Option<usize> = None;
            for (s_idx, run) in streams.iter().enumerate() {
                let pos = cursors[s_idx];
                if pos >= run.len() {
                    continue;
                }
                let better = match best_stream {
                    None => true,
                    Some(bi) => {
                        let (sa, a) = &run[pos];
                        let (sb, b) = &streams[bi][cursors[bi]];
                        cmp_row_by_keys(a, b, &self.keys).then_with(|| sa.cmp(sb)) == Ordering::Less
                    }
                };
                if better {
                    best_stream = Some(s_idx);
                }
            }
            let Some(chosen) = best_stream else {
                break;
            };
            let pos = cursors[chosen];
            cursors[chosen] = pos + 1;
            out.push(streams[chosen][pos].1.clone());
        }
        Ok(out)
    }
}
