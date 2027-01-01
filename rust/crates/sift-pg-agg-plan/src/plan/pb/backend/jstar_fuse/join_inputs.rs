use super::*;
use crate::ile::safety;
use crate::ile::safety::rinfos_may_raise_impl;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::pg;
use sift_abi::PgNode;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type RootOpt<'a> = Option<PgRef<'a, sys::PlannerInfo>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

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
    let wi = crate::pg::node_ptr(crate::plan::host::join::subpath(pp, 0)?[0]);
    if tag == sift_pg_sys::pg::NodeTag::T_CustomPath.0 as u32
        && fd_ptr(pp, FD_CUSTOMPATH_METHODS) == crate::plan::host::join::join_cb(25)?
    {
        return Ok(BlockingStep::No);
    }
    if !wi.is_null() {
        let blk = join_whole_input_block(root, p, nb)?;
        // SAFETY: `wi` is a live child `Path` returned by `join::subpath`.
        return Ok(BlockingStep::Recurse(unsafe { PgRef::from_raw(wi.cast()) }, blk));
    }
    if crate::plan::host::join::complex::tail::path_info(pp)?[0] & 0x100 != 0 {
        let pr = crate::plan::host::inlines::sift_agg_join_rels_of(pp);
        let ok = crate::plan::host::client::bitmap(pr.cast())
            .equals(crate::plan::host::client::bitmap(dr.as_ptr().cast()))
            && (!nb || join_subquery_blocking(root, p)?);
        return Ok(if ok { BlockingStep::Yes } else { BlockingStep::No });
    }
    if matches!(pt, 11 | 13) {
        let ou = fd_ptr(pp, FD_JOINPATH_OUTERJOINPATH);
        let inn = fd_ptr(pp, FD_JOINPATH_INNERJOINPATH);
        let jri = fd_ptr(pp, FD_JOINPATH_JOINRESTRICTINFO);
        let jt = fd_get(pp, FD_JOINPATH_JOINTYPE);
        if pt == 13 && !crate::plan::host::inlines::sift_agg_join_hash_outer_first(pp) {
            return Ok(BlockingStep::Recurse(unsafe { PgRef::from_raw(inn.cast()) }, false));
        }
        let blk = (pt == 13 && !crate::plan::host::inlines::sift_agg_join_keeps_side(jt, true))
            || nb
            || unsafe { join_path_raises(root, PgRef::from_raw(inn.cast()), PgListRef::from_raw(jri.cast()))? };
        return Ok(BlockingStep::Recurse(unsafe { PgRef::from_raw(ou.cast()) }, blk));
    }
    if pt == 12 {
        let ou = fd_ptr(pp, FD_JOINPATH_OUTERJOINPATH);
        let blk = !crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(pp)?;
        return Ok(BlockingStep::Recurse(unsafe { PgRef::from_raw(ou.cast()) }, blk));
    }
    Ok(BlockingStep::No)
}
pub(crate) fn owned_paths<'a>(
    root: RootOpt<'a>,
    paths: NodeOpt<'a>,
) -> Result<(PgListRef<'a, sys::Node>, bool), SiftError> {
    let root = root.ok_or_else(|| SiftError::invariant("the planner has no such object"))?;
    let (paths, block) = join_own_paths(root, unsafe { sift_pg_base::pg::planner::live(ptr_of(paths))? })?;
    Ok((unsafe { PgListRef::from_raw(paths.as_ptr()) }, block))
}
pub(crate) fn probe_quals<'a>(root: RootOpt<'a>, shape: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    let rt = ptr_of(root).cast::<PgNode>();
    let jt = field_pointer(field_pointer(rt, FD_PLANNERINFO_PARSE), FD_QUERY_JOINTREE);
    let jq = if !jt.is_null() { field_pointer(jt, FD_FROMEXPR_QUALS) } else { ptr::null_mut() };
    let mut qs = if !jq.is_null() { pg::copy_list(pg::ast_ands_implicit(jq)?)? } else { ptr::null_mut() };
    let bri = field_pointer(field_pointer(ptr_of(shape), FD_SIFTAGGJOINSHAPE_FACT), FD_RELOPTINFO_BASERESTRICTINFO);
    if !bri.is_null() {
        qs = pg::concat(qs, pg::ast_actual_clauses(bri, 0)?)?;
    }
    let out = if !qs.is_null() { pg::ast_ands_explicit(qs)? } else { ptr::null_mut() };
    // SAFETY: `out` is null or a live PG expression.
    Ok(unsafe { PgRef::from_raw(out) })
}
pub(crate) fn dimension_quals(rt: RootOpt<'_>, d: NodeOpt<'_>, pq: NodeOpt<'_>) -> Result<bool, SiftError> {
    let (rt, d, pq) = (ptr_of(rt).cast::<PgNode>(), ptr_of(d), ptr_of(pq));
    let on = fd_ptr(d, FD_SIFTAGGJOINDIM_ON);
    let nk = fd_get(d, FD_SIFTAGGJOINDIM_NKEYS);
    let mut rz = rinfos_may_raise_impl(on.cast())?
        && unsafe { pg_try_call(|| u64::from(agg_planned_rinfos_may_raise(rt.cast(), on.cast()))) }? != 0;
    let probes = fd_addr(d, FD_SIFTAGGJOINDIM_PROBE);
    for k in 0..nk as i64 {
        let pr = crate::pg::node_ptr(arr_rw(probes, 8, k as u64, false, 0));
        rz |= safety::planned_expr_may_raise_after_impl(rt.cast(), pr, pq)?;
    }
    Ok(rz)
}
pub(crate) fn element_column(shape: NodeOpt<'_>) -> Result<bool, SiftError> {
    let shape = ptr_of(shape);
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
    let n = ptr_of(n);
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
    let (p, c) = (ptr_of(p), ptr_of(c));
    let mut rs_p = ptr::null_mut();
    let fl = member_flags(p, c, &mut rs_p)?;
    if ps == 1 || fl.is_null() {
        return Ok(unsafe {
            *rs = PgRef::from_raw(rs_p);
            PgRef::from_raw(fl)
        });
    }
    if !rs_p.is_null() {
        *rs = None;
        return Ok(None);
    }
    let dc = unnest_path_doc_impl(c)?.cast_mut().cast();
    let rel_nn = fd_ptr(field_pointer(p, FD_AGGPLAN_REL), FD_RELOPTINFO_NOTNULLATTNUMS);
    let nb = node_tags(dc, false).1 != 6
        || !crate::plan::host::client::bitmap(rel_nn.cast()).member((read::var_attno(dc) as i64) as i32);
    let mut ar = ptr::null_mut();
    for f in unsafe { list_iter_ptr::<PgNode>(fl.cast()) } {
        let opno = fd_get(f, FD_OPEXPR_OPNO);
        let fargs = fd_ptr(f, FD_OPEXPR_ARGS);
        let fa0 = list_node(fargs.cast(), 0).cast();
        let bf = pg::bool_const(0, 0)?;
        let eqf = pg::make_op(opno, 16, 0, fa0, bf, 0, 0, 0)?;
        let nt = make_null_test(pg::ast_copy(fa0)?, 0)?;
        let l2 = pg::list2(eqf, nt)?;
        ar = pg::append(ar, pg::bool_expr(1, l2, -1)?)?;
    }
    let out = if ps == 6 {
        pg::list1(pg::ast_make_or(ar)?)?
    } else if ps == 2 {
        let orc = pg::ast_make_or(ar)?;
        if !nb {
            pg::list1(orc)?
        } else {
            let nt = make_null_test(pg::ast_copy(dc)?, 1)?;
            let q = sift_agg_index_qual(p.cast(), nt.cast())?.cast::<PgNode>();
            if !q.is_null() { pg::list2(orc, q)? } else { ptr::null_mut() }
        }
    } else if ps == 5 {
        let ws = fd_get(p, FD_AGGPLAN_IN_FILTER);
        fd_set(p, FD_AGGPLAN_IN_FILTER, 1);
        let q = if nb {
            let nt = make_null_test(pg::ast_copy(dc)?, 0)?;
            sift_agg_index_qual(p.cast(), nt.cast())?.cast::<PgNode>()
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
    let (p, c) = (ptr_of(p), ptr_of(c));
    let mut rs = ptr::null_mut();
    let pt0 = member_flags(p, c, &mut rs)?;
    if pt0.is_null() {
        return Ok(None);
    }
    let pt = unnest_path_members_inner(c.cast(), &mut rs)?;
    let op0 = list_node(pt.cast(), 0);
    let op1 = list_node(read::op_args(op0).cast(), 0);
    let dc = list_node(read::op_args(op1).cast(), 0);
    let lst = if !rs.is_null() { pg::append(pt, rs)? } else { pt };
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
        let nt = make_null_test(pg::ast_copy(dc.cast())?, 0)?;
        fd_set_ptr(nd, FD_CASEWHEN_EXPR, nt);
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
    host_op!(ap, star_exec, u = [2], p = [ptr_of(index)], i = [2])?;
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
    bridge::init_equal_key(key.as_ptr().cast(), column, collation, procedure, dc)?;
    Ok(())
}
pub(crate) fn planned_var<'a>(
    ps: Option<PgRef<'a, sys::PlanState>>,
    v: Option<PgRef<'a, sys::Var>>,
) -> Option<PgRef<'a, sys::Var>> {
    let v_ref = v?;
    let pl = field_pointer(ptr_of(ps).cast(), FD_PLANSTATE_PLAN);
    let idx_var = sift_pg_sys::pg_layout().index_var as u32;
    if node_tags(pl, false).2 == 19 && v_ref.varno() as u32 == idx_var {
        let te = pg::ast_tle_by_resno(field_pointer(pl, FD_INDEXONLYSCAN_INDEXTLIST), i64::from(v_ref.varattno()));
        if !te.is_null() {
            let (_, tg, _, _, e) = node_tags(read::tle_expr(te).cast_const().cast(), true);
            return (tg == 6).then(|| unsafe { PgRef::from_raw(e.cast()) }).flatten();
        }
        None
    } else {
        Some(v_ref)
    }
}
pub(crate) fn index_metadata<'a>(index: NodeOpt<'a>) -> Result<(i32, NodeOpt<'a>, NodeOpt<'a>), SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    host_op!(ap, star_exec, u = [2], p = [ptr_of(index)], i = [2])?;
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
    let lz = ptr_of(lz);
    let ci = fd_get(lz, FD_SIFTSTARLAZY_CLOSE_INDEX);
    let oix = fd_ptr(lz, FD_SIFTSTARLAZY_INDEX);
    if ci != 0 && !oix.is_null() {
        pg::index_close(oix, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    }
    let nkeys = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NKEYS) as usize;
    let nc = nc as usize;
    unsafe {
        sift_pg_base::guard::copy_opt(
            ptr_of(ic).cast::<u8>(),
            fd_addr(lz, FD_SIFTSTARLAZY_IDX_COL).cast::<u8>(),
            nkeys * 2,
        );
        sift_pg_base::guard::copy_opt(
            ptr_of(ep).cast::<u8>(),
            fd_addr(lz, FD_SIFTSTARLAZY_KEY_EQ_PROC).cast::<u8>(),
            nkeys * 4,
        );
        if nc > 0 {
            sift_pg_base::guard::copy_opt(
                ptr_of(cs).cast::<u8>(),
                fd_addr(lz, FD_SIFTSTARLAZY_CONST_SKEY).cast::<u8>(),
                nc * 72,
            ); // sizeof(ScanKeyData) = 72
        }
    }
    fd_set(lz, FD_SIFTSTARLAZY_SPEC_NCONST, nc as u64);
    fd_set_ptr(lz, FD_SIFTSTARLAZY_INDEX, ptr_of(ix));
    fd_set(lz, FD_SIFTSTARLAZY_CLOSE_INDEX, 1);
    fd_set(lz, FD_SIFTSTARLAZY_SPEC_DIR, dir as u64);
    Ok(())
}
pub(crate) fn expression_safety(
    root: RootOpt<'_>,
    expression: Option<PgRef<'_, sys::Node>>,
) -> Result<bool, SiftError> {
    safety::planned_expr_may_raise_after_impl(ptr_of(root).cast(), ptr_of(expression).cast(), ptr::null_mut())
}
pub(crate) struct JoinTestsInfo<'a> {
    pub(crate) resid: PgListRef<'a, sys::Node>,
    pub(crate) fact_ji: PgListRef<'a, sys::Node>,
    pub(crate) series_args: Option<PgRef<'a, sys::Node>>,
    pub(crate) elem: Option<PgRef<'a, sys::RelOptInfo>>,
    pub(crate) nd: i32,
}
pub(crate) fn join_tests<'a>(shape: NodeOpt<'a>) -> JoinTestsInfo<'a> {
    let shape = ptr_of(shape);
    let fc = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_FACT);
    let sr = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_SERIES);
    unsafe {
        JoinTestsInfo {
            resid: PgListRef::from_raw(fd_ptr(shape, FD_SIFTAGGJOINSHAPE_RESID).cast()),
            fact_ji: PgListRef::from_raw(fd_ptr(fc, FD_RELOPTINFO_JOININFO).cast()),
            series_args: (!sr.is_null()).then(|| PgRef::from_raw(read::func_args(sr).cast())).flatten(),
            elem: PgRef::from_raw(fd_ptr(shape, FD_SIFTAGGJOINSHAPE_ELEM).cast()),
            nd: fd_get(shape, FD_SIFTAGGJOINSHAPE_ND) as i32,
        }
    }
}
pub(crate) fn deferred_safety(root: RootOpt<'_>, expression: Option<PgRef<'_, sys::Node>>) -> Result<bool, SiftError> {
    safety::planned_expr_may_raise_impl(ptr_of(root).cast(), ptr_of(expression).cast())
}
pub(crate) fn dimension<'a>(shape: NodeOpt<'a>, idx: i32) -> (PgListRef<'a, sys::Node>, PgListRef<'a, sys::Node>, i32) {
    let dim_base = fd_addr(ptr_of(shape), FD_SIFTAGGJOINSHAPE_DIM) as usize as u64;
    let d = crate::pg::node_ptr(dim_base + (idx as u64) * 384);
    let on = fd_ptr(d, FD_SIFTAGGJOINDIM_ON);
    let rel = fd_ptr(d, FD_SIFTAGGJOINDIM_REL);
    let nk = fd_get(d, FD_SIFTAGGJOINDIM_NKEYS) as i32;
    let ji = fd_ptr(rel, FD_RELOPTINFO_JOININFO);
    unsafe { (PgListRef::from_raw(on.cast()), PgListRef::from_raw(ji.cast()), nk) }
}
pub(crate) fn probe_safety(
    root: RootOpt<'_>,
    shape: NodeOpt<'_>,
    quals: NodeOpt<'_>,
    dim: i32,
    key: i32,
) -> Result<bool, SiftError> {
    let dim_base = fd_addr(ptr_of(shape), FD_SIFTAGGJOINSHAPE_DIM) as usize as u64;
    let d = crate::pg::node_ptr(dim_base + (dim as u64) * 384);
    let pr = crate::pg::node_ptr(arr_rw(fd_addr(d, FD_SIFTAGGJOINDIM_PROBE), 8, key as u64, false, 0));
    safety::planned_expr_may_raise_after_impl(ptr_of(root).cast(), pr, ptr_of(quals))
}
pub(crate) fn has_tests(plan: NodeOpt<'_>) -> bool {
    fd_get(ptr_of(plan), FD_AGGPLAN_TESTS) != 0
}
