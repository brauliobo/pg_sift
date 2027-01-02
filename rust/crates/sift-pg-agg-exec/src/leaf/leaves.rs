use super::*;
sift_pg_base::pg_status! {
    pub(crate) fn sift_pg_rw_fifo(ptr0: *mut u8, ptr1: *mut u8, ptr2: *mut u8, ptr3: *mut u8, ptr4: *mut bool, ptr5: *mut *mut sift_abi::HostSlot, value0: u64, value1: *mut u64);
    pub(super) fn sift_pg_vet_fetch(ptr0: *mut sift_abi::handles::SiftAggVet, value0: u64, value1: u64, value2: *mut u64, value3: *mut u64);
    pub(super) fn sift_pg_mem(ptr0: *mut u8, value0: u64, value1: u64);
    pub(super) fn sift_pg_fused_create(ptr0: *mut sift_abi::HostMemCtx, ptr1: *mut *mut sift_abi::handles::SiftFusedDistinct, value1: u64);
    pub(super) fn sift_pg_fused_each(ptr0: *mut sift_abi::handles::SiftFusedDistinct, ptr1: *const u8, ptr2: *mut u8, value1: u64);
    pub(super) fn sift_pg_cells_enter(ptr0: *mut sift_abi::handles::SiftAggGroup, ptr1: *const sift_abi::handles::SiftBatchSel, ptr2: *mut *mut u8, ptr3: *const sift_abi::handles::SiftVec, ptr4: *mut *mut sift_abi::HostMemCtx, value0: u64, value1: u64);
    pub(super) fn sift_pg_vet(ptr0: *mut sift_abi::handles::SiftAggVet, value1: u64, value2: *mut u64);
    pub(super) fn sift_pg_group_datum(ptr0: *const sift_abi::handles::SiftAggGroup, ptr1: *const sift_abi::handles::SiftAggCall, ptr2: *const sift_abi::acc::Acc, value2: *mut u64, value3: *mut u64);
    pub(super) fn sift_pg_dist_callback(ptr0: *mut sift_abi::handles::SiftTextArena, ptr1: *mut sift_abi::handles::SiftTextSlot, ptr2: *const core::ffi::c_char, value1: u64, value2: u64);
}
