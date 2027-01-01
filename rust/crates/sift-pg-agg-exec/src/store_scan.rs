//! The parallel scans of the store formats: `StoreScans` opens them, `StoreScan` is one participant's.

use crate::abi::par::{CSiftParPartHdr, CSiftParPlan};

use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::{PageFn, ScanEmit, StagedDeadFn};
use crate::group::abi::CSiftAggGroup;
use crate::shared::f2::scan_unit_zones::CSiftUnitZone;
use crate::shared::plan::expr_lower::CSiftAggInput;
use core::ffi::c_void;
use core::marker::PhantomData;
use core::ptr::NonNull;
use sift_abi::handles::{SiftAggRows, SiftAggStarRun, SiftScopeRouter, SiftStoreQuals};
use sift_abi::{HostRel, HostSnap, PgExecutorState};
use sift_host::SiftError;
use sift_pg_sys::pg::ScanKeyData;

/// The parallel scan operations of one store format.
pub trait StoreScans: Sync {
    /// Opens a participant's scan in the current memory context.
    fn begin<'a>(&self, args: ScanArgs<'a>) -> Result<&'a mut dyn StoreScan<'a>, SiftError>;

    /// Whether the scans of this format read the bounds of their granules.
    fn has_zones(&self) -> bool {
        false
    }

    /// `Some` when the format lists its units in pages: the least size of a page.
    fn window_bytes(&self) -> Option<Result<usize, SiftError>> {
        None
    }

    /// Whether `source_plan` lists the units of a source that is not open yet.
    fn has_source_plan(&self) -> bool {
        false
    }

    fn source_plan(
        &self,
        _estate: &PgExecutorState,
        _input: &CSiftAggInput,
        _out: &mut CSiftParPlan,
    ) -> Result<(), SiftError> {
        Err(SiftError::invariant("this store lists no units before a scan"))
    }
}

/// The bounds of the granules of a listing, which a scan reads also while it lists.
pub trait UnitZones {
    fn has_zones(&self) -> bool {
        false
    }

    /// Fills the bounds of column `attno` for each granule of `plan`, and returns whether the store has them.
    ///
    /// # Safety
    /// `plan` is a listing of this scan, and `out` has room for each of its granules.
    unsafe fn zones(&self, _plan: &CSiftParPlan, _attno: i16, _out: &mut [CSiftUnitZone]) -> Result<bool, SiftError> {
        Ok(false)
    }
}

pub trait StoreScan<'a>: UnitZones + core::fmt::Debug {
    /// Lists the units that `router` leaves, all of them without one.
    fn plan(&mut self, router: Option<&SiftScopeRouter>, out: &mut CSiftParPlan) -> Result<(), SiftError>;

    /// Lists the units in pages of at most `window` bytes and gives each to `page`.
    fn plan_stream(
        &mut self,
        _router: Option<&SiftScopeRouter>,
        _window: usize,
        _page: ScanCallback<'_, PageFn>,
    ) -> Result<(), SiftError> {
        Err(SiftError::invariant("this store does not list its units in pages"))
    }

    /// Names the staged rows that are dead for the units that follow.
    fn unit_begin(&mut self, staged_dead: &'a [u64]) -> Result<(), SiftError>;

    /// Like `unit_begin`, for a listing in pages.
    fn unit_begin_stream(&mut self, _is_dead: Option<ScanCallback<'a, StagedDeadFn>>) -> Result<(), SiftError> {
        Err(SiftError::invariant("this store does not list its units in pages"))
    }

    /// Lets a format that keeps column deltas read those of the listing.
    fn set_cdview(&mut self, _spool: core::ptr::NonNull<sift_abi::handles::SiftSpool>) -> Result<(), SiftError> {
        Ok(())
    }

    /// Reads `n` granules of `unit` from `first`, into `into` unless the scan hands its rows elsewhere.
    fn unit(
        &mut self,
        into: Option<&mut CSiftAggGroup>,
        unit: ParUnit<'_>,
        first: u32,
        n: u32,
    ) -> Result<(), SiftError>;

    fn unmatched(&mut self) -> Result<(), SiftError> {
        Ok(())
    }

    /// Finishes the scan before the opener releases its allocation.
    fn end(&'a mut self) -> Result<(), SiftError>;
}

/// What a scan is opened with.
pub struct ScanArgs<'a> {
    pub spec: &'a CSiftAggSpec,
    pub heap: Option<&'a HostRel>,
    pub index: Option<&'a HostRel>,
    pub keys: &'a [ScanKeyData],
    pub quals: Option<&'a SiftStoreQuals>,
    pub snap: Option<&'a HostSnap>,
    /// Counted while the scan runs; the opener reads it between the calls.
    pub stats: *mut CSiftAggScanStats,
    pub star: Option<&'a SiftAggStarRun>,
    pub rows: Option<&'a SiftAggRows>,
    pub emit: Option<(ScanEmit, *mut c_void)>,
}

impl core::fmt::Debug for ScanArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ScanArgs")
    }
}

/// A header at the beginning of a complete listing record.
#[derive(Clone, Copy, Debug)]
pub struct ParUnit<'a> {
    header: NonNull<CSiftParPartHdr>,
    life: PhantomData<&'a CSiftParPartHdr>,
}

impl<'a> ParUnit<'a> {
    /// # Safety
    /// The full record belongs to the reading scan and lives for `'a`.
    pub unsafe fn new(header: NonNull<CSiftParPartHdr>) -> Self {
        Self { header, life: PhantomData }
    }

    pub fn header(self) -> NonNull<CSiftParPartHdr> {
        self.header
    }
}

/// A callback and the opaque argument that its provider keeps alive.
#[derive(Clone, Copy, Debug)]
pub struct ScanCallback<'a, F> {
    function: F,
    arg: *mut c_void,
    life: PhantomData<&'a ()>,
}

impl<'a, F> ScanCallback<'a, F> {
    /// # Safety
    /// The function accepts this argument for the entire lifetime of the callback.
    pub unsafe fn new(function: F, arg: *mut c_void) -> Self {
        Self { function, arg, life: PhantomData }
    }

    pub fn parts(self) -> (F, *mut c_void) {
        (self.function, self.arg)
    }
}
