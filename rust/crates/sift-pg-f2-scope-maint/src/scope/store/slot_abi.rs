use super::caches::CSiftScopeSpan;
use super::structs::{CScopeParts, CScopeSlot};
/// Exact C ABI mirror of `SiftPlanPartList` (32 bytes).
pub(crate) use crate::abi::sift_types::SiftPlanPartList as CPlanPartList;
use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeNeedMaskC, SiftScopePairMapC};
use crate::scope::store::cfg::structs::{CGranuleView, CRowBuf};
pub(crate) use crate::scope::store::pg::{
    count_member_first_skip, sift_pg_w5a_batch_alloc, sift_pg_w5a_batch_room, sift_pg_w5a_build_col_map,
    sift_pg_w5a_cdi_changes, sift_pg_w5a_cdi_gran_remaps, sift_pg_w5a_cdi_read_tids, sift_pg_w5a_cdi_snapshot_map,
    sift_pg_w5a_col_map_info, sift_pg_w5a_dv_read_stream, sift_pg_w5a_dv_stamp, sift_pg_w5a_dv_visible_rows,
    sift_pg_w5a_granule_point_f8, sift_pg_w5a_granule_point_ints, sift_pg_w5a_href_rows, sift_pg_w5a_in_xact_xid,
    sift_pg_w5a_l0_bounds_wanted, sift_pg_w5a_l0_slab_read, sift_pg_w5a_l0_slab_stamp, sift_pg_w5a_latest_snap,
    sift_pg_w5a_mcxt_alloc_huge, sift_pg_w5a_note_decoded, sift_pg_w5a_note_window, sift_pg_w5a_pag_single_day_check,
    sift_pg_w5a_part_granule_dir, sift_pg_w5a_part_granule_hdrlen, sift_pg_w5a_part_read_granule_into,
    sift_pg_w5a_part_read_nonnull_rows, sift_pg_w5a_part_read_ranges, sift_pg_w5a_part_read_tstride,
    sift_pg_w5a_part_read_vers, sift_pg_w5a_part_set_read_page, sift_pg_w5a_pdel_idx_chain, sift_pg_w5a_pdel_idx_has,
    sift_pg_w5a_pdel_may_hit_part, sift_pg_w5a_pend_del_stamp, sift_pg_w5a_pending_dead_head, sift_pg_w5a_read_mask,
    sift_pg_w5a_rowbuf_copy_cells, sift_pg_w5a_rowbuf_new, sift_pg_w5a_rowbuf_reparent, sift_pg_w5a_snap_is_mvcc,
    sift_pg_w5a_store_f2_rel, sift_pg_w5a_store_time_cols, sift_pg_w5a_tier_host_prime, sift_pg_w5a_tstride_build,
    sift_pg_w5a_xs_add, sift_pg_w5a_xs_bypass,
};
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::{count_nonmember_decode, count_sparse_cube_read};
/// Exact C ABI mirror of `SiftChainStamp` (32 bytes).
pub(crate) use crate::shared::CChainStamp;
/// Exact C ABI mirror of `SiftPlanSnapshot` (608 bytes).
pub(crate) use crate::shared::CPlanSnapshot;
use crate::shared::CSiftPartitionEntry;
pub(crate) use crate::shared::CSiftZone;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::HostRel;
use sift_abi::ffi::{CSiftGranuleDesc, CSiftSecDirEntry};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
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
pub use sift_f2_scope_store::store_slot_records::CCachedSlabRef;
pub(crate) use sift_f2_scope_store::store_slot_records::{CScopeAdded, CScopeZone};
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
const _: () = {
    assert!(size_of::<CSiftZone>() == 24);
    assert!(size_of::<CChainStamp>() == 32);
    assert!(size_of::<CPlanPartList>() == 32);
    assert!(size_of::<CPlanSnapshot>() == 608);
    assert!(offset_of!(CPlanSnapshot, npartitions) == 84);
    assert!(offset_of!(CPlanSnapshot, tails) == 104);
    assert!(size_of::<CScopeRowsFull>() == 2392);
    assert!(offset_of!(CScopeRowsFull, want_extra) == 2216);
    assert!(offset_of!(CScopeRowsFull, want_filter) == 2272);
    assert!(offset_of!(CScopeRowsFull, excluded) == 2280);
    assert!(offset_of!(CScopeRowsFull, span) == 2344);
    assert!(offset_of!(CScopeRowsFull, first_owners_pm) == 2368);
    assert!(size_of::<CGranViewWrap>() == 168);
    assert!(offset_of!(CGranViewWrap, want) == 152);
    assert!(size_of::<CScopeZone>() == 24);
    assert!(size_of::<CScopeGranHead>() == 208);
    assert!(offset_of!(CScopeGranHead, time) == 40);
    assert!(offset_of!(CScopeGranHead, extra_topk) == 96);
    assert!(offset_of!(CScopeGranHead, has_filter_zone) == 168);
    assert!(offset_of!(CScopeGranHead, nabsorbed) == 200);
};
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
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_part_open_desc(rel, d.cast(), part_id, out) }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_read_section(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    tag: u16,
    out: *mut *mut c_void,
    len_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_part_read_sec(rel, part, tag, len_out, out.cast()) }
}
pub(crate) use crate::f2::scope::store::pg_leaf::sift_pg_part_section as sift_pg_w5a_part_section;
#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_granule_fits(
    part: *const sift_pg_col::host::types::CSiftPart,
    gs: *const CSiftSecDirEntry,
    gd: *const CSiftGranuleDesc,
) -> bool {
    crate::host::sift_part_granule_fits(part, gs.cast(), gd.cast())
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
pub(crate) unsafe fn sift_pg_w5a_entry_overlaps(e: *const CSiftPartitionEntry, ks: *const c_void) -> bool {
    unsafe { crate::host::sift_f2_entry_overlaps(e.cast(), ks.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_overlaps(d: *const CSiftPartDesc, ks: *const c_void) -> bool {
    unsafe { crate::host::sift_f2_part_overlaps(d.cast(), ks.cast()) }
}
pub(crate) use crate::f2::cube::api::sift_scope_build_em_live;
pub(crate) use crate::f2::scope::common::sift_f2_rel_hash;
pub(crate) use crate::f2::scope::store::list::decode_rt::scale_time as scale_time_i64;
pub(crate) use sift_f2_rel_hash as sift_pg_w5a_f2_rel_hash;
pub(crate) use sift_scope_build_em_live as sift_pg_w5a_scope_build_em_live;
pub(crate) unsafe fn ensure_parts_cx(
    p: *mut CScopeParts,
    slot: *mut *mut sift_abi::HostMemCtx,
    name: &'static core::ffi::CStr,
) -> Result<*mut sift_abi::HostMemCtx, sift_host::SiftError> {
    if unsafe { *slot }.is_null() {
        let parent = unsafe { crate::scope::store::delta::rt::sift_pg_mcxt_of(p) };
        sift_pg_base::guard::call_host(|err| unsafe {
            super::pg_leaf::sift_pg_mcxt_create(parent, name.as_ptr(), false, slot, err)
        })?;
    }
    Ok(unsafe { *slot })
}
pub(crate) unsafe fn reset_parts_gcx(p: *mut CScopeParts) -> Result<*mut sift_abi::HostMemCtx, sift_host::SiftError> {
    let gcx_slot = unsafe { &mut (*p).gcx };
    if gcx_slot.is_null() {
        let parent = unsafe { crate::scope::store::delta::rt::sift_pg_mcxt_of(p) };
        sift_pg_base::guard::call_host(|err| unsafe {
            super::pg_leaf::sift_pg_mcxt_create(parent, c"sift scope granule".as_ptr(), false, gcx_slot, err)
        })?;
    } else {
        sift_pg_base::guard::call_host(|err| unsafe {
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
        let mut part = core::ptr::null_mut();
        unsafe {
            let rel = (*p_ptr).rel;
            let mcxt = crate::scope::store::delta::rt::sift_pg_mcxt_of(p_ptr);
            crate::pg_result(rel, || {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
                sift_pg_w5a_part_open_desc(rel, &s.d, s.part_id as u32, &mut part)
            });
        }
        s.part = part;
    }
    s.part
}

sift_pg_base::from_zeros!(CScopeRowsFull);
sift_pg_base::from_zeros!(CGranViewWrap);

sift_pg_base::from_zeros!(CScopeGranHead);
