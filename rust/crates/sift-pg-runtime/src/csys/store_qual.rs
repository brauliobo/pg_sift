use crate::abi::consts::BT_EQUAL_STRATEGY;
use crate::abi::consts::{BT_GREATER_STRATEGY, BT_LESS_STRATEGY};
pub(crate) use crate::crt::host::store::{
    sift_qual_host_bool_qual, sift_qual_host_clause_kind, sift_qual_host_col_info, sift_qual_host_commute_opexpr,
    sift_qual_host_const_info, sift_qual_host_copy_nulltest_strip, sift_qual_host_copy_opexpr,
    sift_qual_host_copy_saop_strip_lhs, sift_qual_host_deconstruct_datum_array, sift_qual_host_elem_type,
     sift_qual_host_node_expr_type, sift_qual_host_nulltest_inspect,
    sift_qual_host_numeric_exact, sift_qual_host_op_strategy, sift_qual_host_opexpr_opno,
    sift_qual_host_opexpr_strip_lhs, sift_qual_host_saop_inspect, sift_qual_host_strip_var, SaopParts,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLD_LOSSY, SIFT_COLS_STR};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
const QUAL_KIND_VAR_OR_BOOL: u32 = 1;
const QUAL_KIND_OPEXPR: u32 = 2;
const QUAL_KIND_SCALAR_ARRAY_OP: u32 = 3;
const QUAL_KIND_NULL_TEST: u32 = 4;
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
    matches!(typid, BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
}
#[inline]
const fn table_key_type(typid: u32) -> bool {
    table_const_type(typid) || matches!(typid, FLOAT4OID | FLOAT8OID | NUMERICOID)
}
#[inline]
const fn table_time_exact(coltype: u32, typid: u32) -> bool {
    typid == coltype || typid == DATEOID || (coltype == DATEOID && typid == TIMESTAMPOID)
}
/// # Safety
/// `schema` is null or a schema of a store.
pub unsafe fn sift_store_table_col_exact(schema: *const c_void, attno: i16) -> bool {
    if schema.is_null() {
        return false;
    }
    let info = unsafe { sift_qual_host_col_info(schema.cast(), attno) };
    info.holds
        && (info.flags & SIFT_COLD_LOSSY) == 0
        && info.lanes <= 1
        && info.store != SIFT_COLS_STR
        && !info.is_varlena_timetz_other
}
fn table_value_exact(coltype: u32, scale: c_int, typid: u32, datum: usize, eq: bool) -> Result<bool, SiftError> {
    match typid {
        FLOAT4OID => Ok(!f32::from_bits(datum as u32).is_nan()),
        FLOAT8OID => Ok(!f64::from_bits(datum as u64).is_nan()),
        NUMERICOID => unsafe { sift_qual_host_numeric_exact(scale, datum, eq) },
        TIMESTAMPOID | TIMESTAMPTZOID => Ok(table_time_exact(coltype, typid)),
        _ => Ok(true),
    }
}
pub unsafe fn sift_rs_store_table_operand_exact(
    coltype: u32,
    scale: c_int,
    operand: *const sift_abi::PgNode,
    eq: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let typid = sift_qual_host_node_expr_type(operand)?;
        let value = sift_qual_host_const_info(operand);
        if value.is_const {
            if value.is_null {
                return Ok(true);
            }
            return table_value_exact(coltype, scale, typid, value.datum, eq);
        }
        Ok(match typid {
            FLOAT4OID | FLOAT8OID | NUMERICOID => false,
            TIMESTAMPOID | TIMESTAMPTZOID => table_time_exact(coltype, typid),
            _ => true,
        })
    }
}
/// # Safety
/// As [`sift_rs_store_table_qual`]; the node must be valid.
unsafe fn table_column(schema: *const sift_abi::handles::SiftColSchema, node: *mut sift_abi::PgNode) -> i16 {
    unsafe {
        let var = sift_qual_host_strip_var(node);
        if !var.is_var || var.levelsup != 0 || !sift_store_table_col_exact(schema.cast(), var.attno) {
            return 0;
        }
        var.attno
    }
}
/// # Safety
/// As [`sift_rs_store_table_qual`]; the node must be valid.
unsafe fn table_compare(
    schema: *const sift_abi::handles::SiftColSchema,
    op: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let (q, mut l, mut r, _opno, nargs) = sift_qual_host_copy_opexpr(op)?;
        if nargs != 2 || !sift_qual_host_commute_opexpr(q, &mut l, &mut r)? {
            return Ok(ptr::null_mut());
        }
        let att = table_column(schema, l);
        if att == 0 {
            return Ok(ptr::null_mut());
        }
        let right = sift_qual_host_const_info(r);
        let rtype = right.typid;
        if !right.is_const || right.is_null || !table_key_type(rtype) {
            return Ok(ptr::null_mut());
        }
        let ltype = sift_qual_host_node_expr_type(l)?;
        if !(rtype == ltype || (table_const_type(rtype) && table_const_type(ltype))) {
            return Ok(ptr::null_mut());
        }
        let info = sift_qual_host_col_info(schema, att);
        let opno = sift_qual_host_opexpr_opno(q);
        let strat = sift_qual_host_op_strategy(opno, info.opfamily);
        if !(BT_LESS_STRATEGY..=BT_GREATER_STRATEGY).contains(&strat) {
            return Ok(ptr::null_mut());
        }
        if !sift_rs_store_table_operand_exact(ltype, info.scale, r, strat == BT_EQUAL_STRATEGY as i32)? {
            return Ok(ptr::null_mut());
        }
        sift_qual_host_opexpr_strip_lhs(q, l);
        Ok(q)
    }
}
/// # Safety
/// As [`sift_rs_store_table_qual`]; the node must be valid.
unsafe fn table_in_list(
    schema: *const sift_abi::handles::SiftColSchema,
    sa: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let SaopParts { l, r, opno, use_or } = sift_qual_host_saop_inspect(sa);
        let att = table_column(schema, l);
        if !use_or || att == 0 {
            return Ok(ptr::null_mut());
        }
        let right = sift_qual_host_const_info(r);
        let rtype = right.typid;
        if !right.is_const || right.is_null {
            return Ok(ptr::null_mut());
        }
        let ltype = sift_qual_host_node_expr_type(l)?;
        if !table_key_type(ltype) || sift_qual_host_elem_type(rtype) != ltype {
            return Ok(ptr::null_mut());
        }
        let info = sift_qual_host_col_info(schema, att);
        if sift_qual_host_op_strategy(opno, info.opfamily) != BT_EQUAL_STRATEGY as i32 {
            return Ok(ptr::null_mut());
        }
        for element in sift_qual_host_deconstruct_datum_array(right.datum, ltype)? {
            if !table_value_exact(ltype, info.scale, ltype, element, true)? {
                return Ok(ptr::null_mut());
            }
        }
        sift_qual_host_copy_saop_strip_lhs(sa, l)
    }
}
/// # Safety
/// As [`sift_rs_store_table_qual`]; the node must be valid.
unsafe fn table_null_test(
    schema: *const sift_abi::handles::SiftColSchema,
    nt: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let (argisrow, arg) = sift_qual_host_nulltest_inspect(nt);
        if argisrow || table_column(schema, arg) == 0 {
            return Ok(ptr::null_mut());
        }
        sift_qual_host_copy_nulltest_strip(nt)
    }
}
/// # Safety
/// `schema` must be null or a schema of a store, and `clause` null or an expression.
pub(crate) unsafe fn sift_rs_store_table_qual(
    schema: *const sift_abi::handles::SiftColSchema,
    clause: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        if schema.is_null() || clause.is_null() {
            return Ok(ptr::null_mut());
        }
        match sift_qual_host_clause_kind(clause) {
            QUAL_KIND_VAR_OR_BOOL => {
                let op = sift_qual_host_bool_qual(clause)?;
                if op.is_null() {
                    return Ok(ptr::null_mut());
                }
                table_compare(schema, op)
            }
            QUAL_KIND_OPEXPR => table_compare(schema, clause),
            QUAL_KIND_SCALAR_ARRAY_OP => table_in_list(schema, clause),
            QUAL_KIND_NULL_TEST => table_null_test(schema, clause),
            _ => Ok(ptr::null_mut()),
        }
    }
}
