//! Hooks into `sift-ffi`'s pg side.

crate::agg_exec_hooks! {
    pg_host: PgHostHooks;
    #[cfg(feature = "host-pg")] [] safe fn pg_special_vars() -> (u32, u32, u32);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn explain_group(open: bool, es: *mut core::ffi::c_void, grp: *const core::ffi::c_char, label: *const core::ffi::c_char, labeled: bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn explain_int(es: *mut core::ffi::c_void, label: *const core::ffi::c_char, unit: *const core::ffi::c_char, val: i64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn explain_text(es: *mut core::ffi::c_void, label: *const core::ffi::c_char, val: *const core::ffi::c_char, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn explain_uint(es: *mut core::ffi::c_void, label: *const core::ffi::c_char, unit: *const core::ffi::c_char, val: u64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn mcxt_delete(cx: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn mcxt_pfree(ptr: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn mcxt_reset(cx: *mut core::ffi::c_void);
}
