//! Direct C-ABI entrypoints replacing trampolines in `src/col/f2/rowbuf/pg.c`.

use core::ffi::{c_char, c_int};
use core::ptr;

use crate::f2d_storage_ffi::granule_abi::CGranuleView;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::{
    sift_r3_row_key, sift_r3_rowbuf_add, sift_r3_rowbuf_add_granule_ex, sift_r3_rowbuf_copy_row,
    sift_r3_rowbuf_new_named,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::cluster_run::{
    sift_r3_granule_key_range, sift_r3_rowbuf_cluster_ex,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CCell, CClusterGate, CCodeMap, CColRemap, CGranuleKeyRange, CPartSpec, CRowBuf, CRowVer,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_new_named`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_new_named(
    spec: *const CPartSpec,
    name: *const c_char,
) -> *mut CRowBuf {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |rb, eb| {
            sift_r3_rowbuf_new_named(spec, name, rb, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_new(spec: *const CPartSpec) -> *mut CRowBuf {
    // SAFETY: forwards to `sift_rowbuf_new_named` with static name.
    unsafe { sift_rowbuf_new_named(spec, c"sift row buffer".as_ptr()) }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_add`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add(
    rb: *mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: *const u8,
    cells: *const CCell,
    elem: *const *const CCell,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rowbuf_add(rb, tid, xmin, cmin, subxid, key, cells, elem, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_copy_row`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_copy_row(
    dst: *mut CRowBuf,
    src: *const CRowBuf,
    r: c_int,
    xmin: u32,
    cmin: u32,
    subxid: u32,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rowbuf_copy_row(dst, src, r, xmin, cmin, subxid, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_row_key`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_key(
    spec: *const CPartSpec,
    cells: *const CCell,
    tid: u64,
    key: *mut u8,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_row_key(spec, cells, tid, true, key, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_row_key_prefix`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_row_key_prefix(
    spec: *const CPartSpec,
    cells: *const CCell,
    key: *mut u8,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_row_key(spec, cells, 0, false, key, eb)
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_add_granule`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add_granule(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    vers: *const CRowVer,
    spec: *const CPartSpec,
    code_map: *const CCodeMap,
) {
    // SAFETY: `v` and `v.hdr` are valid per C contract.
    let nrows = unsafe { (*(*v).hdr).nrows as c_int };
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rowbuf_add_granule_ex(
                rb,
                v,
                vers,
                spec,
                code_map,
                ptr::null(),
                0,
                nrows,
                ptr::null(),
                eb,
            )
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_add_granule_mapped`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add_granule_mapped(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    vers: *const CRowVer,
    spec: *const CPartSpec,
    code_map: *const CCodeMap,
    remap: *const CColRemap,
    r0: c_int,
    r1: c_int,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rowbuf_add_granule_ex(
                rb,
                v,
                vers,
                spec,
                code_map,
                remap,
                r0,
                r1,
                ptr::null(),
                eb,
            )
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_add_granule_rows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add_granule_rows(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    spec: *const CPartSpec,
    r0: c_int,
    r1: c_int,
    want: *const bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rowbuf_add_granule_ex(
                rb,
                v,
                ptr::null(),
                spec,
                ptr::null(),
                ptr::null(),
                r0,
                r1,
                want,
                eb,
            )
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_add_granule_cols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_add_granule_cols(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    spec: *const CPartSpec,
    remap: *const CColRemap,
    r0: c_int,
    r1: c_int,
    want: *const bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rowbuf_add_granule_ex(
                rb,
                v,
                ptr::null(),
                spec,
                ptr::null(),
                remap,
                r0,
                r1,
                want,
                eb,
            )
        });
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_cluster`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_cluster(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |m, eb| {
            sift_r3_rowbuf_cluster_ex(
                rb,
                spec,
                tier,
                ptr::null_mut(),
                ptr::null(),
                false,
                ptr::null_mut(),
                m,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_cluster_gated`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_cluster_gated(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
    gate: *mut CClusterGate,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |m, eb| {
            sift_r3_rowbuf_cluster_ex(
                rb,
                spec,
                tier,
                gate,
                ptr::null(),
                false,
                ptr::null_mut(),
                m,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rowbuf_cluster_compact`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_cluster_compact(
    rb: *mut CRowBuf,
    spec: *const CPartSpec,
    tier: c_int,
    orig_kinds: *const c_int,
    cross_granule_out: *mut bool,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |m, eb| {
            sift_r3_rowbuf_cluster_ex(
                rb,
                spec,
                tier,
                ptr::null_mut(),
                orig_kinds,
                true,
                cross_granule_out,
                m,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_granule_key_range`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_granule_key_range(
    spec: *const CPartSpec,
    v: *const CGranuleView,
    out: *mut CGranuleKeyRange,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_granule_key_range(spec, v, out, eb)
        });
    }
}
