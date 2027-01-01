use core::ffi::c_void;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::mcxt_current;
use sift_pg_base::pg_try_status_fns;

sift_pg_base::pg_status! {
    pub(crate) fn sift_pg_f2scan_cdi_snapshot_map(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPartitionEntry, p_2: *mut sift_abi::handles::SiftPartTailView, p_3: *mut sift_abi::handles::SiftPart, p_4: *mut sift_abi::handles::SiftXidCache, p_5: *mut *mut sift_abi::handles::SiftColDeltaPartMap, u64_0: u64);
    pub(crate) fn sift_pg_f2scan_cdi_walk_group(p_0: *mut sift_pg_base::abi::CSiftColDeltaPatch, p_1: *mut c_void, p_2: *mut c_void);
    pub(crate) fn sift_pg_f2scan_col_delta_patches_all(p_0: *mut sift_abi::handles::SiftColDeltaGranMap, p_1: *mut sift_abi::handles::SiftF2GranOffer, p_2: *mut sift_abi::handles::SiftPreaggCubeDesc, p_3: *mut c_void, p_4: *mut c_void, u32_0: u32);
    pub(crate) fn sift_pg_f2scan_lazy_granule_open_desc(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut sift_abi::ffi::CSiftGranuleDesc, p_3: *mut sift_abi::handles::SiftLazyGranule, p_4: *mut *mut sift_abi::handles::SiftGranuleView, u32_0: u32);
    pub(crate) fn sift_pg_f2scan_chunk_open_col(p_0: *mut sift_abi::handles::SiftGranuleView, i32_2: i32, i32_3: *mut i32);
    pub(crate) fn sift_pg_f2scan_vec_cursor_decode(p_0: *mut sift_abi::handles::SiftGranVecCursor, p_1: *mut sift_abi::handles::SiftVec, p_2: *mut *mut u64, b_0: *mut bool, u32_0: u32, u32_1: u32);
    pub(crate) fn sift_pg_f2scan_tier_pf_enqueue(p_0: *mut sift_abi::handles::SiftTierPrefetch, p_1: *mut sift_abi::handles::SiftTierRawRange, i32_1: i32);
    pub(crate) fn sift_pg_f2scan_tier_pf_advance(p_0: *mut sift_abi::handles::SiftTierPrefetch, u64_0: u64);
    pub(crate) fn sift_pg_f2scan_tier_pf_close(p_0: *mut sift_abi::handles::SiftTierPrefetch);
    pub(crate) fn sift_pg_f2scan_par_part_ref_set_entry(p_0: *mut sift_abi::handles::SiftParPartRef, p_1: *mut sift_abi::handles::SiftPartitionEntry, p_2: *mut sift_abi::handles::SiftPartTailView, u64_0: u64);
    #[link_name = "sift_pg_index_rescan"]
    pub(crate) fn sift_pg_f2scan_index_rescan(p_0: *mut sift_abi::HostIndexScan, p_1: *mut sift_pg_sys::pg::ScanKeyData, i32_1: i32);
    #[link_name = "sift_pg_index_endscan"]
    pub(crate) fn sift_pg_f2scan_index_endscan(p_0: *mut sift_abi::HostIndexScan);
    pub(crate) fn sift_pg_f2scan_agg_vet_begin(p_0: *mut sift_abi::handles::SiftAggVet, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap, p_3: *mut sift_abi::handles::SiftAggScanStats);
    pub(crate) fn sift_pg_f2scan_agg_vet_mask(p_0: *mut sift_abi::handles::SiftAggVet, p_1: *mut u64, p_2: *mut c_void, u32_0: *mut u32, i32_1: i32, i32_2: i32);
    pub(crate) fn sift_pg_f2scan_agg_vet_fetch(p_0: *mut sift_abi::handles::SiftAggVet, b_0: *mut bool, u64_0: u64);
}

pg_try_status_fns! {
    pub(crate) sift_pg_f2scan_part_inserts_visible(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut sift_abi::HostSnap, b_0: *mut bool) => *b_0 = sift_pg_f2_storage::storage::root::trampolines::sift_part_inserts_visible(&*p_0, &*p_1, p_2.as_ref());
    pub(crate) sift_pg_f2scan_l0_slab_stamp(p_0: *mut sift_abi::HostRel, u32_0: u32, u64_0: u64, u64_1: *mut u64, u64_2: *mut u64) => {
        let cs = sift_pg_f2_storage::storage::l0::ops::slab::sift_l0_slab_stamp(p_0, u64_0, u32_0);
        *u64_1 = cs.count as u64;
        *u64_2 = cs.pages as u64;
    };
    pub(crate) sift_pg_f2scan_f2_slab_desc_read(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftF2Store, p_2: *mut sift_abi::handles::SiftPartitionEntry, p_3: *mut sift_pg_base::abi::CSiftPartDesc, b_0: *mut bool, u32_0: u32) => *b_0 = sift_pg_f2_storage::storage::root::scan::slab_view::sift_f2_slab_desc_read(&*p_0, &*p_1.cast(), &*p_2.cast(), u32_0, &mut *p_3.cast(), &*mcxt_current());
    pub(crate) sift_pg_f2scan_cdi_map_patch(p_0: *mut sift_abi::handles::SiftColDeltaPartMap, p_1: *mut sift_abi::handles::SiftColSchema, p_2: *mut sift_abi::handles::ColView, p_3: *mut sift_abi::HostMemCtx, u32_0: u32, i32_1: i32) => {
        let schema = &*p_1.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftColSchema>();
        sift_pg_f2_storage::storage::col_delta::srv_scan::sift_cdi_map_patch(
            p_0.cast::<sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaPartMap>().as_ref(),
            schema,
            u32_0,
            sift_pg_base::guard::opt_slice_mut(p_2.cast(), schema.ncols()),
            i32_1,
            &*p_3,
        )
    };
    pub(crate) sift_pg_f2scan_col_delta_part_att_bloom(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPartitionEntry, p_2: *mut sift_abi::handles::SiftPartTailView, p_3: *mut sift_pg_base::abi::CSiftPartDesc, p_4: *mut sift_abi::handles::SiftTblVis, _b_0: bool, u64_0: u64, u64_1: *mut u64) => *u64_1 = sift_pg_table::cd::api_io::sift_col_delta_part_att_bloom(p_0, p_1, p_2, p_3.cast(), p_4, u64_0, *u64_1);
    pub(crate) sift_pg_f2scan_col_delta_scan_set_view(p_0: *mut sift_abi::handles::SiftColDeltaScan, p_1: *mut sift_abi::handles::SiftPlanSnapshot) => { let _ = sift_pg_table::cd::scan::sift_col_delta_scan_set_view(p_0.cast(), p_1.cast()); };
    pub(crate) sift_pg_f2scan_dv_read(p_0: *mut sift_abi::HostRel, p_1: *mut sift_pg_base::abi::CSiftPartDesc, p_2: *mut u16, p_3: *mut *mut sift_abi::handles::SiftDv, u32_0: u32) => *p_3 = sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_read(p_0, p_1.cast(), u32_0, p_2).cast();
    pub(crate) sift_pg_f2scan_dv_conflict_out(p_0: *mut sift_abi::handles::SiftDvGran, p_1: *mut sift_abi::HostRel, p_2: *mut sift_abi::HostSnap) => sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_conflict_out(p_0.cast(), &*p_1, p_2);
    pub(crate) sift_pg_f2scan_dv_visible_rows(p_0: *mut sift_abi::handles::SiftDvGran, p_1: *mut sift_abi::HostSnap, p_2: *mut u16, u32_0: *mut u32, u32_1: u32) => *u32_0 = sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_visible_rows(p_0.cast(), p_1, p_2, u32_1 as u16) as u32;
    pub(crate) sift_pg_f2scan_dv_refresh_desc(p_0: *mut sift_abi::HostRel, p_1: *mut sift_pg_base::abi::CSiftPartDesc) => { let _ = sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_refresh_desc(&*p_0, p_1.cast()); };
    pub(crate) sift_pg_f2scan_granule_point_strs(p_0: *mut sift_abi::handles::SiftGranuleView, p_1: *mut sift_pg_base::abi::CSiftStrCell, u32_0: u32, i32_2: i32) => {
        let row = u32_0 as u16;
        sift_pg_col::gran::chunk_api::sift_granule_point_strs(p_0.cast(), i32_2, &raw const row, 1, p_1);
    };
    pub(crate) sift_pg_f2scan_granule_point_ints(p_0: *mut sift_abi::handles::SiftGranuleView, p_1: *mut i64, p_2: *mut bool, u32_0: u32, i32_2: i32) => {
        let row = u32_0 as u16;
        sift_pg_col::gran::chunk_api::sift_granule_point_ints(p_0.cast(), i32_2, &raw const row, 1, p_1, p_2);
    };
    pub(crate) sift_pg_f2scan_f2_rowbuf_view(p_0: *mut sift_abi::HostRowBuf, p_1: *mut *mut sift_abi::handles::ColView, i32_1: i32) => ptr::write((*p_1).cast(), sift_pg_f2_storage::storage::root::view::sift_f2_rowbuf_view(&*p_0.cast(), i32_1));
    pub(crate) sift_pg_f2scan_rowbuf_cell(p_0: *mut sift_abi::HostRowBuf, p_1: *mut *mut sift_pg_base::abi::CSiftCell, i32_1: i32, i32_2: i32) => ptr::write((*p_1).cast(), sift_pg_f2_storage::storage::l0::rowbuf::buf_granule::sift_rowbuf_cell(p_0.cast(), i32_1, i32_2));
    pub(crate) sift_pg_f2scan_point_dir_cands(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut sift_abi::handles::SiftPointDir, p_3: *mut sift_abi::handles::SiftColSchema, p_4: *mut sift_abi::handles::SiftColPred, p_5: *mut sift_abi::handles::SiftPointCands, b_0: *mut bool, i32_1: i32) => *b_0 = sift_pg_f2_storage::storage::part::point_dir::candidates::sift_point_dir_cands(&*p_0, &*p_1.cast(), &*p_2.cast(), &*p_3, sift_pg_base::guard::opt_slice(p_4.cast(), i32_1.max(0) as usize), mcxt_current().as_ref(), &mut *p_5.cast());
    pub(crate) sift_pg_f2scan_tier_host_pf_open(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftTierRemote, p_2: *mut *mut sift_abi::handles::SiftTierPrefetch) => *p_2 = sift_pg_f2_storage::storage::tier::build_anchor::sift_tier_host_pf_open(&*p_0, p_1).cast();
    pub(crate) sift_pg_f2scan_f2_granule_spans(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::handles::SiftPart, p_2: *mut sift_abi::handles::SiftF2Rel, p_3: *mut sift_abi::handles::SiftF2KeySet, p_4: *mut sift_abi::handles::SiftKeyPlan, p_5: *mut sift_pg_base::abi::CSiftF2Spans, p_6: *mut c_void, i32_1: *mut i32) => {
        let cx = if p_6.is_null() { mcxt_current() } else { p_6.cast() };
        *i32_1 = sift_pg_f2_storage::storage::part::prune::time_bounds::sift_f2_granule_spans(p_0, p_1.cast(), p_2.cast(), p_3.cast(), p_4.cast(), p_5.cast(), cx);
    };
    pub(crate) sift_pg_f2scan_f2_stream_parts(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, p_2: *mut c_void, p_3: *mut c_void, p_4: *mut c_void, p_5: *mut c_void, u64_0: u64, u64_1: *mut u64) => *u64_1 = sift_pg_f2_storage::storage::root::scan::par::sift_f2_stream_parts(&*p_0, p_1.as_ref(), u64_0 as usize, sift_pg_f2_storage::storage::root::HostCallback::from_raw(p_2,p_3), sift_pg_f2_storage::storage::root::HostCallback::from_raw(p_4,p_5)) as u64;
    pub(crate) sift_pg_f2scan_f2_stream_ref(p_0: *mut sift_abi::handles::SiftPlanStream, p_1: *mut sift_abi::handles::SiftParPartRef) => sift_pg_f2_storage::storage::root::scan::par::sift_f2_stream_ref(&mut *p_0.cast(), &*p_1.cast());
    pub(crate) sift_pg_f2scan_f2_scan_morsel_begin(p_0: *mut sift_abi::HostIndexScan, p_1: *mut c_void, p_2: *mut c_void, p_3: *mut i32, p_4: *mut sift_abi::handles::SiftPendDelIndex, i32_1: i32) => sift_pg_f2_storage::storage::root::scan::par::sift_f2_scan_morsel_begin(&*p_0, sift_pg_f2_storage::storage::root::HostCallback::from_raw(p_1,p_2), sift_pg_base::guard::opt_slice(p_3,i32_1.max(0) as usize), p_4.as_ref());
    pub(crate) sift_pg_f2scan_f2_par_plan_build(p_0: *mut sift_abi::HostIndexScan, p_1: *mut sift_abi::handles::SiftParPlan) => sift_pg_f2_storage::storage::root::scan::par::sift_f2_par_plan_build(p_0, p_1.cast());
    pub(crate) sift_pg_f2scan_f2_par_plan_stream(p_0: *mut sift_abi::HostIndexScan, p_1: *mut c_void, p_2: *mut c_void, u64_0: u64) => sift_pg_f2_storage::storage::root::scan::par::sift_f2_par_plan_stream(p_0, u64_0 as usize, p_1, p_2);
    pub(crate) sift_pg_f2scan_f2_store_scan_sink(p_0: *mut sift_abi::handles::SiftStoreScanOpts, p_1: *mut c_void, p_2: *mut c_void) => sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_sink(p_0.cast(), p_1, p_2);
    pub(crate) sift_pg_f2scan_f2_store_scan_morsel_begin(p_0: *mut sift_abi::handles::SiftStoreScan, p_1: *mut u64) => sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_morsel_begin(p_0.cast(), p_1);
    pub(crate) sift_pg_f2scan_f2_store_morsel_stream(p_0: *mut sift_abi::handles::SiftStoreScan, p_1: *mut c_void, p_2: *mut c_void) => sift_pg_f2_storage::storage::store::scan::sift_f2_store_morsel_stream(p_0.cast(), p_1, p_2);
    pub(crate) sift_pg_f2scan_vis_f2_current(p_0: *mut sift_abi::handles::SiftVisF2Guard, b_0: *mut bool) => *b_0 = sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_current(p_0.cast());
    pub(crate) sift_pg_f2scan_f2_store_scan_close(p_0: *mut sift_abi::handles::SiftStoreScan) => sift_pg_f2_storage::storage::store::scan::sift_f2_store_scan_close(p_0.cast());
    pub(crate) sift_pg_f2scan_agg_vet_end(p_0: *mut sift_abi::handles::SiftAggVet) => sift_pg_f2_scope::scope::unnest::run::host::sift_agg_vet_end(p_0);
}

#[inline]
pub(crate) unsafe fn sift_pg_f2scan_index_beginscan(
    p_0: *mut sift_abi::HostRel,
    p_1: *mut sift_abi::HostRel,
    p_2: *mut sift_abi::HostSnap,
    p_3: *mut *mut sift_abi::HostIndexScan,
    i32_1: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match sift_pg_agg_plan::plan::host::inlines::sift_index_beginscan(p_0.cast(), p_1.cast(), p_2, i32_1 as i64) {
        Ok(v) => {
            // SAFETY: Caller provides a valid output pointer.
            unsafe { *p_3 = v.cast() };
            SiftStatus::Ok
        }
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
