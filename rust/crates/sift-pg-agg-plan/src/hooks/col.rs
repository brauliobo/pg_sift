use sift_abi::handles::{SiftConnKeys, SiftKeyMap};
pub use sift_pg_col::am::tramps_b::{
    key_value, sift_col_eq_pred, sift_col_plan_cache_memo, sift_col_rel,
};
pub unsafe extern "C" fn sift_jrnl_changed(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
    a2: *const core::ffi::c_void,
    a3: *mut core::ffi::c_void,
    a4: u32,
    a5: bool,
    a6: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    unsafe {
        sift_pg_col::am::tramps_b::sift_jrnl_changed(
            a0.cast(),
            a1.cast(),
            a2.cast(),
            a3.cast(),
            a4,
            a5,
            a6,
        )
    }
}
pub unsafe extern "C" fn sift_jrnl_inserted_rows(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
    a2: *const core::ffi::c_void,
    a3: *mut core::ffi::c_void,
) -> u64 {
    unsafe {
        sift_pg_col::am::tramps_b::sift_jrnl_inserted_rows(
            a0.cast(),
            a1.cast(),
            a2.cast(),
            a3.cast(),
        )
    }
}
pub unsafe extern "C" fn sift_jrnl_vouches(
    a0: *mut core::ffi::c_void,
    a1: *mut core::ffi::c_void,
    a2: *const core::ffi::c_void,
    a3: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    unsafe {
        sift_pg_col::am::tramps_b::sift_jrnl_vouches(a0.cast(), a1.cast(), a2.cast(), a3.cast())
    }
}
pub use sift_pg_col::am::tramps_c::xtime_bound;
pub unsafe extern "C" fn sift_scope_changed(
    a0: *mut sift_abi::HostRel,
    a1: core::ffi::c_int,
    a2: *const sift_abi::ffi::CSiftConnStamp,
    a3: *mut sift_abi::HostSnap,
    a4: u32,
    a5: *const i64,
    a6: u32,
    a7: *mut SiftKeyMap,
    a8: *mut SiftConnKeys,
) -> core::ffi::c_int {
    unsafe {
        sift_pg_col::scope::tramps::sift_scope_changed(
            a0,
            a1,
            a2.cast(),
            a3,
            a4,
            a5,
            a6,
            a7,
            a8.cast(),
        )
    }
}
pub use sift_pg_col::scope::tramps::{sift_scope_fact_oid, sift_scope_journal_managed};
pub unsafe extern "C" fn sift_scope_legs_find(
    a0: *mut core::ffi::c_void,
    a1: core::ffi::c_int,
    a2: *mut core::ffi::c_void,
) -> core::ffi::c_int {
    unsafe { sift_pg_col::scope::tramps::sift_scope_legs_find(a0.cast(), a1, a2.cast()) }
}
pub use sift_pg_col::scope::tramps::sift_scope_pairs_multiset;
pub unsafe extern "C" fn sift_scope_take(
    a0: *mut sift_abi::HostRel,
    a1: core::ffi::c_int,
    a2: *mut sift_abi::HostSnap,
    a3: *mut sift_abi::ffi::CSiftConnStamp,
) -> core::ffi::c_int {
    unsafe { sift_pg_col::scope::tramps::sift_scope_take(a0, a1, a2, a3.cast()) }
}
