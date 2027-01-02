use sift_pg_f2_storage::host::CsysHost;
pub(super) const CSYS_HOST: CsysHost = CsysHost {
    sift_dsm_attach: crate::sys::csys::dsmreg_entry::sift_dsm_attach,
    sift_dsm_find: crate::sys::csys::dsmreg_entry::sift_dsm_find,
    sift_dsm_try: crate::sys::csys::dsmreg_entry::sift_dsm_try,
    sift_dsm_try_warm: crate::sys::csys::dsmreg_entry::sift_dsm_try_warm,
    sift_dsm_why: crate::sys::csys::shm_dsmreg::sift_dsm_why,
    sift_api_shrink_blocked_by: crate::sys::csys::sql_api::sift_api_shrink_blocked_by,
    sift_inspect_set_busy: crate::sys::csys::sql_api::sift_inspect_set_busy,
    vis_begin: |v, h, s, i, d| unsafe {
        crate::sys::csys::vis_entry::vis_begin(&mut *v, &*h, s.as_ref(), i.as_ref(), d)
    },
    vis_visible_blocks: crate::sys::csys::vis_entry::vis_visible_blocks,
    vis_filter_page: crate::sys::csys::vis_entry::vis_filter_page,
    vis_range_visible: crate::sys::csys::vis_entry::vis_range_visible,
    vis_stream: crate::sys::csys::vis_entry::vis_stream,
    sift_vis_end: crate::sys::csys::vis_entry::sift_vis_end,
    sift_vis_stream_end: crate::sys::csys::vis_entry::sift_vis_stream_end,
};
