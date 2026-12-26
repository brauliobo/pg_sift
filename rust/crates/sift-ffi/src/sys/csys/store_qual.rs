//! Live C-ABI cutover for `src/core/store/table_qual.c` (deleted).
//!
//! Decides which `sift_table` quals (column comparisons, IN lists, NULL tests,
//! bare boolean Vars/NOT) the columnar store evaluates exactly without heap
//! recheck.

use crate::st_try;
pub(crate) use crate::sys::crt::host::store_host::{
    sift_qual_host_bool_qual, sift_qual_host_clause_kind, sift_qual_host_col_info,
    sift_qual_host_commute_opexpr, sift_qual_host_const_info, sift_qual_host_copy_nulltest_strip,
    sift_qual_host_copy_opexpr, sift_qual_host_copy_saop_strip_lhs,
    sift_qual_host_deconstruct_datum_array, sift_qual_host_elem_type, sift_qual_host_f4_is_nan,
    sift_qual_host_f8_is_nan, sift_qual_host_node_expr_type, sift_qual_host_nulltest_inspect,
    sift_qual_host_numeric_exact, sift_qual_host_op_strategy, sift_qual_host_opexpr_opno,
    sift_qual_host_opexpr_strip_lhs, sift_qual_host_saop_inspect, sift_qual_host_strip_var,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLD_LOSSY;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_abi::pg::TIMESTAMPTZOID;

use sift_abi::{SiftErrBuf, SiftStatus};

#[allow(unused_imports)]
use crate::abi::consts::BT_LESS_STRATEGY;
const BT_EQUAL_STRATEGY: c_int = 3;
#[allow(unused_imports)]
use crate::abi::consts::BT_GREATER_STRATEGY;

const QUAL_KIND_VAR_OR_BOOL: u32 = 1;
const QUAL_KIND_OPEXPR: u32 = 2;
const QUAL_KIND_SCALAR_ARRAY_OP: u32 = 3;
const QUAL_KIND_NULL_TEST: u32 = 4;

/// Flattened leaf metadata extracted from `SiftStoreSchema` by the C host shim.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTableColInfo {
    pub holds: bool,
    pub flags: u16,
    pub lanes: u8,
    pub store: u8,
    pub col_type: u8,
    pub scale: c_int,
    pub opfamily: u32,
    pub is_varlena_timetz_other: bool,
}

#[inline]
const fn table_const_type(typid: u32) -> bool {
    matches!(
        typid,
        BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}

#[inline]
const fn table_key_type(typid: u32) -> bool {
    table_const_type(typid) || matches!(typid, FLOAT4OID | FLOAT8OID | NUMERICOID)
}

#[inline]
const fn table_time_exact(coltype: u32, typid: u32) -> bool {
    typid == coltype || typid == DATEOID || (coltype == DATEOID && typid == TIMESTAMPOID)
}

/// Checks whether `attno` of `SiftStoreSchema` is decided exactly by the store.
///
/// # Safety
/// `schema` must be a valid `SiftStoreSchema` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_table_col_exact(schema: *const c_void, attno: i16) -> bool {
    if schema.is_null() {
        return false;
    }
    let mut info = CTableColInfo::default();
    // SAFETY: reads leaf descriptor from `SiftStoreSchema`.
    unsafe { sift_qual_host_col_info(schema, attno, &mut info) };
    info.holds
        && (info.flags & SIFT_COLD_LOSSY) == 0
        && info.lanes <= 1
        && info.store != SIFT_COLS_STR
        && !info.is_varlena_timetz_other
}

fn table_value_exact(
    coltype: u32,
    scale: c_int,
    typid: u32,
    datum: usize,
    eq: bool,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match typid {
        FLOAT4OID => {
            // SAFETY: unpacks float4 Datum and checks NaN.
            *out = !unsafe { sift_qual_host_f4_is_nan(datum) };
            SiftStatus::Ok
        }
        FLOAT8OID => {
            // SAFETY: unpacks float8 Datum and checks NaN.
            *out = !unsafe { sift_qual_host_f8_is_nan(datum) };
            SiftStatus::Ok
        }
        NUMERICOID => {
            // SAFETY: checks `sift_col_numeric_key_fits` & round-down == round-up inside `SIFT_HOST_TRY`.
            unsafe { sift_qual_host_numeric_exact(scale, datum, eq, out, err) }
        }
        TIMESTAMPOID | TIMESTAMPTZOID => {
            *out = table_time_exact(coltype, typid);
            SiftStatus::Ok
        }
        _ => {
            *out = true;
            SiftStatus::Ok
        }
    }
}

/// Core FFI entry for `sift_store_table_operand_exact`.
///
/// # Safety
/// `operand`, `out`, and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_store_table_operand_exact(
    coltype: u32,
    scale: c_int,
    operand: *const c_void,
    eq: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut typid = 0u32;
    // SAFETY: calls `exprType(operand)` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_qual_host_node_expr_type(operand, &mut typid, err) });
    let mut is_const = false;
    let mut is_null = false;
    let mut ctype = 0u32;
    let mut datum = 0usize;
    // SAFETY: inspects `Const` fields without throwing.
    unsafe {
        sift_qual_host_const_info(operand, &mut is_const, &mut is_null, &mut ctype, &mut datum);
    }
    if is_const {
        if is_null {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = true };
            return SiftStatus::Ok;
        }
        let mut exact = false;
        let st = table_value_exact(coltype, scale, typid, datum, eq, &mut exact, err);
        if st == SiftStatus::Ok {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = exact };
        }
        return st;
    }
    let exact = match typid {
        FLOAT4OID | FLOAT8OID | NUMERICOID => false,
        TIMESTAMPOID | TIMESTAMPTZOID => table_time_exact(coltype, typid),
        _ => true,
    };
    // SAFETY: caller provides writable `out`.
    unsafe { *out = exact };
    SiftStatus::Ok
}

fn table_column(schema: *const c_void, node: *mut c_void) -> i16 {
    let mut is_var = false;
    let mut levelsup = 0u32;
    let mut attno = 0i16;
    // SAFETY: strips relabel and inspects `Var` fields.
    unsafe { sift_qual_host_strip_var(node, &mut is_var, &mut levelsup, &mut attno) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !is_var || levelsup != 0 || !unsafe { sift_store_table_col_exact(schema, attno) } {
        return 0;
    }
    attno
}

fn table_compare(
    schema: *const c_void,
    op: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out`.
    unsafe { *out = ptr::null_mut() };
    let mut q: *mut c_void = ptr::null_mut();
    let mut l: *mut c_void = ptr::null_mut();
    let mut r: *mut c_void = ptr::null_mut();
    let mut _opno = 0u32;
    let mut nargs = 0;
    // SAFETY: copies `OpExpr` and unpacks args inside `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_qual_host_copy_opexpr(op, &mut q, &mut l, &mut r, &mut _opno, &mut nargs, err)
    };
    if st != SiftStatus::Ok || nargs != 2 {
        return st;
    }
    let mut commuted = false;
    // SAFETY: commutes `Const op Var` to `Var op' Const` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_qual_host_commute_opexpr(q, &mut l, &mut r, &mut commuted, err) };
    if st != SiftStatus::Ok || !commuted {
        return st;
    }
    let att = table_column(schema, l);
    if att == 0 {
        return SiftStatus::Ok;
    }
    let mut is_const = false;
    let mut is_null = false;
    let mut rtype = 0u32;
    let mut _rdatum = 0usize;
    // SAFETY: inspects right operand `Const`.
    unsafe {
        sift_qual_host_const_info(r, &mut is_const, &mut is_null, &mut rtype, &mut _rdatum);
    }
    if !is_const || is_null || !table_key_type(rtype) {
        return SiftStatus::Ok;
    }
    let mut ltype = 0u32;
    // SAFETY: calls `exprType(l)` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_qual_host_node_expr_type(l, &mut ltype, err) });
    if !(rtype == ltype || (table_const_type(rtype) && table_const_type(ltype))) {
        return SiftStatus::Ok;
    }

    let mut info = CTableColInfo::default();
    // SAFETY: reads scale and opfamily for `att`.
    unsafe { sift_qual_host_col_info(schema, att, &mut info) };
    // SAFETY: reads `q->opno` and strategy number.
    let opno = unsafe { sift_qual_host_opexpr_opno(q) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let strat = unsafe { sift_qual_host_op_strategy(opno, info.opfamily) };
    if !(BT_LESS_STRATEGY..=BT_GREATER_STRATEGY).contains(&strat) {
        return SiftStatus::Ok;
    }
    let mut exact = false;
    // SAFETY: verifies constant exactness for `ltype` and `info.scale`.
    let st = unsafe {
        sift_rs_store_table_operand_exact(
            ltype,
            info.scale,
            r,
            strat == BT_EQUAL_STRATEGY,
            &mut exact,
            err,
        )
    };
    if st != SiftStatus::Ok || !exact {
        return st;
    }
    // SAFETY: strips relabel from LHS of copied `OpExpr`.
    unsafe {
        sift_qual_host_opexpr_strip_lhs(q, l);
        *out = q;
    }
    SiftStatus::Ok
}

fn table_in_list(
    schema: *const c_void,
    sa: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out`.
    unsafe { *out = ptr::null_mut() };
    let mut use_or = false;
    let mut opno = 0u32;
    let mut l: *mut c_void = ptr::null_mut();
    let mut r: *mut c_void = ptr::null_mut();
    // SAFETY: inspects `ScalarArrayOpExpr`.
    unsafe { sift_qual_host_saop_inspect(sa, &mut use_or, &mut opno, &mut l, &mut r) };
    let att = table_column(schema, l);
    if !use_or || att == 0 {
        return SiftStatus::Ok;
    }
    let mut is_const = false;
    let mut is_null = false;
    let mut rtype = 0u32;
    let mut rdatum = 0usize;
    // SAFETY: inspects RHS `Const`.
    unsafe { sift_qual_host_const_info(r, &mut is_const, &mut is_null, &mut rtype, &mut rdatum) };
    if !is_const || is_null {
        return SiftStatus::Ok;
    }
    let mut ltype = 0u32;
    // SAFETY: calls `exprType(l)` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_qual_host_node_expr_type(l, &mut ltype, err) });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !table_key_type(ltype) || unsafe { sift_qual_host_elem_type(rtype) } != ltype {
        return SiftStatus::Ok;
    }
    let mut info = CTableColInfo::default();
    // SAFETY: reads scale and opfamily for `att`.
    unsafe { sift_qual_host_col_info(schema, att, &mut info) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_qual_host_op_strategy(opno, info.opfamily) } != BT_EQUAL_STRATEGY {
        return SiftStatus::Ok;
    }

    let mut el: *mut usize = ptr::null_mut();
    let mut nl: *mut bool = ptr::null_mut();
    let mut n: c_int = 0;
    // SAFETY: detoasts and deconstructs PG `ArrayType` inside `SIFT_HOST_TRY`.
    st_try!(unsafe {
        sift_qual_host_deconstruct_datum_array(rdatum, ltype, &mut el, &mut nl, &mut n, err)
    });
    for i in 0..(n.max(0) as usize) {
        // SAFETY: `i < n` within arrays returned by `deconstruct_array`.
        let is_elem_null = unsafe { *nl.add(i) };
        if !is_elem_null {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let elem_datum = unsafe { *el.add(i) };
            let mut exact = false;
            let st = table_value_exact(ltype, info.scale, ltype, elem_datum, true, &mut exact, err);
            if st != SiftStatus::Ok || !exact {
                return st;
            }
        }
    }
    // SAFETY: copies `ScalarArrayOpExpr` and strips relabel from LHS inside `SIFT_HOST_TRY`.
    unsafe { sift_qual_host_copy_saop_strip_lhs(sa, l, out, err) }
}

fn table_null_test(
    schema: *const c_void,
    nt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out`.
    unsafe { *out = ptr::null_mut() };
    let mut argisrow = false;
    let mut arg: *mut c_void = ptr::null_mut();
    // SAFETY: inspects `NullTest` fields.
    unsafe { sift_qual_host_nulltest_inspect(nt, &mut argisrow, &mut arg) };
    if argisrow || table_column(schema, arg) == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: copies `NullTest` and strips relabel from arg inside `SIFT_HOST_TRY`.
    unsafe { sift_qual_host_copy_nulltest_strip(nt, out, err) }
}

/// Core FFI entry for `sift_store_table_qual`.
///
/// # Safety
/// `schema`, `clause`, `out`, and `err` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_store_table_qual(
    schema: *const c_void,
    clause: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides writable `out`.
    unsafe { *out = ptr::null_mut() };
    if schema.is_null() || clause.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: dispatches on `nodeTag(clause)`.
    match unsafe { sift_qual_host_clause_kind(clause) } {
        QUAL_KIND_VAR_OR_BOOL => {
            let mut op: *mut c_void = ptr::null_mut();
            // SAFETY: constructs `Var = true/false` OpExpr inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_qual_host_bool_qual(clause, &mut op, err) };
            if st != SiftStatus::Ok || op.is_null() {
                return st;
            }
            table_compare(schema, op, out, err)
        }
        QUAL_KIND_OPEXPR => table_compare(schema, clause, out, err),
        QUAL_KIND_SCALAR_ARRAY_OP => table_in_list(schema, clause, out, err),
        QUAL_KIND_NULL_TEST => table_null_test(schema, clause, out, err),
        _ => SiftStatus::Ok,
    }
}
