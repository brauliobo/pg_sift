//! The rows of a build, in sorted runs for the key range of each part, until a merge writes the parts.

mod counts;
mod file;
mod merge;
mod pool;
mod sink;

use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::rc::Rc;

use sift_abi::bytes::put_u32_at;
use sift_abi::{HostMemCtx, HostRel};
use sift_alloc::{Budget, BudgetVec, Full};
use sift_f2_l0::rows::{Kind, Layout, Rows, SortKey};
use sift_f2_l0::stage::{Encoder, MAX_BUCKETS, Order, RowDel, SliceSize, cursor_bytes};
use sift_f2_l0::wire::SIFT_BOUND_COMPS;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartSpec;
use sift_pg_base::c::CAbiHost;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::check_interrupts;
use sift_pg_table::rows::{layout_of, rows_budget};
use sift_pg_table::types::CSiftF2Rel;

use self::counts::{Count, StageCounts};
use self::merge::Reduced;
use self::pool::{PoolShape, SlicePool, SliceSizes};
use super::{CBuildRange, SIFT_STREAM_STAGE_BYTES};
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::codec::p1::{
    CBuildSharedCodecs, CF2Rel, CP1WorkerSummary, sift_p1_summary_free, sift_r3_p1_summary_begin,
    sift_r3_p1_summary_observe, sift_r3_p1_summary_serialize, sift_shared_codecs_free,
};
use crate::f2::storage::common::scope_free;
use crate::f2::storage::compact::epoch::EpochCut;
use crate::f2::storage::l0::uniq::build::order_is_unique;
use crate::f2::storage::part::base::format_abi::sift_r3_pf_temp_file_limit;

pub use self::file::{FilePos, SharedFiles, StageFile};
pub use self::pool::{SharedArea, SharedStage, StageSlot};
pub use self::sink::Estimate;

const WORK_MIN: usize = 128 * 1024;
const WORK_MAX: usize = 512 << 20;
const POOL_MIN: usize = 64 * 1024;
/// Most rows of a run when the runs of a part are also in order of their epochs.
const EPOCH_ROWS: usize = 4096;

fn work_memory(budget: usize, is_direct: bool) -> usize {
    if is_direct {
        return (budget - budget / 8).clamp(WORK_MIN, WORK_MAX);
    }
    (budget / 4).clamp(WORK_MIN, WORK_MAX).min((budget / 2).max(WORK_MIN))
}

/// The memory for runs of a build that sorts with `budget`.
pub fn pool_memory(budget: usize) -> usize {
    let work = work_memory(budget, false);
    if budget > work { budget - work } else { budget / 2 }
}

/// The memory for runs that `participants` share, each of which sorts with `budget`.
pub fn shared_pool_memory(budget: usize, participants: usize) -> usize {
    let most = ((crate::host::bindings().crt.sift_mem_maint_kb)() as usize * 1024 * 3 / 4).max(POOL_MIN);
    pool_memory(budget).saturating_mul(participants).min(most)
}

/// Whether to write all runs to files at once: most would not fit into `pool`, and the files may grow that large.
pub fn spills_at_once(est_bytes: f64, pool: usize) -> bool {
    let limit = sift_r3_pf_temp_file_limit();
    est_bytes > pool as f64 * 0.8 && (limit < 0 || est_bytes * 1.25 <= limit as f64 * 1024.0)
}

/// What a build knows about its rows when it begins to stage them.
#[derive(Copy, Clone, Debug)]
pub struct StagePlan {
    pub budget: usize,
    pub parts: usize,
    pub participants: usize,
    pub spills_at_once: bool,
    pub est_bytes: usize,
}

impl StagePlan {
    fn is_shared(&self) -> bool {
        self.participants > 1 && !self.spills_at_once
    }

    fn work(&self) -> usize {
        let work = work_memory(self.budget, self.spills_at_once);
        let own = shared_pool_memory(self.budget, self.participants) / self.participants;
        if self.is_shared() && self.budget > own { work.max((self.budget / 2).min(self.budget - own)) } else { work }
    }

    fn pool(&self) -> usize {
        match (self.spills_at_once, self.is_shared()) {
            (true, _) => 0,
            (false, true) => shared_pool_memory(self.budget, self.participants),
            (false, false) => pool_memory(self.budget),
        }
    }

    fn buckets(&self) -> usize {
        let most = MAX_BUCKETS.min(self.parts / self.participants).min(self.budget / (128 * 1024));
        most.min(self.est_bytes / (self.participants * 512 * 1024).max(1 << 20)).max(1)
    }

    /// The bytes that wait to be written while a part is under way.
    fn stream_memory(&self) -> usize {
        SIFT_STREAM_STAGE_BYTES.min(self.budget / 4)
    }

    /// The memory that cursors have beside a part under way.
    fn cursor_memory(&self) -> usize {
        self.budget.saturating_sub(self.stream_memory() + self.budget / 4)
    }

    fn epoch_rows(&self, layout: &Layout) -> usize {
        let mut rows = EPOCH_ROWS;
        let size = |rows: usize| SliceSize { rows, dels: rows, raw: rows * (8 + layout.ncols() * 8) };
        while rows > 1 && cursor_bytes(layout, size(rows)) > self.cursor_memory() / 2 {
            rows /= 2;
        }
        rows
    }
}

/// The order in which the workers take parts to merge, for which they turn to one place.
#[repr(C)]
#[derive(Debug)]
pub struct ClaimBoard {
    next: AtomicU32,
    left: [AtomicU32; MAX_BUCKETS],
    order: AtomicU64,
}

/// The columns of the key of a unique index, whose order is that of the rows.
#[derive(Debug)]
struct UniqueKeys {
    layout: Rc<Layout>,
    cols: Vec<usize>,
}

impl UniqueKeys {
    /// # Safety
    /// `index` must be open and have the relation `f`.
    unsafe fn new(index: *mut HostRel, f: &CSiftF2Rel, all: &Layout) -> Result<Option<Self>, SiftError> {
        // SAFETY: the caller promises it.
        let index = unsafe { &*index };
        if !order_is_unique(index, f)? {
            return Ok(None);
        }
        let count = index.index().map_or(0, |shape| shape.keys);
        let cols: Vec<usize> = f.key_cols()[..count].iter().map(|&col| col.into()).collect();
        let sort = all.sort()[..count].iter().enumerate().map(|(col, key)| SortKey { col, flags: key.flags });
        let kinds = cols.iter().map(|&col| all.kinds()[col]).collect();
        Ok(Some(Self { layout: Rc::new(Layout::new(kinds, Vec::new(), sort.collect())), cols }))
    }
}

/// Buffers for the run that is being written.
#[derive(Debug)]
struct Writer {
    encoder: Encoder,
    slices: BudgetVec<u8>,
    dels: BudgetVec<RowDel>,
    order: BudgetVec<i32>,
}

impl Writer {
    fn new(budget: &Budget) -> Result<Self, Full> {
        Ok(Self {
            encoder: Encoder::new(budget)?,
            slices: BudgetVec::new(budget)?,
            dels: BudgetVec::new(budget)?,
            order: BudgetVec::new(budget)?,
        })
    }
}

/// Finds the rows of `run` that `deletes`, which is in order of the addresses, names.
fn find_deleted(
    dels: &mut BudgetVec<RowDel>,
    (rows, run): (&Rows, &[i32]),
    deletes: &[CPendDelRec],
) -> Result<(), Full> {
    dels.clear();
    if deletes.is_empty() {
        return Ok(());
    }
    for (row, &from) in run.iter().enumerate() {
        if let Ok(at) = deletes.binary_search_by_key(&rows.tids()[from as usize], |del| del.tid) {
            dels.push(RowDel { row: row as u32, xmax: deletes[at].xmax, cmax: deletes[at].cmax })?;
        }
    }
    Ok(())
}

/// Collects the rows of a build and merges them into its parts.
#[derive(Debug)]
pub struct BuildStage {
    layout: Rc<Layout>,
    order: Order,
    cols: Vec<usize>,
    keys: Option<UniqueKeys>,
    epochs: Option<EpochCut>,
    epoch_rows: usize,
    plan: StagePlan,
    pool: SlicePool,
    reduced: [Option<Reduced>; 2],
    writer: Writer,
    summary: *mut CP1WorkerSummary,
    codecs: *mut CBuildSharedCodecs,
    scratch: Budget,
}

impl BuildStage {
    /// # Safety
    /// `index` and `f` must be open for as long as the stage, `cx` must live as long, `stats` must be null or the
    /// statistics of the build, and what is `shared` must stay attached.
    pub unsafe fn new(
        (index, f): (*mut HostRel, *const CF2Rel),
        plan: StagePlan,
        shared: Option<SharedStage>,
        stats: *mut u8,
        cx: *mut HostMemCtx,
    ) -> Result<Self, SiftError> {
        // SAFETY: the caller promises it.
        let (rel, counts) = unsafe { (&*f.cast::<CSiftF2Rel>(), StageCounts::new(stats)) };
        let layout = Rc::new(layout_of(&rel.spec));
        let shape =
            PoolShape { parts: plan.parts, buckets: plan.buckets(), limit: plan.pool(), build_budget: plan.budget };
        let seed = shared.as_ref().map_or(0, |shared| shared.worker) as u64 + 1;
        // SAFETY: the caller promises it.
        let pool = unsafe { SlicePool::new(shape, shared, cx, counts)? };
        let scratch = rows_budget()?;
        // SAFETY: the relation is open.
        let (summary, keys) =
            unsafe { (sift_r3_p1_summary_begin(&*f, plan.budget, seed)?, UniqueKeys::new(index, rel, &layout)?) };
        Ok(Self {
            order: Order { has_tid: true, is_in_keys: keys_cover_order(&rel.spec, &layout) },
            cols: (0..layout.ncols()).collect(),
            keys,
            epoch_rows: plan.epoch_rows(&layout),
            layout,
            epochs: EpochCut::of_relation(rel),
            plan,
            pool,
            reduced: [None, None],
            writer: Writer::new(&scratch)?,
            summary,
            codecs: ptr::null_mut(),
            scratch,
        })
    }

    /// Whether `rows`, with `ended` of them deleted, fill the memory for work.
    pub fn is_full(&self, rows: &Rows, ended: usize) -> bool {
        rows.used_bytes() + ended * size_of::<CPendDelRec>() >= self.plan.work() || rows.at_limit(0)
    }

    /// Stages `rows` as a run for each of the `ranges` they fall into; `ended` names those that are deleted.
    pub fn flush(&mut self, rows: &Rows, ended: &[CPendDelRec], ranges: &[CBuildRange]) -> Result<(), SiftError> {
        if !self.summary.is_null() {
            // SAFETY: the summary is live until `close`.
            unsafe { sift_r3_p1_summary_observe(&mut *self.summary, rows)? };
        }
        let order = rows.sort_perm()?;
        let mut deletes = BudgetVec::new(&self.scratch)?;
        deletes.extend_from_slice(ended)?;
        deletes.sort_unstable_by_key(|del| del.tid);
        let most = if self.epochs.is_some() { self.epoch_rows } else { rows.len().max(1) };
        let mut rest = &*order;
        for part in 0..ranges.len() {
            let end = ranges
                .get(part + 1)
                .map_or(rest.len(), |next| rest.partition_point(|&row| rows.keys()[row as usize] < next.lo));
            let (own, later) = rest.split_at(end);
            for run in own.chunks(most) {
                check_interrupts()?;
                self.store_run(rows, part, run, &deletes)?;
            }
            rest = later;
        }
        Ok(())
    }

    fn store_run(&mut self, rows: &Rows, part: usize, run: &[i32], deletes: &[CPendDelRec]) -> Result<(), SiftError> {
        let (host, Writer { encoder, slices, dels, order }) = (&CAbiHost, &mut self.writer);
        slices.clear();
        order.clear();
        order.extend_from_slice(run)?;
        if let Some(cut) = &self.epochs {
            order.sort_by_cached_key(|&row| cut.of_row(rows, row as usize));
        }
        find_deleted(dels, (rows, order), deletes)?;
        let raw = encoder.slice(host, (rows, &self.cols), &&**order, dels, slices)?;
        let packed = slices.len();
        let mut stored = SliceSizes {
            rows: run.len() as u32,
            dels: dels.len() as u32,
            raw: raw as u32,
            packed: packed as u32,
            ..SliceSizes::default()
        };
        if let Some(keys) = &self.keys {
            if self.epochs.is_some() {
                find_deleted(dels, (rows, run), deletes)?;
            }
            let raw = encoder.slice(host, (rows, &keys.cols), &run, dels, slices)?;
            (stored.key_raw, stored.key_packed) = (raw as u32, (slices.len() - packed) as u32);
        }
        self.pool.store(part, stored, slices)
    }

    /// Ends the scan. The other workers can take the runs of this one once they have waited for it.
    pub fn scan_done(&mut self) -> Result<(), SiftError> {
        self.pool.counts().add(Count::Encoded, self.writer.encoder.chunks());
        self.writer = Writer::new(&self.scratch)?;
        if let Some(&SharedStage { area, slots, worker, .. }) = self.pool.shared()
            && worker != 0
            && !self.summary.is_null()
        {
            // SAFETY: the summary is live, and its blob holds `len` bytes.
            unsafe {
                let (blob, len) = sift_r3_p1_summary_serialize(&*self.summary)?;
                let kept = area.keep(opt_slice(blob, len))?;
                scope_free(blob);
                slots[worker].summary_bytes.store(len, Ordering::Relaxed);
                slots[worker].summary.store(kept, Ordering::Release);
            }
            self.free_summary();
        }
        self.pool.share()
    }

    fn free_summary(&mut self) {
        // SAFETY: the summary is live or null, and is not used again.
        unsafe { sift_p1_summary_free(core::mem::replace(&mut self.summary, ptr::null_mut())) };
    }

    /// What the rows of this worker look like, or null once the codecs are chosen.
    pub const fn summary(&self) -> *const CP1WorkerSummary {
        self.summary
    }

    /// Takes the codecs of all parts, which it frees when it is closed.
    ///
    /// # Safety
    /// `codecs` must be null or live, and nobody else may free it.
    pub unsafe fn set_codecs(&mut self, codecs: *mut CBuildSharedCodecs) {
        self.free_summary();
        self.codecs = codecs;
    }

    /// Lets the workers take parts from `board`.
    pub fn plan_claims(&self, board: &ClaimBoard) -> Result<(), SiftError> {
        let Some(shared) = self.pool.shared() else {
            return Err(SiftError::invariant("only a parallel build shares the merge of its parts"));
        };
        let claims = self.pool.claims()?;
        self.pool.counts().set(Count::FirstClaim, claims.order.first().map_or(0, |&part| part as usize));
        let mut order = BudgetVec::new(&self.scratch)?;
        order.resize(claims.order.len() * 4, 0)?;
        claims.order.iter().enumerate().for_each(|(at, &part)| put_u32_at(&mut order, at * 4, part));
        board.next.store(0, Ordering::Relaxed);
        board.left.iter().zip(claims.of_bucket).for_each(|(left, parts)| left.store(parts, Ordering::Relaxed));
        board.order.store(shared.area.keep(&order)?, Ordering::Release);
        Ok(())
    }

    /// Frees what PostgreSQL would keep until the end of the statement.
    pub fn close(mut self) {
        self.free_summary();
        // SAFETY: the codecs are live or null, and are not used again.
        unsafe { sift_shared_codecs_free(self.codecs) };
        let held = self.plan.budget;
        drop(self);
        (crate::host::bindings().crt.sift_mem_release_os)(held);
    }
}

/// Whether the keys tell any two rows apart whose sort columns differ.
fn keys_cover_order(spec: &CSiftPartSpec, layout: &Layout) -> bool {
    let is_int = |key: &SortKey| layout.kinds()[key.col] == Kind::Int;
    spec.nsort as usize <= SIFT_BOUND_COMPS as usize && layout.sort().iter().all(is_int)
}
