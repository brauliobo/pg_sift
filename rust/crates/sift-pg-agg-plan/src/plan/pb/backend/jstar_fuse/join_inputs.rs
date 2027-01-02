use super::*;
use crate::ile::safety;
use crate::ile::safety::rinfos_may_raise_impl;
use crate::pg::{NodeOpt, opt_abi, planner_list, planner_node, required_node};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::host::client::list_node;
use crate::plan::host::inlines::host_op;
use crate::plan::host::pg;
use crate::plan::host::pg::RelationPaths;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg as sys;

type RootOpt<'a> = Option<PgRef<'a, sys::PlannerInfo>>;

pub(crate) enum BlockingStep<'a> {
    No,
    Yes,
    Recurse(Option<PgRef<'a, sys::Path>>, bool),
}
pub(crate) fn blocking_path<'a>(
    rt: RootOpt<'a>,
    p: PgRef<'a, sys::Path>,
    dr: PgSet<'a>,
    nb: bool,
) -> Result<BlockingStep<'a>, SiftError> {
    // SAFETY: `rt` is a live `PlannerInfo` pointer if present.
    let root = unsafe { sift_pg_base::pg::planner::live(rt.as_ptr()) }?;
    let pp = p.as_ptr().cast::<PgNode>();
    let (tag, _, _, pt, _) = node_tags(pp, false);
    let wi = p.whole_input();
    if tag == sift_pg_sys::pg::NodeTag::T_CustomPath.0 as u32
        && planner_node::<pg_type::CustomPath>(&pp)
            .map_or(core::ptr::null_mut(), |v| v.methods().cast_mut().cast::<sift_abi::PgNode>())
            == crate::plan::host::join::join_cb(25)?
    {
        return Ok(BlockingStep::No);
    }
    if let Some(child) = wi {
        return Ok(BlockingStep::Recurse(Some(child), join_whole_input_block(root, p, nb)?));
    }
    if crate::plan::host::join::complex::tail::path_info(planner_node(&pp.cast()))?[0] & 0x100 != 0 {
        let pr = crate::plan::host::inlines::sift_agg_join_rels_of(planner_node(&pp.cast())).as_ptr().cast::<PgNode>();
        let ok = crate::plan::host::client::bitmap(pr.cast())
            .equals(crate::plan::host::client::bitmap(dr.as_ptr().cast()))
            && (!nb || join_subquery_blocking(root, p)?);
        return Ok(if ok { BlockingStep::Yes } else { BlockingStep::No });
    }
    if matches!(pt, 11 | 13)
        && let Some(jp) = p.cast::<sys::JoinPath>()
    {
        let ou = jp.outerjoinpath();
        let inn = jp.innerjoinpath();
        let jri = jp.joinrestrictinfo();
        let jt = u64::from(jp.jointype().0);
        if pt == 13 && !crate::plan::host::inlines::sift_agg_join_hash_outer_first(planner_node(&pp.cast())) {
            return Ok(BlockingStep::Recurse(inn, false));
        }
        let blk = (pt == 13 && !crate::plan::host::inlines::sift_agg_join_keeps_side(jt, true))
            || nb
            || join_path_raises(root, inn, jri)?;
        return Ok(BlockingStep::Recurse(ou, blk));
    }
    if pt == 12
        && let Some(jp) = p.cast::<sys::JoinPath>()
    {
        let blk = !crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(planner_node(&pp.cast()))?;
        return Ok(BlockingStep::Recurse(jp.outerjoinpath(), blk));
    }
    Ok(BlockingStep::No)
}
pub(crate) fn owned_paths<'a>(
    root: RootOpt<'a>,
    output: &'a RelationPaths<'_>,
) -> Result<(PgListRef<'a, sys::Node>, bool), SiftError> {
    // SAFETY: `root` is a live `PlannerInfo` pointer if present.
    let root = unsafe { sift_pg_base::pg::planner::live(root.as_ptr()) }?;
    join_own_paths(root, output)
}
pub(crate) fn probe_quals<'a>(
    root: PgRef<'a, sys::PlannerInfo>,
    shape: &'a crate::plan::abi::join::CSiftAggJoinShape,
) -> Result<Option<PgRef<'a, sys::Node>>, SiftError> {
    let mut quals = match root.parse().and_then(|q| q.jointree()).and_then(|tree| tree.quals()) {
        Some(q) => pg::copy_list(pg::ast_ands_implicit(q.as_ptr().cast())?)?,
        None => ptr::null_mut(),
    };
    // SAFETY: the fact relation belongs to the live shape.
    let fact = unsafe { PgRef::<sys::RelOptInfo>::from_raw(shape.fact.cast()) };
    if let Some(rel) = fact.filter(|r| !r.baserestrictinfo().is_empty()) {
        quals = pg::concat(quals, pg::ast_actual_clauses(rel.baserestrictinfo().as_ptr().cast(), 0)?)?;
    }
    if quals.is_null() {
        return Ok(None);
    }
    // SAFETY: PostgreSQL built this conjunction in the current planner context.
    Ok(unsafe { PgRef::from_raw(pg::ast_ands_explicit(quals)?.cast()) })
}
pub(crate) fn probes_raise(
    root: PgRef<'_, sys::PlannerInfo>,
    dim: &crate::plan::abi::join::CSiftAggJoinDim,
    quals: Option<PgRef<'_, sys::Node>>,
) -> Result<bool, SiftError> {
    for probe in dim.probe.iter().take(dim.nkeys as usize) {
        if safety::planned_expr_may_raise_after_impl(root, planner_node(&probe.cast_mut().cast()), quals)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn dimension_quals(
    root: PgRef<'_, sys::PlannerInfo>,
    dim: &crate::plan::abi::join::CSiftAggJoinDim,
    quals: Option<PgRef<'_, sys::Node>>,
) -> Result<bool, SiftError> {
    Ok((rinfos_may_raise_impl(planner_list(&dim.on.cast()))?
        && safety::planned_clauses_raise(root, planner_list(&dim.on.cast()))?)
        || probes_raise(root, dim, quals)?)
}
pub(crate) fn element_column(shape: NodeOpt<'_>) -> Result<bool, SiftError> {
    let shape = unsafe { &mut *shape.as_ptr().cast::<crate::plan::abi::join::CSiftAggJoinShape>() };
    let elem = shape.elem.cast();
    let bri = child!(&elem, RelOptInfo, baserestrictinfo);
    if shape.elem_left && bri.is_some() {
        return Ok(false);
    }
    shape.resid = pg::concat_unique(shape.resid.cast(), bri.as_ptr())?.cast();
    Ok(true)
}
pub(crate) fn coercion<'a>(n: NodeOpt<'a>) -> (NodeOpt<'a>, bool, u8) {
    let n = n.as_ptr();
    let (inner, present, kind) = if node_tags(n, false).1 == 13 {
        (child!(&n, BooleanTest, arg).as_ptr(), true, field!(&n, BooleanTest, booltesttype.0) as u8)
    } else if pg::ast_is_not(n) != 0 {
        (pg::ast_not_arg(n), false, 0)
    } else {
        (ptr::null_mut(), false, 0)
    };
    // SAFETY: `inner` is null or a live child PG node.
    (unsafe { PgRef::from_raw(inner) }, present, kind)
}
pub(crate) fn join_passes<'a>(
    p: NodeOpt<'a>,
    c: NodeOpt<'a>,
    rs: &mut NodeOpt<'a>,
    ps: u32,
) -> Result<NodeOpt<'a>, SiftError> {
    let (flags, rest) = member_flags(p, c)?;
    let plan = unsafe { &mut *p.as_ptr().cast::<CAggPlan>() };
    let fl = flags.as_ptr().cast::<PgNode>();
    if ps == 1 || flags.is_empty() {
        *rs = rest;
        return Ok(crate::plan::fields::list_node(flags));
    }
    if rest.is_some() {
        *rs = None;
        return Ok(None);
    }
    let dc = unnest_path_doc_impl(c)?.as_ptr().cast();
    let rel_nn = plan.inputs().base.map(|r| r.notnullattnums()).unwrap_or_default();
    let nb = node_tags(dc, false).1 != 6 || !rel_nn.contains(read::var_attno(dc) as u32);
    let mut ar = ptr::null_mut();
    for flag in flags.iter().flatten() {
        let f = flag.as_ptr().cast();
        let opno = planner_operator(&f).map_or(0, |v| v.opno() as u64);
        let fargs =
            planner_operator(&f).map_or(core::ptr::null_mut(), |v| v.args().as_ptr().cast::<sift_abi::PgNode>());
        let fa0 = list_node(fargs.cast(), 0).cast();
        let bf = pg::bool_const(0, 0)?;
        let eqf = pg::make_op(opno, 16, 0, fa0, bf, 0, 0, 0)?;
        let nt = make_null_test(required_node(&fa0)?, 0)?;
        let l2 = pg::list2(eqf, nt.as_ptr().cast())?;
        ar = pg::append(ar, pg::bool_expr(1, l2, -1)?)?;
    }
    let index_test = |plan: &CAggPlan, nt| index_qual_impl(plan, crate::plan::join::pg::u64_p(nt)).map(|q| q.as_ptr());
    let out = if ps == 6 {
        pg::list1(pg::ast_make_or(ar)?)?
    } else if ps == 2 {
        let orc = pg::ast_make_or(ar)?;
        if !nb {
            pg::list1(orc)?
        } else {
            let nt = make_null_test(required_node(&dc)?, 1)?;
            let q = index_test(plan, nt.as_ptr().cast::<PgNode>())?;
            if !q.is_null() { pg::list2(orc, q)? } else { ptr::null_mut() }
        }
    } else if ps == 5 {
        let ws = core::mem::replace(&mut plan.in_filter, true);
        let q = if nb {
            let nt = make_null_test(required_node(&dc)?, 0)?;
            index_test(plan, nt.as_ptr().cast::<PgNode>())?
        } else {
            ptr::null_mut()
        };
        plan.in_filter = ws;
        if !nb {
            fl
        } else if !q.is_null() {
            let l2 = pg::list2(pg::ast_ands_explicit(fl)?, q)?;
            pg::list1(pg::ast_make_or(l2)?)?
        } else {
            ptr::null_mut()
        }
    } else {
        ptr::null_mut()
    };
    *rs = None;
    // SAFETY: `out` is NIL or a live PG `List`.
    Ok(unsafe { PgRef::from_raw(out) })
}
pub(crate) fn residuals<'a>(p: NodeOpt<'a>, c: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let mut rs = None;
    if member_flags(p, c)?.0.is_empty() {
        return Ok(None);
    }
    let plan = unsafe { &mut *p.as_ptr().cast::<CAggPlan>() };
    let pt = unnest_path_members_inner(c, &mut rs)?;
    let op0 = list_node(pt.as_ptr().cast(), 0);
    let op1 = list_node(read::op_args(op0).cast(), 0);
    let dc = list_node(read::op_args(op1).cast(), 0);
    let lst = if rs.is_some() { pg::append(pt.as_ptr(), rs.as_ptr())? } else { pt.as_ptr() };
    let hd = pg::make_or_copy(10, ptr::null_mut())?;
    set_fields!(
        hd,
        BooleanTest,
        arg = pg::ast_ands_explicit(lst)?.cast(),
        booltesttype = sys::BoolTestType(0),
        location = -1
    );
    let rel_nn = plan.inputs().base.map(|r| r.notnullattnums()).unwrap_or_default();
    let res = if node_tags(dc.cast(), false).1 == 6 && rel_nn.contains(read::var_attno(dc) as u32) {
        hd
    } else {
        let nd = pg::make_or_copy(12, ptr::null_mut())?;
        let nc = pg::null_const(16, -1, 0)?;
        let dc = dc.cast();
        let nt = make_null_test(required_node(&dc)?, 0)?;
        set_fields!(nd, CaseWhen, expr = nt.as_ptr().cast(), result = nc.cast(), location = (-1i64) as _);
        let vl = pg::make_or_copy(11, ptr::null_mut())?;
        set_fields!(
            vl,
            CaseExpr,
            casetype = 16,
            args = pg::list1(nd)?.cast(),
            defresult = hd.cast(),
            location = (-1i64) as _
        );
        vl
    };
    // SAFETY: `res` is a newly built live PG node.
    Ok(unsafe { PgRef::from_raw(res) })
}
pub(crate) fn index_column(index: NodeOpt<'_>, column: i32) -> Result<(i16, u32, u32), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    host_op!(ap, star_exec, u = [2], p = [index.as_ptr()], i = [2])?;
    let idx = column as u64;
    Ok((
        arr_rw(ap.state.cast(), 2, idx, false, 1) as i16,
        arr_rw(ap.output.cast(), 4, idx, false, 0) as u32,
        arr_rw(ap.context.cast(), 4, idx, false, 0) as u32,
    ))
}
pub(crate) fn scan_key(
    key: PgRef<'_, sys::ScanKeyData>,
    constant: PgRef<'_, sys::Const>,
    column: i64,
    procedure: u64,
    collation: u64,
) -> Result<(), SiftError> {
    let dc =
        pg::copy_datum(constant.constvalue() as u64, i64::from(constant.constbyval()), i64::from(constant.constlen()))?;
    bridge::init_equal_key(opt_abi(Some(key)), column, collation, procedure, dc)?;
    Ok(())
}
pub(crate) fn planned_var<'a>(
    ps: Option<PgRef<'a, sys::PlanState>>,
    v: Option<PgRef<'a, sys::Var>>,
) -> Option<PgRef<'a, sys::Var>> {
    let v_ref = v?;
    let pl = child!(&ps.as_ptr().cast(), PlanState, plan).as_ptr();
    let idx_var = sift_pg_sys::pg_layout().index_var as u32;
    if node_tags(pl, false).2 == 19 && v_ref.varno() as u32 == idx_var {
        let te = pg::ast_tle_by_resno(child!(&pl, IndexOnlyScan, indextlist).as_ptr(), i64::from(v_ref.varattno()));
        if !te.is_null() {
            let (_, tg, _, _, e) = node_tags(read::tle_expr(planner_node(&te)).cast_const().cast(), true);
            return (tg == 6).then(|| unsafe { PgRef::from_raw(e.cast()) }).flatten();
        }
        None
    } else {
        Some(v_ref)
    }
}
pub(crate) fn index_metadata<'a>(index: NodeOpt<'a>) -> Result<(i32, NodeOpt<'a>, NodeOpt<'a>), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    host_op!(ap, star_exec, u = [2], p = [index.as_ptr()], i = [2])?;
    // SAFETY: `ap.state` and `ap.context` are live index key/collation arrays.
    Ok(unsafe {
        ((ap.action & 0xFFFF_FFFF) as i32, PgRef::from_raw(ap.state.cast()), PgRef::from_raw(ap.context.cast()))
    })
}
pub(crate) fn lazy_index(
    lz: NodeOpt<'_>,
    ix: NodeOpt<'_>,
    ic: NodeOpt<'_>,
    ep: NodeOpt<'_>,
    cs: Option<PgRef<'_, sys::ScanKeyData>>,
    nc: i32,
    dir: i32,
) -> Result<(), SiftError> {
    unsafe {
        let lazy = &mut *lz.as_ptr().cast::<super::super::abi::LazyIndex>();
        if lazy.close_index && !lazy.index.is_null() {
            pg::index_close(lazy.index.cast(), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        }
        let n = lazy.spec.nkeys as usize;
        let count = nc as usize;
        lazy.idx_col[..n].copy_from_slice(crate::guard::opt_slice(ic.as_ptr().cast(), n));
        lazy.key_eq_proc[..n].copy_from_slice(crate::guard::opt_slice(ep.as_ptr().cast(), n));
        lazy.const_skey[..count].copy_from_slice(crate::guard::opt_slice(cs.as_ptr(), count));
        lazy.spec.nconst = nc;
        lazy.index = ix.as_ptr().cast();
        lazy.close_index = true;
        lazy.spec.dir = dir;
    }
    Ok(())
}
pub(crate) fn has_tests(plan: NodeOpt<'_>) -> bool {
    plan.is_some_and(|p| unsafe { !(*p.as_ptr().cast::<CAggPlan>()).tests.is_null() })
}

use crate::pg::planner_operator;

use crate::plan::fields::child;
use crate::plan::fields::field;
use crate::plan::fields::set_fields;

use sift_pg_sys::pg as pg_type;
