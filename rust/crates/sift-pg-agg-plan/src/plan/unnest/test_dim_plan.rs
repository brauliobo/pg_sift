use crate::hooks::{
    SiftRsUnTestDimOuterHdrOkArgs, SiftRsUnTestDimOuterKeyOkArgs, sift_rs_un_test_dim_direct_key_status,
    sift_rs_un_test_dim_outer_hdr_ok, sift_rs_un_test_dim_outer_key_ok, sift_rs_un_test_dim_rcol_attr_ok,
};
use crate::pg::NodeOpt;
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    CSiftAggKey, PARAM_EXTERN, SAGG_SRC_ATTR, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_MAX_COLS, col_is_flag,
    vatt_is_held, vatt_is_json,
};
use crate::plan::consts::SIFT_AGG_PGX_RELID;
use crate::plan::pb::cost::cte_root_rs;
use crate::plan::unnest::exists::plan::unnest_test_info_inner;
use crate::plan::unnest::host::{
    UNNEST_TAG_AGGREF as TAG_AGGREF, UNNEST_TAG_NULLTEST as TAG_NULLTEST, UNNEST_TAG_PARAM as TAG_PARAM,
    UNNEST_TAG_PHV as TAG_PHV, UNNEST_TAG_SUBLINK as TAG_SUBLINK, UNNEST_TAG_SUBPLAN as TAG_SUBPLAN,
    UNNEST_TAG_VAR as TAG_VAR, UNNEST_TAG_WINDOWFUNC as TAG_WINDOWFUNC, cb_finish, check_stack_and_interrupts,
    expr_collation, expr_typmod, lappend, list_len, list_make2, list_nth, make_ands_explicit, make_bool_const,
    make_var, mutator_recurse, node_inspect, pg_copy, pg_equal, requests,
};
use crate::plan::unnest::host_plan::{agg_key_unique_on, pgexpr_vars};
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BOOLOID;
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
fn cte_semi_key(query: PgRef<'_, pg::Query>) -> Result<Option<u32>, SiftError> {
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
unsafe fn test_dim_outer_ok(p: &CAggPlan, md: c_int) -> Result<bool, SiftError> {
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
            let Some(source) = PgRef::<pg::PlannerInfo>::from_raw(cte_root_rs(p.root, rte.as_ptr().cast()).cast())
            else {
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
                expr: make_var(krelid, attno, mxd.ktype[k], -1, coll, 0)?.cast(),
                opno: eq_opr,
                collid: coll,
                null_safe: ((mxd.null_safe >> k) & 1) != 0,
            };
            nk += 1;
        }
        Ok(nk > 0 && agg_key_unique_on(brel.as_ptr().cast(), &keys[..nk])?)
    }
}
unsafe fn res_col(c: &mut TestResCtx<'_>, n: NodeOpt<'_>) -> Result<c_int, SiftError> {
    for i in 0..c.ncols {
        if pg_equal(c.src[i], n.as_ptr().cast())? {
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
        let ni = node_inspect(n.as_ptr().cast())?;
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
        let fact_id = crate::plan::unnest::host::rel_paths((*c.p.cast::<CAggPlan>()).rel.cast())?.i32s[0] as u32;
        if varno == fact_id {
            let mut r1 = requests::PlanAction {
                arg0: c.p,
                arg1: n.as_ptr().cast(),
                arg2: (&raw mut col).cast(),
                ..Default::default()
            };
            r1.i32s[0] = 1;
            let ok1 = r1.execute(26)?.u64s[0] != 0;
            let ok2 = if !ok1 {
                let r2 = requests::PlanAction {
                    arg0: c.p,
                    arg1: n.as_ptr().cast(),
                    arg2: (&raw mut col).cast(),
                    ..Default::default()
                };
                r2.execute(27)?.u64s[0] != 0
            } else {
                true
            };
            if !ok2
                || col.src != SAGG_SRC_ATTR
                || col.derive != 0
                || col.jmember > 0
                || !((col.jleaf == 0 && !col.jtype) || (col.jtype && col.typid == BOOLOID) || vatt_is_held(varattno))
            {
                return Ok(-1);
            }
        } else {
            let star_ok = requests::PlanAction {
                arg0: c.p,
                arg1: n.as_ptr().cast(),
                arg2: (&raw mut col).cast(),
                ..Default::default()
            }
            .execute(28)?
            .u64s[0]
                != 0;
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
unsafe fn run_res_mutator(mut n: *mut PgNode, c: &mut TestResCtx<'_>) -> Result<*mut PgNode, SiftError> {
    unsafe {
        if n.is_null() || !c.ok {
            return Ok(n.cast());
        }
        let ni = node_inspect(n.cast())?;
        if ni.tag == TAG_PHV {
            let pr = requests::PlanAction {
                arg0: (*c.p.cast::<CAggPlan>()).root.cast(),
                arg1: n.cast(),
                ..Default::default()
            };
            if pr.execute(37)?.u64s[0] != 0 {
                return run_res_mutator(ni.ptrs[0].cast(), c);
            }
        }
        if matches!(ni.tag, TAG_PHV | TAG_PARAM | TAG_SUBLINK | TAG_SUBPLAN | TAG_AGGREF | TAG_WINDOWFUNC) {
            if ni.tag != TAG_PARAM || ni.i32s[0] != PARAM_EXTERN {
                c.ok = false;
            }
            return Ok(n.cast());
        }
        if ni.tag == TAG_NULLTEST && ni.i32s[1] == 0 {
            let pres =
                requests::PlanTarget { arg0: c.p, arg1: ni.ptrs[0].cast(), ..Default::default() }.execute(40)?.arg0;
            if !pres.is_null() {
                let nt = pg_copy(n.cast())?;
                let mut sr = requests::EditNode::default();
                sr.i32s[0] = 6;
                sr.arg0 = nt;
                sr.arg1 = pres;
                sr.execute(36)?;
                return run_res_mutator(nt, c);
            }
        }
        if ni.tag == TAG_VAR {
            let v = pg_copy(n.cast())?;
            let mut sr = requests::EditNode::default();
            sr.i32s[0] = 1;
            sr.i32s[1] = -1;
            sr.i32s[2] = -1;
            sr.i32s[4] = 1;
            sr.arg0 = v;
            sr.execute(36)?;
            n = v.cast();
        }
        let i = res_col(c, PgRef::from_raw(n))?;
        if i >= 0 {
            return make_var(
                SIFT_AGG_PGX_RELID,
                i + 1,
                c.cols[i as usize].typid,
                expr_typmod(PgRef::from_raw(n.cast()))?,
                expr_collation(n.cast())?,
                0,
            );
        }
        if ni.tag == TAG_VAR {
            c.ok = false;
        }
        mutator_recurse(n.cast(), (res_mutator_cb as *mut u8).cast(), ptr::from_mut(c).cast())
    }
}
unsafe extern "C" fn res_mutator_cb(
    n: *mut PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { cb_finish(|| run_res_mutator(n.cast(), &mut *ctx.cast()).map(|p| p.cast()), n.cast(), st, err) }
}
pub(crate) unsafe fn unnest_test_elem_col_impl(
    p: &mut CAggPlan,
    dim: c_int,
    v: PgRef<'_, sift_pg_sys::pg::Var>,
) -> Result<Option<CSiftAggCol>, SiftError> {
    let (own, own_map, own_stream) = (p.elem_rel, p.elem_map, p.elem_stream);
    // SAFETY: `p` holds live planner state.
    let Some(info) = (unsafe { unnest_test_info_inner(p, dim, true)? }) else {
        return Ok(None);
    };
    p.elem_rel = info.elem_rel;
    p.elem_map = info.elem_map;
    p.elem_stream = info.stream;
    let res = unsafe { unnest_column_inner(p, PgRef::from_raw(v.as_ptr().cast())) };
    p.elem_rel = own;
    p.elem_map = own_map;
    p.elem_stream = own_stream;
    res
}
unsafe fn test_dim_keys_ok(p: &CAggPlan, td: &CSiftAggExistsTestDim) -> Result<bool, SiftError> {
    unsafe {
        let x = &*p.xseed;
        let klen = list_len(x.kexpr.cast())?;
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
                let (vok, vars) = pgexpr_vars(PgRef::from_raw(list_nth(x.kexpr.cast(), xd.kx[c] - 1)?), 1, 0)?;
                if !vok {
                    return Ok(false);
                }
                for item in crate::plan::unnest::host::list_ptrs(vars.cast()) {
                    let vn = node_inspect(item)?;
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
unsafe fn compile_test_clauses(
    p: &mut CAggPlan,
    td: &CSiftAggExistsTestDim,
    rinfos: PgListRef<'_, sift_pg_sys::pg::Node>,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let mut ctx = TestResCtx {
        p: ptr::from_mut(p).cast(),
        td,
        cols: [CSiftAggCol::default(); SIFT_AGG_MAX_COLS],
        src: [ptr::null_mut(); SIFT_AGG_MAX_COLS],
        ncols: 0,
        ok: true,
    };
    {
        let ordered = quals_in_order_inner(p.root, rinfos.as_ptr().cast())?;
        let mut clauses = ptr::null_mut();
        for item in crate::plan::unnest::host::list_ptrs(ordered.cast()) {
            let ri = node_inspect(item)?;
            let jc =
                requests::PlanAction { arg0: ptr::from_mut(p).cast(), arg1: ri.ptrs[0].cast(), ..Default::default() }
                    .execute(29)?
                    .arg0;
            // SAFETY: `jc` and `ctx` hold live planner state for the duration of the walk.
            let e = unsafe { run_res_mutator(jc, &mut ctx)? };
            if !ctx.ok {
                return Ok(ptr::null_mut());
            }
            clauses = lappend(clauses, e)?;
        }
        let expr =
            if !clauses.is_null() { make_ands_explicit(clauses.cast())? } else { make_bool_const(true, false)?.cast() };
        let mut okr = requests::VectorExpr::default();
        okr.i32s[0] = 6;
        okr.arg0 = p.root.cast();
        okr.arg1 = expr.cast();
        if !ctx.ok || okr.execute()?.u64s[0] == 0 {
            return Ok(ptr::null_mut());
        }
        let mut br = requests::Datum::default();
        br.i32s[0] = 6;
        br.arg0 = ctx.cols.as_ptr() as *mut PgNode;
        br.u64s[0] = (ctx.ncols * size_of::<CSiftAggCol>()) as u64;
        let ccols = br.execute()?.arg0;
        list_make2(expr.cast(), ccols).map(|p| p.cast())
    }
}
pub(crate) unsafe fn unnest_seed_test_dims_impl(
    p: &mut CAggPlan,
    sh: Option<PgRef<'_, CSiftAggJoinShape>>,
) -> Result<bool, SiftError> {
    let (own, own_map, own_stream) = (p.elem_rel, p.elem_map, p.elem_stream);
    // SAFETY: `p` holds live planner state and `sh` is optional `CSiftAggJoinShape`.
    let res = unsafe {
        (|| -> Result<bool, SiftError> {
            let mut seeded = 0;
            let mut ok = true;
            let ntests = crate::plan::unnest::exists::plan::tests_len(p)?;
            for k in 0..ntests {
                if !ok {
                    break;
                }
                let Some(info) = unnest_test_info_inner(p, k, false)? else {
                    return Ok(false);
                };
                p.elem_rel = info.elem_rel;
                p.elem_map = info.elem_map;
                p.elem_stream = info.stream;
                let Some(td) = info.td.as_ref() else {
                    continue;
                };

                seeded += 1;
                let compiled_res = if test_dim_keys_ok(p, td)? {
                    compile_test_clauses(p, td, PgListRef::from_raw(td.resid.cast()))?
                } else {
                    ptr::null_mut()
                };
                if compiled_res.is_null() {
                    ok = false;
                    break;
                }
                let on_clauses = if let Some(shape) = sh {
                    (0..td.ndims)
                        .map(|li| {
                            let mut sr = requests::PlanAction::default();
                            sr.arg0 = shape.as_ptr().cast();
                            sr.i32s[0] = td.dim + li;
                            Ok(sr.execute(12)?.arg0)
                        })
                        .collect::<Result<Vec<_>, SiftError>>()?
                } else {
                    Vec::new()
                };
                let mut on_list = ptr::null_mut();
                if on_clauses.iter().any(|r| !r.is_null()) {
                    for on_rinfos in on_clauses {
                        let compiled = if !on_rinfos.is_null() {
                            compile_test_clauses(p, td, PgListRef::from_raw(on_rinfos.cast()))?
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
                crate::plan::host::client::list_replace(quals, info.index.into(), tests);
            }
            Ok(ok && seeded == list_len(p.test_dims.cast())?)
        })()
    };
    p.elem_rel = own;
    p.elem_map = own_map;
    p.elem_stream = own_stream;
    res
}
