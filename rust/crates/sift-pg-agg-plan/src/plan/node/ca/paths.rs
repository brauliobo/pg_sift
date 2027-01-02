use super::*;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::handles::{AggSet, SiftAggGroup, SiftAggState, SiftBlockSort};
use sift_abi::{HostSlot, PgCustomScanState, PgTupleDesc};
use sift_pg_agg_abi::exec_first_exec::CSiftAggFirstKeys;
use sift_pg_agg_abi::vector::{CSiftSaltedHT, CSiftVec};
use sift_pg_base::abi::CSiftAggKey;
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
    sift_pg_base::guard::call_host(|err| sift_ca_ownership(&mut f0, &mut f1, root, idx, idx, err))?;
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
    let mut out = None;
    sift_pg_base::guard::call_host(|err| {
        sift_ca_first_path(partial, total, rows, root, rel, child, &mut out, packed, bound, err)
    })?;
    unsafe { crate::plan::host::pg::PathCandidate::new(out.map_or(ptr::null_mut(), PgRef::as_ptr)) }
}
pub fn first_plan<'p>(
    plan: sift_pg_base::pg::planning::Planning<'p>,
    best: PgRef<'p, CustomPath>,
    tlist: NList<'p>,
    cplans: NList<'p>,
) -> Result<PgRef<'p, Plan>, SiftError> {
    use sift_pg_base::pg::McxtOps;
    plan.memory().switch(|| {
        let mut out = None;
        sift_pg_base::guard::call_host(|err| sift_ca_first_plan(best, tlist, cplans, &mut out, err))?;
        out.ok_or_else(|| SiftError::invariant("missing first plan"))
    })
}
pub fn gather<'a>(
    flag0: bool,
    mut rows: f64,
    root: PgRef<'a, PlannerInfo>,
    rel: PgRef<'a, RelOptInfo>,
    sub: PgRef<'a, Path>,
) -> Result<crate::plan::host::pg::PathCandidate<'a>, SiftError> {
    let mut out = None;
    sift_pg_base::guard::call_host(|err| sift_ca_gather(flag0, &mut rows, root, rel, sub, &mut out, err))?;
    unsafe { crate::plan::host::pg::PathCandidate::new(out.map_or(ptr::null_mut(), PgRef::as_ptr)) }
}
pub fn scan_slot<'a>(op: ScanSlotOp<'a>) -> Result<Option<PgRef<'a, HostSlot>>, SiftError> {
    let (flag0, arg0, index0) = match op {
        ScanSlotOp::MakeMinimal(desc) => (false, desc.as_ptr().cast(), 0),
        ScanSlotOp::ExecAggregate(node) => (false, node.as_ptr().cast(), 1),
        ScanSlotOp::ExecFirst(node) => (true, node.as_ptr().cast(), 1),
    };
    let mut out = None;
    sift_pg_base::guard::call_host(|err| sift_ca_scan(flag0, arg0, &mut out, index0, err))?;
    Ok(out)
}
pub fn rescan_op<'a>(op: RescanOp<'a>) -> Result<Option<PgRef<'a, SiftBlockSort>>, SiftError> {
    let (num0, a0, a1, a2, idx0, val0) = match op {
        RescanOp::CustomScan(node) => (0, node.as_ptr(), ptr::null_mut(), ptr::null_mut(), 0, 0),
        RescanOp::AggScan(st) => (0, st.as_ptr().cast(), ptr::null_mut(), ptr::null_mut(), 0, 0),
        RescanOp::BlockSort(cx, desc, keys, budget, bound) => {
            (bound, cx.as_ptr().cast(), desc.as_ptr(), ptr::from_ref(keys).cast_mut().cast(), 7, budget)
        }
    };
    let (mut f0, mut a3) = (false, None);
    sift_pg_base::guard::call_host(|err| sift_ca_rescan(&mut f0, num0, a0, a1, a2, &mut a3, idx0, val0, err))?;
    Ok(a3)
}
pub fn query_limit(q: QRef<'_>) -> Result<u64, SiftError> {
    crate::plan_path_pg::window::ca_query::query_limit(q)
}
pub fn window_clause<'a>(op: WindowClauseOp<'a>) -> Result<(Option<PgRef<'a, Node>>, u32), SiftError> {
    crate::plan_path_pg::window::ca_query::window_clause(op)
}
pub fn is_unique(keys: &[CSiftAggKey], relid: u32) -> Result<bool, SiftError> {
    crate::plan_path_pg::window::ca_query::is_unique(keys, relid)
}
pub fn subquery(
    drop_bounds: bool,
    q: QRef<'_>,
    rte: PgRef<'_, RangeTblEntry>,
    sub: QRef<'_>,
    keep: NList<'_>,
) -> Result<(), SiftError> {
    crate::plan_path_pg::window::ca_query::subquery(drop_bounds, q, rte, sub, keep)
}
pub fn set_distinct(q: QRef<'_>, sort: NList<'_>, npart: i32) -> Result<(), SiftError> {
    crate::plan_path_pg::window::ca_query::set_distinct(q, sort, npart)
}
pub fn row_expr<'a>(args: NList<'a>) -> Result<PgRef<'a, RowExpr>, SiftError> {
    crate::plan_path_pg::window::ca_query::row_expr(args)
}
pub fn subscript<'a>(
    expr: NRef<'a>,
    cut_n: i32,
    arr_t: u32,
    et: u32,
    ec: u32,
) -> Result<PgRef<'a, SubscriptingRef>, SiftError> {
    crate::plan_path_pg::window::ca_query::subscript(expr, cut_n, arr_t, et, ec)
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
    crate::plan_path_pg::window::ca_query::entry_op(crate::plan_path_pg::window::ca_query::EntryArgs {
        relabel: f0,
        clear_or_junk: f1,
        make_te: f2,
        te,
        expr,
        attno: i1,
        var_typmod: i2,
        relabel_typmod: i3,
        varno: o1,
        typid: o2,
        collid: o3,
    })
}
pub fn build_group_subquery<'a>(
    sub: QRef<'a>,
    gtlist: NList<'a>,
    arr_col: NRef<'a>,
    part: NList<'a>,
) -> Result<PgRef<'a, Query>, SiftError> {
    crate::plan_path_pg::window::ca_query::build_group_subquery(sub, gtlist, arr_col, part)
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
    crate::plan_path_pg::window::ca_query::build_unnest_projection(
        crate::plan_path_pg::window::ca_query::UnnestProjArgs {
            query: q,
            ordinality: flag0,
            gnames,
            elem,
            top_tlist,
            wc,
            nkeys,
        },
    )
}
pub fn group_target<'a>(
    op: GroupTargetOp<'a>,
) -> Result<(Option<PgRef<'a, Node>>, Option<PgRef<'a, Node>>), SiftError> {
    crate::plan_path_pg::window::ca_query::group_target(op)
}
pub fn unwrap_te(te: PgRef<'_, TargetEntry>) -> Result<(), SiftError> {
    crate::plan_path_pg::window::ca_query::unwrap_te(te)
}
pub fn fold(
    g: &SiftAggGroup,
    acc: &mut Acc,
    vecs: &[Option<PgRef<'_, CSiftVec>>],
    mask: &[u64],
    idx: i32,
    n: u32,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| sift_ca_fold(g, acc, vecs.as_ptr(), mask.as_ptr(), idx, n, err))
}
pub fn overflow(
    raise: bool,
    bulk: bool,
    g: &SiftAggGroup,
    set: Option<&AggSet>,
    ht: Option<&CSiftSaltedHT>,
) -> Result<bool, SiftError> {
    let sp = if bulk { None } else { Some(set.ok_or_else(|| SiftError::invariant("missing aggregate set"))?) };
    let mut f1 = false;
    sift_pg_base::guard::call_host(|err| sift_ca_overflow(raise, &mut f1, bulk, g, sp, ht, err))?;
    Ok(f1)
}
pub fn shape(g: &SiftAggGroup, set: &AggSet) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| sift_ca_shape(g, set, err))
}
