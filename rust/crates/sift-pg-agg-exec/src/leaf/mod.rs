#[cfg(feature = "host-pg")]
pub(crate) mod direct;
#[cfg(feature = "host-pg")]
mod direct_q;
pub(crate) use direct_q::{
    agg_set_bytes, bsort_end, collate_is_c, f4_datum_wide, first_free_pg, first_over_budget,
    first_pass_free_pg, first_row_cx_reset, first_tstore_end, fmasks_rows, genkeys_is, gpu_mode,
    gpu_my_pid, gpu_my_procno, gpu_now_us, gpu_pid_alive, gpu_pid_gone, gpu_set_latch,
    group_acc_op, group_row_takes, gtopk_sort_end, gtopk_ssup_at, hash_budget, install_own_cbs,
    int_key_datum, own_drop, ps_spill_end, ps_src_close, release_slot, set_outer_tuple, spec_nvec,
    spill_arena_limit, store_min_tup, tarena_reset, th_close_pg, th_finish_eval, th_plan_rows,
    th_spill_drop, th_store_slot, topk_tmp_release, tx_live, vet_is_mvcc, vet_prefetch_dist,
    work_budget,
};
pub mod dist;
pub mod dist_rows;
pub mod dist_tiered;
pub mod first_cells;
pub mod grp_compact;
pub mod grp_rec_out;
mod leaves;
pub mod rows_th;
pub mod spill_stream;
pub mod win_topk;
use core::ffi::c_void;
pub use dist::*;
pub use dist_rows::*;
pub use dist_tiered::*;
pub use first_cells::*;
pub use rows_th::*;
use sift_abi::{SiftErrBuf, SiftStatus};
pub use spill_stream::*;
pub use win_topk::*;
#[inline]
pub unsafe fn drop_tx_guarded<T>(
    rs: *mut T,
    drop_tx: unsafe extern "C" fn(*mut T),
    drop_mem: unsafe extern "C" fn(*mut T),
) {
    if !rs.is_null() {
        unsafe {
            if tx_live() != 0 {
                drop_tx(rs);
            } else {
                drop_mem(rs);
            }
        }
    }
}
#[inline]
pub unsafe fn call_group_acc_fn(
    fn_cb: *mut c_void,
    g: *const c_void,
    acc: *const c_void,
    mask: u32,
    found_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            native_call_group_acc_fn(fn_cb, g, acc, mask, found_out),
            err,
        )
    }
}
pub(crate) unsafe fn native_call_group_acc_fn(
    fn_cb: *mut c_void,
    g: *const c_void,
    acc: *const c_void,
    mask: u32,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_out(
            || {
                let f: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> bool =
                    crate::abi::pg_leaves::fn_ptr(fn_cb.cast_const().cast());
                u64::from(f(g.cast_mut(), mask, acc.cast_mut()))
            },
            |value| *found_out = value != 0,
        )
    }
}
#[inline]
pub unsafe fn resolve_genkeys_if_any(
    gkeys: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), sift_host::SiftError> {
    if gkeys.is_null() {
        return Ok(());
    }
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            crate::host::sift_agg_genkeys_resolve(gkeys, values.cast(), isnull, want)
        })
    }
}
pub const LQ_HASH_BUDGET: u32 = 1;
pub const LQ_WORK_BUDGET: u32 = 2;
pub const LQ_SPILL_ARENA_LIMIT: u32 = 3;
pub const LQ_GPU_MODE: u32 = 4;
pub const LQ_COLLATE_IS_C: u32 = 5;
pub const LQ_VET_IS_MVCC: u32 = 6;
pub const LQ_VET_PREFETCH_DIST: u32 = 7;
pub const LQ_GPU_PID_ALIVE: u32 = 8;
pub const LQ_GPU_PID_GONE: u32 = 9;
pub const LQ_GPU_NOW_US: u32 = 10;
pub const LQ_GPU_MY_PID: u32 = 11;
pub const LQ_GPU_MY_PROCNO: u32 = 12;
pub const LQ_GPU_SET_LATCH: u32 = 13;
pub const LQ_TH_PLAN_ROWS: u32 = 17;
pub const LQ_GENKEYS_IS: u32 = 18;
pub const LQ_TOPK_TMP_RELEASE: u32 = 19;
pub const LQ_STORE_MIN_TUP: u32 = 20;
pub const LQ_SET_OUTER_TUPLE: u32 = 21;
pub const LQ_F4_DATUM_WIDE: u32 = 22;
pub const LQ_INT_KEY_DATUM: u32 = 23;
pub const LQ_GTOPK_SSUP_AT: u32 = 24;
pub const LQ_FIRST_OVER_BUDGET: u32 = 25;
pub const LQ_FIRST_ROW_CX_RESET: u32 = 26;
pub const LQ_FIRST_TSTORE_END: u32 = 27;
pub const LQ_FIRST_FREE_PG: u32 = 28;
pub const LQ_FIRST_PASS_FREE_PG: u32 = 29;
pub const LQ_PS_SRC_CLOSE: u32 = 30;
pub const LQ_PS_SPILL_END: u32 = 31;
pub const LQ_TH_FINISH_EVAL: u32 = 32;
pub const LQ_TH_CLOSE_PG: u32 = 33;
pub const LQ_TH_STORE_SLOT: u32 = 34;
pub const LQ_GTOPK_SORT_END: u32 = 35;
pub const LQ_BSORT_END: u32 = 37;
pub const LQ_OWN_DROP: u32 = 39;
pub const LQ_TX_LIVE: u32 = 40;
pub const LQ_TARENA_RESET: u32 = 41;
pub const LQ_INSTALL_OWN_CBS: u32 = 42;
pub const LQ_TH_SPILL_DROP: u32 = 44;
pub const LQ_GROUP_ACC_OP: u32 = 46;
pub const LQ_SPEC_NVEC: u32 = 47;
pub const LQ_GROUP_ROW_TAKES: u32 = 48;
pub const LQ_FMASKS_ROWS: u32 = 49;
pub const LQ_AGG_SET_BYTES: u32 = 51;
