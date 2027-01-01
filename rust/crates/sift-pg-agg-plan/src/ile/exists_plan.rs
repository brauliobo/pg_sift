use super::exists_rel::{PlainRelDim, exists_plain_rel_dim_impl};
use super::key_rels::{Clause, Rel, Root, clauses, raw, raw_root};
use super::keys_src::{CSiftAggKey, unique_index_on};
use super::lat_plan::lateral_join_dim_impl;
use super::native;
use super::safety::{node_may_raise_impl, planned_query_may_raise_impl, rinfos_may_raise_impl};
use crate::abi::consts::{RTE_FUNCTION, RTE_RESULT, SAGG_J_INNER_EQUI, SAGG_J_LEFT_EQUI};
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, copy_object, list_append, list_copy, list_len, pg_alloc_in, remap_var, reset_subquery, tree_mutate,
    u64_ptr,
};
use crate::plan::abi::join::{CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::abi::rewrite::AGG_REFUSE_JSON_ORDER;
pub use crate::plan::abi::unnest::CSiftAggExistsSplit;
use crate::plan::consts::{AGG_REFUSE_JOIN, AGG_REFUSE_WHERE};
use crate::plan::expr::compile::pgexpr_plan_ok;
use crate::plan::join::pg::{SAGG_RCAT_BUDGET, SAGG_RCAT_CHILD_UNAVAIL, SAGG_RCAT_EVAL_ORDER, SAGG_RCAT_SHAPE, u64_p};
use crate::plan::join::plan::{join_role, unique_on_keys};
use crate::plan::join::search::exports::join_dim_rel_ok;
use crate::plan::join::shape::join_add_dim;
use crate::plan::pb::refuse::single_refused;
use crate::plan::unnest::exists::inits::exists_has_subplan_param_inner;
use crate::plan::unnest::jsonb::{unnest_array_ok_inner, unnest_exists_rte_inner};
use core::{mem, ptr};
use sift_abi::PgList;
use sift_host::SiftError;
use sift_ht::exists_driver::{
    EX_REFUSE_CHILD_UNAVAIL, EX_REFUSE_DIM_BUDGET, EX_REFUSE_DIM_RAISE, EX_REFUSE_FILTER_RAISE, EX_REFUSE_MAX_DIMS,
    EX_REFUSE_SUBQUERY_RAISE, EX_REFUSE_WHERE_SHAPE, ExClauseMeta, ExExtendMeta, ExMainDims, ExPtr, ExRelClauses,
    ExSubMeta, ExTestDimPost, ExistsPlanHost,
};
use sift_ht::exists_plan::{
    EX_J_INNER_EQUI, EX_J_LEFT_EQUI, EX_J_RANGE_SMALL, EX_J_RIGHT_EQUI, ExDateRangeIr, ExEcIr, ExMainDimIr,
    ExProbeVarIr, ExRelIr, ExSjIr, ExTestDimIr, ExTestKeyIr, ex_star_preserves_dim,
};
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::{exprs, planner};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::{Node, pg as sys};
pub(super) fn exists_plan(node: PgRef<'_, Node>) -> Option<PgRef<'_, sys::SubPlan>> {
    node.cast::<sys::SubPlan>().filter(|sp| sp.sub_link_type() == sys::SubLinkType::EXISTS_SUBLINK)
}
pub fn exists_subplan_impl(clause: *const sift_abi::PgNode) -> Result<*const sift_abi::PgNode, SiftError> {
    // SAFETY: clause is the optional expression supplied by the join planner.
    let expr = unsafe { PgRef::from_raw(clause.cast()) };
    Ok(raw(expr.and_then(exists_plan).map(|sp| sp.node())))
}
pub(crate) fn subplan_arg<'a>(
    sp: PgRef<'a, sys::SubPlan>,
    param: PgRef<'_, sys::Param>,
) -> Option<PgRef<'a, sift_pg_sys::Node>> {
    if param.paramkind() != sys::ParamKind::PARAM_EXEC {
        return None;
    }
    let at = sp.par_param().iter().position(|id| id == param.paramid())?;
    sp.args().get(at)
}
pub(super) fn subst_subplan<'a>(
    node: PgRef<'a, Node>,
    sp: PgRef<'a, sys::SubPlan>,
    map: &[u32],
) -> Result<Option<PgRef<'a, Node>>, SiftError> {
    let mut valid = true;
    let expr = tree_mutate(node.as_ptr().cast(), false, 0, |n| {
        // SAFETY: the expression mutator visits live planner nodes.
        let current = unsafe { planner::live::<Node, _>(n)? };
        if !map.is_empty()
            && let Some(var) = current.cast::<sys::Var>()
        {
            let mapped = map.get(var.varno() as usize).copied().unwrap_or(0);
            valid &= var.varlevelsup() == 0 && mapped != 0;
            if !valid {
                return Ok(MutAction::Replace(n));
            }
            let v = copy_object(n)?;
            remap_var(v, Some(u64::from(mapped)), None, None);
            return Ok(MutAction::Replace(v));
        }
        if let Some(param) = current.cast::<sys::Param>() {
            if param.paramkind() == sys::ParamKind::PARAM_EXTERN {
                return Ok(MutAction::Replace(copy_object(n)?));
            }
            if let Some(arg) = subplan_arg(sp, param) {
                return Ok(MutAction::Replace(copy_object(arg.as_ptr().cast())?));
            }
            valid &= map.is_empty();
            return Ok(MutAction::Replace(n));
        }
        if !map.is_empty()
            && matches!(
                current.tag(),
                sys::NodeTag::T_SubPlan | sys::NodeTag::T_AlternativeSubPlan | sys::NodeTag::T_PlaceHolderVar
            )
        {
            valid = false;
            return Ok(MutAction::Replace(n));
        }
        Ok(MutAction::Recurse)
    })?;
    // SAFETY: the mutated expression lives alongside the input in the planner context.
    Ok(if valid { unsafe { PgRef::from_raw(expr.cast()) } } else { None })
}
#[derive(Debug)]
pub struct IleExHost<'a> {
    pub root: Root<'a>,
    pub sub: Option<Root<'a>>,
    pub sh: &'a mut CSiftAggJoinShape,
    pub ri: Option<Clause<'a>>,
    pub sp: PgRef<'a, sys::SubPlan>,
    pub mode: u32,
    pub td: *mut CSiftAggExistsTestDim,
    pub map: Vec<u32>,
    pub outer_resid_len: i32,
}
fn clause_meta(item: PgRef<'_, sys::RestrictInfo>) -> ExClauseMeta {
    ExClauseMeta { ri: ExPtr(u64_p(item.as_ptr())), pushed_down: item.is_pushed_down(), ..Default::default() }
}
impl<'a> IleExHost<'a> {
    fn sub_root(&self) -> Result<Root<'a>, SiftError> {
        self.sub.ok_or_else(|| SiftError::invariant("the subquery has no planner state"))
    }
    fn sub_rel(&self, rti: u32) -> Result<Rel<'a>, SiftError> {
        self.sub_root()?.rel(rti).ok_or_else(|| SiftError::invariant("the subquery has no such relation"))
    }
    fn nmain(&self) -> usize {
        let s = &*self.sh;
        let n = if s.semi || !s.test_dims.is_null() { s.nmain } else { s.nd };
        n.clamp(0, 16) as usize
    }
    fn closing_right_idx(&self) -> Option<usize> {
        let s = &*self.sh;
        let nm = self.nmain();
        for i in (0..nm).rev() {
            let d = &s.dim[i];
            if d.closing && ex_star_preserves_dim(d.mode as i32) {
                return (d.mode as i32 == EX_J_RIGHT_EQUI).then_some(i);
            }
        }
        None
    }
    fn element_rel(&self, entry: PgRef<'a, sys::RangeTblEntry>, rel: Rel<'a>) -> Result<Rel<'a>, SiftError> {
        let source = entry.as_ptr();
        let (kind, rte, lateral) = if entry.rtekind() == sys::RTEKind::RTE_FUNCTION
            && let Some(list) = entry.functions().node()
            && let Some(fns) = subst_subplan(list, self.sp, &self.map)?
        {
            let rte = native::make_ptr(8, 5, source, 1, fns.as_ptr(), 0, ptr::null_mut(), 0, ptr::null_mut())?;
            (RTE_FUNCTION, rte, planner::varnos(Some(self.root), fns)?.as_ptr())
        } else {
            (
                u64::from(RTE_RESULT),
                native::make_ptr(8, 5, source, 0, 1, 0, ptr::null_mut(), 0, ptr::null_mut())?,
                ptr::null_mut(),
            )
        };
        let rti = leaf::append_rte(raw_root(self.root), rte)?;
        let target = planner::empty_target()?.as_ptr();
        let new = native::make_ptr(8, 6, 0, rti, kind, target, ptr::null_mut(), lateral, rel.as_ptr().cast())?;
        // SAFETY: the planner allocated a relation for the new range table entry.
        unsafe { planner::live(new) }
    }
    fn in_root(&self, ri: Clause<'a>) -> Result<Option<Clause<'a>>, SiftError> {
        let Some(expr) = ri.clause() else { return Ok(None) };
        let Some(cl) = subst_subplan(expr, self.sp, &self.map)? else { return Ok(None) };
        if ri.has_clone() || ri.is_clone() || node_may_raise_impl(cl.as_ptr().cast())? {
            return Ok(None);
        }
        let c = native::change_ptr(raw_root(self.root), 8, cl.as_ptr(), 0)?;
        leaf::restriction_flags(c, ri.is_pushed_down().into(), ri.pseudoconstant().into())?;
        // SAFETY: make_simple_restrictinfo returns a new restriction in the root context.
        unsafe { planner::live(c).map(Some) }
    }
}
impl ExistsPlanHost for IleExHost<'_> {
    fn extend_meta(&mut self, is_td: bool) -> Result<ExExtendMeta, SiftError> {
        let s = *self.sh;
        let nm = self.nmain();
        let cd_idx = self.closing_right_idx();
        let any_other_preserves =
            is_td && (0..nm).any(|d| ex_star_preserves_dim(s.dim[d].mode as i32) && Some(d) != cd_idx);
        let (ri_pushed, ri_clone, ri_outer_empty, closing_match) = if let Some(ri) = self.ri {
            let cm = if let Some(ci) = cd_idx {
                native::change_bool(ri.outer_relids().as_ptr().cast::<sift_abi::PgNode>(), 3, s.dim[ci].rels, 0)?
                    && native::expression_bool(ri.required_relids().as_ptr().cast(), 7, s.dim[ci].under)?
            } else {
                false
            };
            (ri.is_pushed_down(), ri.is_clone(), ri.outer_relids().is_empty(), cm)
        } else {
            (false, false, false, false)
        };
        Ok(ExExtendMeta {
            has_sp: true,
            sh_semi: s.semi,
            sh_has_elem: !s.elem.is_null(),
            sp_use_ht: self.sp.use_hash_table(),
            sp_has_testexpr: self.sp.testexpr().is_some(),
            args_match: self.sp.args().len() == self.sp.par_param().len(),
            has_ri: self.ri.is_some(),
            ri_pushed,
            ri_clone,
            ri_outer_empty,
            closing_match,
            any_other_preserves,
            plan_id: self.sp.plan_id(),
            sh_nd: s.nd,
        })
    }
    fn sub_meta(&mut self, plan_id: i32) -> Result<ExSubMeta, SiftError> {
        let (sub, q) = super::raise::subquery(self.root, plan_id)
            .ok_or_else(|| SiftError::invariant("missing EXISTS subquery"))?;
        self.sub = Some(sub);
        let query_ok = !q.has_aggs()
            && !q.has_window_funcs()
            && !q.has_target_srfs()
            && !q.has_sub_links()
            && !q.has_for_update()
            && q.group_clause().is_empty()
            && q.having_qual().is_none()
            && q.limit_count().is_none()
            && q.limit_offset().is_none()
            && q.set_operations().is_none()
            && q.cte_list().is_empty()
            && q.row_marks().is_empty()
            && q.distinct_clause().is_empty()
            && sub.placeholder_list().is_empty();
        let volatile = query_ok && native_ast::volatile(q.as_ptr().cast())? != 0;
        let relations = sub.simple_rel_array_size().max(1) as u32;
        let is_table = |rti| sub.rel(rti).is_some_and(|rel| rel.rtekind() == sys::RTEKind::RTE_RELATION);
        let mut ecs = Vec::new();
        for class in sub.eq_classes().of::<sys::EquivalenceClass>() {
            let sources = class.ec_sources();
            ecs.push(ExEcIr {
                has_const: class.ec_has_const(),
                nmembers: class.ec_members().len() as i32,
                nsources: sources.len() as i32,
                all_sources_have_plain: clauses(sources).all(|source| source.clause_relids().iter().any(is_table)),
            });
        }
        let kind = |rel: Rel<'_>| match rel.rtekind() {
            _ if rel.reloptkind() != sys::RelOptKind::RELOPT_BASEREL => 0,
            sys::RTEKind::RTE_FUNCTION => 1,
            sys::RTEKind::RTE_SUBQUERY if !rel.lateral_relids().is_empty() => 2,
            sys::RTEKind::RTE_RELATION if rel.lateral_relids().is_empty() => 3,
            _ => 4,
        };
        let rels = (1..relations).map(|relid| ExRelIr { relid, kind: sub.rel(relid).map_or(0, kind) }).collect();
        let mut sjs = Vec::new();
        for join in sub.join_info_list().of::<sys::SpecialJoinInfo>() {
            let mut rhs = join.min_righthand().iter();
            let member = rhs.next().filter(|_| rhs.next().is_none());
            let commute =
                [join.commute_above_l(), join.commute_above_r(), join.commute_below_l(), join.commute_below_r()];
            sjs.push(ExSjIr {
                is_left: join.jointype() == sys::JoinType::JOIN_LEFT
                    || (join.jointype() == sys::JoinType::JOIN_ANTI && member.is_some_and(is_table)),
                rh_singleton: member.is_some(),
                commute_empty: commute.iter().all(|s| s.is_empty()),
                rh_relid: member.unwrap_or(0),
            });
        }
        Ok(ExSubMeta { query_ok, volatile, max_relid: relations as usize, ecs, rels, sjs })
    }
    fn init_elem_and_map(&mut self, is_td: bool, elem_id: u32, lat_ids: &[u32]) -> Result<bool, SiftError> {
        unsafe {
            let sub = self.sub_root()?;
            let arr_sz = sub.simple_rel_array_size() as usize;
            let el = self.sub_rel(elem_id)?;
            if !el.lateral_relids().is_empty() {
                return Ok(false);
            }
            let Some(sub_rte) = sub.rte(elem_id) else { return Ok(false) };
            let mut rte = CSiftAggElemRte::default();
            if !unnest_exists_rte_inner(sub_rte, self.sp, &mut rte)? {
                return Ok(false);
            }
            let fact = self.sh.fact;
            if !unnest_array_ok_inner(self.root, planner::live(fact)?, PgRef::from_raw(rte.array.cast()))? {
                return Ok(false);
            }
            self.map = vec![0u32; arr_sz];
            let erel = self.element_rel(sub_rte, el)?;
            self.map[elem_id as usize] = erel.relid();
            let erel = erel.as_ptr();
            let s = &mut *self.sh;
            if is_td {
                let tdp = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggExistsTestDim>(), true)?
                    .cast::<CSiftAggExistsTestDim>();
                *tdp = CSiftAggExistsTestDim {
                    ri: self.ri.map_or(ptr::null(), |ri| ri.as_ptr()),
                    sp: self.sp.as_ptr(),
                    sub: sub.as_ptr().cast(),
                    elem_rel: erel.cast(),
                    rte,
                    mode: self.mode,
                    dim: s.nd,
                    ndims: lat_ids.len() as i32,
                    stage: -1,
                    outer_covered: false,
                    elem_quals: ptr::null_mut(),
                    resid: ptr::null_mut(),
                };
                self.td = tdp;
                if s.test_dims.is_null() {
                    s.nmain = s.nd;
                }
                s.test_dims = list_append(list_copy(s.test_dims)?, tdp.cast())?;
            } else {
                s.rte = rte;
                s.elem = erel.cast();
                s.semi = true;
                s.nmain = s.nd;
            }
            for &lid in lat_ids {
                let orig = native::rte_ptr(sub.as_ptr().cast(), u64::from(lid))?;
                let cp = native::make_ptr(8, 5, orig, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
                reset_subquery(cp);
                self.map[lid as usize] = leaf::append_rte(raw_root(self.root), cp)? as u32;
            }
            self.outer_resid_len = list_len(s.resid.cast());
            Ok(true)
        }
    }
    fn elem_base_quals(&mut self, is_td: bool, elem_id: u32) -> Result<bool, SiftError> {
        unsafe {
            let el = self.sub_rel(elem_id)?;
            let eout = if is_td { (*self.td).elem_rel } else { self.sh.elem };
            let eout_relids = planner::live::<sys::RelOptInfo, _>(eout)?.relids();
            for item in el.baserestrictinfo().of::<sys::RestrictInfo>() {
                let Some(restriction) = self.in_root(item)? else { return Ok(false) };
                let c = restriction.as_ptr().cast();
                let Some(expr) = restriction.clause() else { return Ok(false) };
                if planner::varnos(Some(self.root), expr)?.iter().all(|r| eout_relids.contains(r)) {
                    leaf::append_restriction(eout.cast(), c)?;
                } else if is_td {
                    (*self.td).resid = list_append((*self.td).resid, c)?;
                } else {
                    self.sh.resid = list_append(self.sh.resid, c)?;
                }
            }
            Ok(true)
        }
    }
    fn rel_join_quals(
        &mut self,
        rel_id: u32,
        plain_ids: &[u32],
        left_flags: &[bool],
    ) -> Result<Vec<ExClauseMeta>, SiftError> {
        let is_left = |id: u32| left_flags.get(id as usize).copied().unwrap_or(true);
        let clauses = self.sub_rel(rel_id)?.joininfo();
        Ok(clauses
            .of::<sys::RestrictInfo>()
            .map(|item| {
                let mut plain = plain_ids.iter().filter(|&&id| item.required_relids().contains(id)).peekable();
                ExClauseMeta {
                    overlaps_plain: plain.peek().is_some(),
                    any_inner_plain: plain.any(|&id| !is_left(id)),
                    ..clause_meta(item)
                }
            })
            .collect())
    }
    fn push_root_resid(&mut self, is_td: bool, ri: ExPtr) -> Result<bool, SiftError> {
        // SAFETY: clause_meta registered this live restriction with the EXISTS driver.
        let source = unsafe { planner::live(u64_ptr::<sift_abi::PgNode>(ri.0))? };
        let Some(clause) = self.in_root(source)? else { return Ok(false) };
        let c = clause.as_ptr().cast();
        if is_td {
            unsafe { (*self.td).resid = list_append((*self.td).resid, c)? };
        } else {
            self.sh.resid = list_append(self.sh.resid, c)?;
        }
        Ok(true)
    }
    fn rel_on_and_base_clauses(&mut self, rel_id: u32, is_left: bool) -> Result<ExRelClauses, SiftError> {
        let rel = self.sub_rel(rel_id)?;
        let on = rel.joininfo().of::<sys::RestrictInfo>().map(clause_meta).collect();
        let mut equal = Vec::new();
        if !is_left {
            let classes = self.sub_root()?.eq_classes().of::<sys::EquivalenceClass>();
            for class in classes.filter(|class| !class.ec_has_const() && class.ec_members().len() > 1) {
                equal.extend(class.ec_sources().of::<sys::RestrictInfo>().map(|item| ExClauseMeta {
                    in_rel_clause_relids: item.clause_relids().contains(rel_id),
                    ri: clause_meta(item).ri,
                    ..Default::default()
                }));
            }
        }
        let params = self.sp.par_param();
        let mut base = Vec::new();
        for item in rel.baserestrictinfo().of::<sys::RestrictInfo>() {
            base.push(ExClauseMeta {
                has_subplan_param: exists_has_subplan_param_inner(item.clause(), params)?,
                ri: clause_meta(item).ri,
                ..Default::default()
            });
        }
        Ok((on, equal, base))
    }
    fn add_one_dim(
        &mut self,
        is_td: bool,
        rel_id: u32,
        is_left: bool,
        is_plain: bool,
        ndims: i32,
        on_ris: &[ExPtr],
        base_ris: &[ExPtr],
    ) -> Result<u8, SiftError> {
        unsafe {
            let sub = self.sub_root()?.as_ptr().cast();
            let relation = self.sub_rel(rel_id)?;
            let rel = relation.as_ptr().cast::<sift_abi::PgNode>();
            let relid = self.map[rel_id as usize];
            let sing = native::change_ptr(u64::from(relid), 1, 0, 0)?;
            if !join_add_dim(
                self.sh,
                sift_pg_base::pg::borrow::PgSet::from_raw(sing.cast()),
                if is_left { SAGG_J_LEFT_EQUI } else { SAGG_J_INNER_EQUI },
            )? {
                return Ok(1);
            }
            let br = relation.baserestrictinfo().as_ptr();
            if rinfos_may_raise_impl(br.cast())? {
                return Ok(2);
            }
            let at = self.sh.nd - 1;
            if is_plain {
                let mut on_c: *mut PgList = ptr::null_mut();
                for p in on_ris {
                    let source = planner::live(u64_ptr::<sift_abi::PgNode>(p.0))?;
                    let Some(c) = self.in_root(source)? else { return Ok(255) };
                    on_c = list_append(on_c, c.as_ptr().cast())?;
                }
                let mut base_c: *mut PgList = ptr::null_mut();
                for p in base_ris {
                    base_c = list_append(base_c, u64_ptr(p.0))?;
                }
                return Ok(
                    match exists_plain_rel_dim_impl(
                        raw_root(self.root),
                        sub,
                        rel,
                        relid,
                        on_c,
                        base_c,
                        self.sh,
                        at,
                        is_left,
                        ndims,
                    )? {
                        PlainRelDim::Refused => 255,
                        PlainRelDim::Joined => 0,
                        PlainRelDim::Anti(test) => {
                            let resid = if is_td { &mut (*self.td).resid } else { &mut self.sh.resid };
                            *resid = list_append(*resid, test)?;
                            0
                        }
                    },
                );
            }
            let subroot = u64_ptr::<sift_abi::PgNode>(fields::relation((rel).cast())[2]);
            if !subroot.is_null() && planned_query_may_raise_impl(subroot.cast())? {
                return Ok(3);
            }
            if !lateral_join_dim_impl(
                raw_root(self.root),
                sub,
                Some(&self.map),
                rel,
                relid,
                self.sh,
                at,
                true,
                raw(Some(self.sp.node())),
                self.outer_resid_len,
                ndims,
            )? {
                return Ok(4);
            }
            let jd = &self.sh.dim[at as usize];
            let jd_sr = u64_ptr::<sift_abi::PgNode>(fields::relation((jd.rel).cast())[2]);
            if !jd.probed && !jd_sr.is_null() && planned_query_may_raise_impl(jd_sr.cast())? {
                return Ok(5);
            }
            if !join_dim_rel_ok(u64_p(self.root.as_ptr()), u64_p(jd.rel), ndims as i32)? {
                return Ok(6);
            }
            Ok(0)
        }
    }
    fn test_dim_post_data(&mut self) -> Result<ExTestDimPost, SiftError> {
        let s = &*self.sh;
        // SAFETY: the driver calls this after initializing the test dimension and both relations.
        let (td, fact_id, elem_id) = unsafe {
            let td = &*self.td;
            (
                td,
                planner::live::<sys::RelOptInfo, _>(s.fact)?.relid(),
                planner::live::<sys::RelOptInfo, _>(td.elem_rel)?.relid(),
            )
        };
        let usable = |expr: PgRef<'_, Node>| -> Result<bool, SiftError> {
            Ok(!node_may_raise_impl(raw(Some(expr)))?
                && !planner::is_volatile(Some(expr))?
                && pgexpr_plan_ok(raw_root(self.root), expr.as_ptr().cast())?)
        };
        let td_dim = td.dim;
        let ndims = td.ndims.clamp(0, 16) as usize;
        let mut dims = Vec::with_capacity(ndims);
        let mut keys = Vec::new();
        let mut vars = Vec::new();
        for di in 0..ndims {
            let d_idx = (td_dim as usize) + di;
            let jd = &s.dim[d_idx];
            let mut on_ok = true;
            // SAFETY: the join shape holds live planner restrictions and expressions.
            let on = unsafe { PgListRef::from_raw(jd.on.cast()) };
            for item in clauses(on) {
                let Some(clause) = item.clause() else {
                    on_ok = false;
                    break;
                };
                on_ok &= usable(clause)?;
            }
            let koff = keys.len() as u32;
            let nk = jd.nkeys.clamp(0, 8) as usize;
            for ki in 0..nk {
                // SAFETY: key and probe arrays have one optional expression for each key.
                let (probe, key) =
                    unsafe { (PgRef::<Node>::from_raw(jd.probe[ki].cast()), PgRef::from_raw(jd.kexpr[ki].cast())) };
                let kexpr_ok = key.map_or(Ok(true), usable)?;
                let var_off = vars.len() as u32;
                let mut record = |v: PgRef<'_, sys::Var>| -> Result<(), SiftError> {
                    vars.push(ExProbeVarIr {
                        varno: v.varno() as u32,
                        varattno: v.varattno(),
                        varlevelsup: v.varlevelsup(),
                        role: join_role(s, raw(Some(v.node())))?,
                    });
                    Ok(())
                };
                let probe_expr_ok = if let Some(expr) = probe {
                    if let Some(var) = expr.cast::<sys::Var>() {
                        record(var)?;
                        true
                    } else {
                        let ok = !native::operand_bool(3, expr.as_ptr(), 0, 0, ptr::null_mut())?
                            && !native::operand_bool(4, expr.as_ptr(), 0, 0, ptr::null_mut())?
                            && pgexpr_plan_ok(raw_root(self.root), expr.as_ptr().cast())?;
                        for var in planner::vars(expr)?.of::<sys::Var>() {
                            record(var)?;
                        }
                        ok
                    }
                } else {
                    false
                };
                keys.push(ExTestKeyIr {
                    has_probe: probe.is_some(),
                    kexpr_ok,
                    probe_expr_ok,
                    var_off,
                    var_len: vars.len() as u32 - var_off,
                });
            }
            dims.push(ExTestDimIr {
                dim_idx: d_idx as i32,
                mode: jd.mode as i32,
                ranked: jd.ranked,
                on_ok,
                key_off: koff,
                key_len: nk as u32,
            });
        }
        Ok(ExTestDimPost {
            fact_id,
            elem_relid: elem_id,
            nmain: s.nmain,
            td_dim,
            has_resid: !td.resid.is_null(),
            dims,
            keys,
            vars,
        })
    }
    fn refuse(&mut self, code: u8) -> Result<(), SiftError> {
        let (why, category, detail) = match code {
            EX_REFUSE_MAX_DIMS => (AGG_REFUSE_JOIN, SAGG_RCAT_BUDGET, "EXISTS lookup dimensions exceed max dimensions"),
            EX_REFUSE_FILTER_RAISE => (AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "EXISTS lookup filter may raise"),
            EX_REFUSE_SUBQUERY_RAISE => {
                (AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "EXISTS lookup subquery may raise")
            }
            EX_REFUSE_CHILD_UNAVAIL => {
                (AGG_REFUSE_JOIN, SAGG_RCAT_CHILD_UNAVAIL, "EXISTS lateral lookup child is unavailable")
            }
            EX_REFUSE_DIM_RAISE => (AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "EXISTS lookup dimension may raise"),
            EX_REFUSE_DIM_BUDGET => {
                (AGG_REFUSE_JOIN, SAGG_RCAT_BUDGET, "EXISTS lookup dimension exceeds memory budget")
            }
            EX_REFUSE_WHERE_SHAPE => (
                AGG_REFUSE_WHERE,
                SAGG_RCAT_SHAPE,
                "EXISTS subquery over JSONB expansion could not be pushed into the aggregate scan",
            ),
            _ => return Ok(()),
        };
        single_refused(why, category, detail)
    }
}
fn date_column<'a>(
    entry: PgRef<'a, sys::RangeTblEntry>,
    key: PgRef<'_, sys::Var>,
) -> Option<Vec<PgRef<'a, sys::Const>>> {
    let rows = entry.values_lists();
    if entry.rtekind() != sys::RTEKind::RTE_VALUES
        || key.vartype() != sys::DATERANGEOID
        || !(1..=64).contains(&rows.len())
    {
        return None;
    }
    let col = usize::try_from(key.varattno()).ok()?.checked_sub(1)?;
    rows.iter()
        .map(|row| {
            row?.list()?
                .get(col)?
                .cast::<sys::Const>()
                .filter(|c| !c.constisnull() && c.consttype() == sys::DATERANGEOID)
        })
        .collect()
}
fn date_range(value: PgRef<'_, sys::Const>) -> Result<ExDateRangeIr, SiftError> {
    let Some(range) = exprs::range(value, sys::DATEOID)? else {
        return Err(SiftError::invariant("a checked cell is a range of dates"));
    };
    let day = |end: Option<exprs::RangeEnd>| end.map_or(0, |end| end.value as i32);
    Ok(ExDateRangeIr {
        empty: range.is_empty,
        lo_inf: range.low.is_none(),
        lo_inc: range.low.is_some_and(|end| end.inclusive),
        hi_inf: range.high.is_none(),
        hi_inc: range.high.is_some_and(|end| end.inclusive),
        lo: day(range.low),
        hi: day(range.high),
    })
}
pub(crate) fn main_dims_meta(
    root: *mut sift_abi::HostPlannerInfo,
    s: &CSiftAggJoinShape,
) -> Result<ExMainDims, SiftError> {
    // SAFETY: the caller supplies the root of this join shape.
    let root = unsafe { planner::live::<sys::PlannerInfo, _>(root)? };
    let nd = s.nmain.clamp(0, 16) as usize;
    let mut out = Vec::with_capacity(nd);
    for d in 0..nd {
        let jd = &s.dim[d];
        let mode = jd.mode as i32;
        // SAFETY: the dimension references its planner bitmap and optional first key.
        let rels = unsafe { PgSet::from_raw(jd.rels.cast()) };
        let mut members = rels.iter();
        let singleton = members.next().filter(|_| members.next().is_none());
        let rte = singleton.and_then(|rti| root.rte(rti));
        let mut ranges = Vec::new();
        if mode == EX_J_RANGE_SMALL
            && jd.nkeys == 1
            && let Some(entry) = rte
            && let Some(key) = unsafe { PgRef::<Node>::from_raw(jd.key[0].cast()) }.and_then(PgRef::cast::<sys::Var>)
            && let Some(column) = date_column(entry, key)
        {
            ranges = column.into_iter().map(date_range).collect::<Result<_, _>>()?;
        }
        let (mut ku, mut ru) = (false, false);
        if mode == EX_J_INNER_EQUI || mode == EX_J_LEFT_EQUI {
            ku = jd.key_relid != 0 && unique_on_keys(root.as_ptr().cast(), jd)?;
            if !ku
                && let (Some(rti), Some(entry)) = (singleton, rte)
                && entry.rtekind() == sys::RTEKind::RTE_RELATION
            {
                let nk = jd.nkeys.clamp(0, 8) as usize;
                let mut ks = Vec::with_capacity(nk);
                for k in 0..nk {
                    ks.push(CSiftAggKey {
                        expr: if !jd.kexpr[k].is_null() { jd.kexpr[k].cast() } else { jd.key[k].cast() },
                        opno: jd.kopno[k],
                        collid: jd.kcoll[k],
                        null_safe: jd.null_safe[k],
                    });
                }
                ru = unique_index_on(entry.relid(), rti, nk, 0, &ks, ptr::null(), 32)?;
            }
        }
        out.push((
            ExMainDimIr {
                mode,
                nkeys: jd.nkeys,
                lateral: jd.lateral,
                ranked: jd.ranked,
                singleton: singleton.is_some(),
                range_disjoint: false,
                key_relid_unique: ku,
                rel_unique: ru,
            },
            ranges,
        ));
    }
    Ok(out)
}
