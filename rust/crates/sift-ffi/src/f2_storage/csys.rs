use sift_pg_f2_storage::host::CsysHost;
pub(super) const CSYS_HOST: CsysHost = CsysHost {
    sift_dsm_attach: crate::sys::csys::dsmreg_entry::sift_dsm_attach,
    sift_dsm_find: crate::sys::csys::dsmreg_entry::sift_dsm_find,
    sift_dsm_try: crate::sys::csys::dsmreg_entry::sift_dsm_try,
    sift_dsm_try_warm: crate::sys::csys::dsmreg_entry::sift_dsm_try_warm,
    sift_dsm_why: crate::sys::csys::shm_dsmreg::sift_dsm_why,
    sift_api_shrink_blocked_by: crate::sys::csys::sql_api::sift_api_shrink_blocked_by,
    sift_inspect_set_busy: crate::sys::csys::sql_api::sift_inspect_set_busy,
    sift_rs_vis_begin: crate::sys::csys::vis::sift_rs_vis_begin,
    sift_rs_vis_blocks_allvisible: crate::sys::csys::vis::sift_rs_vis_blocks_allvisible,
    sift_rs_vis_filter_page: crate::sys::csys::vis::sift_rs_vis_filter_page,
    sift_rs_vis_range_allvisible: crate::sys::csys::vis::sift_rs_vis_range_allvisible,
    sift_rs_vis_stream_begin: crate::sys::csys::vis::sift_rs_vis_stream_begin,
    sift_vis_end: crate::sys::csys::vis::sift_vis_end,
    sift_vis_stream_end: crate::sys::csys::vis::sift_vis_stream_end,
};
