//! Transaction-local write stage (`src/col/f2/l0/stage*.{h,c}`):
//!
//! Accumulates columnar inserts (`RowBuf`) routed per partition by `KeyBound`, tracks
//! staged deletes (including UPDATE pairs and speculative aborts), handles subtransaction
//! rollback/commit cleanly in memory without touching disk, and flushes either into L0
//! slab batches (`< SIFT_L0_MICRO_MIN`) or sorted `GRN2` granules/parts (`>= SIFT_L0_MICRO_MIN`).

use std::collections::HashMap;

use sift_granule::{CompressTier, GRANULE_ROWS, GranuleDesc};
use sift_host::{Host, SiftError};

use crate::batch_codec::encode_batches;
use crate::l0_wire::SIFT_L0_MICRO_MIN;
use crate::pend_del::PendDelRec;
use crate::rowbuf::{Cell, PartSpec, RowBuf};
use crate::wire::{
    FROZEN_XID, INVALID_SUBXID, KeyBound, MvccSnapshot, SIFT_L0_BOUNDS_HAS_KEYS,
    SIFT_L0_BOUNDS_VALID, SiftL0Bounds, XidOracle,
};

/// Who staged a row or delete (`SiftStageBy`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StageBy {
    pub xid: u32,
    pub cid: u32,
    pub subxid: u32,
}

impl StageBy {
    pub const fn new(xid: u32, cid: u32, subxid: u32) -> Self {
        Self { xid, cid, subxid }
    }
}

/// A staged delete or UPDATE replacement (`SiftStageDel`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StageDel {
    pub key: KeyBound,
    pub tid: u64,
    pub succ_tid: u64,
    pub xmax: u32,
    pub cmax: u32,
    pub subxid: u32,
    pub is_update: bool,
}

/// Partition routing descriptor used by `TxnStage`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StagePartitionRange {
    pub part_id: u32,
    pub key_lo: KeyBound,
    pub key_hi: KeyBound,
}

/// Staged columnar rows for one partition (`SiftStagePart`).
#[derive(Clone, Debug)]
pub struct StagePart {
    pub part_id: u32,
    pub key_lo: KeyBound,
    pub key_hi: KeyBound,
    pub rb: RowBuf,
    pub tid_min: u64,
    pub tid_max: u64,
    pub l0_bounds: SiftL0Bounds,
}

/// Output produced when flushing one staged partition.
#[derive(Clone, Debug)]
pub enum StagedFlushUnit {
    /// Small write (`< SIFT_L0_MICRO_MIN`): pre-encoded L0 batch records for the slab chain.
    SlabBatches {
        part_id: u32,
        key_lo: KeyBound,
        key_hi: KeyBound,
        nrows: usize,
        bounds: SiftL0Bounds,
        batches: Vec<Vec<u8>>,
    },
    /// Larger write (`>= SIFT_L0_MICRO_MIN`): sorted `GRN2` granules ready for L0/L1 part emission.
    PartGranules {
        part_id: u32,
        key_lo: KeyBound,
        key_hi: KeyBound,
        nrows: usize,
        tid_min: u64,
        tid_max: u64,
        granules: Vec<(Vec<u8>, GranuleDesc)>,
    },
}

/// Transaction-local write stage (`SiftTxnStage`).
#[derive(Clone, Debug)]
pub struct TxnStage {
    pub spec: PartSpec,
    routes: Vec<StagePartitionRange>,
    parts: Vec<StagePart>,
    part_index: HashMap<u32, usize>,
    tid_index: HashMap<u64, (usize, usize)>,
    dels: Vec<StageDel>,
    del_index: HashMap<u64, usize>,
    pub mem_budget: u64,
}

/// Output of flushing a `TxnStage`: flushed insert units and per-partition pending deletes.
pub type StageFlushResult = (Vec<StagedFlushUnit>, HashMap<u32, Vec<PendDelRec>>);

impl TxnStage {
    pub fn new(spec: PartSpec, routes: Vec<StagePartitionRange>, mem_budget: u64) -> Self {
        Self {
            spec,
            routes,
            parts: Vec::new(),
            part_index: HashMap::new(),
            tid_index: HashMap::new(),
            dels: Vec::new(),
            del_index: HashMap::new(),
            mem_budget,
        }
    }

    pub fn total_rows(&self) -> usize {
        self.parts.iter().map(|p| p.rb.len()).sum()
    }

    pub fn mem_bytes(&self) -> u64 {
        let row_mem: u64 = self.parts.iter().map(|p| p.rb.mem_bytes).sum();
        row_mem + (self.dels.len() as u64) * 72
    }

    pub fn over_budget(&self) -> bool {
        self.mem_budget > 0 && self.mem_bytes() >= self.mem_budget
    }

    pub fn has_pending(&self) -> bool {
        self.total_rows() > 0 || !self.dels.is_empty()
    }

    fn route_key(&self, key: &KeyBound) -> StagePartitionRange {
        for r in &self.routes {
            if key.in_range(&r.key_lo, &r.key_hi) {
                return *r;
            }
        }
        self.routes.first().copied().unwrap_or(StagePartitionRange {
            part_id: 0,
            key_lo: KeyBound::ZERO,
            key_hi: KeyBound::ZERO,
        })
    }

    /// Stages one inserted row, routing it by `key` (`sift_stage_add`).
    pub fn add_row(
        &mut self,
        tid: u64,
        by: StageBy,
        cells: &[Cell],
        elem: Option<&[&[Cell]]>,
    ) -> Result<(), SiftError> {
        let key = self.spec.row_key(cells, tid);
        let route = self.route_key(&key);
        let p_idx = match self.part_index.get(&route.part_id) {
            Some(&idx) => idx,
            None => {
                let idx = self.parts.len();
                self.parts.push(StagePart {
                    part_id: route.part_id,
                    key_lo: route.key_lo,
                    key_hi: route.key_hi,
                    rb: RowBuf::new(&self.spec),
                    tid_min: u64::MAX,
                    tid_max: 0,
                    l0_bounds: SiftL0Bounds::empty_known(self.spec.key_sig),
                });
                self.part_index.insert(route.part_id, idx);
                idx
            }
        };
        let sp = &mut self.parts[p_idx];
        let row_idx = sp.rb.len();
        sp.rb
            .add_row(tid, by.xid, by.cid, by.subxid, key, cells, elem)?;
        sp.tid_min = sp.tid_min.min(tid);
        sp.tid_max = sp.tid_max.max(tid);

        // Widen L0 bounds for the staged partition.
        let mut rb_b = SiftL0Bounds::empty_known(self.spec.key_sig);
        rb_b.flags = SIFT_L0_BOUNDS_VALID | SIFT_L0_BOUNDS_HAS_KEYS;
        rb_b.key_lo = key;
        rb_b.key_hi = key;
        for (slot, tc) in self.spec.time_cols.iter().enumerate() {
            if let Some(c) = tc
                && let Some(cell) = cells.get(*c)
                && !cell.isnull
            {
                rb_b.time_mask |= 1u16 << slot;
                rb_b.time_min[slot] = cell.i;
                rb_b.time_max[slot] = cell.i;
            }
        }
        sp.l0_bounds.widen(&rb_b);
        self.tid_index.insert(tid, (p_idx, row_idx));
        Ok(())
    }

    /// Cancels a staged insert still in memory (`sift_stage_cancel_insert`).
    pub fn cancel_insert(&mut self, tid: u64) -> Result<bool, SiftError> {
        let Some(&(p_idx, row_idx)) = self.tid_index.get(&tid) else {
            return Ok(false);
        };
        let sp = &mut self.parts[p_idx];
        if sp.rb.drops_move_last() {
            let last_row = sp.rb.len() - 1;
            let moved_tid = sp.rb.tid[last_row];
            sp.rb.drop_at(row_idx)?;
            self.tid_index.remove(&tid);
            if row_idx < sp.rb.len() {
                self.tid_index.insert(moved_tid, (p_idx, row_idx));
            }
        } else {
            sp.rb.drop_if(|rb, r| rb.tid[r] == tid);
            self.rebuild_tid_index();
        }
        Ok(true)
    }

    /// Stages a plain delete (`sift_stage_delete`).
    pub fn delete(&mut self, key: KeyBound, tid: u64, by: StageBy) {
        let idx = self.dels.len();
        self.dels.push(StageDel {
            key,
            tid,
            succ_tid: 0,
            xmax: by.xid,
            cmax: by.cid,
            subxid: by.subxid,
            is_update: false,
        });
        self.del_index.insert(tid, idx);
    }

    /// Stages an UPDATE delete carrying successor TID (`sift_stage_delete_update`).
    pub fn delete_update(&mut self, key: KeyBound, old_tid: u64, new_tid: u64, by: StageBy) {
        let idx = self.dels.len();
        self.dels.push(StageDel {
            key,
            tid: old_tid,
            succ_tid: new_tid,
            xmax: by.xid,
            cmax: by.cid,
            subxid: by.subxid,
            is_update: true,
        });
        self.del_index.insert(old_tid, idx);
    }

    /// Stages a speculative-insert abort (`xmax = FrozenTransactionId`).
    pub fn delete_spec_abort(&mut self, key: KeyBound, tid: u64) {
        self.delete(key, tid, StageBy::new(FROZEN_XID, 0, INVALID_SUBXID));
    }

    pub fn find_insert(&self, tid: u64) -> Option<(u32, u32)> {
        let &(p_idx, row_idx) = self.tid_index.get(&tid)?;
        let sp = &self.parts[p_idx];
        Some((sp.rb.xmin[row_idx], sp.rb.cmin[row_idx]))
    }

    pub fn find_delete(&self, tid: u64) -> Option<StageDel> {
        self.del_index.get(&tid).map(|&idx| self.dels[idx])
    }

    /// Aborts subtransaction `sub`, dropping its staged rows and deletes purely in memory.
    pub fn sub_abort(&mut self, sub: u32) -> (usize, usize) {
        let mut dropped_rows = 0usize;
        for sp in &mut self.parts {
            dropped_rows += sp.rb.drop_sub(sub, INVALID_SUBXID);
        }
        let before_dels = self.dels.len();
        self.dels.retain(|d| d.subxid != sub);
        let dropped_dels = before_dels - self.dels.len();
        if dropped_rows > 0 {
            self.rebuild_tid_index();
        }
        if dropped_dels > 0 {
            self.rebuild_del_index();
        }
        (dropped_rows, dropped_dels)
    }

    /// Commits subtransaction `sub` into `parent`, reassigning `subxid`.
    pub fn sub_commit(&mut self, sub: u32, parent: u32) {
        for sp in &mut self.parts {
            sp.rb.drop_sub(sub, parent);
        }
        for d in &mut self.dels {
            if d.subxid == sub {
                d.subxid = parent;
            }
        }
    }

    /// Returns sorted staged dead TIDs visible to `snap` (`sift_stage_dead`).
    pub fn stage_dead<O: XidOracle + ?Sized>(&self, snap: &MvccSnapshot, oracle: &O) -> Vec<u64> {
        let mut out = Vec::new();
        for d in &self.dels {
            if snap.sees_xid(d.xmax, d.cmax, oracle) {
                out.push(d.tid);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Flushes all staged inserts and deletes, converting each partition into either
    /// compact L0 slab batches (`< SIFT_L0_MICRO_MIN`) or sorted `GRN2` part granules
    /// (`>= SIFT_L0_MICRO_MIN`), and draining pending-delete records per partition.
    pub fn flush<H: Host>(
        &mut self,
        tier: CompressTier,
        host: &H,
    ) -> Result<StageFlushResult, SiftError> {
        // Cancel any row both inserted and deleted in this same uncommitted stage.
        let mut self_canceled = Vec::new();
        for d in &self.dels {
            if self.tid_index.contains_key(&d.tid) {
                self_canceled.push(d.tid);
            }
        }
        for tid in &self_canceled {
            let _ = self.cancel_insert(*tid)?;
        }
        if !self_canceled.is_empty() {
            self.dels.retain(|d| !self_canceled.contains(&d.tid));
        }

        let mut units = Vec::new();
        for mut sp in self.parts.drain(..) {
            if sp.rb.is_empty() {
                continue;
            }
            let nrows = sp.rb.len();
            if nrows < SIFT_L0_MICRO_MIN {
                let batches = encode_batches(&sp.rb, &self.spec, host)?;
                units.push(StagedFlushUnit::SlabBatches {
                    part_id: sp.part_id,
                    key_lo: sp.key_lo,
                    key_hi: sp.key_hi,
                    nrows,
                    bounds: sp.l0_bounds,
                    batches,
                });
            } else {
                sp.rb.sort(&self.spec);
                let mut granules = Vec::new();
                let mut r0 = 0usize;
                while r0 < nrows {
                    let r1 = (r0 + GRANULE_ROWS).min(nrows);
                    let (bytes, desc) =
                        sp.rb.encode_granule_slice(&self.spec, r0, r1, tier, host)?;
                    granules.push((bytes, desc));
                    r0 = r1;
                }
                units.push(StagedFlushUnit::PartGranules {
                    part_id: sp.part_id,
                    key_lo: sp.key_lo,
                    key_hi: sp.key_hi,
                    nrows,
                    tid_min: sp.tid_min,
                    tid_max: sp.tid_max,
                    granules,
                });
            }
        }

        let mut pd_by_part: HashMap<u32, Vec<PendDelRec>> = HashMap::new();
        let drained_dels: Vec<StageDel> = self.dels.drain(..).collect();
        for d in drained_dels {
            let route = self.route_key(&d.key);
            let list = pd_by_part.entry(route.part_id).or_default();
            if d.is_update {
                let pair = PendDelRec::update_pair(d.tid, d.succ_tid, d.xmax, d.cmax);
                list.extend_from_slice(&pair);
            } else {
                list.push(PendDelRec::plain(d.tid, d.xmax, d.cmax));
            }
        }

        self.part_index.clear();
        self.tid_index.clear();
        self.del_index.clear();
        Ok((units, pd_by_part))
    }

    fn rebuild_tid_index(&mut self) {
        self.tid_index.clear();
        for (p_idx, sp) in self.parts.iter().enumerate() {
            for (r, &tid) in sp.rb.tid.iter().enumerate() {
                self.tid_index.insert(tid, (p_idx, r));
            }
        }
    }

    fn rebuild_del_index(&mut self) {
        self.del_index.clear();
        for (idx, d) in self.dels.iter().enumerate() {
            self.del_index.insert(d.tid, idx);
        }
    }
}
