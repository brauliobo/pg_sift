use super::*;
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::cost::model::SiftRsInterval;
use crate::plan::host::client::list_node;
use crate::plan::host::pg;
use crate::plan::pb::core::CardStatsView;
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
pub(crate) fn range_dimension<'a>(
    dm: NodeOpt<'a>,
    rn: NodeOpt<'a>,
) -> Result<Option<PgListRef<'a, sys::Node>>, sift_host::SiftError> {
    use crate::plan::pb::{host_ref, range::range_join_list_vals, typed};
    let Some(rel) = typed::<sys::RelOptInfo>(dm) else { return Ok(None) };
    let Some(var) = typed::<sys::Var>(rn) else { return Ok(None) };
    let rn_no = var.varno() as u64;
    let rn_att = var.varattno() as u64;
    if rel.rtekind() == sys::RTEKind::RTE_SUBQUERY
        && let Some(root) = rel.subroot()
        && let Some(query) = root.parse()
        && !query.has_aggs()
        && !query.has_window_funcs()
        && !query.has_target_srfs()
        && query.set_operations().is_none()
        && query.limit_count().is_none()
        && query.jointree().is_some_and(|jt| jt.quals().is_none() && jt.fromlist().len() == 1)
        && let Some(te) =
            query.target_list().of::<sys::TargetEntry>().find(|t| t.resno() == var.varattno() && !t.resjunk())
    {
        let (_, tag, _, _, v) = node_tags(te.expr().as_ptr().cast(), true);
        if tag == 6
            && let Some(v) = planner_node::<sys::Var>(&v)
            && v.varlevelsup() == 0
        {
            let rte = query.rtable().get(v.varno() as usize - 1).and_then(PgRef::cast);
            return range_join_list_vals(host_ref(Some(root)), rte, v.varattno().into(), true);
        }
    }
    if rel.rtekind() == sys::RTEKind::RTE_RELATION {
        for ri in rel.baserestrictinfo().of::<sys::RestrictInfo>() {
            let cl = ri.clause().as_ptr().cast();
            let tg = node_tags(cl, false).1;
            if tg == 9 {
                let op = required_node::<sys::OpExpr>(&cl)?;
                let args = op.args().as_ptr();
                let on = op.opno().into();
                let fnid = op.opfuncid();
                if list_length(args.cast()) == 2 {
                    let na = list_node(args.cast(), 0).cast();
                    let nb = list_node(args.cast(), 1).cast();
                    let (_, mut vt, _, _, mut v) = node_tags(na, true);
                    let mut c = if node_tags(nb, false).1 == 7 { nb } else { ptr::null_mut() };
                    let oa = pg::operator_info(on)?;
                    let eq = oa.restriction == 101; // F_EQSEL == 101
                    let mut sb = fnid == 3861;
                    if (vt != 6 || read::var_levelsup(v) != 0) && node_tags(na, false).1 == 7 {
                        let (_, vt2, _, _, v2) = node_tags(nb, true);
                        vt = vt2;
                        v = v2;
                        c = na;
                        sb = fnid == 3859;
                    }
                    if vt == 6
                        && read::var_levelsup(v) == 0
                        && !c.is_null()
                        && read::var_no(v) == rn_no
                        && read::var_attno(v) == rn_att
                        && (eq || sb)
                    {
                        return Ok(Some(constant_list(unsafe { sift_pg_base::pg::planner::live(c)? })?));
                    }
                }
            } else if tg == 14 {
                let sa = required_node::<sys::ScalarArrayOpExpr>(&cl)?;
                let args = sa.args().as_ptr();
                let on = sa.opno().into();
                if sa.use_or() && sa.args().len() == 2 {
                    let (_, vt, _, _, v) = node_tags(list_node(args.cast(), 0).cast(), true);
                    let ar = list_node(args.cast(), 1).cast();
                    let oa = pg::operator_info(on)?;
                    if vt == 6
                        && read::var_levelsup(v) == 0
                        && read::var_no(v) == rn_no
                        && read::var_attno(v) == rn_att
                        && oa.restriction == 101
                        && node_tags(ar, false).1 == 7
                        && read::const_isnull(planner_node(&ar)) == 0
                    {
                        let aa = pg::array_info(read::const_value(planner_node(&ar)))?;
                        let et = aa.element;
                        let (da, values, nulls) = unsafe {
                            let da =
                                sift_pg_base::pg::planner::deconstruct(sift_pg_base::pg::planner::live(aa.array)?)?;
                            let n = da.count as usize;
                            let values = crate::guard::opt_slice(da.values, n);
                            let nulls = crate::guard::opt_slice(da.nulls, n);
                            (da, values, nulls)
                        };
                        let mut ls = ptr::null_mut::<sift_abi::PgNode>();
                        for (&val, &null) in values.iter().zip(nulls) {
                            if null {
                                continue;
                            }
                            let val = val as u64;
                            let c = pg::make_const(et, -1, 0, i64::from(da.len), val, 0, u64::from(da.by_value))?;
                            ls = pg::append(ls.cast(), c)?.cast();
                        }
                        return Ok(Some(unsafe { PgListRef::from_raw(ls.cast()) }));
                    }
                }
            }
        }
    }
    Ok(None)
}
pub(crate) fn range_var<'a>(
    root: NodeOpt<'a>,
    variable: NodeOpt<'a>,
) -> Result<Option<PgListRef<'a, sys::Node>>, sift_host::SiftError> {
    let Some(root) = crate::plan::pb::typed::<sys::PlannerInfo>(root) else { return Ok(None) };
    let Some(var) = crate::plan::pb::typed::<sys::Var>(variable) else { return Ok(None) };
    for ec in root.eq_classes().of::<sys::EquivalenceClass>() {
        if !ec.ec_has_const() || ec.ec_broken() {
            continue;
        }
        let mut matched = false;
        let mut constant = None;
        for member in ec.ec_members().of::<sys::EquivalenceMember>() {
            let ex = member.em_expr();
            let (_, tag, _, _, v) = node_tags(ex.as_ptr().cast(), true);
            if tag == 6
                && planner_node::<sys::Var>(&v)
                    .is_some_and(|v| v.varlevelsup() == 0 && v.varno() == var.varno() && v.varattno() == var.varattno())
            {
                matched = true;
            } else if member.em_is_const()
                && let Some(c) = ex.and_then(PgRef::cast::<sys::Const>)
            {
                constant = Some(c);
            }
        }
        if matched && let Some(c) = constant {
            return constant_list(c).map(Some);
        }
    }
    Ok(None)
}
fn constant_list(value: PgRef<'_, sys::Const>) -> Result<PgListRef<'_, sys::Node>, SiftError> {
    if value.constisnull() {
        return Ok(PgListRef::NIL);
    }
    Ok(sift_pg_base::pg::build::PgListBuf::list_in(
        unsafe { sift_pg_base::pg::context(ptr::null_mut()) },
        &[Some(value.node())],
    )?)
}
pub(crate) fn range_clause_selec(
    rt: NodeOpt<'_>,
    rl: NodeOpt<'_>,
    ri: crate::plan::pb::Expr<'_>,
) -> Result<(), sift_host::SiftError> {
    let Some(ri) = ri.and_then(PgRef::cast::<sys::RestrictInfo>) else { return Ok(()) };
    if ri.norm_selec() >= 0.0 {
        return Ok(());
    }
    let Some(op) = ri.clause().and_then(PgRef::cast::<sys::OpExpr>) else { return Ok(()) };
    let args = op.args();
    let fnid = op.opfuncid();
    if args.len() != 2 || !matches!(fnid, 3860 | 3858) {
        return Ok(());
    }
    let var = |i| args.get(i).and_then(PgRef::cast::<sys::Var>);
    let Some((left, right)) = var(usize::from(fnid == 3858)).zip(var(usize::from(fnid != 3858))) else { return Ok(()) };
    let rel = crate::plan::fields::required::<sys::RelOptInfo>(rl)?;
    let relid = u64::from(rel.relid());
    let rs = rel.baserestrictinfo().as_ptr().cast::<PgNode>();
    if left.varno() as u64 != relid
        || left.varlevelsup() != 0
        || right.varlevelsup() != 0
        || right.varno() as u64 == relid
        || left.varattno() <= 0
        || right.varattno() <= 0
    {
        return Ok(());
    }
    let root = crate::plan::pb::planner_root(rt);
    let rte = crate::plan::pb::sys_ref(root).and_then(|root| root.rte(right.varno() as u32));
    let Some(ranges) = crate::plan::pb::range::range_join_list_vals(root, rte, right.varattno().into(), false)?
        .filter(|r| !r.is_empty())
    else {
        return Ok(());
    };
    let na = left.as_ptr().cast();
    let cl_ty = u64::from(left.vartype());
    let cl_tm = left.vartypmod();
    let cl_co = u64::from(left.varcollid());
    let rn_ty = u64::from(right.vartype());
    let sel = |l: *mut PgNode| -> Result<f64, SiftError> {
        pg::clauselist_selectivity(rt.as_ptr(), l, relid as i64, 0, core::ptr::null_mut())
    };
    let bs = if !rs.is_null() { sel(rs)? } else { 1.0 };
    if bs <= 0.0 {
        return Ok(());
    }
    let (mut uc, mut cls) = (ptr::null_mut(), ptr::null_mut());
    let ti = pg::type_layout(cl_ty as u32)?;
    let nrgs = ranges.len();
    for item in ranges.iter() {
        let r = item.as_ptr().cast();
        if read::const_type(planner_node(&r)) != rn_ty {
            return Ok(());
        }
        let tc = pg::type_cache(rn_ty, 0x800)?;
        if tc.element_type != cl_ty {
            return Ok(());
        }
        let rd = pg::range_bounds(rn_ty, read::const_value(planner_node(&r)))?;
        if (rd.flags & 1) != 0 {
            continue;
        }
        let mut cd = ptr::null_mut();
        for sd in 0..2 {
            let inf = (rd.flags & (if sd == 0 { 2 } else { 8 })) != 0;
            let inc = (rd.flags & (if sd == 0 { 4 } else { 16 })) != 0;
            if inf {
                continue;
            }
            let strat = if sd == 0 {
                if inc { 4 } else { 5 }
            } else if inc {
                2
            } else {
                1
            };
            let eo = elem_op(cl_ty as u32, strat)?;
            if eo == 0 {
                return Ok(());
            }
            let vcp = pg::ast_copy(na)?;
            let bv = if sd == 0 { rd.lo } else { rd.hi };
            let clause = range_clause(required_node(&vcp)?, eo, cl_ty, cl_co, cl_tm as i64, bv, &ti)?;
            cd = pg::append(cd, clause.as_ptr().cast())?;
        }
        cls = pg::append(cls, cd)?;
        let arm = if !cd.is_null() { pg::ast_make_and(cd)? } else { pg::bool_const(1, 0)? };
        uc = pg::append(uc, arm)?;
    }
    let mut tg = -1.0f64;
    if !rs.is_null() && !uc.is_null() {
        let orc = pg::ast_make_or(uc)?;
        let l1 = pg::list1(orc)?;
        if pg::ast_implied(l1, rs, 0)? != 0 {
            let r0 = if list_length(rs.cast()) == 1 { list_node(rs.cast(), 0) } else { ptr::null_mut() };
            let r0_or = if !r0.is_null() { child!(&r0, RestrictInfo, orclause).as_ptr() } else { ptr::null_mut() };
            let mut sm = !r0_or.is_null();
            if sm {
                let _ = pg::ast_fix_ops(orc)?;
                sm = pg::ast_equal(child!(&r0.cast(), RestrictInfo, clause).as_ptr(), orc)? != 0;
                if sm {
                    let arms = child!(&r0_or, BoolExpr, args).as_ptr();
                    for arm in crate::plan::host::client::list_ptrs(arms) {
                        if pg::ast_is_and(arm) == 0 {
                            sm = false;
                        }
                    }
                }
            }
            let ov = sel(if sm { rs } else { l1 })?;
            if ov > 0.0 {
                let mut al = 0.0f64;
                if sm {
                    let arms = child!(&r0_or, BoolExpr, args).as_ptr();
                    for arm in crate::plan::host::client::list_ptrs(arms) {
                        al += sel(child!(&arm, BoolExpr, args).as_ptr())?;
                    }
                } else {
                    for clause in crate::plan::host::client::list_ptrs(cls) {
                        al += sel(clause)?;
                    }
                }
                tg = (al / ov).max(1.0);
            }
        }
    }
    if tg < 0.0 {
        tg = 0.0;
        for cd in crate::plan::host::client::list_ptrs(cls) {
            let cp = pg::copy_list(rs)?;
            let cat = pg::concat(cp, cd)?;
            tg += (sel(cat)? / bs).min(1.0);
        }
    }
    let ns_val = (tg / nrgs as f64).max(0.0);
    crate::plan::fields::write_fields!(ri, norm_selec = ns_val, outer_selec = ns_val);
    Ok(())
}
unsafe extern "C" {
    fn sift_ap_card_zone(stats: *const c_void, leaf: u32, column: u32, out: &mut [u64; 4]);
}
/// The rows that are null, the flags, and the lowest and highest value of `column` in the sample of `leaf`.
pub(crate) fn range_stats(stats: CardStatsView<'_>, leaf: u32, column: u32) -> (u64, u64, i64, i64) {
    let mut out = [0u64; 4];
    // SAFETY: `stats` is the live view of the statistics.
    unsafe { sift_ap_card_zone(stats.as_ptr().cast(), leaf, column, &mut out) };
    (out[0], out[1], out[2] as i64, out[3] as i64)
}
pub(crate) fn range_bound(
    r: PgRef<'_, sys::Node>,
    ft: u64,
) -> Result<Option<Option<(i64, i64)>>, sift_host::SiftError> {
    let r = r.as_ptr().cast::<PgNode>();
    let r_const = crate::pg::planner_node::<pg_type::Const>(&r);
    let rty = r_const.map(|v| v.consttype()).unwrap_or_default() as u64;
    let rnl = u64::from(r_const.map(|v| v.constisnull()).unwrap_or_default());
    let rv = r_const.map(|v| v.constvalue()).unwrap_or_default() as u64;
    let tc = pg::type_cache(rty, 0x800)?;
    if tc.element_type != ft {
        return Ok(None);
    }
    if rnl != 0 {
        return Ok(Some(None));
    }
    let rd = pg::range_bounds(rty, rv)?;
    if (rd.flags & 1) != 0 {
        return Ok(Some(None));
    }
    let (li, linc, hi_inf, hinc) =
        ((rd.flags & 2) != 0, (rd.flags & 4) != 0, (rd.flags & 8) != 0, (rd.flags & 16) != 0);
    let mut lv = if li { i64::MIN } else { rd.lo as i64 };
    let mut hv = if hi_inf { i64::MAX } else { rd.hi as i64 };
    if (!li && !linc && lv == i64::MAX) || (!hi_inf && !hinc && hv == i64::MIN) {
        return Ok(Some(None));
    }
    if !li && !linc {
        lv += 1;
    }
    if !hi_inf && !hinc {
        hv -= 1;
    }
    Ok(Some((lv <= hv).then_some((lv, hv))))
}
pub(crate) fn merge_clause<'a>(
    rt: crate::pg::PlanRootOpt<'a>,
    cl: PgRef<'a, sys::Var>,
    intervals: &[SiftRsInterval],
) -> Result<PgListRef<'a, sys::Node>, sift_host::SiftError> {
    let rt = rt.as_ptr().cast();
    let cl = cl.as_ptr().cast::<PgNode>();
    let cl_var = crate::pg::planner_node::<pg_type::Var>(&cl);
    let vt = cl_var.map(|v| v.vartype()).unwrap_or_default() as u64;
    let vm = cl_var.map(|v| v.vartypmod()).unwrap_or_default() as u64;
    let vc = cl_var.map(|v| v.varcollid()).unwrap_or_default() as u64;
    let (ge, le) = (elem_op(vt as u32, 4)?, elem_op(vt as u32, 2)?);
    if ge == 0 || le == 0 {
        return Ok(PgListRef::NIL);
    }
    let ti = pg::type_layout(vt as u32)?;
    let mut uc = ptr::null_mut();
    for &SiftRsInterval { lo, hi } in intervals {
        let mut cd = ptr::null_mut();
        for (cond, opno, val) in [(lo > i64::MIN, ge, lo), (hi < i64::MAX, le, hi)] {
            if !cond {
                continue;
            }
            let d = sift_abi::datum::from_int(vt as u32, val) as u64;
            let vcp = pg::ast_copy(cl)?;
            let clause = range_clause(required_node(&vcp)?, opno, vt, vc, vm as i64, d, &ti)?;
            cd = pg::append(cd, clause.as_ptr().cast())?;
        }
        let arm = if cd.is_null() {
            pg::bool_const(1, 0)?
        } else if list_length(cd.cast()) == 1 {
            list_node(cd.cast(), 0).cast()
        } else {
            pg::ast_make_and(cd)?
        };
        uc = pg::append(uc, arm)?;
    }
    let mut rf = ptr::null_mut();
    if !uc.is_null() {
        let top = if list_length(uc.cast()) == 1 { list_node(uc.cast(), 0).cast() } else { pg::ast_make_or(uc)? };
        let im = pg::ast_ands_implicit(top)?;
        for item in crate::plan::host::client::list_ptrs((im).cast()) {
            let sr = pg::restrict_info(rt, item)?;
            rf = pg::append(rf, sr)?;
        }
    }
    Ok(unsafe { PgListRef::from_raw(rf.cast()) })
}
pub(crate) enum RangeIndexHit {
    None,
    Sample { leaf: u32, lo: i64, hi: i64 },
    Share(f64),
}
pub(crate) fn range_index(
    rt: crate::pg::PlanRootOpt<'_>,
    rl: crate::pg::PlanRelOpt<'_>,
    ix: crate::pg::PlanIndexOpt<'_>,
    xd: &sift_pg_agg_abi::agg::CSiftAggXDim,
    vw: Option<CardStatsView<'_>>,
    granules: f64,
) -> Result<RangeIndexHit, sift_host::SiftError> {
    let rt = rt.as_ptr().cast::<PgNode>();
    let rl = rl.as_ptr().cast::<PgNode>();
    let Some(vw) = vw else { return Ok(RangeIndexHit::None) };
    let ix = ix.as_ptr().cast::<PgNode>();
    let la = if !ix.is_null() && granules > 1.0 {
        unsafe { sift_agg_lead_heap_att(PgRef::from_raw(ix.cast())) }? as i64
    } else {
        0
    };
    if la <= 0 {
        return Ok(RangeIndexHit::None);
    }
    let nsamp = vw.get().n_sample;
    let tgran = vw.get().total_granules;
    let vw_ncols = u64::from(vw.get().ncols);
    if nsamp == 0 && tgran == 0 {
        return Ok(RangeIndexHit::None);
    }
    let ix_nc = field!(&ix, IndexOptInfo, ncolumns) as u64;
    let ix_ik = crate::pg::planner_node::<pg_type::IndexOptInfo>(&ix)
        .map_or(core::ptr::null_mut(), |v| v.indexkeys().cast::<sift_abi::PgNode>());
    let rl_rel_opt_info = crate::pg::planner_node::<pg_type::RelOptInfo>(&rl);
    let rl_id = rl_rel_opt_info.map(|v| v.relid()).unwrap_or_default() as u64;
    let rl_eci = rl_rel_opt_info.and_then(|v| Child::node_opt(v.eclass_indexes())).as_ptr();
    let rt_planner_info = crate::pg::planner_node::<pg_type::PlannerInfo>(&rt);
    let ecs = rt_planner_info.and_then(|v| Child::node_opt(v.eq_classes())).as_ptr();
    let sras = rt_planner_info.map(|v| v.simple_rel_array_size()).unwrap_or_default() as u64;
    let srtes = crate::pg::planner_node::<pg_type::PlannerInfo>(&rt)
        .map_or(core::ptr::null_mut(), |v| v.simple_rte_array().cast::<sift_abi::PgNode>());
    let srels = crate::pg::planner_node::<pg_type::PlannerInfo>(&rt)
        .map_or(core::ptr::null_mut(), |v| v.simple_rel_array().cast::<sift_abi::PgNode>());
    for k in 0..xd.nkeys as usize {
        let fsrc = xd.fsrc[k];
        let kx = xd.kx[k];
        let fatt = i64::from(xd.fatt[k]);
        if fsrc != 0
            || kx != 0
            || fatt <= 0
            || fatt > ix_nc as i64
            || arr_rw(ix_ik, 4, (fatt - 1) as u64, false, 1) as i64 != la
        {
            continue;
        }
        let lf = unsafe { pg_try_call(|| (sift_agg_card_leaf(ix.cast(), ((fatt - 1) as u64) as i32)) as i64 as u64) }?
            as i64;
        if lf < 0 || lf as u64 >= vw_ncols {
            continue;
        }
        let mut eci = -1i64;
        loop {
            eci = crate::plan::host::client::bitmap(rl_eci.cast()).next((eci) as i32) as u64 as i64;
            if eci < 0 {
                break;
            }
            let ec = list_node(ecs.cast(), eci);
            let ms = child!(&ec, EquivalenceClass, ec_members).as_ptr();
            let mut hc = false;
            for em in crate::plan::host::client::list_ptrs(ms) {
                let (_, vt, _, _, v) = node_tags(child!(&em, EquivalenceMember, em_expr).as_ptr(), true);
                if vt == 6 && read::var_levelsup(v) == 0 && read::var_no(v) == rl_id && read::var_attno(v) as i64 == la
                {
                    hc = true;
                }
            }
            if !hc {
                continue;
            }
            for em in crate::plan::host::client::list_ptrs(ms) {
                let (_, vt, _, _, ot) = node_tags(child!(&em, EquivalenceMember, em_expr).as_ptr(), true);
                if vt != 6 || read::var_levelsup(ot) != 0 {
                    continue;
                }
                let ot_var = crate::pg::planner_node::<pg_type::Var>(&ot);
                let ono = ot_var.map(|v| v.varno()).unwrap_or_default() as u64;
                let oatt = ot_var.map(|v| v.varattno()).unwrap_or_default() as u64;
                if ono == rl_id || ono == 0 || ono as i64 >= sras as i64 {
                    continue;
                }
                let ore = unsafe { *srtes.cast::<*mut PgNode>().add(ono as usize) };
                let (mut qs, mut qr, mut qa) = (ptr::null_mut(), ono, oatt);
                if !ore.is_null() {
                    let ork = read::rte_kind(planner_node(&ore));
                    if ork == 0 {
                        let orel = unsafe { *srels.cast::<*mut PgNode>().add(ono as usize) };
                        if !orel.is_null() {
                            qs = child!(&orel, RelOptInfo, baserestrictinfo).as_ptr();
                        }
                    } else if ork == 6 {
                        let bd = crate::plan::pb::cost::cte_root_rs(
                            unsafe { PgRef::from_raw(rt.cast()) },
                            planner_node(&ore.cast()),
                        )
                        .as_ptr()
                        .cast::<PgNode>();
                        if !bd.is_null() {
                            let bq = read::planner_parse(planner_node(&bd)).cast::<c_void>();
                            let bjt = child!(&bq.cast(), Query, jointree).as_ptr();
                            let btl = child!(&bq.cast(), Query, target_list).as_ptr();
                            let bq_q =
                                if !bjt.is_null() { child!(&bjt, FromExpr, quals).as_ptr() } else { ptr::null_mut() };
                            if !bq_q.is_null() && (oatt as i64) >= 1 && (oatt as i64) <= list_length(btl.cast()) as i64
                            {
                                let te = list_node(btl.cast(), oatt as i64 - 1);
                                let (_, ct, _, _, cv) = node_tags(read::tle_expr(planner_node(&te)).cast(), true);
                                if ct == 6 && read::var_levelsup(cv) == 0 {
                                    qr = read::var_no(cv);
                                    qa = read::var_attno(cv);
                                    qs = if node_tags(bq_q, false).1 == 20 { bq_q } else { pg::list1(bq_q)? };
                                }
                            }
                        }
                    }
                }
                let (mut hl, mut hh, mut lo, mut hi) = (false, false, 0i64, 0i64);
                for nd in crate::plan::host::client::list_ptrs(qs) {
                    let cl = if node_tags(nd, false).1 == 42 { child!(&nd, RestrictInfo, clause).as_ptr() } else { nd };
                    let arms = if node_tags(cl, false).1 == 12 && field!(&cl, BoolExpr, boolop.0) as u64 == 0 {
                        child!(&cl, BoolExpr, args).as_ptr()
                    } else {
                        pg::list1(cl)?
                    };
                    for am in crate::plan::host::client::list_ptrs(arms) {
                        if node_tags(am, false).1 != 9 {
                            continue;
                        }
                        let oargs = planner_operator(&am)
                            .map_or(core::ptr::null_mut(), |v| v.args().as_ptr().cast::<sift_abi::PgNode>());
                        let mut on = planner_operator(&am).map_or(0, |v| v.opno() as u64);
                        if list_length(oargs.cast()) != 2 {
                            continue;
                        }
                        let (a0, a1) = (list_node(oargs.cast(), 0).cast(), list_node(oargs.cast(), 1).cast());
                        let (_, mut vt, _, _, mut v) = node_tags(a0, true);
                        let mut kn = a1;
                        if vt != 6 || read::var_levelsup(v) != 0 || read::var_no(v) != qr || read::var_attno(v) != qa {
                            let (_, vt2, _, _, v2) = node_tags(a1, true);
                            vt = vt2;
                            v = v2;
                            kn = a0;
                            let oa = pg::operator_info(on)?;
                            on = oa.commutator;
                        }
                        let (_, kt, _, _, kc) = node_tags(kn, true);
                        if vt != 6
                            || read::var_levelsup(v) != 0
                            || read::var_no(v) != qr
                            || read::var_attno(v) != qa
                            || kt != 7
                            || read::const_isnull(planner_node(&kc)) != 0
                            || on == 0
                        {
                            continue;
                        }
                        let kc_const = crate::pg::planner_node::<pg_type::Const>(&kc);
                        let kty = kc_const.map(|v| v.consttype()).unwrap_or_default() as u64;
                        let kval = kc_const.map(|v| v.constvalue()).unwrap_or_default() as u64;
                        if !matches!(kty, 21 | 23 | 20) {
                            continue;
                        }
                        let cv = if kty == 21 {
                            kval as i16 as i64
                        } else if kty == 23 {
                            kval as i32 as i64
                        } else {
                            kval as i64
                        };
                        let vty = read::var_type(v) as u32;
                        let st = if on == elem_op(vty, 3)? {
                            3
                        } else if on == elem_op(vty, 4)? {
                            4
                        } else if on == elem_op(vty, 5)? {
                            5
                        } else if on == elem_op(vty, 2)? {
                            2
                        } else if on == elem_op(vty, 1)? {
                            1
                        } else {
                            0
                        };
                        match st {
                            3 => {
                                hl = true;
                                hh = true;
                                lo = cv;
                                hi = cv;
                            }
                            4 | 5 => {
                                let b = cv + i64::from(st == 5);
                                if !hl || b > lo {
                                    lo = b;
                                }
                                hl = true;
                            }
                            2 | 1 => {
                                let b = cv - i64::from(st == 1);
                                if !hh || b < hi {
                                    hi = b;
                                }
                                hh = true;
                            }
                            _ => {}
                        }
                    }
                }
                if !hl && !hh {
                    continue;
                }
                let (fl, fh) = (if hl { lo } else { i64::MIN }, if hh { hi } else { i64::MAX });
                if nsamp > 0 {
                    return Ok(RangeIndexHit::Sample { leaf: lf as u32, lo: fl, hi: fh });
                }
                if let Some(column) = vw.leaf_stats(lf as i32)? {
                    let (cflags, mn, mx, ov_raw) =
                        (column.flags, column.min_i64, column.max_i64, column.zone_overlap_ratio);
                    if (cflags & 1) != 0 && mx >= mn {
                        let sp = (mx as f64) - (mn as f64);
                        let c0 = (fl as f64).max(mn as f64);
                        let c1 = (fh as f64).min(mx as f64);
                        let rs = if c1 >= c0 { ((c1 - c0 + 1.0) / (sp + 1.0)).min(1.0) } else { 0.0 };
                        let ov = ov_raw.clamp(0.0, 1.0);
                        let v = (ov + (1.0 - ov) * rs).max(1.0 / granules.max(1.0)).min(1.0);
                        return Ok(RangeIndexHit::Share(v));
                    }
                }
            }
        }
    }
    Ok(RangeIndexHit::None)
}
fn range_clause<'a>(
    var: PgRef<'a, sys::Node>,
    op: u64,
    ty: u64,
    coll: u64,
    typmod: i64,
    value: u64,
    info: &pg::ApTypeLayout,
) -> Result<PgRef<'a, sys::Node>, SiftError> {
    let bound = pg::make_const(ty, typmod, coll, info.len, value, 0, info.byval)?;
    unsafe { sift_pg_base::pg::planner::live(pg::make_op(op, 16, 0, var.as_ptr().cast(), bound, 0, coll, 0)?) }
}
use crate::pg::planner_operator;
use crate::pg::required_node;
use crate::plan::fields::Child;
use crate::plan::fields::child;
use crate::plan::fields::field;

use sift_pg_sys::pg as pg_type;
