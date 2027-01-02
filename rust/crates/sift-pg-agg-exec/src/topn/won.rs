//! The rows of a Top-N that win a tournament between the parts of a relation.

use crate::abi::par::SIFT_WIN_BATCH_CAP;
use crate::abi::pg_leaves::{ExecStoreMinimalTuple, invariant_check, sift_pwt_minimal};
use crate::abi::win_topn::{
    CSiftAggSkipStats, CSiftAggTopNDevice, CSiftAggTopNSource, CSiftAggTopNSpec, CSiftTopNWinRow,
};
use crate::topn::tourn::{
    CSiftTournament, sift_tourn_create, sift_tourn_finish, sift_tourn_free, sift_tourn_next, sift_tourn_rewind,
    sift_tourn_run, sift_tourn_stats,
};
use core::ptr::NonNull;
use sift_abi::HostSlot;
use sift_host::SiftError;
use sift_pg_base::guard::require_cb;
use sift_pg_base::pg::build::{OwnedTupleSlot, SlotKind};
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::MinimalTupleData;
use sift_planner::tourn_sched::SiftTournStats;

/// An open source of rows in the order of the keys.
#[derive(Debug)]
pub(super) struct TopNSource {
    relid: u32,
    at: CSiftAggTopNSource,
}

impl TopNSource {
    /// The source that `open` fills, or `None` when it can not give the rows of this query.
    ///
    /// # Safety
    /// When `open` returns true, the functions that it set must be valid for the source until its close.
    pub(super) unsafe fn open(
        relid: u32,
        open: impl FnOnce(&mut CSiftAggTopNSource) -> Result<bool, SiftError>,
    ) -> Result<Option<Self>, SiftError> {
        let mut source = CSiftAggTopNSource::new_zeroed();
        Ok(open(&mut source)?.then_some(Self { relid, at: source }))
    }

    pub(super) const fn takes_device(&self) -> bool {
        self.at.device.is_some()
    }

    /// # Safety
    /// What `found` points to must be complete, and live until the close of the source.
    pub(super) unsafe fn take_device(&self, found: &CSiftAggTopNDevice) -> Result<(), SiftError> {
        let take = require_cb(self.at.device, "device")?;
        // SAFETY: the source is open, and the caller vouches for the rows of the device.
        Ok(guard(|| unsafe { take(self.at.src.cast(), found) })?)
    }

    pub(super) const fn unsorted(&self) -> bool {
        self.at.unsorted_f2
    }

    pub(super) const fn global_order(&self) -> bool {
        self.at.global_order
    }

    /// The rows of the `OFFSET` that the source left out itself.
    pub(super) const fn skipped(&self) -> u64 {
        self.at.skipped
    }

    pub(super) fn skip_stats(&self) -> CSiftAggSkipStats {
        // SAFETY: the source keeps its counters until its close.
        unsafe { self.at.skips.as_ref() }.copied().unwrap_or_default()
    }

    pub(super) fn fetches(&self) -> Result<Option<u64>, SiftError> {
        // SAFETY: the source is open.
        Ok(self.at.fetches.map(|fetches| guard(|| unsafe { fetches(self.at.src.cast()) })).transpose()?)
    }

    fn fetch(&self, row: &CSiftTopNWinRow, columns: &[i16], slot: &HostSlot) -> Result<(), SiftError> {
        let (fetch, count, mut found) = (require_cb(self.at.fetch, "fetch")?, columns.len() as i32, false);
        if slot.column_count() != columns.len() {
            return Err(SiftError::invariant("the slot of a Top-N scan has other columns than its plan"));
        }
        // SAFETY: the source is open and fills one value and one null mark for each column.
        unsafe {
            slot.store(|values, nulls| {
                let (values, nulls) = (values.as_ptr().cast::<u64>(), nulls.as_ptr().cast::<bool>());
                let source = self.at.src.cast();
                found = fetch(source, row, columns.as_ptr(), count, values.cast_mut(), nulls.cast_mut());
            })?;
        }
        if found {
            return Ok(());
        }
        invariant_check(false, &format!("a winner of the Top-N scan of index {} has no row", self.relid))
    }

    fn close(self) -> Result<(), SiftError> {
        let Some(close) = self.at.close else { return Ok(()) };
        // SAFETY: the source is open, and this value was the only one that used it.
        Ok(guard(|| unsafe { close(self.at.src.cast()) })?)
    }
}

#[derive(Debug)]
struct Tournament(NonNull<CSiftTournament>);

impl Tournament {
    fn run(memory: McxtRef<'_>, spec: &CSiftAggTopNSpec, source: &TopNSource, budget: u64) -> Result<Self, SiftError> {
        let shape = sift_planner::tourn_sched::SiftTournSpec {
            nkeys: spec.nkeys as u8,
            keys: spec.order.map(|k| sift_planner::tourn_sched::SiftTournKey {
                desc: k.desc,
                nulls_first: k.nulls_first,
            }),
            limit: spec.rows,
            with_ties: spec.with_ties,
            ..Default::default()
        };
        // SAFETY: the shape lives for the call, and the new tournament belongs to this value.
        let made = guard(|| sift_tourn_create(Some(memory), Some(&shape), budget))?;
        let own = Self(NonNull::new(made).ok_or_else(|| SiftError::invariant("a Top-N scan has no tournament"))?);
        if spec.rows != 0 {
            let src = source.at.src;
            let seed = (!spec.is_table).then(|| require_cb(source.at.seed, "seed")).transpose()?;
            // SAFETY: the source is open and fills the tournament.
            guard(|| unsafe {
                if let Some(seed) = seed {
                    seed(src.cast(), made.cast());
                } else {
                    const STOK_L0_SLAB: u32 = 0;
                    super::tourn::sift_tourn_push(own.0.as_ref(), STOK_L0_SLAB, 0, 0, 0, None, None);
                }
                sift_tourn_run(own.0.as_ref(), &source.at.ops, src);
            })?;
        }
        // SAFETY: the tournament is live.
        guard(|| sift_tourn_finish(unsafe { own.0.as_ref() }))?;
        Ok(own)
    }

    fn next(&mut self) -> Result<Option<CSiftTopNWinRow>, SiftError> {
        let mut row = super::tourn::SiftTopNWinRow::default();
        // SAFETY: the tournament is live, and both row types have the same layout.
        Ok(guard(|| sift_tourn_next(unsafe { self.0.as_ref() }, Some(&mut row)))?.then(|| CSiftTopNWinRow {
            key: row.key,
            tid: row.tid,
            part_slot: row.part_slot,
            local_g: row.local_g,
            row_ord: row.row_ord,
            nulls: row.nulls,
        }))
    }

    fn rewind(&mut self, skip: u64) -> Result<(), SiftError> {
        // SAFETY: the tournament is live.
        Ok(guard(|| sift_tourn_rewind(unsafe { self.0.as_ref() }, skip))?)
    }

    fn stats(&self) -> Result<SiftTournStats, SiftError> {
        // SAFETY: the tournament is live, and its counters are copied.
        unsafe {
            sift_tourn_stats(self.0.as_ref())
                .map(|stats| *stats.as_ptr())
                .ok_or_else(|| SiftError::invariant("missing tournament statistics"))
        }
    }

    fn free(self) -> Result<(), SiftError> {
        // SAFETY: this value owned the tournament.
        Ok(guard(|| sift_tourn_free(unsafe { sift_pg_base::pg::PgBox::from_raw(self.0.as_ptr()) }))?)
    }
}

/// The winners, fetched in groups by address, so the table is read in one direction.
#[derive(Debug)]
pub(super) struct WonRows {
    source: TopNSource,
    tournament: Tournament,
    memory: McxtRef<'static>,
    kept: OwnedTupleSlot<'static>,
    tuples: Vec<NonNull<MinimalTupleData>>,
    at: usize,
    done: bool,
}

impl WonRows {
    pub(super) fn new(
        memory: McxtRef<'static>,
        spec: &CSiftAggTopNSpec,
        source: TopNSource,
        slot: &'static HostSlot,
        budget: u64,
    ) -> Result<Self, SiftError> {
        Ok(Self {
            tournament: Tournament::run(memory, spec, &source, budget)?,
            source,
            memory: memory.child(c"sift topn win batch")?,
            kept: OwnedTupleSlot::like(memory, slot, SlotKind::Minimal)?,
            tuples: Vec::new(),
            at: 0,
            done: false,
        })
    }

    pub(super) const fn source(&self) -> &TopNSource {
        &self.source
    }

    pub(super) fn stats(&self) -> Result<SiftTournStats, SiftError> {
        self.tournament.stats()
    }

    pub(super) fn rewind(&mut self, skip: u64) -> Result<(), SiftError> {
        self.forget()?;
        self.done = false;
        self.tournament.rewind(skip)
    }

    fn forget(&mut self) -> Result<(), SiftError> {
        self.kept.clear()?;
        self.tuples.clear();
        self.at = 0;
        // SAFETY: only the tuples lived in this memory, and none is left.
        unsafe { host_mcxt_reset(self.memory.as_ptr()) }
    }

    pub(super) fn next(&mut self, columns: &[i16], slot: &HostSlot) -> Result<bool, SiftError> {
        if self.at == self.tuples.len() {
            if self.done {
                return Ok(false);
            }
            self.forget()?;
            let rows = self.group()?;
            match rows.as_slice() {
                [] => return Ok(false),
                [row] => return self.source.fetch(row, columns, slot).map(|()| true),
                _ => self.fetch_group(&rows, columns, slot)?,
            }
        }
        let tuple = self.tuples[self.at];
        self.at += 1;
        // SAFETY: the tuple has the columns of the slot and lives until `forget`, which clears the slot.
        guard(|| unsafe { ExecStoreMinimalTuple(tuple.as_ptr(), self.kept.as_ptr(), false) })?;
        slot.copy_from(&self.kept)?;
        Ok(true)
    }

    fn group(&mut self) -> Result<Vec<CSiftTopNWinRow>, SiftError> {
        let mut rows = Vec::new();
        while rows.len() < SIFT_WIN_BATCH_CAP && !self.done {
            match self.tournament.next()? {
                Some(row) => rows.push(row),
                None => self.done = true,
            }
        }
        Ok(rows)
    }

    fn fetch_group(&mut self, rows: &[CSiftTopNWinRow], columns: &[i16], slot: &HostSlot) -> Result<(), SiftError> {
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by_key(|&at| rows[at].tid);
        let source = &self.source;
        let mut tuples = self.memory.switch(|| {
            let fetched = order.into_iter().map(|at| {
                source.fetch(&rows[at], columns, slot)?;
                // SAFETY: the slot holds a row.
                let tuple = guard(|| unsafe { sift_pwt_minimal(slot.as_ptr()) })?;
                let tuple = NonNull::new(tuple).ok_or_else(|| SiftError::invariant("a fetched row has no tuple"))?;
                Ok((at, tuple))
            });
            fetched.collect::<Result<Vec<_>, SiftError>>()
        })?;
        tuples.sort_unstable_by_key(|&(at, _)| at);
        self.tuples.extend(tuples.into_iter().map(|(_, tuple)| tuple));
        Ok(())
    }

    pub(super) fn end(self) -> Result<(), SiftError> {
        self.tournament.free()?;
        drop(self.kept);
        self.source.close()
    }
}
