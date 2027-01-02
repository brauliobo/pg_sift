use crate::pg::borrow_node;
use crate::pg::{node_ptr, opt_abi, planner_node};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::host::join as join_host;
use crate::plan::ir::shape_refuse::sift_shape_build_bytes;
use crate::plan::join::pg::{
    ExprMutate, INDEX_VAR, OID_BOOL, list_make_ints, p_u64, pg_cost_gucs, pg_expr_type_mod_coll, u64_p,
};
use core::ptr;
use sift_abi::PgNode;
use sift_col_api::agg_join::join_path::{JoinPathCostIn, compute_join_path_costs};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg1_exec_ffi::spill_set::sift_spill_nparts;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::SIFT_AGG_RESID_COLS;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::planner;
use sift_pg_sys::pg as sys;
use sift_planner::join::pair_period::{pair_flag_attno_valid, pair_resid_slot_plan};
struct PairCtx<'a> {
    plan: &'a mut CAggPlan,
    in_sub: usize,
    in_short: &'a core::cell::Cell<i32>,
    ok: bool,
}
type Node<'a> = PgRef<'a, sys::Node>;

fn source(plan: &mut CAggPlan, n: Node<'_>) -> Result<Option<CSiftAggCol>, SiftError> {
    let mut col = CSiftAggCol::default();
    let raw = n.as_ptr();
    let p = ptr::from_mut(plan);
    if crate::plan::tail::rows_out::ph_below_join(opt_abi(Some(n))) {
        return Ok(crate::plan::cte::cols_api::pg_derived_col_rs(plan, unsafe { borrow_node(raw) }, false, &mut col)?
            .then_some(col));
    }
    let var = n.cast::<sys::Var>();
    if let Some(v) = var
        && v.varno() as u32 == INDEX_VAR
    {
        let attno = i32::from(v.varattno());
        return Ok(pair_flag_attno_valid(attno, plan.seed_mut()?.ntests).then_some(CSiftAggCol {
            attno,
            typid: OID_BOOL,
            ..Default::default()
        }));
    }
    let inputs = plan.inputs();
    if inputs.element.is_some() || var.is_none() {
        let rels = planner::varnos(inputs.planner, n)?;
        if inputs.element.is_some_and(|r| rels.words().eq(r.relids().words())) {
            // SAFETY: the current plan owns the element mapping.
            return unsafe { crate::plan::unnest::jsonb_seed::unnest_column_inner(plan, opt_abi(Some(n))) };
        }
        if var.is_none() {
            return Ok((inputs.base.is_some_and(|r| rels.words().eq(r.relids().words()))
                && crate::plan::cte::cols_api::read_of_rs(
                    unsafe { borrow_node(p) },
                    unsafe { borrow_node(raw) },
                    false,
                    &mut col,
                )?
                && col.src == 0)
                .then_some(col));
        }
    }
    if var.is_some_and(|v| v.varlevelsup() != 0) {
        return Ok(None);
    }
    Ok((crate::plan::cte::cols_api::plan_read_column_rs(
        unsafe { borrow_node(p) },
        unsafe { borrow_node(raw) },
        true,
        &mut col,
    )? || crate::plan::cte::cols_api::plan_doc_column_rs(unsafe { borrow_node(p) }, u64_p(raw), &mut col)?)
    .then_some(col))
}
pub fn cb_mutate_unnulled(n: u64) -> Result<u64, SiftError> {
    if n != 0 && (join_host::jpg_node_tag(planner_node(&node_ptr(n).cast()))? as u32) == 1 {
        return join_host::complex::ast_copy(planner_node(&node_ptr(n).cast())).map(|out| u64_p(out.as_ptr()));
    }
    struct Unnulled;
    impl ExprMutate for Unnulled {
        fn step(&mut self, n: u64) -> Result<u64, SiftError> {
            cb_mutate_unnulled(n)
        }
    }
    let mut hdr = Unnulled;
    join_host::mutate_expr(n, &mut hdr)
}
impl PairCtx<'_> {
    fn column(&mut self, n: Node<'_>) -> Result<Option<u64>, SiftError> {
        let raw = cb_mutate_unnulled(u64_p(n.as_ptr()))?;
        // SAFETY: the mutator returns a node in the current expression context.
        let Some(src) = (unsafe { PgRef::<sys::Node>::from_raw(p_u64(raw)) }) else { return Ok(None) };
        if src.tag() != sys::NodeTag::T_Var && !crate::plan::tail::rows_out::ph_below_join(opt_abi(Some(src))) {
            // SAFETY: the expression and element mapping belong to the current plan.
            let each = unsafe { crate::plan::unnest::jsonb_seed::each_value_read_impl(self.plan, opt_abi(Some(src)))? };
            if !each
                && (!matches!(
                    src.tag(),
                    sys::NodeTag::T_FuncExpr | sys::NodeTag::T_OpExpr | sys::NodeTag::T_CoerceViaIO
                ) || crate::plan::host::pg::ast_has_vars(src.as_ptr().cast())? == 0)
            {
                return Ok(None);
            }
            if self.in_short.get() > 0 && crate::ile::safety::node_may_raise_impl(Some(src))? {
                return Ok(None);
            }
        }
        let count = self.plan.seed_mut()?.nrcol as usize;
        let mut found = None;
        for (i, &old) in self.plan.pair_src.iter().take(count).enumerate() {
            if join_host::equal(old.cast(), src.as_ptr().cast())? != 0 {
                found = Some(i);
                break;
            }
        }
        let Some((i, new)) = pair_resid_slot_plan(count, SIFT_AGG_RESID_COLS, found) else { return Ok(None) };
        if new {
            let Some(col) = source(self.plan, src)? else { return Ok(None) };
            self.plan.pair_src[i] = src.as_ptr().cast();
            let seed = self.plan.seed_mut()?;
            seed.rcol[i] = col;
            seed.nrcol += 1;
        }
        let (_, typmod, coll) = pg_expr_type_mod_coll(planner_node(&n.as_ptr().cast()))?;
        let typid = self.plan.seed_mut()?.rcol[i].typid;
        Ok(Some(u64_p(
            join_host::complex::ast_make_var((i + 1) as u64, typid.into(), typmod as u32 as u64, coll.into())?
                .as_ptr()
                .cast::<PgNode>(),
        )))
    }
    fn short(&mut self, n: u64) -> Result<u64, SiftError> {
        let depth = self.in_short.as_ptr();
        let root = self.plan.root.cast();
        let mut ctx = crate::plan::join::pg::ExprCallback::Mutate(self);
        // SAFETY: the callback and its depth counter remain live throughout the synchronous walk.
        unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                u64_p(join_host::ext::sift_agg_short_mutator(
                    p_u64(n),
                    crate::plan::join::pg::mutate_node,
                    ptr::from_mut(&mut ctx).cast(),
                    root,
                    depth,
                ))
            })
        }
    }
}
impl ExprMutate for PairCtx<'_> {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        use sys::NodeTag as Tag;
        if n == 0 || !self.ok {
            return Ok(n);
        }
        // SAFETY: PostgreSQL invokes the mutator on live expression nodes.
        let node = unsafe { planner::live::<sys::Node, _>(p_u64::<u8>(n))? };
        let tag = node.tag();
        if tag == Tag::T_SubPlan
            && crate::plan::expr::compile::pgexpr_plan_ok(unsafe { PgRef::from_raw(self.plan.root.cast()) }, unsafe {
                PgRef::from_raw(node.as_ptr().cast())
            })?
        {
            self.in_sub += 1;
            let result = join_host::mutate_expr(n, self);
            self.in_sub -= 1;
            return result;
        }
        if tag == Tag::T_Param && self.in_sub != 0 {
            return Ok(n);
        }
        if let Some(ph) = node.cast::<sys::PlaceHolderVar>() {
            if super::super::placeholder::placeholder_is_expr(self.plan.inputs().planner, ph)? {
                return self.step(ph.phexpr().map_or(0, |expr| u64_p(expr.as_ptr())));
            }
            if crate::plan::tail::rows_out::ph_below_join(opt_abi(Some(node)))
                && let Some(var) = self.column(node)?
            {
                return Ok(var);
            }
        }
        if matches!(
            tag,
            Tag::T_PlaceHolderVar | Tag::T_Param | Tag::T_SubLink | Tag::T_SubPlan | Tag::T_Aggref | Tag::T_WindowFunc
        ) {
            self.ok = false;
            return Ok(n);
        }
        if let Some(test) = node.cast::<sys::NullTest>()
            && !test.argisrow()
        {
            // SAFETY: doc_present_var only inspects the current aggregate plan.
            let plan = unsafe { PgRef::from_raw(ptr::from_mut(self.plan).cast()) };
            let present = join_host::complex::tail::doc_present_var(plan, opt_abi(test.arg()))?;
            if present.is_some() {
                let copy = join_host::complex::copy_null_test(opt_abi(Some(node)), present)?;
                return self.step(u64_p(copy.as_ptr()));
            }
        }
        if let Some(var) = self.column(node)? {
            return Ok(var);
        }
        if tag == Tag::T_Var {
            self.ok = false;
            return Ok(n);
        }
        if matches!(
            tag,
            Tag::T_CaseExpr | Tag::T_CoalesceExpr | Tag::T_MinMaxExpr | Tag::T_RowCompareExpr | Tag::T_JsonExpr
        ) || node
            .cast::<sys::BoolExpr>()
            .is_some_and(|b| matches!(b.boolop(), sys::BoolExprType::AND_EXPR | sys::BoolExprType::OR_EXPR))
        {
            return self.short(n);
        }
        join_host::mutate_expr(n, self)
    }
}
pub(crate) fn pair_expr<'a>(
    plan: &mut CAggPlan,
    expr: PgRef<'a, sys::Node>,
) -> Result<Option<PgRef<'a, sys::Node>>, SiftError> {
    let p = ptr::from_mut(plan);
    let e = expr.as_ptr().cast();
    let start = if crate::plan::cte::cols::plan_unnest_keys_rs(unsafe { borrow_node(p) })? {
        // SAFETY: the plan stays live while its join expression is rewritten.
        let plan = unsafe { borrow_node(p) };
        crate::plan::cte::cols_api::json_expression(plan, opt_abi(Some(expr)), false, false)?.as_ptr()
    } else {
        e
    };
    let mut ctx = PairCtx { plan, in_sub: 0, in_short: &core::cell::Cell::new(0), ok: true };
    let out = ctx.step(u64_p(start))?;
    // SAFETY: the mutator returns a node in the same planner context as its input.
    Ok(if ctx.ok { unsafe { PgRef::from_raw(p_u64(out)) } } else { None })
}
pub(crate) fn rel_index_key(
    root: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'_, sys::RelOptInfo>,
    expr: Node<'_>,
) -> Result<bool, SiftError> {
    if rel.indexlist().is_empty() {
        return Ok(false);
    }
    let mut operand = opt_abi(Some(expr));
    if rel.reloptkind() == sys::RelOptKind::RELOPT_OTHER_MEMBER_REL {
        let adjusted = crate::plan::host::pg::ast_adjust_appendrel(
            operand.as_ptr(),
            root.as_ptr().cast(),
            rel.as_ptr().cast(),
            rel.top_parent().as_ptr().cast(),
        )?;
        // SAFETY: adjustment creates a live expression for this member relation.
        operand = unsafe { PgRef::from_raw(adjusted) };
    }
    for index in rel.indexlist().of::<sys::IndexOptInfo>() {
        for key in 0..index.nkeycolumns() {
            if crate::plan::host::pg::index_operand(opt_abi(Some(index)), operand, key.into())? != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::plan::join::search) fn make_join_path<'a>(
    joinrel: PgRef<'a, sys::RelOptInfo>,
    op: PgRef<'a, sys::Path>,
    ip: PgRef<'a, sys::Path>,
    jtype: u32,
    jointype: i32,
    restrictlist: PgListRef<'a, sys::Node>,
    nequi: i32,
    vec_child: bool,
    lists: [PgListRef<'a, sys::Node>; 4],
    build_bytes: f64,
    rows: f64,
    parallel_aware: bool,
    parallel_workers: i32,
) -> Result<crate::plan::host::pg::PathCandidate<'a>, SiftError> {
    let gucs = pg_cost_gucs()?;
    let hmem = join_host::ext::budgets(0)?[0];
    let dis_hj = !gucs.enable_hashjoin && (gucs.enable_mergejoin || gucs.enable_nestloop);
    let nparts =
        if build_bytes > (hmem / 2) as f64 { f64::from(sift_spill_nparts(build_bytes as u64, hmem / 2)) } else { 1.0 };
    let probe_bytes = sift_shape_build_bytes(op.rows(), op.pathtarget().map_or(0.0, |t| f64::from(t.width()))) as f64;
    let costs = compute_join_path_costs(&JoinPathCostIn {
        build_bytes,
        hash_mem_bytes: hmem,
        nparts,
        probe_bytes,
        blcksz: f64::from(gucs.blcksz),
        seq_page_cost: gucs.seq_page_cost,
        cpu_tuple_cost: gucs.cpu_tuple_cost,
        cpu_operator_cost: gucs.cpu_operator_cost,
        disable_cost: gucs.disable_cost,
        nequi,
        vec_child,
        dis_hj,
        op_startup: op.startup_cost(),
        op_total: op.total_cost(),
        op_rows: op.rows(),
        ip_total: ip.total_cost(),
        ip_rows: ip.rows(),
        out_rows: rows,
    });
    let dis_nodes = crate::plan::host::pg::disabled_nodes(op.as_ptr().cast())? as i32
        + crate::plan::host::pg::disabled_nodes(ip.as_ptr().cast())? as i32
        + i32::from(dis_hj);
    let psafe = joinrel.consider_parallel() && op.parallel_safe() && ip.parallel_safe();
    let bbu = build_bytes as u64;
    let hdr = list_make_ints(&[jtype as i32, (bbu as u32) as i32, ((bbu >> 32) as u32) as i32])?;
    let jt_node = join_host::make_integer(jointype as i64 as u64)?;
    let [okeys, ikeys, resid, post] = lists.map(|l| u64_p(l.as_ptr()));
    let priv_list =
        join_host::complex::make_list(&[hdr, okeys, ikeys, resid, post, jt_node, u64_p(restrictlist.as_ptr())])?
            .as_ptr()
            .cast::<PgNode>();
    let cpaths = join_host::complex::make_list(&[u64_p(op.as_ptr()), u64_p(ip.as_ptr())])?.as_ptr().cast::<PgNode>();
    // SAFETY: the fresh lists contain private nodes and the two live input paths respectively.
    let (private, children) = unsafe { (PgListRef::from_raw(priv_list.cast()), PgListRef::from_raw(cpaths.cast())) };
    join_host::complex::tail::join_custom_path(
        0,
        joinrel,
        [costs.startup, costs.total, rows],
        private,
        children,
        dis_nodes,
        parallel_aware,
        psafe,
        parallel_workers,
    )
}
