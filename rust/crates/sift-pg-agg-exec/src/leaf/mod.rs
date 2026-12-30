#[cfg(feature = "host-pg")]
pub(crate) mod direct;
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
    drop_tx: unsafe fn(*mut T),
    drop_mem: unsafe fn(*mut T),
) {
    if !rs.is_null() {
        unsafe {
            if crate::pg::externs::IsTransactionState() && !crate::abi::pg_sys::proc_exit_inprogress
            {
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
    unsafe {
        let callback: GroupAccFn = crate::abi::pg_leaves::fn_ptr(fn_cb.cast());
        *found_out = direct::try_pg(|| callback(g.cast(), mask, acc.cast()))?;
        Ok(())
    }
}
type GroupAccFn = unsafe extern "C" fn(
    *const sift_abi::handles::SiftAggGroup,
    u32,
    *const crate::abi::agg::CAggAcc,
) -> bool;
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
