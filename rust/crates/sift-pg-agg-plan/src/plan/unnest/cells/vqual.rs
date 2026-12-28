use crate::hooks::{
    SiftRsUnCellsClassifyKeyArgs, sift_agg_cells_agg_ok, sift_agg_cells_filter_dims,
    sift_agg_cells_range_dim, sift_rs_un_cells_classify_key, sift_rs_un_cells_spec_header_ok,
    sift_rs_un_cells_vqual_oid_ok, sift_rs_un_ext_elem_slots,
};
use crate::plan::abi::unnest::{
    AND_EXPR, CSiftAggPgItem, NOT_EXPR, OR_EXPR, PARAM_EXEC, SAGG_SRC_ELEM, SIFT_AGG_BQ_RELID,
    SIFT_AGG_JPRES_VATT, SIFT_AGG_MAX_COLS, SIFT_DATEBIN_MONTH_DAY_MAX, SIFT_DATEBIN_MONTH_DAY_MIN,
    SVD_PG_EXPR, key_bin_idx, vatt_is_presence,
};
use crate::plan::common::pg_call_ret;
use crate::plan::unnest::cells::{
    attr_key_ok, cells_pgexpr_ok_inner, col_dims, derive_dims, derive_f2_ok, filter_cols,
    filter_dims_f2, rcol_expr_f2_ok,
};
use crate::plan::unnest::elements::elem_null_cast_raises_inner;
use crate::plan::unnest::host::UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR;
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_PARAM as TAG_PARAM;
use crate::plan::unnest::host::UNNEST_TAG_SAOP as TAG_SAOP;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    agg_key_generic, agg_type_native, contain_subplans, contain_volatile, expr_type, get_base_type,
    get_commutator, get_element_type, get_negator, list_len, list_nth, node_inspect,
    strip_relabel_const,
};
use crate::plan::unnest::host_plan::{agg_node_may_raise, elem_where_may_raise, pgexpr_item};
use crate::plan::unnest::month_shift::{
    MonthExprJexprInnerArgs, month_expr_derive_inner, month_expr_jexpr_inner,
    month_invariant_derive_inner,
};
use crate::plan::unnest::test_eval::elem_eval_cols_inner;
use core::ffi::c_int;
use core::ptr;
use sift_abi::handles::SiftAggElemEval;
use sift_abi::pg::{
    BOOLOID, BTEQUAL_STRATEGY_NUMBER, BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID,
    TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;
fn vqual_atom_ok(
    atom: *const sift_abi::PgNode,
    attno: &mut i32,
    vartype: &mut u32,
) -> Result<bool, SiftError> {
    let an = node_inspect(atom.cast())?;
    if an.tag != TAG_OPEXPR || list_len(an.ptrs[0].cast())? != 2 {
        return Ok(false);
    }
    let lhs = list_nth(an.ptrs[0].cast(), 0)?;
    let rhs = list_nth(an.ptrs[0].cast(), 1)?;
    let mut opno = an.u32s[0];
    let mut vn_ptr = strip_relabel_const(lhs.cast())?;
    let mut kn_ptr = rhs;
    if node_inspect(vn_ptr.cast())?.tag != TAG_VAR {
        vn_ptr = strip_relabel_const(rhs.cast())?;
        kn_ptr = lhs;
        opno = get_commutator(opno)?;
    }
    let v = node_inspect(vn_ptr.cast())?;
    let c = node_inspect(kn_ptr)?;
    if v.tag != TAG_VAR
        || opno == 0
        || c.tag != TAG_CONST
        || v.i32s[0] != SIFT_AGG_BQ_RELID
        || v.i32s[2] != 0
        || v.i32s[1] <= 0
        || c.i32s[2] != 0
        || c.u32s[0] != v.u32s[0]
    {
        return Ok(false);
    }
    if v.u32s[0] == DATEOID {
        let d = c.u64s[0] as i32;
        if d == i32::MIN
            || d == i32::MAX
            || !(SIFT_DATEBIN_MONTH_DAY_MIN..=SIFT_DATEBIN_MONTH_DAY_MAX).contains(&d)
        {
            return Ok(false);
        }
    } else if v.u32s[0] == TIMESTAMPOID || v.u32s[0] == TIMESTAMPTZOID {
        let ts = c.u64s[0] as i64;
        if ts == i64::MIN || ts == i64::MAX {
            return Ok(false);
        }
    } else {
        return Ok(false);
    }
    if *attno == 0 {
        *attno = v.i32s[1];
        *vartype = v.u32s[0];
    } else if *attno != v.i32s[1] || *vartype != v.u32s[0] {
        return Ok(false);
    }
    let mut fr = requests::BtreeClass::default();
    fr.u32s[0] = v.u32s[0];
    let family = fr.execute()?.u64s[0] as u32;
    let mut sr = requests::OperatorStrategy::default();
    sr.u32s[0] = opno;
    sr.u32s[1] = family;
    let strat = sr.execute()?.u64s[0] as i32;
    Ok((BTLESS_STRATEGY_NUMBER..=BTGREATER_STRATEGY_NUMBER).contains(&strat))
}
pub fn vqual_absent_leaf_inner(clause: *const sift_abi::PgNode) -> Result<c_int, SiftError> {
    let cn = node_inspect(clause.cast())?;
    if cn.tag != TAG_BOOLEXPR || cn.i32s[0] != NOT_EXPR || list_len(cn.ptrs[0].cast())? == 0 {
        return Ok(-1);
    }
    let vn = node_inspect(list_nth(cn.ptrs[0].cast(), 0)?)?;
    if vn.tag == TAG_VAR
        && vn.i32s[0] == SIFT_AGG_BQ_RELID
        && vn.i32s[2] == 0
        && vatt_is_presence(vn.i32s[1])
    {
        Ok(vn.i32s[1] - SIFT_AGG_JPRES_VATT)
    } else {
        Ok(-1)
    }
}
pub unsafe extern "C" fn sift_agg_cells_vqual_absent_leaf(
    clause: *const sift_abi::PgNode,
) -> c_int {
    pg_call_ret(-1, || vqual_absent_leaf_inner(clause))
}
fn vqual_array_var_ok(
    v_node: &crate::plan::unnest::host::SiftUnPgNode,
    arr_type: u32,
    eq_opno: u32,
) -> Result<bool, SiftError> {
    if v_node.tag != TAG_VAR
        || v_node.i32s[0] != SIFT_AGG_BQ_RELID
        || v_node.i32s[2] != 0
        || v_node.i32s[1] <= 0
        || eq_opno == 0
        || !sift_rs_un_cells_vqual_oid_ok(v_node.u32s[0], get_element_type(arr_type)?)
    {
        return Ok(false);
    }
    let mut fr = requests::TypeCache::default();
    fr.u32s[0] = v_node.u32s[0];
    let family = fr.execute(16)?.u64s[0] as u32;
    if family == 0 {
        return Ok(false);
    }
    let mut sr = requests::OperatorStrategy::default();
    sr.u32s[0] = eq_opno;
    sr.u32s[1] = family;
    Ok(sr.execute()?.u64s[0] as i32 == BTEQUAL_STRATEGY_NUMBER)
}
fn vqual_param_array_ok(clause: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let cn = node_inspect(clause.cast())?;
    if cn.tag != TAG_SAOP
        || cn.i32s[0] == 0
        || list_len(cn.ptrs[0].cast())? != 2
        || contain_volatile(clause.cast())?
        || contain_subplans(clause.cast())?
        || agg_node_may_raise(clause.cast())?
    {
        return Ok(false);
    }
    let lhs = node_inspect(strip_relabel_const(list_nth(cn.ptrs[0].cast(), 0)?.cast())?.cast())?;
    let rhs = node_inspect(strip_relabel_const(list_nth(cn.ptrs[0].cast(), 1)?.cast())?.cast())?;
    if lhs.tag != TAG_VAR || rhs.tag != TAG_PARAM || rhs.i32s[0] != PARAM_EXEC {
        return Ok(false);
    }
    vqual_array_var_ok(&lhs, rhs.u32s[0], cn.u32s[0])
}
fn vqual_excl_ok(clause: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let cn = node_inspect(clause.cast())?;
    if cn.tag != TAG_SAOP || cn.i32s[0] != 0 || list_len(cn.ptrs[0].cast())? != 2 {
        return Ok(false);
    }
    let lhs = node_inspect(strip_relabel_const(list_nth(cn.ptrs[0].cast(), 0)?.cast())?.cast())?;
    let c = node_inspect(list_nth(cn.ptrs[0].cast(), 1)?)?;
    if lhs.tag != TAG_VAR || c.tag != TAG_CONST || c.i32s[2] != 0 {
        return Ok(false);
    }
    if !vqual_array_var_ok(&lhs, c.u32s[0], get_negator(cn.u32s[0])?)? {
        return Ok(false);
    }
    let mut ar = requests::Array::default();
    ar.i32s[0] = 0;
    ar.u64s[0] = c.u64s[0];
    let ainfo = ar.execute()?;
    let lim = requests::WorkLimit::default().execute()?.u64s[0] as i64;
    Ok(i64::from(ainfo.i32s[1]) <= lim && ainfo.i32s[2] == 0)
}
pub unsafe fn cells_vqual_ok_inner(spec: &CSiftAggSpec, rdim: c_int) -> Result<bool, SiftError> {
    unsafe {
        let vlen = list_len(spec.vqual.cast())?;
        if spec.vqual_prune_n != vlen {
            return Ok(false);
        }
        if spec.vqual.is_null() {
            return Ok(true);
        }
        let (mut attno, mut vartype, mut ok) = (0i32, 0u32, true);
        for i in 0..vlen {
            let clause = list_nth(spec.vqual.cast(), i)?;
            if spec.naggs == 0 && vqual_absent_leaf_inner(clause.cast())? >= 0 {
                continue;
            }
            if !spec.is_table && vqual_param_array_ok(clause.cast())? {
                continue;
            }
            if !contain_volatile(clause)?
                && !contain_subplans(clause.cast())?
                && !agg_node_may_raise(clause.cast())?
                && vqual_excl_ok(clause.cast())?
            {
                continue;
            }
            let mut dvr = requests::PlanOutput::default();
            dvr.i32s[0] = 2;
            dvr.arg0 = clause;
            if !dvr.execute()?.arg0.is_null() {
                continue;
            }
            let cn = node_inspect(clause)?;
            ok = !contain_volatile(clause)?
                && !contain_subplans(clause.cast())?
                && !agg_node_may_raise(clause.cast())?
                && cn.tag == TAG_BOOLEXPR
                && cn.i32s[0] == OR_EXPR
                && !cn.ptrs[0].is_null();
            if ok {
                for ai in 0..list_len(cn.ptrs[0].cast())? {
                    if !ok {
                        break;
                    }
                    let arm = list_nth(cn.ptrs[0].cast(), ai)?;
                    let an = node_inspect(arm)?;
                    if an.tag == TAG_BOOLEXPR && an.i32s[0] == AND_EXPR {
                        ok = !an.ptrs[0].is_null();
                        for ci in 0..list_len(an.ptrs[0].cast())? {
                            if !ok {
                                break;
                            }
                            ok = vqual_atom_ok(
                                list_nth(an.ptrs[0].cast(), ci)?.cast(),
                                &mut attno,
                                &mut vartype,
                            )?;
                        }
                    } else {
                        ok = vqual_atom_ok(arm.cast(), &mut attno, &mut vartype)?;
                    }
                }
            }
            if !ok {
                break;
            }
        }
        Ok(ok && (attno == 0 || rdim < 0 || vartype == (*spec.ext).dim[rdim as usize].ftype[0]))
    }
}
pub unsafe fn sift_agg_cells_vqual_ok(spec: *const CSiftAggSpec, rdim: c_int) -> bool {
    pg_call_ret(false, || unsafe { cells_vqual_ok_inner(&*spec, rdim) })
}
unsafe fn spec_ok(
    spec_ptr: *const CSiftAggSpec,
    allow_vqual: bool,
    allow_month: bool,
    ldim_out: &mut c_int,
    kdim_out: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let spec = &*spec_ptr;
        let x = spec.ext;
        *ldim_out = -1;
        *kdim_out = -1;
        if x.is_null() {
            return Ok(false);
        }
        let dims_ok = if allow_month {
            filter_dims_f2(x, ldim_out, kdim_out)?
        } else {
            sift_agg_cells_filter_dims(x)
        };
        if !dims_ok {
            return Ok(false);
        }
        if !sift_rs_un_cells_spec_header_ok(
            spec_ptr,
            allow_vqual,
            allow_month,
            *kdim_out,
            list_len((*x).jexpr.cast())?,
            list_len((*x).resid.cast())?,
            elem_null_cast_raises_inner(&(*x).elem, 1)?,
        ) {
            return Ok(false);
        }
        if !spec.vqual.is_null() && !cells_vqual_ok_inner(&*spec_ptr, sift_agg_cells_range_dim(x))?
        {
            return Ok(false);
        }
        for j in 0..spec.naggs as usize {
            if !sift_agg_cells_agg_ok(spec_ptr, spec.agg.add(j), allow_month) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub unsafe fn cells_may_raise_inner(spec_ptr: *const CSiftAggSpec) -> Result<bool, SiftError> {
    unsafe {
        let spec = &*spec_ptr;
        let rdim = if !spec.ext.is_null() {
            sift_agg_cells_range_dim(spec.ext)
        } else {
            -1
        };
        if !spec.ext.is_null() && elem_where_may_raise((*spec.ext).elem_where.cast())? {
            return Ok(true);
        }
        for k in 0..spec.nderive {
            if spec.derive[k as usize].kind != SVD_PG_EXPR {
                continue;
            }
            if month_expr_derive_inner(
                spec_ptr,
                k,
                rdim,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )? || month_invariant_derive_inner(spec_ptr, k)?
            {
                continue;
            }
            let mut it = CSiftAggPgItem {
                expr: ptr::null_mut(),
                restype: 0,
                nin: 0,
                col: [CSiftAggCol::default(); SIFT_AGG_MAX_COLS],
            };
            pgexpr_item(spec_ptr, &spec.derive[k as usize], &mut it)?;
            if !cells_pgexpr_ok_inner(it.expr.cast())? {
                return Ok(true);
            }
        }
        if !spec.ext.is_null() {
            let jexpr = (*spec.ext).jexpr;
            for i in 0..list_len(jexpr.cast())? {
                if month_expr_jexpr_inner(MonthExprJexprInnerArgs {
                    spec_ptr,
                    jexpr_idx: i,
                    rdim,
                    check_iv_bound: true,
                    unit_out: ptr::null_mut(),
                    date_rcol_out: ptr::null_mut(),
                    iv_pay_out: ptr::null_mut(),
                    const_iv_out: ptr::null_mut(),
                })? {
                    continue;
                }
                if !cells_pgexpr_ok_inner(list_nth(jexpr.cast(), i)?)? {
                    return Ok(true);
                }
            }
            let resid = (*spec.ext).resid;
            for i in 0..list_len(resid.cast())? {
                if !cells_pgexpr_ok_inner(list_nth(resid.cast(), i)?)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub unsafe fn sift_agg_cells_may_raise(spec: *const CSiftAggSpec) -> bool {
    pg_call_ret(true, || unsafe { cells_may_raise_inner(spec) })
}
pub unsafe fn sift_agg_elem_filter_only(
    spec_ptr: *const CSiftAggSpec,
    ee: *const sift_abi::handles::SiftAggElemEval,
) -> u64 {
    pg_call_ret(0, || unsafe {
        let spec = &*spec_ptr;
        let mut other = elem_eval_cols_inner(ee.cast())?;
        let mut only = 0u64;
        for i in 0..spec.nkeys as usize {
            let _ = col_dims(spec, &*spec.key.add(i), &mut other)?;
        }
        for k in 0..spec.nderive as usize {
            let _ = derive_dims(spec, k, &mut other)?;
        }
        other |= sift_rs_un_ext_elem_slots(spec.ext);
        let mut f = filter_cols(spec_ptr, false)?;
        while f != 0 {
            let idx = f.trailing_zeros() as usize;
            f &= f - 1;
            let c = &spec.fcol[idx];
            if c.derive > 0 {
                let _ = col_dims(spec, c, &mut other)?;
            } else if c.src == SAGG_SRC_ELEM {
                only |= 1u64 << (c.slot as u32);
            }
        }
        Ok(only & !other)
    })
}
pub unsafe fn elem_cells_ok_f2_inner(
    spec_ptr: *const CSiftAggSpec,
    ee: *const sift_abi::PgNode,
    dims: &mut u64,
    allow_vqual: bool,
    allow_month: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let spec = &*spec_ptr;
        let (mut ldim, mut kdim, mut has_month, mut ok) = (-1, -1, false, true);
        let mut jexpr_ok = [false; SIFT_AGG_MAX_KEYS];
        let mut derive_ok = [false; SIFT_AGG_MAX_DERIVE];
        *dims = elem_eval_cols_inner(ee.cast())?;
        if !spec_ok(spec_ptr, allow_vqual, allow_month, &mut ldim, &mut kdim)?
            || cells_may_raise_inner(spec_ptr)?
        {
            ok = false;
        }
        let rdim = if ok {
            sift_agg_cells_range_dim(spec.ext)
        } else {
            -1
        };
        if ok && kdim >= 0 {
            *dims |= 1u64;
        }
        for i in 0..spec.nkeys {
            if !ok {
                break;
            }
            let k = &*spec.key.add(i as usize);
            let act = sift_rs_un_cells_classify_key(SiftRsUnCellsClassifyKeyArgs {
                k,
                allow_month,
                rdim,
                ldim,
                kdim,
                is_native: agg_type_native(k.typid)?,
                is_generic: agg_key_generic(spec_ptr, k)?,
                has_bin: key_bin_idx(spec, i).is_some(),
                attr_key_ok: attr_key_ok(k)?,
            });
            if act == 0 {
                continue;
            }
            if act == 1 {
                let jlen = list_len((*spec.ext).jexpr.cast())?;
                if k.slot < 0 || k.slot >= jlen {
                    ok = false;
                } else if month_expr_jexpr_inner(MonthExprJexprInnerArgs {
                    spec_ptr,
                    jexpr_idx: k.slot,
                    rdim,
                    check_iv_bound: true,
                    unit_out: ptr::null_mut(),
                    date_rcol_out: ptr::null_mut(),
                    iv_pay_out: ptr::null_mut(),
                    const_iv_out: ptr::null_mut(),
                })? {
                    ok = !has_month;
                    has_month = true;
                    jexpr_ok[k.slot as usize] = true;
                } else if rcol_expr_f2_ok(
                    spec_ptr,
                    list_nth((*spec.ext).jexpr.cast(), k.slot)?,
                    ldim,
                    kdim,
                    dims,
                    false,
                )? {
                    jexpr_ok[k.slot as usize] = true;
                } else {
                    ok = false;
                }
                continue;
            }
            if act == 2 {
                if month_expr_derive_inner(
                    spec_ptr,
                    k.derive - 1,
                    rdim,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )? {
                    ok = !has_month;
                    has_month = true;
                    derive_ok[(k.derive - 1) as usize] = true;
                    continue;
                }
                if derive_f2_ok(spec_ptr, k.derive - 1, ldim, kdim, dims)? {
                    derive_ok[(k.derive - 1) as usize] = true;
                    continue;
                }
            }
            if allow_month {
                let mut mr = requests::PlanOutput::default();
                mr.i32s[0] = 1;
                mr.i32s[1] = i;
                mr.arg0 = spec_ptr.cast_mut().cast();
                if mr.execute()?.u64s[0] != 0 {
                    ok = !has_month;
                    has_month = true;
                    continue;
                }
            }
            if !col_dims(spec, k, dims)? {
                ok = false;
            }
        }
        if ok && !spec.ext.is_null() {
            for j in 0..list_len((*spec.ext).jexpr.cast())? as usize {
                if !jexpr_ok[j] {
                    ok = false;
                    break;
                }
            }
        }
        if ok && allow_month && !spec.ext.is_null() {
            let resid = (*spec.ext).resid;
            for i in 0..list_len(resid.cast())? {
                let re = list_nth(resid.cast(), i)?;
                if get_base_type(expr_type(re)?)? != BOOLOID
                    || !rcol_expr_f2_ok(spec_ptr, re, ldim, kdim, dims, true)?
                {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let mut f = filter_cols(spec_ptr, allow_month)?;
            while ok && f != 0 {
                let idx = f.trailing_zeros() as usize;
                f &= f - 1;
                if !col_dims(spec, &spec.fcol[idx], dims)? {
                    ok = false;
                }
            }
        }
        for k in 0..spec.nderive as usize {
            if !ok {
                break;
            }
            if !derive_ok[k] && !derive_dims(spec, k, dims)? {
                ok = false;
            }
        }
        Ok(ok && (!allow_month || spec.nbins == 0 || has_month))
    }
}
pub unsafe extern "C" fn sift_agg_elem_cells_ok_f2(
    spec: *const CSiftAggSpec,
    ee: *const SiftAggElemEval,
    dims: *mut u64,
    allow_vqual: bool,
    allow_month: bool,
) -> bool {
    pg_call_ret(false, || unsafe {
        elem_cells_ok_f2_inner(spec, ee.cast(), &mut *dims, allow_vqual, allow_month)
    })
}
pub unsafe extern "C" fn sift_agg_elem_cells_ok(
    spec: *const CSiftAggSpec,
    ee: *const SiftAggElemEval,
    dims: *mut u64,
) -> bool {
    pg_call_ret(false, || unsafe {
        elem_cells_ok_f2_inner(spec, ee.cast(), &mut *dims, false, false)
    })
}
