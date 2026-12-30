use core::ffi::c_void;
use sift_abi::handles::{
    AggVisMap, CardShmKey, ColView, SiftAggGroup, SiftAggSpec, SiftAggVet, SiftCardJoint,
    SiftCardPartition, SiftCardStatsView, SiftColDeltaGranMap, SiftColDeltaPartMap,
    SiftColDeltaPatchIter, SiftColMetaPageData, SiftDeltaReader, SiftDerivedLedger,
    SiftDerivedRecord, SiftDvGran, SiftF2PartPin, SiftF2Store, SiftGranuleView, SiftLazyGranule,
    SiftParPartRef, SiftPart, SiftPlanSnapshot, SiftPreaggCostSynopsis, SiftPreaggCubeStats,
    SiftPreaggFamilyMeta, SiftPreaggPart, SiftSampleGranule, SiftVariantExcSummary, SiftVisF2Guard,
    SiftXidCache,
};
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2store_agg_vis_map(p_0: *mut AggVisMap, p_1: *mut sift_abi::HostMemCtx);
    pub(super) fn sift_pg_f2store_vis_f2_begin(p_0: *mut AggVisMap, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, u_0: u64);
    pub(super) fn sift_pg_f2store_heap(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::HostSnap, p_2: *mut *mut sift_abi::HostMemCtx);
    pub(super) fn sift_pg_f2store_sparse(p_0: *mut AggVisMap, b_0: bool);
    pub(super) fn sift_pg_f2store_vis_part_inserts_settled(p_0: *mut SiftAggVet, p_1: *mut sift_pg_base::abi::CSiftPartDesc, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_vis_f2_desc(p_0: *mut AggVisMap, p_1: *mut sift_pg_base::abi::CSiftPartDesc, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_vis_f2_current(p_0: *mut AggVisMap, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_col_deletes_heard(p_0: *mut SiftAggVet, p_1: *mut sift_abi::HostRel);
    pub(super) fn sift_pg_f2store_f2_deletes_heard_ver(p_0: *mut SiftAggVet, p_1: *mut sift_abi::HostRel, u_0: *mut u64);
    pub(super) fn sift_pg_f2store_vis_f2_current_100_9(p_0: *mut SiftAggVet, p_1: *mut SiftVisF2Guard, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_vet_fetch(p_0: *mut SiftAggVet, u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_visibilitymap_get_status(p_0: *mut AggVisMap, p_1: *mut sift_abi::HostRel, w_1: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_vm_dirty_build(p_0: *mut AggVisMap, p_1: *mut sift_abi::HostRel, w_1: u32, w_2: u32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_vm_dirty_free(p_0: *mut AggVisMap);
    pub(super) fn sift_pg_f2store_sparse_100_14(p_0: *mut *mut AggVisMap, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: *mut bool);
    pub(super) fn sift_pg_f2store_cache_room(u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_cache_register(p_0: *mut c_void, p_1: *mut c_void);
    pub(super) fn sift_pg_f2store_cache_commit(b_0: *mut bool);
    pub(super) fn sift_pg_f2store_agg_acc_combine(p_0: *mut SiftAggSpec, p_1: *mut SiftAggGroup, p_2: *mut sift_pg_base::abi::CAggAcc, s_0: i32);
    pub(super) fn sift_pg_f2store_live(p_0: *mut *mut c_void, p_1: *mut *mut i64, p_2: *mut *mut bool, u_0: *mut u64, s_0: *mut i32, b_0: *mut bool);
    pub fn sift_pg_f2store_col_meta_read_tail_inline(p_0: *mut sift_abi::HostRel, p_1: *mut *mut c_void, p_2: *mut core::ffi::c_char, u_0: u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64, u_4: *mut u64, u_5: *mut u64, u_6: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_1: *mut i32);
    pub fn sift_pg_f2store_col_meta_read_tail(p_0: *mut sift_abi::HostRel, p_2: *mut core::ffi::c_char, u_0: u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64, u_4: *mut u64, u_5: *mut u64, u_6: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32);
    pub fn sift_pg_f2store_col_meta_read_inline(p_0: *mut sift_abi::HostRel, p_1: *mut *mut c_void, u_2: *mut u64, u_3: *mut u64, u_4: *mut u64, u_5: *mut u64, u_6: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_1: *mut i32);
    pub(super) fn sift_pg_f2store_partitions(p_0: *mut *mut c_void, p_1: *mut *mut sift_pg_base::abi::SiftPlanPartList, u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64, s_0: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_f2_card_view_alloc(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostMemCtx, w_1: u32, w_2: u32, w_3: u32);
    pub(super) fn sift_pg_f2store_view(p_0: *mut *mut c_void, p_1: *mut *mut c_void, p_2: *mut *mut SiftCardPartition, p_3: *mut *mut SiftSampleGranule, p_4: *mut *mut SiftCardJoint, p_5: *mut *mut u8, p_6: *mut *mut sift_abi::ffi::CSiftCardZone, p_7: *mut *mut CardShmKey, u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, u_3: *mut u64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, w_3: *mut u32, w_4: *mut u32, w_5: *mut u32, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool, b_1: *mut bool, b_2: *mut bool, b_3: *mut bool, b_4: *mut bool);
    pub(super) fn sift_pg_f2store_f24_ext_write_allowed(p_0: *mut sift_abi::HostRel, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_struct_read_begin(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostMemCtx);
    pub(super) fn sift_pg_f2store_f2_card_build_full(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftPlanSnapshot, p_2: *mut sift_abi::HostMemCtx, w_0: *mut u32, b_0: bool);
    pub(super) fn sift_pg_f2store_manifest_publish_lock(p_0: *mut sift_abi::HostRel, p_1: *mut u8, u_0: u64, u_1: u64, u_2: u64, u_3: u64);
    pub(super) fn sift_pg_f2store_dsm_attach(p_0: *mut *mut sift_abi::HostRel, u_0: u64, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_plan_part_anchor(p_0: *mut *mut SiftPlanSnapshot, u_0: *mut u64, w_0: *mut u32, w_1: *mut u32);
    pub(super) fn sift_pg_f2store_agg_card_leaf(p_0: *mut *mut c_void, p_1: *mut *mut sift_abi::HostIndexOptInfo, p_2: *mut *mut SiftCardStatsView, w_0: *mut u32, w_1: *mut u32, s_0: *mut i32, s_1: *mut i32, s_2: *mut i32, b_0: *mut bool, b_1: *mut bool);
    pub(super) fn sift_pg_f2store_part_open_desc(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_pg_base::abi::CSiftPartDesc, w_1: u32, b_0: bool);
    pub(super) fn sift_pg_f2store_part_dict_load(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftPart, w_1: u32, s_0: i32);
    pub(super) fn sift_pg_f2store_f2_pin_range_zone(p_0: *mut *mut sift_abi::HostRel, p_1: *mut *mut SiftF2PartPin, i_0: *mut i64, i_1: *mut i64, i_2: *mut i64, i_3: *mut i64, w_0: *mut u32, w_1: *mut u32, w_2: *mut u32, s_0: *mut i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_f2_pin_hold(p_0: *mut *mut sift_abi::HostRel, p_1: *mut *mut c_void, p_2: *mut *mut sift_abi::ffi::CSiftGranuleDesc, p_3: *mut *mut SiftVariantExcSummary, w_1: *mut u32, s_0: *mut i32, b_0: *mut bool);
    #[link_name = "sift_pg_f2scan_f2_pin_unhold"]
    pub(super) fn sift_pg_f2store_f2_pin_unhold(p_0: *mut SiftF2PartPin);
    pub(super) fn sift_pg_f2store_lazy_granule_open_desc(p_0: *mut *mut sift_abi::HostRel, p_1: *mut *mut c_void, p_2: *mut *mut sift_abi::ffi::CSiftGranuleDesc, w_1: *mut u32);
    pub(super) fn sift_pg_f2store_lazy_granule_load(p_0: *mut sift_abi::HostRel, p_1: *mut SiftLazyGranule, p_2: *mut i32, u_0: *mut u64, s_0: *mut i32, s_1: i32);
    pub(super) fn sift_pg_f2store_granule_tids(p_0: *mut SiftGranuleView, p_1: *mut u64, p_2: *mut SiftColDeltaPartMap, p_3: *mut SiftDvGran, p_4: *mut sift_abi::HostSnap, p_5: *mut u64, w_1: u32, s_0: i32, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_granule_strs(p_0: *mut SiftGranuleView, p_1: *mut sift_pg_base::abi::CSiftStrCell, p_2: *mut u8, s_0: i32);
    pub(super) fn sift_pg_f2store_col_delta_patch_next(p_0: *mut *mut c_void);
    pub(super) fn sift_pg_f2store_par_part_entry(p_0: *mut sift_abi::HostRel, p_1: *mut SiftParPartRef, p_2: *mut SiftPart, p_3: *mut SiftXidCache, p_4: *mut SiftDeltaReader, p_5: *mut sift_abi::HostSnap);
    pub(super) fn sift_pg_f2store_next(p_0: *mut *mut SiftDeltaReader);
    pub(super) fn sift_pg_f2store_close(p_0: *mut SiftDeltaReader);
    pub(super) fn sift_pg_f2store_f2_view_part_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftF2Store, p_2: *mut sift_pg_base::abi::CSiftPartDesc, s_0: i32);
    pub(super) fn sift_pg_f2store_derived_link_gen(p_1: *mut *mut SiftColMetaPageData, u_0: *mut u64, u_1: *mut u64, u_2: *mut u64, w_0: *mut u32, w_1: *mut u32);
    pub(super) fn sift_pg_f2store_hdr(p_0: *mut SiftPreaggCostSynopsis, p_1: *mut c_void, u_0: *mut u64, w_0: *mut u32, w_1: *mut u32);
    pub(super) fn sift_pg_f2store_cube(p_0: *mut SiftPreaggCostSynopsis, u_0: *mut u64, u_1: *mut u64, w_0: *mut u32, w_1: u32, w_2: *mut u32);
    pub(super) fn sift_pg_f2store_preagg_cost_synopsis_to_family_meta(p_0: *mut SiftPreaggCostSynopsis, p_1: *mut SiftPreaggFamilyMeta);
    pub(super) fn sift_pg_f2store_derived_ledger_read(p_0: *mut sift_abi::HostRel, p_1: *mut SiftColMetaPageData, p_2: *mut SiftDerivedLedger, b_0: bool);
    pub fn sift_pg_f2store_derived_meta_has_dir(p_1: *mut c_void, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_derived_dir_read(p_0: *mut sift_abi::HostRel, p_1: *mut SiftColMetaPageData, p_2: *mut SiftDerivedLedger, p_3: *mut SiftDerivedRecord, b_0: bool);
    pub(super) fn sift_pg_f2store_derived_record(p_0: *mut *mut SiftDerivedRecord, p_2: *mut SiftDerivedLedger, u_0: u64);
    pub(super) fn sift_pg_f2store_derived_get(p_0: *mut *mut SiftDerivedRecord, p_2: *mut SiftDerivedLedger, p_3: *mut SiftDerivedRecord, s_1: i32);
    pub(super) fn sift_pg_f2store_derived_cursor_find(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftColMetaPageData, p_2: *mut SiftDerivedLedger, u_0: u64, w_1: u32, b_0: bool);
    pub(super) fn sift_pg_f2store_horizon_read_guard(p_0: *mut sift_abi::HostRel, b_0: *mut bool);
    pub(super) fn sift_pg_f2store_horizon_read_unguard(p_0: *mut sift_abi::HostRel, b_0: bool);
    pub(super) fn sift_pg_f2store_preagg_summary_open(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftPart);
    pub(super) fn sift_pg_f2store_preagg_part_cube_stats(p_0: *mut SiftPreaggPart, p_1: *mut *mut SiftPreaggCubeStats, s_1: i32);
}
sift_pg_base::pg_try_status_fns! {
    pub(super) sift_pg_f2store_plan_cache_get(p_0: *mut *mut sift_abi::HostRel, p_1: *mut sift_abi::HostMemCtx) => *p_0 = crate::storage::root::cache::sift_plan_cache_get(*p_0, p_1).cast::<sift_abi::HostRel>().cast_mut();
    pub(super) sift_pg_f2store_f2_slab_view(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftF2Store, p_2: *mut SiftPlanSnapshot, p_3: *mut sift_abi::HostMemCtx) => *p_0 = crate::storage::root::scan::slab_view::sift_f2_slab_view(*p_0, p_1.cast(), p_2.cast(), p_3).cast::<sift_abi::HostRel>().cast_mut();
    pub(super) sift_pg_f2store_part_section(p_0: *mut *mut c_void, w_1: u32) => { let p = *p_0; *p_0 = crate::storage::part::base::read::sift_part_section(p.cast(), w_1 as u16).cast::<c_void>().cast_mut(); };
    pub(super) sift_pg_f2store_part_read_section_bytes(p_0: *mut sift_abi::HostRel, p_1: *mut SiftPart, p_2: *mut sift_abi::ffi::CSiftSecDirEntry, p_3: *mut c_void, u_0: u64, u_1: u64) => crate::storage::part::base::api::sift_part_read_section_bytes(p_0, p_1.cast(), p_2.cast(), u_0, u_1, p_3.cast());
    pub(super) sift_pg_f2store_part_granule_dir(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftPart) => *p_0 = crate::storage::abi::sift_part_granule_dir(*p_0, p_1.cast()).cast();
    pub(super) sift_pg_f2store_f2_pin_zones(p_0: *mut *mut sift_abi::HostRel, p_1: *mut SiftF2PartPin, s_0: i32) => *p_0 = crate::storage::root::trampolines::sift_f2_pin_zones(*p_0, p_1.cast(), s_0).cast::<sift_abi::HostRel>().cast_mut();
    pub(super) sift_pg_f2store_f2_exc_has(p_0: *mut SiftVariantExcSummary, w_1: u32, s_0: i32, s_1: i32, b_0: *mut bool) => *b_0 = crate::storage::part::pin_scan::sift_f2_exc_has(p_0.cast(), s_0, w_1, s_1);
    pub(super) sift_pg_f2store_l0_slab_rows(p_0: *mut sift_abi::HostRel, u_0: *mut u64, w_1: u32, s_0: i32) => *u_0 = crate::storage::l0::ops::slab::sift_l0_slab_rows(p_0, i64::from(s_0) as u64, w_1);
    pub(super) sift_pg_f2store_f2_decode_keyp(p_0: *mut *mut c_void, s_1: i32, s_2: i32) => { let p = *p_0; *p_0 = crate::storage::root::view::sift_f2_decode_keyp(p.cast(), s_1, s_2).cast(); };
    pub(super) sift_pg_f2store_f2_decode_view(p_0: *mut sift_abi::ffi::CSiftColDef, p_1: *mut SiftGranuleView, p_2: *mut u16, p_3: *mut *mut ColView, s_1: i32, s_2: i32, s_3: i32, b_0: bool) => { let dst = *p_3; core::ptr::write(dst.cast(), crate::storage::root::view::sift_f2_decode_view(p_0.cast(), p_1.cast(), s_1, s_2, b_0, p_2, s_3)); };
    pub(super) sift_pg_f2store_f2_decode_payloads(p_0: *mut SiftGranuleView, p_1: *mut ColView, s_1: i32) => crate::storage::root::view::sift_f2_decode_payloads(p_0.cast(), s_1, p_1.cast());
    pub(super) sift_pg_f2store_col_delta_patches_of(p_0: *mut SiftColDeltaPatchIter, p_1: *mut SiftColDeltaGranMap, s_1: i32) => crate::manifest::col_delta_overlay::iter::sift_col_delta_patches_of(p_0.cast(), p_1.cast(), s_1 as i16);
}
