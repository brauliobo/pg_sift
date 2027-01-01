use super::caches::CSiftScopeSpan;
use super::scratch::{CubeRows, GranuleCache, HeaderBatch, MemberRows, ScopeCx};
use super::sibling_preagg_rt::CPreaggPart;
use super::slot_abi::{CCachedSlabRef, CChainStamp, CScopeRowsFull, CSiftZone};
use super::types::{CGenMap, CManifestRead};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeGranSourceC, SiftScopeMetaC, SiftScopeMonthTableC,
    SiftScopeNeedMaskC, SiftScopeReadMaskC, SiftScopeRowsFullC, SiftScopeShapeC,
};
use crate::f2::scope::common::SIFT_F2S_EXCL_SLOTS;
use crate::scope::store::cfg::structs::{CRowBuf, CScopeCfgFull};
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
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_table::types::CSiftColDeltaPartMap;
/// Exact C ABI mirror of `SiftScopeEntity` (168 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeEntity {
    pub arg: *mut CScopeParts,
    pub live: *const c_void,
    pub strides: *const c_void,
    pub scan_stride: *const c_void,
    pub member_cube: *const c_void,
    pub part_dirty: *const c_void,
    pub dead_count: *const c_void,
    pub dead_rows: *const c_void,
    pub granule_rows: *const c_void,
    pub granule_cube: *const c_void,
    pub owns: *const c_void,
    pub ring_zone: *const c_void,
    pub scan_ring: *const c_void,
    pub added_cube: *const c_void,
    pub added_months: *const c_void,
    pub gone_cube: *const c_void,
    pub owns_count: *const c_void,
    pub members_cubes: *const c_void,
    pub old_owns: *const c_void,
    pub any_dirty: *const c_void,
    pub meta_excl_covered: bool,
    pub _pad: [u8; 7],
}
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
    pub(crate) entity: CScopeEntity,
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
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub map: *mut c_void,
    pub map_read: bool,
    pub gdir: *mut CSiftGranuleDesc,
    pub zones: *mut *mut CSiftZone,
    pub excl_zones: *mut CSiftZone,
    pub excl_all_null: bool,
    pub dirty: bool,
    pub dv: *mut CScopeDv,
    pub dv_stream_len: u32,
    pub dv_read: bool,
    pub dv_stamp_read: bool,
    pub dv_stamp: CChainStamp,
    pub bridge_dead: *const c_void,
    pub px: *const c_void,
    pub tix: *mut c_void,
    pub px_gran: *mut u32,
    pub px_ngran: u32,
    pub px_gran_built: bool,
    pub unseen: bool,
    pub px_lazy: bool,
    pub partition: i32,
    pub pruned: bool,
    pub replaced: *mut u64,
    pub nreplaced: u32,
    pub map_code_known: CSiftMeasMask,
    pub map_code: [i32; 128],
    pub map_codes: *mut c_void,
    pub exc_read: bool,
    pub nexc: u32,
    pub exc: *const CVariantExcSummary,
    pub preagg: *const CPreaggPart,
    pub preagg_read: bool,
    pub scan: *mut c_void,
    pub window: *mut sift_abi::HostMemCtx,
    pub first: u32,
    pub count: u32,
    pub end: u32,
}
/// What a decoded span holds.
#[derive(Copy, Clone, Debug)]
pub(crate) struct CScopeSpanMask {
    pub span: CSiftScopeSpan,
    pub mask: SiftScopeReadMaskC,
}
/// The keys that parts are read for, none for every key: a copy that lives as long as the parts.
#[derive(Debug)]
pub(crate) struct ScopeKeys {
    at: *const i64,
    n: u32,
}
impl ScopeKeys {
    pub(crate) const fn count(&self) -> u32 {
        self.n
    }
}
impl core::ops::Deref for ScopeKeys {
    type Target = [i64];
    fn deref(&self) -> &[i64] {
        // SAFETY: only `CScopeParts::read_keys` sets the keys, to a slice in the context of the parts.
        unsafe { sift_pg_base::guard::opt_slice(self.at, self.n as usize) }
    }
}
/// The parts of one scope that a statement reads, with what it has read of them.
pub struct CScopeParts {
    pub(crate) predicate: *const crate::scope::store::pg::pred::ScopePredicate,
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) locator: CRelFileLocator,
    pub(crate) rel_hash: u32,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub sc: *const CScopeCfgFull,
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
    pub(crate) dead_rows: Cell<*mut *mut CScopeRowsFull>,
    pub(crate) stride_rows: GranuleCache<(i32, u32), CScopeRowsFull>,
    pub(crate) gen_map: Cell<CGenMap>,
    pub(crate) gen_map_n: Cell<i32>,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) pm: Cell<*mut c_void>,
    pub(crate) pm_object: Cell<*mut c_void>,
    pub(crate) pair_unknown: Cell<*const i64>,
    pub(crate) npair_unknown: Cell<u32>,
    pub(crate) pair_changed: Cell<*const i64>,
    pub(crate) npair_changed: Cell<u32>,
    pub(crate) meta: *const SiftScopeMetaC,
    pub(crate) absorbed: *mut c_void,
    pub(crate) absorbed_old: *mut c_void,
    pub(crate) view: Cell<i32>,
    pub(crate) views: [Cell<[u64; 2]>; 3],
    pub(crate) dim_plan: Cell<*const c_void>,
    pub(crate) keys: ScopeKeys,
    pub(crate) changed: *const i64,
    pub(crate) nchanged: u32,
    pub(crate) key_edits: *mut c_void,
    pub(crate) nkey_edits: u32,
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
    pub(crate) map_strings: Cell<*mut c_void>,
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
    pub(crate) cd_slot: Cell<*mut CScopeSlot>,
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
impl CScopeParts {
    /// Reads only `keys` from now on.
    pub(crate) fn read_keys(&mut self, keys: &[i64]) -> Result<(), sift_host::SiftError> {
        // SAFETY: the parts were allocated in `cx`, so they do not outlive it.
        let keys = unsafe { McxtRef::from_raw(self.cx) }.alloc_slice(keys)?;
        self.keys = ScopeKeys { at: keys.as_ptr(), n: keys.len() as u32 };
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
    pub sc: *const CScopeCfgFull,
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
    assert!(size_of::<CScopeEntity>() == 168);
    assert!(offset_of!(CScopeEntity, added_cube) == 104);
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
