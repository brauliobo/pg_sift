use super::*;
#[cfg(feature = "host-pg")]
pub(crate) use crate::leaf::leaves_pg::{
    sift_pg_cells_enter, sift_pg_fused_create, sift_pg_fused_each, sift_pg_mem, sift_pg_rw_fifo, sift_pg_vet,
    sift_pg_vet_fetch,
};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_group_datum(ptr0: *const sift_abi::handles::SiftAggGroup, ptr1: *const sift_abi::handles::SiftAggCall, ptr2: *const sift_abi::acc::Acc, value2: *mut u64, value3: *mut u64);
    pub(super) fn sift_pg_dist_callback(ptr0: *mut sift_abi::handles::SiftTextArena, ptr1: *mut sift_abi::handles::SiftTextSlot, ptr2: *const core::ffi::c_char, value1: u64, value2: u64);
}
