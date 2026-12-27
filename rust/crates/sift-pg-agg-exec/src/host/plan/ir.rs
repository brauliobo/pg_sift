//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_ir: PlanIrHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_star_reads(x: *const crate::abi::spec::CSiftAggExt, d: core::ffi::c_int, rows: f64, width: f64, passes: *mut f64) -> f64;
    [unsafe extern "C" ] unsafe fn sift_agg_refusal_row(i: core::ffi::c_int, slug: *mut *const core::ffi::c_char, text: *mut *const core::ffi::c_char, action: *mut *const core::ffi::c_char, limit: *mut bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_shape_datebin(s: *const crate::shared::plan::ir_shape_refuse::SiftDateBinShape, out: *mut crate::shared::plan::ir_shape_refuse::SiftDateBin) -> core::ffi::c_int;
    [unsafe ] unsafe fn sift_shape_winx(s: *const core::ffi::c_void) -> core::ffi::c_int;
}
