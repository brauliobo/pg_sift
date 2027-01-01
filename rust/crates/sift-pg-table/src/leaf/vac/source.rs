//! The parts of a partition, and what VACUUM reads from one part.

use super::VacuumTable;
use crate::common::{SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT, SIFT_H_ABORTED};
use crate::host::{
    pg_free, sift_f2_pin_unhold, sift_r3_pin_dv_granule, sift_r3_pin_granule_tids, sift_r3_pin_open, sift_source_begin,
    sift_source_close, sift_source_next, sift_xid_horizon_init, sift_xid_horizon_status,
};
use crate::leaf::{Hold, hold};
use crate::types::{
    CDvGran, CDvXmaxEntry, CGranuleDesc, CSiftF2PartPin, CSiftSourceCursor, CSiftSourcePage, CXidHorizonCache,
};
use core::ptr;
use sift_abi::ffi::CSiftRowVer;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{PgError, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::gran::chunk_api::sift_part_read_vers;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_sys::pg;
use sift_table_am::f2_vac_orch::{GranuleInserts, dv_xmax_removable, select_granule_dead_rows};

/// Reads the parts of one partition, a page at a time.
#[derive(Debug)]
pub struct EntryParts<'a> {
    table: VacuumTable<'a>,
    entry: SiftPartitionEntry,
    state: Box<(CSiftSourceCursor, CSiftSourcePage)>,
}

impl<'a> EntryParts<'a> {
    pub fn open(table: VacuumTable<'a>, entry: SiftPartitionEntry) -> Result<Self, PgError> {
        let mut state = Box::new((CSiftSourceCursor::new_zeroed(), CSiftSourcePage::new_zeroed()));
        // SAFETY: the cursor and the entry outlive the call.
        guard(|| unsafe { sift_source_begin(&raw mut state.0, &raw const entry) })?;
        Ok(Self { table, entry, state })
    }

    pub fn next(&mut self) -> Result<Option<&mut [SiftPartDesc]>, PgError> {
        let (cursor, page) = &mut *self.state;
        // SAFETY: the table is open, and the cursor belongs to this entry.
        let more = guard(|| unsafe { sift_source_next(self.table.rel.as_raw(), &raw const self.entry, cursor, page) })?;
        Ok(more.then(|| &mut page.parts[..page.n as usize]))
    }

    pub const fn cursor(&self) -> &CSiftSourceCursor {
        &self.state.0
    }

    pub fn close(mut self) -> Result<(), PgError> {
        // SAFETY: nothing reads from the cursor any more.
        guard(|| unsafe { sift_source_close(&raw mut self.state.0) })
    }
}

/// What the transactions that are not in a cache yet are, seen from one horizon.
#[derive(Debug)]
pub struct HorizonCache(Box<CXidHorizonCache>);

impl HorizonCache {
    pub fn new(horizon: u64) -> Result<Self, PgError> {
        let mut cache = Box::new(CXidHorizonCache::new_zeroed());
        // SAFETY: the cache outlives the call.
        guard(|| unsafe { sift_xid_horizon_init(&raw mut *cache, CFullTransactionId { value: horizon }) })?;
        Ok(Self(cache))
    }

    pub fn cache(&mut self) -> &mut CXidHorizonCache {
        &mut self.0
    }
}

/// A part that stays readable until it is released. After an error the pin goes with the transaction.
#[derive(Debug)]
pub struct PinnedPart<'a> {
    table: VacuumTable<'a>,
    pin: *mut CSiftF2PartPin,
}

impl<'a> PinnedPart<'a> {
    pub fn open(table: VacuumTable<'a>, part_id: u64, part: &SiftPartDesc) -> Result<Self, PgError> {
        let mut pin = ptr::null_mut();
        // SAFETY: the table is open; the resource owner of the transaction holds the pin.
        let pin = guard(|| unsafe {
            let part = ptr::from_ref(part).cast();
            sift_r3_pin_open(table.rel.as_raw(), table.store, part, part_id as u32, true, &raw mut pin)?;
            let held = sift_pg_base::pg::borrow::PgRef::from_raw(pin.cast())
                .ok_or_else(|| sift_host::SiftError::invariant("missing vacuum pin"))?;
            hold(Hold::Pin(held))?;
            Ok::<_, sift_host::SiftError>(held.as_ptr())
        })??;
        Ok(Self { table, pin: pin.cast() })
    }

    fn directory(&self) -> &[CGranuleDesc] {
        // SAFETY: the held pin retains the directory until this part is released.
        unsafe { (*self.pin).granules() }
    }

    pub fn granules(&self) -> u32 {
        self.directory().len() as u32
    }

    pub fn granule(&self, at: u32) -> &CGranuleDesc {
        &self.directory()[at as usize]
    }

    /// The rows of a granule that have a delete mark, and who deleted each of them.
    pub fn marks(&self, at: u32) -> Result<Option<(&[u16], &[CDvXmaxEntry])>, PgError> {
        let mut marks = ptr::null();
        // SAFETY: the pin keeps the marks until it is released, with as many rows as they tell.
        unsafe {
            guard(|| sift_r3_pin_dv_granule(self.table.rel.as_raw(), self.pin.cast(), at, &raw mut marks))??;
            Ok(marks.as_ref().map(|marks: &CDvGran| {
                let count = marks.ndead.max(0) as usize;
                (opt_slice(marks.rows.cast_const(), count), opt_slice(marks.xmax.cast_const(), count))
            }))
        }
    }

    /// Writes the rows of a granule that nobody can see any more to `out`, and returns how many there are.
    pub fn dead_rows(
        &self,
        at: u32,
        horizon: &mut HorizonCache,
        oldest: u32,
        out: &mut [u16],
    ) -> Result<usize, PgError> {
        let granule = self.granule(at);
        let has = |flag| granule.flags & flag != 0;
        let (frozen, single) = (has(SIFT_GDESC_ALL_FROZEN), has(SIFT_GDESC_SINGLE_XACT));
        let (marked, deleters) = self.marks(at)?.unwrap_or_default();
        // SAFETY: the pin keeps the part; `versions` has one entry for each row.
        guard(|| unsafe {
            let mut aborted = |xid| sift_xid_horizon_status(horizon.cache(), xid) == SIFT_H_ABORTED;
            let inserts = match (frozen, single) {
                (true, _) => GranuleInserts::Kept,
                (_, true) if aborted(granule.min_xid as u32) => GranuleInserts::Aborted,
                (_, true) => GranuleInserts::Kept,
                _ => GranuleInserts::PerRow,
            };
            let versions: *mut CSiftRowVer = if inserts == GranuleInserts::PerRow {
                sift_part_read_vers(
                    self.table.rel.as_raw(),
                    (*self.pin).part_ptr().cast(),
                    self.directory().as_ptr(),
                    at,
                )
            } else {
                ptr::null_mut()
            };
            let mut found = 0;
            select_granule_dead_rows(
                granule.nrows,
                inserts,
                marked,
                |mark| dv_xmax_removable(deleters[mark].xmax, oldest, |xid| pg::TransactionIdDidCommit(xid)),
                |row| aborted((*versions.add(usize::from(row))).xmin),
                |row| {
                    out[found] = row;
                    found += 1;
                },
            );
            if !versions.is_null() {
                pg_free(versions.cast());
            }
            found
        })
    }

    /// Where the table has each row of a granule, as block and offset in one number.
    pub fn row_ids(&self, at: u32, out: &mut [u64; SIFT_GRANULE_ROWS]) -> Result<(), PgError> {
        // SAFETY: `out` has room for the most rows a granule can have.
        guard(|| unsafe { sift_r3_pin_granule_tids(self.table.rel.as_raw(), self.pin.cast(), at, out.as_mut_ptr()) })??;
        Ok(())
    }

    pub fn release(self) -> Result<(), PgError> {
        // SAFETY: nothing borrows from the pin any more.
        guard(|| unsafe { sift_f2_pin_unhold(self.pin.cast()) })
    }
}
