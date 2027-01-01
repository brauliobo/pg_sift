#[cfg(feature = "host-pg")]
use sift_abi::handles::SiftUnPairs;
crate::agg_exec_hooks! {
    plan_unnest: PlanUnnestHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_two_dead_left_dim(x_ptr: *const crate::abi::spec::CSiftAggExt) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_unnest_any(lay_ptr: *const sift_abi::ffi::CSiftArrayLayout, hits: *const u64, parent_mask: *const u64, doc_valid: *const u64, true_out: *mut u64, known_out: *mut u64);
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_unnest_done(input: *const crate::shared::plan::unnest_cursor::CSiftUnnestIn, cur: *const sift_planner::unnest_exec::CSiftUnnestCursor) -> bool;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_unnest_expand(input: *const crate::shared::plan::unnest_cursor::CSiftUnnestIn, cur: *mut sift_planner::unnest_exec::CSiftUnnestCursor, parent_idx: *mut u32, elem_idx: *mut u32, cap: u32, fallback: *mut u64) -> u32;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_un_pairs_new(cx: *mut sift_abi::HostMemCtx, pipe: *mut crate::abi::spec::CSiftAggPipe, ncols: core::ffi::c_int, nel: core::ffi::c_int, eused: u32) -> *mut SiftUnPairs;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn un_pairs_eidx(p: *mut core::ffi::c_void) -> *mut u32;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn un_pairs_emit(p: *mut core::ffi::c_void, fact: *const crate::shared::exec_abi_vec::CSiftVec, elems: *const crate::shared::exec_abi_vec::CSiftVec, m: u32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn un_pairs_pidx(p: *mut core::ffi::c_void) -> *mut u32;
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_un_bs_set_all(bs: *mut crate::abi::vec::CSiftBatchSel, m: u32);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_un_emit_row_numbers(pidx: *const u32, out_data: *mut core::ffi::c_void, out_valid: *mut u64, outv: *mut crate::shared::exec_abi_vec::CSiftVec, m: u32);
    #[cfg(feature = "host-pg")] [unsafe ] unsafe fn sift_rs_un_gather_dict_strview(out: *mut crate::shared::exec_abi_vec::CSiftVec, out_valid: *mut u64, out_data: *mut core::ffi::c_void, src: *const crate::shared::exec_abi_vec::CSiftVec, idx: *const u32, n: u32);
}
