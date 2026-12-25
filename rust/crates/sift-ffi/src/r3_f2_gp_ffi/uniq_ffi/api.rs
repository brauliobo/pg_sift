//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/uniq/pg_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::r3_f2_gp_ffi::uniq_ffi::parts::sift_r3_uniq_parts_prune;
use crate::r3_f2_gp_ffi::uniq_ffi::shm::{sift_r3_uniq_shm_probe, sift_r3_uniq_shm_reserve};
use crate::r3_f2_gp_ffi::uniq_ffi::slab::{sift_r3_uniq_fold_tids, sift_r3_uniq_slab_prune};
use crate::r3_f2_gp_ffi::uniq_ffi::unique::{
    CUniqueOrdered, sift_r3_f2_unique_build_add, sift_r3_f2_unique_build_begin,
    sift_r3_f2_unique_build_end, sift_r3_f2_unique_insert, sift_r3_f2_unique_lookup,
    sift_r3_f2_unique_order_begin, sift_r3_f2_unique_order_matches, sift_r3_f2_unique_order_visit,
};
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CF2KeyRange, CItemPointerData, CUniqFpPutFn, CUniqHits, CUniqKey, CUniqLookup, CUniqSlabKeyFn,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

/// # Safety
/// Caller upholds C-ABI invariants for `sift_uniq_shm_probe`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_shm_probe(k: *const CUniqKey, hits: *mut CUniqHits) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_uniq_shm_probe(k, hits, eb)) };
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_uniq_shm_reserve`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_shm_reserve(
    k: *const CUniqKey,
    xid: u32,
    tid: *const CItemPointerData,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_r3_uniq_shm_reserve(k, xid, tid, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_uniq_fold_tids`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_fold_tids(
    heap: *mut c_void,
    tids: *const CItemPointerData,
    n: u32,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    put: CUniqFpPutFn,
    put_arg: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(heap, false, |ok, eb| {
            sift_r3_uniq_fold_tids(heap, tids, n, key_fp, arg, put, put_arg, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_uniq_slab_prune`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_slab_prune(
    index: *mut c_void,
    heap: *mut c_void,
    plan: *const c_void,
    lo: *const u8,
    hi: *const u8,
    fp64: u64,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    cx: *mut c_void,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, ptr::null(), |r, eb| {
            sift_r3_uniq_slab_prune(index, heap, plan, lo, hi, fp64, key_fp, arg, cx, r, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_uniq_parts_prune`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_parts_prune(
    index: *mut c_void,
    heap: *mut c_void,
    plan: *const c_void,
    range: *const CF2KeyRange,
    fp64: u64,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    allow_cover: bool,
    cx: *mut c_void,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, ptr::null(), |r, eb| {
            sift_r3_uniq_parts_prune(
                index,
                heap,
                plan,
                range,
                fp64,
                key_fp,
                arg,
                allow_cover,
                cx,
                r,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_order_matches`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_order_matches(
    index: *mut c_void,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_order_begin(
    heap: *mut c_void,
    index: *mut c_void,
    f: *const c_void,
) -> *mut CUniqueOrdered {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |u, eb| {
            sift_r3_f2_unique_order_begin(heap, index, f, u, eb)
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
    index: *mut c_void,
    heap: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut CItemPointerData,
    check: c_int,
    info: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |ok, eb| {
            sift_r3_f2_unique_insert(index, heap, values, isnull, heap_tid, check, info, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_build_begin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_build_begin(
    heap: *mut c_void,
    index: *mut c_void,
    nparticipants: c_int,
    sort: *mut c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |u, eb| {
            sift_r3_f2_unique_build_begin(heap, index, nparticipants, sort, u, eb)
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
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_unique_build_end(u, partial, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_unique_lookup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_unique_lookup(
    scan: *mut c_void,
    cx: *mut c_void,
    out: *mut CUniqLookup,
) -> bool {
    // `IndexScanDescData::indexRelation` is at offset 8 (after `heapRelation`).
    let index = unsafe { *scan.cast::<*mut c_void>().add(1) };
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(index, false, |ok, eb| {
            sift_r3_f2_unique_lookup(scan, cx, out, ok, eb)
        })
    }
}
