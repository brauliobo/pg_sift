use super::*;
use crate::f2::storage::compact::xform::draft::{CSiftLineageFoldedRow, CSiftLineageGranMap, CSiftLineagePartRef};
use crate::f2::storage::compact::xform::ops::{CSiftLineageEventHdr, CSiftLineageLogHdr};
pub use sift_pg_base::abi::agg_types::CScopeMemberArrays;
use sift_pg_base::guard::opt_slice;
#[repr(C)]
#[derive(Debug)]
pub struct CParLeader {
    pub pcxt: *mut sift_pg_sys::pg::ParallelContext,
    pub aux_workers: i32,
    pub _pad0: u32,
    pub snapshot: *mut sift_abi::HostSnap,
    pub shared: *mut c_void,
    pub parts: *mut c_void,
    pub _tail: [u8; 16],
}
pub use sift_f2_wire::scope_abi_types::{CFuseHdr, CPreaggDecl, CScopeLayoutDim, CSiftScopeRoutePart, CSiftScopeSpan};
/// Exact C ABI full writable mirror of `SiftF2ScopeCfg` (3072 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeCfgFull {
    pub ord: i32,
    pub summary: sift_abi::ffi::CRelFileLocator,
    pub owner: *mut c_void,
    pub spec: *const CScopeKeyDecl,
    pub mem: *mut c_void,
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub time_unit: i64,
    pub topk: i32,
    pub _pad0: u32,
    pub dims: *mut sift_abi::PgList,
    pub measure_options: *mut sift_abi::PgList,
    pub buckets: *const CPreaggDecl,
    pub predicate: *const c_void,
    pub explicit_dims: bool,
    pub explicit_measures: bool,
    pub explicit_rings: bool,
    pub store_l0: bool,
    pub _pad1: u32,
    pub shape: crate::f2::storage::cube::core::SiftScopeShapeC,
    pub nrings: i32,
    pub ring_leaf: [i32; 3],
    pub ring_unit: [i64; 3],
    pub meas_leaf: [i32; SIFT_SCOPE_MEAS_CAP],
    pub path_meas: CSiftMeasMask,
    pub map_meas: *const CScopeMapMeasures,
    pub list_meas: *const c_void,
    pub list_slot_mask: CSiftMeasMask,
    pub dset_filter_meas: i32,
    pub _pad2: u32,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
    pub dim_leaf: [i32; 8],
    pub dim_desc: [CScopeDimDesc; 8],
    pub report_progress: bool,
    pub _pad3: [u8; 7],
    pub run: *const c_void,
}
sift_pg_base::from_zeros!(CScopeCfgFull);
impl Default for CScopeCfgFull {
    fn default() -> Self {
        Self {
            ord: 0,
            summary: Default::default(),
            owner: core::ptr::null_mut(),
            spec: core::ptr::null(),
            mem: core::ptr::null_mut(),
            member_leaf: 0,
            time_leaf: 0,
            time_unit: 0,
            topk: 0,
            _pad0: 0,
            dims: core::ptr::null_mut(),
            measure_options: core::ptr::null_mut(),
            buckets: core::ptr::null(),
            predicate: core::ptr::null(),
            explicit_dims: false,
            explicit_measures: false,
            explicit_rings: false,
            store_l0: false,
            _pad1: 0,
            shape: Default::default(),
            nrings: 0,
            ring_leaf: [0; 3],
            ring_unit: [0; 3],
            meas_leaf: [0; SIFT_SCOPE_MEAS_CAP],
            path_meas: Default::default(),
            map_meas: core::ptr::null(),
            list_meas: core::ptr::null(),
            list_slot_mask: Default::default(),
            dset_filter_meas: 0,
            _pad2: 0,
            bin_cut: [[0.0; 2]; SIFT_SCOPE_MEAS_CAP],
            dim_leaf: [0; 8],
            dim_desc: [Default::default(); 8],
            report_progress: false,
            _pad3: [0; 7],
            run: core::ptr::null(),
        }
    }
}
pub use super::SiftScopeDimDescC as CScopeDimDesc;
/// Exact C ABI mirror of `SiftScopeMapMeasures` (13320 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeMapMeasures {
    pub n: u16,
    pub built_n: u16,
    pub _pad: u32,
    pub entry: [CSiftScopeMapMeasure; SIFT_SCOPE_MEAS_CAP],
    pub slot_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
}
sift_pg_base::from_zeros!(CScopeMapMeasures);
/// C ABI mirror of `SiftScopeListMeasures`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeListMeasures {
    pub n: u16,
    pub pad: [u8; 6],
    pub entry: [CSiftScopeListMeasure; LIST_MAX],
}
sift_pg_base::from_zeros!(CSiftScopeListMeasures);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMapMeasure {
    pub slot: u16,
    pub val_leaf: u16,
    pub key_leaf: u16,
    pub key: [u8; 64],
    pub has_bins: u8,
    pub complete: u8,
    pub bin_cut: [f64; 2],
}
sift_pg_base::from_zeros!(CSiftScopeMapMeasure);
pub use sift_f2_wire::meas_mask::SiftMeasMask as CSiftMeasMask;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopePlanSynopsis {
    pub hdr: sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisHdr,
    pub top_keys: [sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey; SIFT_SCOPE_SYNOPSIS_MAX_HOT_KEYS],
}
sift_pg_base::from_zeros!(CScopePlanSynopsis);
/// An event of a lineage log. Its lists are in the memory of the log.
#[derive(Copy, Clone, Debug)]
pub struct CSiftLineageEvent {
    hdr: CSiftLineageEventHdr,
    lists: LineageLists,
    folded_columns: Option<u64>,
}
/// Where the lists of an event start. A list that the event does not have is null.
#[derive(Copy, Clone, Debug)]
pub struct LineageLists {
    pub old_parts: *const CSiftLineagePartRef,
    pub old_fold: *const u64,
    pub new_parts: *const CSiftLineagePartRef,
    pub gran_map: *const CSiftLineageGranMap,
    pub folded: *const CSiftLineageFoldedRow,
}
impl CSiftLineageEvent {
    /// # Safety
    /// Each list that is not null has as many entries as `hdr` says, and they stay as they are while this value or a
    /// copy of it is used.
    pub const unsafe fn new(hdr: CSiftLineageEventHdr, lists: LineageLists, folded_columns: Option<u64>) -> Self {
        Self { hdr, lists, folded_columns }
    }
    pub const fn header(&self) -> &CSiftLineageEventHdr {
        &self.hdr
    }
    pub fn old_parts(&self) -> &[CSiftLineagePartRef] {
        // SAFETY: `new` got a list of this length. The same holds for the lists below.
        unsafe { opt_slice(self.lists.old_parts, self.hdr.nold.into()) }
    }
    /// A digest for each old part, when the event has them.
    pub fn old_fold(&self) -> &[u64] {
        // SAFETY: as above.
        unsafe { opt_slice(self.lists.old_fold, self.hdr.nold.into()) }
    }
    pub fn new_parts(&self) -> &[CSiftLineagePartRef] {
        // SAFETY: as above.
        unsafe { opt_slice(self.lists.new_parts, self.hdr.nnew.into()) }
    }
    pub fn gran_map(&self) -> &[CSiftLineageGranMap] {
        // SAFETY: as above.
        unsafe { opt_slice(self.lists.gran_map, self.hdr.nmap.into()) }
    }
    pub fn folded(&self) -> &[CSiftLineageFoldedRow] {
        // SAFETY: as above.
        unsafe { opt_slice(self.lists.folded, usize::from(self.hdr.nfolded_del) + usize::from(self.hdr.nfolded_upd)) }
    }
    /// A filter of the columns whose changes were folded into the new parts, when it is known.
    pub const fn folded_columns(&self) -> Option<u64> {
        self.folded_columns
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLineageFoldBuf {
    pub cx: *mut HostMemCtx,
    pub rows: *mut CSiftLineageFoldedRow,
    pub n: u32,
    pub cap: u32,
    pub ndel: u32,
    pub nupd: u32,
    pub overflow: bool,
    pub pad: [u8; 7],
}
sift_pg_base::from_zeros!(CSiftLineageFoldBuf);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageLog {
    pub hdr: CSiftLineageLogHdr,
    nevents: u32,
    pad: u32,
    events: *mut CSiftLineageEvent,
    raw: *mut u8,
}
impl CSiftLineageLog {
    /// # Safety
    /// `events` is null or has `nevents` entries. They and `raw`, where their lists are, are memory of the host that
    /// stays as it is until the log is freed.
    pub const unsafe fn new(
        hdr: CSiftLineageLogHdr,
        nevents: u32,
        events: *mut CSiftLineageEvent,
        raw: *mut u8,
    ) -> Self {
        Self { hdr, nevents, pad: 0, events, raw }
    }
    pub fn events(&self) -> &[CSiftLineageEvent] {
        // SAFETY: `new` made this value, or it is all zeros.
        unsafe { opt_slice(self.events, self.nevents as usize) }
    }
    /// The memory of the events and of their lists, which is no longer the log's.
    pub fn take(&mut self) -> (*mut CSiftLineageEvent, *mut u8) {
        let log = core::mem::take(self);
        (log.events, log.raw)
    }
}
sift_pg_base::from_zeros!(CSiftLineageLog);
#[repr(C)]
#[derive(Debug)]
pub struct CScopeRouter {
    pub mask: SiftScopeReadMaskC,
    pub nparts: u32,
    pub parts_touched: u32,
    pub parts: *mut CSiftScopeRoutePart,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeStorage {
    pub base: *mut sift_abi::HostRel,
    pub summaries: *mut sift_abi::HostRel,
    pub summary_gen: u64,
    pub build: *mut sift_abi::handles::SiftDerivedBuild,
    pub publication_cost: u64,
}
impl CSiftScopeStorage {
    pub fn new(base: *mut sift_abi::HostRel, summaries: *mut sift_abi::HostRel) -> Self {
        Self { base, summaries, summary_gen: 0, build: core::ptr::null_mut(), publication_cost: 0 }
    }
}
/// Exact C ABI mirror of `SiftF2ScopeLayout` (13216 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeLayoutFull {
    pub summary_gen: u64,
    pub ring_cols: *mut c_void,
    pub topk: i32,
    pub member_col: i32,
    pub time_col: i32,
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub _pad0: u8,
    pub nmeas: i32,
    pub meas_col: [i32; SIFT_SCOPE_MEAS_CAP],
    pub meas_path: [i32; SIFT_SCOPE_MEAS_CAP],
    pub meas_key: [[u8; 64]; SIFT_SCOPE_MEAS_CAP],
    pub _pad1: u32,
    pub float_meas: CSiftMeasMask,
    pub bin_meas: CSiftMeasMask,
    pub complete_map_meas: CSiftMeasMask,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
    pub meas_scale: [i8; SIFT_SCOPE_MEAS_CAP],
    pub ndims: i32,
    pub dims: [CScopeLayoutDim; 8],
    pub nrollups: i32,
    pub rollups: [u8; 16],
    pub nlist_cubes: u16,
    pub list_cubes: [u8; 76],
    pub _pad2: [u8; 2],
}
sift_pg_base::from_zeros!(CScopeLayoutFull);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeListEnum {
    pub leaf: u16,
    pub slot: u16,
    pub val: [u8; LIST_VAL_BYTES],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeListMeasure {
    pub parent_leaf: u16,
    pub val_leaf: u16,
    pub avg_slot: u16,
    pub cnt_slot: u16,
    pub has_bins: u8,
    pub nenums: u8,
    pub pad: [u8; 2],
    pub enum_complete_mask: u32,
    pub bin_cut: [f64; 2],
    pub enums: [CSiftScopeListEnum; 12],
}
/// Exact C ABI mirror of `SiftScopeSpec` (96 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeKeyDecl {
    pub key_name: *const c_char,
    pub _pad0: [u8; 48],
    pub joined: *const c_void,
    pub _pad1: [u8; 8],
    pub cols: *const c_void,
    pub _pad2: [u8; 16],
}
/// C ABI mirror of `SiftF2ScopeFuse` (280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2ScopeFuse {
    pub heap: *mut sift_abi::HostRel,
    pub index: *mut sift_abi::HostRel,
    pub h: *mut CFuseHdr,
    pub owned: *mut *mut SiftScopePairMapC,
    pub nowned: i32,
    pub _pad0: u32,
    pub size: usize,
    pub fs: *mut sift_pg_sys::pg::FileSet,
    pub sfs: *mut sift_abi::PgSharedFileSet,
    pub dsa: *mut sift_abi::PgDsaArea,
    pub local: *mut *mut sift_abi::HostBufFile,
    pub cx: *mut sift_abi::HostMemCtx,
    pub bcx: *mut sift_abi::HostMemCtx,
    pub mem: sift_pg_base::abi::engine::CMemTracker,
    pub wb: *mut CFuseBuilder,
    pub flush_order: *mut i32,
    pub snap: *mut sift_abi::HostSnap,
    pub snap_owner: *mut sift_pg_sys::pg::ResourceOwnerData,
    pub who: i32,
    pub _pad1: u32,
    pub phase3: [u8; 32],
}
/// C ABI mirror of `FuseBuilder` (20056 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CFuseBuilder {
    pub b: *mut c_void,
    pub cfg: CScopeCfgFull,
    pub maps: CScopeMapMeasures,
    pub lists: CSiftScopeListMeasures,
    pub pm: SiftScopePairMapC,
    pub dim_plan: CScopeDimPlan,
    pub out: SiftScopeWriteC,
    pub ring_order: [u8; 24],
}
/// C ABI mirror of `SiftScopeDimPlan` (32 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeDimPlan {
    pub ndict: u32,
    pub _pad: u32,
    pub _ptrs: [u64; 3],
}
sift_pg_base::from_zeros!(CScopeDimPlan);
