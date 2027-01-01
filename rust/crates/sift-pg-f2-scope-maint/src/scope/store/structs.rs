use super::caches::CSiftScopeSpan;
use super::scratch::{CubeRows, GranuleCache, HeaderBatch, MemberRows, ScopeCx};
use super::sibling_preagg_rt::CPreaggPart;
use super::slot_abi::{CCachedSlabRef, CChainStamp, CSiftZone};
use super::types::{CGenMap, CManifestRead};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeGranSourceC, SiftScopeMetaC, SiftScopeMonthTableC,
    SiftScopeNeedMaskC, SiftScopeReadMaskC, SiftScopeRowsFullC, SiftScopeShapeC,
};
use crate::f2::scope::common::SIFT_F2S_EXCL_SLOTS;
use crate::scope::store::cfg::structs::{CF2Store, CRowBuf, CScopeCfgFull};
use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::shared::{CSiftPartTailView, CXidCache};
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use sift_abi::HostMemCtx;
use sift_abi::ffi::{CRelFileLocator, CSiftGranuleDesc};
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, held};
use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::{CSiftColDeltaPartMap, CSiftF2Store};
use std::ptr::NonNull;
/// One open scope summary.
pub struct ScopeHandle {
    pub(crate) patched_leaves: *const bool,
    pub(crate) summary: *mut c_void,
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) cx: *mut sift_abi::HostMemCtx,
    pub(crate) ord: i32,
    pub(crate) meta: SiftScopeMetaC,
    pub(crate) changed: *mut i64,
    pub(crate) nchanged: u32,
    pub(crate) parts: *mut CScopeParts,
    pub(crate) source: SiftScopeGranSourceC,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) max_part_gen: u64,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) member_leaf: i32,
    pub(crate) dset_filter_meas: i32,
    pub(crate) nrings: i32,
    pub(crate) ring_col: [i32; 4],
}
impl core::fmt::Debug for ScopeHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ScopeHandle").field("ord", &self.ord).finish_non_exhaustive()
    }
}
/// The rows of one granule that the summary does not count.
#[derive(Copy, Clone)]
pub(crate) struct CScopeExcl {
    pub slot: i32,
    pub g: u32,
    pub for_summary: bool,
    pub view: i32,
    pub n: u32,
    pub rows: *mut u16,
}
/// One part of the scope, with what the statement has read of it.
pub(crate) struct CScopeSlot {
    pub part_gen: u64,
    pub part_id: u64,
    pub d: CSiftPartDesc,
    pub base: u32,
    pub ng: u32,
    pub phys_first: u32,
    pub part: Cell<*mut sift_pg_col::host::types::CSiftPart>,
    pub map: Cell<Option<core::ptr::NonNull<sift_pg_table::common::CSiftF2ColMap>>>,
    pub map_read: Cell<bool>,
    pub gdir: Cell<*mut CSiftGranuleDesc>,
    pub zones: Cell<*mut *mut CSiftZone>,
    pub excl_zones: Cell<*mut CSiftZone>,
    pub excl_all_null: Cell<bool>,
    pub dirty: bool,
    pub dv: Cell<*mut CScopeDv>,
    pub dv_stream_len: Cell<u32>,
    pub dv_read: Cell<bool>,
    pub dv_stamp_read: Cell<bool>,
    pub dv_stamp: Cell<CChainStamp>,
    pub bridge_dead: *const c_void,
    pub px: Cell<*const c_void>,
    pub tix: Cell<Option<NonNull<[sift_abi::ffi::CSiftTidIndexEntry]>>>,
    pub px_gran: Cell<Option<NonNull<[u32]>>>,
    pub px_gran_built: Cell<bool>,
    pub unseen: Cell<bool>,
    pub px_lazy: Cell<bool>,
    pub partition: Cell<i32>,
    pub pruned: Cell<bool>,
    pub replaced: Cell<*mut u64>,
    pub nreplaced: Cell<u32>,
    pub map_code_known: Cell<CSiftMeasMask>,
    pub map_code: [Cell<i32>; 128],
    pub map_codes: Cell<Option<NonNull<super::map_cells::CMapDispatch>>>,
    pub exc: Cell<Option<core::ptr::NonNull<[CVariantExcSummary]>>>,
    pub preagg: Cell<*const CPreaggPart>,
    pub preagg_read: Cell<bool>,
    pub scan: *mut c_void,
    pub window: *mut sift_abi::HostMemCtx,
    pub first: Cell<u32>,
    pub count: Cell<u32>,
    pub end: Cell<u32>,
}
/// What a decoded span holds.
#[derive(Copy, Clone, Debug)]
pub(crate) struct CScopeSpanMask {
    pub span: CSiftScopeSpan,
    pub mask: SiftScopeReadMaskC,
}
#[derive(Debug, Default)]
pub(crate) struct ScopeKeySlice<T>(Cell<Option<NonNull<[T]>>>);
impl<T> ScopeKeySlice<T> {
    pub(crate) fn count(&self) -> u32 {
        self.len() as u32
    }
    pub(crate) fn clear(&self) {
        self.0.set(None)
    }
    /// # Safety
    /// Both the new slice and any previous slice must stay readable until the scope closes.
    pub(crate) unsafe fn set(&self, at: *const T, n: u32) {
        self.0.set(NonNull::new(at.cast_mut()).map(|p| NonNull::slice_from_raw_parts(p, n as usize)));
    }
    pub(crate) fn raw(&self) -> *const T {
        self.0.get().map_or(core::ptr::null(), |s| s.as_ptr().cast::<T>())
    }
}
impl<T> core::ops::Deref for ScopeKeySlice<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: the scope holds every slice installed by set.
        self.0.get().map_or(&[], |s| unsafe { s.as_ref() })
    }
}
/// The parts of one scope that a statement reads, with what it has read of them.
pub struct CScopeParts {
    pub(crate) predicate: *const crate::scope::store::pg::pred::ScopePredicate,
    rel: Option<NonNull<sift_abi::HostRel>>,
    pub(crate) locator: CRelFileLocator,
    pub(crate) rel_hash: u32,
    store: Option<NonNull<CSiftF2Store>>,
    cfg: Option<NonNull<CScopeCfgFull>>,
    pub(crate) s: *mut CScopeSlot,
    pub(crate) n: Cell<i32>,
    pub(crate) nadd: i32,
    pub(crate) cap: i32,
    pub(crate) any_dirty: bool,
    pub(crate) bridged: bool,
    pub(crate) bridge_rows: u32,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) gcx: ScopeCx,
    pub(crate) xcx: ScopeCx,
    pub(crate) scx: ScopeCx,
    pub(crate) dcx: ScopeCx,
    pub(crate) dead_rows: Cell<*mut *mut SiftScopeRowsFullC>,
    pub(crate) stride_rows: GranuleCache<(i32, u32), SiftScopeRowsFullC>,
    pub(crate) gen_map: Cell<CGenMap>,
    pub(crate) gen_map_n: Cell<i32>,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) pm: Cell<*mut crate::cube::abi::SiftScopePairMapC>,
    pub(crate) pm_object: Cell<*mut c_void>,
    pub(crate) pair_unknown: ScopeKeySlice<i64>,
    pub(crate) pair_changed: ScopeKeySlice<i64>,
    pub(crate) meta: *const SiftScopeMetaC,
    pub(crate) absorbed: *mut c_void,
    pub(crate) absorbed_old: Option<NonNull<crate::cube::abi::SiftScopeAbsorbedC>>,
    pub(crate) view: Cell<i32>,
    pub(crate) dim_plan: Cell<*const super::abi::CScopeDimPlan>,
    pub(crate) keys: ScopeKeySlice<i64>,
    pub(crate) changed: ScopeKeySlice<i64>,
    pub(crate) key_edits: ScopeKeySlice<crate::cube::abi::SiftScopeDirtyC>,
    pub(crate) membership_epoch: u64,
    pub(crate) pair_gen: u64,
    pub(crate) all: Cell<SiftScopeCubeAccC>,
    pub(crate) months: Cell<SiftScopeMonthTableC>,
    pub(crate) days: Cell<SiftScopeDayTableC>,
    pub(crate) cube_live: Cell<bool>,
    pub(crate) last_rows: GranuleCache<(u32, i32), CubeRows>,
    pub(crate) member_rows: GranuleCache<u32, MemberRows>,
    pub(crate) batch_cx: ScopeCx,
    pub(crate) batch: Cell<HeaderBatch>,
    pub(crate) batch_mem: *mut CMemTracker,
    pub(crate) build: *mut crate::cube::abi::RustScopeBuild,
    pub(crate) meta_dual_excl: bool,
    pub(crate) meta_excl_covered: bool,
    pub(crate) need_summary_excl: bool,
    pub(crate) path_meas: CSiftMeasMask,
    pub(crate) map_meas: CSiftMeasMask,
    pub(crate) map_strings: Cell<Option<NonNull<super::map_cells::CMapDispatch>>>,
    pub(crate) sibling_preagg: *mut c_void,
    pub(crate) list_meas: CSiftMeasMask,
    pub(crate) need_complete_maps: bool,
    pub(crate) need: SiftScopeNeedMaskC,
    pub(crate) added_span: CSiftScopeSpan,
    pub(crate) keys_mask: [Cell<CScopeSpanMask>; 2],
    pub(crate) keys_mask_next: Cell<u32>,
    pub(crate) excl_leaf: i32,
    pub(crate) xcache: [Cell<CScopeExcl>; SIFT_F2S_EXCL_SLOTS],
    pub(crate) xscratch: Cell<*mut u16>,
    pub(crate) xc: Cell<CXidCache>,
    pub(crate) added: Cell<*mut CScopeRowSet>,
    pub(crate) gone: Cell<*mut CScopeRowSet>,
    pub(crate) gone_cx: ScopeCx,
    pub(crate) gone_span: Cell<CSiftScopeSpan>,
    pub(crate) gone_loaded: Cell<CSiftScopeSpan>,
    pub(crate) gone_many: Cell<bool>,
    pub(crate) cd_cx: ScopeCx,
    pub(crate) cd_slot: Cell<*const CScopeSlot>,
    pub(crate) cd: Cell<*mut CSiftColDeltaPartMap>,
    pub(crate) live_overlay: Cell<bool>,
    pub(crate) read_slab: Cell<*mut bool>,
    pub(crate) has_replacements: Cell<bool>,
    pub(crate) patched_leaves: Cell<*mut bool>,
    pub(crate) moved: Cell<*mut c_void>,
    pub(crate) tails: *const CSiftPartTailView,
    pub(crate) mr: CManifestRead,
    pub(crate) part_id_map: CGenMap,
    pub(crate) px_part: *mut *const c_void,
    pub(crate) px_built: *mut bool,
    pub(crate) gone_read: Cell<bool>,
    pub(crate) live_sig_ready: Cell<bool>,
    pub(crate) live_dv_sig: Cell<u64>,
    pub(crate) live_all_settled: Cell<bool>,
    pub(crate) live_settled_after: Cell<u64>,
    pub(crate) lazy_v3: bool,
    pub(crate) lazy_old: *const SiftScopeMetaC,
    pub(crate) lazy_loaded: *mut bool,
    pub(crate) slot_order: *mut i32,
    pub(crate) lazy_extra_rows: u64,
}
impl CScopeSlot {
    /// The granules `base..base + ng` of the scope, which the part holds from `phys_first` on.
    pub(crate) fn new(d: &CSiftPartDesc, part_id: u64, base: u32, ng: u32, phys_first: u32) -> Self {
        Self { part_gen: d.part_gen, part_id, d: *d, base, ng, phys_first, ..Self::new_zeroed() }
    }
}
impl CScopeParts {
    pub(crate) unsafe fn bind_relation(&mut self, rel: &sift_abi::HostRel) {
        self.rel = Some(NonNull::from(rel));
    }
    pub(crate) fn owner(&self) -> &sift_abi::HostRel {
        unsafe { self.cfg().owner.cast::<sift_abi::HostRel>().as_ref() }.unwrap_or_else(|| self.relation())
    }
    pub(crate) fn base_relation(&self) -> Option<&sift_abi::HostRel> {
        self.rel.map(|rel| unsafe { rel.as_ref() })
    }
    pub(crate) fn relation(&self) -> &sift_abi::HostRel {
        unsafe { held(self.rel.map_or(core::ptr::null(), |rel| rel.as_ptr().cast_const())) }
    }

    /// # Safety
    /// `store` and `cfg` stay alive while these parts are used.
    pub(crate) unsafe fn bind(&mut self, store: &mut CSiftF2Store, cfg: &CScopeCfgFull) {
        self.store = NonNull::new(store);
        self.cfg = Some(NonNull::from(cfg));
    }
    /// # Safety
    /// `cfg` stays alive and unchanged while these parts use it.
    pub(crate) unsafe fn bind_cfg(&mut self, cfg: &CScopeCfgFull) {
        self.cfg = Some(NonNull::from(cfg));
    }
    pub(crate) fn is_bound(&self) -> bool {
        self.store.is_some() && self.cfg.is_some()
    }
    pub(crate) fn cfg(&self) -> &CScopeCfgFull {
        // SAFETY: `bind` was given a configuration that lives as long as these parts.
        unsafe { held(self.cfg.map_or(core::ptr::null(), |cfg| cfg.as_ptr().cast_const())) }
    }
    pub(crate) fn store_ptr(&self) -> *mut CSiftF2Store {
        self.store.map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }
    pub(crate) fn store(&self) -> &CSiftF2Store {
        // SAFETY: `bind` was given a store that lives as long as these parts.
        unsafe { held(self.store_ptr()) }
    }
    pub(crate) fn f2_store(&self) -> &CF2Store {
        // SAFETY: both types mirror the C store, which `bind` was given and which outlives these parts.
        unsafe { held(self.store_ptr().cast::<CF2Store>()) }
    }
    /// The parts read, first those that the summary names.
    pub(crate) fn slots(&self) -> &[CScopeSlot] {
        // SAFETY: `s` holds `n` slots of the summary and `nadd` more; what a statement reads later is in cells.
        unsafe { opt_slice(self.s, (self.n.get() + self.nadd).max(0) as usize) }
    }
    /// The parts that the summary names.
    pub(crate) fn base_slots(&self) -> &[CScopeSlot] {
        &self.slots()[..self.n.get().max(0) as usize]
    }
    /// Where a slot is in `slots`, or -1 for one of other parts.
    pub(crate) fn slot_index(&self, slot: &CScopeSlot) -> i32 {
        self.slots().element_offset(slot).map_or(-1, |at| at as i32)
    }
    /// Adds a part that the summary names, before any that it does not.
    pub(crate) fn add_slot(&self, slot: CScopeSlot) -> Result<&CScopeSlot, sift_host::SiftError> {
        let at = self.n.get();
        if at >= self.cap || self.nadd != 0 {
            return Err(sift_host::SiftError::invariant("scope parts overflow"));
        }
        // SAFETY: `s` has room for `cap` slots, and none past the first `n` is borrowed.
        let slot = unsafe {
            let to = self.s.add(at as usize);
            to.write(slot);
            &*to
        };
        self.n.set(at + 1);
        Ok(slot)
    }
    /// Reads only `keys` from now on.
    pub(crate) fn read_keys(&mut self, keys: &[i64]) -> Result<(), sift_host::SiftError> {
        // SAFETY: the parts were allocated in `cx`, so they do not outlive it.
        let keys = unsafe { McxtRef::from_raw(self.cx) }.alloc_slice(keys)?;
        self.keys.0.set(Some(NonNull::from(keys)));
        Ok(())
    }
    /// The emptied context for what is read of one granule at a time.
    pub(crate) fn granule_cx(&self) -> Result<*mut HostMemCtx, sift_host::SiftError> {
        self.gcx.reset(self, c"sift scope granule")
    }
}
impl core::fmt::Debug for CScopeParts {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CScopeParts").field("n", &self.n).finish_non_exhaustive()
    }
}
sift_pg_base::from_zeros!(CScopeParts);
pub use sift_pg_f2_storage::host::CScopeKeyDecl;
/// Rows of the parts and slabs a scope summary does not count.
#[derive(Debug)]
pub(crate) struct CScopeRowSet {
    pub n: u32,
    pub cap: u32,
    pub member: *mut i64,
    pub time: *mut i64,
    pub time_null: *mut u8,
    pub want_rings: bool,
    pub ring: [*mut i64; 3],
    pub ring_null: [*mut u8; 3],
    pub tid: *mut u64,
    pub dim: [*mut i64; 8],
    pub meas: [*mut i64; 128],
    pub meas_null: [*mut u8; 128],
    pub rows: SiftScopeRowsFullC,
    pub nruns: u32,
    pub run_first: *mut u32,
    pub nkeys: u32,
    pub key_val: *mut i64,
    pub key_off: *mut u32,
    pub key_run: *mut u32,
    pub shape: SiftScopeShapeC,
    pub need: SiftScopeNeedMaskC,
    pub src: *mut u32,
    pub g: *mut u32,
    pub row: *mut u32,
    pub bufs: *mut *mut CRowBuf,
    pub nbufs: u32,
    pub cslabs: *mut CCachedSlabRef,
    pub ncslabs: u32,
    pub cur_slot: i32,
    pub cur_g: u32,
    pub only_keys: *const CScopeParts,
}
/// Exact C ABI mirror of `SiftDvDeltaEntry` (2160 bytes).
#[repr(C)]
pub(crate) struct CScopeDvDeltaEntry {
    pub nrows: u32,
    pub nselected: u32,
    pub selected: *mut u64,
    pub nmeas: u16,
    pub ndims: u16,
    pub has_time: bool,
    pub _pad0: [u8; 3],
    pub member: *mut i64,
    pub time: *mut i64,
    pub time_null: *mut u8,
    pub dim: [*mut i64; 8],
    pub meas: [*mut i64; 128],
    pub meas_null: [*mut u8; 128],
}
sift_pg_base::from_zeros!(CScopeDvDeltaEntry);
/// Exact C ABI mirror of `SiftSlabCacheEntry` (2296 bytes).
#[repr(C)]
pub(crate) struct CScopeSlabCacheEntry {
    pub columns: CScopeDvDeltaEntry,
    pub nrings: u8,
    pub is_href: bool,
    pub _pad0: [u8; 6],
    pub exact: [u8; 40],
    pub time_min: i64,
    pub time_max: i64,
    pub tid: *mut u64,
    pub raw_row: *mut u32,
    pub granule: *mut u32,
    pub ring: [*mut i64; 3],
    pub ring_null: [*mut u8; 3],
}
sift_pg_base::from_zeros!(CScopeSlabCacheEntry);
/// Exact C ABI mirror of `SiftDvGran` (40 bytes, align 8).
#[repr(C)]
pub(crate) struct CScopeDvGran {
    pub granule_id: u32,
    pub granule_rows: u16,
    pub _pad0: u16,
    pub ndead: i32,
    pub _pad1: u32,
    pub rows: *mut u16,
    pub xmax: *mut c_void,
    pub xid_max: u64,
}
/// Exact C ABI mirror of `SiftDv` (48 bytes).
#[repr(C)]
pub(crate) struct CScopeDv {
    pub _pad0: [u8; 20],
    pub ndirty: i32,
    pub _pad1: [u8; 16],
    pub gran: *mut CScopeDvGran,
}
const _: () = {
    assert!(size_of::<CScopeKeyDecl>() == 96);
    assert!(offset_of!(CScopeKeyDecl, joined) == 56);
    assert!(offset_of!(CScopeKeyDecl, cols) == 72);
    assert!(size_of::<CScopeDvDeltaEntry>() == 2160);
    assert!(offset_of!(CScopeDvDeltaEntry, dim) == 48);
    assert!(offset_of!(CScopeDvDeltaEntry, meas) == 112);
    assert!(offset_of!(CScopeDvDeltaEntry, meas_null) == 1136);
    assert!(size_of::<CScopeSlabCacheEntry>() == 2296);
    assert!(offset_of!(CScopeSlabCacheEntry, tid) == 2224);
    assert!(offset_of!(CScopeSlabCacheEntry, ring) == 2248);
    assert!(size_of::<CScopeDv>() == 48);
    assert!(offset_of!(CScopeDv, ndirty) == 20);
    assert!(offset_of!(CScopeDv, gran) == 40);
    assert!(size_of::<CScopeDvGran>() == 40);
};

sift_pg_base::from_zeros!(CScopeSlot);
