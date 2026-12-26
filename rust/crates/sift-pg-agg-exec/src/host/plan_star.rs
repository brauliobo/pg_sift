//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_star: PlanStarHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_star_map(r: *mut core::ffi::c_void, src: *const core::ffi::c_char);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_passes(r: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_cache(r: *const core::ffi::c_void, hits: *mut u32, built: *mut u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_key_filters(r: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_leaf_reads(r: *const core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_shared(r: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_star_gather_bits(d_ptr: *const crate::shared::plan_abi_star::CSiftStarDim, pay: core::ffi::c_int, dim_row: *const u32, n: u16, out: *mut u64, valid_out: *mut u64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_star_gather_datum(d_ptr: *const crate::shared::plan_abi_star::CSiftStarDim, pay: core::ffi::c_int, dim_row: *const u32, n: u16, out: *mut u64, valid_out: *mut u64);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_star_gather_str(d_ptr: *const crate::shared::plan_abi_star::CSiftStarDim, pay: core::ffi::c_int, dim_row: *const u32, n: u16, out: *mut crate::abi::vec::CSiftStrView, valid_out: *mut u64);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_close(r: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_found_stats(r: *const core::ffi::c_void) -> *const core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_immutable(r: *const core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_next_raw(r: *mut core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_one_pass(r: *const core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_open(r: *mut core::ffi::c_void, pass: u32, scans: u32) -> u32;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_open_deferred(r: *mut core::ffi::c_void, scans: u32, d: core::ffi::c_int) -> u32;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_open_raw(r: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_reusable(r: *const core::ffi::c_void) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_star_flat_bytes(r: *const core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_star_flat_write(r: *const core::ffi::c_void, dst: *mut core::ffi::c_char) -> u64;
}
