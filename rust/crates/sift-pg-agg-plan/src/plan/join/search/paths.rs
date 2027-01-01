use super::ext::pairs::make_join_path;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::{join as join_host, pg};
use crate::plan::ir::shape_refuse::{SiftJoinShape, sift_shape_build_bytes, sift_shape_join};
use crate::plan::join::{batch_agg, pg::pg_cost_gucs};
use sift_abi::pg::FIRST_NORMAL_OID;
use sift_col_api::agg_join::{
    host::PG_JOIN_FULL,
    join_path::{self, is_outer_join, key_family, shape_type},
};
use sift_host::SiftError;
use sift_pg_agg_exec::distinct_key::sift_distinct_type_ok;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{exprs, planner, tree};
use sift_pg_sys::pg as sys;

type Rel<'a> = PgRef<'a, sys::RelOptInfo>;
type Path<'a> = PgRef<'a, sys::Path>;
type Node<'a> = PgRef<'a, sys::Node>;
type List<'a> = PgListRef<'a, sys::Node>;
pub(super) struct JoinSearch<'a> {
    pub root: PgRef<'a, sys::PlannerInfo>,
    pub joined: Rel<'a>,
    pub outer: Rel<'a>,
    pub inner: Rel<'a>,
    pub kind: i32,
    pub extra: PgRef<'a, sys::JoinPathExtraData>,
}
fn unproject(mut p: Path<'_>) -> Option<Path<'_>> {
    while let Some(projection) = p.cast::<sys::ProjectionPath>() {
        p = projection.subpath()?;
    }
    Some(p)
}
fn gathers_groups(path: Path<'_>) -> bool {
    let p = match path.cast::<sys::SubqueryScanPath>() {
        Some(s) => s.subpath(),
        None => Some(path),
    };
    let worker = p.and_then(unproject).and_then(|p| {
        if let Some(g) = p.cast::<sys::GatherPath>() {
            g.subpath()
        } else {
            p.cast::<sys::GatherMergePath>()?.subpath()
        }
    });
    worker.and_then(|w| w.cast::<sys::CustomPath>()).is_some_and(|p| {
        p.methods().cast_mut().cast::<sift_abi::PgNode>() == crate::plan::host::snapshot::plan_methods().group.cast()
    })
}
fn direct_child(path: Path<'_>) -> bool {
    let p = unproject(path).and_then(|p| match p.cast::<sys::GatherPath>() {
        Some(g) => g.subpath(),
        None => Some(p),
    });
    p.and_then(|p| p.cast::<sys::CustomPath>()).is_some_and(|p| crate::plan::pb::misc_plan::is_agg_path_rs(Some(p)))
}
impl<'a> JoinSearch<'a> {
    pub fn materialize(&self) -> Result<(), SiftError> {
        let joined = RelationPaths::new(self.joined);
        let inner = RelationPaths::new(self.inner);
        if joined.paths().is_empty() || pg::allow_materialize(crate::pg::opt_abi(Some(self.extra)))? == 0 {
            return Ok(());
        }
        if !inner.paths().of::<sys::Path>().any(|path| path.param_info().is_none() && gathers_groups(path)) {
            return Ok(());
        }
        // SAFETY: the join hook keeps its extra data live for this call.
        let unique = unsafe { (*self.extra.as_ptr()).inner_unique };
        let mut paths = Vec::new();
        for nest in joined.paths().of::<sys::NestPath>() {
            let join = nest.jpath();
            let (Some(outer), Some(inner)) = (join.outerjoinpath(), join.innerjoinpath()) else { continue };
            if pg::join_type(join.jointype().0 as u64)? as i32 == self.kind
                && join.inner_unique() == unique
                && outer.parent() == Some(self.outer)
                && inner.parent() == Some(self.inner)
                && inner.param_info().is_none()
                && gathers_groups(inner)
            {
                paths.push(nest);
            }
        }
        if !paths.is_empty() {
            join_host::complex::tail::materialize_paths(
                self.root,
                self.joined,
                self.inner,
                self.extra,
                self.kind,
                &paths,
            )?
        }
        Ok(())
    }
    fn keys(
        &self,
        ri: PgRef<'a, sys::RestrictInfo>,
        clause: Node<'a>,
    ) -> Result<Option<(Node<'a>, Node<'a>)>, SiftError> {
        let Some(op) = clause.cast::<sys::OpExpr>() else { return Ok(None) };
        let (left, right) = (ri.left_relids(), ri.right_relids());
        if !(1..FIRST_NORMAL_OID).contains(&ri.hashjoinoperator())
            || op.opno() >= FIRST_NORMAL_OID
            || op.args().len() != 2
            || left.is_empty()
            || right.is_empty()
        {
            return Ok(None);
        }
        let (Some(l), Some(r)) = (op.args().get(0), op.args().get(1)) else { return Ok(None) };
        let (outer, inner) = (self.outer.relids(), self.inner.relids());
        let (l, r) = if left.is_subset(inner) && right.is_subset(outer) {
            (r, l)
        } else if left.is_subset(outer) && right.is_subset(inner) {
            (l, r)
        } else {
            return Ok(None);
        };
        let stable = |n: Node<'_>| -> Result<bool, SiftError> {
            Ok(!planner::is_volatile(Some(n))? && join_host::sublink(n.as_ptr().cast())? == 0)
        };
        let (lt, rt) = (l.expr_type()?, r.expr_type()?);
        Ok((stable(l)?
            && stable(r)?
            && key_family(lt) == key_family(rt)
            && sift_distinct_type_ok(lt)
            && sift_distinct_type_ok(rt)
            && join_host::ext::aggregate_class(u64::from(op.inputcollid()), 1)?[3] != 0)
            .then_some((l, r)))
    }
    fn classify(&self, restrictions: List<'a>) -> Result<Clauses<'a>, SiftError> {
        let mut clauses = Clauses::default();
        for ri in restrictions.of::<sys::RestrictInfo>() {
            let clause = ri.clause().ok_or_else(|| SiftError::invariant("join restriction has no clause"))?.node();
            if is_outer_join(self.kind)
                && (ri.is_pushed_down() || !ri.required_relids().is_subset(self.joined.relids()))
            {
                clauses.post.push(clause);
            } else if let Some((l, r)) = self.keys(ri, clause)? {
                clauses.outer.push(l);
                clauses.inner.push(r);
            } else {
                clauses.residual.push(clause);
            }
        }
        Ok(clauses)
    }
    fn parallel<'b>(
        &self,
        inner: Path<'b>,
        outside: &'b RelationPaths<'_>,
        inside: &'b RelationPaths<'_>,
    ) -> Result<Option<(Path<'b>, Path<'b>)>, SiftError> {
        let Some(outer) = outside.partial().get(0).and_then(|n| n.cast::<sys::Path>()) else {
            return Ok(None);
        };
        let inner = if inner.parallel_safe() {
            inner
        } else {
            let paths = inside.paths();
            let selected = join_host::parallel_inner(crate::pg::opt_abi(paths.node()))?;
            // SAFETY: the server returns a member of the live inner relation's path list.
            let Some(path) = (unsafe { PgRef::from_raw(selected.cast::<sys::Path>()) }) else { return Ok(None) };
            path
        };
        Ok((outer.parallel_workers() > 0
            && !inner.parallel_aware()
            && outer.param_info().is_none()
            && inner.param_info().is_none())
        .then_some((outer, inner)))
    }
    pub fn paths(&self) -> Result<(), SiftError> {
        let mut lists = RelationPaths::new(self.joined);
        let outer = RelationPaths::new(self.outer);
        let inner = RelationPaths::new(self.inner);
        for candidate in self.candidates(&outer, &inner)?.into_iter().flatten() {
            candidate.publish(&mut lists)?
        }
        Ok(())
    }
    fn candidates<'b>(
        &'b self,
        outside: &'b RelationPaths<'_>,
        inside: &'b RelationPaths<'_>,
    ) -> Result<[Option<crate::plan::host::pg::PathCandidate<'b>>; 2], SiftError> {
        pg::count_join()?;
        let shape = shape_type(self.kind);
        // SAFETY: the hook owns this list and its restriction nodes for the planning call.
        let restrictions: List<'a> = unsafe { PgListRef::from_raw((*self.extra.as_ptr()).restrictlist) };
        let (Some(outer), Some(inner), Some(query)) =
            (self.outer.cheapest_total_path(), self.inner.cheapest_total_path(), self.root.parse())
        else {
            return Ok([None, None]);
        };
        let gucs = pg_cost_gucs()?;
        if !join_path::supported_shape(shape)
            || (restrictions.is_empty() && self.kind != PG_JOIN_FULL)
            || !gucs.sift_enable_agg
            || gucs.sift_planning_without_sift_agg
            || query.command_type() != sys::CmdType::CMD_SELECT
            || !query.row_marks().is_empty()
            || !self.outer.lateral_relids().is_empty()
            || !self.inner.lateral_relids().is_empty()
            || outer.param_info().is_some()
            || inner.param_info().is_some()
            || crate::ile::safety::query_has_rls_root_impl(Some(self.root))?
            || self.root.qual_security_level() > 0
        {
            return Ok([None, None]);
        }
        if !super::relations::indexed(self.root, self.joined.relids())?
            && !batch_agg::path_has_sift(self.root, Some(outer), true)?
            && !batch_agg::path_has_sift(self.root, Some(inner), true)?
        {
            return Ok([None, None]);
        }
        let clauses = self.classify(restrictions)?;
        let width = inner.pathtarget().map_or(0.0, |t| f64::from(t.width()));
        let shape = SiftJoinShape {
            join_type: shape as i32,
            hash_mem_bytes: join_host::ext::budgets(0)?[0],
            build_rows: inner.rows(),
            build_width: width,
            nequi: clauses.outer.len() as i32,
            nother: (clauses.residual.len() + clauses.post.len()) as i32,
            nunhashable: 0,
        };
        let mut kind = 0;
        if sift_shape_join(&shape, &mut kind) != 0
            || super::relations::volatile(self.root, self.joined.relids())?
            || super::errors::search_paths_raise(self.root, self.joined.relids(), outer, inner, restrictions)?
        {
            return Ok([None, None]);
        }
        let kind = kind as u32;
        let bytes = sift_shape_build_bytes(inner.rows(), width) as f64;
        let lists = clauses.lists()?;
        let build = |op: Path<'b>, ip: Path<'b>, parallel: bool| -> Result<_, SiftError> {
            if !clauses.resolvable(self.joined, op, ip, kind)? {
                return Ok(None);
            }
            let vector = direct_child(op) || direct_child(ip);
            let rows = if parallel {
                let base = op.parent().and_then(|r| r.cheapest_total_path()).map_or(0.0, |p| p.rows());
                self.joined.rows() / (base / op.rows().max(1.0)).max(1.0)
            } else {
                self.joined.rows()
            };
            let mut private = lists;
            if parallel {
                for list in &mut private {
                    if let Some(node) = list.node() {
                        *list = exprs::copy(node)?
                            .list()
                            .ok_or_else(|| SiftError::invariant("copied join clauses are not a list"))?;
                    }
                }
            }
            make_join_path(
                self.joined,
                op,
                ip,
                kind,
                self.kind,
                restrictions,
                shape.nequi,
                vector,
                private,
                bytes,
                rows,
                parallel,
                if parallel { op.parallel_workers() } else { 0 },
            )
            .map(Some)
        };
        let serial = build(outer, inner, false)?;
        let parallel = if self.joined.consider_parallel()
            && join_path::parallel_kind(kind)
            && let Some((op, ip)) = self.parallel(inner, outside, inside)?
        {
            build(op, ip, true)?
        } else {
            None
        };
        Ok([serial, parallel])
    }
}

#[derive(Default)]
struct Clauses<'a> {
    outer: Vec<Node<'a>>,
    inner: Vec<Node<'a>>,
    residual: Vec<Node<'a>>,
    post: Vec<Node<'a>>,
}
impl<'a> Clauses<'a> {
    fn lists(&self) -> Result<[List<'a>; 4], SiftError> {
        Ok([
            exprs::list_of(&self.outer)?,
            exprs::list_of(&self.inner)?,
            exprs::list_of(&self.residual)?,
            exprs::list_of(&self.post)?,
        ])
    }
    fn resolvable(&self, joined: Rel<'_>, outer: Path<'_>, inner: Path<'_>, kind: u32) -> Result<bool, SiftError> {
        fn exprs(path: Path<'_>) -> List<'_> {
            path.pathtarget().map(|t| t.exprs()).unwrap_or_default()
        }
        let (ot, it, jt) = (exprs(outer), exprs(inner), joined.reltarget().map(|t| t.exprs()).unwrap_or_default());
        if !join_path::targets_fit([ot.len(), it.len(), jt.len()]) {
            return Ok(false);
        }
        let allow = join_path::outputs_inner(kind);
        let matches = |var: PgRef<'_, sys::Var>, left: List<'_>, right: List<'_>| {
            let has = |target: List<'_>| {
                target.of::<sys::Var>().any(|v| v.varno() == var.varno() && v.varattno() == var.varattno())
            };
            var.varlevelsup() == 0 && (has(left) || has(right))
        };
        let output_inner = if allow { it } else { List::NIL };
        for item in jt.iter() {
            let Some(v) = item.and_then(|n| n.cast::<sys::Var>()) else { return Ok(false) };
            if !matches(v, ot, output_inner) {
                return Ok(false);
            }
        }
        for (items, left, right) in [
            (&self.outer, ot, List::NIL),
            (&self.inner, it, List::NIL),
            (&self.residual, ot, it),
            (&self.post, ot, output_inner),
        ] {
            for &item in items {
                if planner::is_volatile(Some(item))?
                    || tree::finds(Some(item), false, &mut |node| {
                        if let Some(var) = node.cast::<sys::Var>() {
                            return Ok(Some(!matches(var, left, right)));
                        }
                        if let Some(param) = node.cast::<sys::Param>() {
                            return Ok(Some(param.paramkind() == sys::ParamKind::PARAM_EXEC));
                        }
                        Ok(match node.tag() {
                            sys::NodeTag::T_SubLink | sys::NodeTag::T_SubPlan | sys::NodeTag::T_PlaceHolderVar => {
                                Some(true)
                            }
                            _ => None,
                        })
                    })?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
