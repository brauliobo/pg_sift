//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/uniq/pg_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::l0::uniq::shm::sift_r3_uniq_shm_reserve;
use crate::f2::storage::l0::uniq::unique::{
    CUniqueOrdered, sift_r3_f2_unique_build_add, sift_r3_f2_unique_build_begin,
    sift_r3_f2_unique_build_end, sift_r3_f2_unique_insert, sift_r3_f2_unique_lookup,
    sift_r3_f2_unique_order_begin, sift_r3_f2_unique_order_matches, sift_r3_f2_unique_order_visit,
};
use crate::f2::storage::l0::uniq::{CItemPointerData, CUniqKey, CUniqLookup};

/// # Safety
/// Caller upholds C-ABI invariants for `sift_uniq_shm_reserve`.
pub unsafe fn sift_uniq_shm_reserve(
    k: *const CUniqKey,
    xid: u32,
    tid: *const CItemPointerData,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(ptr::null_mut(), false, |ok| {
            sift_r3_uniq_shm_reserve(k, xid, tid, ok)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_order_matches`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_order_matches(
    index: *mut sift_abi::HostRel,
    f: *const c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |ok, eb| {
            sift_r3_f2_unique_order_matches(index, f, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_order_begin`.
pub unsafe fn sift_f2_unique_order_begin(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    f: *const c_void,
) -> *mut CUniqueOrdered {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(index, ptr::null_mut(), |u| {
            sift_r3_f2_unique_order_begin(heap, index, f, u)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_unique_order_visit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_order_visit(u: *mut CUniqueOrdered, cur: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_unique_order_visit(u, cur, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_insert`.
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
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(index, false, |ok| {
            sift_r3_f2_unique_insert(index, heap, values, isnull, heap_tid, check, info, ok)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_build_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_build_begin(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    nparticipants: c_int,
    sort: *mut c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(index, ptr::null_mut(), |u| {
            sift_r3_f2_unique_build_begin(heap, index, nparticipants, sort, u)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_unique_build_add`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_build_add(
    u: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_unique_build_add(u, values, isnull, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_unique_build_end`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_build_end(u: *mut c_void, partial: bool) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_result(ptr::null_mut(), || sift_r3_f2_unique_build_end(u, partial));
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_lookup`.
pub unsafe fn sift_f2_unique_lookup(
    scan: *mut c_void,
    cx: *mut c_void,
    out: *mut CUniqLookup,
) -> bool {
    // `IndexScanDescData::indexRelation` is at offset 8 (after `heapRelation`).
    let index = unsafe { *scan.cast::<*mut c_void>().add(1) };
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_result_out(index.cast(), false, |ok| {
            sift_r3_f2_unique_lookup(scan, cx, out, ok)
        })
    }
}
