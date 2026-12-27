use crate::f2::storage::l0::uniq::shm::sift_r3_uniq_shm_reserve;
use crate::f2::storage::l0::uniq::unique::{
    CUniqueOrdered, sift_r3_f2_unique_build_add, sift_r3_f2_unique_build_begin,
    sift_r3_f2_unique_build_end, sift_r3_f2_unique_insert, sift_r3_f2_unique_lookup,
    sift_r3_f2_unique_order_begin, sift_r3_f2_unique_order_matches, sift_r3_f2_unique_order_visit,
};
use crate::f2::storage::l0::uniq::{CItemPointerData, CUniqKey, CUniqLookup};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
pub unsafe fn sift_uniq_shm_reserve(k: &CUniqKey, xid: u32, tid: &CItemPointerData) -> bool {
    unsafe {
        pg_result_out(ptr::null_mut(), false, |ok| {
            sift_r3_uniq_shm_reserve(k, xid, tid, ok)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_order_matches(
    index: *mut sift_abi::HostRel,
    f: *const c_void,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, false, |ok| {
            sift_r3_f2_unique_order_matches(index, f, ok)
        })
    }
}
pub unsafe fn sift_f2_unique_order_begin(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    f: *const c_void,
) -> *mut CUniqueOrdered {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |u| {
            sift_r3_f2_unique_order_begin(heap, index, f, u)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_order_visit(u: *mut CUniqueOrdered, cur: *mut c_void) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_r3_f2_unique_order_visit(u, cur)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_insert(
    index: *mut sift_abi::HostRel,
    heap: *mut sift_abi::HostRel,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut CItemPointerData,
    check: c_int,
    info: *mut c_void,
) -> bool {
    unsafe {
        pg_result_out(index, false, |ok| {
            sift_r3_f2_unique_insert(index, heap, values, isnull, heap_tid, check, info, ok)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_build_begin(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    nparticipants: c_int,
    sort: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |u| {
            sift_r3_f2_unique_build_begin(heap, index, nparticipants, sort, u)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_build_add(
    u: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_r3_f2_unique_build_add(u, values, isnull)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_build_end(u: *mut c_void, partial: bool) {
    unsafe { pg_result(ptr::null_mut(), || sift_r3_f2_unique_build_end(u, partial)) };
}
pub unsafe fn sift_f2_unique_lookup(
    scan: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut CUniqLookup,
) -> bool {
    unsafe {
        let index = *scan.cast::<*mut c_void>().add(1);
        pg_result_out(index.cast(), false, |ok| {
            sift_r3_f2_unique_lookup(scan, cx, out, ok)
        })
    }
}
