use crate::plan::unnest::PlanResult;
use crate::plan::unnest::host::{
    TAG_ALTSUBPLAN, TAG_PARAM, TAG_SUBLINK, TAG_SUBPLAN, agg_type_native, cb_finish, contain_volatile, get_base_type,
    list_concat_copy, list_free, list_member_int, list_nth, list_ptrs, make_bool_const, mutator_recurse, node_children,
    node_inspect, pull_var_clause, requests,
};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
pub mod two;
pub mod two_bind;
pub mod two_dead;
pub mod two_map;
pub mod vqual;
use crate::hooks::{
    agg_class_of_oid, sift_rs_un_filter_dims_f2, sift_rs_un_filter_dist_only_notnull, sift_rs_un_raw_elem_cols,
};
use crate::pg::NodeOpt;
use crate::plan::abi::unnest::{
    PARAM_EXEC, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ELEM, SIFT_STAR_MAX_PAY, SPO_NOT_NULL, SVD_PG_EXPR,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SIFT_AGG_PGX_RELID;
pub use crate::plan::unnest::cells::vqual::{cells_may_raise_inner, cells_vqual_ok_inner};
use crate::plan::unnest::host_plan::{agg_node_may_raise, clause_bind, load_derive_pgexpr, pgexpr_item, pgexpr_vars};
use crate::plan::unnest::month_shift::month_invariant_derive_inner;
use crate::plan::unnest::test_eval::elem_eval_cols_inner;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_agg_exec::agg_tail::two_key_input_dim_ok;
use sift_agg_exec::unnest::plan::cells_attr_col_ok;
use sift_agg_exec::unnest::plan_exec::cells_f2_input_ok;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec, SIFT_AGG_XELEM_COLS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
pub unsafe fn sift_agg_raw_elem_cols(
    spec: &CSiftAggSpec,
    eev: Option<PgRef<'_, sift_abi::handles::SiftAggElemEval>>,
) -> u64 {
    pg_call_ret(0, || unsafe {
        let init = elem_eval_cols_inner(eev)?;
        Ok(sift_rs_un_raw_elem_cols(spec, init))
    })
}
pub unsafe fn col_dims(spec: &CSiftAggSpec, c: &CSiftAggCol, dims: &mut u64) -> PlanResult<bool> {
    if c.derive > 0 {
        return unsafe { derive_dims(spec, (c.derive - 1) as usize, dims) };
    }
    if c.src != SAGG_SRC_ELEM {
        return Ok(false);
    }
    *dims |= 1u64 << (c.slot as u32);
    Ok(true)
}
pub unsafe fn derive_dims(spec: &CSiftAggSpec, k: usize, dims: &mut u64) -> PlanResult<bool> {
    unsafe {
        let d = &spec.derive[k];
        if d.kind != SVD_PG_EXPR {
            for c in 0..d.ncond as usize {
                if !col_dims(spec, &d.cond[c], dims)? {
                    return Ok(false);
                }
            }
            return col_dims(spec, &d.src, dims);
        }
        let it = pgexpr_item(spec, d)?;
        for c in 0..it.nin as usize {
            if !col_dims(spec, &it.col[c], dims)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub unsafe fn dist_notnull_elem_inner(spec: &CSiftAggSpec, fclause: c_int) -> PlanResult<c_int> {
    if fclause <= 0 || fclause > spec.nfilters {
        return Ok(-1);
    }

    let Some(cl) = clause_bind(
        unsafe { PgListRef::from_raw(list_nth(PgRef::from_raw(spec.filter.cast()), fclause - 1)?.as_ptr().cast()) },
        spec,
    )?
    else {
        return Ok(-1);
    };
    if cl.npred != 1 || cl.pred[0].op != SPO_NOT_NULL {
        return Ok(-1);
    }
    let col = &spec.fcol[cl.pred[0].vec as usize];
    if col.src != SAGG_SRC_ELEM || col.derive > 0 || col.slot < 0 || col.slot >= SIFT_AGG_XELEM_COLS as c_int {
        return Ok(-1);
    }
    Ok(col.slot)
}
pub unsafe fn filter_cols(spec: &CSiftAggSpec, skip_dist_nn: bool) -> PlanResult<u64> {
    unsafe {
        let mut cols = 0u64;
        for (f, filt) in list_ptrs(spec.filter.cast()).take(spec.nfilters.max(0) as usize).enumerate() {
            let bound = clause_bind(PgListRef::from_raw(filt.cast()), spec)?;
            if skip_dist_nn && filter_dist_only_notnull(spec, f as c_int)? {
                continue;
            }
            let Some(cl) = bound else {
                return Err(SiftError::invariant(format!(
                    "the FILTER clause {} of the aggregate scan of relation {} is not compiled",
                    f, spec.relid
                )));
            };
            for p in 0..cl.npred as usize {
                cols |= 1u64 << (cl.pred[p].vec as u32);
            }
        }
        Ok(cols)
    }
}
pub fn filter_dims_f2(x: &CSiftAggExt, ldim_out: &mut c_int, kdim_out: &mut c_int) -> PlanResult<bool> {
    let mut fb = [0u32; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
    let mut kb = [0u32; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
    for d in 0..x.ndims as usize {
        for k in 0..(x.dim[d].nkeys as usize).min(SIFT_STAR_MAX_KEYS) {
            fb[d * SIFT_STAR_MAX_KEYS + k] = get_base_type(x.dim[d].ftype[k])?;
            kb[d * SIFT_STAR_MAX_KEYS + k] = get_base_type(x.dim[d].ktype[k])?;
        }
    }
    Ok(sift_rs_un_filter_dims_f2(x, &fb, &kb, ldim_out, kdim_out))
}
fn safe_subplan_walk(n: NodeOpt<'_>, own_params: NodeOpt<'_>, bad: &mut bool) -> PlanResult<bool> {
    if n.is_none() {
        return Ok(false);
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_ALTSUBPLAN || ni.tag == TAG_SUBLINK {
        *bad = true;
        return Ok(true);
    }
    if ni.tag == TAG_SUBPLAN {
        if ni.i32s[0] != crate::plan::abi::unnest::ANY_SUBLINK
            || ni.i32s[1] == 0
            || ni.ptrs[0].is_null()
            || !ni.ptrs[1].is_null()
            || !ni.ptrs[2].is_null()
            || !ni.ptrs[3].is_null()
            || agg_node_may_raise(crate::pg::planner_node(&ni.ptrs[0].cast()))?
        {
            *bad = true;
            return Ok(true);
        }
        let next_params = list_concat_copy(own_params, ni.child(4))?.as_ptr();
        let r = safe_subplan_walk(ni.child(0), unsafe { PgRef::from_raw(next_params) }, bad);
        let _ = list_free(unsafe { PgRef::from_raw(next_params.cast()) });
        r?;
        return Ok(*bad);
    }
    if ni.tag == TAG_PARAM {
        if ni.i32s[0] != crate::plan::abi::unnest::PARAM_EXTERN
            && !(ni.i32s[0] == PARAM_EXEC && list_member_int(own_params, ni.i32s[1])?)
        {
            *bad = true;
            return Ok(true);
        }
        return Ok(false);
    }
    let kids = node_children(n)?.as_ptr();
    for item in list_ptrs(kids.cast()) {
        if safe_subplan_walk(unsafe { PgRef::from_raw(item.cast()) }, own_params, bad)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn strip_subplans_node<'un>(n: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    if n.is_none() {
        return Ok(None);
    }
    if node_inspect(n)?.tag == TAG_SUBPLAN {
        return make_bool_const(true, false);
    }
    mutator_recurse(n.as_ptr().cast(), strip_subplans_cb, ptr::null_mut()).map(|p| unsafe { PgRef::from_raw(p) })
}
unsafe extern "C" fn strip_subplans_cb(
    n: *mut c_void,
    _ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cb_finish(
            || strip_subplans_node(PgRef::from_raw(n.cast())).map(|p| p.as_ptr().cast()),
            n.cast(),
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
pub fn cells_pgexpr_ok_inner(e: NodeOpt<'_>) -> PlanResult<bool> {
    if e.is_none() || contain_volatile(e)? {
        return Ok(false);
    }
    let mut er = requests::VectorExpr::default();
    er.i32s[0] = 7;
    er.arg0 = e.as_ptr();
    if er.execute()?.u64s[0] == 0 {
        return Ok(!agg_node_may_raise(crate::pg::planner_node(&e.as_ptr().cast()))?);
    }
    let mut bad = false;
    let _ = safe_subplan_walk(e, None, &mut bad)?;
    if bad {
        return Ok(false);
    }
    let stripped = strip_subplans_node(e)?.as_ptr();
    Ok(!agg_node_may_raise(crate::pg::planner_node(&stripped.cast()))?)
}
pub unsafe extern "C" fn sift_agg_cells_pgexpr_ok(e: *const PgNode) -> bool {
    pg_call_ret(false, || cells_pgexpr_ok_inner(unsafe { PgRef::from_raw(e.cast()) }))
}
pub unsafe fn cells_jexpr_inputs_ok_inner(
    spec: &CSiftAggSpec,
    je: NodeOpt<'_>,
    lookup_dims: u32,
    key_lookup_dims: &mut u32,
) -> PlanResult<bool> {
    unsafe {
        let x = spec.ext;
        if x.is_null() || !cells_pgexpr_ok_inner(je)? {
            return Ok(false);
        }
        let vars = pull_var_clause(je, PVC_RECURSE_PLACEHOLDERS)?;
        if vars.is_none() {
            return Ok(false);
        }
        let mut ok = true;
        for item in list_ptrs(vars.as_ptr().cast()) {
            let vn = node_inspect(PgRef::from_raw(item))?;
            if vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID || vn.i32s[2] != 0 || vn.i32s[1] < 1 || vn.i32s[1] > (*x).nrcol {
                ok = false;
                break;
            }
            let rc = &(*x).rcol[(vn.i32s[1] - 1) as usize];
            if !two_key_input(rc, lookup_dims, key_lookup_dims)? {
                ok = false;
                break;
            }
        }
        list_free(vars)?;
        Ok(ok)
    }
}
unsafe fn derive_pgexpr_inputs_ok(
    spec: &CSiftAggSpec,
    k: c_int,
    mut check: impl FnMut(&CSiftAggCol) -> PlanResult<bool>,
) -> PlanResult<bool> {
    unsafe {
        let Some(it) = load_derive_pgexpr(spec, k, false)? else { return Ok(false) };
        if it.nin == 0
            || (!month_invariant_derive_inner(spec, k)? && !cells_pgexpr_ok_inner(PgRef::from_raw(it.expr.cast()))?)
        {
            return Ok(false);
        }
        for c in 0..it.nin as usize {
            if !check(&it.col[c])? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub unsafe fn rcol_expr_f2_ok(
    spec: &CSiftAggSpec,
    e: NodeOpt<'_>,
    ldim: c_int,
    kdim: c_int,
    dims: &mut u64,
    allow_empty_vars: bool,
) -> PlanResult<bool> {
    unsafe {
        let x = spec.ext;
        if x.is_null() || e.is_none() || !cells_pgexpr_ok_inner(e)? {
            return Ok(false);
        }
        let (vok, vars) = pgexpr_vars(e, SIFT_AGG_PGX_RELID, 0)?;
        if !vok || (!allow_empty_vars && vars.is_none()) {
            list_free(PgRef::from_raw(vars.as_ptr().cast()))?;
            return Ok(false);
        }
        let mut ok = true;
        for item in list_ptrs(vars.as_ptr().cast()) {
            let vn = node_inspect(PgRef::from_raw(item))?;
            if vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID
                || vn.i32s[2] != 0
                || vn.i32s[1] < 1
                || vn.i32s[1] > (*x).nrcol
                || !f2_input_ok(&(*x).rcol[(vn.i32s[1] - 1) as usize], ldim, kdim, dims)?
            {
                ok = false;
                break;
            }
        }
        list_free(PgRef::from_raw(vars.as_ptr().cast()))?;
        Ok(ok)
    }
}
pub unsafe fn sift_agg_dist_notnull_elem(spec: &CSiftAggSpec, fclause: c_int) -> c_int {
    pg_call_ret(-1, || unsafe { dist_notnull_elem_inner(spec, fclause) })
}
unsafe fn filter_dist_only_notnull(spec: &CSiftAggSpec, f: c_int) -> PlanResult<bool> {
    unsafe { Ok(dist_notnull_elem_inner(spec, f + 1)? >= 0 && sift_rs_un_filter_dist_only_notnull(spec, f + 1)) }
}
fn attr_col_ok(c: &CSiftAggCol, allow_bool: bool) -> PlanResult<bool> {
    Ok(cells_attr_col_ok(
        c.src,
        c.derive,
        c.attno,
        c.scale,
        c.jleaf,
        c.jtype,
        c.jsonb_cast,
        c.jmember,
        c.jint,
        c.typid,
        agg_class_of_oid(c.typid),
        agg_type_native(c.typid)?,
        allow_bool,
    ))
}
pub fn sift_agg_cells_attr_input_ok(k: &CSiftAggCol) -> bool {
    pg_call_ret(false, || attr_col_ok(k, true))
}
fn two_key_input(col: &CSiftAggCol, lookup_dims: u32, key_lookup_dims: &mut u32) -> PlanResult<bool> {
    if two_key_input_dim_ok(col.derive, col.src, col.dim, lookup_dims, col.slot, SIFT_STAR_MAX_PAY as i32) {
        *key_lookup_dims |= 1u32 << col.dim;
        return Ok(true);
    }
    attr_col_ok(col, true)
}
pub unsafe fn cells_derive_inputs_ok_inner(
    spec: &CSiftAggSpec,
    k: c_int,
    lookup_dims: u32,
    key_lookup_dims: &mut u32,
) -> PlanResult<bool> {
    unsafe { derive_pgexpr_inputs_ok(spec, k, |col| two_key_input(col, lookup_dims, key_lookup_dims)) }
}
fn f2_input_ok(col: &CSiftAggCol, ldim: c_int, kdim: c_int, dims: &mut u64) -> PlanResult<bool> {
    Ok(cells_f2_input_ok(
        col.src,
        col.derive,
        col.dim as i16,
        col.slot as i16,
        get_base_type(col.typid)?,
        ldim,
        kdim,
        SIFT_STAR_MAX_PAY as i16,
        attr_col_ok(col, true)?,
        Some(dims),
    ))
}
pub unsafe fn derive_f2_ok(
    spec: &CSiftAggSpec,
    k: c_int,
    ldim: c_int,
    kdim: c_int,
    dims: &mut u64,
) -> PlanResult<bool> {
    unsafe { derive_pgexpr_inputs_ok(spec, k, |col| f2_input_ok(col, ldim, kdim, dims)) }
}
