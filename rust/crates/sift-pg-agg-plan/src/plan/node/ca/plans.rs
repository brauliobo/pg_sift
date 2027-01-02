use super::*;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::handles::{AggGen, AggGenAgg, SiftAggScanSrc};
use sift_abi::{HostMemCtx, PgCustomScanState, PgExecutorState};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef};
use sift_pg_sys::pg::{Node, Plan as PgPlan, PlanState, PlannerInfo, RelOptInfo, TargetEntry};

type NRef<'a> = PgRef<'a, Node>;
type NList<'a> = PgListRef<'a, Node>;

#[derive(Debug)]
pub enum AppendOp<'a> {
    FuseArm(&'a PgExecutorState, PgRef<'a, PgPlan>),
    SpecMayRaise(NList<'a>, u32),
    ProbeSpecMayRaise(NList<'a>, &'a SiftAggScanSrc),
}

#[derive(Debug)]
pub enum CustomOp<'a> {
    SetCustomPs(&'a PgCustomScanState, PgListRef<'a, PlanState>),
    SetScanTlist(PgRef<'a, PgPlan>, NList<'a>),
    IsWindowPlan(PgRef<'a, PgPlan>),
    CopyTargetEntry(PgRef<'a, TargetEntry>, Option<NRef<'a>>),
    Inspect(&'a PgCustomScanState),
}

#[derive(Debug)]
pub enum GenInfoOp<'a> {
    Gen(&'a AggGen),
    Mode(&'a AggGenAgg),
    ClearMode(&'a AggGenAgg),
    ClearHeld(&'a AggGenAgg),
    SetHeld(&'a AggGenAgg, &'a sift_pg_base::pg::PgOwned<'a, crate::plan::order::osa::RsOsaHeld>),
    SetNsid(&'a AggGenAgg, u32),
}

#[derive(Default, Clone, Copy, Debug)]
pub struct GenInfo {
    pub flag0: bool,
    pub arg1: Ptr,
    pub arg2: Ptr,
    pub arg3: Ptr,
    pub index1: i32,
    pub oid1: u32,
    pub oid2: u32,
    pub oid3: u32,
    pub oid4: u32,
    pub oid5: u32,
}

#[derive(Debug)]
pub enum EvalOp<'a> {
    CreateExprCtx(&'a CSiftAggSpec),
    NewKeyExpr(McxtRef<'a>, PgRef<'a, PlanState>, &'a CSiftAggExt, NRef<'a>),
    OsaEligible(NRef<'a>),
}

request!(
    Planstate {
        cache_enabled: bool,
        has_subplans: bool,
        plain_gather: bool,
        scan: bool,
        scan_ok: bool,
        rows: f64,
        state: Ptr,
        snapshot: Ptr,
        outer: Ptr,
        inner: Ptr,
        plan: Ptr,
        statement: Ptr,
        quals: Ptr,
        relation: Ptr,
        tag: i32
    } | a,
    err | sift_ca_planstate(
        &mut a.cache_enabled,
        &mut a.has_subplans,
        &mut a.plain_gather,
        &mut a.scan,
        &mut a.scan_ok,
        &mut a.rows,
        (&raw mut a.state).cast(),
        (&raw mut a.snapshot).cast(),
        (&raw mut a.outer).cast(),
        (&raw mut a.inner).cast(),
        (&raw mut a.plan).cast(),
        (&raw mut a.statement).cast(),
        (&raw mut a.quals).cast(),
        (&raw mut a.relation).cast(),
        &mut a.tag,
        err
    )
);
request!(
    Children {
        simple: bool,
        returns_set: bool,
        recheck_or_backward: bool,
        parallel: bool,
        state: Ptr,
        child_or_index: Ptr,
        relation: Ptr,
        inputs: Ptr,
        index_quals: Ptr,
        identity: Ptr,
        keys: Ptr,
        children: i32,
        oid0: u32,
        kind: u32,
        bitmap_kind: u32
    } | a,
    err | sift_ca_children(
        &mut a.simple,
        &mut a.returns_set,
        &mut a.recheck_or_backward,
        &mut a.parallel,
        (&raw mut a.state).cast(),
        &mut a.child_or_index,
        (&raw mut a.relation).cast(),
        (&raw mut a.inputs).cast(),
        &mut a.index_quals,
        (&raw mut a.identity).cast(),
        &mut a.children,
        &mut a.oid0,
        &mut a.kind,
        &mut a.bitmap_kind,
        a.keys.cast(),
        err
    )
);
request!(
    Predicate {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        index0: i32,
        index1: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32
    } | a,
    err | sift_ca_predicate(
        &mut a.flag0,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        (&raw mut a.arg3).cast(),
        (&raw mut a.arg4).cast(),
        (&raw mut a.arg5).cast(),
        &mut a.index0,
        &mut a.index1,
        &mut a.oid0,
        &mut a.oid1,
        &mut a.oid2,
        err
    )
);
request!(
    Attr {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        arg0: Ptr,
        index0: i32,
        index1: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    _err | sift_ca_attr(
        &mut a.flag0,
        &mut a.flag1,
        &mut a.flag2,
        &mut a.flag3,
        a.arg0.cast(),
        &mut a.index0,
        &mut a.index1,
        &mut a.oid0,
        &mut a.oid1,
        &mut a.oid2,
        &mut a.oid3,
        &mut a.oid4
    )
);
request!(
    Plan {
        has_external_params: bool,
        quiet_targets: bool,
        has_pruning: bool,
        sort_or_gather: bool,
        plan: Ptr,
        external_params: Ptr,
        left: Ptr,
        right: Ptr,
        targets: Ptr,
        quals: Ptr,
        init_plans: Ptr,
        pruning_or_params: Ptr,
        index0: i32
    } | a,
    _err | sift_ca_plan(
        &mut a.has_external_params,
        &mut a.quiet_targets,
        &mut a.has_pruning,
        &mut a.sort_or_gather,
        (&raw mut a.plan).cast(),
        (&raw mut a.external_params).cast(),
        (&raw mut a.left).cast(),
        (&raw mut a.right).cast(),
        (&raw mut a.targets).cast(),
        (&raw mut a.quals).cast(),
        (&raw mut a.init_plans).cast(),
        &mut a.pruning_or_params,
        &mut a.index0,
        a.external_params.cast()
    )
);
request!(
    Join {
        requires_check: bool,
        volatile: bool,
        aggregate: bool,
        two_level: bool,
        first: bool,
        plan: Ptr,
        arg1: Ptr,
        expressions: Ptr,
        secondary: Ptr,
        keys: Ptr,
        ordering: Ptr,
        chain_or_operators: Ptr,
        index0: i32,
        option: i32,
        oid0: u32,
        index_id: u32,
        scan_rel: u32,
        kind: u32,
        subtype: u32
    } | a,
    err | sift_ca_join(
        &mut a.requires_check,
        &mut a.volatile,
        &mut a.aggregate,
        &mut a.two_level,
        &mut a.first,
        (&raw mut a.plan).cast(),
        &mut a.arg1,
        &mut a.expressions,
        &mut a.secondary,
        (&raw mut a.keys).cast(),
        (&raw mut a.ordering).cast(),
        &mut a.chain_or_operators,
        &mut a.index0,
        &mut a.option,
        &mut a.oid0,
        &mut a.index_id,
        &mut a.scan_rel,
        &mut a.kind,
        &mut a.subtype,
        err
    )
);
request!(
    Ordering { ordering: bool, plan: Ptr, columns: Ptr, operators: Ptr, collations: Ptr, count: i32 } | a,
    _err | sift_ca_ordering(
        (&raw mut a.plan).cast(),
        &mut a.columns,
        &mut a.operators,
        (&raw mut a.collations).cast(),
        &mut a.count,
        a.ordering
    )
);
pub fn target_info(child: PgRef<'_, PgPlan>, att: i32) -> Result<(bool, u32), SiftError> {
    let (mut ok, mut op, mut typ) = (false, 3u32, 0u32);
    sift_pg_base::guard::call_host(|err| sift_ca_target(&mut ok, child, att, &mut op, &mut typ, err))?;
    Ok((ok, typ))
}
request!(
    Statement {
        requires_check: bool,
        hashed: bool,
        statement: Ptr,
        subplan: Ptr,
        subplans: Ptr,
        append_relations: Ptr,
        args: Ptr,
        test: Ptr,
        arg6: Ptr,
        id: i32,
        relation: u32
    } | a,
    _err | sift_ca_statement(
        &mut a.requires_check,
        &mut a.hashed,
        (&raw mut a.statement).cast(),
        (&raw mut a.subplan).cast(),
        (&raw mut a.subplans).cast(),
        (&raw mut a.append_relations).cast(),
        (&raw mut a.args).cast(),
        (&raw mut a.test).cast(),
        (&raw mut a.arg6).cast(),
        &mut a.id,
        a.relation
    )
);
pub fn append_op(op: AppendOp<'_>) -> Result<(bool, bool, bool, u32), SiftError> {
    let (mut f0, mut f1, mut f2, mut a0, mut a1, mut a2, mut oid1) = match op {
        AppendOp::FuseArm(estate, plan) => (false, true, false, estate.as_ptr().cast(), NULL, plan.as_ptr().cast(), 0),
        AppendOp::SpecMayRaise(pl, mask) => (false, false, false, pl.as_ptr().cast(), NULL, NULL, mask),
        AppendOp::ProbeSpecMayRaise(pl, fact) => {
            (false, false, true, pl.as_ptr().cast(), fact.as_ptr().cast(), NULL, 0)
        }
    };
    let (mut idx0, mut oid0, mut oid2, in_a0) = (0i32, 5u32, 0u32, a0);
    sift_pg_base::guard::call_host(|err| {
        sift_ca_append(
            &mut f0, &mut f1, &mut f2, &mut a0, &mut a1, &mut a2, &mut idx0, &mut oid0, &mut oid1, &mut oid2, in_a0,
            NULL, err,
        )
    })?;
    Ok((f0, f1, f2, oid2))
}
pub fn register_dim(
    root: PgRef<'_, PlannerInfo>,
    dim: PgRef<'_, RelOptInfo>,
    plan: PgRef<'_, PgPlan>,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| sift_ca_register(root, dim, plan, err))
}
#[allow(clippy::too_many_arguments)]
pub fn aggref<'a>(
    flag0: bool,
    filter: Option<NRef<'a>>,
    args: NList<'a>,
    argtypes: PgOidList<'a>,
    order: NList<'a>,
    index0: i32,
    oid1: u32,
    oid2: u32,
    oid3: u32,
    oid4: u32,
) -> Result<PgRef<'a, Node>, SiftError> {
    let mut out = None;
    sift_pg_base::guard::call_host(|err| {
        sift_ca_aggref(flag0, filter, args, argtypes, order, &mut out, index0, oid1, oid2, oid3, oid4, err)
    })?;
    out.ok_or_else(|| SiftError::invariant("missing aggref"))
}
pub fn custom_op<'a>(
    op: CustomOp<'a>,
) -> Result<(bool, Option<PgRef<'a, Node>>, Option<PgRef<'a, Node>>, Option<PgRef<'a, Node>>), SiftError> {
    let (f0, f1, f3, f4, mut state, mut rewritten) = match op {
        CustomOp::SetCustomPs(css, cps) => (false, false, false, true, css.as_ptr().cast(), cps.as_ptr().cast()),
        CustomOp::SetScanTlist(plan, tlist) => (true, false, false, false, plan.as_ptr().cast(), tlist.as_ptr().cast()),
        CustomOp::IsWindowPlan(plan) => (false, true, false, false, plan.as_ptr().cast(), NULL),
        CustomOp::CopyTargetEntry(te, expr) => {
            (false, false, true, false, te.as_ptr().cast(), expr.map_or(NULL, |e| e.as_ptr().cast()))
        }
        CustomOp::Inspect(css) => (false, false, false, false, css.as_ptr().cast(), NULL),
    };
    let (mut f2, mut targets, mut children, in_state) = (false, None, None, state);
    sift_pg_base::guard::call_host(|err| {
        sift_ca_custom(f0, f1, &mut f2, f3, f4, &mut state, &mut rewritten, &mut targets, &mut children, in_state, err)
    })?;
    Ok((f2, unsafe { PgRef::from_raw(rewritten.cast()) }, targets, children))
}
pub fn change_var<'a>(key: NRef<'a>, varno: i32) -> Result<PgRef<'a, Node>, SiftError> {
    let mut out = None;
    sift_pg_base::guard::call_host(|err| sift_ca_change_var(key, &mut out, varno, err))?;
    out.ok_or_else(|| SiftError::invariant("missing rewritten var"))
}
pub fn quals<'a>(
    init_heap: bool,
    mut spec: &CSiftAggSpec,
    mut ps: PgRef<'a, PlanState>,
    mut cx: Option<McxtRef<'a>>,
) -> Result<
    (
        Option<PgRef<'a, sift_abi::PgNode>>,
        Option<PgRef<'a, sift_abi::PgNode>>,
        Option<PgRef<'a, sift_pg_sys::pg::ExprState>>,
        Option<PgRef<'a, HostMemCtx>>,
    ),
    SiftError,
> {
    let (mut a3, mut a4, mut a5, mut a6) = (None, None, None, None);
    sift_pg_base::guard::call_host(|err| {
        sift_ca_quals(&mut spec, &mut ps, &mut cx, &mut a3, &mut a4, &mut a5, &mut a6, init_heap, err)
    })?;
    Ok((a3, a4, a5, a6))
}
pub fn expression<'a>(
    spec: &CSiftAggSpec,
    cx: McxtRef<'a>,
    ps: PgRef<'a, PlanState>,
    idx: i32,
) -> Result<PgRef<'a, sift_abi::handles::SiftAggPgExpr>, SiftError> {
    let mut out = None;
    sift_pg_base::guard::call_host(|err| sift_ca_expression(spec, cx, ps, &mut out, idx, err))?;
    out.ok_or_else(|| SiftError::invariant("missing pgexpr"))
}
pub fn eval<'a>(op: EvalOp<'a>) -> Result<(bool, Option<PgRef<'a, sift_abi::PgNode>>), SiftError> {
    let (mut flag0, a0, a1, a2, a3, idx) = match op {
        EvalOp::CreateExprCtx(spec) => (true, ptr::from_ref(spec).cast_mut().cast(), NULL, NULL, NULL, 0),
        EvalOp::NewKeyExpr(cx, ps, ext, expr) => (
            false,
            cx.as_ptr().cast(),
            ps.as_ptr().cast(),
            ptr::from_ref(ext).cast_mut().cast(),
            expr.as_ptr().cast(),
            0,
        ),
        EvalOp::OsaEligible(node) => (false, node.as_ptr().cast(), NULL, NULL, NULL, 4),
    };
    let mut out = NULL;
    unsafe {
        host_result!(sift_ca_eval(&mut flag0, a0, a1, a2, a3, &mut out, idx))?;
        Ok((flag0, PgRef::from_raw(out.cast())))
    }
}
pub fn gen_info(op: GenInfoOp<'_>) -> Result<GenInfo, SiftError> {
    let (flag1, mut index0, mut arg0, arg1, oid5) = match op {
        GenInfoOp::Gen(agen) => (true, 0, agen.as_ptr().cast(), NULL, 0),
        GenInfoOp::Mode(ga) => (false, 1, ga.as_ptr().cast(), NULL, 0),
        GenInfoOp::ClearMode(ga) => (false, 2, ga.as_ptr().cast(), NULL, 0),
        GenInfoOp::ClearHeld(ga) => (false, 3, ga.as_ptr().cast(), NULL, 0),
        GenInfoOp::SetHeld(ga, held) => (false, 3, ga.as_ptr().cast(), held.as_opaque().cast(), 0),
        GenInfoOp::SetNsid(ga, nsid) => (false, 4, ga.as_ptr().cast(), NULL, nsid),
    };
    let mut g = GenInfo { arg1, oid5, ..Default::default() };
    let (mut oid0, in_a0) = (8u32, arg0);
    crate::guard::call_host(|_err| {
        sift_ca_gen_info(
            &mut g.flag0,
            flag1,
            &mut arg0,
            &mut g.arg1,
            &mut g.arg2,
            &mut g.arg3,
            &mut index0,
            &mut g.index1,
            &mut oid0,
            &mut g.oid1,
            &mut g.oid2,
            &mut g.oid3,
            &mut g.oid4,
            &mut g.oid5,
            in_a0,
        )
    })?;
    Ok(g)
}
pub fn keep(agen: &AggGen, ga: &AggGenAgg, acc: &mut Acc, val: u64) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| sift_ca_keep(agen, ga, acc, val, err))
}
