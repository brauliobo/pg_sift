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
) -> Result<(), sift_host::SiftError> {
    unsafe { native_call_group_acc_fn(fn_cb, g, acc, mask, found_out) }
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
