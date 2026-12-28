use crate::hooks::{
    agg_class_of_oid, sift_agg_cells_filter_dims, sift_agg_cells_range_dim,
    sift_agg_shift_interval_ok, sift_rs_two_bin_op_of, sift_rs_two_elem_cols_ok,
    sift_rs_two_inner_header_ok,
};
use crate::plan::abi::unnest::{
    AND_EXPR, COERCE_IMPLICIT_CAST, CSiftAggPgItem, CSiftTwoBinPred, CSiftTwoExtPlan, INDEX_VAR,
    INNER_VAR, IS_NOT_NULL, IS_NULL, OR_EXPR, OUTER_VAR, PVC_RECURSE_AGGREGATES,
    PVC_RECURSE_PLACEHOLDERS, PVC_RECURSE_WINDOWFUNCS, SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM,
    SIFT_AGG_ELEM_VATT, SIFT_AGG_MAX_COLS, SIFT_AGG_SCALE_DATUM, SIFT_MUNIT_MONTH,
    SIFT_TWO_BIN_MAX_CLAUSES, SPK_INT, SPK_STR, STWO_PRED_IS_NULL, STWO_PRED_NOT_NULL, SVD_PG_EXPR,
    key_bin_idx,
};
use crate::plan::consts::{SIFT_AGG_JOINED_DIM, SPO_EQ};
use crate::plan::unnest::cells::two_bind::elem_single_eq_slot_inner;
use crate::plan::unnest::cells::two_dead::{
    classify_mapping_dim_inner, dead_jexpr_elem_inner, filter_dims_ok_inner,
};
use crate::plan::unnest::cells::vqual::{cells_may_raise_inner, cells_vqual_ok_inner};
use crate::plan::unnest::cells::{
    cells_derive_inputs_ok_inner, cells_jexpr_inputs_ok_inner, cells_pgexpr_ok_inner,
};
use crate::plan::unnest::elements::elem_null_cast_raises_inner;
use crate::plan::unnest::host::UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR;
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR;
use crate::plan::unnest::host::UNNEST_TAG_LIST as TAG_LIST;
use crate::plan::unnest::host::UNNEST_TAG_NULLTEST as TAG_NULLTEST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    agg_key_generic, agg_type_native, bms_add_member, bms_free, bms_is_member, bms_num_members,
    contain_subplans, contain_volatile, expr_type, get_tle_by_resno, list_len, list_nth,
    list_nth_int, mcxt_current, node_children, node_inspect, pull_var_clause, strip_relabel_const,
    text_bytes_equal,
};
use crate::plan::unnest::host_plan::{
    agg_node_may_raise, clause_bind, elem_where_may_raise, pgexpr_item, safety_flag,
};
use crate::plan::unnest::month_shift::{
    MonthExprJexprInnerArgs, month_expr_derive_inner, month_expr_jexpr_inner,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_C_TEXT, SAGG_COUNT, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::{DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_filter_eval::CSiftClause;
use sift_pg_agg_abi::exec_unnest_leaf::CPgInterval;
fn unwrap_num_cast(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut cur = strip_relabel_const(n.cast())?;
    while !cur.is_null() {
        let ni = node_inspect(cur.cast())?;
        if ni.tag != TAG_FUNCEXPR
            || ni.i32s[0] != COERCE_IMPLICIT_CAST
            || list_len(ni.ptrs[0].cast())? != 1
        {
            break;
        }
        let arg = strip_relabel_const(list_nth(ni.ptrs[0].cast(), 0)?.cast())?;
        let atyp = expr_type(arg.cast())?;
        if !matches!(atyp, INT2OID | INT4OID | INT8OID | FLOAT4OID | FLOAT8OID) {
            break;
        }
        cur = arg;
    }
    Ok(cur.cast())
}
pub fn resolve_const(
    n: *const sift_abi::PgNode,
    sub_tlist: *const sift_abi::PgNode,
    inner_tlist: *const sift_abi::PgNode,
) -> Result<Option<*const sift_abi::PgNode>, SiftError> {
    let s = strip_relabel_const(n.cast())?;
    if s.is_null() {
        return Ok(None);
    }
    let ni = node_inspect(s.cast())?;
    if ni.tag == TAG_CONST {
        return Ok(Some(s.cast()));
    }
    if ni.tag != TAG_VAR || ni.i32s[1] < 1 || ni.i32s[0] == OUTER_VAR || ni.i32s[0] == INNER_VAR {
        return Ok(None);
    }
    let mut attno = ni.i32s[1];
    if !sub_tlist.is_null() {
        let te = get_tle_by_resno(sub_tlist.cast(), attno)?;
        if te.is_null() {
            return Ok(None);
        }
        let e = strip_relabel_const(node_inspect(te.cast())?.ptrs[0].cast())?;
        let en = node_inspect(e.cast())?;
        if en.tag == TAG_CONST {
            return Ok(Some(e.cast()));
        }
        if en.tag != TAG_VAR || en.i32s[1] < 1 {
            return Ok(None);
        }
        attno = en.i32s[1];
    }
    let te = get_tle_by_resno(inner_tlist.cast(), attno)?;
    if te.is_null() {
        return Ok(None);
    }
    let e = strip_relabel_const(node_inspect(te.cast())?.ptrs[0].cast())?;
    if node_inspect(e.cast())?.tag == TAG_CONST {
        Ok(Some(e.cast()))
    } else {
        Ok(None)
    }
}
pub fn is_spine_only_expr(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let vars = pull_var_clause(
        n.cast(),
        PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS,
    )?;
    if vars.is_null() {
        return Ok(false);
    }
    for i in 0..list_len(vars.cast())? {
        let vn = node_inspect(list_nth(vars.cast(), i)?)?;
        if vn.i32s[0] != OUTER_VAR || vn.i32s[2] != 0 || vn.i32s[1] < 1 {
            return Ok(false);
        }
    }
    let mut r1 = requests::Aggregates::default();
    r1.arg0 = n.cast_mut().cast();
    let has_agg = r1.execute()?.u64s[0] != 0;
    let mut r2 = requests::Windows::default();
    r2.arg0 = n.cast_mut().cast();
    let has_win = r2.execute()?.u64s[0] != 0;
    Ok(!has_agg && !has_win && !contain_subplans(n.cast())? && !contain_volatile(n.cast())?)
}
fn elem_var_cols_walk(n: *const sift_abi::PgNode, cols: &mut u64) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_VAR {
        if ni.i32s[0] == INDEX_VAR
            && ni.i32s[1] >= SIFT_AGG_ELEM_VATT
            && ni.i32s[1] < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS as i32
        {
            *cols |= 1u64 << ((ni.i32s[1] - SIFT_AGG_ELEM_VATT) as u32);
        }
        return Ok(());
    }
    let kids = node_children(n.cast())?;
    for i in 0..list_len(kids.cast())? {
        elem_var_cols_walk(list_nth(kids.cast(), i)?.cast(), cols)?;
    }
    Ok(())
}
fn two_elem_where_cols(elem_where: *const sift_abi::PgList) -> Result<(u64, u64, u64), SiftError> {
    let mut other_cols = 0u64;
    let mut notnull_cols = 0u64;
    let mut single_cols = 0u64;
    for i in 0..list_len(elem_where.cast())? {
        let q = list_nth(elem_where.cast(), i)?;
        let s = strip_relabel_const(q.cast())?;
        let sn = node_inspect(s.cast())?;
        if sn.tag == TAG_NULLTEST && sn.i32s[1] == 0 && sn.i32s[0] == IS_NOT_NULL {
            let arg = node_inspect(strip_relabel_const(sn.ptrs[0].cast())?.cast())?;
            if arg.tag == TAG_VAR
                && arg.i32s[0] == INDEX_VAR
                && arg.i32s[1] >= SIFT_AGG_ELEM_VATT
                && arg.i32s[1] < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS as i32
            {
                notnull_cols |= 1u64 << ((arg.i32s[1] - SIFT_AGG_ELEM_VATT) as u32);
                continue;
            }
        }
        if node_inspect(q)?.tag == TAG_LIST {
            let ints = list_nth(q.cast(), 1)?;
            for j in 0..(list_len(ints.cast())? / 2) {
                let c = list_nth_int(ints.cast(), 2 * j)?;
                if c >= 0 && (c as usize) < SIFT_AGG_XELEM_COLS {
                    other_cols |= 1u64 << (c as u32);
                }
            }
        } else {
            elem_var_cols_walk(q.cast(), &mut other_cols)?;
            let slot = elem_single_eq_slot_inner(s.cast())?;
            if slot >= 0 {
                single_cols |= 1u64 << (slot as u32);
            }
        }
    }
    Ok((other_cols, notnull_cols, other_cols & !single_cols))
}
fn two_inner_raises(inner: &CSiftAggSpec, skip_derive_mask: u32) -> Result<bool, SiftError> {
    unsafe {
        if elem_where_may_raise((*inner.ext).elem_where.cast())? {
            return Ok(true);
        }
        for k in 0..inner.nderive as usize {
            if inner.derive[k].kind != SVD_PG_EXPR || ((skip_derive_mask >> k) & 1) != 0 {
                continue;
            }
            let mut it = CSiftAggPgItem {
                expr: ptr::null_mut(),
                restype: 0,
                nin: 0,
                col: [CSiftAggCol::default(); SIFT_AGG_MAX_COLS],
            };
            pgexpr_item(inner, &inner.derive[k], &mut it)?;
            if !cells_pgexpr_ok_inner(it.expr.cast())? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub fn resolve_sub_var(
    n: *const sift_abi::PgNode,
    sub_tlist: *const sift_abi::PgNode,
    inner_tlist: *const sift_abi::PgNode,
    inner: &CSiftAggSpec,
) -> Result<Option<(bool, c_int, c_int)>, SiftError> {
    let s = strip_relabel_const(n.cast())?;
    let v = node_inspect(s.cast())?;
    if v.tag != TAG_VAR || v.i32s[1] < 1 || v.i32s[0] == OUTER_VAR || v.i32s[0] == INNER_VAR {
        return Ok(None);
    }
    let sub_attno = v.i32s[1];
    let inner_attno = if !sub_tlist.is_null() {
        let te = get_tle_by_resno(sub_tlist.cast(), sub_attno)?;
        if te.is_null() {
            return Ok(None);
        }
        let sub =
            node_inspect(strip_relabel_const(node_inspect(te.cast())?.ptrs[0].cast())?.cast())?;
        if sub.tag != TAG_VAR || sub.i32s[1] < 1 {
            return Ok(None);
        }
        sub.i32s[1]
    } else {
        sub_attno
    };
    let te = get_tle_by_resno(inner_tlist.cast(), inner_attno)?;
    if te.is_null() {
        return Ok(None);
    }
    let inner_var =
        node_inspect(strip_relabel_const(node_inspect(te.cast())?.ptrs[0].cast())?.cast())?;
    if inner_var.tag != TAG_VAR || inner_var.i32s[0] != INDEX_VAR || inner_var.i32s[1] < 1 {
        return Ok(None);
    }
    if inner_var.i32s[1] <= inner.nkeys {
        return Ok(Some((true, inner_var.i32s[1] - 1, sub_attno)));
    }
    if inner_var.i32s[1] <= inner.nkeys + inner.naggs {
        return Ok(Some((
            false,
            inner_var.i32s[1] - 1 - inner.nkeys,
            sub_attno,
        )));
    }
    Ok(None)
}
fn two_const_double(n: *const sift_abi::PgNode) -> Result<Option<f64>, SiftError> {
    let mut r = requests::PlanOutput::default();
    r.i32s[0] = 3;
    r.arg0 = n.cast_mut();
    let out = r.execute()?;
    if out.u64s[0] != 0 {
        Ok(Some(out.f64s[0]))
    } else {
        Ok(None)
    }
}
fn two_bin_op_of(opno: u32, swapped: bool) -> Result<Option<u8>, SiftError> {
    let mut r = requests::OperatorInfo::default();
    r.u32s[0] = opno;
    let name = r.execute(8)?.arg0.cast();
    let mut op_out = 0u8;
    if unsafe { sift_rs_two_bin_op_of(name, swapped, &mut op_out) } {
        Ok(Some(op_out))
    } else {
        Ok(None)
    }
}
struct TwoBinAtomArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    n: *const sift_abi::PgNode,
    sub_tlist: *const sift_abi::PgList,
    inner_tlist: *const sift_abi::PgList,
    inner: &'a0 CSiftAggSpec,
    inner_agg_io: &'a1 mut c_int,
    map_only: &'a2 mut bool,
    op_out: &'a3 mut u8,
    val_out: &'a4 mut f64,
}
unsafe fn two_bin_atom(
    TwoBinAtomArgs {
        n,
        sub_tlist,
        inner_tlist,
        inner,
        inner_agg_io,
        map_only,
        op_out,
        val_out,
    }: TwoBinAtomArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    let s = strip_relabel_const(n.cast())?;
    if s.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(s.cast())?;
    let var_node = if ni.tag == TAG_NULLTEST {
        if ni.i32s[1] != 0 {
            return Ok(false);
        }
        *op_out = if ni.i32s[0] == IS_NULL {
            STWO_PRED_IS_NULL
        } else {
            STWO_PRED_NOT_NULL
        };
        *val_out = 0.0;
        unwrap_num_cast(ni.ptrs[0].cast())?
    } else if ni.tag == TAG_OPEXPR {
        if list_len(ni.ptrs[0].cast())? != 2 {
            return Ok(false);
        }
        let a0 = list_nth(ni.ptrs[0].cast(), 0)?;
        let a1 = list_nth(ni.ptrs[0].cast(), 1)?;
        let (vn, swapped) = if let Some(d) = two_const_double(a1)? {
            *val_out = d;
            (unwrap_num_cast(a0.cast())?, false)
        } else if let Some(d) = two_const_double(a0)? {
            *val_out = d;
            (unwrap_num_cast(a1.cast())?, true)
        } else {
            return Ok(false);
        };
        let Some(bop) = two_bin_op_of(ni.u32s[0], swapped)? else {
            return Ok(false);
        };
        *op_out = bop;
        vn
    } else {
        return Ok(false);
    };
    let Some((is_key, idx, _)) =
        resolve_sub_var(var_node.cast(), sub_tlist.cast(), inner_tlist.cast(), inner)?
    else {
        return Ok(false);
    };
    if is_key {
        return Ok(false);
    }
    let ia = unsafe { &*inner.agg.add(idx as usize) };
    if ia.fclause != 0
        || ia.nxcols != 0
        || ia.arg.derive != 0
        || ia.arg.src != SAGG_SRC_ELEM
        || !matches!(ia.kind, SAGG_AVG | SAGG_SUM | SAGG_MIN | SAGG_MAX)
        || (*inner_agg_io >= 0 && *inner_agg_io != idx)
    {
        return Ok(false);
    }
    *inner_agg_io = idx;
    if ia.kind != SAGG_AVG {
        *map_only = true;
    }
    Ok(true)
}
pub unsafe fn two_bin_pred(
    pred: *const sift_abi::PgNode,
    sub_tlist: *const sift_abi::PgList,
    inner_tlist: *const sift_abi::PgList,
    inner: &CSiftAggSpec,
    inner_agg_out: Option<&mut c_int>,
    map_only: &mut bool,
    bp: &mut CSiftTwoBinPred,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ia_idx = -1;
        *bp = CSiftTwoBinPred::default();
        *map_only = false;
        let s = strip_relabel_const(pred.cast())?;
        let sn = node_inspect(s.cast())?;
        if sn.tag == TAG_BOOLEXPR {
            let alen = list_len(sn.ptrs[0].cast())?;
            if (sn.i32s[0] != AND_EXPR && sn.i32s[0] != OR_EXPR)
                || alen < 1
                || alen as usize > SIFT_TWO_BIN_MAX_CLAUSES
            {
                return Ok(false);
            }
            bp.is_or = sn.i32s[0] == OR_EXPR;
            for i in 0..alen {
                let idx = bp.nclauses as usize;
                if !two_bin_atom(TwoBinAtomArgs {
                    n: list_nth(sn.ptrs[0].cast(), i)?.cast(),
                    sub_tlist,
                    inner_tlist,
                    inner,
                    inner_agg_io: &mut ia_idx,
                    map_only,
                    op_out: &mut bp.op[idx],
                    val_out: &mut bp.val[idx],
                })? {
                    return Ok(false);
                }
                bp.nclauses += 1;
            }
        } else {
            if !two_bin_atom(TwoBinAtomArgs {
                n: s.cast_const().cast(),
                sub_tlist,
                inner_tlist,
                inner,
                inner_agg_io: &mut ia_idx,
                map_only,
                op_out: &mut bp.op[0],
                val_out: &mut bp.val[0],
            })? {
                return Ok(false);
            }
            bp.nclauses = 1;
        }
        if ia_idx < 0 {
            return Ok(false);
        }
        bp.ecol = (*inner.agg.add(ia_idx as usize)).arg.slot;
        if let Some(o) = inner_agg_out {
            *o = ia_idx;
        }
        Ok(true)
    }
}
fn set_ext_month(
    ext: Option<&mut CSiftTwoExtPlan>,
    shifted: bool,
    unit: u32,
    col: CSiftAggCol,
    rcol: c_int,
    iv_pay: c_int,
    iv: CPgInterval,
) {
    if let Some(e) = ext {
        e.has_month = true;
        e.month_shifted = shifted;
        e.month_unit = unit;
        e.month_date_col = col;
        e.month_date_rcol = rcol;
        e.month_iv_pay = iv_pay;
        e.month_const_iv = iv;
    }
}
pub fn month_key_ok(spec: *const CSiftAggSpec, key_idx: c_int) -> Result<bool, SiftError> {
    let mut r = requests::PlanOutput::default();
    r.i32s[0] = 1;
    r.i32s[1] = key_idx;
    r.arg0 = spec.cast_mut().cast();
    Ok(r.execute()?.u64s[0] != 0)
}
pub unsafe fn two_inner_ok(
    inner_ptr: *const CSiftAggSpec,
    unused_left_dim: c_int,
    allow_vqual: bool,
    allow_month: bool,
    allow_ext: bool,
    elem_dims: &mut u64,
    ext_ptr: *mut CSiftTwoExtPlan,
) -> Result<bool, SiftError> {
    unsafe {
        let inner = &*inner_ptr;
        let x_ptr = inner.ext;
        if !sift_rs_two_inner_header_ok(inner_ptr, allow_vqual, allow_month, allow_ext) {
            return Ok(false);
        }
        if x_ptr.is_null() {
            return Ok(false);
        }
        let x = &*x_ptr;
        let mut lookup_dims = 0u32;
        let mut key_lookup_dims = 0u32;
        let mut dead_left_dim = -1;
        let mut mapped_rcol = -1;
        let dims_ok = if !allow_ext {
            sift_agg_cells_filter_dims(x_ptr)
        } else {
            filter_dims_ok_inner(
                &*inner_ptr,
                unused_left_dim,
                ext_ptr,
                &mut lookup_dims,
                &mut dead_left_dim,
                &mut mapped_rcol,
            )?
        };
        if !x.unnest
            || x.elem.group_leaf < 0
            || !dims_ok
            || (!allow_ext && (x.nrcol != 0 || !x.jexpr.is_null()))
            || (x.jexpr.is_null() && x.nrcol != 0 && dead_left_dim < 0)
            || (!x.kexpr.is_null() && dead_left_dim < 0)
            || x.ntests != 0
            || x.series.lo > 0
            || x.late_joined
            || (!allow_ext && !x.resid.is_null())
            || x.elem.left
            || x.elem.semi
            || elem_null_cast_raises_inner(&x.elem, 1)?
            || !sift_rs_two_elem_cols_ok(x_ptr)
        {
            return Ok(false);
        }
        let rdim = sift_agg_cells_range_dim(x_ptr);
        if !inner.vqual.is_null() && !cells_vqual_ok_inner(&*inner_ptr, rdim)? {
            return Ok(false);
        }
        *elem_dims = 0;
        let mut nmonth = 0;
        let mut raw_elem_keys = 0u64;
        let mut shifted_derive_mask = 0u32;
        let mut ext_derive_mask = 0u32;
        let mut jexpr_keys: *mut sift_abi::PgNode = ptr::null_mut();
        let mut covered_jexprs: *mut sift_abi::PgNode = ptr::null_mut();
        for i in 0..inner.nkeys {
            let k = &*inner.key.add(i as usize);
            if k.derive != 0 {
                if !allow_ext || k.derive > inner.nderive || k.derive > 32 {
                    return Ok(false);
                }
                let mut munit = SIFT_MUNIT_MONTH;
                let mut date_col = CSiftAggCol::default();
                let mut iv_pay = -1;
                let mut const_iv = CPgInterval {
                    time: 0,
                    day: 0,
                    month: 0,
                };
                if allow_month
                    && nmonth == 0
                    && month_expr_derive_inner(
                        inner_ptr,
                        k.derive - 1,
                        rdim,
                        &mut munit,
                        &mut date_col,
                        &mut iv_pay,
                        &mut const_iv,
                    )?
                    && (iv_pay >= 0 || sift_agg_shift_interval_ok(&const_iv))
                {
                    shifted_derive_mask |= 1u32 << ((k.derive - 1) as u32);
                    nmonth += 1;
                    set_ext_month(
                        ext_ptr.as_mut(),
                        true,
                        munit,
                        date_col,
                        -1,
                        iv_pay,
                        const_iv,
                    );
                    continue;
                }
                if cells_derive_inputs_ok_inner(
                    inner_ptr,
                    k.derive - 1,
                    lookup_dims,
                    &mut key_lookup_dims,
                )? {
                    ext_derive_mask |= 1u32 << ((k.derive - 1) as u32);
                    continue;
                }
                return Ok(false);
            }
            if allow_ext && k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM {
                if k.slot < 0 || k.slot >= list_len(x.jexpr.cast())? {
                    return Ok(false);
                }
                let mut date_rcol = -1;
                let mut iv_pay = -1;
                let mut munit = SIFT_MUNIT_MONTH;
                let mut const_iv = CPgInterval {
                    time: 0,
                    day: 0,
                    month: 0,
                };
                if allow_month
                    && nmonth == 0
                    && k.scale == 0
                    && k.typid == DATEOID
                    && month_expr_jexpr_inner(MonthExprJexprInnerArgs {
                        spec_ptr: inner_ptr,
                        jexpr_idx: k.slot,
                        rdim,
                        check_iv_bound: false,
                        unit_out: &mut munit,
                        date_rcol_out: &mut date_rcol,
                        iv_pay_out: &mut iv_pay,
                        const_iv_out: &mut const_iv,
                    })?
                {
                    covered_jexprs = bms_add_member(covered_jexprs.cast(), k.slot)?.cast();
                    nmonth += 1;
                    set_ext_month(
                        ext_ptr.as_mut(),
                        true,
                        munit,
                        x.rcol[date_rcol as usize],
                        date_rcol,
                        iv_pay,
                        const_iv,
                    );
                    continue;
                }
                let je = list_nth(x.jexpr.cast(), k.slot)?;
                let mut elem_slot = -1;
                if !ext_ptr.is_null()
                    && dead_left_dim >= 0
                    && mapped_rcol >= 0
                    && dead_jexpr_elem_inner(&*x_ptr, mapped_rcol, je.cast(), &mut elem_slot)?
                {
                    if agg_key_generic(inner_ptr, k)? {
                        return Ok(false);
                    }
                    *elem_dims |= 1u64 << (elem_slot as u32);
                    *(*ext_ptr).jexpr_elem_slot.add(k.slot as usize) = elem_slot as i8;
                    covered_jexprs = bms_add_member(covered_jexprs.cast(), k.slot)?.cast();
                    continue;
                }
                if cells_jexpr_inputs_ok_inner(inner_ptr, je, lookup_dims, &mut key_lookup_dims)? {
                    jexpr_keys = bms_add_member(jexpr_keys.cast(), k.slot)?.cast();
                    covered_jexprs = bms_add_member(covered_jexprs.cast(), k.slot)?.cast();
                    continue;
                }
                return Ok(false);
            }
            if k.src == SAGG_SRC_ELEM {
                if allow_ext && agg_key_generic(inner_ptr, k)? {
                    return Ok(false);
                }
                *elem_dims |= 1u64 << (k.slot as u32);
                raw_elem_keys |= 1u64 << (k.slot as u32);
            } else if rdim >= 0
                && k.src == SAGG_SRC_DIM
                && k.dim == rdim
                && k.scale == 0
                && agg_type_native(k.typid)?
                && !agg_key_generic(inner_ptr, k)?
            {
                continue;
            } else if allow_ext
                && k.src == SAGG_SRC_DIM
                && ((lookup_dims >> (k.dim as u32)) & 1) != 0
                && key_bin_idx(inner, i).is_none()
                && ((k.scale == 0 && agg_type_native(k.typid)? && !agg_key_generic(inner_ptr, k)?)
                    || (k.scale == SIFT_AGG_SCALE_DATUM && !agg_type_native(k.typid)?))
            {
                key_lookup_dims |= 1u32 << (k.dim as u32);
            } else if k.src == SAGG_SRC_ATTR
                && k.scale == 0
                && (k.jleaf == 0 || (allow_ext && agg_class_of_oid(k.typid) == SAGG_C_TEXT))
                && !k.jtype
                && !k.jsonb_cast
                && k.jmember == 0
                && !k.jint
                && !agg_key_generic(inner_ptr, k)?
            {
                if key_bin_idx(inner, i).is_some() {
                    nmonth += 1;
                    if !allow_month || !month_key_ok(inner_ptr, i)? || nmonth > 1 {
                        return Ok(false);
                    }
                    set_ext_month(
                        ext_ptr.as_mut(),
                        false,
                        SIFT_MUNIT_MONTH,
                        *k,
                        -1,
                        -1,
                        CPgInterval {
                            time: 0,
                            day: 0,
                            month: 0,
                        },
                    );
                } else if allow_ext && !agg_type_native(k.typid)? {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }
        }
        for d in 0..inner.nderive as u32 {
            if (((shifted_derive_mask | ext_derive_mask) >> d) & 1) == 0 {
                return Ok(false);
            }
        }
        let jlen = list_len(x.jexpr.cast())?;
        for j in 0..inner.naggs as usize {
            if bms_num_members(covered_jexprs.cast())? >= jlen {
                break;
            }
            let a = &*inner.agg.add(j);
            let c = &a.arg;
            if a.kind == SAGG_COUNT
                && a.fclause == 0
                && a.nxcols == 0
                && c.derive == 0
                && c.src == SAGG_SRC_DIM
                && c.dim == SIFT_AGG_JOINED_DIM
                && !bms_is_member(c.slot, covered_jexprs.cast())?
            {
                let e = list_nth(x.jexpr.cast(), c.slot)?;
                if safety_flag(2, e, ptr::null(), 0)? && !agg_node_may_raise(e.cast())? {
                    covered_jexprs = bms_add_member(covered_jexprs.cast(), c.slot)?.cast();
                }
            }
        }
        if jlen != bms_num_members(covered_jexprs.cast())? {
            return Ok(false);
        }
        bms_free(covered_jexprs.cast())?;
        let raises = if !allow_ext {
            cells_may_raise_inner(inner_ptr)?
        } else {
            two_inner_raises(inner, shifted_derive_mask | ext_derive_mask)?
        };
        if raises || (!allow_ext && *elem_dims == 0) {
            return Ok(false);
        }
        if allow_ext && !ext_ptr.is_null() {
            let ext = &mut *ext_ptr;
            let (other_cols, mut nn_cols, multi_cols) = two_elem_where_cols(x.elem_where.cast())?;
            ext.dead_lookup.raw_elem_cols |= raw_elem_keys | other_cols | nn_cols;
            nn_cols &= !(*elem_dims | other_cols);
            if nn_cols.count_ones() > 1
                || (nn_cols != 0 && x.elem.col_leaf[nn_cols.trailing_zeros() as usize] < 0)
            {
                return Ok(false);
            }
            ext.elem_where_cols = other_cols;
            ext.elem_where_multi_cols = multi_cols;
            ext.elem_notnull_cols = nn_cols;
            ext.lookup_dims = lookup_dims;
            classify_mapping_dim_inner(ext, key_lookup_dims);
            ext.mapped_raw_leaf = if mapped_rcol >= 0 {
                x.rcol[mapped_rcol as usize].jleaf - 1
            } else {
                -1
            };
            ext.jexpr_keys = jexpr_keys.cast();
            ext.derive_mask = ext_derive_mask;
        }
        Ok(!allow_month || inner.nbins == 0 || nmonth == 1)
    }
}
pub unsafe fn two_filter_eq_ok(
    inner: &CSiftAggSpec,
    fclause: c_int,
    ecol_out: &mut c_int,
) -> Result<bool, SiftError> {
    if fclause < 1 || fclause > inner.nfilters {
        return Ok(false);
    }
    unsafe {
        let mut cl = core::mem::MaybeUninit::<CSiftClause>::zeroed().assume_init();
        let cx = mcxt_current()?;
        let quals = list_nth(inner.filter.cast(), fclause - 1)?;
        if !clause_bind(cx, quals.cast(), inner, &mut cl)? {
            return Ok(false);
        }
        if cl.npred != 1
            || cl.pred[0].op != SPO_EQ
            || (cl.pred[0].kind != SPK_STR && cl.pred[0].kind != SPK_INT)
        {
            return Ok(false);
        }
        let fc = &inner.fcol[cl.pred[0].vec as usize];
        if fc.derive != 0
            || fc.src != SAGG_SRC_ELEM
            || fc.slot < 0
            || fc.slot >= SIFT_AGG_XELEM_COLS as c_int
        {
            return Ok(false);
        }
        if cl.pred[0].kind == SPK_STR {
            if list_len(quals.cast())? != 1 {
                return Ok(false);
            }
            let qn = node_inspect(list_nth(quals.cast(), 0)?)?;
            if qn.tag != TAG_OPEXPR || !text_bytes_equal(qn.u32s[3])? {
                return Ok(false);
            }
        }
        *ecol_out = fc.slot;
        Ok(true)
    }
}
pub fn inner_id_col(
    sub_tlist: *const sift_abi::PgNode,
    inner_tlist: *const sift_abi::PgNode,
    inner: &CSiftAggSpec,
    id_attno: c_int,
) -> Result<Option<CSiftAggCol>, SiftError> {
    if id_attno < 1 {
        return Ok(None);
    }
    let dummy = crate::plan::unnest::host::make_var(1, id_attno, 0, -1, 0, 0)?;
    let Some((is_key, idx, _)) = resolve_sub_var(dummy, sub_tlist, inner_tlist, inner)? else {
        return Ok(None);
    };
    if !is_key {
        return Ok(None);
    }
    Ok(Some(unsafe { *inner.key.add(idx as usize) }))
}
pub fn case_count_pred(
    expr: *const sift_abi::PgNode,
    is_sum: bool,
) -> Result<Option<(*const sift_abi::PgNode, *const sift_abi::PgNode)>, SiftError> {
    let mut r = requests::PlanOutput::default();
    r.i32s[0] = 0;
    r.i32s[1] = i32::from(is_sum);
    r.arg0 = expr.cast_mut().cast();
    let out = r.execute()?;
    if out.arg0.is_null() {
        Ok(None)
    } else {
        Ok(Some((out.arg0, out.arg1)))
    }
}
