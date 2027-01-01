use super::structs::{CScopeParts, CScopeSlot};
/// Exact C ABI mirror of `SiftPlanPartList` (32 bytes).
pub(crate) use crate::abi::sift_types::SiftPlanPartList as CPlanPartList;
pub(crate) use crate::f2::cube::abi::SiftScopeRowsFullC;
use crate::scope::store::cfg::structs::CGranuleView;
pub(crate) use crate::scope::store::pg::{
    count_member_first_skip, sift_pg_w5a_batch_alloc, sift_pg_w5a_batch_room, sift_pg_w5a_build_col_map,
    sift_pg_w5a_cdi_read_tids, sift_pg_w5a_col_map_info, sift_pg_w5a_dv_read_stream, sift_pg_w5a_dv_stamp,
    sift_pg_w5a_dv_visible_rows, sift_pg_w5a_granule_point_f8, sift_pg_w5a_granule_point_ints, sift_pg_w5a_in_xact_xid,
    sift_pg_w5a_l0_bounds_wanted, sift_pg_w5a_l0_slab_stamp, sift_pg_w5a_mcxt_alloc_huge, sift_pg_w5a_note_decoded,
    sift_pg_w5a_note_window, sift_pg_w5a_pag_single_day_check, sift_pg_w5a_part_granule_dir,
    sift_pg_w5a_part_granule_hdrlen, sift_pg_w5a_part_read_granule_into, sift_pg_w5a_part_read_nonnull_rows,
    sift_pg_w5a_part_read_ranges, sift_pg_w5a_part_read_tstride, sift_pg_w5a_part_read_vers,
    sift_pg_w5a_part_set_read_page, sift_pg_w5a_pdel_idx_chain, sift_pg_w5a_pdel_idx_has,
    sift_pg_w5a_pdel_may_hit_part, sift_pg_w5a_pend_del_stamp, sift_pg_w5a_pending_dead_head, sift_pg_w5a_read_mask,
    sift_pg_w5a_rowbuf_new, sift_pg_w5a_rowbuf_reparent, sift_pg_w5a_snap_is_mvcc, sift_pg_w5a_store_f2_rel,
    sift_pg_w5a_store_time_cols, sift_pg_w5a_tier_host_prime, sift_pg_w5a_tstride_build, sift_pg_w5a_xs_add,
};
#[cfg(feature = "testing")]
pub(crate) use crate::scope::store::pg::{count_nonmember_decode, count_sparse_cube_read};
/// Exact C ABI mirror of `SiftChainStamp` (32 bytes).
pub(crate) use crate::shared::CChainStamp;
/// Exact C ABI mirror of `SiftPlanSnapshot` (608 bytes).
pub(crate) use crate::shared::CPlanSnapshot;

pub(crate) use crate::shared::CSiftZone;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
/// Exact C ABI mirror of `SiftF2sGranView` (168 bytes).
#[repr(C)]
pub(crate) struct CGranViewWrap {
    pub p: *const CScopeParts,
    pub s: *const CScopeSlot,
    pub g: u32,
    pub _pad0: u32,
    pub gd: CSiftGranuleDesc,
    pub v: CGranuleView,
    pub want: *mut bool,
    pub batch: bool,
    pub projected_all: bool,
    pub _pad1: [u8; 6],
}
/// Exact C ABI mirror of `SiftTimeStride` (16 bytes).
pub(crate) use crate::abi::sift_types::CTimeStride;
pub use sift_f2_scope_store::store_slot_records::CCachedSlabRef;

const _: () = {
    assert!(size_of::<CSiftZone>() == 24);
    assert!(size_of::<CChainStamp>() == 32);
    assert!(size_of::<CPlanPartList>() == 32);
    assert!(size_of::<CPlanSnapshot>() == 608);
    assert!(size_of::<SiftScopeRowsFullC>() == 2392);
    assert!(offset_of!(SiftScopeRowsFullC, dim) == 40);
    assert!(offset_of!(SiftScopeRowsFullC, meas) == 104);
    assert!(offset_of!(SiftScopeRowsFullC, meas_null) == 1128);
    assert!(offset_of!(SiftScopeRowsFullC, want_extra) == 2216);
    assert!(offset_of!(SiftScopeRowsFullC, want_filter) == 2272);
    assert!(offset_of!(SiftScopeRowsFullC, excluded) == 2280);
    assert!(offset_of!(SiftScopeRowsFullC, span) == 2344);
    assert!(offset_of!(SiftScopeRowsFullC, first_owners_pm) == 2368);
    assert!(size_of::<CGranViewWrap>() == 168);
    assert!(offset_of!(CGranViewWrap, v) == 88);
    assert!(offset_of!(CGranViewWrap, want) == 152);
};
pub(crate) use super::pg_leaf::{
    sift_pg_corrupt as sift_pg_w5a_corrupt, sift_pg_seg_corrupt as sift_pg_w5a_seg_corrupt,
};
use super::pg_leaf::{sift_pg_part_open_desc, sift_pg_part_read_sec};
#[inline]
pub(crate) unsafe fn sift_pg_w5a_part_read_section(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    tag: u16,
    out: *mut *mut c_void,
    len_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_part_read_sec(Some(rel), part, tag, len_out, out.cast()) }
}
pub(crate) use crate::f2::cube::api::sift_scope_build_em_live;
pub(crate) use crate::f2::scope::common::sift_f2_rel_hash;
pub(crate) use crate::f2::scope::store::absorb_rt::sift_pg_dv_granule as sift_pg_w5a_dv_granule;
pub(crate) use crate::f2::scope::store::list::decode_rt::scale_time as scale_time_i64;
pub(crate) use crate::f2::scope::store::pg_leaf::sift_pg_part_section as sift_pg_w5a_part_section;
pub(crate) use crate::host::{
    sift_f2_entry_overlaps as sift_pg_w5a_entry_overlaps, sift_f2_part_overlaps as sift_pg_w5a_part_overlaps,
    sift_rowbuf_free as sift_pg_w5a_rowbuf_free,
    sift_vis_granule_inserts_settled as sift_pg_w5a_vis_granule_inserts_settled,
    sift_vis_inserted_cached as sift_pg_w5a_vis_inserted_cached, sift_xid_cache_init as sift_pg_w5a_xid_cache_init,
};
pub(crate) use sift_f2_rel_hash as sift_pg_w5a_f2_rel_hash;
pub(crate) use sift_scope_build_em_live as sift_pg_w5a_scope_build_em_live;
impl CScopeSlot {
    pub(crate) unsafe fn open_part(
        &self,
        p: &CScopeParts,
    ) -> Result<core::ptr::NonNull<sift_pg_col::host::types::CSiftPart>, sift_host::SiftError> {
        if let Some(part) = core::ptr::NonNull::new(self.part.get()) {
            return Ok(part);
        }
        unsafe {
            let _cx = sift_pg_base::pg::PgMcxtGuard::switch(p.cx);
            let part = sift_pg_part_open_desc(Some(p.relation()), &self.d, self.part_id as u32)?;
            self.part.set(part.as_ptr());
            Ok(part)
        }
    }
}
pub(crate) unsafe fn slot_part_open(p: &CScopeParts, s: &CScopeSlot) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { crate::pg_result_val(p.base_relation(), || s.open_part(p)).as_ptr() }
}

sift_pg_base::from_zeros!(CGranViewWrap);
