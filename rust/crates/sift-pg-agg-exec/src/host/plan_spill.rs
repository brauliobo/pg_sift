//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_spill: PlanSpillHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_genkey_free(k: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_genkey_intern(k: *mut core::ffi::c_void, value: usize) -> u32;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_genkey_new(cx: *mut sift_abi::HostMemCtx, typid: u32, collid: u32) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_genkey_supported(typid: u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_flush(sp: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_iter_begin(sp: *mut core::ffi::c_void, budget: u64, consume: bool) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_iter_end(it: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_iter_next(it: *mut core::ffi::c_void) -> *const crate::abi::vec::CSiftSaltedHT;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_new(shape: *const crate::abi::vec::CSiftRadixShape, buffer_budget: u64) -> *mut core::ffi::c_void;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_put_bucket_ht(sp: *mut core::ffi::c_void, bucket: u32, ht: *const crate::abi::vec::CSiftSaltedHT);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_put_ht(sp: *mut core::ffi::c_void, ht: *const crate::abi::vec::CSiftSaltedHT);
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn sift_gspill_buffer_bytes(budget: u64) -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_bytes(sp: *const core::ffi::c_void) -> u64;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_nparts(sp: *const core::ffi::c_void) -> u32;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_gspill_puts(sp: *const core::ffi::c_void) -> u32;
}
