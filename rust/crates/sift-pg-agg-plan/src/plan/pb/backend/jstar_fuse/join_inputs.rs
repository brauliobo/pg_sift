use super::*;
use crate::ile::safety;
use crate::ile::safety::rinfos_may_raise_impl;
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::{host_op, new_node};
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
    let root = rt.ok_or_else(|| SiftError::invariant("the planner has no such object"))?;
    let pp = p.as_ptr().cast::<PgNode>();
    let (tag, _, _, pt, _) = node_tags(pp, false);
    let wi = p.whole_input();
    if tag == sift_pg_sys::pg::NodeTag::T_CustomPath.0 as u32
        && fd_ptr(pp, FD_CUSTOMPATH_METHODS) == crate::plan::host::join::join_cb(25)?
    {
        return Ok(BlockingStep::No);
    }
    if let Some(child) = wi {
        return Ok(BlockingStep::Recurse(Some(child), join_whole_input_block(root, p, nb)?));
    }
    if crate::plan::host::join::complex::tail::path_info(pp)?[0] & 0x100 != 0 {
        let pr = crate::plan::host::inlines::sift_agg_join_rels_of(pp);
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
        if pt == 13 && !crate::plan::host::inlines::sift_agg_join_hash_outer_first(pp) {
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
        let blk = !crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(pp)?;
        return Ok(BlockingStep::Recurse(jp.outerjoinpath(), blk));
    }
    Ok(BlockingStep::No)
}
pub(crate) fn owned_paths<'a>(
    root: RootOpt<'a>,
    output: &'a RelationPaths<'_>,
) -> Result<(PgListRef<'a, sys::Node>, bool), SiftError> {
    let root = root.ok_or_else(|| SiftError::invariant("the planner has no such object"))?;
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
        if safety::planned_expr_may_raise_after_impl(root, crate::pg::planner_node(&probe.cast_mut().cast()), quals)? {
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
    Ok((rinfos_may_raise_impl(crate::pg::planner_list(&dim.on.cast()))?
        && safety::planned_clauses_raise(root, crate::pg::planner_list(&dim.on.cast()))?)
        || probes_raise(root, dim, quals)?)
}
pub(crate) fn element_column(shape: NodeOpt<'_>) -> Result<bool, SiftError> {
    let shape = shape.as_ptr();
    let el = fd_get(shape, FD_SIFTAGGJOINSHAPE_ELEM_LEFT);
    let elem = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_ELEM);
    let resid = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_RESID);
    let bri = fd_ptr(elem, FD_RELOPTINFO_BASERESTRICTINFO);
    let ok = !(el != 0 && !bri.is_null());
    if ok {
        let nw = pg::concat_unique(resid, bri)?;
        fd_set_ptr(shape, FD_SIFTAGGJOINSHAPE_RESID, nw);
    }
    Ok(ok)
}
pub(crate) fn coercion<'a>(n: NodeOpt<'a>) -> (NodeOpt<'a>, bool, u8) {
    let n = n.as_ptr();
    let (inner, present, kind) = if node_tags(n, false).1 == 13 {
        (fd_ptr(n, FD_BOOLEANTEST_ARG), true, fd_get(n, FD_BOOLEANTEST_BOOLTESTTYPE) as u8)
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
    let p = p.as_ptr();
    let fl = flags.as_ptr().cast::<PgNode>();
    if ps == 1 || flags.is_empty() {
        *rs = rest;
        return Ok(unsafe { PgRef::from_raw(fl) });
    }
    if rest.is_some() {
        *rs = None;
        return Ok(None);
    }
    let dc = unnest_path_doc_impl(c)?.as_ptr().cast();
    let rel_nn = fd_ptr(field_pointer(p, FD_AGGPLAN_REL), FD_RELOPTINFO_NOTNULLATTNUMS);
    let nb = node_tags(dc, false).1 != 6
        || !crate::plan::host::client::bitmap(rel_nn.cast()).member((read::var_attno(dc) as i64) as i32);
    let mut ar = ptr::null_mut();
    for flag in flags.iter().flatten() {
        let f = flag.as_ptr().cast();
        let opno = fd_get(f, FD_OPEXPR_OPNO);
        let fargs = fd_ptr(f, FD_OPEXPR_ARGS);
        let fa0 = list_node(fargs.cast(), 0).cast();
        let bf = pg::bool_const(0, 0)?;
        let eqf = pg::make_op(opno, 16, 0, fa0, bf, 0, 0, 0)?;
        let nt = make_null_test(crate::pg::required_node(&fa0)?, 0)?;
        let l2 = pg::list2(eqf, nt.as_ptr().cast())?;
        ar = pg::append(ar, pg::bool_expr(1, l2, -1)?)?;
    }
    let index_test = |nt| {
        let plan = unsafe { p.cast::<crate::plan::abi::rewrite::CAggPlan>().as_ref() }
            .ok_or_else(|| SiftError::invalid("sift: missing join plan"))?;
        index_qual_impl(plan, crate::plan::join::pg::u64_p(nt)).map(|q| q.as_ptr())
    };
    let out = if ps == 6 {
        pg::list1(pg::ast_make_or(ar)?)?
    } else if ps == 2 {
        let orc = pg::ast_make_or(ar)?;
        if !nb {
            pg::list1(orc)?
        } else {
            let nt = make_null_test(crate::pg::required_node(&dc)?, 1)?;
            let q = index_test(nt.as_ptr().cast::<PgNode>())?;
            if !q.is_null() { pg::list2(orc, q)? } else { ptr::null_mut() }
        }
    } else if ps == 5 {
        let ws = fd_get(p, FD_AGGPLAN_IN_FILTER);
        fd_set(p, FD_AGGPLAN_IN_FILTER, 1);
        let q = if nb {
            let nt = make_null_test(crate::pg::required_node(&dc)?, 0)?;
            index_test(nt.as_ptr().cast::<PgNode>())?
        } else {
            ptr::null_mut()
        };
        fd_set(p, FD_AGGPLAN_IN_FILTER, ws);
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
    let p = p.as_ptr();
    let pt = unnest_path_members_inner(c, &mut rs)?;
    let op0 = list_node(pt.as_ptr().cast(), 0);
    let op1 = list_node(read::op_args(op0).cast(), 0);
    let dc = list_node(read::op_args(op1).cast(), 0);
    let lst = if rs.is_some() { pg::append(pt.as_ptr(), rs.as_ptr())? } else { pt.as_ptr() };
    let hd = new_node(
        10,
        [
            (FD_BOOLEANTEST_ARG, pg::ast_ands_explicit(lst)? as usize as u64),
            (FD_BOOLEANTEST_BOOLTESTTYPE, 0),
            (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
        ],
    )?;
    let rel_nn = fd_ptr(field_pointer(p, FD_AGGPLAN_REL), FD_RELOPTINFO_NOTNULLATTNUMS);
    let res = if node_tags(dc.cast(), false).1 == 6
        && crate::plan::host::client::bitmap(rel_nn.cast()).member((read::var_attno(dc) as i64) as i32)
    {
        hd
    } else {
        let nd = pg::make_or_copy(12, ptr::null_mut())?;
        let nc = pg::null_const(16, -1, 0)?;
        let dc = dc.cast();
        let nt = make_null_test(crate::pg::required_node(&dc)?, 0)?;
        fd_set_ptr(nd, FD_CASEWHEN_EXPR, nt.as_ptr());
        fd_set_ptr(nd, FD_CASEWHEN_RESULT, nc);
        fd_set(nd, FD_CASEWHEN_LOCATION, (-1i64) as u64);
        let vl = pg::make_or_copy(11, ptr::null_mut())?;
        fd_set(vl, FD_CASEEXPR_CASETYPE, 16);
        fd_set_ptr(vl, FD_CASEEXPR_ARGS, pg::list1(nd)?);
        fd_set_ptr(vl, FD_CASEEXPR_DEFRESULT, hd);
        fd_set(vl, FD_CASEEXPR_LOCATION, (-1i64) as u64);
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
    bridge::init_equal_key(crate::pg::opt_abi(Some(key)), column, collation, procedure, dc)?;
    Ok(())
}
pub(crate) fn planned_var<'a>(
    ps: Option<PgRef<'a, sys::PlanState>>,
    v: Option<PgRef<'a, sys::Var>>,
) -> Option<PgRef<'a, sys::Var>> {
    let v_ref = v?;
    let pl = field_pointer(ps.as_ptr().cast(), FD_PLANSTATE_PLAN);
    let idx_var = sift_pg_sys::pg_layout().index_var as u32;
    if node_tags(pl, false).2 == 19 && v_ref.varno() as u32 == idx_var {
        let te = pg::ast_tle_by_resno(field_pointer(pl, FD_INDEXONLYSCAN_INDEXTLIST), i64::from(v_ref.varattno()));
        if !te.is_null() {
            let (_, tg, _, _, e) = node_tags(read::tle_expr(crate::pg::planner_node(&te)).cast_const().cast(), true);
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
    let lz = lz.as_ptr();
    let ci = fd_get(lz, FD_SIFTSTARLAZY_CLOSE_INDEX);
    let oix = fd_ptr(lz, FD_SIFTSTARLAZY_INDEX);
    if ci != 0 && !oix.is_null() {
        pg::index_close(oix, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    }
    let nkeys = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NKEYS) as usize;
    let nc = nc as usize;
    unsafe {
        sift_pg_base::guard::copy_opt(
            ic.as_ptr().cast::<u8>(),
            fd_addr(lz, FD_SIFTSTARLAZY_IDX_COL).cast::<u8>(),
            nkeys * 2,
        );
        sift_pg_base::guard::copy_opt(
            ep.as_ptr().cast::<u8>(),
            fd_addr(lz, FD_SIFTSTARLAZY_KEY_EQ_PROC).cast::<u8>(),
            nkeys * 4,
        );
        if nc > 0 {
            sift_pg_base::guard::copy_opt(
                cs.as_ptr().cast::<u8>(),
                fd_addr(lz, FD_SIFTSTARLAZY_CONST_SKEY).cast::<u8>(),
                nc * 72,
            ); // sizeof(ScanKeyData) = 72
        }
    }
    fd_set(lz, FD_SIFTSTARLAZY_SPEC_NCONST, nc as u64);
    fd_set_ptr(lz, FD_SIFTSTARLAZY_INDEX, ix.as_ptr());
    fd_set(lz, FD_SIFTSTARLAZY_CLOSE_INDEX, 1);
    fd_set(lz, FD_SIFTSTARLAZY_SPEC_DIR, dir as u64);
    Ok(())
}
pub(crate) fn has_tests(plan: NodeOpt<'_>) -> bool {
    fd_get(plan.as_ptr(), FD_AGGPLAN_TESTS) != 0
}
