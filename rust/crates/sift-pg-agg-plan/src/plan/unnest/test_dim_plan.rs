use crate::hooks::{
    SiftRsUnTestDimOuterHdrOkArgs, SiftRsUnTestDimOuterKeyOkArgs,
    sift_rs_un_test_dim_direct_key_status, sift_rs_un_test_dim_outer_hdr_ok,
    sift_rs_un_test_dim_outer_key_ok, sift_rs_un_test_dim_rcol_attr_ok,
};
use crate::plan::abi::join::CSiftAggExistsTestDim;
use crate::plan::abi::unnest::{
    CSiftAggKey, JOIN_SEMI, PARAM_EXTERN, RELOPT_JOINREL, RTE_CTE, RTE_RELATION, SAGG_SRC_ATTR,
    SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_MAX_COLS, col_is_flag, vatt_is_held, vatt_is_json,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SIFT_AGG_PGX_RELID;
use crate::plan::pb::cost::cte_root_rs;
use crate::plan::unnest::exists::plan::{UnnestTestInfoInnerArgs, unnest_test_info_inner};
use crate::plan::unnest::host::UNNEST_TAG_AGGREF as TAG_AGGREF;
use crate::plan::unnest::host::UNNEST_TAG_FROMEXPR as TAG_FROMEXPR;
use crate::plan::unnest::host::UNNEST_TAG_JOINEXPR as TAG_JOINEXPR;
use crate::plan::unnest::host::UNNEST_TAG_NULLTEST as TAG_NULLTEST;
use crate::plan::unnest::host::UNNEST_TAG_PARAM as TAG_PARAM;
use crate::plan::unnest::host::UNNEST_TAG_PHV as TAG_PHV;
use crate::plan::unnest::host::UNNEST_TAG_RTR as TAG_RTR;
use crate::plan::unnest::host::UNNEST_TAG_SUBLINK as TAG_SUBLINK;
use crate::plan::unnest::host::UNNEST_TAG_SUBPLAN as TAG_SUBPLAN;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::UNNEST_TAG_WINDOWFUNC as TAG_WINDOWFUNC;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    bms_is_member, bms_next_member, bms_overlap, cb_finish, check_stack_and_interrupts,
    expr_collation, expr_typmod, get_tle_by_resno, lappend, list_len, list_make2, list_nth,
    make_ands_explicit, make_bool_const, make_var, mutator_recurse, node_inspect, pg_copy,
    pg_equal,
};
use crate::plan::unnest::host_plan::{agg_key_unique_on, agg_plan_view, pgexpr_vars};
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::plan::quals_in_order_inner;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BOOLOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::SIFT_STAR_MAX_KEYS;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
struct TestResCtx {
    p: *mut sift_abi::PgNode,
    td: *const CSiftAggExistsTestDim,
    cols: [CSiftAggCol; SIFT_AGG_MAX_COLS],
    src: [*mut sift_abi::PgNode; SIFT_AGG_MAX_COLS],
    ncols: usize,
    ok: bool,
}
fn semi_chained_key_rel(
    root: *mut sift_abi::HostPlannerInfo,
    relids: *const sift_abi::PgBitmapset,
) -> Result<u32, SiftError> {
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast();
    let pinfo = pr.execute()?;
    if bms_overlap(relids.cast(), pinfo.arg4.cast())? {
        return Ok(0);
    }
    let join_info = pinfo.arg5;
    let nji = list_len(join_info.cast())?;
    let mut krelid = 0u32;
    let mut r = -1i32;
    loop {
        r = bms_next_member(relids.cast(), r)?;
        if r < 0 {
            break;
        }
        let mut semi = false;
        for i in 0..nji {
            let sj = node_inspect(list_nth(join_info.cast(), i)?)?;
            if sj.i32s[0] == JOIN_SEMI && bms_is_member(r, sj.ptrs[0].cast())? {
                semi = true;
            }
        }
        if !semi {
            if krelid != 0 {
                return Ok(0);
            }
            krelid = r as u32;
        }
    }
    Ok(krelid)
}
fn cte_semi_key_rtr(n: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    check_stack_and_interrupts()?;
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_RTR {
        return Ok(ni.i32s[0] as u32);
    }
    if ni.tag == TAG_FROMEXPR {
        if list_len(ni.ptrs[0].cast())? == 1 {
            return cte_semi_key_rtr(list_nth(ni.ptrs[0].cast(), 0)?.cast());
        }
        return Ok(0);
    }
    if ni.tag == TAG_JOINEXPR && ni.i32s[0] == JOIN_SEMI {
        return cte_semi_key_rtr(ni.ptrs[0].cast());
    }
    Ok(0)
}
fn test_dim_cte_source(
    root: *mut sift_abi::HostPlannerInfo,
    rte: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::HostPlannerInfo, SiftError> {
    let source = cte_root_rs(root, rte.cast());
    if source.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = source.cast();
    let parse = pr.execute()?.arg0;
    if parse.is_null() {
        return Ok(ptr::null_mut());
    }
    let qn = node_inspect(parse)?;
    let fl = qn.u32s[0];
    let bad = (fl & (1 | 4 | 128 | 8192)) != 0;
    if bad {
        return Ok(ptr::null_mut());
    }
    let jt = node_inspect(qn.ptrs[0].cast_const().cast())?;
    if list_len(jt.ptrs[0].cast())? == 1
        && cte_semi_key_rtr(list_nth(jt.ptrs[0].cast(), 0)?.cast())? > 0
    {
        Ok(source)
    } else {
        Ok(ptr::null_mut())
    }
}
unsafe fn test_dim_outer_ok(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    md: c_int,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p);
    unsafe {
        let x = &*(*pv.xseed);
        let dlen = list_len((*pv.dim_rels).cast())?;
        if md < 0 || md >= x.nmain || dlen <= md {
            return Ok(false);
        }
        let mxd = &x.dim[md as usize];
        if !sift_rs_un_test_dim_outer_hdr_ok(SiftRsUnTestDimOuterHdrOkArgs {
            md,
            nmain: x.nmain,
            dim_rels_len: dlen,
            mode: mxd.mode,
            first_row: mxd.first_row,
            probed: mxd.probed,
            has_on: !x.on[md as usize].is_null(),
            nkeys: mxd.nkeys,
        }) {
            return Ok(false);
        }
        let drel = list_nth((*pv.dim_rels).cast(), md)?;
        let mut dr = requests::RelationPaths::default();
        dr.arg0 = drel;
        let di = dr.execute()?;
        let drel_relid = di.i32s[0] as u32;
        let mut source: *mut sift_abi::HostPlannerInfo = ptr::null_mut();
        let (brel, krelid) = if drel_relid != 0 {
            if di.i32s[2] == RTE_CTE {
                let mut fr = requests::PlannerRelation::default();
                fr.arg0 = (*pv.root).cast();
                fr.i32s[0] = 1;
                fr.u32s[0] = drel_relid;
                let rte = fr.execute()?.arg0;
                source = test_dim_cte_source(*pv.root, rte.cast())?;
                if source.is_null() {
                    return Ok(false);
                }
                let mut spr = requests::PlannerInfo::default();
                spr.arg0 = source.cast();
                let sparse = spr.execute()?.arg0;
                let sjt = node_inspect(node_inspect(sparse)?.ptrs[0].cast_const().cast())?;
                let kr = cte_semi_key_rtr(list_nth(sjt.ptrs[0].cast(), 0)?.cast())?;
                let mut br = requests::PlannerRelation::default();
                br.arg0 = source.cast();
                br.i32s[0] = 2;
                br.i32s[1] = kr as i32;
                (br.execute()?.arg0, kr)
            } else {
                (drel, drel_relid)
            }
        } else if di.i32s[1] == RELOPT_JOINREL {
            let kr = semi_chained_key_rel(*pv.root, di.arg0.cast())?;
            let br = if kr != 0 {
                let mut r = requests::PlannerRelation::default();
                r.arg0 = (*pv.root).cast();
                r.i32s[0] = 2;
                r.i32s[1] = kr as i32;
                r.execute()?.arg0
            } else {
                ptr::null_mut()
            };
            (br, kr)
        } else {
            return Ok(false);
        };
        if brel.is_null() {
            return Ok(false);
        }
        let mut bi_req = requests::RelationPaths::default();
        bi_req.arg0 = brel;
        if bi_req.execute()?.i32s[2] != RTE_RELATION {
            return Ok(false);
        }
        let eff_root = if !source.is_null() { source } else { *pv.root };
        let mut rte_req = requests::PlannerRelation::default();
        rte_req.arg0 = eff_root.cast();
        rte_req.i32s[0] = 1;
        rte_req.u32s[0] = krelid;
        let rte_node = node_inspect(rte_req.execute()?.arg0)?;
        let mut keys = [CSiftAggKey {
            expr: ptr::null(),
            opno: 0,
            collid: 0,
            null_safe: false,
        }; SIFT_STAR_MAX_KEYS];
        let mut nk = 0usize;
        for k in 0..mxd.nkeys as usize {
            let in_drel = drel_relid == 0 && bms_is_member(mxd.kvarno[k] as i32, di.arg0.cast())?;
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
            if !source.is_null() {
                let mut spr = requests::PlannerInfo::default();
                spr.arg0 = source.cast();
                let sparse = spr.execute()?.arg0;
                let tl = node_inspect(sparse)?.ptrs[2];
                let te = node_inspect(get_tle_by_resno(tl.cast(), attno)?.cast())?;
                let vn = node_inspect(te.ptrs[0].cast_const().cast())?;
                if vn.tag != TAG_VAR
                    || vn.i32s[2] != 0
                    || vn.i32s[0] as u32 != krelid
                    || vn.i32s[1] <= 0
                {
                    return Ok(false);
                }
                attno = vn.i32s[1];
            }
            let mut ar = requests::AttributeLayout::default();
            ar.u32s[0] = rte_node.u32s[0];
            ar.i32s[0] = attno;
            let coll = ar.execute()?.u32s[1];
            let mut eqr = requests::TypeCache::default();
            eqr.u32s[0] = mxd.ktype[k];
            let eq_opr = eqr.execute(15)?.u64s[0] as u32;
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
        Ok(nk > 0 && agg_key_unique_on(brel.cast(), &keys[..nk])?)
    }
}
unsafe fn res_col(c: &mut TestResCtx, n: *mut sift_abi::PgNode) -> Result<c_int, SiftError> {
    for i in 0..c.ncols {
        if pg_equal(c.src[i], n.cast())? {
            return Ok(i as c_int);
        }
    }
    if c.ncols == SIFT_AGG_MAX_COLS {
        return Ok(-1);
    }
    let mut col = CSiftAggCol::default();
    unsafe {
        if unnest_column_inner(c.p.cast(), n, &mut col)? {
            let idx = c.ncols;
            c.src[idx] = n.cast();
            c.cols[idx] = col;
            c.ncols += 1;
            return Ok(idx as c_int);
        }
        let ni = node_inspect(n.cast())?;
        if ni.tag != TAG_VAR || ni.i32s[2] != 0 {
            return Ok(-1);
        }
        let varno = ni.i32s[0] as u32;
        let varattno = ni.i32s[1];
        let mut er = requests::RelationPaths::default();
        er.arg0 = (*c.td).elem_rel.cast();
        if varno == er.execute()?.i32s[0] as u32 {
            return Ok(-1);
        }
        let pv = agg_plan_view(c.p.cast());
        let mut fr = requests::RelationPaths::default();
        fr.arg0 = *pv.rel;
        let fact_id = fr.execute()?.i32s[0] as u32;
        if varno == fact_id {
            let mut r1 = requests::PlanAction::default();
            r1.arg0 = c.p;
            r1.arg1 = n.cast();
            r1.arg2 = (&raw mut col).cast();
            r1.i32s[0] = 1;
            let ok1 = r1.execute(26)?.u64s[0] != 0;
            let ok2 = if !ok1 {
                let mut r2 = requests::PlanAction::default();
                r2.arg0 = c.p;
                r2.arg1 = n.cast();
                r2.arg2 = (&raw mut col).cast();
                r2.execute(27)?.u64s[0] != 0
            } else {
                true
            };
            if !ok2
                || col.src != SAGG_SRC_ATTR
                || col.derive != 0
                || col.jmember > 0
                || !((col.jleaf == 0 && !col.jtype)
                    || (col.jtype && col.typid == BOOLOID)
                    || vatt_is_held(varattno))
            {
                return Ok(-1);
            }
        } else {
            let mut sr = requests::PlanAction::default();
            sr.arg0 = c.p;
            sr.arg1 = n.cast();
            sr.arg2 = (&raw mut col).cast();
            let star_ok = sr.execute(28)?.u64s[0] != 0;
            let td = &*c.td;
            let dim_ok = col.src != SAGG_SRC_DIM
                || (col.dim >= td.dim && col.dim < td.dim + td.ndims)
                || (col.dim < (*(*pv.xseed)).nmain && test_dim_outer_ok(c.p.cast(), col.dim)?);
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
        c.src[idx] = n.cast();
        c.cols[idx] = col;
        c.ncols += 1;
        Ok(idx as c_int)
    }
}
unsafe extern "C" fn res_mutator_cb(
    mut n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
            let c = &mut *ctx.cast::<TestResCtx>();
            if n.is_null() || !c.ok {
                return Ok(n.cast());
            }
            let ni = node_inspect(n.cast())?;
            let pv = agg_plan_view(c.p.cast());
            if ni.tag == TAG_PHV {
                let mut pr = requests::PlanAction::default();
                pr.arg0 = (*pv.root).cast();
                pr.arg1 = n.cast();
                if pr.execute(37)?.u64s[0] != 0 {
                    return run_res_mutator(ni.ptrs[0].cast(), c);
                }
            }
            if matches!(
                ni.tag,
                TAG_PHV | TAG_PARAM | TAG_SUBLINK | TAG_SUBPLAN | TAG_AGGREF | TAG_WINDOWFUNC
            ) {
                if ni.tag != TAG_PARAM || ni.i32s[0] != PARAM_EXTERN {
                    c.ok = false;
                }
                return Ok(n.cast());
            }
            if ni.tag == TAG_NULLTEST && ni.i32s[1] == 0 {
                let mut dr = requests::PlanTarget::default();
                dr.arg0 = c.p;
                dr.arg1 = ni.ptrs[0].cast();
                let pres = dr.execute(40)?.arg0;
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
            let i = res_col(c, n)?;
            if i >= 0 {
                return make_var(
                    SIFT_AGG_PGX_RELID,
                    i + 1,
                    c.cols[i as usize].typid,
                    expr_typmod(n.cast())?,
                    expr_collation(n.cast())?,
                    0,
                );
            }
            if ni.tag == TAG_VAR {
                c.ok = false;
            }
            mutator_recurse(n.cast(), (res_mutator_cb as *mut u8).cast(), ctx.cast())
        })();
        cb_finish((res).map(|p| p.cast()), n.cast(), st, err)
    }
}
fn run_res_mutator(
    n: *mut sift_abi::PgNode,
    c: &mut TestResCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let out = unsafe { res_mutator_cb(n.cast(), core::ptr::from_mut(c).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    Ok(out.cast())
}
pub unsafe extern "C" fn sift_agg_unnest_test_elem_col(
    p: *const crate::plan::abi::rewrite::CAggPlan,
    dim: c_int,
    v: *const sift_abi::handles::Var,
    out: *mut CSiftAggCol,
) -> bool {
    pg_call_ret(false, || {
        let mp = p.cast_mut();
        let pv = agg_plan_view(mp);
        unsafe {
            let own = *pv.elem_rel;
            let own_map = *pv.elem_map;
            let own_stream = *pv.elem_stream;
            let res = (|| -> Result<bool, SiftError> {
                if unnest_test_info_inner(UnnestTestInfoInnerArgs {
                    p,
                    at: dim,
                    by_dim: true,
                    elem_rel: pv.elem_rel.cast(),
                    elem_map: pv.elem_map,
                    stream: pv.elem_stream,
                    td: ptr::null_mut(),
                    tq: ptr::null_mut(),
                })? {
                    unnest_column_inner(mp, v.cast(), out)
                } else {
                    Ok(false)
                }
            })();
            *pv.elem_rel = own;
            *pv.elem_map = own_map;
            *pv.elem_stream = own_stream;
            res
        }
    })
}
unsafe fn test_dim_keys_ok(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    td: &CSiftAggExistsTestDim,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p);
    unsafe {
        let x = &*(*pv.xseed);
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
                let (vok, vars) = pgexpr_vars(list_nth(x.kexpr.cast(), xd.kx[c] - 1)?, 1, 0)?;
                if !vok {
                    return Ok(false);
                }
                for vi in 0..list_len(vars.cast())? {
                    let vn = node_inspect(list_nth(vars.cast(), vi)?)?;
                    if vn.i32s[1] < 1 || vn.i32s[1] > x.nrcol {
                        return Ok(false);
                    }
                    let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
                    let attr_ok = sift_rs_un_test_dim_rcol_attr_ok(rc, vatt_is_json(rc.attno));
                    let dim_ok = rc.src == SAGG_SRC_DIM
                        && ((rc.dim >= td.dim && rc.dim < d) || test_dim_outer_ok(p, rc.dim)?);
                    if rc.derive != 0
                        || col_is_flag(rc)
                        || !(attr_ok || rc.src == SAGG_SRC_ELEM || dim_ok)
                    {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }
}
unsafe fn compile_test_clauses(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    td: *const CSiftAggExistsTestDim,
    rinfos: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let pv = agg_plan_view(p);
    let mut ctx = TestResCtx {
        p: p.cast(),
        td,
        cols: [CSiftAggCol::default(); SIFT_AGG_MAX_COLS],
        src: [ptr::null_mut(); SIFT_AGG_MAX_COLS],
        ncols: 0,
        ok: true,
    };
    unsafe {
        let ordered = quals_in_order_inner(*pv.root, rinfos.cast())?;
        let mut clauses = ptr::null_mut();
        for i in 0..list_len(ordered.cast())? {
            let ri = node_inspect(list_nth(ordered.cast(), i)?)?;
            let mut jr = requests::PlanAction::default();
            jr.arg0 = p.cast();
            jr.arg1 = ri.ptrs[0].cast();
            let jc = jr.execute(29)?.arg0;
            let e = run_res_mutator(jc, &mut ctx)?;
            if !ctx.ok {
                return Ok(ptr::null_mut());
            }
            clauses = lappend(clauses, e)?;
        }
        let expr = if !clauses.is_null() {
            make_ands_explicit(clauses.cast())?
        } else {
            make_bool_const(true, false)?.cast()
        };
        let mut okr = requests::VectorExpr::default();
        okr.i32s[0] = 6;
        okr.arg0 = (*pv.root).cast();
        okr.arg1 = expr.cast();
        if !ctx.ok || okr.execute()?.u64s[0] == 0 {
            return Ok(ptr::null_mut());
        }
        let mut br = requests::Datum::default();
        br.i32s[0] = 6;
        br.arg0 = ctx.cols.as_ptr().cast_mut().cast();
        br.u64s[0] = (ctx.ncols * size_of::<CSiftAggCol>()) as u64;
        let ccols = br.execute()?.arg0;
        list_make2(expr.cast(), ccols).map(|p| p.cast())
    }
}
pub unsafe extern "C" fn sift_agg_unnest_seed_test_dims(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    sh: *const c_void,
) -> bool {
    pg_call_ret(false, || {
        let pv = agg_plan_view(p);
        unsafe {
            let own = *pv.elem_rel;
            let own_map = *pv.elem_map;
            let own_stream = *pv.elem_stream;
            let res = (|| -> Result<bool, SiftError> {
                let mut seeded = 0;
                let mut ok = true;
                let ntests = list_len((*pv.tests).cast())?;
                for k in 0..ntests {
                    if !ok {
                        break;
                    }
                    let mut td_ptr = ptr::null();
                    let mut tqp: *mut *mut sift_abi::PgNode = ptr::null_mut();
                    if !unnest_test_info_inner(UnnestTestInfoInnerArgs {
                        p,
                        at: k,
                        by_dim: false,
                        elem_rel: pv.elem_rel.cast(),
                        elem_map: pv.elem_map,
                        stream: pv.elem_stream,
                        td: &mut td_ptr,
                        tq: &mut tqp,
                    })? {
                        return Ok(false);
                    }
                    if td_ptr.is_null() {
                        continue;
                    }
                    seeded += 1;
                    let td = &*td_ptr.cast::<CSiftAggExistsTestDim>();
                    let compiled_res = if test_dim_keys_ok(p, td)? {
                        compile_test_clauses(p, td, td.resid.cast())?
                    } else {
                        ptr::null_mut()
                    };
                    if compiled_res.is_null() {
                        ok = false;
                        break;
                    }
                    let mut has_on = false;
                    if !sh.is_null() {
                        for li in 0..td.ndims {
                            let mut sr = requests::PlanAction::default();
                            sr.arg0 = sh.cast_mut().cast();
                            sr.i32s[0] = td.dim + li;
                            has_on |= !sr.execute(12)?.arg0.is_null();
                        }
                    }
                    let mut on_list = ptr::null_mut();
                    if has_on {
                        for li in 0..td.ndims {
                            let mut sr = requests::PlanAction::default();
                            sr.arg0 = sh.cast_mut().cast();
                            sr.i32s[0] = td.dim + li;
                            let on_rinfos = sr.execute(12)?.arg0;
                            let compiled = if !on_rinfos.is_null() {
                                compile_test_clauses(p, td, on_rinfos.cast())?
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
                    *tqp = lappend(*tqp, compiled_res.cast())?;
                    if has_on {
                        *tqp = lappend(*tqp, on_list)?;
                    }
                }
                Ok(ok && seeded == list_len((*pv.test_dims).cast())?)
            })();
            *pv.elem_rel = own;
            *pv.elem_map = own_map;
            *pv.elem_stream = own_stream;
            res
        }
    })
}
