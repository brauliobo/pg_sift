use super::*;
fn host() -> &'static CsysHost {
    &super::host().csys
}
sift_pg_base::host_table! {
CsysHost;
c_unsafe fn sift_dsm_attach(
    name: *const c_char,
    size: usize,
    init: SiftDsmInitFn,
    failed: *mut bool,
    what: *const c_char,
    guc: *const c_char,
    test_fail: bool,
) -> *mut c_void;
c_unsafe fn sift_dsm_find(name: *const c_char, size: *mut usize) -> *mut c_void;
c_unsafe fn sift_dsm_try(name: *const c_char, size: usize, init: SiftDsmInitFn) -> *mut c_void;
c_unsafe fn sift_dsm_try_warm(name: *const c_char, size: usize, init: SiftDsmInitFn, area: bool) -> *mut c_void;
c_safe fn sift_dsm_why() -> *const c_char;
c_safe fn sift_api_shrink_blocked_by(shrink_blocked: u16) -> *const c_char;
rs_unsafe fn sift_inspect_set_busy(space: *mut CApiSpace, busy: bool);
rs_unsafe fn sift_rs_vis_begin(
    v: *mut sift_pg_base::abi::engine::CSiftVis,
    heap: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    index: *mut sift_abi::HostRel,
    dir_version: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_vis_blocks_allvisible(
    v: *mut sift_pg_base::abi::engine::CSiftVis,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_vis_filter_page(
    v: *mut sift_pg_base::abi::engine::CSiftVis,
    blk: u32,
    offmask: *mut u64,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_vis_range_allvisible(
    v: *mut sift_pg_base::abi::engine::CSiftVis,
    lo: u32,
    hi: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
rs_unsafe fn sift_rs_vis_stream_begin(
    v: *mut sift_pg_base::abi::engine::CSiftVis,
    next: sift_pg_base::abi::engine::SiftVisNextFn,
    arg: *mut c_void,
    whole: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
c_unsafe fn sift_vis_end(v: *mut sift_pg_base::abi::engine::CSiftVis);
c_unsafe fn sift_vis_stream_end(v: *mut sift_pg_base::abi::engine::CSiftVis);
}
