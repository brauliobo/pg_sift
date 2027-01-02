pub use crate::ast_pg::rank::{
    apply_cmp as sift_apc_rank_apply_cmp, detoast as sift_apc_rank_detoast, exec_child as sift_apc_rank_exec_child,
    slot_getattr as sift_apc_rank_slot_getattr, toast_raw_size as sift_apc_rank_toast_raw_size,
};
pub use crate::hooks::{
    mcxt_delete as sift_apc_bsort_ctx_delete, mcxt_pfree as sift_apc_bsort_pfree, mcxt_pfree as sift_apc_rank_pfree,
    mcxt_reset as sift_apc_rank_cxt_reset, ord_ctx_mem, ord_phase_visit, ord_work_mem_bytes,
};
use core::ffi::{c_int, c_void};
use sift_abi::handles::BsTupleCtx;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub use sift_pg_agg_abi::externs::{
    sift_tgv_bsort_put_slot_extract, sift_tgv_clear_slot as sift_apc_bsort_clear_slot,
    sift_tgv_clear_slot as sift_apc_rank_clear_slot, sift_tgv_store_min_tuple as sift_apc_bsort_store_slot,
    sift_tgv_store_min_tuple as sift_apc_rank_store_tuple,
};
pub use sift_pg_agg_exec::shared::externs::sift_apc_rank_cxt_new;
unsafe extern "C" {
    pub fn sift_apc_bsort_tuple_free(tuple_ctx: *mut BsTupleCtx);
}
sift_pg_base::pg_status! {
    pub fn sift_bsort_tuple_init(
        cx: *mut sift_abi::HostMemCtx,
        desc: *mut sift_abi::PgTupleDesc,
        nkeys: c_int,
        attnos: *const i16,
        sortops: *const u32,
        collations: *const u32,
        nulls_first: *const bool,
        tuple_ctx_out: *mut *mut BsTupleCtx,
        key: *mut sift_pg_agg_exec::shared::plan::order_bsort::BsFirstKey,
    );
}

pub(super) fn bsort_ctx_new(parent: *mut sift_abi::HostMemCtx) -> Result<(*mut sift_abi::HostMemCtx, u32), SiftError> {
    // SAFETY: `parent` is null or a valid `MemoryContext`.
    let cx = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::hooks::sift_mem_allocset_exact_create_export(parent, c"sift block sort".as_ptr())
        })?
    };
    let run_rows = sift_pg_base::c::limit_of(c"bsort_run_rows", i64::from(u32::MAX)) as u32;
    Ok((cx, run_rows))
}

/// # Safety
/// `worker` and `stop` must accept `ctx` across threads until this function returns.
pub(super) unsafe fn bsort_par_run(
    nt: c_int,
    worker: unsafe extern "C" fn(c_int, *mut c_void),
    stop: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    struct PoolWait;
    impl Drop for PoolWait {
        fn drop(&mut self) {
            crate::hooks::sift_par_pool_wait();
        }
    }
    // SAFETY: caller upholds thread-safety of `worker`, `stop`, and `ctx`.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::hooks::sift_par_pool_start(nt, worker, stop, ctx);
        })?;
        let _wait = PoolWait;
        sift_pg_base::pg::pg_try_call(|| worker(0, ctx))
    }
}

#[inline]
pub(super) fn rank_rstat_skip() {
    #[cfg(feature = "testing")]
    {
        unsafe extern "C" {
            static mut sift_preagg_read_stats: [u64; 24];
        }
        // SAFETY: single-backend test stats counter (`rank_sort_skips` is field 20).
        unsafe {
            sift_preagg_read_stats[20] = sift_preagg_read_stats[20].wrapping_add(1);
        }
    }
}

#[inline]
pub(super) fn phase_visit(which: u32) {
    ord_phase_visit(which);
}

#[inline]
pub(super) fn work_mem_bytes() -> usize {
    ord_work_mem_bytes()
}
