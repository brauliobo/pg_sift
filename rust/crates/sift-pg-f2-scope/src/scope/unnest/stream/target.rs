//! Hands the groups of a stream to the fold of the outer query.

use super::codes::Codes;
use super::key_column::MergeColumn;
use super::outer_shape::{ArmOutput, OuterPlan, SpineTable};
use crate::f2::scope::common::check_interrupts_rs;
use crate::f2::scope::unnest::two_plan::probe_values;
use crate::host::{
    SiftRsTwoFoldMergeVecsArgs, sift_par_pool_drain, sift_par_pool_start, sift_rs_two_fold_merge_vecs,
    sift_rs_two_fold_values, sift_two_fold_partials, sift_two_hash_left, sift_two_hash_mark_matched,
};
use crate::shared::{CSiftVec, TwoDirectInput, TwoFold};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostSlot;
use sift_abi::acc::Acc;
use sift_f2_agg::unnest::stream::crew::Crew;
use sift_f2_agg::unnest::stream::fold::StreamTarget;
use sift_f2_agg::unnest::stream::outer::{OuterAgg, OuterBatch, OuterGroup, OuterPart, OuterShape};
use sift_f2_agg::unnest::stream::{MAX_AGGS, MAX_KEYS, StreamRow, Words};
use sift_host::SiftError;
use sift_pg_agg_exec::two::hash::{two_hash_next, two_hash_probe};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_f2_storage::storage::leaf::custom_scan::{ExecClearTuple, ExecStoreVirtualTuple};
use sift_vec::VEC_LEN;
use std::sync::Arc;

const MAX_MERGED_COLUMNS: usize = MAX_KEYS + MAX_AGGS;

/// The threads of the pool that work for a crew, until this is dropped.
struct CrewThreads(Arc<Crew>);

impl CrewThreads {
    fn start(crew: &Arc<Crew>) -> Self {
        const fn shared<T: Send + Sync>() {}
        const { shared::<Crew>() };
        let pool = Self(Arc::clone(crew));
        // SAFETY: the crew may be used by many threads, and lives until `drop` has waited for all of them.
        unsafe { sift_par_pool_start(crew.threads() as i32, work, stop, Arc::as_ptr(crew).cast_mut().cast()) };
        pool
    }
}

impl Drop for CrewThreads {
    fn drop(&mut self) {
        self.0.stop();
        sift_par_pool_drain();
    }
}

#[cfg(feature = "testing")]
pub(super) fn workers_fail() -> bool {
    sift_pg_col::test::gucs::SIFT_TEST_STREAM_WORKER_FAIL.load(core::sync::atomic::Ordering::Relaxed)
}

/// The pool stops the crew when this panics, because the batch is lost then.
unsafe extern "C" fn work(worker: i32, crew: *mut c_void) {
    sift_pg_base::ffi_catch_keep!((), {
        // SAFETY: `CrewThreads` keeps the crew alive while its threads run.
        let crew = unsafe { &*crew.cast::<Crew>() };
        #[cfg(feature = "testing")]
        if workers_fail() {
            std::panic::resume_unwind(Box::new("a test makes the worker fail"));
        }
        crew.work(worker as usize);
    })
}

unsafe extern "C" fn stop(crew: *mut c_void) {
    // SAFETY: as in `work`.
    unsafe { &*crew.cast::<Crew>() }.stop();
}

/// Finds the rows of the spine for one group after another.
struct SpineProbe {
    table: SpineTable,
    slot: *mut HostSlot,
    /// Equal keys have equal datums, so that the last row can be used again.
    reuse: bool,
    last: Option<(Vec<Option<usize>>, *mut HostSlot)>,
}

impl SpineProbe {
    /// Calls `each` for the rows that match the columns.
    fn each(
        &mut self,
        values: &[Option<usize>],
        mut each: impl FnMut(*mut HostSlot) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let key = || self.table.keys.iter().map(|&(column, _)| values[column]);
        if let Some((last, row)) = &self.last
            && last.iter().copied().eq(key())
        {
            return if row.is_null() { Ok(()) } else { each(*row) };
        }
        let key: Vec<_> = key().collect();
        let hash = self.table.hash;
        // SAFETY: the slot has a value and a null flag for every column of the arms, and lives as long as the scan.
        let mut row = unsafe {
            ExecClearTuple::new(self.slot).query();
            let (datums, nulls) = probe_values(self.slot);
            let (datums, nulls) = (opt_slice_mut(datums, values.len()), opt_slice_mut(nulls, values.len()));
            for (&(column, _), datum) in self.table.keys.iter().zip(&key) {
                (datums[column], nulls[column]) = (datum.unwrap_or_default(), datum.is_none());
            }
            ExecStoreVirtualTuple::new(self.slot).query();
            two_hash_probe(&mut *hash, self.slot)?;
            two_hash_next(&mut *hash)?
        };
        let first = row;
        let mut rows = 0;
        while !row.is_null() {
            each(row)?;
            rows += 1;
            row = unsafe { two_hash_next(&mut *hash) }?;
        }
        self.last = (self.reuse && rows < 2).then_some((key, first));
        Ok(())
    }
}

/// The columns of the groups that are merged into the outer fold.
struct UnnestMerger {
    plan: OuterPlan,
    keys: Vec<MergeColumn>,
    /// By outer aggregate, the column of its distinct values.
    values: Vec<Option<MergeColumn>>,
}

/// The fold of the outer query as the target of a stream.
pub(crate) struct FoldTarget<'a> {
    fold: *mut TwoFold,
    inputs: *const TwoDirectInput,
    outputs: &'a [Vec<ArmOutput>],
    key_types: &'a [u32],
    codes: Codes<'a>,
    spine: Option<SpineProbe>,
    merger: Option<UnnestMerger>,
    pool: Option<CrewThreads>,
}

impl<'a> FoldTarget<'a> {
    /// # Safety
    /// The fold, its inputs, the spine and the slot live for `'a`.
    pub(crate) unsafe fn new(
        fold: *mut TwoFold,
        inputs: *const TwoDirectInput,
        outputs: &'a [Vec<ArmOutput>],
        key_types: &'a [u32],
        codes: Codes<'a>,
        spine: Option<(SpineTable, *mut HostSlot, bool)>,
        outer: Option<(OuterPlan, &[u32], &[u32])>,
    ) -> Self {
        let spine = spine.map(|(table, slot, reuse)| SpineProbe { table, slot, reuse, last: None });
        let merger = outer.map(|(plan, key_types, agg_types)| {
            let distinct = plan.shape.aggs.iter().map(|&agg| agg == OuterAgg::Distinct);
            let value = |(distinct, &typid): (bool, &u32)| distinct.then(|| MergeColumn::new(typid));
            let values = distinct.zip(agg_types).map(value).collect();
            UnnestMerger { keys: key_types.iter().map(|&typid| MergeColumn::new(typid)).collect(), values, plan }
        });
        Self { fold, inputs, outputs, key_types, codes, spine, merger, pool: None }
    }

    fn datum(&self, key: usize, word: i64) -> usize {
        if self.codes.has(key) {
            self.codes.datum(key, word)
        } else {
            sift_abi::datum::from_int(self.key_types[key], word)
        }
    }

    fn output(&self, row: &StreamRow<Words>, output: ArmOutput) -> Option<usize> {
        match output {
            ArmOutput::Constant { value, .. } => value,
            ArmOutput::Key(key) => {
                let at = usize::from(key);
                (row.key_valid >> key & 1 != 0).then(|| self.datum(at, row.key[at]))
            }
            ArmOutput::Agg(agg) => (row.values_valid >> agg & 1 != 0).then(|| row.values[usize::from(agg)]),
        }
    }
}

impl UnnestMerger {
    fn fill_keys<'g>(
        &mut self,
        codes: Codes<'_>,
        groups: impl Iterator<Item = &'g OuterGroup> + Clone,
    ) -> Result<Vec<CSiftVec>, SiftError> {
        let fill = |(at, column): (usize, &mut MergeColumn)| {
            let words = groups.clone().map(|group| (group.key_valid >> at & 1 != 0).then(|| group.key[at]));
            column.fill(words, &self.plan.literals, self.plan.sources[at].map(|key| (codes, usize::from(key))))
        };
        self.keys.iter_mut().enumerate().map(fill).collect()
    }

    fn merge(&mut self, fold: *mut TwoFold, codes: Codes<'_>, part: &OuterPart) -> Result<(), SiftError> {
        let keys = self.fill_keys(codes, part.groups.iter())?;
        merge_vecs(fold, keys, part.groups.len(), Merge::Sums(&part.sums, part.cells))?;
        for agg in 0..self.values.len() {
            if self.values[agg].is_none() {
                continue;
            }
            let values: Vec<_> = part.values.iter().filter(|value| usize::from(value.agg) == agg).collect();
            for values in values.chunks(VEC_LEN) {
                let keys = self.fill_keys(codes, values.iter().map(|value| &part.groups[usize::from(value.group)]))?;
                let Some(column) = &mut self.values[agg] else {
                    continue;
                };
                let words = values.iter().map(|value| Some(value.word));
                let column = column.fill(words, &self.plan.literals, None)?;
                merge_vecs(fold, keys, values.len(), Merge::Distinct(agg, column))?;
            }
        }
        Ok(())
    }
}

enum Merge<'a> {
    Sums(&'a [Acc], u32),
    Distinct(usize, CSiftVec),
}

fn merge_vecs(fold: *mut TwoFold, mut keys: Vec<CSiftVec>, rows: usize, merge: Merge<'_>) -> Result<(), SiftError> {
    let keys: Vec<*mut c_void> = keys.iter_mut().map(|key| ptr::from_mut(key).cast()).collect();
    let (acc, distinct, mut values, cells) = match merge {
        Merge::Sums(sums, cells) => (sums.as_ptr().cast(), -1, None, u64::from(cells)),
        Merge::Distinct(agg, values) => (ptr::null(), agg as i32, Some(values), 0),
    };
    let dist_arg = values.as_mut().map_or(ptr::null_mut(), |values| ptr::from_mut(values).cast());
    crate::call_host_ptr(|err| unsafe {
        let (keyvec, n) = (keys.as_ptr(), rows as u16);
        sift_rs_two_fold_merge_vecs(SiftRsTwoFoldMergeVecsArgs {
            f: &mut *fold,
            keyvec,
            acc,
            n,
            distinct,
            dist_arg,
            cells,
            err,
        })
    })
}

impl StreamTarget for FoldTarget<'_> {
    fn row(&mut self, row: &StreamRow<Words>) -> Result<(), SiftError> {
        let (mut datums, mut nulls, mut values) =
            ([0; MAX_MERGED_COLUMNS], [true; MAX_MERGED_COLUMNS], [None; MAX_MERGED_COLUMNS]);
        let outputs = &self.outputs[usize::from(row.arm)];
        for (at, &output) in outputs.iter().enumerate() {
            values[at] = self.output(row, output);
            (datums[at], nulls[at]) = (values[at].unwrap_or_default(), values[at].is_none());
        }
        let (fold, inputs) = (self.fold, self.inputs);
        // SAFETY: the fold and its inputs live as long as the target, and the arrays cover the columns of the arms.
        let put = |spine: *mut HostSlot| {
            crate::call_host_ptr(|err| unsafe {
                sift_rs_two_fold_values(&mut *fold, inputs, datums.as_ptr(), nulls.as_ptr(), spine.cast(), err)
            })
        };
        match &mut self.spine {
            Some(spine) => spine.each(&values[..outputs.len()], put),
            None => put(ptr::null_mut()),
        }
    }

    fn merge(&mut self, batch: &OuterBatch) -> Result<(), SiftError> {
        if let Some(SpineProbe { table, .. }) = &self.spine
            && unsafe { sift_two_hash_left(&*table.hash) }
        {
            batch.spine_rows().for_each(|row| unsafe { sift_two_hash_mark_matched(&mut *table.hash, row as i64) });
        }
        let (fold, codes) = (self.fold, self.codes);
        let merger = self.merger.as_mut().ok_or_else(|| SiftError::invariant("a stream merges without a plan"))?;
        batch.parts().try_for_each(|part| merger.merge(fold, codes, part))
    }

    fn expect_merges(&mut self, shape: &OuterShape) {
        let facts = shape.aggs.iter().enumerate().filter(|&(_, &agg)| agg == OuterAgg::Facts);
        let facts = facts.fold(0, |facts, (at, _)| facts | 1 << at);
        unsafe { sift_two_fold_partials(&mut *self.fold, facts) };
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts_rs()
    }

    fn start(&mut self, crew: &Arc<Crew>) -> Result<(), SiftError> {
        self.pool = Some(CrewThreads::start(crew));
        Ok(())
    }
}
