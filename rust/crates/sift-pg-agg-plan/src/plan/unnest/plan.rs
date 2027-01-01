use crate::hooks::{
    sift_rs_un_col_pred, sift_rs_un_computes_only_months, sift_rs_un_match_type, sift_rs_un_matches_native,
    sift_rs_un_rows_from_heap,
};
use crate::ile::host_spec::xdim_key_col_impl as xdim_key_col;
use crate::ile::jsonb::strip_safe_json_casts;
use crate::ile::safety::{planned_expr_may_raise_after_impl, planned_virtual_opt_impl};
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    AGG_REFUSE_NONE, CSiftAggInCol, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_ATTR, SVD_PG_EXPR, col_class, col_is_flag,
    unnest_class, vatt_col, vatt_is_json, xdim_key_is_col,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{AGG_REFUSE_WHERE, SAGG_E_EACH};
use crate::plan::cte::cols_api::single_refused_rs;
use crate::plan::expr::lower::sift_agg_vec_type;
use crate::plan::host::pg as host_pg;
use crate::plan::host::unnest::ops::{make_case, set_aggregate_filter};
use crate::plan::node::pipe::exports::sift_agg_vec_col;
use crate::plan::rewrites::plan::compile_on;
use crate::plan::unnest::PlanResult;
use crate::plan::unnest::elements_quals::unnest_elem_quals_inner;
use crate::plan::unnest::exists::plan::unnest_test_ri_inner;
use crate::plan::unnest::host::{
    TAG_VAR, expr_type, get_base_type, lappend, list_first, list_free, list_len, list_make2, list_nth, list_ptrs,
    make_null_const, mcxt_current, node_inspect, pg_copy, pull_var_clause,
};
use crate::plan::unnest::host_plan::pgexpr_item;
use crate::plan::unnest::late::{late_joined_inner, late_probe_plan_inner};
pub use crate::plan::unnest::plan_cost::unnest_read_share_inner;
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::{SAGG_C_DATUM, SAGG_C_NONE, SVEC_NUM64};
use sift_abi::pg::{BPCHAROID, FLOAT8OID, NUMERICOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{SIFT_AGG_RESID_COLS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRefOpt};
use sift_pg_base::pg::{borrow::PgRef, planner};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;
pub const UNNEST_FLOOR_ROWS: f64 = 100.0;
pub use crate::plan::consts::SIFT_COL_ARRLEN_LANES_BYTE as SIFT_COL_ARRLEN_LANES;
pub(super) fn join_kind(root: PgRef<'_, pg::PlannerInfo>, elem_rti: u32) -> Option<bool> {
    let joins = root.join_info_list();
    if joins.is_empty() {
        return Some(false);
    }
    let join = joins.get(0)?.cast::<pg::SpecialJoinInfo>()?;
    (joins.len() == 1 && join.jointype() == pg::JoinType::JOIN_LEFT && join.min_righthand().iter().eq([elem_rti]))
        .then_some(true)
}
pub(crate) fn quals_in_order_inner<'a>(
    root: Option<PgRef<'_, pg::PlannerInfo>>,
    infos: PgListRef<'a, pg::Node>,
) -> PlanResult<impl Iterator<Item = (PgRef<'a, pg::RestrictInfo>, PgRef<'a, pg::Node>)> + use<'a>> {
    let root = root.ok_or_else(|| SiftError::invariant("restriction ordering requires a planner"))?;
    let mut ordered = Vec::with_capacity(infos.len());
    for ri in infos.of::<pg::RestrictInfo>() {
        let clause = ri.clause().ok_or_else(|| SiftError::invariant("restriction has no clause"))?;
        let cost = planner::eval_cost(root, clause)?.1;
        let at = ordered.iter().position(|(prev, _)| cost < *prev).unwrap_or(ordered.len());
        ordered.insert(at, (cost, (ri, clause)));
    }
    Ok(ordered.into_iter().map(|(_, pair)| pair))
}
pub unsafe extern "C" fn sift_agg_quals_in_order(
    root: *mut sift_abi::HostPlannerInfo,
    infos: *mut PgList,
) -> *mut PgList {
    pg_call_ret(ptr::null_mut(), || {
        // SAFETY: PostgreSQL supplies a live planner and its restrictions.
        let ordered = unsafe { quals_in_order_inner(PgRef::from_raw(root.cast()), PgListRef::from_raw(infos.cast()))? };
        let nodes: Vec<_> = ordered.map(|(ri, _)| ri.node()).collect();
        Ok(sift_pg_base::pg::exprs::list_of(&nodes)?.as_ptr().cast())
    })
}
unsafe fn table_rows_ok(p: &CAggPlan) -> PlanResult<bool> {
    unsafe {
        let s = &p.spec;
        if s.nbins > 0 && !p.jb_exact_values() {
            return Ok(false);
        }
        for key in &*s.keys {
            if table_datum(key) {
                return Ok(false);
            }
        }
        for v in 0..s.vectors() as i32 {
            let vc = sift_agg_vec_col(&p.spec, v);
            if !vc.is_null() && table_datum(&*vc) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn any_col(p: &CAggPlan, test: fn(&CAggPlan, &CSiftAggCol) -> bool) -> PlanResult<bool> {
    let read_passes = |c: &CSiftAggCol| c.derive == 0 && test(p, c);
    unsafe {
        let s = &p.spec;
        for key in &*s.keys {
            if read_passes(key) {
                return Ok(true);
            }
        }
        for v in 0..s.vectors() as i32 {
            let vc = sift_agg_vec_col(&p.spec, v);
            if !vc.is_null() && read_passes(&*vc) {
                return Ok(true);
            }
        }
        for i in 0..s.nfcols as usize {
            if read_passes(&s.fcol[i]) {
                return Ok(true);
            }
        }
        if !s.ext.is_null() {
            let x = &*s.ext;
            for i in 0..x.nrcol as usize {
                if read_passes(&x.rcol[i]) {
                    return Ok(true);
                }
            }
            for d in 0..x.ndims as usize {
                for k in 0..x.dim[d].nkeys as usize {
                    if !xdim_key_is_col(&x.dim[d], k) {
                        continue;
                    }
                    let key = xdim_key_col(&x.dim[d], k as usize)?;
                    if test(p, &key) {
                        return Ok(true);
                    }
                }
            }
        }
        for k in 0..s.nderive as usize {
            let d = &s.derive[k];
            if d.kind != SVD_PG_EXPR {
                if test(p, &d.src) {
                    return Ok(true);
                }
                for c in 0..d.ncond as usize {
                    if test(p, &d.cond[c]) {
                        return Ok(true);
                    }
                }
                continue;
            }
            let it = pgexpr_item(&p.spec, d)?;
            for c in 0..it.nin as usize {
                if test(p, &it.col[c]) {
                    return Ok(true);
                }
            }
        }
        if !s.ext.is_null() {
            let tqs = (*s.ext).test_quals;
            for tq in list_ptrs(tqs.cast()) {
                if list_len(PgRef::from_raw(tq.cast()))? <= 3 {
                    continue;
                }
                let fourth = list_nth(PgRef::from_raw(tq.cast()), 3)?;
                let ccols = node_inspect(list_nth(fourth, 1)?)?;
                let det = host_pg::packed_bytes(ccols.u64s[0])?;
                let bptr = det.data.cast::<u8>();
                let n = (det.len as u32 as usize) / size_of::<CSiftAggCol>();
                for i in 0..n {
                    let mut col = CSiftAggCol::default();
                    sift_pg_base::guard::copy_opt(
                        bptr.add(i * size_of::<CSiftAggCol>()).cast::<CSiftAggCol>(),
                        &raw mut col,
                        1,
                    );
                    if read_passes(&col) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}
fn is_type_tag(p: &CAggPlan, c: &CSiftAggCol) -> bool {
    let ex = p.jb_unnest_keys() && p.jb_exact_values();
    sift_rs_un_col_pred(1, c, 0, ex)
}
fn is_untyped(p: &CAggPlan, col: &CSiftAggCol) -> bool {
    if col.src != SAGG_SRC_ATTR || col.derive != 0 || col_is_flag(col) {
        return false;
    }
    let c = if vatt_is_json(col.attno) { vatt_col(col.attno, col.attno, col.typid, col.scale) } else { *col };
    let ex = p.jb_unnest_keys() && p.jb_exact_values();
    sift_rs_un_col_pred(2, &c, col_class(&c), ex)
}
unsafe fn store_reads_cols(p: &CAggPlan) -> PlanResult<bool> {
    unsafe { Ok(p.has_jsonb() && !any_col(p, is_non_native)? && (p.jb_exact_values() || !any_col(p, is_untyped)?)) }
}
fn agg_refuse_where(p: &mut CAggPlan) -> PlanResult<bool> {
    if p.why == AGG_REFUSE_NONE {
        p.why = AGG_REFUSE_WHERE;
        p.why_at = ptr::null_mut();
        single_refused_rs(ptr::from_mut(p).cast())?;
    }
    Ok(false)
}
pub unsafe fn where_order_unsafe_inner(p: &mut CAggPlan, rinfos: PgListRef<'_, pg::Node>) -> PlanResult<bool> {
    let raise_rows = p.jb_unnest_raise_rows();
    let mut where_test = false;
    let mut nontest_raises = false;
    let mut late_nontest = false;
    unsafe {
        if !p.tests.is_null() {
            for (ri, clause) in quals_in_order_inner(p.inputs().planner, rinfos)? {
                if ri.pseudoconstant() {
                    continue;
                }
                if unnest_test_ri_inner(p, crate::pg::opt_abi(Some(ri)))? {
                    where_test = true;
                } else {
                    let stripped = strip_safe_json_casts(ptr::from_mut(p).cast(), clause.as_ptr().cast())?;
                    if planned_expr_may_raise_after_impl(
                        crate::pg::required_node(&p.root.cast())?,
                        crate::pg::planner_node(&stripped),
                        None,
                    )? {
                        nontest_raises = true;
                        late_nontest |= where_test;
                    }
                }
            }
        }
    }
    Ok(where_test && if raise_rows { late_nontest } else { nontest_raises })
}
pub unsafe fn unnest_where_inner(p: &mut CAggPlan) -> PlanResult<bool> {
    unsafe {
        let ext = p.spec.ext;
        if p.heap_rows {
            sift_rs_un_rows_from_heap(&mut *ext);
        }
        let br = planner::live::<pg::RelOptInfo, _>(p.rel)?.baserestrictinfo();
        for (ri, clause) in quals_in_order_inner(p.inputs().planner, br)? {
            if !unnest_test_ri_inner(p, crate::pg::opt_abi(Some(ri)))? {
                (*ext).heap_where =
                    lappend((*ext).heap_where.cast(), pg_copy(PgRef::from_raw(clause.as_ptr().cast()))?.as_ptr())?
                        .cast();
            }
        }
        if where_order_unsafe_inner(p, br)? {
            return agg_refuse_where(p);
        }
        (*ext).late_joined = late_joined_inner(&*ext)?;
        let mut late_ok = true;
        (*ext).late_probe = late_probe_plan_inner(p, &mut late_ok)?.as_ptr().cast();
        if !late_ok {
            return agg_refuse_where(p);
        }
        let test_dims_vqual_raises = !p.test_dims.is_null()
            && !p.spec.vqual.is_null()
            && planned_virtual_opt_impl(
                crate::pg::planner_node(&p.root.cast()),
                crate::pg::planner_node(&p.spec.vqual.cast()),
                false,
            )?;
        if p.spec.indexqual.is_null() {
            return if test_dims_vqual_raises { agg_refuse_where(p) } else { Ok(true) };
        }
        let mut clause = <sift_pg_agg_abi::core_filter_eval::CSiftClause as FromZeros>::new_zeroed();
        use crate::plan::qual::clause::{ParamSource, bind_clause};
        use sift_pg_base::pg::{McxtOps, McxtRef};
        let quals = PgListRef::from_raw(p.spec.indexqual.cast());
        if !bind_clause(
            ParamSource::Planner { canon: None },
            McxtRef::from_raw(mcxt_current()?.as_ptr()),
            quals,
            &mut p.spec,
            &mut clause,
        )? {
            return agg_refuse_where(p);
        }
        (*ext).r#where = p.spec.indexqual.cast();
        p.spec.indexqual = ptr::null_mut();
        if any_col(p, is_non_native_qual)? || test_dims_vqual_raises {
            return agg_refuse_where(p);
        }
        Ok(true)
    }
}
unsafe fn vquals_native(p: &CAggPlan) -> PlanResult<bool> {
    unsafe {
        let vars = pull_var_clause(PgRef::from_raw(p.spec.vqual.cast()), PVC_RECURSE_PLACEHOLDERS)?;
        let mut ok = true;
        for item in list_ptrs(vars.as_ptr().cast()) {
            let vn = node_inspect(PgRef::from_raw(item))?;
            if vatt_is_json(vn.i32s[1]) {
                continue;
            }
            let cls = unnest_class(vn.u32s[0]);
            let num64 = if vn.u32s[0] == NUMERICOID {
                let mut col = CSiftAggInCol {
                    attno: 0,
                    typid: 0,
                    r#type: 0,
                    scale: 0,
                    prec: 0,
                    path: ptr::null(),
                    numeric_match: ptr::null(),
                    jsonb_cast: false,
                    jint: false,
                };
                sift_agg_vec_type(vn.u32s[0], vn.i32s[3], (&raw mut col)) && col.r#type == SVEC_NUM64
            } else {
                true
            };
            ok = cls != SAGG_C_DATUM && cls != SAGG_C_NONE && num64 && (vn.u32s[0] != BPCHAROID || p.jb_exact_values());
            if !ok {
                break;
            }
        }
        list_free(vars)?;
        Ok(ok)
    }
}
pub(crate) fn unnest_match_type_impl(typid: u32) -> PlanResult<bool> {
    Ok(sift_rs_un_match_type(typid, get_base_type(typid)?))
}
pub unsafe fn unnest_matches_native_inner(p: &CAggPlan) -> PlanResult<bool> {
    unsafe {
        let x = &*p.spec.ext;
        let mut br = [0u32; SIFT_AGG_RESID_COLS];
        let mut bd = [0u32; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
        for i in 0..x.nrcol as usize {
            if x.rcol[i].src == SAGG_SRC_ATTR {
                br[i] = get_base_type(x.rcol[i].typid)?;
            }
        }
        for d in 0..x.ndims as usize {
            for k in 0..x.dim[d].nkeys as usize {
                if xdim_key_is_col(&x.dim[d], k) && x.dim[d].fsrc[k] == SAGG_SRC_ATTR {
                    bd[d * SIFT_STAR_MAX_KEYS + k] = get_base_type(x.dim[d].ftype[k])?;
                }
            }
        }
        Ok(sift_rs_un_matches_native(x, &br, &bd))
    }
}
unsafe fn unnest_computes(p: &CAggPlan) -> PlanResult<bool> {
    unsafe {
        Ok((!p.is_table || table_rows_ok(p)?)
            && sift_rs_un_computes_only_months(&p.spec)
            && p.spec.jsonqual.is_null()
            && store_reads_cols(p)?
            && vquals_native(p)?)
    }
}
pub unsafe fn unnest_compile_inner(p: &mut CAggPlan, extra: NodeOpt<'_>, group_exprs: NodeOpt<'_>) -> PlanResult<bool> {
    Ok(compile_on(p, extra, group_exprs)? && unsafe { unnest_computes(p)? })
}
pub unsafe fn unnest_ready_inner(p: &mut CAggPlan) -> PlanResult<bool> {
    unsafe {
        Ok(unnest_computes(p)?
            && !any_col(p, is_type_tag)?
            && unnest_elem_quals_inner(p)?
            && unnest_where_inner(p)?
            && unnest_matches_native_inner(p)?)
    }
}
pub(crate) unsafe fn unnest_filter_as_case_impl<'un>(
    p: &CAggPlan,
    a: NodeOpt<'un>,
) -> PlanResult<Option<PgRef<'un, sift_pg_sys::pg::Aggref>>> {
    // SAFETY: `p.xseed` (if non-null) and `a` are live PG planner handles.
    unsafe {
        if p.elem_rel.is_null() || (!p.xseed.is_null() && (*p.xseed).elem.r#fn >= SAGG_E_EACH) {
            return Ok(PgRef::from_raw(a.as_ptr().cast()));
        }
        let an = node_inspect(a)?;
        if an.ptrs[1].is_null() || list_len(an.child(0))? != 1 || !an.ptrs[3].is_null() || !an.ptrs[2].is_null() {
            return Ok(PgRef::from_raw(a.as_ptr().cast()));
        }
        let te = node_inspect(list_first(an.child(0))?)?;
        let expr = te.ptrs[0];
        let elem_id = crate::plan::unnest::host::rel_paths(PgRef::from_raw(p.elem_rel.cast()))?.i32s[0];
        if node_inspect(PgRef::from_raw(expr.cast_const().cast()))?.tag == TAG_VAR
            || expr_type(PgRef::from_raw(expr.cast_const().cast()))? != FLOAT8OID
            || !planner::varnos(
                PgRef::from_raw(p.root.cast()),
                planner::live(list_make2(an.ptrs[1].cast(), expr.cast())?)?,
            )?
            .iter()
            .eq([elem_id as u32])
        {
            return Ok(PgRef::from_raw(a.as_ptr().cast()));
        }
        let otherwise = make_null_const(FLOAT8OID, -1, 0)?.as_ptr();
        let case_expr = make_case(an.ptrs[1].cast(), expr.cast(), otherwise, FLOAT8OID)?;
        let plain = pg_copy(a)?.as_ptr();
        set_aggregate_filter(sift_pg_base::pg::planner::live(plain)?, ptr::null_mut(), case_expr);
        Ok(PgRef::from_raw(plain.cast()))
    }
}
fn table_datum(c: &CSiftAggCol) -> bool {
    sift_rs_un_col_pred(0, c, col_class(c), false)
}
fn is_non_native(_: &CAggPlan, c: &CSiftAggCol) -> bool {
    sift_rs_un_col_pred(3, c, 0, false)
}
fn is_non_native_qual(_: &CAggPlan, c: &CSiftAggCol) -> bool {
    sift_rs_un_col_pred(4, c, 0, false)
}
