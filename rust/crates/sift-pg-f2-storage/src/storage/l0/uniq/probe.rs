//! Finds the row that has the key of another one.

use crate::f2::storage::col_delta::CF2KeyRange;
use crate::f2::storage::l0::ops::stage_exports::sift_r3_stage_flush;
use crate::f2::storage::l0::uniq::key::UniqueKeyValues;
use crate::f2::storage::l0::uniq::parts::without_parts;
use crate::f2::storage::l0::uniq::plan::UniquePlan;
use crate::f2::storage::l0::uniq::row::{
    DirtySnapshot, KeyReader, KeyRows, RunningXact, Seen, TableFetch, UniqueKeyScan, Versions,
};
use crate::f2::storage::l0::uniq::shm::{sift_uniq_shm_release, uniq_shm_probe};
use crate::f2::storage::l0::uniq::slab::without_slabs;
use crate::f2::storage::l0::uniq::{CItemPointerData, CUniqHit, CUniqKey, SIFT_UNIQ_HITS};
use crate::f2::storage::root::cache::cache_meta_shm;
use core::ptr;
use sift_abi::{HostIndexScan, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgMemCtx, RelFields as _, guard, xact};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{self, IndexScanDescData, SnapshotType};

/// Another row with the same key.
#[derive(Clone, Copy)]
pub(super) enum Conflict {
    None,
    Live,
    /// The transaction decides. `staged` when the row is not in the index yet.
    Running {
        xact: RunningXact,
        at: CItemPointerData,
        staged: bool,
    },
}

/// The key of a row and what the filters and the registry keep of it.
pub(super) struct Probed<'a> {
    pub(super) rows: KeyRows<'a>,
    pub(super) key: UniqueKeyValues<'a>,
    pub(super) registered: CUniqKey,
}

/// The published rows that can have the key, before a look at the slabs.
pub(super) struct Published<'m> {
    plan: UniquePlan<'m>,
    range: CF2KeyRange,
    version: (u64, u64),
}

/// The new rows of running transactions with the key. A transaction with many of them writes them to the index first.
fn staged_hits(index: &HostRel, key: &CUniqKey) -> Result<Vec<CUniqHit>, SiftError> {
    let hits = uniq_shm_probe(key)?;
    if hits.iter().filter(|hit| xact::xid_is_current(hit.xid)).count() <= SIFT_UNIQ_HITS as usize {
        return Ok(hits);
    }
    spill(index)?;
    uniq_shm_probe(key)
}

/// Writes the new rows of this transaction to the index.
pub(super) fn spill(index: &HostRel) -> Result<(), SiftError> {
    // SAFETY: the index is open.
    unsafe { sift_r3_stage_flush(index.as_ptr())? };
    sift_uniq_shm_release(&index.locator());
    Ok(())
}

impl<'a> Probed<'a> {
    pub(super) fn new(rows: KeyRows<'a>, key: UniqueKeyValues<'a>) -> Result<Self, SiftError> {
        let registered = key.registered(rows.index.locator(), key.hash()?)?;
        Ok(Self { rows, key, registered })
    }

    /// The published rows that can have the key. With `cover` it reads the keys of parts that have no filter yet.
    pub(super) fn published<'m>(&self, cover: bool, memory: McxtRef<'m>) -> Result<Published<'m>, SiftError> {
        let (rows, keys) = (&self.rows, self.key.scan_keys()?);
        let mut range: CF2KeyRange = FromZeros::new_zeroed();
        let to = &mut range;
        // SAFETY: the index is open and the keys are complete.
        guard(|| unsafe {
            *to = (crate::host::bindings().agg.sift_f2_scan_lead_range)(
                rows.index.as_ptr(),
                keys.as_ptr().cast(),
                keys.len() as i32,
            );
        })?;
        let plan = UniquePlan::current(rows.index, Some(&range), memory)?;
        let narrow = without_parts(rows, plan, &plan.reach(&range), self.registered.fp64, cover, memory)?;
        Ok(Published { plan: narrow, range, version: plan.version() })
    }

    fn with_slabs<'m>(&self, found: &Published<'m>, memory: McxtRef<'m>) -> Result<UniquePlan<'m>, SiftError> {
        without_slabs(&self.rows, found.plan, &found.range, self.registered.fp64, memory)
    }

    fn staged_conflict(&self, own: CItemPointerData) -> Result<Conflict, SiftError> {
        let hits = staged_hits(self.rows.index, &self.registered)?;
        if hits.is_empty() {
            return Ok(Conflict::None);
        }
        let (dirty, mut fetch) = (DirtySnapshot::new(), TableFetch::new(self.rows.table)?);
        for hit in hits {
            let mut versions = Versions::new(hit.tid);
            while let Some(row) = fetch.next(&mut versions, Seen::Dirty(&dirty))? {
                let at = row.tid();
                if at != own && (!hit.external || self.rows.with_key(&row, |key| key.equals(&self.key))?) {
                    return Ok(Conflict::of(&dirty, at, true));
                }
            }
        }
        Ok(Conflict::None)
    }

    fn published_conflict(&self, own: CItemPointerData, plan: UniquePlan<'_>) -> Result<Conflict, SiftError> {
        if plan.is_empty() {
            return Ok(Conflict::None);
        }
        let (dirty, keys) = (DirtySnapshot::new(), self.key.scan_keys()?);
        let mut scan = UniqueKeyScan::new(&self.rows, plan, &keys, &dirty)?;
        while let Some(row) = scan.next()? {
            let at = row.tid();
            if at != own && self.rows.with_key(&row, |key| key.equals(&self.key))? {
                return Ok(Conflict::of(&dirty, at, false));
            }
        }
        Ok(Conflict::None)
    }

    /// Another row than `own` with the key. `found` was read before the caller locked the key.
    pub(super) fn conflict<'m>(
        &self,
        own: CItemPointerData,
        found: Published<'m>,
        memory: McxtRef<'m>,
    ) -> Result<Conflict, SiftError> {
        let staged = self.staged_conflict(own)?;
        if !matches!(staged, Conflict::None) {
            return Ok(staged);
        }
        let now = cache_meta_shm(self.rows.index)?;
        let same = (now.manifest_version, now.scope_dir_gen) == found.version;
        let found = if same { found } else { self.published(false, memory)? };
        self.published_conflict(own, self.with_slabs(&found, memory)?)
    }
}

impl Conflict {
    fn of(dirty: &DirtySnapshot, at: CItemPointerData, staged: bool) -> Self {
        dirty.running().map_or(Self::Live, |xact| Self::Running { xact, at, staged })
    }
}

/// What a dirty scan for a whole key of a unique index has to read.
#[derive(Debug)]
pub struct UniqLookup<'a> {
    pub plan: UniquePlan<'a>,
    /// The rows that are not in the index yet.
    pub hits: Vec<CUniqHit>,
}

/// The rows that a dirty scan for one whole key has to read, or `None` for another scan.
///
/// # Safety
/// The scan is open and has its keys.
pub unsafe fn unique_lookup<'a>(
    scan: &HostIndexScan,
    memory: McxtRef<'a>,
) -> Result<Option<UniqLookup<'a>>, SiftError> {
    // SAFETY: the scan is open, and so are its relations.
    let (scan, index, table) = unsafe {
        let scan = &*scan.as_ptr().cast::<IndexScanDescData>();
        let (index, table) = (scan.indexRelation.cast::<HostRel>(), scan.heapRelation.cast::<HostRel>());
        (scan, index.as_ref(), table.as_ref())
    };
    let (Some(index), Some(table)) = (index, table) else { return Ok(None) };
    // SAFETY: a snapshot of a scan lives as long as the scan.
    let is_dirty =
        unsafe { scan.xs_snapshot.as_ref() }.is_some_and(|s| s.snapshot_type == SnapshotType::SNAPSHOT_DIRTY);
    let Some(shape) = index.index().filter(|shape| shape.unique && shape.keys == scan.numberOfKeys as usize) else {
        return Ok(None);
    };
    if !is_dirty || scan.xs_want_itup {
        return Ok(None);
    }
    // SAFETY: a scan has as many keys as it says.
    let keys = unsafe { opt_slice(scan.keyData, shape.keys) };
    let is_whole = |(at, key): (i16, &pg::ScanKeyData)| {
        key.sk_attno == at && i32::from(key.sk_strategy) == pg::BTEqualStrategyNumber
    };
    if !(1..).zip(keys).all(is_whole) {
        return Ok(None);
    }
    let nulls: Vec<bool> = keys.iter().map(|key| key.sk_flags & pg::SK_ISNULL as i32 != 0).collect();
    let values: Vec<_> = keys.iter().zip(&nulls).map(|(key, null)| if *null { 0 } else { key.sk_argument }).collect();
    // SAFETY: the current context outlives this call.
    let own = PgMemCtx::growing(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift unique lookup")?;
    let reader = KeyReader::open(index, own.mcxt())?;
    // SAFETY: the scan compares the columns of the key with values of their types.
    let key = unsafe { reader.key.values(values.as_ptr(), nulls.as_ptr()) };
    if key.is_free() {
        return Ok(None);
    }
    let probed = Probed::new(reader.rows(index, table)?, key)?;
    let hits = staged_hits(index, &probed.registered)?;
    let plan = probed.with_slabs(&probed.published(true, memory)?, memory)?;
    Ok(Some(UniqLookup { plan, hits }))
}
