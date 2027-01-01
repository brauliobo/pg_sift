//! What the VACUUM of a sift table needs from PostgreSQL, whatever the format of the table.

use super::entry::{CallScope, FromPg};
use super::{McxtOps, McxtRef, Pg, PgError, guard, guard_with};
use crate::zero::FromZeros;
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_sys::pg::{self, ItemPointerData, RelationGetRelid};

crate::from_zeros!(pg::VacuumCutoffs, pg::IndexVacuumInfo);

/// The pause of a cost-limited vacuum. PostgreSQL 18 added `is_analyze`.
///
/// # Safety
/// It can raise, so call it in a guard.
pub unsafe fn delay_point(is_analyze: bool) {
    #[cfg(feature = "pg17")]
    // SAFETY: the caller has a guard.
    unsafe {
        let _ = is_analyze;
        pg::vacuum_delay_point();
    }
    #[cfg(not(feature = "pg17"))]
    // SAFETY: the caller has a guard.
    unsafe {
        pg::vacuum_delay_point(is_analyze);
    }
}

/// Whether `pg_class` counts the pages whose rows are all frozen.
pub const COUNTS_FROZEN_PAGES: bool = cfg!(not(feature = "pg17"));

/// The options PostgreSQL passes to one VACUUM.
#[derive(Clone, Copy, Debug)]
pub struct VacuumOptions<'a>(&'a pg::VacuumParams);

impl<'a> FromPg<'a> for VacuumOptions<'a> {
    type Raw = *const sift_pg_sys::pg::VacuumParams;

    #[inline]
    unsafe fn from_pg(raw: Self::Raw, _: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: PostgreSQL passed options that live for the call.
        unsafe { raw.cast::<pg::VacuumParams>().as_ref() }
            .map(VacuumOptions)
            .ok_or_else(|| sift_host::SiftError::invariant("PostgreSQL passed no VACUUM options").into())
    }
}

/// What the command asks for, and how old a transaction id may stay.
#[derive(Clone, Copy, Debug)]
pub struct VacuumGoal {
    pub aggressive: bool,
    pub failsafe: bool,
    pub verbose: bool,
    pub truncate: bool,
    pub skip_indexes: bool,
    pub oldest_xmin: u32,
    pub freeze_limit: u32,
    pub oldest_mxact: u32,
}

impl VacuumGoal {
    pub fn message_level(&self) -> c_int {
        if self.verbose { pg::INFO } else { pg::DEBUG2 }
    }
}

/// The numbers `pg_class` keeps for a table.
#[derive(Clone, Copy, Debug)]
pub struct VacuumStats {
    pub pages: u32,
    pub rows: f64,
    pub visible_pages: u32,
    pub frozen_pages: u32,
    pub frozen_xid: u32,
    pub min_mxid: u32,
    pub has_indexes: bool,
}

/// A table that is open and locked for one VACUUM.
#[derive(Clone, Copy, Debug)]
pub struct VacuumRel<'a> {
    rel: pg::Relation,
    strategy: pg::BufferAccessStrategy,
    open: PhantomData<&'a HostRel>,
}

/// The buffers PostgreSQL lets a VACUUM reuse, or none.
#[derive(Clone, Copy, Debug)]
pub struct VacuumStrategy<'a>(pg::BufferAccessStrategy, PhantomData<&'a HostRel>);

impl<'a> FromPg<'a> for VacuumStrategy<'a> {
    type Raw = *mut sift_pg_sys::pg::BufferAccessStrategyData;

    #[inline]
    unsafe fn from_pg(raw: Self::Raw, _: &'a CallScope) -> Result<Self, PgError> {
        Ok(Self(raw.cast(), PhantomData))
    }
}

impl<'a> FromPg<'a> for VacuumRel<'a> {
    type Raw = *mut HostRel;

    #[inline]
    unsafe fn from_pg(raw: Self::Raw, _: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: PostgreSQL keeps the table open and locked for the call.
        Ok(unsafe { Self::new(raw) })
    }
}

impl<'a> VacuumRel<'a> {
    /// # Safety
    /// The table stays open and locked for `'a`.
    pub unsafe fn new(rel: *mut HostRel) -> Self {
        Self { rel: rel.cast(), strategy: ptr::null_mut(), open: PhantomData }
    }

    pub fn with_strategy(self, VacuumStrategy(strategy, _): VacuumStrategy<'a>) -> Self {
        Self { strategy, ..self }
    }

    pub fn goal(self, VacuumOptions(params): VacuumOptions<'_>) -> Result<VacuumGoal, PgError> {
        // SAFETY: the table is open; PostgreSQL only fills the limits.
        guard(|| unsafe {
            let mut cutoffs = pg::VacuumCutoffs::new_zeroed();
            let aggressive = pg::vacuum_get_cutoffs(self.rel, ptr::from_ref(params), &raw mut cutoffs);
            VacuumGoal {
                aggressive,
                failsafe: pg::VacuumFailsafeActive || pg::vacuum_xid_failsafe_check(&raw const cutoffs),
                verbose: params.options & pg::VACOPT_VERBOSE as u32 != 0,
                truncate: params.truncate == pg::VacOptValue::VACOPTVALUE_ENABLED,
                skip_indexes: params.index_cleanup == pg::VacOptValue::VACOPTVALUE_DISABLED,
                oldest_xmin: cutoffs.OldestXmin,
                freeze_limit: cutoffs.FreezeLimit,
                oldest_mxact: cutoffs.OldestMxact,
            }
        })
    }

    pub const fn handle(self) -> &'a HostRel {
        // SAFETY: the table is open for `'a`.
        unsafe { &*self.as_raw() }
    }

    pub const fn as_raw(self) -> *mut HostRel {
        self.rel.cast()
    }

    pub fn id(self) -> u32 {
        // SAFETY: the table is open.
        unsafe { RelationGetRelid(self.rel) }
    }

    pub fn blocks(self) -> Result<u32, PgError> {
        // SAFETY: the table is open.
        guard(|| unsafe { pg::RelationGetNumberOfBlocks(self.rel) })
    }

    pub fn stats(self) -> VacuumStats {
        // SAFETY: an open relation has its pg_class row.
        let class = unsafe { &*(*self.rel).rd_rel };
        VacuumStats {
            pages: class.relpages as u32,
            rows: f64::from(class.reltuples),
            visible_pages: class.relallvisible as u32,
            #[cfg(feature = "pg17")]
            frozen_pages: 0,
            #[cfg(not(feature = "pg17"))]
            frozen_pages: class.relallfrozen as u32,
            frozen_xid: class.relfrozenxid,
            min_mxid: class.relminmxid,
            has_indexes: class.relhasindex,
        }
    }

    pub fn update_stats(self, stats: &VacuumStats) -> Result<(), PgError> {
        let (mut xid_moved, mut mxid_moved) = (false, false);
        // SAFETY: the table is open, and the two flags outlive the call.
        guard(|| unsafe {
            pg::vac_update_relstats(
                self.rel,
                stats.pages,
                stats.rows,
                stats.visible_pages,
                #[cfg(not(feature = "pg17"))]
                stats.frozen_pages,
                stats.has_indexes,
                stats.frozen_xid,
                stats.min_mxid,
                &raw mut xid_moved,
                &raw mut mxid_moved,
                false,
            );
        })
    }

    /// Tells the statistics collector that the VACUUM that began at `started` is done.
    pub fn report(self, live: u64, dead: u64, started: i64) -> Result<(), PgError> {
        let (live, dead) = (live as i64, dead as i64);
        // SAFETY: the table is open.
        guard(|| unsafe {
            #[cfg(feature = "pg19")]
            pg::pgstat_report_vacuum(self.rel, live, dead, started);
            #[cfg(not(feature = "pg19"))]
            {
                let shared = (*(*self.rel).rd_rel).relisshared;
                #[cfg(not(feature = "pg17"))]
                pg::pgstat_report_vacuum(RelationGetRelid(self.rel), shared, live, dead, started);
                #[cfg(feature = "pg17")]
                {
                    let _ = started;
                    pg::pgstat_report_vacuum(RelationGetRelid(self.rel), shared, live, dead);
                }
            }
        })
    }

    /// Whether `mxid` is newer than the `relminmxid` of the table.
    pub fn min_mxid_precedes(self, mxid: u32) -> bool {
        mxid != pg::InvalidMultiXactId && sift_abi::xid::mxid_precedes(self.stats().min_mxid, mxid)
    }

    /// Takes the lock that truncating needs, unless another session is in the way.
    pub fn try_lock_exclusive(self) -> Result<bool, PgError> {
        // SAFETY: the table is open.
        guard(|| unsafe { pg::ConditionalLockRelation(self.rel, pg::AccessExclusiveLock) })
    }

    pub fn unlock_exclusive(self) -> Result<(), PgError> {
        // SAFETY: the table is open.
        guard(|| unsafe { pg::UnlockRelation(self.rel, pg::AccessExclusiveLock) })
    }
}

/// Lets a VACUUM that must finish soon run without a cost limit, as PostgreSQL does for its own tables.
pub fn set_failsafe(active: bool, paced: bool) -> Result<(), PgError> {
    // SAFETY: both variables belong to this backend.
    guard(|| unsafe {
        pg::VacuumFailsafeActive = active;
        if active {
            pg::VacuumCostActive = false;
        } else if !paced {
            pg::VacuumUpdateCosts();
        }
    })
}

/// Waits as the cost limit of VACUUM asks, and reacts to a cancel.
pub fn vacuum_delay() -> Result<(), PgError> {
    // SAFETY: the calling backend runs the VACUUM.
    guard(|| unsafe { pg::vacuum_delay() })
}

/// The indexes of a table under VACUUM, with what PostgreSQL counted for each.
#[derive(Debug)]
pub struct VacuumIndexes<'a> {
    heap: VacuumRel<'a>,
    indexes: *mut pg::Relation,
    results: Vec<*mut pg::IndexBulkDeleteResult>,
    home: McxtRef<'a>,
}

impl<'a> VacuumIndexes<'a> {
    /// `home` holds what PostgreSQL counts for the indexes until the VACUUM ends.
    pub fn none(heap: VacuumRel<'a>, home: McxtRef<'a>) -> Self {
        Self { heap, indexes: ptr::null_mut(), results: Vec::new(), home }
    }

    pub fn open(heap: VacuumRel<'a>, home: McxtRef<'a>) -> Result<Self, PgError> {
        let (mut count, mut indexes) = (0, ptr::null_mut());
        // SAFETY: the table is open, and both results outlive the call.
        home.switch(|| {
            guard(|| unsafe { pg::vac_open_indexes(heap.rel, pg::RowExclusiveLock, &raw mut count, &raw mut indexes) })
        })?;
        Ok(Self { heap, indexes, results: vec![ptr::null_mut(); count as usize], home })
    }

    pub fn len(&self) -> usize {
        self.results.len()
    }

    pub fn is_empty(&self) -> bool {
        self.results.is_empty()
    }

    fn info(&self, at: usize, rows: f64, estimated: bool) -> pg::IndexVacuumInfo {
        assert!(at < self.results.len(), "index {at} of {}", self.results.len());
        let mut info = pg::IndexVacuumInfo::new_zeroed();
        // SAFETY: PostgreSQL opened as many indexes as there are results.
        info.index = unsafe { *self.indexes.add(at) };
        info.heaprel = self.heap.rel;
        info.estimated_count = estimated;
        info.message_level = pg::DEBUG2;
        info.num_heap_tuples = rows;
        info.strategy = self.heap.strategy;
        info
    }

    /// Deletes from one index the entries of the rows, given as block and offset, that `is_dead` names.
    pub fn delete_rows<F>(&mut self, at: usize, is_dead: &mut F) -> Result<(), PgError>
    where
        F: FnMut(u32, u16) -> bool,
    {
        unsafe extern "C-unwind" fn check<F>(row: pg::ItemPointer, is_dead: *mut c_void) -> bool
        where
            F: FnMut(u32, u16) -> bool,
        {
            // SAFETY: the index passes a live row pointer and the closure given to it below.
            let (row, is_dead) = unsafe { (*row, &mut *is_dead.cast::<F>()) };
            is_dead(u32::from(row.ip_blkid.bi_hi) << 16 | u32::from(row.ip_blkid.bi_lo), row.ip_posid)
        }
        let mut info = self.info(at, self.heap.stats().rows, true);
        let result = self.results[at];
        let is_dead = ptr::from_mut(is_dead).cast();
        // SAFETY: the index is open, and the closure outlives the call.
        self.results[at] = self
            .home
            .switch(|| guard(|| unsafe { pg::index_bulk_delete(&raw mut info, result, Some(check::<F>), is_dead) }))?;
        Ok(())
    }

    /// Lets one index tidy up after the last deletion.
    pub fn clean_up(&mut self, at: usize, rows: f64, estimated: bool) -> Result<(), PgError> {
        let mut info = self.info(at, rows, estimated);
        let result = self.results[at];
        // SAFETY: the index is open, and the result is its own.
        self.results[at] = self.home.switch(|| guard(|| unsafe { pg::index_vacuum_cleanup(&raw mut info, result) }))?;
        Ok(())
    }

    /// The index entries deleted so far.
    pub fn deleted_entries(&self) -> f64 {
        // SAFETY: each result is null or was allocated by the index for this VACUUM.
        self.results.iter().filter_map(|result| unsafe { result.as_ref() }).map(|result| result.tuples_removed).sum()
    }

    pub fn close(&mut self) -> Result<(), PgError> {
        let count = core::mem::take(&mut self.results).len() as c_int;
        // SAFETY: the indexes are open, and none is reachable any more.
        guard(|| unsafe { pg::vac_close_indexes(count, self.indexes, pg::NoLock) })
    }
}

/// Dead rows in the compact form that an index looks each of its entries up in.
#[derive(Debug)]
pub struct DeadRowSet(*mut pg::TidStore);

impl DeadRowSet {
    /// `rows` are packed as `block << 16 | offset`, in order and each once.
    pub fn new(max_bytes: usize, rows: &[u64]) -> Result<Self, PgError> {
        // SAFETY: allocates in the current memory context.
        let set = Self(guard(|| unsafe { pg::TidStoreCreateLocal(max_bytes, true) })?);
        let block = |row: &u64| (row >> 16) as u32;
        // SAFETY: only plain values are live in the body and in `add_block`.
        unsafe {
            guard_with(|pg| {
                rows.chunk_by(|a, b| block(a) == block(b)).for_each(|rows| set.add_block(pg, block(&rows[0]), rows))
            })
        }?;
        Ok(set)
    }

    fn add_block(&self, _: Pg<'_>, block: u32, rows: &[u64]) {
        let mut offsets = [0u16; pg::MaxHeapTuplesPerPage as usize];
        let offsets = &mut offsets[..rows.len()];
        offsets.iter_mut().zip(rows).for_each(|(offset, row)| *offset = *row as u16);
        // SAFETY: the set is live, and the offsets are sorted and distinct.
        unsafe { pg::TidStoreSetBlockOffsets(self.0, block, offsets.as_mut_ptr(), offsets.len() as c_int) };
    }

    pub fn contains(&self, block: u32, offset: u16) -> bool {
        let ip_blkid = pg::BlockIdData { bi_hi: (block >> 16) as u16, bi_lo: block as u16 };
        let mut row = ItemPointerData { ip_blkid, ip_posid: offset };
        // SAFETY: the set is live, and the lookup only reads the row pointer.
        unsafe { pg::TidStoreIsMember(self.0, &raw mut row) }
    }
}

impl Drop for DeadRowSet {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the set.
        unsafe { pg::TidStoreDestroy(self.0) };
    }
}

/// The phases of `pg_stat_progress_vacuum`.
#[derive(Clone, Copy, Debug)]
#[repr(i32)]
pub enum VacuumPhase {
    ScanTable = pg::PROGRESS_VACUUM_PHASE_SCAN_HEAP,
    VacuumIndexes = pg::PROGRESS_VACUUM_PHASE_VACUUM_INDEX,
    VacuumTable = pg::PROGRESS_VACUUM_PHASE_VACUUM_HEAP,
    CleanUpIndexes = pg::PROGRESS_VACUUM_PHASE_INDEX_CLEANUP,
    Truncate = pg::PROGRESS_VACUUM_PHASE_TRUNCATE,
    CleanUp = pg::PROGRESS_VACUUM_PHASE_FINAL_CLEANUP,
}

/// The row of this VACUUM in `pg_stat_progress_vacuum`. PostgreSQL removes it itself when the transaction aborts.
#[derive(Debug)]
pub struct VacuumProgress {
    blocks: i64,
}

impl VacuumProgress {
    pub fn begin(table: VacuumRel<'_>, max_dead_bytes: u64) -> Self {
        // SAFETY: the table is open; reporting progress raises no error.
        unsafe {
            let id = RelationGetRelid(table.rel);
            pg::pgstat_progress_start_command(pg::ProgressCommandType::PROGRESS_COMMAND_VACUUM, id);
        }
        let progress = Self { blocks: 0 };
        progress.phase(VacuumPhase::ScanTable);
        set(pg::PROGRESS_VACUUM_MAX_DEAD_TUPLE_BYTES, max_dead_bytes as i64);
        progress
    }

    pub fn set_blocks(&mut self, blocks: u32) {
        self.blocks = i64::from(blocks);
        set(pg::PROGRESS_VACUUM_TOTAL_HEAP_BLKS, self.blocks);
    }

    pub fn phase(&self, phase: VacuumPhase) {
        set(pg::PROGRESS_VACUUM_PHASE, phase as i64);
    }

    pub fn scanned(&self, done: i32, of: i32) {
        set(pg::PROGRESS_VACUUM_HEAP_BLKS_SCANNED, self.share(done, of));
    }

    pub fn vacuumed(&self, done: i32, of: i32) {
        set(pg::PROGRESS_VACUUM_HEAP_BLKS_VACUUMED, self.share(done, of));
    }

    fn share(&self, done: i32, of: i32) -> i64 {
        self.blocks * i64::from(done) / i64::from(of.max(1))
    }

    pub fn dead_rows(&self, rows: u64, bytes: u64, max_bytes: u64, rounds: i32) {
        set(pg::PROGRESS_VACUUM_NUM_DEAD_ITEM_IDS, rows as i64);
        set(pg::PROGRESS_VACUUM_DEAD_TUPLE_BYTES, bytes as i64);
        set(pg::PROGRESS_VACUUM_MAX_DEAD_TUPLE_BYTES, max_bytes as i64);
        set(pg::PROGRESS_VACUUM_NUM_INDEX_VACUUMS, i64::from(rounds));
    }

    pub fn indexes(&self, done: usize, of: usize) {
        set(pg::PROGRESS_VACUUM_INDEXES_TOTAL, of as i64);
        set(pg::PROGRESS_VACUUM_INDEXES_PROCESSED, done as i64);
    }

    pub fn end(&self) {
        // SAFETY: writes to the status entry of this backend.
        unsafe { pg::pgstat_progress_end_command() };
    }
}

fn set(field: c_int, value: i64) {
    // SAFETY: writes one number to the status entry of this backend.
    unsafe { pg::pgstat_progress_update_param(field, value) };
}
