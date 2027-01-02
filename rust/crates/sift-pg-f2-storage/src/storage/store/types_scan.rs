use super::types::{CPlanSnapshot, SIFT_DV_MASK_WORDS};
use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CColView, CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::{CSiftCfiltPred, CSiftF2Spans, CSiftPointCands};
use crate::f2::storage::meta::adaptive::SiftAdaptiveFilter;
use crate::f2::storage::part::prune::CF2TimeWin;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use sift_host::SiftError;
pub use sift_pg_table::common::CSiftF2ColMap;
const _: () = assert!(size_of::<CSiftF2ColMap>() == 72);
const _: () = assert!(offset_of!(CSiftF2ColMap, phys_col) == 16);
const _: () = assert!(offset_of!(CSiftF2ColMap, old_scale) == 32);
const _: () = assert!(offset_of!(CSiftF2ColMap, phys_kind) == 40);
const _: () = assert!(offset_of!(CSiftF2ColMap, missing_cell) == 64);
/// Mirror of `SiftStrCell` (16 bytes).
pub use crate::abi::sift_types::CSiftStrCell;
const _: () = assert!(size_of::<CSiftStrCell>() == 16);
pub use crate::f2::storage::abi::CSiftChunkRef;
/// Mirror of `SiftGranuleView` (64 bytes).
pub use crate::f2::storage::abi::granule::CGranuleView as CSiftGranuleView;
const _: () = assert!(size_of::<CSiftGranuleView>() == 64);
const _: () = assert!(offset_of!(CSiftGranuleView, hdr) == 16);
/// Mirror of `SiftColDeltaGranMap` (40 bytes).
pub use crate::f2::storage::col_delta::delta_reader::CSiftColDeltaGranMap;
pub use sift_pg_table::types::CSiftF2GranuleBuf;
const _: () = assert!(size_of::<CSiftColDeltaGranMap>() == 40);
/// Mirror of `SiftColDeltaPatch` (16 bytes).
pub use crate::abi::sift_types::CSiftColDeltaPatch;
const _: () = assert!(size_of::<CSiftColDeltaPatch>() == 16);
/// Mirror of `SiftPartDict` (40 bytes).
pub use crate::f2::storage::abi::base::CPartDict as CSiftPartDict;
const _: () = assert!(size_of::<CSiftPartDict>() == 40);
const _: () = assert!(offset_of!(CSiftPartDict, n) == 4);
/// Mirror of `SiftGranuleDict` (40 bytes).
pub use crate::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
const _: () = assert!(size_of::<CSiftGranuleDict>() == 40);
/// Mirror of `SiftTidBridge` (240 bytes).
pub use sift_pg_base::abi::shared_types::CSiftTidBridge;
pub use sift_pg_table::types::{CSiftDictPredCache, CSiftDynPred};
const _: () = assert!(size_of::<CSiftTidBridge>() == 240);
pub use sift_pg_table::types::CSiftTblVis;
/// Mirror of `MemoryContextCallback` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMemCtxCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut CMemCtxCallback,
}
const _: () = assert!(size_of::<CMemCtxCallback>() == 24);
/// Mirror of `RowVis` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRowVis {
    pub(crate) granule: Option<fn(&CSiftStorePart)>,
    pub(crate) row: fn(&CSiftStorePart, u16) -> Result<bool, SiftError>,
}
pub use sift_pg_table::types::CSiftStoreScanOpts;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct StoreScanCallback<F> {
    pub(super) function: Option<F>,
    pub(super) argument: *mut c_void,
}
pub type PendingLookup = StoreScanCallback<unsafe extern "C" fn(*mut c_void, u64) -> bool>;
pub(super) type Flush = StoreScanCallback<unsafe extern "C" fn(*mut c_void)>;
macro_rules! scan_callback {
    ($callback:ty) => {
        impl $callback {
            pub unsafe fn from_raw(function: *const c_void, argument: *mut c_void) -> Self {
                Self { function: unsafe { *(&raw const function).cast() }, argument }
            }
        }
    };
}
scan_callback!(PendingLookup);
scan_callback!(Flush);
#[repr(C)]
#[derive(Debug)]
pub struct CSiftStoreScan {
    pub o: *const CSiftStoreScanOpts,
    pub store: *mut CSiftF2Store,
    pub vis: *const CRowVis,
    pub cx: *mut sift_abi::HostMemCtx,
    pub live: sift_pg_sys::pg::dlist_head,
    pub cb: CMemCtxCallback,
    pub f: CSiftF2Rel,
    pub ks: sift_pg_table::types::CF2KeySet,
    pub plan: CSiftKeyPlan,
    pub tw: CF2TimeWin,
    pub tvis: CSiftTblVis,
    pub delta: *mut c_void,
    pub staged_px: *const sift_abi::HostPendingIndex,
    pub morsel: *mut CMorselPart,
    pub want: *mut bool,
    pub out_want: *mut bool,
    pub pred_want: *mut bool,
    pub psets: *mut c_void,
    pub cf: *mut CSiftCfiltPred,
    pub cf_ok: *mut bool,
    pub order: SiftAdaptiveFilter,
    pub check_cols: *mut c_int,
    pub ncheck: c_int,
    pub possible: bool,
    pub _pad0: [u8; 3],
    pub replaying: bool,
    pub _pad1: [u8; 7],
    pub offer_decided: *mut bool,
    pub offer_zones: *mut *const c_void,
    pub offer_exceptions: *mut bool,
    pub view: *const CPlanSnapshot,
    pub next: c_int,
    pub _pad2: u32,
    pub run: *mut sift_abi::PgList,
    pub pxs: *mut sift_abi::PgList,
    pub source: sift_pg_table::types::CSiftSourceCursor,
    pub pending: *mut sift_abi::HostPendingIndex,
}
const _: () = assert!(offset_of!(CSiftStoreScan, order) == 4264);
const _: () = assert!(offset_of!(CSiftStoreScan, view) == 4384);
const _: () = assert!(offset_of!(CSiftStoreScan, pxs) == 4408);
/// Mirror of `SiftPartRead` (3632 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartRead {
    pub row_mask: *const u64,
    pub gcx: *mut sift_abi::HostMemCtx,
    pub spans: CSiftF2Spans,
    pub nspans: c_int,
    pub span: c_int,
    pub g: u32,
    pub pf_span: c_int,
    pub pf_g: u32,
    pub pf_win: u32,
    pub pf_checked_g: [u32; 32],
    pub pf_checked_ans: [bool; 32],
    pub pf_nchecked: u8,
    pub pf_check_cur: u8,
    pub _pad0: [u8; 6],
    pub phys: *const i16,
    pub phys_want: *const bool,
    pub phys_pred_want: *const bool,
    pub all_phys_want: bool,
    pub has_out_only: bool,
    pub _pad1: [u8; 6],
    pub phys_preds: *mut CColPred,
    pub cf: *mut CSiftCfiltPred,
    pub cf_ok: *mut bool,
    pub leaves: *mut sift_f2_part::store::filter::SiftPruneLeaf,
    pub skip: *mut c_void,
    pub sq: *mut *mut c_void,
    pub cands: CSiftPointCands,
    pub has_cands: bool,
    pub part_pruned: bool,
    pub _pad2: [u8; 6],
    pub decided: *mut bool,
    pub exceptions: *mut bool,
    pub gb: *mut CSiftF2GranuleBuf,
    pub tids: *const u64,
    pub active: *mut c_int,
    pub nactive: c_int,
    pub _pad3: u32,
    pub views: *mut CColView,
    pub pend_hit: bool,
    pub any_dead: bool,
    pub _pad4: [u8; 6],
    pub dead: [u64; SIFT_DV_MASK_WORDS],
    pub live: [u64; SIFT_DV_MASK_WORDS],
    pub maybe: [u64; SIFT_DV_MASK_WORDS],
    pub order: *mut u32,
    pub norder: u32,
    pub next: u32,
}
const _: () = assert!(size_of::<CSiftPartRead>() == 3632);
const _: () = assert!(offset_of!(CSiftPartRead, cands) == 424);
const _: () = assert!(offset_of!(CSiftPartRead, dead) == 544);
const _: () = assert!(offset_of!(CSiftPartRead, order) == 3616);
/// Mirror of `SiftStorePart` (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStorePart {
    pub s: *mut CSiftStoreScan,
    pub node: sift_pg_sys::pg::dlist_node,
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub px: *const sift_abi::HostPendingIndex,
    pub pin: *mut CSiftF2PartPin,
    pub pin_slot: [u8; 32],
    pub remote_pf: *mut c_void,
    pub cx: *mut sift_abi::HostMemCtx,
    pub r: *mut CSiftPartRead,
    pub started: bool,
    pub has_col_delta: bool,
    pub _pad0: [u8; 6],
    pub rank: i64,
}
const _: () = assert!(size_of::<CSiftStorePart>() == 128);
const _: () = assert!(offset_of!(CSiftStorePart, rank) == 120);
pub use crate::f2::storage::root::scan::par_host::CSiftParPartRef;
const _: () = assert!(size_of::<CSiftParPartRef>() == 456);
const _: () = assert!(offset_of!(CSiftParPartRef, desc) == 16);
const _: () = assert!(offset_of!(CSiftParPartRef, part_id) == 328);
const _: () = assert!(offset_of!(CSiftParPartRef, manifest_ver) == 344);
const _: () = assert!(offset_of!(CSiftParPartRef, g_base) == 392);
const _: () = assert!(offset_of!(CSiftParPartRef, pd_head) == 408);
const _: () = assert!(offset_of!(CSiftParPartRef, cd_view_off) == 452);
#[repr(C)]
#[derive(Debug)]
pub struct CMorselPart {
    pub part: *mut CSiftStorePart,
    pub view: *const u64,
    pub cdview: Option<core::ptr::NonNull<sift_abi::handles::SiftSpool>>,
    pub cdview_buf: Option<core::ptr::NonNull<sift_table_f2::col_delta_abi::CSiftParCdViewHdr>>,
    pub e: CSiftPartitionEntry,
    pub px: *mut sift_abi::HostPendingIndex,
    pub have_px: bool,
}
sift_pg_base::from_zeros!(CMorselPart);

/// Borrowed view of an open store scan's immutable metadata and predicate tables.
pub(crate) struct ScanView<'a> {
    pub rel: &'a sift_abi::HostRel,
    pub opts: &'a CSiftStoreScanOpts,
    pub store: &'a CSiftF2Store,
    pub schema: Option<crate::f2::storage::abi::ColSchemaRef<'a>>,
    pub preds: &'a [CColPred],
    pub cf: &'a [CSiftCfiltPred],
    pub cf_ok: &'a [bool],
    pub kinds: &'a [c_int],
    pub parent: &'a [i16],
    pub leaf_attno: &'a [i16],
    pub dict_leaves: Option<&'a [bool]>,
    pub dyn_preds: &'a [CSiftDynPred],
    pub delta: Option<&'a sift_abi::handles::SiftColDeltaScan>,
    pub staged_px: Option<&'a super::op_dispatch::CSiftPendDelIndex>,
    pub snap: &'a sift_abi::HostSnap,
}

impl CSiftStoreScan {
    #[inline]
    pub(crate) fn view(&self) -> ScanView<'_> {
        unsafe {
            let opts = &*self.o;
            let store = &*self.store;
            let np = opts.npreds.max(0) as usize;
            let nc = store.ncols.max(0) as usize;
            ScanView {
                rel: &*opts.rel,
                opts,
                store,
                schema: store.schema.as_ref().map(crate::f2::storage::abi::ColSchemaRef::from_ref),
                preds: crate::guard::opt_slice(opts.preds, np),
                cf: crate::guard::opt_slice(self.cf, np),
                cf_ok: crate::guard::opt_slice(self.cf_ok, np),
                kinds: crate::guard::opt_slice(store.kinds, nc),
                parent: crate::guard::opt_slice(store.parent, nc),
                leaf_attno: crate::guard::opt_slice(store.leaf_attno, nc),
                dict_leaves: sift_pg_base::guard::some_slice(opts.dict_leaves, nc),
                dyn_preds: crate::guard::opt_slice(opts.dyn_preds, opts.ndyn_preds.max(0) as usize),
                delta: self.delta.cast::<sift_abi::handles::SiftColDeltaScan>().as_ref(),
                staged_px: self.staged_px.cast::<super::op_dispatch::CSiftPendDelIndex>().as_ref(),
                snap: &*opts.snap,
            }
        }
    }

    #[inline]
    pub(crate) fn pset(&self, pred: usize) -> &[u8] {
        let bytes = super::types::SIFT_PRED_SET_BYTES;
        unsafe { crate::guard::opt_slice(self.psets.cast::<u8>().add(pred * bytes), bytes) }
    }

    #[inline]
    pub(crate) fn pset_mut(&self, pred: usize) -> &mut [u8] {
        let bytes = super::types::SIFT_PRED_SET_BYTES;
        unsafe { crate::guard::opt_slice_mut(self.psets.cast::<u8>().add(pred * bytes), bytes) }
    }

    #[inline]
    pub(crate) fn check_cols(&self) -> &[c_int] {
        unsafe { crate::guard::opt_slice(self.check_cols, self.ncheck.max(0) as usize) }
    }

    #[inline]
    pub(crate) fn morsel_mut(&mut self) -> Option<&mut CMorselPart> {
        unsafe { self.morsel.as_mut() }
    }
}

#[inline]
pub(crate) fn store_schema(st: &CSiftF2Store) -> Option<crate::f2::storage::abi::ColSchemaRef<'_>> {
    unsafe { st.schema.as_ref().map(crate::f2::storage::abi::ColSchemaRef::from_ref) }
}

#[inline]
pub(crate) fn col_map_phys_col(map: &CSiftF2ColMap, nc: usize) -> &[i16] {
    unsafe { crate::guard::opt_slice(map.phys_col, nc) }
}

#[inline]
pub(crate) fn col_view_nulls_tags(v: &CColView, nr: usize) -> (&[bool], &[u8]) {
    unsafe { (crate::guard::opt_slice(v.isnull, nr), crate::guard::opt_slice(v.tag, nr)) }
}

/// Borrowed view of an active store part and its parent scan.
pub(crate) struct StorePartView<'a> {
    pub scan: &'a CSiftStoreScan,
    pub sv: ScanView<'a>,
    pub entry: &'a CSiftPartitionEntry,
    pub desc: &'a CSiftPartDesc,
    pub px: Option<&'a super::op_dispatch::CSiftPendDelIndex>,
    pin: Option<core::ptr::NonNull<CSiftF2PartPin>>,
    part: Option<&'a crate::f2::storage::abi::structs::CSiftPart>,
    pub col_map: Option<&'a CSiftF2ColMap>,
    pub read: &'a CSiftPartRead,
    pub cx: &'a sift_abi::HostMemCtx,
}

impl<'a> StorePartView<'a> {
    pub(crate) fn pin(&self) -> Result<&'a CSiftF2PartPin, SiftError> {
        self.pin.map(|pin| unsafe { pin.as_ref() }).ok_or_else(|| SiftError::invariant("missing store part pin"))
    }

    pub(crate) fn part(&self) -> Result<&'a crate::f2::storage::abi::structs::CSiftPart, SiftError> {
        self.part.ok_or_else(|| SiftError::invariant("missing pinned part"))
    }
}

impl CSiftStorePart {
    #[inline]
    pub(crate) fn view(&self) -> StorePartView<'_> {
        unsafe {
            let scan = &*self.s;
            let pin = self.pin.as_ref();
            StorePartView {
                scan,
                sv: scan.view(),
                entry: &*self.e,
                desc: &*self.d,
                px: self.px.cast::<super::op_dispatch::CSiftPendDelIndex>().as_ref(),
                pin: core::ptr::NonNull::new(self.pin),
                part: pin.and_then(|pin| pin.part_ptr().as_ref()),
                col_map: pin.and_then(|pin| pin.col_map.cast::<CSiftF2ColMap>().as_ref()),
                read: &*self.r,
                cx: &*self.cx,
            }
        }
    }

    #[inline]
    pub(crate) fn rel(&self) -> &sift_abi::HostRel {
        unsafe { &*(*(*self.s).o).rel }
    }

    #[inline]
    pub(crate) fn buffer(&self) -> Result<&CSiftF2GranuleBuf, SiftError> {
        unsafe { (*self.r).buffer() }
    }

    #[inline]
    pub(crate) fn read_view(&self, np: usize, nc: usize, nrows: usize) -> PartReadView<'_> {
        let pv = self.view();
        pv.read.view(np.min(pv.sv.preds.len()), nc.min(pv.sv.store.ncols.max(0) as usize), nrows)
    }

    #[inline]
    pub(crate) fn read_view_mut(&mut self, np: usize, nc: usize) -> PartReadMut<'_> {
        let pv = self.view();
        let (np, nc) = (np.min(pv.sv.preds.len()), nc.min(pv.sv.store.ncols.max(0) as usize));
        self.read_mut().view_mut(np, nc)
    }

    #[inline]
    pub(crate) fn scan_mut(&self) -> &mut CSiftStoreScan {
        unsafe { &mut *self.s }
    }

    #[inline]
    pub(crate) fn read_mut(&self) -> &mut CSiftPartRead {
        unsafe { &mut *self.r }
    }

    #[inline]
    pub(crate) fn pin_mut(&self) -> Result<&mut CSiftF2PartPin, SiftError> {
        unsafe { self.pin.as_mut() }.ok_or_else(|| SiftError::invariant(ERR_MISSING_PART_PIN))
    }
}

pub(super) const ERR_MISSING_PART_PIN: &str = "missing store part pin";

/// Borrowed immutable slices of `CSiftPartRead` for the current part/granule.
pub(crate) struct PartReadView<'a> {
    pub gb: Option<&'a CSiftF2GranuleBuf>,
    pub phys_preds: &'a [CColPred],
    pub cf: &'a [CSiftCfiltPred],
    pub decided: &'a [bool],
    pub leaves: &'a [sift_f2_part::store::filter::SiftPruneLeaf],
    pub phys: Option<&'a [i16]>,
    pub views: &'a [CColView],
    pub tids: &'a [u64],
}

/// Borrowed mutable slices of `CSiftPartRead` for the current part/granule.
pub(crate) struct PartReadMut<'a> {
    pub gb: Option<&'a mut CSiftF2GranuleBuf>,
    pub phys_preds: &'a mut [CColPred],
    pub cf: &'a mut [CSiftCfiltPred],
    pub cf_ok: &'a mut [bool],
    pub exceptions: &'a mut [bool],
    pub decided: &'a mut [bool],
    pub views: &'a mut [CColView],
}

impl CSiftPartRead {
    pub(crate) fn buffer(&self) -> Result<&CSiftF2GranuleBuf, sift_host::SiftError> {
        unsafe { self.gb.as_ref() }.ok_or_else(|| sift_host::SiftError::invariant("missing granule buffer"))
    }

    #[inline]
    pub(crate) fn order(&self) -> Option<&[u32]> {
        unsafe { sift_pg_base::guard::some_slice(self.order, self.norder as usize) }
    }

    #[inline]
    pub(crate) fn span_bounds(&self, span: usize) -> [u32; 2] {
        unsafe { *self.spans.items.add(span) }
    }

    #[inline]
    pub(crate) fn view(&self, np: usize, nc: usize, nrows: usize) -> PartReadView<'_> {
        unsafe {
            PartReadView {
                gb: self.gb.as_ref(),
                phys_preds: crate::guard::opt_slice(self.phys_preds, np),
                cf: crate::guard::opt_slice(self.cf, np),
                decided: crate::guard::opt_slice(self.decided, np),
                leaves: crate::guard::opt_slice(self.leaves, np),
                phys: sift_pg_base::guard::some_slice(self.phys, nc),
                views: crate::guard::opt_slice(self.views, nc),
                tids: crate::guard::opt_slice(self.tids, nrows),
            }
        }
    }

    #[inline]
    pub(crate) fn view_mut(&mut self, np: usize, nc: usize) -> PartReadMut<'_> {
        unsafe {
            PartReadMut {
                gb: self.gb.as_mut(),
                phys_preds: crate::guard::opt_slice_mut(self.phys_preds, np),
                cf: crate::guard::opt_slice_mut(self.cf, np),
                cf_ok: crate::guard::opt_slice_mut(self.cf_ok, np),
                exceptions: crate::guard::opt_slice_mut(self.exceptions, np),
                decided: crate::guard::opt_slice_mut(self.decided, np),
                views: crate::guard::opt_slice_mut(self.views, nc),
            }
        }
    }
}
