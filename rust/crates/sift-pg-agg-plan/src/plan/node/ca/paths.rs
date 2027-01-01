use super::*;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::handles::{AggSet, SiftAggGroup, SiftAggState, SiftBlockSort};
use sift_abi::{HostSlot, PgCustomScanState, PgTupleDesc};
use sift_pg_agg_abi::exec_first_exec::CSiftAggFirstKeys;
use sift_pg_agg_abi::vector::{CSiftSaltedHT, CSiftVec};
use sift_pg_base::abi::CSiftAggKey;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef};
use sift_pg_sys::pg::{
    CustomPath, Node, Path, Plan, PlannerInfo, Query, RangeTblEntry, RelOptInfo, RowExpr, SortGroupClause,
    SubscriptingRef, TargetEntry,
};

type NRef<'a> = PgRef<'a, Node>;
type NList<'a> = PgListRef<'a, Node>;
type QRef<'a> = PgRef<'a, Query>;

#[derive(Debug)]
pub enum ScanSlotOp<'a> {
    MakeMinimal(&'a PgTupleDesc),
    ExecAggregate(&'a PgCustomScanState),
    ExecFirst(&'a PgCustomScanState),
}

#[derive(Debug)]
pub enum RescanOp<'a> {
    CustomScan(&'a PgCustomScanState),
    AggScan(&'a SiftAggState),
    BlockSort(McxtRef<'a>, &'a PgTupleDesc, &'a CSiftAggFirstKeys, u64, i64),
}

#[derive(Debug)]
pub enum WindowClauseOp<'a> {
    Find(NList<'a>, u32, u32),
    Item(QRef<'a>, PgRef<'a, TargetEntry>, u32),
    Build(QRef<'a>, NList<'a>),
}

#[derive(Debug)]
pub enum GroupTargetOp<'a> {
    Key(QRef<'a>, NRef<'a>, i32),
    ArgList(NRef<'a>),
    Order(QRef<'a>, NRef<'a>, PgRef<'a, SortGroupClause>, i32, u32),
    MarkCut(NRef<'a>, i32, u32),
}

request!(
    Paths { arg0: Ptr, arg1: Ptr, arg2: Ptr, arg3: Ptr, arg4: Ptr, arg5: Ptr, arg6: Ptr, arg7: Ptr, index0: i32 } | a,
    _err | sift_ca_paths(
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        &mut a.arg3,
        (&raw mut a.arg4).cast(),
        (&raw mut a.arg5).cast(),
        (&raw mut a.arg6).cast(),
        (&raw mut a.arg7).cast(),
        &mut a.index0
    )
);
pub fn ownership(root: PgRef<'_, PlannerInfo>, idx: i32) -> Result<bool, SiftError> {
    let (mut f0, mut f1) = (false, false);
    unsafe { host_result!(sift_ca_ownership(&mut f0, &mut f1, root.as_ptr().cast(), idx, idx))? };
    Ok(f1)
}
request!(
    PathTarget {
        flag0: bool,
        flag1: bool,
        cost0: f64,
        cost1: f64,
        number0: i64,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index0: i32,
        index1: i32
    } | a,
    err | sift_ca_path_target(
        &mut a.flag0,
        &mut a.flag1,
        &mut a.cost0,
        &mut a.cost1,
        &mut a.number0,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        &mut a.index0,
        &mut a.index1,
        a.arg3.cast(),
        a.arg4.cast(),
        err
    )
);
#[allow(clippy::too_many_arguments)]
pub fn first_path<'p>(
    partial: bool,
    total: f64,
    rows: f64,
    root: PgRef<'p, PlannerInfo>,
    rel: PgRef<'p, RelOptInfo>,
    child: PgRef<'p, Path>,
    packed: PgIntList<'p>,
    bound: i32,
) -> Result<crate::plan::host::pg::PathCandidate<'p>, SiftError> {
    let (r, rl, c, p, mut out) =
        (root.as_ptr().cast(), rel.as_ptr().cast(), child.as_ptr(), packed.as_ptr().cast(), ptr::null_mut());
    unsafe {
        host_result!(sift_ca_first_path(partial, total, rows, r, rl, c, &mut out, p, bound))?;
        crate::plan::host::pg::PathCandidate::new(out)
    }
}
pub fn first_plan<'p>(
    plan: sift_pg_base::pg::planning::Planning<'p>,
    best: PgRef<'p, CustomPath>,
    tlist: NList<'p>,
    cplans: NList<'p>,
) -> Result<PgRef<'p, Plan>, SiftError> {
    use sift_pg_base::pg::McxtOps;
    plan.memory().switch(|| {
        let mut out = ptr::null_mut();
        unsafe {
            host_result!(sift_ca_first_plan(best.as_ptr(), tlist.as_ptr().cast(), cplans.as_ptr().cast(), &mut out))?
        };
        unsafe { plan.required(out) }
    })
}
pub fn gather<'a>(
    flag0: bool,
    mut rows: f64,
    root: PgRef<'a, PlannerInfo>,
    rel: PgRef<'a, RelOptInfo>,
    sub: PgRef<'a, Path>,
) -> Result<crate::plan::host::pg::PathCandidate<'a>, SiftError> {
    let (r, rl, s, mut out) = (root.as_ptr().cast(), rel.as_ptr().cast(), sub.as_ptr(), ptr::null_mut());
    unsafe {
        host_result!(sift_ca_gather(flag0, &mut rows, r, rl, s, &mut out))?;
        crate::plan::host::pg::PathCandidate::new(out)
    }
}
pub fn scan_slot<'a>(op: ScanSlotOp<'a>) -> Result<Option<PgRef<'a, HostSlot>>, SiftError> {
    let (flag0, arg0, index0) = match op {
        ScanSlotOp::MakeMinimal(desc) => (false, desc.as_ptr().cast(), 0),
        ScanSlotOp::ExecAggregate(node) => (false, node.as_ptr().cast(), 1),
        ScanSlotOp::ExecFirst(node) => (true, node.as_ptr().cast(), 1),
    };
    let mut out = ptr::null_mut();
    unsafe {
        host_result!(sift_ca_scan(flag0, arg0, &mut out, index0))?;
        Ok(PgRef::from_raw(out))
    }
}
pub fn rescan_op<'a>(op: RescanOp<'a>) -> Result<Option<PgRef<'a, SiftBlockSort>>, SiftError> {
    let (num0, a0, a1, a2, idx0, val0) = match op {
        RescanOp::CustomScan(node) => (0, node.as_ptr(), ptr::null_mut(), ptr::null_mut(), 0, 0),
        RescanOp::AggScan(st) => (0, st.as_ptr().cast(), ptr::null_mut(), ptr::null_mut(), 0, 0),
        RescanOp::BlockSort(cx, desc, keys, budget, bound) => {
            (bound, cx.as_ptr().cast(), desc.as_ptr(), ptr::from_ref(keys).cast_mut().cast(), 7, budget)
        }
    };
    let (mut f0, mut a3) = (false, ptr::null_mut());
    unsafe {
        host_result!(sift_ca_rescan(&mut f0, num0, a0, a1, a2, &mut a3, idx0, val0))?;
        Ok(PgRef::from_raw(a3))
    }
}
pub fn query_limit(q: QRef<'_>) -> Result<u64, SiftError> {
    let mut v = 0u64;
    unsafe { host_result!(sift_ca_limit(q.as_ptr(), &mut v))? };
    Ok(v)
}
pub fn window_clause<'a>(op: WindowClauseOp<'a>) -> Result<(Option<PgRef<'a, Node>>, u32), SiftError> {
    let (f0, f1, a0, a1, oid1, oid3) = match op {
        WindowClauseOp::Find(order, et, sref) => (true, false, ptr::null_mut(), order.as_ptr().cast(), et, sref),
        WindowClauseOp::Item(sub, te, et) => (true, true, sub.as_ptr(), te.as_ptr(), et, 0),
        WindowClauseOp::Build(sub, order) => (false, false, sub.as_ptr(), order.as_ptr().cast(), 0, 0),
    };
    let (mut a2, mut oid2) = (NULL, 0u32);
    unsafe {
        host_result!(sift_ca_window_clause(f0, f1, a0, a1, &mut a2, oid1, &mut oid2, oid3))?;
        Ok((PgRef::from_raw(a2.cast()), oid2))
    }
}
pub fn is_unique(keys: &[CSiftAggKey], relid: u32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { host_result!(sift_ca_unique(&mut ok, keys.as_ptr().cast_mut(), keys.len() as i32, relid))? };
    Ok(ok)
}
pub fn subquery(
    drop_bounds: bool,
    q: QRef<'_>,
    rte: PgRef<'_, RangeTblEntry>,
    sub: QRef<'_>,
    keep: NList<'_>,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_subquery(drop_bounds, q.as_ptr(), rte.as_ptr(), sub.as_ptr(), keep.as_ptr().cast())) }
}
pub fn set_distinct(q: QRef<'_>, sort: NList<'_>, npart: i32) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_distinct(q.as_ptr(), sort.as_ptr().cast(), npart)) }
}
pub fn row_expr<'a>(args: NList<'a>) -> Result<PgRef<'a, RowExpr>, SiftError> {
    let mut out = ptr::null_mut();
    unsafe {
        host_result!(sift_ca_row(args.as_ptr().cast(), &mut out))?;
        sift_pg_base::pg::planner::live(out)
    }
}
pub fn subscript<'a>(
    expr: NRef<'a>,
    cut_n: i32,
    arr_t: u32,
    et: u32,
    ec: u32,
) -> Result<PgRef<'a, SubscriptingRef>, SiftError> {
    let mut out = ptr::null_mut();
    unsafe {
        host_result!(sift_ca_subscript(expr.as_ptr().cast(), &mut out, cut_n, arr_t, et, ec))?;
        sift_pg_base::pg::planner::live(out)
    }
}
#[allow(clippy::too_many_arguments)]
pub fn entry_op<'a>(
    f0: bool,
    f1: bool,
    f2: bool,
    te: Option<PgRef<'a, TargetEntry>>,
    expr: Option<NRef<'a>>,
    i1: i32,
    i2: i32,
    i3: i32,
    o1: u32,
    o2: u32,
    o3: u32,
) -> Result<PgRef<'a, Node>, SiftError> {
    let (t, e, mut a3, mut a5) = (
        te.map_or(ptr::null_mut(), PgRef::as_ptr),
        expr.map_or(ptr::null_mut(), |x| x.as_ptr().cast()),
        NULL,
        ptr::null_mut(),
    );
    let (pa3, pa5) = (&raw mut a3, &raw mut a5);
    unsafe {
        host_result!(sift_ca_entry(f0, f1, f2, t, e, pa3, ptr::null_mut(), pa5, i1, i2, i3, o1, o2, o3))?;
        sift_pg_base::pg::planner::live(a3)
    }
}
pub fn build_group_subquery<'a>(
    sub: QRef<'a>,
    gtlist: NList<'a>,
    arr_col: NRef<'a>,
    part: NList<'a>,
) -> Result<PgRef<'a, Query>, SiftError> {
    let (s, g, a, p, mut out) =
        (sub.as_ptr(), gtlist.as_ptr().cast(), arr_col.as_ptr().cast(), part.as_ptr().cast(), ptr::null_mut());
    unsafe {
        host_result!(sift_ca_build_group_subquery(s, g, a, p, &mut out))?;
        sift_pg_base::pg::planner::live(out)
    }
}
pub fn build_unnest_projection<'a>(
    q: QRef<'a>,
    flag0: bool,
    gnames: NList<'a>,
    elem: NRef<'a>,
    top_tlist: NList<'a>,
    wc: NRef<'a>,
    nkeys: i32,
) -> Result<PgRef<'a, Query>, SiftError> {
    let (qp, gn, el, tl, wp, mut out) = (
        q.as_ptr(),
        gnames.as_ptr().cast(),
        elem.as_ptr().cast(),
        top_tlist.as_ptr().cast(),
        wc.as_ptr().cast(),
        ptr::null_mut(),
    );
    unsafe {
        host_result!(sift_ca_build_unnest_projection(qp, flag0, gn, el, tl, wp, &mut out, nkeys))?;
        sift_pg_base::pg::planner::live(out)
    }
}
pub fn group_target<'a>(
    op: GroupTargetOp<'a>,
) -> Result<(Option<PgRef<'a, Node>>, Option<PgRef<'a, Node>>), SiftError> {
    let (f0, f1, f2, mut a0, mut a1, mut a2, idx1, oid1) = match op {
        GroupTargetOp::Key(sub, sgc, resno) => {
            (false, true, false, sub.as_ptr(), sgc.as_ptr().cast(), ptr::null_mut(), resno, 0)
        }
        GroupTargetOp::ArgList(e) => (false, false, true, ptr::null_mut(), e.as_ptr().cast(), ptr::null_mut(), 0, 0),
        GroupTargetOp::Order(sub, sgc, copy, resno, ridx) => {
            (false, true, true, sub.as_ptr(), sgc.as_ptr().cast(), copy.as_ptr(), resno, ridx)
        }
        GroupTargetOp::MarkCut(aggref, cut_n, cut_kind) => {
            (true, false, false, ptr::null_mut(), aggref.as_ptr().cast(), ptr::null_mut(), cut_n, cut_kind)
        }
    };
    let (mut a3, mut a4) = (NULL, ptr::null_mut());
    let (p0, p1, p2, p3, p4) = (&raw mut a0, &raw mut a1, &raw mut a2, &raw mut a3, &raw mut a4);
    unsafe {
        host_result!(sift_ca_group_target(f0, f1, f2, p0, p1, p2, p3, p4, idx1, oid1, f2))?;
        Ok((PgRef::from_raw(a3.cast()), PgRef::from_raw(a4.cast())))
    }
}
pub fn unwrap_te(te: PgRef<'_, TargetEntry>) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_unwrap(te.as_ptr())) }
}
pub fn fold(
    g: &SiftAggGroup,
    acc: &mut Acc,
    vecs: &[Option<PgRef<'_, CSiftVec>>],
    mask: &[u64],
    idx: i32,
    n: u32,
) -> Result<(), SiftError> {
    let (gp, ap, vp, mp) = (g.as_ptr(), ptr::from_mut(acc), vecs.as_ptr().cast_mut().cast(), mask.as_ptr().cast_mut());
    unsafe { host_result!(sift_ca_fold(gp, ap, vp, mp, idx, n)) }
}
pub fn overflow(
    raise: bool,
    bulk: bool,
    g: &SiftAggGroup,
    set: Option<&AggSet>,
    ht: Option<&CSiftSaltedHT>,
) -> Result<bool, SiftError> {
    let sp =
        if bulk { ptr::null_mut() } else { set.ok_or_else(|| SiftError::invariant("missing aggregate set"))?.as_ptr() };
    let hp = ht.map_or(NULL, |h| ptr::from_ref(h).cast_mut().cast());
    let mut f1 = false;
    unsafe { host_result!(sift_ca_overflow(raise, &mut f1, bulk, g.as_ptr(), sp, hp))? };
    Ok(f1)
}
pub fn shape(g: &SiftAggGroup, set: &AggSet) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_shape(g.as_ptr(), set.as_ptr())) }
}
