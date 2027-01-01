//! The parallel scans of the store formats: `StoreScans` opens them, `StoreScan` is one participant's.

use crate::abi::par::{CSiftParPartHdr, CSiftParPlan};
use crate::abi::pg_leaves::pwt_pg_entry;
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::ScanEmit;
use crate::group::abi::CSiftAggGroup;
use crate::shared::f2::scan_unit_zones::CSiftUnitZone;
use crate::shared::plan::expr_lower::CSiftAggInput;
use core::ffi::c_void;
use core::marker::PhantomData;
use core::ptr;
use sift_abi::handles::{SiftAggRows, SiftAggStarRun, SiftScopeRouter, SiftStoreQuals};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgExecutorState};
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

/// The operations of a format, in a record that C keeps a pointer to.
#[derive(Clone, Copy)]
pub struct StoreScansRef(pub &'static dyn StoreScans);

impl core::fmt::Debug for StoreScansRef {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("StoreScansRef")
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
        _page: &mut PageSink<'_>,
    ) -> Result<(), SiftError> {
        Err(SiftError::invariant("this store does not list its units in pages"))
    }

    /// Names the staged rows that are dead for the units that follow.
    fn unit_begin(&mut self, staged_dead: &'a [u64]) -> Result<(), SiftError>;

    /// Like `unit_begin`, for a listing in pages.
    fn unit_begin_stream(&mut self, _is_dead: Option<StagedDead<'a>>) -> Result<(), SiftError> {
        Err(SiftError::invariant("this store does not list its units in pages"))
    }

    /// Lets a format that keeps column deltas read those of the listing.
    fn set_cdview(&mut self, _read: CdViewRead<'a>) -> Result<(), SiftError> {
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

    /// Gives up the scan. `Closing::finish` releases what it holds.
    ///
    /// # Safety
    /// Only the owner of a scan returned by `begin` may close it, once, after its last use.
    unsafe fn end(&'a mut self) -> Closing;
}

/// The release of a scan that its opener gave up. It frees the scan, so it runs when no reference to it is left.
#[must_use]
#[derive(Debug)]
pub struct Closing {
    release: unsafe fn(*mut u8) -> Result<(), SiftError>,
    scan: *mut u8,
}

impl Closing {
    /// # Safety
    /// `release` takes `scan`, and nothing else uses `scan` after this.
    pub unsafe fn new(release: unsafe fn(*mut u8) -> Result<(), SiftError>, scan: *mut u8) -> Self {
        Self { release, scan }
    }

    pub fn finish(self) -> Result<(), SiftError> {
        // SAFETY: the contract of `new`.
        unsafe { (self.release)(self.scan) }
    }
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

/// A unit of a listing: the header of a record that the format that listed it reads whole.
#[derive(Clone, Copy, Debug)]
pub struct ParUnit<'a> {
    header: *const CSiftParPartHdr,
    life: PhantomData<&'a CSiftParPartHdr>,
}

impl<'a> ParUnit<'a> {
    /// # Safety
    /// `header` starts a unit record of the listing that the reading scan made, and lives for `'a`.
    pub unsafe fn new(header: *const CSiftParPartHdr) -> Self {
        Self { header, life: PhantomData }
    }

    pub fn as_ptr(self) -> *const CSiftParPartHdr {
        self.header
    }
}

pub type PageSink<'p> = dyn FnMut(&dyn UnitZones, &CSiftParPlan) -> Result<(), SiftError> + 'p;
pub type PageFn = unsafe extern "C" fn(*mut c_void, *const CSiftParPlan);

struct PageTarget<'t, 'p> {
    zones: *const (dyn UnitZones + 't),
    page: &'t mut PageSink<'p>,
}

unsafe extern "C" fn page_entry(arg: *mut c_void, page: *const CSiftParPlan) {
    // SAFETY: `arg` is the target that `with_page_fn` passes, and a lister gives a page between its writes.
    unsafe {
        pwt_pg_entry(|| {
            let target = &mut *arg.cast::<PageTarget<'_, '_>>();
            (target.page)(&*target.zones, &*page)
        })
    };
}

/// Runs `list` with the function and the argument that give each page to `page`, which reads the zones of `zones`.
///
/// # Safety
/// `zones` is the scan that lists, and it is not written to while it gives a page.
pub unsafe fn with_page_fn<'t, T>(
    zones: *const (dyn UnitZones + 't),
    page: &'t mut PageSink<'_>,
    list: impl FnOnce(PageFn, *mut c_void) -> T,
) -> T {
    let mut target = PageTarget { zones, page };
    list(page_entry, ptr::from_mut(&mut target).cast())
}

/// Tells whether a staged row is dead.
#[derive(Clone, Copy, Debug)]
pub struct StagedDead<'a> {
    pub is_dead: unsafe extern "C" fn(*mut c_void, u64) -> bool,
    arg: *mut c_void,
    life: PhantomData<&'a ()>,
}

impl<'a> StagedDead<'a> {
    /// # Safety
    /// `arg` is what `is_dead` takes, for `'a`.
    pub unsafe fn new(is_dead: unsafe extern "C" fn(*mut c_void, u64) -> bool, arg: *mut c_void) -> Self {
        Self { is_dead, arg, life: PhantomData }
    }

    pub fn arg(self) -> *mut c_void {
        self.arg
    }
}

/// Reads the column deltas that a listing keeps.
#[derive(Clone, Copy, Debug)]
pub struct CdViewRead<'a> {
    pub read: unsafe extern "C" fn(*mut c_void, u32, *mut HostMemCtx) -> *mut c_void,
    arg: *mut c_void,
    life: PhantomData<&'a ()>,
}

impl<'a> CdViewRead<'a> {
    /// # Safety
    /// `arg` is what `read` takes, for `'a`.
    pub unsafe fn new(
        read: unsafe extern "C" fn(*mut c_void, u32, *mut HostMemCtx) -> *mut c_void,
        arg: *mut c_void,
    ) -> Self {
        Self { read, arg, life: PhantomData }
    }

    pub fn arg(self) -> *mut c_void {
        self.arg
    }
}
