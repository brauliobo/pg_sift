//! Hooks into `sift-ffi`: pg host.

crate::agg_plan_hooks! {
    pg_host: PgHostHooks;
    [] safe fn pg_special_vars() -> (u32, u32, u32);
    [unsafe ] unsafe fn explain_group(open: bool, es: *mut core::ffi::c_void, grp: *const core::ffi::c_char, label: *const core::ffi::c_char, labeled: bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn explain_int(es: *mut core::ffi::c_void, label: *const core::ffi::c_char, unit: *const core::ffi::c_char, val: i64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn explain_text(es: *mut core::ffi::c_void, label: *const core::ffi::c_char, val: *const core::ffi::c_char, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn explain_uint(es: *mut core::ffi::c_void, label: *const core::ffi::c_char, unit: *const core::ffi::c_char, val: u64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn mcxt_alloc(cx: *mut core::ffi::c_void, bytes: usize, zero: bool, out: *mut *mut core::ffi::c_void, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn mcxt_delete(cx: *mut core::ffi::c_void);
    [unsafe ] unsafe fn mcxt_pfree(ptr: *mut core::ffi::c_void);
    [unsafe ] unsafe fn mcxt_reset(cx: *mut core::ffi::c_void);
    [unsafe ] unsafe fn ord_buffile_create(cx: *mut core::ffi::c_void, out: *mut *mut sift_abi::HostBufFile, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn ord_buffile_tell(f: *mut sift_abi::HostBufFile, fileno: *mut core::ffi::c_int, offset: *mut i64);
    [unsafe ] unsafe fn ord_ctx_mem(cx: *mut core::ffi::c_void, recurse: bool) -> u64;
    [unsafe ] unsafe fn ord_phase_visit(which: u32);
    [unsafe ] unsafe fn ord_work_mem_bytes() -> usize;
}
