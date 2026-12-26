//! Hooks into `sift-ffi`'s f1 side.

crate::agg_exec_hooks! {
    f1: F1Hooks;
    [unsafe extern "C" ] unsafe fn sift_col_decimal_to_w128(txt: *const core::ffi::c_char, scale: core::ffi::c_int, out: *mut crate::shared::table_col_ktab::SiftW128C) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_dir_free(snap: *mut core::ffi::c_void);
}
