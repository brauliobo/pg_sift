use super::{HOST, choices, errors};
use crate::ile::safety;
use crate::pg::planner_node;
use crate::plan::host::pg::RelationPaths;
use crate::plan::{
    abi::join::CSiftAggJoinShape,
    host::{inlines, join, pg},
    join::pg::{pg_cost_gucs, u64_p},
};
use sift_col_api::agg_join::{
    dim_guard,
    host::{JoinHost, join_keeps_side},
};
use sift_host::SiftError;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef, PgSet},
    exprs, planner,
};
use sift_pg_sys::pg as sys;
use sift_planner::join::{
    empty_reads::{
        EmptyPathStep, EmptyReadsState, SAGG_EMPTY_FIRST, STEP_GATHER, STEP_JOIN, STEP_SCAN, eval_empty_reads_all,
    },
    order_plan::{JOIN_KIND_HASH, JOIN_KIND_MERGE, JOIN_KIND_NEST},
    shape_plan::RelSet,
};

type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Path<'a> = PgRef<'a, sys::Path>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;
type List<'a> = PgListRef<'a, sys::Node>;
type Found = Result<bool, SiftError>;

fn may_vary(root: Root<'_>, nested: bool) -> Found {
    use sift_pg_base::pg::tree;
    if !nested && root.parent_root().is_none() {
        return Ok(false);
    }
    let Some(query) = root.parse() else { return Ok(true) };
    let mut level = Some(root);
    while let Some(current) = level {
        let Some(q) = current.parse() else { return Ok(true) };
        if q.command_type() != sys::CmdType::CMD_SELECT || q.has_modifying_cte() || !q.row_marks().is_empty() {
            return Ok(true);
        }
        level = if nested { None } else { current.parent_root() };
    }
    if !root.plan_params().is_empty()
        || safety::planned_query_has_outer_refs_impl(root)?
        || planner::is_volatile(Some(query.node()))?
    {
        return Ok(true);
    }
    let mut check = |node: PgRef<'_, sys::Node>| {
        pg::ast_check_stack()?;
        if let Some(param) = node.cast::<sys::Param>() {
            return Ok(Some(
                param.paramkind() == sys::ParamKind::PARAM_EXEC
                    && (!nested || safety::init_plan_of(root, param).is_none()),
            ));
        }
        if let Some(plan) = node.cast::<sys::SubPlan>() {
            let Some((child, _)) = safety::planned_as(root, plan) else { return Ok(Some(true)) };
            if may_vary(child, true)? {
                return Ok(Some(true));
            }
        }
        Ok(None)
    };
    Ok(tree::finds(Some(query.node()), true, &mut check)? || tree::finds(root.init_plans().node(), true, &mut check)?)
}

pub(super) fn ids(path: Path<'_>) -> PgSet<'_> {
    let Some(parent) = path.parent() else { return PgSet::EMPTY };
    if matches!(parent.reloptkind().0, 2 | 3) { parent.top_parent_relids() } else { parent.relids() }
}
fn not_null(root: Root<'_>, node: PgRef<'_, sys::Node>) -> Found {
    let Some(v) = exprs::unrelabeled(node).and_then(PgRef::cast::<sys::Var>) else { return Ok(false) };
    if v.varlevelsup() != 0 || v.varattno() <= 0 || !v.varnullingrels().is_empty() {
        return Ok(false);
    }
    let Some(entry) = root.rte(v.varno() as u32) else { return Ok(false) };
    if entry.rtekind() != sys::RTEKind::RTE_RELATION || entry.inh() || !matches!(entry.relkind() as u8, b'r' | b'm') {
        return Ok(false);
    }
    let nn = join::ext::attribute_nulls(entry.relid().into(), v.varattno() as u64)?;
    Ok(nn[0] != 0 && nn[1] != 0)
}
fn keys_non_null(root: Root<'_>, clauses: List<'_>, rels: PgSet<'_>) -> Found {
    if clauses.is_empty() {
        return Ok(false);
    }
    let r = u64_p(root.as_ptr());
    let bms = u64_p(rels.as_ptr());
    let nonempty = dim_guard::dim_provably_non_empty(&HOST, r, bms, false)?;
    for ri in clauses.of::<sys::RestrictInfo>() {
        let Some(op) = ri.clause().and_then(PgRef::cast::<sys::OpExpr>) else { return Ok(false) };
        let args = op.args();
        let (Some(a), Some(b), 2) = (args.get(0), args.get(1), args.len()) else { return Ok(false) };
        let l = planner::varnos(Some(root), a)?;
        let right = planner::varnos(Some(root), b)?;
        if l.is_empty() && right.is_empty() {
            return Ok(false);
        }
        let key = if l.is_subset(rels) && !right.overlaps(rels) {
            a
        } else if right.is_subset(rels) && !l.overlaps(rels) {
            b
        } else {
            return Ok(false);
        };
        if safety::planned_expression_raises(root, Some(key))?
            || (!not_null(root, key)?
                && !(nonempty && dim_guard::dim_expr_non_null(&HOST, r, u64_p(key.as_ptr()), &HOST.bms_read(bms)?)?))
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) struct FactReads<'a> {
    pub root: Root<'a>,
    pub fact: u32,
    pub elements: PgSet<'a>,
    pub probe: Option<bool>,
}
impl FactReads<'_> {
    fn step(
        &self,
        path: Path<'_>,
        jp: PgRef<'_, sys::JoinPath>,
        s: Path<'_>,
        o: Path<'_>,
        outer: bool,
    ) -> Result<EmptyPathStep, SiftError> {
        let rels = ids(o);
        let kind = pg::join_type(jp.jointype().0 as u64)? as i32;
        let mut st = EmptyPathStep {
            step_kind: STEP_JOIN,
            join_kind: JOIN_KIND_NEST,
            outer,
            outer_first: true,
            keeps_o: join_keeps_side(kind, !outer),
            keeps_s: join_keeps_side(kind, outer),
            hash_keeps_outer: join_keeps_side(kind, true),
            o_rels: RelSet::from_slice(&rels.iter().collect::<Vec<_>>()),
            o_is_elem: !self.elements.is_empty() && rels.iter().eq(self.elements.iter()),
            o_overlaps_elem: rels.overlaps(self.elements),
            o_param_null: o.param_info().is_none(),
            s_param_null: s.param_info().is_none(),
            s_fact_serial_seq_scan: s.pathtype() == sys::NodeTag::T_SeqScan
                && !s.parallel_aware()
                && s.parent().is_some_and(|p| p.reloptkind().0 == 0 && p.relid() == self.fact),
            ..Default::default()
        };
        let mut clauses = PgListRef::NIL;
        if let Some(hash) = path.cast::<sys::HashPath>() {
            st.join_kind = JOIN_KIND_HASH;
            st.outer_first = inlines::sift_agg_join_hash_outer_first(planner_node(&hash.as_ptr().cast()));
            clauses = hash.path_hashclauses();
        } else if let Some(merge) = path.cast::<sys::MergePath>() {
            st.join_kind = JOIN_KIND_MERGE;
            st.merge_sorts_outer = inlines::sift_agg_join_merge_sorts_outer(planner_node(&merge.as_ptr().cast()))?;
            st.merge_has_innersort = !merge.innersortkeys().is_empty();
            clauses = merge.path_mergeclauses();
            st.merge_has_clauses = !clauses.is_empty();
            let parent = path.parent().map_or(PgSet::EMPTY, |p| p.relids());
            st.merge_only_merge_quals = jp.joinrestrictinfo().of::<sys::RestrictInfo>().all(|ri| {
                (!parent.is_empty() && (ri.is_pushed_down() || !ri.required_relids().is_subset(parent)))
                    || clauses.of::<sys::RestrictInfo>().any(|c| c == ri)
            });
        }
        let hash = st.join_kind == JOIN_KIND_HASH;
        if self.probe == Some(true)
            && st.join_kind == JOIN_KIND_NEST
            && outer
            && let Some(info) = o.param_info()
        {
            st.o_ppi_may_raise = safety::rinfos_may_raise_impl(info.ppi_clauses())?;
        }
        if self.probe.is_none() && st.o_param_null {
            let root = u64_p(self.root.as_ptr());
            let bms = u64_p(rels.as_ptr());
            st.non_empty = dim_guard::join_dim_provably_non_empty(&HOST, root, u64_p(path.as_ptr()), bms)?;
            st.any_row =
                !st.non_empty && !outer && st.outer_first && dim_guard::dim_provably_non_empty(&HOST, root, bms, true)?;
        }
        let need = if let Some(raises) = self.probe {
            raises && st.keeps_o && (hash || st.s_param_null)
        } else if st.keeps_s {
            false
        } else if hash {
            !st.hash_keeps_outer && st.any_row
        } else {
            st.join_kind == JOIN_KIND_MERGE
                && ((st.any_row && st.merge_has_innersort)
                    || (st.keeps_o
                        && !st.non_empty
                        && st.o_param_null
                        && st.merge_has_clauses
                        && st.merge_only_merge_quals
                        && st.o_rels.len() == 1))
        };
        if need {
            if self.probe.is_some() && !hash {
                clauses = jp.joinrestrictinfo()
            }
            st.keys_non_null = keys_non_null(self.root, clauses, rels)?;
        }
        Ok(st)
    }
    fn spine(&self, mut path: Path<'_>) -> Result<Vec<EmptyPathStep>, SiftError> {
        let mut steps = Vec::new();
        loop {
            if let Some(input) = path.whole_input() {
                if path.cast::<sys::GatherPath>().is_some() || path.cast::<sys::GatherMergePath>().is_some() {
                    steps.push(EmptyPathStep { step_kind: STEP_GATHER, ..Default::default() });
                }
                path = input;
                continue;
            }
            if let Some(jp) = path.cast::<sys::JoinPath>()
                && let (Some(a), Some(b)) = (jp.outerjoinpath(), jp.innerjoinpath())
            {
                let outer = ids(a).contains(self.fact);
                let (s, o) = if outer { (a, b) } else { (b, a) };
                if outer || ids(b).contains(self.fact) {
                    steps.push(self.step(path, jp, s, o, outer)?);
                    path = s;
                    continue;
                }
            }
            let scan = join::complex::jpg_path_tag_and_sub(planner_node(&path.as_ptr().cast())).2;
            steps.push(EmptyPathStep { step_kind: if scan { STEP_SCAN } else { 1 }, ..Default::default() });
            return Ok(steps);
        }
    }
    pub fn evaluate<'path>(
        &self,
        regular: impl IntoIterator<Item = Path<'path>>,
        partial: impl IntoIterator<Item = Path<'path>>,
        track_none: bool,
    ) -> Result<EmptyReadsState, SiftError> {
        let regular = regular.into_iter().map(|p| self.spine(p)).collect::<Result<Vec<_>, _>>()?;
        let mut parallel = Vec::new();
        for path in partial {
            if !errors::has_custom_path(Some(path), true)? {
                parallel.push(self.spine(path)?)
            }
        }
        let mut state =
            eval_empty_reads_all(&regular, &parallel, self.probe.is_some(), self.probe == Some(true), track_none);
        if state.reads == SAGG_EMPTY_FIRST && may_vary(self.root, false)? {
            state = EmptyReadsState::unknown();
        }
        Ok(state)
    }
    pub fn output(&self, out: Rel<'_>, track_none: bool) -> Result<EmptyReadsState, SiftError> {
        let lists = RelationPaths::new(out);
        let regular = choices::paths(self.root, &lists, choices::Purpose::Reads)?;
        let partial = if out.consider_parallel() && pg_cost_gucs()?.max_parallel_workers_per_gather > 0 {
            lists.partial()
        } else {
            PgListRef::NIL
        };
        self.evaluate(regular, partial.of::<sys::Path>(), track_none)
    }
}
pub(super) fn mask(root: Root<'_>, out: Option<Rel<'_>>, sh: &CSiftAggJoinShape) -> Result<u32, SiftError> {
    // SAFETY: both relations belong to the live join shape.
    let (fact, elem) =
        unsafe { (planner::live::<sys::RelOptInfo, _>(sh.fact)?, PgRef::<sys::RelOptInfo>::from_raw(sh.elem.cast())) };
    if !safety::planned_clauses_raise(root, fact.baserestrictinfo())? {
        return Ok(0);
    }
    let reads =
        FactReads { root, fact: fact.relid(), elements: elem.map_or(PgSet::EMPTY, |e| e.relids()), probe: None };
    let state = reads.output(out.ok_or_else(|| SiftError::invariant("missing join output"))?, false)?;
    if state.merge_preserved.is_empty() {
        return Ok(0);
    }
    Ok(dimension_mask(sh, &state.merge_preserved, false).1)
}
pub(super) fn dimension_mask(sh: &CSiftAggJoinShape, target: &RelSet, require_all: bool) -> (bool, u32) {
    use sift_col_api::agg_join::host::{star_emptied_by_dim, star_preserves_only_dim};
    if target.is_empty() {
        return (true, 0);
    }
    let n = if sh.semi || !sh.test_dims.is_null() { sh.nmain } else { sh.nd };
    let mut mask = 0;
    let mut covered = RelSet::default();
    for (i, d) in sh.dim.iter().take(n as usize).enumerate() {
        if !star_preserves_only_dim(d.mode) && !(require_all && star_emptied_by_dim(d.mode)) {
            continue;
        }
        // SAFETY: each dimension keeps its planner-owned relation set.
        let ids = unsafe { PgSet::from_raw(d.rels.cast()) };
        let ids = RelSet::from_slice(&ids.iter().collect::<Vec<_>>());
        if ids.as_slice().iter().all(|&id| target.contains(id)) {
            mask |= 1 << i;
            covered = covered.union(&ids);
        }
    }
    if require_all && &covered != target { (false, 0) } else { (true, mask) }
}
