use crate::hooks::{
    SiftRsUnTestDimOuterHdrOkArgs, SiftRsUnTestDimOuterKeyOkArgs, sift_rs_un_test_dim_direct_key_status,
    sift_rs_un_test_dim_outer_hdr_ok, sift_rs_un_test_dim_outer_key_ok, sift_rs_un_test_dim_rcol_attr_ok,
};
use crate::pg::borrow_node;
use crate::pg::{NodeOpt, planner_list, planner_node};
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    CSiftAggKey, PARAM_EXTERN, SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_MAX_COLS, col_is_flag,
    vatt_is_held, vatt_is_json,
};
use crate::plan::consts::SIFT_AGG_PGX_RELID;
use crate::plan::cte::cols_api::{json_expression, plan_doc_column_rs, plan_read_column_rs};
use crate::plan::host::pg as host_pg;
use crate::plan::host::unnest::ops::{clear_var_nulling, set_null_test_arg};
use crate::plan::join::search::exports::placeholder_is_expr;
use crate::plan::pb::cost::cte_root_rs;
use crate::plan::qual::filter::doc_present_var;
use crate::plan::star::columns;
use crate::plan::unnest::exists::plan::unnest_test_info_inner;
use crate::plan::unnest::host::{
    TAG_AGGREF, TAG_NULLTEST, TAG_PARAM, TAG_PHV, TAG_SUBLINK, TAG_SUBPLAN, TAG_VAR, TAG_WINDOWFUNC, cb_finish,
    check_stack_and_interrupts, expr_collation, expr_typmod, lappend, list_len, list_make2, list_nth, list_ptrs,
    make_ands_explicit, make_bool_const, make_var, mutator_recurse, node_inspect, pg_copy, pg_equal, requests,
};
use crate::plan::unnest::host_plan::{agg_key_unique_on, pgexpr_vars};
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BOOLOID;
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_pg_agg_abi::agg::SIFT_STAR_MAX_KEYS;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef, PgSet},
    planner,
};
use sift_pg_sys::pg;
struct TestResCtx<'a> {
    p: *mut PgNode,
    td: &'a CSiftAggExistsTestDim,
    cols: [CSiftAggCol; SIFT_AGG_MAX_COLS],
    src: [*mut PgNode; SIFT_AGG_MAX_COLS],
    ncols: usize,
    ok: bool,
}
fn semi_chained_key_rel(root: PgRef<'_, pg::PlannerInfo>, relids: PgSet<'_>) -> Option<u32> {
    if relids.overlaps(root.outer_join_rels()) {
        return None;
    }
    let mut keys = relids.iter().filter(|&r| {
        !root
            .join_info_list()
            .of::<pg::SpecialJoinInfo>()
            .any(|join| join.jointype() == pg::JoinType::JOIN_SEMI && join.min_righthand().contains(r))
    });
    let key = keys.next()?;
    keys.next().is_none().then_some(key)
}
fn cte_semi_key(query: PgRef<'_, pg::Query>) -> PlanResult<Option<u32>> {
    if query.has_aggs()
        || query.has_target_srfs()
        || !query.grouping_sets().is_empty()
        || query.set_operations().is_some()
    {
        return Ok(None);
    }
    let mut current = query.jointree().map(PgRef::node);
    while let Some(n) = current {
        check_stack_and_interrupts()?;
        if let Some(r) = n.cast::<pg::RangeTblRef>() {
            return Ok((r.rtindex() > 0).then_some(r.rtindex() as u32));
        }
        current = if let Some(from) = n.cast::<pg::FromExpr>()
            && from.fromlist().len() == 1
        {
            from.fromlist().get(0)
        } else if let Some(join) = n.cast::<pg::JoinExpr>()
            && join.jointype() == pg::JoinType::JOIN_SEMI
        {
            join.larg()
        } else {
            None
        };
    }
    Ok(None)
}
unsafe fn test_dim_outer_ok(p: &CAggPlan, md: c_int) -> PlanResult<bool> {
    unsafe {
        let x = &*p.xseed;
        let dims = PgListRef::<pg::RelOptInfo>::from_raw(p.dim_rels.cast());
        if md < 0 || md >= x.nmain {
            return Ok(false);
        }
        let Some(drel) = dims.get(md as usize) else { return Ok(false) };
        let mxd = &x.dim[md as usize];
        if !sift_rs_un_test_dim_outer_hdr_ok(SiftRsUnTestDimOuterHdrOkArgs {
            md,
            nmain: x.nmain,
            dim_rels_len: dims.len() as i32,
            mode: mxd.mode,
            first_row: mxd.first_row,
            probed: mxd.probed,
            has_on: !x.on[md as usize].is_null(),
            nkeys: mxd.nkeys,
        }) {
            return Ok(false);
        }
        let root = planner::live::<pg::PlannerInfo, _>(p.root)?;
        let drel_relid = drel.relid();
        let (source, query, krelid) = if drel_relid != 0 && drel.rtekind() == pg::RTEKind::RTE_CTE {
            let Some(rte) = root.rte(drel_relid) else { return Ok(false) };
            let Some(source) = crate::plan::pb::sys_ref(cte_root_rs(PgRef::from_raw(p.root.cast()), Some(rte))) else {
                return Ok(false);
            };
            let Some(query) = source.parse() else { return Ok(false) };
            let Some(kr) = cte_semi_key(query)? else { return Ok(false) };
            (source, Some(query), kr)
        } else if drel_relid != 0 {
            (root, None, drel_relid)
        } else if drel.reloptkind() == pg::RelOptKind::RELOPT_JOINREL {
            let Some(kr) = semi_chained_key_rel(root, drel.relids()) else { return Ok(false) };
            (root, None, kr)
        } else {
            return Ok(false);
        };
        let brel = if drel_relid != 0 && query.is_none() {
            drel
        } else {
            let Some(rel) = source.rel(krelid) else { return Ok(false) };
            rel
        };
        if brel.rtekind() != pg::RTEKind::RTE_RELATION {
            return Ok(false);
        }
        let Some(rte) = source.rte(krelid) else { return Ok(false) };
        let mut keys = [CSiftAggKey { expr: ptr::null(), opno: 0, collid: 0, null_safe: false }; SIFT_STAR_MAX_KEYS];
        let mut nk = 0usize;
        for k in 0..mxd.nkeys as usize {
            let in_drel = drel_relid == 0 && drel.relids().contains(mxd.kvarno[k]);
            if !sift_rs_un_test_dim_outer_key_ok(SiftRsUnTestDimOuterKeyOkArgs {
                kx: mxd.kx[k],
                kres: mxd.kres[k],
                fsrc: mxd.fsrc[k],
                fatt: mxd.fatt[k],
                fatt_is_json: vatt_is_json(mxd.fatt[k]),
                ftype: mxd.ftype[k],
                has_relid: drel_relid != 0,
                kvarno: mxd.kvarno[k],
                kvarno_in_drel: in_drel,
            }) {
                return Ok(false);
            }
            if drel_relid == 0 && mxd.kvarno[k] != krelid {
                continue;
            }
            let mut attno = mxd.kcol[k] as i32;
            if let Some(q) = query {
                let Some(var) = q
                    .target_list()
                    .of::<pg::TargetEntry>()
                    .find(|te| i32::from(te.resno()) == attno)
                    .and_then(|te| te.expr())
                    .and_then(PgRef::cast::<pg::Var>)
                else {
                    return Ok(false);
                };
                if var.varlevelsup() != 0 || var.varno() as u32 != krelid || var.varattno() <= 0 {
                    return Ok(false);
                }
                attno = i32::from(var.varattno());
            }
            let coll =
                crate::plan::host::pg::attribute_layout(u64::from(rte.relid()), i64::from(attno))?.collation as u32;
            let eq_opr = crate::plan::host::pg::type_cache(u64::from(mxd.ktype[k]), 1)?.eq as u32;
            if eq_opr == 0 {
                return Ok(false);
            }
            keys[nk] = CSiftAggKey {
                expr: make_var(krelid, attno, mxd.ktype[k], -1, coll, 0)?.as_ptr().cast(),
                opno: eq_opr,
                collid: coll,
                null_safe: ((mxd.null_safe >> k) & 1) != 0,
            };
            nk += 1;
        }
        Ok(nk > 0 && agg_key_unique_on(brel, &keys[..nk])?)
    }
}
unsafe fn res_col(c: &mut TestResCtx<'_>, n: NodeOpt<'_>) -> PlanResult<c_int> {
    for i in 0..c.ncols {
        if pg_equal(unsafe { PgRef::from_raw(c.src[i]) }, n)? {
            return Ok(i as c_int);
        }
    }
    if c.ncols == SIFT_AGG_MAX_COLS {
        return Ok(-1);
    }
    let mut col = CSiftAggCol::default();
    unsafe {
        if let Some(col) = unnest_column_inner(&mut *c.p.cast(), n)? {
            let idx = c.ncols;
            c.src[idx] = n.as_ptr().cast();
            c.cols[idx] = col;
            c.ncols += 1;
            return Ok(idx as c_int);
        }
        let ni = node_inspect(n)?;
        if ni.tag != TAG_VAR || ni.i32s[2] != 0 {
            return Ok(-1);
        }
        let varno = ni.i32s[0] as u32;
        let varattno = ni.i32s[1];
        let mut er = requests::RelationPaths::default();
        er.arg0 = c.td.elem_rel.cast();
        if varno == er.execute()?.i32s[0] as u32 {
            return Ok(-1);
        }
        let fact_id =
            crate::plan::unnest::host::rel_paths(PgRef::from_raw((*c.p.cast::<CAggPlan>()).rel.cast()))?.i32s[0] as u32;
        if varno == fact_id {
            let ok1 = plan_read_column_rs(borrow_node(c.p), n, true, &mut col)?;
            let ok2 = ok1 || plan_doc_column_rs(borrow_node(c.p), n.as_ptr() as u64, &mut col)?;
            if !ok2
                || col.src != SAGG_SRC_ATTR
                || col.derive != 0
                || col.jmember > 0
                || !((col.jleaf == 0 && !col.jtype) || (col.jtype && col.typid == BOOLOID) || vatt_is_held(varattno))
            {
                return Ok(-1);
            }
        } else {
            let found = columns::column(&mut *c.p.cast::<CAggPlan>(), n.as_ptr().cast())?;
            let star_ok = found.is_some();
            col = found.unwrap_or(col);
            let (p, td) = (&*c.p.cast::<CAggPlan>(), c.td);
            let dim_ok = col.src != SAGG_SRC_DIM
                || (col.dim >= td.dim && col.dim < td.dim + td.ndims)
                || (col.dim < (*p.xseed).nmain && test_dim_outer_ok(p, col.dim)?);
            if !star_ok
                || !dim_ok
                || (col.src != SAGG_SRC_ATTR && col.src != SAGG_SRC_DIM)
                || col.derive != 0
                || col.jleaf > 0
                || col.jmember > 0
                || col.jtype
            {
                return Ok(-1);
            }
        }
        let idx = c.ncols;
        c.src[idx] = n.as_ptr().cast();
        c.cols[idx] = col;
        c.ncols += 1;
        Ok(idx as c_int)
    }
}
unsafe fn run_res_mutator<'un>(mut n: NodeOpt<'un>, c: &mut TestResCtx<'un>) -> PlanResult<NodeOpt<'un>> {
    unsafe {
        if n.is_none() || !c.ok {
            return Ok(n);
        }
        let ni = node_inspect(n)?;
        if ni.tag == TAG_PHV {
            if placeholder_is_expr(
                (*c.p.cast::<CAggPlan>()).inputs().planner,
                sift_pg_base::pg::planner::live(n.as_ptr())?,
            )? {
                return run_res_mutator(PgRef::from_raw(ni.ptrs[0].cast()), c);
            }
        }
        if matches!(ni.tag, TAG_PHV | TAG_PARAM | TAG_SUBLINK | TAG_SUBPLAN | TAG_AGGREF | TAG_WINDOWFUNC) {
            if ni.tag != TAG_PARAM || ni.i32s[0] != PARAM_EXTERN {
                c.ok = false;
            }
            return Ok(n);
        }
        if ni.tag == TAG_NULLTEST && ni.i32s[1] == 0 {
            let plan = &*c.p.cast::<CAggPlan>();
            let pres = doc_present_var(plan, ni.child(0))?.as_ptr();
            if !pres.is_null() {
                let nt = pg_copy(n)?.as_ptr();
                set_null_test_arg(sift_pg_base::pg::planner::live(nt)?, planner_node(&pres.cast()));
                return run_res_mutator(PgRef::from_raw(nt), c);
            }
        }
        if ni.tag == TAG_VAR {
            let v = pg_copy(n)?.as_ptr();
            clear_var_nulling(sift_pg_base::pg::planner::live(v)?);
            n = PgRef::from_raw(v.cast());
        }
        let i = res_col(c, n)?;
        if i >= 0 {
            return make_var(
                SIFT_AGG_PGX_RELID,
                i + 1,
                c.cols[i as usize].typid,
                expr_typmod(n)?,
                expr_collation(n)?,
                0,
            );
        }
        if ni.tag == TAG_VAR {
            c.ok = false;
        }
        mutator_recurse(n.as_ptr().cast(), res_mutator_cb, ptr::from_mut(c).cast()).map(|p| PgRef::from_raw(p))
    }
}
unsafe extern "C" fn res_mutator_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        cb_finish(
            || run_res_mutator(PgRef::from_raw(n.cast()), &mut *ctx.cast()).map(|p| p.as_ptr().cast()),
            n.cast(),
            PgRef::from_raw(st),
            PgRef::from_raw(err),
        )
    }
}
pub(crate) unsafe fn unnest_test_elem_col_impl(
    p: &mut CAggPlan,
    dim: c_int,
    v: PgRef<'_, sift_pg_sys::pg::Var>,
) -> PlanResult<Option<CSiftAggCol>> {
    let (own, own_map, own_stream) = (p.elem_rel, p.elem_map, p.elem_stream);
    // SAFETY: `p` holds live planner state.
    let Some(info) = (unsafe { unnest_test_info_inner(p, dim, true)? }) else { return Ok(None) };
    p.elem_rel = info.elem_rel;
    p.elem_map = info.elem_map;
    p.elem_stream = info.stream;
    let res = unsafe { unnest_column_inner(p, PgRef::from_raw(v.as_ptr().cast())) };
    p.elem_rel = own;
    p.elem_map = own_map;
    p.elem_stream = own_stream;
    res
}
unsafe fn test_dim_keys_ok(p: &CAggPlan, td: &CSiftAggExistsTestDim) -> PlanResult<bool> {
    unsafe {
        let x = &*p.xseed;
        let klen = list_len(PgRef::from_raw(x.kexpr.cast()))?;
        for d in td.dim..td.dim + td.ndims {
            let xd = &x.dim[d as usize];
            for c in 0..xd.nkeys as usize {
                if xd.kx[c] == 0 {
                    let st = sift_rs_un_test_dim_direct_key_status(
                        xd.fsrc[c],
                        xd.fatt[c],
                        vatt_is_json(xd.fatt[c]),
                        xd.ftype[c],
                        xd.fdim[c],
                        td.dim,
                        d,
                    );
                    if st == 0 || (st == 2 && !test_dim_outer_ok(p, xd.fdim[c])?) {
                        return Ok(false);
                    }
                    continue;
                }
                if xd.kx[c] > klen {
                    return Ok(false);
                }
                let (vok, vars) = pgexpr_vars(list_nth(PgRef::from_raw(x.kexpr.cast()), xd.kx[c] - 1)?, 1, 0)?;
                if !vok {
                    return Ok(false);
                }
                for item in list_ptrs(vars.as_ptr().cast()) {
                    let vn = node_inspect(PgRef::from_raw(item))?;
                    if vn.i32s[1] < 1 || vn.i32s[1] > x.nrcol {
                        return Ok(false);
                    }
                    let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
                    let attr_ok = sift_rs_un_test_dim_rcol_attr_ok(rc, vatt_is_json(rc.attno));
                    let dim_ok =
                        rc.src == SAGG_SRC_DIM && ((rc.dim >= td.dim && rc.dim < d) || test_dim_outer_ok(p, rc.dim)?);
                    if rc.derive != 0 || col_is_flag(rc) || !(attr_ok || rc.src == SAGG_SRC_ELEM || dim_ok) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
}
unsafe fn compile_test_clauses<'un>(
    p: &mut CAggPlan,
    td: &CSiftAggExistsTestDim,
    rinfos: PgListRef<'un, sift_pg_sys::pg::Node>,
) -> PlanResult<NodeList<'un>> {
    let mut ctx = TestResCtx {
        p: ptr::from_mut(p).cast(),
        td,
        cols: [CSiftAggCol::default(); SIFT_AGG_MAX_COLS],
        src: [ptr::null_mut(); SIFT_AGG_MAX_COLS],
        ncols: 0,
        ok: true,
    };
    {
        let mut clauses = ptr::null_mut();
        for (_, clause) in quals_in_order_inner(p.inputs().planner, rinfos)? {
            // SAFETY: the plan stays live while its restriction is rewritten.
            let plan = p.as_node_mut();
            let jc = json_expression(plan, crate::pg::opt_abi(Some(clause)), false, true)?.as_ptr();
            // SAFETY: `jc` and `ctx` hold live planner state for the duration of the walk.
            let e = unsafe { run_res_mutator(PgRef::from_raw(jc), &mut ctx)?.as_ptr() };
            if !ctx.ok {
                return Ok(PgListRef::NIL);
            }
            clauses = lappend(clauses, e)?;
        }
        let expr = if !clauses.is_null() {
            make_ands_explicit(clauses.cast())?
        } else {
            make_bool_const(true, false)?.as_ptr().cast()
        };
        let mut okr = requests::VectorExpr::default();
        okr.i32s[0] = 6;
        okr.arg0 = p.root.cast();
        okr.arg1 = expr.cast();
        if !ctx.ok || okr.execute()?.u64s[0] == 0 {
            return Ok(PgListRef::NIL);
        }
        let len = (ctx.ncols * size_of::<CSiftAggCol>()) as u64;
        // SAFETY: `ctx.cols` holds `len` bytes of live column records.
        let ccols = host_pg::bytea_const(len, unsafe { PgRef::from_raw(ctx.cols.as_ptr() as *mut PgNode) })?;
        list_make2(expr.cast(), ccols).map(|p| unsafe { PgListRef::from_raw(p.cast()) })
    }
}
pub(crate) unsafe fn unnest_seed_test_dims_impl(
    p: &mut CAggPlan,
    sh: Option<PgRef<'_, CSiftAggJoinShape>>,
) -> PlanResult<bool> {
    let (own, own_map, own_stream) = (p.elem_rel, p.elem_map, p.elem_stream);
    // SAFETY: `p` holds live planner state and `sh` is optional `CSiftAggJoinShape`.
    let res = unsafe {
        (|| -> PlanResult<bool> {
            let mut seeded = 0;
            let mut ok = true;
            let ntests = crate::plan::unnest::exists::plan::tests_len(p)?;
            for k in 0..ntests {
                if !ok {
                    break;
                }
                let Some(info) = unnest_test_info_inner(p, k, false)? else { return Ok(false) };
                p.elem_rel = info.elem_rel;
                p.elem_map = info.elem_map;
                p.elem_stream = info.stream;
                let Some(td) = info.td.as_ref() else {
                    continue;
                };

                seeded += 1;
                let compiled_res: *mut PgList = if test_dim_keys_ok(p, td)? {
                    compile_test_clauses(p, td, PgListRef::from_raw(td.resid.cast()))?.as_ptr().cast()
                } else {
                    ptr::null_mut()
                };
                if compiled_res.is_null() {
                    ok = false;
                    break;
                }
                let on_clauses = if let Some(shape) = sh {
                    let dims = &(&*shape.as_ptr()).dim;
                    (0..td.ndims).map(|li| dims[(td.dim + li) as usize].on.cast::<PgNode>()).collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let mut on_list = ptr::null_mut();
                if on_clauses.iter().any(|r| !r.is_null()) {
                    for on_rinfos in on_clauses {
                        let compiled: *mut PgList = if !on_rinfos.is_null() {
                            compile_test_clauses(p, td, PgListRef::from_raw(on_rinfos.cast()))?.as_ptr().cast()
                        } else {
                            ptr::null_mut()
                        };
                        if !on_rinfos.is_null() && compiled.is_null() {
                            ok = false;
                            break;
                        }
                        on_list = lappend(on_list, compiled.cast())?;
                    }
                    if !ok {
                        break;
                    }
                }
                let quals = (*p.xseed).test_quals.cast();
                let mut tests =
                    lappend(crate::plan::host::client::list_node(quals, info.index.into()), compiled_res.cast())?;
                if !on_list.is_null() {
                    tests = lappend(tests, on_list)?;
                }
                crate::plan::host::client::list_replace(
                    planner_list(&(quals as *mut PgNode)),
                    info.index.into(),
                    planner_node(&(tests as *mut PgNode)),
                )?;
            }
            Ok(ok && seeded == list_len(PgRef::from_raw(p.test_dims.cast()))?)
        })()
    };
    p.elem_rel = own;
    p.elem_map = own_map;
    p.elem_stream = own_stream;
    res
}
