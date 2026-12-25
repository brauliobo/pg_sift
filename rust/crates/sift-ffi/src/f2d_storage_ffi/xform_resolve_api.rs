//! Direct C-ABI entrypoints replacing `src/col/f2/compact/transform_resolve.c`.

use core::ffi::c_void;
use core::mem::zeroed;
use core::ptr;

use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartDesc};
use crate::f2d_storage_ffi::xform_ops_ffi::{
    CSiftCompactLineageView, CSiftLineageLog, CSiftTransformPreaggCorrs, sift_f2_pg_xform_visit,
    sift_rs_xform_has_folded, sift_rs_xform_read_preagg_corrs, sift_rs_xform_resolve_preagg,
    sift_rs_xform_source_gens, sift_rs_xform_to_scope_log,
};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_resolve_preagg`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_resolve_preagg(
    base_rel: *mut c_void,
    part: *const CSiftPart,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    // SAFETY: `part` is valid; zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_f2_pg_xform_visit(1);
        let p = &*part;
        pg_rs_call_out(base_rel, false, |ok, eb| {
            sift_rs_xform_resolve_preagg(
                base_rel,
                p.hdr.part_gen,
                p.header_blk,
                p.hdr.ngranules,
                p.hdr.nrows,
                part.cast(),
                previous,
                out,
                ok,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_resolve_preagg_desc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_resolve_preagg_desc(
    base_rel: *mut c_void,
    desc: *const CSiftPartDesc,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    // SAFETY: `desc` is valid; zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let d = &*desc;
        pg_rs_call_out(base_rel, false, |ok, eb| {
            sift_rs_xform_resolve_preagg(
                base_rel,
                d.part_gen,
                d.header_blk,
                d.ngranules,
                d.nrows,
                ptr::null(),
                previous,
                out,
                ok,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_source_gens`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_source_gens(
    base_rel: *mut c_void,
    part: *const CSiftPart,
    gens: *mut c_void,
) -> bool {
    // SAFETY: `part` is valid; zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_f2_pg_xform_visit(2);
        let pgen = (*part).hdr.part_gen;
        pg_rs_call_out(base_rel, false, |ok, eb| {
            sift_rs_xform_source_gens(base_rel, part.cast(), pgen, gens, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_to_scope_log`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_to_scope_log(
    rel: *mut c_void,
    log: *mut CSiftLineageLog,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_f2_pg_xform_visit(3);
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_xform_to_scope_log(rel, log, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_has_folded`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_has_folded(
    rel: *mut c_void,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_f2_pg_xform_visit(4);
        pg_rs_call_out(rel, false, |folded, eb| {
            sift_rs_xform_has_folded(rel, retired, nretired, deltas_only, rows, folded, eb)
        })
    }
}

/// # Safety
/// `c` must be null or point to a valid `SiftTransformPreaggCorrs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_preagg_corrs_free(c: *mut CSiftTransformPreaggCorrs) {
    if c.is_null() {
        return;
    }
    // SAFETY: frees PG-allocated fields and zeroes `c`.
    unsafe {
        if !(*c).corrs.is_null() {
            pg_free((*c).corrs);
        }
        if !(*c).payload.is_null() {
            pg_free((*c).payload.cast());
        }
        *c = zeroed();
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_read_preagg_corrs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_read_preagg_corrs(
    base_rel: *mut c_void,
    part: *const CSiftPart,
    previous: *const c_void,
    out: *mut CSiftTransformPreaggCorrs,
) -> bool {
    // SAFETY: zero-initializes `out`, then calls `sift_rs_xform_read_preagg_corrs`.
    unsafe {
        *out = zeroed();
        if base_rel.is_null() || part.is_null() {
            return false;
        }
        let pgen = (*part).hdr.part_gen;
        pg_rs_call_out(base_rel, false, |ok, eb| {
            sift_rs_xform_read_preagg_corrs(base_rel, pgen, previous, out, ok, eb)
        })
    }
}
