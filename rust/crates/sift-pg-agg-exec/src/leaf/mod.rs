#[cfg(feature = "host-pg")]
pub(crate) mod direct;
pub mod dist;
pub mod dist_rows;
pub mod dist_tiered;
pub mod first_cells;
pub mod grp_compact;
pub mod grp_rec_out;
pub(crate) mod leaves;
pub mod rows_th;
pub mod spill_stream;
pub mod win_topk;
use crate::group::abi::CSiftAggGroup;
pub use dist::*;
pub use dist_rows::*;
pub use dist_tiered::*;
pub use first_cells::*;
pub use rows_th::*;
use sift_abi::{SiftErrBuf, SiftStatus};
pub use spill_stream::*;
pub use win_topk::*;
type GroupAccFn = unsafe extern "C" fn(*const sift_abi::handles::SiftAggGroup, u32, *const sift_abi::acc::Acc) -> bool;
#[inline]
pub unsafe fn resolve_genkeys_if_any(
    g: &CSiftAggGroup,
    values: &mut [u64],
    isnull: &mut [bool],
    want: u32,
) -> Result<(), sift_host::SiftError> {
    if g.gkeys.is_null() {
        return Ok(());
    }
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            crate::host::sift_agg_genkeys_resolve(g.gkeys, values.as_mut_ptr().cast(), isnull.as_mut_ptr(), want)
        })
    }
}
