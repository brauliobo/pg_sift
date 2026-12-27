//! Live C-ABI cutover for `src/table/f2/ddl.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::common::{
    TABLE_ERR_DEPENDENT_OBJECTS, TABLE_ERR_FEATURE_NOT_SUPPORTED, cstr_str, raise_pg_err,
};
use crate::ffi_guard;

#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_SCHEMA_EXT_ATTNUM;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_SCHEMA_EXT_PROMO;

const SIFT_COL_PROMO_SIZE: usize = 8;
const SIFT_PART_COL_IDENTITY_SIZE: usize = 8;

use crate::pg_leaf::ddl::{
    ddl_before_try, ddl_build_col_map_try as sift_r3_ddl_build_col_map_try, ddl_define_leaves_try,
};

#[inline]
const fn align8(n: usize) -> usize {
    (n + 7) & !7
}

/// Entrypoint for `sift_tbl_f2_schema_identities`.
///
/// # Safety
/// `schema` must cover `len` readable bytes; `n_out` and `out` must be writable.
pub unsafe fn sift_rs_tbl_f2_schema_identities(
    schema: *const c_char,
    len: u64,
    n_out: *mut c_int,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let len_us = len as usize;
        if schema.is_null() || len_us < 4 {
            return Err(crate::pg_leaf::aux::damage_other(
                "the schema section of a part of a sift_table is shorter than its header",
            ));
        }
        // SAFETY: `schema` has at least `len_us` readable bytes.
        let bytes = unsafe { core::slice::from_raw_parts(schema.cast::<u8>(), len_us) };
        let ncols = u16::from_ne_bytes([bytes[0], bytes[1]]);
        let flags = u16::from_ne_bytes([bytes[2], bytes[3]]);
        if (flags & SIFT_SCHEMA_EXT_ATTNUM) == 0 {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = ptr::null() };
            return Ok(());
        }
        let nsort = usize::from(flags & 0x00FF);
        let mut off = ((4 + usize::from(ncols) + 1) & !1) + nsort * 3;
        if (flags & SIFT_SCHEMA_EXT_PROMO) != 0 {
            off = align8(off);
            if off + 2 > len_us {
                return Err(crate::pg_leaf::aux::damage_other(
                    "the schema section of a part of a sift_table is shorter than its promotions",
                ));
            }
            let npromo = usize::from(u16::from_ne_bytes([bytes[off], bytes[off + 1]]));
            off = align8(off + 2) + npromo * SIFT_COL_PROMO_SIZE;
        }
        off = align8(off);
        if off + usize::from(ncols) * SIFT_PART_COL_IDENTITY_SIZE > len_us {
            return Err(crate::pg_leaf::aux::damage_other(
                "the schema section of a part of a sift_table is shorter than its columns",
            ));
        }
        // SAFETY: `off` is within `schema` buffer; caller provides writable outputs.
        unsafe {
            *n_out = c_int::from(ncols);
            *out = schema.add(off).cast();
        }
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_f2_define_leaves`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_define_leaves(
    rel: *mut c_void,
    store: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: defines leaves from catalog or rewrite source inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_ffi(err, || ddl_define_leaves_try(rel, store)) }
}

/// Entrypoint for `sift_tbl_f2_build_col_map`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_build_col_map(
    store: *const c_void,
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: builds `SiftF2ColMap` inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_r3_ddl_build_col_map_try(store, rel, part, cx, out, eb)
        })
    }
}

/// Entrypoint for `sift_tbl_f2_ddl_before`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_tbl_f2_ddl_before(
    rel: *mut c_void,
    stmt: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut err_kind: c_int = 0;
    let mut col_p: *const c_char = ptr::null();
    let mut opt_or_what_p: *const c_char = ptr::null();
    let mut type_p: *const c_char = ptr::null();
    let mut qcol_p: *const c_char = ptr::null();
    let mut is_str = false;
    unsafe {
        ddl_before_try(
            rel,
            stmt,
            &mut err_kind,
            &mut col_p,
            &mut opt_or_what_p,
            &mut type_p,
            &mut qcol_p,
            &mut is_str,
        )
    }?;
    if err_kind == 0 {
        return Ok(());
    }
    // SAFETY: returned strings are valid NUL-terminated PG strings.
    let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
    // SAFETY: `col_p` is valid when `err_kind != 0`.
    let col = unsafe { cstr_str(col_p) };
    // SAFETY: `opt_or_what_p` is valid for kinds 1 and 2.
    let extra = unsafe { cstr_str(opt_or_what_p) };
    match err_kind {
        1 => Err(raise_pg_err(
            TABLE_ERR_DEPENDENT_OBJECTS,
            &format!(
                "cannot drop column \"{col}\" of table \"{rname}\": the option {extra} names it"
            ),
            None,
            Some(&format!(
                "Update or reset the option first with SELECT sift.table_reset_option('{rname}'::regclass, '{extra}')."
            )),
        )),
        2 => Err(raise_pg_err(
            TABLE_ERR_DEPENDENT_OBJECTS,
            &format!("cannot {extra} column \"{col}\" of table \"{rname}\": its TTL names it"),
            None,
            Some(&format!(
                "Clear the TTL first with SELECT sift.set_ttl('{rname}'::regclass, '{col}', NULL)."
            )),
        )),
        3 => {
            // SAFETY: `type_p` and `qcol_p` are valid when `err_kind == 3`.
            let tname = unsafe { cstr_str(type_p) };
            // SAFETY: `qcol_p` is quoted identifier from `quote_identifier`.
            let qcol = unsafe { cstr_str(qcol_p) };
            let suffix = if is_str { " || ''" } else { " + 0" };
            Err(raise_pg_err(
                TABLE_ERR_FEATURE_NOT_SUPPORTED,
                &format!(
                    "cannot change the type of column \"{col}\" of sift_table \"{rname}\" to {tname} without rewriting it"
                ),
                Some(
                    "The parts of a sift_table keep the values of the two types in different forms, and PostgreSQL changes this type without rewriting the rows.",
                ),
                Some(&format!(
                    "Give a USING expression that computes each value, such as USING {qcol}{suffix}."
                )),
            ))
        }
        _ => Ok(()),
    }
}
