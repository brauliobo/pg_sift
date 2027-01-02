crate::agg_exec_hooks! {
    plan_ir: PlanIrHooks;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_star_reads(x: Option<&crate::abi::spec::CSiftAggExt>, d: core::ffi::c_int, rows: f64, width: f64) -> (f64, Option<f64>);
    [] safe fn sift_agg_refusal_row(i: core::ffi::c_int) -> Option<&'static core::ffi::CStr>;
    [] safe fn sift_shape_datebin(s: &crate::shared::plan::ir_shape_refuse::SiftDateBinShape, out: &mut crate::shared::plan::ir_shape_refuse::SiftDateBin) -> core::ffi::c_int;
    [] safe fn sift_shape_winx(s: &core::ffi::c_void) -> core::ffi::c_int;
}
