//! Parallel DSM coordinator & worker state machines for all 4 strategies
//! (`TwoStage`, `RadixGrouped`, `RadixUngroupedDist`, `Rows`), parallel star-lookup
//! publishing (`ParStarPub`), and parallel window partitioning (`ParWinPartitioner`).
//!
//! Mirrors `src/agg/par/{twostage,radix,dist,rows,run,star,win}.c`.

use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use sift_agg_group::{AggCallSpec, AggGroup, AggKind, GroupRow, GroupSpec, GroupVal};
use sift_host::{Host, SiftError, check_interrupts};
use sift_shm::{Morsel, MorselQueue};
use sift_vec::{ColVec, VecTag};

use crate::dim_cache::StarDimTable;
use crate::par::dsm::{ParDsmHdr, ParShape, ParSync, ParWorkerStats, two_stage_cap};
use crate::par::radix::{
    RadixExchange, decode_dist_int_record, decode_group_row_record, encode_dist_int_record,
    encode_group_row_record,
};
use crate::step::TupleBatch;
use crate::topn::tourn::{SiftTournSpec, SiftTournament, TopNWinRow};

/// Read-only published star-join dimension tables shared across all parallel workers
/// (`src/agg/par/star.c`, `sift_agg_star_flat_write`).
#[derive(Clone, Debug, Default)]
pub struct ParStarPub {
    dims: Arc<Vec<StarDimTable>>,
}

impl ParStarPub {
    pub fn publish(dims: Vec<StarDimTable>) -> Self {
        Self {
            dims: Arc::new(dims),
        }
    }

    #[inline]
    pub fn dims(&self) -> &[StarDimTable] {
        &self.dims
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.dims.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.dims.is_empty()
    }
}

/// Parallel window partition scheduler (`src/agg/par/win.c`): assigns disjoint
/// partition-key hash ranges across workers so each worker sorts & evaluates whole
/// partitions independently with zero cross-worker partition splits.
#[derive(Debug)]
pub struct ParWinPartitioner {
    nparts: usize,
    buckets: Vec<Mutex<Vec<Vec<GroupVal>>>>,
    next_claim: core::sync::atomic::AtomicUsize,
}

impl ParWinPartitioner {
    pub fn new(nparts: usize) -> Self {
        let n = nparts.next_power_of_two().clamp(1, 256);
        let buckets = (0..n).map(|_| Mutex::new(Vec::new())).collect();
        Self {
            nparts: n,
            buckets,
            next_claim: core::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Routes one input row to its deterministic window-partition bucket by `part_key_cols`.
    pub fn scatter_row(
        &self,
        row: Vec<GroupVal>,
        part_key_cols: &[usize],
    ) -> Result<(), SiftError> {
        let mut kbuf = Vec::with_capacity(24);
        for &c in part_key_cols {
            let v = row.get(c).unwrap_or(&GroupVal::Null);
            crate::dim_cache::encode_single_val(v, &mut kbuf);
        }
        let h = sift_ht::hash_bytes(&kbuf);
        let b = (h as usize) & (self.nparts - 1);
        let mut g = self.buckets[b].lock().map_err(|_| SiftError::Invariant {
            msg: "ParWinPartitioner bucket poisoned".to_owned(),
        })?;
        g.push(row);
        Ok(())
    }

    /// Atomically claims and drains the next window partition bucket.
    pub fn claim_bucket(&self) -> Result<Option<Vec<Vec<GroupVal>>>, SiftError> {
        let idx = self.next_claim.fetch_add(1, Ordering::AcqRel);
        if idx >= self.nparts {
            return Ok(None);
        }
        let mut g = self.buckets[idx].lock().map_err(|_| SiftError::Invariant {
            msg: "ParWinPartitioner bucket poisoned".to_owned(),
        })?;
        Ok(Some(core::mem::take(&mut *g)))
    }
}

/// Shared parallel coordinator combining [`ParDsmHdr`], [`MorselQueue`],
/// [`RadixExchange`], per-worker [`ParWorkerStats`], and shared distinct/rows accumulators.
#[derive(Debug)]
pub struct ParCoordinator {
    pub hdr: ParDsmHdr,
    pub queue: MorselQueue,
    pub exchange: RadixExchange,
    pub stats: Vec<Mutex<ParWorkerStats>>,
    pub star_pub: Mutex<Option<ParStarPub>>,
    pub dist_counts: Vec<AtomicU64>,
    pub dist_sums: Vec<AtomicI64>,
    pub rows_winners: Mutex<Vec<SiftTournament>>,
}

impl ParCoordinator {
    pub fn new(shape: ParShape, granules: &[u32]) -> Result<Self, SiftError> {
        let participants = shape.nworkers.max(1) as u32;
        let queue =
            MorselQueue::new(granules, participants).map_err(|msg| SiftError::InvalidParam {
                msg: msg.to_owned(),
            })?;
        let hdr = ParDsmHdr::new(&shape);
        let part_budget =
            (shape.mem_budget as usize / (shape.radix_nparts.max(1) as usize)).max(8 * 1024);
        let exchange = RadixExchange::new(shape.radix_nparts, part_budget);
        let stats = (0..shape.nworkers.max(1))
            .map(|_| Mutex::new(ParWorkerStats::default()))
            .collect();
        let ndist = shape.n_dist.max(1) as usize;
        let dist_counts = (0..ndist).map(|_| AtomicU64::new(0)).collect();
        let dist_sums = (0..ndist).map(|_| AtomicI64::new(0)).collect();
        Ok(Self {
            hdr,
            queue,
            exchange,
            stats,
            star_pub: Mutex::new(None),
            dist_counts,
            dist_sums,
            rows_winners: Mutex::new(Vec::new()),
        })
    }

    /// Publishes star-join dimension tables into the coordinator before workers begin scanning.
    pub fn publish_star(&self, star: ParStarPub) -> Result<(), SiftError> {
        let mut g = self.star_pub.lock().map_err(|_| SiftError::Invariant {
            msg: "star_pub mutex poisoned".to_owned(),
        })?;
        *g = Some(star);
        Ok(())
    }

    pub fn star(&self) -> Option<ParStarPub> {
        self.star_pub.lock().ok().and_then(|g| g.clone())
    }

    fn record_stats(&self, pid: u32, st: ParWorkerStats) {
        if let Some(slot) = self.stats.get(pid as usize)
            && let Ok(mut g) = slot.lock()
        {
            *g = st;
        }
    }

    /// Sums per-worker telemetry across all participants for `EXPLAIN (ANALYZE)`.
    pub fn aggregate_stats(&self) -> ParWorkerStats {
        let mut sum = ParWorkerStats::default();
        for slot in &self.stats {
            if let Ok(g) = slot.lock() {
                sum.morsels_stolen = sum.morsels_stolen.saturating_add(g.morsels_stolen);
                sum.parts_scanned = sum.parts_scanned.saturating_add(g.parts_scanned);
                sum.grans_scanned = sum.grans_scanned.saturating_add(g.grans_scanned);
                sum.rows_scanned = sum.rows_scanned.saturating_add(g.rows_scanned);
                sum.groups_emitted = sum.groups_emitted.saturating_add(g.groups_emitted);
                sum.radix_parts_claimed = sum
                    .radix_parts_claimed
                    .saturating_add(g.radix_parts_claimed);
                sum.radix_parts_spilled = sum
                    .radix_parts_spilled
                    .saturating_add(g.radix_parts_spilled);
                sum.spill_bytes = sum.spill_bytes.saturating_add(g.spill_bytes);
                sum.peak_mem_bytes = sum.peak_mem_bytes.max(g.peak_mem_bytes);
                sum.workers = sum.workers.saturating_add(g.workers);
            }
        }
        sum
    }

    /// Runs one worker for `TwoStage` (with automatic dynamic escalation to `RadixGrouped`
    /// if local groups exceed `two_stage_cap` or `force_escalate_cap`).
    pub fn run_two_stage_worker<H, S, F>(
        &self,
        host: &H,
        sync: &S,
        spec: &GroupSpec,
        escalate_cap: Option<usize>,
        fetch_morsel: F,
    ) -> Result<Vec<GroupRow>, SiftError>
    where
        H: Host,
        S: ParSync,
        F: FnMut(Morsel) -> Result<Vec<TupleBatch>, SiftError>,
    {
        let cap = escalate_cap
            .unwrap_or_else(|| two_stage_cap(u32::from(self.hdr.nworkers_planned).max(1)) as usize);
        let (pid, mut st, local_rows) =
            self.run_local_group_morsels(host, sync, spec, fetch_morsel)?;
        if local_rows.len() > cap {
            self.hdr.mark_escalated();
        }

        // Phase 0 barrier: decide whether we stayed TwoStage or escalated to RadixGrouped.
        sync.barrier_wait(0)?;

        if self.hdr.is_escalated() {
            for r in &local_rows {
                self.exchange.put(encode_group_row_record(r))?;
            }
            sync.barrier_wait(1)?;
            let out = self.drain_and_merge_radix_partitions(spec, &mut st)?;
            self.record_stats(pid, st);
            return Ok(out);
        }

        let is_keeper = self.hdr.try_claim_keeper(pid);
        if !is_keeper {
            for r in &local_rows {
                self.exchange.put(encode_group_row_record(r))?;
            }
        }

        // Phase 1 barrier: all non-keepers have exported into the exchange.
        sync.barrier_wait(1)?;

        let mut out = Vec::new();
        if is_keeper {
            let mut merged = HashMap::<Vec<u8>, GroupRow>::new();
            for r in local_rows {
                merge_partial_row(&mut merged, r, &spec.aggs)?;
            }
            while let Some(p) = self.exchange.claim_partition() {
                st.radix_parts_claimed += 1;
                let (recs, spilled) = self.exchange.drain_partition(p)?;
                if spilled {
                    st.radix_parts_spilled += 1;
                }
                for rec in recs {
                    let row = decode_group_row_record(&rec)?;
                    merge_partial_row(&mut merged, row, &spec.aggs)?;
                }
            }
            out = finalize_merged_rows(merged, spec);
            st.groups_emitted = out.len() as u64;
        }
        self.record_stats(pid, st);
        Ok(out)
    }

    fn run_local_group_morsels<H, S, F>(
        &self,
        host: &H,
        sync: &S,
        spec: &GroupSpec,
        mut fetch_morsel: F,
    ) -> Result<(u32, ParWorkerStats, Vec<GroupRow>), SiftError>
    where
        H: Host,
        S: ParSync,
        F: FnMut(Morsel) -> Result<Vec<TupleBatch>, SiftError>,
    {
        let pid = self.hdr.claim_pid();
        let mut st = ParWorkerStats {
            workers: u64::from(pid > 0),
            ..ParWorkerStats::default()
        };
        let mut local_spec = spec.clone();
        local_spec.order_by.clear();
        local_spec.topk = None;
        let mut local = AggGroup::new(local_spec)?;

        while let Some(m) = self.queue.claim(pid) {
            if check_interrupts(host).is_err() || self.hdr.is_aborted() {
                self.hdr.mark_aborted();
                sync.barrier_detach();
                return Err(SiftError::Canceled);
            }
            if m.stolen {
                st.morsels_stolen += 1;
            }
            st.grans_scanned += u64::from(m.n);
            let batches = fetch_morsel(m)?;
            for b in &batches {
                st.rows_scanned += u64::from(b.n_active());
                b.with_scan_batch(|sb| local.update(host, sb, par_no_elided))?;
            }
        }

        let rows = local.finalize(host)?;
        Ok((pid, st, rows))
    }

    /// Runs one worker for `RadixGrouped`: scatters local partial groups into radix
    /// partitions, synchronizes at Barrier Phase 0, then atomically claims whole
    /// partitions, merges, and emits disjoint groups directly (zero duplicates).
    pub fn run_radix_grouped_worker<H, S, F>(
        &self,
        host: &H,
        sync: &S,
        spec: &GroupSpec,
        fetch_morsel: F,
    ) -> Result<Vec<GroupRow>, SiftError>
    where
        H: Host,
        S: ParSync,
        F: FnMut(Morsel) -> Result<Vec<TupleBatch>, SiftError>,
    {
        let (pid, mut st, partial_rows) =
            self.run_local_group_morsels(host, sync, spec, fetch_morsel)?;
        for r in &partial_rows {
            self.exchange.put(encode_group_row_record(r))?;
        }
        self.hdr
            .ring
            .total_recs
            .store(self.exchange.total_recs(), Ordering::Relaxed);
        self.hdr
            .ring
            .total_bytes
            .store(self.exchange.total_bytes(), Ordering::Relaxed);

        sync.barrier_wait(0)?;
        let out = self.drain_and_merge_radix_partitions(spec, &mut st)?;
        self.record_stats(pid, st);
        Ok(out)
    }

    /// Runs one worker for `RadixUngroupedDist`: scatters integer distinct values by
    /// value hash into partitions, deduplicates per partition, adds exact counts/sums
    /// to shared atomics, and after Barrier Phase 2 one elected worker emits the row.
    pub fn run_radix_ungrouped_dist_worker<H, S, F>(
        &self,
        host: &H,
        sync: &S,
        dist_col: usize,
        mut fetch_morsel: F,
    ) -> Result<Option<(u64, i64)>, SiftError>
    where
        H: Host,
        S: ParSync,
        F: FnMut(Morsel) -> Result<Vec<TupleBatch>, SiftError>,
    {
        let pid = self.hdr.claim_pid();
        let mut st = ParWorkerStats {
            workers: u64::from(pid > 0),
            ..ParWorkerStats::default()
        };

        let mut local_seen = HashSet::<i64>::new();
        while let Some(m) = self.queue.claim(pid) {
            if check_interrupts(host).is_err() || self.hdr.is_aborted() {
                self.hdr.mark_aborted();
                sync.barrier_detach();
                return Err(SiftError::Canceled);
            }
            st.grans_scanned += u64::from(m.n);
            let batches = fetch_morsel(m)?;
            for b in &batches {
                st.rows_scanned += u64::from(b.n_active());
                for r in b.sel.iter() {
                    if let Some(v) = b.value_at(dist_col, usize::from(r)).as_i64() {
                        local_seen.insert(v);
                    }
                }
            }
        }

        for v in local_seen {
            self.exchange.put(encode_dist_int_record(0, v))?;
        }
        sync.barrier_wait(0)?;

        while let Some(p) = self.exchange.claim_partition() {
            st.radix_parts_claimed += 1;
            let (recs, spilled) = self.exchange.drain_partition(p)?;
            if spilled {
                st.radix_parts_spilled += 1;
            }
            let mut dedup = HashSet::<i64>::with_capacity(recs.len());
            for rec in recs {
                let (_slot, v) = decode_dist_int_record(&rec)?;
                dedup.insert(v);
            }
            let cnt = dedup.len() as u64;
            let sum: i64 = dedup.into_iter().fold(0i64, i64::wrapping_add);
            self.dist_counts[0].fetch_add(cnt, Ordering::AcqRel);
            self.dist_sums[0].fetch_add(sum, Ordering::AcqRel);
        }

        sync.barrier_wait(2)?;
        let out = if self.hdr.try_claim_final_emitter(pid) {
            st.groups_emitted = 1;
            Some((
                self.dist_counts[0].load(Ordering::Acquire),
                self.dist_sums[0].load(Ordering::Acquire),
            ))
        } else {
            None
        };
        self.record_stats(pid, st);
        Ok(out)
    }

    /// Runs one worker for `Rows`: parallel morsel scan feeding per-worker bounded
    /// [`SiftTournament`] winners sharing monotonic `MorselQueue::theta_raise`, merged
    /// at the elected leader after Barrier Phase 1.
    pub fn run_rows_topn_worker<H, S, F>(
        &self,
        host: &H,
        sync: &S,
        tourn_spec: SiftTournSpec,
        mut fetch_morsel_rows: F,
    ) -> Result<Option<Vec<TopNWinRow>>, SiftError>
    where
        H: Host,
        S: ParSync,
        F: FnMut(Morsel) -> Result<Vec<TopNWinRow>, SiftError>,
    {
        let pid = self.hdr.claim_pid();
        let mut st = ParWorkerStats {
            workers: u64::from(pid > 0),
            ..ParWorkerStats::default()
        };
        let mut local_tourn = SiftTournament::new(tourn_spec);

        while let Some(m) = self.queue.claim(pid) {
            if check_interrupts(host).is_err() || self.hdr.is_aborted() {
                self.hdr.mark_aborted();
                sync.barrier_detach();
                return Err(SiftError::Canceled);
            }
            if m.stolen {
                st.morsels_stolen += 1;
            }
            st.grans_scanned += u64::from(m.n);
            let rows = fetch_morsel_rows(m)?;
            st.rows_scanned += rows.len() as u64;
            for row in rows {
                if !local_tourn.offer(row) {
                    st.topk_dropped += 1;
                }
            }
            if let Some((k0, _null0)) = local_tourn.theta() {
                let ord_bits = sift_vec::ord_u64_of_i64(k0);
                let _ = self.queue.theta_raise(ord_bits);
            }
        }

        {
            let mut g = self.rows_winners.lock().map_err(|_| SiftError::Invariant {
                msg: "rows_winners mutex poisoned".to_owned(),
            })?;
            g.push(local_tourn);
        }

        sync.barrier_wait(1)?;

        let out = if self.hdr.try_claim_final_emitter(pid) {
            let mut merged = SiftTournament::new(tourn_spec);
            let mut g = self.rows_winners.lock().map_err(|_| SiftError::Invariant {
                msg: "rows_winners mutex poisoned".to_owned(),
            })?;
            for src in g.drain(..) {
                merged.merge_from(&src);
            }
            let winners = merged.finish();
            st.groups_emitted = winners.len() as u64;
            Some(winners)
        } else {
            None
        };
        self.record_stats(pid, st);
        Ok(out)
    }

    fn drain_and_merge_radix_partitions(
        &self,
        spec: &GroupSpec,
        st: &mut ParWorkerStats,
    ) -> Result<Vec<GroupRow>, SiftError> {
        let mut out = Vec::new();
        while let Some(p) = self.exchange.claim_partition() {
            st.radix_parts_claimed += 1;
            let (recs, spilled) = self.exchange.drain_partition(p)?;
            if spilled {
                st.radix_parts_spilled += 1;
            }
            if recs.is_empty() {
                continue;
            }
            let mut merged = HashMap::<Vec<u8>, GroupRow>::with_capacity(recs.len());
            for rec in recs {
                let row = decode_group_row_record(&rec)?;
                merge_partial_row(&mut merged, row, &spec.aggs)?;
            }
            out.extend(finalize_merged_rows(merged, spec));
        }
        st.groups_emitted = out.len() as u64;
        st.spill_bytes = self.exchange.spill_bytes();
        Ok(out)
    }
}

fn par_no_elided<'a>(col_id: u16, tag: VecTag) -> Result<ColVec<'a>, SiftError> {
    Err(SiftError::Invariant {
        msg: format!("unexpected elided column {col_id} ({tag:?}) in parallel worker"),
    })
}

fn merge_partial_row(
    map: &mut HashMap<Vec<u8>, GroupRow>,
    row: GroupRow,
    aggs: &[AggCallSpec],
) -> Result<(), SiftError> {
    let mut kbuf = Vec::with_capacity(32);
    kbuf.extend_from_slice(&(row.set_idx as u32).to_le_bytes());
    for k in &row.keys {
        crate::dim_cache::encode_single_val(k, &mut kbuf);
    }
    match map.get_mut(&kbuf) {
        None => {
            map.insert(kbuf, row);
        }
        Some(dst) => {
            for (i, a) in aggs.iter().enumerate() {
                if let (Some(dv), Some(sv)) = (dst.aggs.get_mut(i), row.aggs.get(i)) {
                    *dv = combine_partial_agg(a.kind, dv, sv);
                }
            }
        }
    }
    Ok(())
}

fn combine_partial_agg(kind: AggKind, dst: &GroupVal, src: &GroupVal) -> GroupVal {
    if src.is_null() {
        return dst.clone();
    }
    if dst.is_null() {
        return src.clone();
    }
    match kind {
        AggKind::CountStar | AggKind::Count | AggKind::CountRows | AggKind::Sum => {
            match (dst, src) {
                (GroupVal::I64(a), GroupVal::I64(b)) => GroupVal::I64(a.wrapping_add(*b)),
                (GroupVal::I32(a), GroupVal::I32(b)) => {
                    GroupVal::I64(i64::from(*a) + i64::from(*b))
                }
                (GroupVal::I128 { val: a, scale: sa }, GroupVal::I128 { val: b, .. }) => {
                    GroupVal::I128 {
                        val: a.wrapping_add(*b),
                        scale: *sa,
                    }
                }
                (GroupVal::F64(a), GroupVal::F64(b)) => GroupVal::F64(*a + *b),
                _ => dst.clone(),
            }
        }
        AggKind::Min => {
            if src.cmp_non_null(dst) == core::cmp::Ordering::Less {
                src.clone()
            } else {
                dst.clone()
            }
        }
        AggKind::Max => {
            if src.cmp_non_null(dst) == core::cmp::Ordering::Greater {
                src.clone()
            } else {
                dst.clone()
            }
        }
        AggKind::BoolAnd => match (dst, src) {
            (GroupVal::Bool(a), GroupVal::Bool(b)) => GroupVal::Bool(*a && *b),
            _ => dst.clone(),
        },
        AggKind::BoolOr => match (dst, src) {
            (GroupVal::Bool(a), GroupVal::Bool(b)) => GroupVal::Bool(*a || *b),
            _ => dst.clone(),
        },
        _ => dst.clone(),
    }
}

fn finalize_merged_rows(map: HashMap<Vec<u8>, GroupRow>, spec: &GroupSpec) -> Vec<GroupRow> {
    let mut rows: Vec<GroupRow> = map.into_values().collect();
    if let Some(k) = spec.topk {
        let mut tk = sift_agg_group::TopKGroups::new(k, spec.order_by.clone());
        for r in rows {
            tk.push(r);
        }
        return tk.into_sorted_vec();
    }
    if !spec.order_by.is_empty() {
        sift_agg_group::sort_group_rows(&mut rows, &spec.order_by);
    }
    rows
}
