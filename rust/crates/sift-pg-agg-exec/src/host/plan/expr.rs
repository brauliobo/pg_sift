#[cfg(feature = "host-pg")]
use sift_abi::handles::{SiftAggBatch, SiftVexprCtx};
crate::agg_exec_hooks! {
    plan_expr: PlanExprHooks;
    [unsafe] unsafe fn sift_rs_acc_wide_overflow_err(err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe] unsafe fn sift_rs_vcal_date_to_ts(d: *mut i64, a: *const i32, n: u16, zone_from: *const i64, zone_off: *const i64, zone_n: core::ffi::c_int, chk: *const u64) -> core::ffi::c_int;
    [unsafe] unsafe fn sift_rs_vcal_date_trunc(d: *mut i64, a: *const i64, n: u16, unit: core::ffi::c_int, zone_from: *const i64, zone_off: *const i64, zone_n: core::ffi::c_int, chk: *const u64) -> core::ffi::c_int;
    [unsafe] unsafe fn sift_rs_vcal_extract(out: *mut core::ffi::c_void, a: *const core::ffi::c_void, is_date: bool, n: u16, field: core::ffi::c_int, zone_from: *const i64, zone_off: *const i64, zone_n: core::ffi::c_int, chk: *const u64, special: *mut u64);
    [] safe fn vcal_extract_scale(field: core::ffi::c_int, is_date: bool) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_cmp_op_of(name: *const core::ffi::c_char, op: *mut core::ffi::c_int) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C"] unsafe fn sift_agg_input_add_text(inp: *mut crate::shared::plan::expr_lower::CSiftAggInput, v: *const sift_pg_base::sys::pg::Var) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe extern "C"] unsafe fn sift_agg_input_add_value(inp: *mut crate::shared::plan::expr_lower::CSiftAggInput, v: *const sift_pg_base::sys::pg::Var) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe extern "C"] unsafe fn sift_agg_input_add_var(inp: *mut crate::shared::plan::expr_lower::CSiftAggInput, v: *const sift_pg_base::sys::pg::Var) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_input_attno(input: *const crate::shared::plan::expr_lower::CSiftAggInput, col: core::ffi::c_int) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_input_bind(input: *mut crate::shared::plan::expr_lower::CSiftAggInput, estate: *mut sift_abi::PgExecutorState);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_input_init_rel(inp: *mut crate::shared::plan::expr_lower::CSiftAggInput, index: *mut sift_abi::HostRel);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_input_init_table(inp: *mut crate::shared::plan::expr_lower::CSiftAggInput, tbl: *mut sift_abi::HostRel);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vec_type(typid: u32, typmod: i32, out: *mut crate::shared::plan::abi_unnest::CSiftAggInCol) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_vexpr_const_set(n: *mut crate::vexpr::types::CSiftVexprNode, typid: u32, d: u64);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_agg_vexpr_filter(ctx: *mut SiftVexprCtx, quals: *const crate::abi::agg::CSiftAggVexpr, b: *const SiftAggBatch, out: *mut u64) -> u16;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_vexpr_quals(cxt: *mut sift_abi::HostMemCtx, clauses: *const sift_abi::PgList, relid: u32, params: *mut sift_pg_base::sys::pg::ParamListInfoData, inp: *mut crate::shared::plan::expr_lower::CSiftAggInput, out: *mut sift_abi::handles::SiftAggVexpr) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_vn_prefix_of(a: *const crate::vexpr::expr_str::CSiftAggDerive, b: *const crate::vexpr::expr_str::CSiftAggDerive) -> bool;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn vx_ext_arith_f32(o: *mut f64, x: *const f64, y: *const f64, c: f64, bk: bool, code: u32, chk: *const u64, n: u16, f: *mut crate::vexpr::kern::CVexprFail);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn vx_ext_arith_i16(o: *mut i32, x: *const i32, y: *const i32, c: i32, bk: bool, code: u32, chk: *const u64, n: u16, f: *mut crate::vexpr::kern::CVexprFail);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn vx_ext_load_str_col(d: *mut crate::shared::exec_abi_vec::CSiftVec, src: *const crate::shared::exec_abi_vec::CSiftVec, n: u16);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn vx_ext_load_str_const(d: *mut crate::shared::exec_abi_vec::CSiftVec, sv: *const crate::abi::vec::CSiftStrView, n: u16);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_numeric_from_i128(v: sift_abi::ffi::CSiftI128, scale: core::ffi::c_int) -> usize;
}
