#[cfg(feature = "host-pg")]
use sift_abi::handles::SiftUnPairs;
crate::agg_exec_hooks! {
    plan_unnest: PlanUnnestHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_two_dead_left_dim(x_ptr: *const crate::abi::spec::CSiftAggExt) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [] safe fn sift_unnest_any(lay: &sift_abi::ffi::CSiftArrayLayout, hits: Option<&[u64]>, parents: Option<&[u64]>, valid: Option<&[u64]>, truth: &mut [u64], known: &mut [u64]);
    #[cfg(feature = "host-pg")] [] safe fn sift_unnest_done(input: &crate::shared::plan::unnest_cursor::CSiftUnnestIn, cur: &sift_planner::unnest_exec::CSiftUnnestCursor) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_unnest_expand(input: &crate::shared::plan::unnest_cursor::CSiftUnnestIn, cur: &mut sift_planner::unnest_exec::CSiftUnnestCursor, parent_idx: &mut [u32], elem_idx: &mut [u32], fallback: Option<&mut [u64]>) -> u32;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_un_pairs_new(cx: *mut sift_abi::HostMemCtx, pipe: *mut crate::abi::spec::CSiftAggPipe, ncols: core::ffi::c_int, nel: core::ffi::c_int, eused: u32) -> *mut SiftUnPairs;
    #[cfg(feature = "host-pg")] [] safe fn un_pairs_emit(p: &mut SiftUnPairs, fact: &[crate::shared::exec_abi_vec::CSiftVec], elems: &[crate::shared::exec_abi_vec::CSiftVec], parents: &[u32], elements: &[u32]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_un_bs_set_all(bs: &mut crate::abi::vec::CSiftBatchSel, m: u32);
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_un_emit_row_numbers(pidx: &[u32], out_data: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>, out_valid: &mut [u64], outv: &mut crate::shared::exec_abi_vec::CSiftVec);
    #[cfg(feature = "host-pg")] [] safe fn sift_rs_un_gather_dict_strview(out: &mut crate::shared::exec_abi_vec::CSiftVec, out_valid: &mut [u64], out_data: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>, src: &crate::shared::exec_abi_vec::CSiftVec, idx: &[u32]);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn cohort_ext_plan_at(plans: *const sift_abi::handles::SiftTwoExtPlan, arm: core::ffi::c_int) -> *const sift_abi::handles::SiftTwoExtPlan;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn cohort_ext_plan_bind(plan: *mut sift_abi::handles::SiftTwoExtPlan, hash: *mut core::ffi::c_void, arm_desc: *mut sift_abi::PgTupleDesc);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn cohort_ext_plan_dead_dim(plan: *const sift_abi::handles::SiftTwoExtPlan, lookup: *mut bool) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn cohort_ext_plan_rewrite_dist_id(plan: *const sift_abi::handles::SiftTwoExtPlan) -> u64;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn agg_lookup_skip_unsafe(state: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>, probed: bool, fact: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>) -> bool;
}
