//! Live C-ABI cutover for `src/table/f2/ddl.c`.

use crate::pg::externs::sift_r3_host_rel_name;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::table::common::{
    R3_ERR_DEPENDENT_OBJECTS, R3_ERR_FEATURE_NOT_SUPPORTED, cstr_str, err_from_buf, raise_pg_err,
};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_SCHEMA_EXT_ATTNUM;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_SCHEMA_EXT_PROMO;

const SIFT_COL_PROMO_SIZE: usize = 8;
const SIFT_PART_COL_IDENTITY_SIZE: usize = 8;

use crate::table::pg_leaf::aux::aux_damage_other_try as sift_r3_aux_damage_other_try;
use crate::table::pg_leaf::ddl::{
    ddl_adopt_layout_try as sift_r3_ddl_adopt_layout_try, ddl_after_try as sift_r3_ddl_after_try,
    ddl_before_try as sift_r3_ddl_before_try,
    ddl_build_col_map_try as sift_r3_ddl_build_col_map_try,
    ddl_define_leaves_try as sift_r3_ddl_define_leaves_try,
    ddl_flush_all_slabs_try as sift_r3_ddl_flush_all_slabs_try,
};

#[inline]
const fn align8(n: usize) -> usize {
    (n + 7) & !7
}

/// Entrypoint for `sift_tbl_f2_schema_identities`.
///
/// # Safety
/// `schema` must cover `len` readable bytes; `n_out` and `out` must be writable.
pub(crate) unsafe fn sift_rs_tbl_f2_schema_identities(
    schema: *const c_char,
    len: u64,
    n_out: *mut c_int,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let dmg = |msg: &str| {
            let cmsg = CString::new(msg).unwrap_or_default();
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: invokes `SIFT_DAMAGE_OTHER_DATA` inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_r3_aux_damage_other_try(cmsg.as_ptr(), &mut eb) };
            err_from_buf(st, &eb)
        };
        let len_us = len as usize;
        if schema.is_null() || len_us < 4 {
            return Err(dmg(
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
                return Err(dmg(
                    "the schema section of a part of a sift_table is shorter than its promotions",
                ));
            }
            let npromo = usize::from(u16::from_ne_bytes([bytes[off], bytes[off + 1]]));
            off = align8(off + 2) + npromo * SIFT_COL_PROMO_SIZE;
        }
        off = align8(off);
        if off + usize::from(ncols) * SIFT_PART_COL_IDENTITY_SIZE > len_us {
            return Err(dmg(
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
pub(crate) unsafe fn sift_rs_tbl_f2_define_leaves(
    rel: *mut c_void,
    store: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: defines leaves from catalog or rewrite source inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_ddl_define_leaves_try(rel, store, eb)) }
}

/// Entrypoint for `sift_tbl_f2_adopt_layout`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_adopt_layout(
    to_rel: *mut c_void,
    to: *mut c_void,
    from: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: copies options, leaves, and sort key order inside `SIFT_HOST_TRY`.
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_r3_ddl_adopt_layout_try(to_rel, to, from, eb))
    }
}

/// Entrypoint for `sift_tbl_f2_build_col_map`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_build_col_map(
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

/// Entrypoint for `sift_tbl_f2_flush_all_slabs`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_flush_all_slabs(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes stage and every partition L0 slab inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_ddl_flush_all_slabs_try(rel, eb)) }
}

/// Entrypoint for `sift_tbl_f2_ddl_before`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_ddl_before(
    rel: *mut c_void,
    stmt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut err_kind: c_int = 0;
        let mut col_p: *const c_char = ptr::null();
        let mut opt_or_what_p: *const c_char = ptr::null();
        let mut type_p: *const c_char = ptr::null();
        let mut qcol_p: *const c_char = ptr::null();
        let mut is_str = false;
        crate::guard::host_try(|eb| {
            // SAFETY: inspects AlterTableStmt commands and applies fences inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_ddl_before_try(
                    rel,
                    stmt,
                    &mut err_kind,
                    &mut col_p,
                    &mut opt_or_what_p,
                    &mut type_p,
                    &mut qcol_p,
                    &mut is_str,
                    eb,
                )
            }
        })?;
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
                R3_ERR_DEPENDENT_OBJECTS,
                &format!(
                    "cannot drop column \"{col}\" of table \"{rname}\": the option {extra} names it"
                ),
                None,
                Some(&format!(
                    "Update or reset the option first with SELECT sift.table_reset_option('{rname}'::regclass, '{extra}')."
                )),
            )),
            2 => Err(raise_pg_err(
                R3_ERR_DEPENDENT_OBJECTS,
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
                    R3_ERR_FEATURE_NOT_SUPPORTED,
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
    })
}

/// Entrypoint for `sift_tbl_f2_ddl_after`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_ddl_after(
    rel: *mut c_void,
    parsetree: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs post-DDL catalog/store checks inside `SIFT_HOST_TRY`.
    unsafe { crate::guard::run_host_try(err, |eb| sift_r3_ddl_after_try(rel, parsetree, eb)) }
}
