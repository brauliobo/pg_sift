pub(crate) use crate::scope::store::pg::sift_pg_w5a_batch_alloc;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_batch_room;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_build_col_map;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_cdi_changes;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_cdi_gran_remaps;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_cdi_read_tids;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_cdi_snapshot_map;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_col_map_info;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_dv_read_stream;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_dv_stamp;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_dv_visible_rows;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_granule_point_f8;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_granule_point_ints;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_href_rows;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_in_xact_xid;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_l0_bounds_wanted;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_l0_slab_read;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_l0_slab_stamp;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_latest_snap;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_mcxt_alloc_huge;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_note_decoded;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_note_window;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_pag_single_day_check;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_granule_dir;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_granule_hdrlen;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_read_granule_into;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_read_nonnull_rows;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_read_ranges;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_read_tstride;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_read_vers;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_part_set_read_page;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_pdel_idx_chain;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_pdel_idx_has;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_pdel_may_hit_part;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_pend_del_stamp;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_pending_dead_head;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_proj_em_inc;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_read_mask;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_rowbuf_copy_cells;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_rowbuf_new;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_rowbuf_reparent;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_snap_is_mvcc;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_store_f2_rel;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_store_time_cols;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_tier_host_prime;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_tstride_build;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_xs_add;
pub(crate) use crate::scope::store::pg::sift_pg_w5a_xs_bypass;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::ffi::{CSiftGranuleDesc, CSiftSecDirEntry};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeNeedMaskC, SiftScopePairMapC, SiftScopeShapeC,
};
use crate::shared::CSiftPartitionEntry;
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use super::caches::CSiftScopeSpan;
use super::sibling_preagg_rt::CPreaggPart;
use super::structs::{CScopeDv, CScopeParts, CScopeSlot};
use crate::scope::store::cfg::structs::CGranuleView;
use crate::scope::store::cfg::structs::CRowBuf;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::over::core::CSiftMeasMask;

pub(crate) use crate::shared::CSiftZone;

/// Exact C ABI mirror of `SiftChainStamp` (32 bytes).
pub(crate) use crate::shared::CChainStamp;

/// Exact C ABI mirror of `SiftF2ScopeExcl` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeExcl {
    pub slot: i32,
    pub g: u32,
    pub for_summary: bool,
    pub _pad0: [u8; 3],
    pub view: i32,
    pub n: u32,
    pub _pad1: u32,
    pub rows: *mut u16,
}

/// Exact C ABI mirror of `SiftPlanPartList` (32 bytes).
pub(crate) use crate::abi::sift_types::SiftPlanPartList as CPlanPartList;

/// Exact C ABI mirror of `SiftPlanSnapshot` (608 bytes).
pub(crate) use crate::shared::CPlanSnapshot;

/// Exact C ABI mirror of `SiftF2ScopeSlot` (full 1112 bytes with all Wave 5A fields).
#[repr(C)]
pub(crate) struct CScopeSlotFull {
    pub part_gen: u64,
    pub part_id: u64,
    pub d: CSiftPartDesc,
    pub base: u32,
    pub ng: u32,
    pub phys_first: u32,
    pub _pad0: u32,
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub map: *mut c_void,
    pub map_read: bool,
    pub _pad1: [u8; 7],
    pub gdir: *mut CSiftGranuleDesc,
    pub zones: *mut *mut CSiftZone,
    pub excl_zones: *mut CSiftZone,
    pub excl_all_null: bool,
    pub dirty: bool,
    pub _pad2: [u8; 6],
    pub dv: *mut CScopeDv,
    pub dv_stream_len: u32,
    pub dv_read: bool,
    pub dv_stamp_read: bool,
    pub _pad3: [u8; 2],
    pub dv_stamp: CChainStamp,
    pub bridge_dead: *const c_void,
    pub px: *const c_void,
    pub tix: *mut c_void,
    pub px_gran: *mut u32,
    pub px_ngran: u32,
    pub px_gran_built: bool,
    pub unseen: bool,
    pub px_lazy: bool,
    pub _pad4: u8,
    pub partition: i32,
    pub pruned: bool,
    pub _pad5: [u8; 3],
    pub replaced: *mut u64,
    pub nreplaced: u32,
    pub _pad5b: u32,
    pub map_code_known: CSiftMeasMask,
    pub map_code: [i32; 128],
    pub map_codes: *mut c_void,
    pub exc_read: bool,
    pub _pad6: [u8; 3],
    pub nexc: u32,
    pub exc: *const CVariantExcSummary,
    pub preagg: *const CPreaggPart,
    pub preagg_read: bool,
    pub _pad6b: [u8; 7],
    pub scan: *mut c_void,
    pub window: *mut sift_abi::HostMemCtx,
    pub first: u32,
    pub count: u32,
    pub end: u32,
    pub _pad8: u32,
}

/// Exact C ABI mirror of `SiftScopeRows` (full 2392 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeRowsFull {
    pub n: u32,
    pub _pad0: u32,
    pub member: *const i64,
    pub member_null: *const u8,
    pub time: *const i64,
    pub time_null: *const u8,
    pub dim: [*mut i64; 8],
    pub meas: [*const c_void; 128],
    pub meas_null: [*const u8; 128],
    pub _pad1: [u8; 64],
    pub want_extra: u8,
    pub _pad2: [u8; 7],
    pub extra: [*const i64; 3],
    pub extra_null: [*const u8; 3],
    pub want_filter: bool,
    pub _pad3: [u8; 7],
    pub excluded: *mut u8,
    pub has_need: bool,
    pub _pad4: [u8; 7],
    pub need: SiftScopeNeedMaskC,
    pub span: *const CSiftScopeSpan,
    pub dset_filter_meas_p1: u8,
    pub _pad5: [u8; 3],
    pub first_owned_row: u32,
    pub has_first_owners: bool,
    pub _pad6: [u8; 7],
    pub first_owners_pm: *const SiftScopePairMapC,
    pub first_owners_pos: u64,
    pub first_owners_end: u64,
}

/// Exact C ABI mirror of `SiftF2sGranView` (168 bytes).
#[repr(C)]
pub(crate) struct CGranViewWrap {
    pub p: *mut CScopeParts,
    pub s: *mut CScopeSlot,
    pub g: u32,
    pub _pad0: u32,
    pub gd: CSiftGranuleDesc,
    pub v: CGranuleView,
    pub want: *mut bool,
    pub batch: bool,
    pub projected_all: bool,
    pub _pad1: [u8; 6],
}

/// Exact C ABI mirror of `SiftScopeZone` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CScopeZone {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub has_min_max: bool,
    pub _pad: [u8; 3],
}

/// Exact C ABI mirror of `SiftScopeGranHead` (208 bytes).
#[repr(C)]
pub(crate) struct CScopeGranHead {
    pub nrows: u32,
    pub _pad0: u32,
    pub member: CScopeZone,
    pub _pad1: [u8; 8],
    pub time: CScopeZone,
    pub _pad2: [u8; 32],
    pub extra_topk: [CScopeZone; 3],
    pub has_filter_zone: bool,
    pub _pad3: [u8; 7],
    pub filter: CScopeZone,
    pub nabsorbed: u32,
    pub _pad4: u32,
}

/// Exact C ABI mirror of `SiftScopeGranCube` (32 bytes).
#[repr(C)]
pub(crate) struct CScopeGranCube {
    pub all: *mut SiftScopeCubeAccC,
    pub months: *mut c_void,
    pub days: *mut c_void,
    pub _pad: u64,
}

/// Exact C ABI mirror of `SiftTimeStride` (16 bytes).
pub(crate) use crate::abi::sift_types::CTimeStride;

/// Exact C ABI mirror of `SiftF2CachedSlabRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CCachedSlabRef {
    pub part_id: u64,
    pub slab_blk: u32,
    pub is_href: bool,
    pub _pad: [u8; 3],
}

/// Exact C ABI mirror of `SiftBridgeUnnamed` (328 bytes).
#[repr(C)]
pub(crate) struct CBridgeUnnamed {
    pub desc: CSiftPartDesc,
    pub part_id: u64,
    pub dead: *const c_void,
}

/// Exact C ABI mirror of `SiftF2ScopeRowSet` (4848 bytes) with full fields.
#[repr(C)]
pub(crate) struct CScopeRowSetFull {
    pub n: u32,
    pub cap: u32,
    pub member: *mut i64,
    pub time: *mut i64,
    pub time_null: *mut u8,
    pub want_rings: bool,
    pub _pad0: [u8; 7],
    pub ring: [*mut i64; 3],
    pub ring_null: [*mut u8; 3],
    pub tid: *mut u64,
    pub dim: [*mut i64; 8],
    pub meas: [*mut i64; 128],
    pub meas_null: [*mut u8; 128],
    pub _rows_pad: [u8; 2392],
    pub nruns: u32,
    pub _pad2: u32,
    pub run_first: *mut u32,
    pub nkeys: u32,
    pub _pad3: u32,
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
    pub _pad5: u32,
    pub cslabs: *mut CCachedSlabRef,
    pub ncslabs: u32,
    pub cur_slot: i32,
    pub cur_g: u32,
    pub _pad6: u32,
    pub only_keys: *mut CScopeParts,
}

/// Exact C ABI mirror of `SiftF2ScopeAdded` (24 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeAdded {
    pub _pad0: [u64; 2],
    pub row: u32,
    pub _pad1: u32,
}

/// Exact C ABI mirror of `SiftScopeEntity` (168 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeEntityFull {
    pub arg: *mut c_void,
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

/// Exact C ABI mirror of `SiftScopeGranSource` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeGranSourceFull {
    pub arg: *mut c_void,
    pub head: *const c_void,
    pub cube: *const c_void,
    pub tail_ring: *const c_void,
    pub rows: *const c_void,
    pub runs: *const c_void,
    pub member_mask: *const c_void,
    pub part_preagg: *const c_void,
}

const _: () = {
    assert!(size_of::<CSiftZone>() == 24);
    assert!(size_of::<CChainStamp>() == 32);
    assert!(size_of::<CScopeExcl>() == 32);
    assert!(size_of::<CPlanPartList>() == 32);
    assert!(size_of::<CPlanSnapshot>() == 608);
    assert!(offset_of!(CPlanSnapshot, npartitions) == 84);
    assert!(offset_of!(CPlanSnapshot, tails) == 104);
    assert!(size_of::<CScopeSlotFull>() == 1112);
    assert!(offset_of!(CScopeSlotFull, map_read) == 360);
    assert!(offset_of!(CScopeSlotFull, gdir) == 368);
    assert!(offset_of!(CScopeSlotFull, dv_stream_len) == 408);
    assert!(offset_of!(CScopeSlotFull, dv_stamp) == 416);
    assert!(offset_of!(CScopeSlotFull, exc_read) == 1048);
    assert!(offset_of!(CScopeSlotFull, preagg) == 1064);
    assert!(offset_of!(CScopeSlotFull, first) == 1096);
    assert!(size_of::<CScopeRowsFull>() == 2392);
    assert!(offset_of!(CScopeRowsFull, want_extra) == 2216);
    assert!(offset_of!(CScopeRowsFull, want_filter) == 2272);
    assert!(offset_of!(CScopeRowsFull, excluded) == 2280);
    assert!(offset_of!(CScopeRowsFull, span) == 2344);
    assert!(offset_of!(CScopeRowsFull, first_owners_pm) == 2368);
    assert!(size_of::<CGranViewWrap>() == 168);
    assert!(offset_of!(CGranViewWrap, want) == 152);
    assert!(size_of::<CScopeRowSetFull>() == 4848);
    assert!(offset_of!(CScopeRowSetFull, tid) == 88);
    assert!(offset_of!(CScopeRowSetFull, meas) == 160);
    assert!(offset_of!(CScopeRowSetFull, shape) == 4648);
    assert!(offset_of!(CScopeRowSetFull, sc) == 4720);
    assert!(offset_of!(CScopeRowSetFull, only_keys) == 4840);
    assert!(size_of::<CScopeEntityFull>() == 168);
    assert!(size_of::<CScopeGranSourceFull>() == 64);
    assert!(size_of::<CScopeZone>() == 24);
    assert!(size_of::<CScopeGranHead>() == 208);
    assert!(offset_of!(CScopeGranHead, time) == 40);
    assert!(offset_of!(CScopeGranHead, extra_topk) == 96);
    assert!(offset_of!(CScopeGranHead, has_filter_zone) == 168);
    assert!(offset_of!(CScopeGranHead, nabsorbed) == 200);
    assert!(size_of::<CBridgeUnnamed>() == 328);
};

/// Byte-offset accessors into `CScopeParts` for Wave 5A fields (verified against gcc probe).
#[inline]
pub(crate) unsafe fn parts_field<T>(p: *mut CScopeParts, off: usize) -> *mut T {
    unsafe { p.byte_add(off).cast::<T>() }
}

pub(crate) const OFF_PARTS_XCX: usize = 72;
pub(crate) const OFF_PARTS_SCX: usize = 80;
pub(crate) const OFF_PARTS_DCX: usize = 88;
pub(crate) const OFF_PARTS_DEAD_ROWS: usize = 96;
pub(crate) const OFF_PARTS_DCX2: usize = 104;
pub(crate) const OFF_PARTS_DEC_ROWS: usize = 112;
pub(crate) const OFF_PARTS_DEC_SLOT: usize = 2504;
pub(crate) const OFF_PARTS_DEC_G: usize = 2508;
pub(crate) const OFF_PARTS_GEN_MAP: usize = 2512;
pub(crate) const OFF_PARTS_GEN_MAP_N: usize = 2536;
pub(crate) const OFF_PARTS_ALL: usize = 2768;
pub(crate) const OFF_PARTS_MONTHS: usize = 3432;
pub(crate) const OFF_PARTS_DAYS: usize = 3480;
pub(crate) const OFF_PARTS_CUBE_LIVE: usize = 3608;
pub(crate) const OFF_PARTS_LAST_CX: usize = 3616;
pub(crate) const OFF_PARTS_LAST_GIDX: usize = 3624;
pub(crate) const OFF_PARTS_HAS_LAST_GIDX: usize = 3628;
pub(crate) const OFF_PARTS_LAST_VIEW: usize = 3632;
pub(crate) const OFF_PARTS_LAST_ROWS: usize = 3640;
pub(crate) const OFF_PARTS_MEM_CX: usize = 6032;
pub(crate) const OFF_PARTS_MEM_GIDX: usize = 6040;
pub(crate) const OFF_PARTS_HAS_MEM_GIDX: usize = 6044;
pub(crate) const OFF_PARTS_MEM_N: usize = 6048;
pub(crate) const OFF_PARTS_MEM_VALS: usize = 6056;
pub(crate) const OFF_PARTS_MEM_NULLS: usize = 6064;
pub(crate) const OFF_PARTS_BATCH_CX: usize = 6072;
pub(crate) const OFF_PARTS_BATCH_SLOT: usize = 6080;
pub(crate) const OFF_PARTS_BATCH_G0: usize = 6084;
pub(crate) const OFF_PARTS_BATCH_G1: usize = 6088;
pub(crate) const OFF_PARTS_BATCH_HEADERS: usize = 6096;
pub(crate) const OFF_PARTS_LIST_MEAS: usize = 6176;
pub(crate) const OFF_PARTS_NEED_COMPLETE_MAPS: usize = 6192;
pub(crate) const OFF_PARTS_XCACHE: usize = 6376;
pub(crate) const OFF_PARTS_XSCRATCH: usize = 6888;
pub(crate) const OFF_PARTS_XC: usize = 6896;
pub(crate) const OFF_PARTS_CD_SLOT: usize = 7520;
pub(crate) const OFF_PARTS_CD: usize = 7528;
pub(crate) const OFF_PARTS_LIVE_OVERLAY: usize = 7536;
pub(crate) const OFF_PARTS_READ_SLAB: usize = 7544;
pub(crate) const OFF_PARTS_PX_PART: usize = 7640;
pub(crate) const OFF_PARTS_PX_BUILT: usize = 7648;
pub(crate) const OFF_PARTS_LIVE_SIG_READY: usize = 7657;
pub(crate) const OFF_PARTS_LIVE_DV_SIG: usize = 7664;
pub(crate) const OFF_PARTS_LIVE_ALL_SETTLED: usize = 7672;
pub(crate) const OFF_PARTS_LIVE_SETTLED_AFTER: usize = 7680;

pub(crate) use super::pg_leaf::{
    sift_pg_corrupt as sift_pg_w5a_corrupt, sift_pg_seg_corrupt as sift_pg_w5a_seg_corrupt,
};
use super::pg_leaf::{sift_pg_part_open_desc, sift_pg_part_read_sec};

#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_open_desc(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
    out: &mut *mut sift_pg_col::host::types::CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_part_open_desc(rel, d.cast(), part_id, out, err) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_read_section(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    tag: u16,
    out: *mut *mut c_void,
    len_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_part_read_sec(rel, part, tag, len_out, out.cast(), err) }
}

pub(crate) use crate::f2::scope::store::pg_leaf::sift_pg_part_section as sift_pg_w5a_part_section;

#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_granule_fits(
    part: *const sift_pg_col::host::types::CSiftPart,
    gs: *const CSiftSecDirEntry,
    gd: *const CSiftGranuleDesc,
) -> bool {
    unsafe { crate::host::sift_part_granule_fits(part, gs.cast(), gd.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_granule_head_ok(
    part: *const sift_pg_col::host::types::CSiftPart,
    rec: *const c_char,
    gd: *const CSiftGranuleDesc,
) -> bool {
    unsafe { crate::host::sift_part_granule_head_ok(part, rec, gd.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w5a_xid_cache_init(xc: *mut c_void, snap: *mut sift_abi::HostSnap) {
    unsafe { crate::host::sift_xid_cache_init(xc.cast(), snap) };
}

pub(crate) use crate::host::sift_vis_inserted_cached as sift_pg_w5a_vis_inserted_cached;

#[inline]
pub(crate) unsafe fn sift_pg_w5a_vis_granule_inserts_settled(
    d: *const CSiftPartDesc,
    gd: *const CSiftGranuleDesc,
    xmin: u64,
) -> bool {
    unsafe { crate::host::sift_vis_granule_inserts_settled(d.cast(), gd.cast(), xmin) }
}

pub(crate) use crate::f2::scope::store::absorb_rt::sift_pg_dv_granule as sift_pg_w5a_dv_granule;

#[inline]
pub(crate) unsafe fn sift_pg_w5a_rowbuf_free(rb: *mut CRowBuf) {
    unsafe { crate::host::sift_rowbuf_free(rb) };
}

#[inline]
pub(crate) unsafe fn sift_pg_w5a_entry_overlaps(
    e: *const CSiftPartitionEntry,
    ks: *const c_void,
) -> bool {
    unsafe { crate::host::sift_f2_entry_overlaps(e.cast(), ks.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_overlaps(d: *const CSiftPartDesc, ks: *const c_void) -> bool {
    unsafe { crate::host::sift_f2_part_overlaps(d.cast(), ks.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w5a_bridge_is_replacement(
    p: *const CScopeParts,
    part_gen: u64,
) -> bool {
    unsafe { super::bridge_skip::sift_f2s_bridge_is_replacement(p.cast(), part_gen) }
}

#[inline]
pub(crate) unsafe fn sift_pg_w5a_bridge_unnamed(
    p: *const CScopeParts,
    n_out: &mut u32,
) -> *const CBridgeUnnamed {
    unsafe { super::bridge_skip::sift_f2s_bridge_unnamed(p.cast(), n_out).cast() }
}

pub(crate) use crate::f2::scope::common::sift_f2_rel_hash;

pub(crate) use crate::f2::cube::api::sift_scope_build_em_live;

pub(crate) use sift_f2_rel_hash as sift_pg_w5a_f2_rel_hash;
pub(crate) use sift_scope_build_em_live as sift_pg_w5a_scope_build_em_live;

pub(crate) use crate::f2::scope::store::list::decode_rt::scale_time as scale_time_i64;

/// Ensures an owned child MemoryContext exists in `*slot` under `p`'s chunk context.
pub(crate) unsafe fn ensure_parts_cx(
    p: *mut CScopeParts,
    slot_off: usize,
    name: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> Result<*mut sift_abi::HostMemCtx, SiftStatus> {
    let slot = unsafe { parts_field::<*mut c_void>(p, slot_off) };
    if unsafe { *slot }.is_null() {
        let parent = unsafe { crate::scope::store::delta::rt::sift_pg_mcxt_of(p) };
        let rs = unsafe {
            super::pg_leaf::sift_pg_mcxt_create(parent, name.as_ptr(), false, slot.cast(), err)
        };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
    }
    Ok(unsafe { (*slot).cast() })
}

pub(crate) unsafe fn reset_parts_gcx(
    p: *mut CScopeParts,
    err: *mut SiftErrBuf,
) -> Result<*mut sift_abi::HostMemCtx, SiftStatus> {
    let gcx_slot = unsafe { &mut (*p).gcx };
    if gcx_slot.is_null() {
        let parent = unsafe { crate::scope::store::delta::rt::sift_pg_mcxt_of(p) };
        crate::check_status(unsafe {
            super::pg_leaf::sift_pg_mcxt_create(
                parent,
                c"sift scope granule".as_ptr(),
                false,
                gcx_slot,
                err,
            )
        })?;
    } else {
        crate::check_status(unsafe {
            crate::scope::store::delta::rt::sift_host_pg_mcxt_reset(*gcx_slot, err)
        })?;
    }
    Ok(*gcx_slot)
}

pub(crate) unsafe fn slot_part_open(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
) -> *mut sift_pg_col::host::types::CSiftPart {
    let s = unsafe { &mut *s_ptr };
    if s.part.is_null() {
        let old = unsafe {
            super::pg_leaf::sift_pg_mcxt_switch(crate::scope::store::delta::rt::sift_pg_mcxt_of(
                p_ptr,
            ))
        };
        let mut part = core::ptr::null_mut();
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w5a_part_open_desc((*p_ptr).rel, &s.d, s.part_id as u32, &mut part, eb)
            });
            let _ = super::pg_leaf::sift_pg_mcxt_switch(old);
        }
        s.part = part;
    }
    s.part
}
