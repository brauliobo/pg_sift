use super::*;
#[derive(Debug)]
pub struct CsysHost {
    pub sift_dsm_attach: sift_pg_base::host_type!(
        c_unsafe,
        (*const c_char, usize, SiftDsmInitFn, *mut bool, *const c_char, *const c_char, bool),
        *mut c_void
    ),
    pub sift_dsm_find: sift_pg_base::host_type!(c_unsafe, (*const c_char, *mut usize), *mut c_void),
    pub sift_dsm_try: sift_pg_base::host_type!(c_unsafe, (*const c_char, usize, SiftDsmInitFn), *mut c_void),
    pub sift_dsm_try_warm: sift_pg_base::host_type!(c_unsafe, (*const c_char, usize, SiftDsmInitFn, bool), *mut c_void),
    pub sift_dsm_why: sift_pg_base::host_type!(c_safe, (), *const c_char),
    pub sift_api_shrink_blocked_by: sift_pg_base::host_type!(c_safe, (u16), *const c_char),
    pub sift_inspect_set_busy: sift_pg_base::host_type!(rs_unsafe, (*mut CApiSpace, bool), ()),
    pub vis_begin: sift_pg_base::host_type!(rs_unsafe, (*mut sift_pg_base::abi::engine::CSiftVis, *mut sift_abi::HostRel, *mut sift_abi::HostSnap, *mut sift_abi::HostRel, u32), Result<(), sift_host::SiftError>),
    pub vis_visible_blocks: sift_pg_base::host_type!(rs_unsafe, (*mut sift_pg_base::abi::engine::CSiftVis, &[u32], &mut [u64]), Result<(), sift_host::SiftError>),
    pub vis_filter_page: sift_pg_base::host_type!(rs_unsafe, (*mut sift_pg_base::abi::engine::CSiftVis, u32, &mut [u64; sift_abi::format::SIFT_OFFMASK_WORDS]), Result<c_int, sift_host::SiftError>),
    pub vis_range_visible: sift_pg_base::host_type!(rs_unsafe, (*mut sift_pg_base::abi::engine::CSiftVis, u32, u32), Result<bool, sift_host::SiftError>),
    pub vis_stream: sift_pg_base::host_type!(rs_unsafe, (*mut sift_pg_base::abi::engine::CSiftVis, sift_pg_base::abi::engine::SiftVisNextFn, *mut c_void, bool), Result<(), sift_host::SiftError>),
    pub sift_vis_end: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CSiftVis), ()),
    pub sift_vis_stream_end: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_base::abi::engine::CSiftVis), ()),
}
