//! Index scans, as their access method sees them.

use core::{marker::PhantomData, mem, ptr, ptr::NonNull};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_sys::pg::{
    self, BlockNumber, IndexScanDescData, ItemPointerData, ItemPointerSet, OffsetNumber, ScanKeyData, TIDBitmap,
};

use crate::{guard::opt_slice, zero::zero_slice};

use super::{
    IndexRel, McxtOps, McxtRef, Pg, PgError, PgOwned, RelFields, TableRel,
    entry::{CallScope, FromPg, IntoPg},
    guard,
};

fn live<T>(raw: *mut T, what: &str) -> Result<NonNull<T>, PgError> {
    NonNull::new(raw).ok_or_else(|| SiftError::invariant(format!("PostgreSQL passed no {what}")).into())
}

/// The scan that PostgreSQL passes to an access method callback.
#[derive(Debug)]
pub struct IndexScan<'a> {
    scan: NonNull<IndexScanDescData>,
    borrow: PhantomData<&'a mut IndexScanDescData>,
}

/// The scan that `ambeginscan` returns.
#[derive(Debug)]
pub struct StartedScan(NonNull<IndexScanDescData>);

impl StartedScan {
    /// Creates the descriptor with `state` behind it, in a memory context of its own: one statement can start
    /// a scan for every row. [`IndexScan::end`] drops the state, or else the memory context that is current now.
    /// The scan cannot order its rows by an operator.
    pub fn new<T: 'static>(index: &IndexRel, keys: i32, state: T) -> Result<Self, PgError> {
        // SAFETY: the index is open, and the guard catches an error of the allocations.
        let (scan, context) = guard(|| unsafe {
            let context = pg::AllocSetContextCreateInternal(
                pg::CurrentMemoryContext,
                c"index scan".as_ptr(),
                pg::ALLOCSET_SMALL_MINSIZE as usize,
                pg::ALLOCSET_SMALL_INITSIZE as usize,
                pg::ALLOCSET_SMALL_MAXSIZE as usize,
            );
            (pg::RelationGetIndexScan(index.as_ptr().cast(), keys, 0), context)
        })?;
        let scan = live(scan, "index scan")?;
        // SAFETY: the state lives until `end` or as long as the descriptor, whichever is shorter, and the
        // descriptor has room for its number of keys, which PostgreSQL leaves uninitialized.
        unsafe {
            let desc = &mut *scan.as_ptr();
            zero_slice(desc.keyData, desc.numberOfKeys.max(0) as usize);
            let context = McxtRef::from_raw(context.cast::<HostMemCtx>());
            desc.opaque = context.own(state)?.as_opaque();
        }
        Ok(Self(scan))
    }
}

impl IntoPg for StartedScan {
    type Raw = *mut IndexScanDescData;

    #[inline]
    fn into_pg(self) -> *mut IndexScanDescData {
        self.0.as_ptr()
    }
}

impl<'a> FromPg<'a> for IndexScan<'a> {
    type Raw = *mut IndexScanDescData;

    #[inline]
    unsafe fn from_pg(raw: *mut IndexScanDescData, _: &'a CallScope) -> Result<Self, PgError> {
        Ok(Self { scan: live(raw, "index scan")?, borrow: PhantomData })
    }
}

impl IndexScan<'_> {
    #[inline]
    fn desc(&self) -> &IndexScanDescData {
        // SAFETY: PostgreSQL passed a live scan that only this value uses.
        unsafe { self.scan.as_ref() }
    }

    #[inline]
    fn desc_mut(&mut self) -> &mut IndexScanDescData {
        // SAFETY: as in `desc`, and the borrow is exclusive.
        unsafe { self.scan.as_mut() }
    }

    #[inline]
    pub fn index(&self) -> Result<&IndexRel, PgError> {
        // SAFETY: a scan keeps its index open.
        unsafe { <&HostRel>::from_pg(self.desc().indexRelation, &CallScope) }?.narrow()
    }

    /// The table. A bitmap scan has none.
    #[inline]
    pub fn heap(&self) -> Result<&TableRel, PgError> {
        // SAFETY: a scan that names its table keeps it open.
        unsafe { <&HostRel>::from_pg(self.desc().heapRelation, &CallScope) }?.narrow()
    }

    pub fn keys(&self) -> &[ScanKeyData] {
        let desc = self.desc();
        // SAFETY: the scan holds this many keys, which `StartedScan::new` zeroed and `set_keys` replaces.
        unsafe { opt_slice(desc.keyData, desc.numberOfKeys.max(0) as usize) }
    }

    /// Replaces the keys, unless PostgreSQL asks to keep them.
    pub fn set_keys(&mut self, keys: NewKeys<'_>) {
        let desc = self.desc_mut();
        if !keys.first.is_null() && desc.numberOfKeys > 0 {
            // SAFETY: PostgreSQL passes as many keys as the scan was started with. They may be the same array.
            unsafe { ptr::copy(keys.first, desc.keyData, desc.numberOfKeys as usize) };
        }
    }

    /// The state from [`StartedScan::new`].
    pub fn state<T: 'static>(&mut self) -> Result<&mut T, PgError> {
        // SAFETY: only `StartedScan::new` sets the pointer, and the borrow of the scan is exclusive.
        let state = unsafe { PgOwned::<T>::from_opaque(self.desc().opaque) }?;
        state.into_mut().ok_or_else(|| SiftError::invariant("the index scan has ended").into())
    }

    /// Ends the scan: drops the state and frees its memory.
    pub fn end<T: 'static>(&mut self) -> Result<(), PgError> {
        // SAFETY: as in `state`.
        drop(unsafe { PgOwned::<T>::from_opaque(self.desc().opaque) }?.take());
        let state = mem::replace(&mut self.desc_mut().opaque, ptr::null_mut());
        // SAFETY: `StartedScan::new` made this context for the state alone, and nothing borrows it any more.
        guard(|| unsafe { pg::MemoryContextDelete(pg::GetMemoryChunkContext(state)) })
    }

    /// The row that the scan returns, and whether the executor must check the keys on it again.
    #[inline]
    pub fn set_row(&mut self, block: BlockNumber, offset: OffsetNumber, recheck: bool) {
        let desc = self.desc_mut();
        ItemPointerSet(&mut desc.xs_heaptid, block, offset);
        desc.xs_recheck = recheck;
    }

    /// Counts one search in the statistics of the index and in EXPLAIN ANALYZE.
    pub fn count_search(&mut self, _: Pg<'_>) {
        let index = self.desc().indexRelation;
        // SAFETY: the index is open, and the token shows a guard.
        unsafe { pg::pgstat_count_index_scan(index) };
        #[cfg(not(feature = "pg17"))]
        // SAFETY: the executor owns the counters while the scan runs.
        if let Some(counters) = unsafe { self.desc_mut().instrument.as_mut() } {
            counters.nsearches += 1;
        }
    }
}

/// The keys that `amrescan` receives.
#[derive(Clone, Copy, Debug)]
pub struct NewKeys<'a> {
    first: *const ScanKeyData,
    borrow: PhantomData<&'a ScanKeyData>,
}

impl<'a> FromPg<'a> for NewKeys<'a> {
    type Raw = *mut ScanKeyData;

    #[inline]
    unsafe fn from_pg(raw: *mut ScanKeyData, _: &'a CallScope) -> Result<Self, PgError> {
        Ok(Self { first: raw, borrow: PhantomData })
    }
}

/// The bitmap that `amgetbitmap` fills.
#[derive(Debug)]
pub struct TidBitmap<'a> {
    bitmap: NonNull<TIDBitmap>,
    borrow: PhantomData<&'a mut TIDBitmap>,
}

impl<'a> FromPg<'a> for TidBitmap<'a> {
    type Raw = *mut TIDBitmap;

    #[inline]
    unsafe fn from_pg(raw: *mut TIDBitmap, _: &'a CallScope) -> Result<Self, PgError> {
        Ok(Self { bitmap: live(raw, "bitmap")?, borrow: PhantomData })
    }
}

impl TidBitmap<'_> {
    #[inline]
    pub fn add_rows(&mut self, _: Pg<'_>, rows: &mut [ItemPointerData], recheck: bool) {
        // SAFETY: the bitmap is live and exclusively borrowed, and the token shows a guard.
        unsafe { pg::tbm_add_tuples(self.bitmap.as_ptr(), rows.as_mut_ptr(), rows.len() as i32, recheck) }
    }

    #[inline]
    pub fn add_page(&mut self, _: Pg<'_>, block: BlockNumber) {
        // SAFETY: as in `add_rows`.
        unsafe { pg::tbm_add_page(self.bitmap.as_ptr(), block) }
    }
}
