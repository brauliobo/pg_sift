use crate::abi::consts::BT_EQUAL_STRATEGY;
use crate::abi::consts::{BT_GREATER_STRATEGY, BT_LESS_STRATEGY};
pub(crate) use crate::crt::host::store::{
    sift_qual_host_bool_qual, sift_qual_host_clause_kind, sift_qual_host_col_info,
    sift_qual_host_commute_opexpr, sift_qual_host_const_info, sift_qual_host_copy_nulltest_strip,
    sift_qual_host_copy_opexpr, sift_qual_host_copy_saop_strip_lhs,
    sift_qual_host_deconstruct_datum_array, sift_qual_host_elem_type, sift_qual_host_f4_is_nan,
    sift_qual_host_f8_is_nan, sift_qual_host_node_expr_type, sift_qual_host_nulltest_inspect,
    sift_qual_host_numeric_exact, sift_qual_host_op_strategy, sift_qual_host_opexpr_opno,
    sift_qual_host_opexpr_strip_lhs, sift_qual_host_saop_inspect, sift_qual_host_strip_var,
};
use crate::try_status;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{SIFT_COLD_LOSSY, SIFT_COLS_STR};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_abi::{SiftErrBuf, SiftStatus};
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
pub unsafe extern "C" fn sift_store_table_col_exact(schema: *const c_void, attno: i16) -> bool {
    if schema.is_null() {
        return false;
    }
    let mut info = CTableColInfo::default();
    unsafe { sift_qual_host_col_info(schema.cast(), attno, &mut info) };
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    match typid {
        FLOAT4OID => {
            *out = !sift_qual_host_f4_is_nan(datum);
            SiftStatus::Ok
        }
        FLOAT8OID => {
            *out = !sift_qual_host_f8_is_nan(datum);
            SiftStatus::Ok
        }
        NUMERICOID => unsafe { sift_qual_host_numeric_exact(scale, datum, eq, out, err) },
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
pub(crate) unsafe fn sift_rs_store_table_operand_exact(
    coltype: u32,
    scale: c_int,
    operand: *const sift_abi::PgNode,
    eq: bool,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut typid = 0u32;
        try_status!(sift_qual_host_node_expr_type(operand, &mut typid, err));
        let (mut is_const, mut is_null, mut ctype, mut datum) = (false, false, 0u32, 0usize);
        sift_qual_host_const_info(operand, &mut is_const, &mut is_null, &mut ctype, &mut datum);
        if is_const {
            if is_null {
                *out = true;
                return SiftStatus::Ok;
            }
            let mut exact = false;
            let st = table_value_exact(coltype, scale, typid, datum, eq, &mut exact, err);
            if st == SiftStatus::Ok {
                *out = exact;
            }
            return st;
        }
        let exact = match typid {
            FLOAT4OID | FLOAT8OID | NUMERICOID => false,
            TIMESTAMPOID | TIMESTAMPTZOID => table_time_exact(coltype, typid),
            _ => true,
        };
        *out = exact;
        SiftStatus::Ok
    }
}
fn table_column(
    schema: *const sift_abi::handles::SiftColSchema,
    node: *mut sift_abi::PgNode,
) -> i16 {
    unsafe {
        let (mut is_var, mut levelsup, mut attno) = (false, 0u32, 0i16);
        sift_qual_host_strip_var(node, &mut is_var, &mut levelsup, &mut attno);
        if !is_var || levelsup != 0 || !sift_store_table_col_exact(schema.cast(), attno) {
            return 0;
        }
        attno
    }
}
fn table_compare(
    schema: *const sift_abi::handles::SiftColSchema,
    op: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        let (mut q, mut l, mut r, mut _opno) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0u32);
        let mut nargs = 0;
        let st =
            sift_qual_host_copy_opexpr(op, &mut q, &mut l, &mut r, &mut _opno, &mut nargs, err);
        if st != SiftStatus::Ok || nargs != 2 {
            return st;
        }
        let mut commuted = false;
        let st = sift_qual_host_commute_opexpr(q, &mut l, &mut r, &mut commuted, err);
        if st != SiftStatus::Ok || !commuted {
            return st;
        }
        let att = table_column(schema, l);
        if att == 0 {
            return SiftStatus::Ok;
        }
        let (mut is_const, mut is_null, mut rtype, mut _rdatum) = (false, false, 0u32, 0usize);
        sift_qual_host_const_info(r, &mut is_const, &mut is_null, &mut rtype, &mut _rdatum);
        if !is_const || is_null || !table_key_type(rtype) {
            return SiftStatus::Ok;
        }
        let mut ltype = 0u32;
        try_status!(sift_qual_host_node_expr_type(l, &mut ltype, err));
        if !(rtype == ltype || (table_const_type(rtype) && table_const_type(ltype))) {
            return SiftStatus::Ok;
        }
        let mut info = CTableColInfo::default();
        sift_qual_host_col_info(schema, att, &mut info);
        let opno = sift_qual_host_opexpr_opno(q);
        let strat = sift_qual_host_op_strategy(opno, info.opfamily);
        if !(BT_LESS_STRATEGY..=BT_GREATER_STRATEGY).contains(&strat) {
            return SiftStatus::Ok;
        }
        let mut exact = false;
        let st = sift_rs_store_table_operand_exact(
            ltype,
            info.scale,
            r,
            strat == BT_EQUAL_STRATEGY as i32,
            &mut exact,
            err,
        );
        if st != SiftStatus::Ok || !exact {
            return st;
        }
        sift_qual_host_opexpr_strip_lhs(q, l);
        *out = q;
        SiftStatus::Ok
    }
}
fn table_in_list(
    schema: *const sift_abi::handles::SiftColSchema,
    sa: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        let (mut use_or, mut opno, mut l, mut r) = (false, 0u32, ptr::null_mut(), ptr::null_mut());
        sift_qual_host_saop_inspect(sa, &mut use_or, &mut opno, &mut l, &mut r);
        let att = table_column(schema, l);
        if !use_or || att == 0 {
            return SiftStatus::Ok;
        }
        let (mut is_const, mut is_null, mut rtype, mut rdatum) = (false, false, 0u32, 0usize);
        sift_qual_host_const_info(r, &mut is_const, &mut is_null, &mut rtype, &mut rdatum);
        if !is_const || is_null {
            return SiftStatus::Ok;
        }
        let mut ltype = 0u32;
        try_status!(sift_qual_host_node_expr_type(l, &mut ltype, err));
        if !table_key_type(ltype) || sift_qual_host_elem_type(rtype) != ltype {
            return SiftStatus::Ok;
        }
        let mut info = CTableColInfo::default();
        sift_qual_host_col_info(schema, att, &mut info);
        if sift_qual_host_op_strategy(opno, info.opfamily) != BT_EQUAL_STRATEGY as i32 {
            return SiftStatus::Ok;
        }
        let (mut el, mut nl) = (ptr::null_mut(), ptr::null_mut());
        let mut n: c_int = 0;
        try_status!(sift_qual_host_deconstruct_datum_array(
            rdatum, ltype, &mut el, &mut nl, &mut n, err
        ));
        for (i, &is_elem_null) in sift_pg_base::guard::opt_slice(nl, n.max(0) as usize)
            .iter()
            .enumerate()
        {
            if !is_elem_null {
                let elem_datum = *el.add(i);
                let mut exact = false;
                let st =
                    table_value_exact(ltype, info.scale, ltype, elem_datum, true, &mut exact, err);
                if st != SiftStatus::Ok || !exact {
                    return st;
                }
            }
        }
        sift_qual_host_copy_saop_strip_lhs(sa, l, out, err)
    }
}
fn table_null_test(
    schema: *const sift_abi::handles::SiftColSchema,
    nt: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        let (mut argisrow, mut arg) = (false, ptr::null_mut());
        sift_qual_host_nulltest_inspect(nt, &mut argisrow, &mut arg);
        if argisrow || table_column(schema, arg) == 0 {
            return SiftStatus::Ok;
        }
        sift_qual_host_copy_nulltest_strip(nt, out, err)
    }
}
pub(crate) unsafe fn sift_rs_store_table_qual(
    schema: *const sift_abi::handles::SiftColSchema,
    clause: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        if schema.is_null() || clause.is_null() {
            return SiftStatus::Ok;
        }
        match sift_qual_host_clause_kind(clause) {
            QUAL_KIND_VAR_OR_BOOL => {
                let mut op = ptr::null_mut();
                let st = sift_qual_host_bool_qual(clause, &mut op, err);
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
}
