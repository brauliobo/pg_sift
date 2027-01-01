use crate::abi::consts::BT_EQUAL_STRATEGY;
use crate::abi::consts::{BT_GREATER_STRATEGY, BT_LESS_STRATEGY};
pub(crate) use crate::crt::host::store::{
    Node, SaopParts, sift_qual_host_bool_qual, sift_qual_host_clause_kind, sift_qual_host_col_info,
    sift_qual_host_commute_opexpr, sift_qual_host_const_info, sift_qual_host_copy_nulltest_strip,
    sift_qual_host_copy_opexpr, sift_qual_host_copy_saop_strip_lhs, sift_qual_host_deconstruct_datum_array,
    sift_qual_host_elem_type, sift_qual_host_node_expr_type, sift_qual_host_nulltest_inspect,
    sift_qual_host_numeric_exact, sift_qual_host_op_strategy, sift_qual_host_opexpr_opno,
    sift_qual_host_opexpr_strip_lhs, sift_qual_host_saop_inspect, sift_qual_host_strip_var,
};
use core::ffi::{c_int, c_void};
use sift_abi::col::{SIFT_COLD_LOSSY, SIFT_COLS_STR};
use sift_abi::handles::SiftColSchema;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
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
pub unsafe fn sift_store_table_col_exact(schema: *const c_void, attno: i16) -> bool {
    // SAFETY: the caller passes null or a schema of a store.
    unsafe { schema.cast::<SiftColSchema>().as_ref() }.is_some_and(|schema| column_is_exact(schema, attno))
}
/// Whether the store keeps column `attno` exactly as the table does.
fn column_is_exact(schema: &SiftColSchema, attno: i16) -> bool {
    let info = sift_qual_host_col_info(schema, attno);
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
    // SAFETY: the caller passes a live expression.
    let operand = unsafe { PgRef::from_raw(operand) }.ok_or_else(|| SiftError::invariant("a missing operand"))?;
    operand_exact(coltype, scale, operand, eq)
}
fn operand_exact(coltype: u32, scale: c_int, operand: Node<'_>, eq: bool) -> Result<bool, SiftError> {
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
/// The column that `node` reads, if the store keeps it exactly; else 0.
fn table_column(schema: &SiftColSchema, node: Option<Node<'_>>) -> i16 {
    let Some(var) = node.map(sift_qual_host_strip_var) else { return 0 };
    if !var.is_var || var.levelsup != 0 || !column_is_exact(schema, var.attno) {
        return 0;
    }
    var.attno
}
/// # Safety
/// `op` is an `OpExpr`.
unsafe fn table_compare<'a>(schema: &SiftColSchema, op: Node<'a>) -> Result<Option<Node<'a>>, SiftError> {
    // SAFETY: the copy is an `OpExpr` too.
    unsafe {
        let Some(mut copy) = sift_qual_host_copy_opexpr(op)? else { return Ok(None) };
        if copy.nargs != 2 || !sift_qual_host_commute_opexpr(&mut copy)? {
            return Ok(None);
        }
        let att = table_column(schema, copy.left);
        let (Some(left), Some(right)) = (copy.left, copy.right) else { return Ok(None) };
        let value = sift_qual_host_const_info(right);
        let rtype = value.typid;
        if att == 0 || !value.is_const || value.is_null || !table_key_type(rtype) {
            return Ok(None);
        }
        let ltype = sift_qual_host_node_expr_type(left)?;
        if !(rtype == ltype || (table_const_type(rtype) && table_const_type(ltype))) {
            return Ok(None);
        }
        let info = sift_qual_host_col_info(schema, att);
        let strat = sift_qual_host_op_strategy(sift_qual_host_opexpr_opno(copy.q), info.opfamily);
        if !(BT_LESS_STRATEGY..=BT_GREATER_STRATEGY).contains(&strat)
            || !operand_exact(ltype, info.scale, right, strat == BT_EQUAL_STRATEGY as i32)?
        {
            return Ok(None);
        }
        sift_qual_host_opexpr_strip_lhs(copy.q, left);
        Ok(Some(copy.q))
    }
}
/// # Safety
/// `sa` is a `ScalarArrayOpExpr`.
unsafe fn table_in_list<'a>(schema: &SiftColSchema, sa: Node<'a>) -> Result<Option<Node<'a>>, SiftError> {
    // SAFETY: as the caller says.
    unsafe {
        let SaopParts { l, r, opno, use_or } = sift_qual_host_saop_inspect(sa);
        let att = table_column(schema, l);
        let (Some(left), Some(right)) = (l, r) else { return Ok(None) };
        if !use_or || att == 0 {
            return Ok(None);
        }
        let value = sift_qual_host_const_info(right);
        if !value.is_const || value.is_null {
            return Ok(None);
        }
        let ltype = sift_qual_host_node_expr_type(left)?;
        if !table_key_type(ltype) || sift_qual_host_elem_type(value.typid) != ltype {
            return Ok(None);
        }
        let info = sift_qual_host_col_info(schema, att);
        if sift_qual_host_op_strategy(opno, info.opfamily) != BT_EQUAL_STRATEGY as i32 {
            return Ok(None);
        }
        for element in sift_qual_host_deconstruct_datum_array(value.datum, ltype)? {
            if !table_value_exact(ltype, info.scale, ltype, element, true)? {
                return Ok(None);
            }
        }
        sift_qual_host_copy_saop_strip_lhs(sa, left)
    }
}
/// # Safety
/// `nt` is a `NullTest`.
unsafe fn table_null_test<'a>(schema: &SiftColSchema, nt: Node<'a>) -> Result<Option<Node<'a>>, SiftError> {
    // SAFETY: as the caller says.
    unsafe {
        let (argisrow, arg) = sift_qual_host_nulltest_inspect(nt);
        if argisrow || table_column(schema, arg) == 0 {
            return Ok(None);
        }
        sift_qual_host_copy_nulltest_strip(nt)
    }
}
/// The qualifier that the store of `schema` can test exactly for `clause`, if there is one.
pub(crate) fn sift_rs_store_table_qual<'a>(
    schema: Option<&SiftColSchema>,
    clause: Option<Node<'a>>,
) -> Result<Option<Node<'a>>, SiftError> {
    let (Some(schema), Some(clause)) = (schema, clause) else { return Ok(None) };
    // SAFETY: the kind of the clause says which node it is.
    unsafe {
        match sift_qual_host_clause_kind(clause) {
            QUAL_KIND_VAR_OR_BOOL => match sift_qual_host_bool_qual(clause)? {
                Some(op) => table_compare(schema, op),
                None => Ok(None),
            },
            QUAL_KIND_OPEXPR => table_compare(schema, clause),
            QUAL_KIND_SCALAR_ARRAY_OP => table_in_list(schema, clause),
            QUAL_KIND_NULL_TEST => table_null_test(schema, clause),
            _ => Ok(None),
        }
    }
}
