pub use crate::hooks::sift_spill_nparts_of;
pub use crate::hooks::sift_spill_part_bytes;
pub use crate::hooks::sift_spill_part_records;
pub use crate::hooks::sift_spill_total_bytes;
pub use crate::plan::bridge::shells::{
    SpillGetArgs, gj_bits_close as sift_agg2_gj_bits_close, gj_bits_get as sift_agg2_gj_bits_get,
    gj_bits_open as sift_agg2_gj_bits_open, gj_bits_set as sift_agg2_gj_bits_set,
    spill_create as sift_agg2_spill_create, spill_drop as sift_agg2_spill_drop,
    spill_free as sift_agg2_spill_free, spill_get as sift_agg2_spill_get,
    spill_put as sift_agg2_spill_put, spill_rewind as sift_agg2_spill_rewind,
};
use sift_abi::{SiftErrBuf, SiftStatus};
pub use sift_pg_agg_exec::consts::SIFT_SPILL_MIN_PARTS;
pub use sift_pg_agg_exec::shared::plan::spill::SIFT_SPILL_MAX_PARTS;
#[inline]
pub const fn spill_part_of(hash: u64, nparts: u32) -> u32 {
    ((hash >> 32) as u32) & (nparts - 1)
}
#[inline]
pub const fn next_pow2_u64(v: u64) -> u64 {
    if v <= 1 { 1 } else { v.next_power_of_two() }
}
#[inline]
pub fn set_err(err: *mut SiftErrBuf, st: SiftStatus, msg: &str) {
    crate::hooks::write_err_buf(err, st, msg, None, None);
}
