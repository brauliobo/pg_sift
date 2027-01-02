//! Whether the query of a keyed lateral dimension can raise an error that the original query does not.
use super::key_rels::{
    Clause, Expr, KeyDim, KeyShape, Rel, Root, clauses, has_rls, implied, is_mapped, is_steady, key_map, rels, same,
};
use super::native;
use super::safety::{planned_expression_raises, planned_query_may_raise_impl};
use crate::abi::consts::SAGG_E_RECORDSET;
use crate::ile::pg::nodes_equal;
use crate::plan::abi::join::{CSiftAggElemRte, CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::abi::star::{SAGG_J_RANGE_SMALL, SAGG_J_RIGHT_EQUI, star_anti, star_keeps_fact, star_preserves_dim};
use crate::plan::bridge::ast::PgAstBridge;
use crate::plan::host::join::structs::path_whole_sub;
use crate::plan::join::pg::u64_p;
use crate::plan::qual::filter::guarded_qual_impl;
use sift_abi::PgNode;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_agg_vexpr::jsonb_check::{expr_typeof_checked, jsonb_srf_want_type};
use sift_host::SiftError;
use sift_pg_base::pg::ast::{list_iter_oid, list_iter_ptr};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner;
use sift_pg_sys::{Node, pg as sys};
use sift_plan_ir::plan_consts::F_JSONB_TO_RECORDSET_OID;
use sift_plan_ir::query::RelSet;

type Path<'a> = PgRef<'a, Node>;

fn returns_same_elements(outer: &CSiftAggElemRte, inner: &CSiftAggElemRte) -> Result<bool, SiftError> {
    unsafe {
        if outer.r#fn != inner.r#fn
            || !nodes_equal(
                crate::pg::planner_node(&outer.array.cast_mut().cast()),
                crate::pg::planner_node(&inner.array.cast_mut().cast()),
            )?
        {
            return Ok(false);
        }
        if outer.r#fn != SAGG_E_RECORDSET {
            return Ok(true);
        }
        // SAFETY: the shape keeps the names and the types of its columns.
        let columns =
            |rte: &CSiftAggElemRte| list_iter_ptr::<PgNode>(rte.names.cast()).zip(list_iter_oid(rte.types.cast()));
        let str_val = |p| -> Result<_, SiftError> { Ok(crate::guard::opt_cstr(native::string_value_ptr(p)?.cast())) };
        for (name, kind) in columns(inner).filter(|&(_, kind)| kind != TEXTOID && kind != JSONBOID) {
            let name = str_val(name)?;
            let mut found = false;
            for (other, _) in columns(outer).filter(|&(_, other)| other == kind) {
                found = found || str_val(other)? == name;
            }
            if !found {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
/// The last test of a join that is not a semijoin.
fn last_test(shape: &CSiftAggJoinShape) -> Option<PgRef<'_, CSiftAggExistsTestDim>> {
    if shape.semi {
        return None;
    }
    let tests = unsafe { PgListRef::from_raw(shape.test_dims.cast()) };
    tests.get(tests.len().checked_sub(1)?)
}
/// Whether the last test reads the elements that the join itself reads.
fn repeats_elements(root: Root<'_>, shape: &CSiftAggJoinShape, own: &KeyShape<'_>) -> Result<bool, SiftError> {
    let (Some(elem), Some(test), false) = (own.elem, last_test(shape), shape.elem_left) else {
        return Ok(false);
    };
    // SAFETY: the shape keeps its tests.
    let (rel, elements) = unsafe { (PgRef::from_raw((*test.as_ptr()).elem_rel.cast()), &(*test.as_ptr()).rte) };
    let function = |rel: Rel<'_>| root.rte(rel.relid()).filter(|e| e.rtekind() == sys::RTEKind::RTE_FUNCTION);
    let (Some(outer), Some(inner)) = (function(elem), rel.and_then(function)) else {
        return Ok(false);
    };
    Ok(outer.funcordinality() == inner.funcordinality() && returns_same_elements(&shape.rte, elements)?)
}

/// The path that `path` passes on row by row.
fn whole_input(path: Path<'_>) -> Result<Expr<'_>, SiftError> {
    let input = path_whole_sub(crate::pg::planner_node(&path.as_ptr().cast()), 0)?;
    // SAFETY: a path keeps its input.
    Ok(unsafe { PgRef::from_raw(crate::pg::u64_const::<Node>(input)) })
}
fn source_path(path: Path<'_>, through_memoize: bool) -> Result<Path<'_>, SiftError> {
    let mut path = path;
    loop {
        let memoized = path.cast::<sys::MemoizePath>().filter(|_| through_memoize).and_then(|memo| memo.subpath());
        let Some(input) = memoized.map(PgRef::node).map_or_else(|| whole_input(path), |input| Ok(Some(input)))? else {
            return Ok(path);
        };
        path = input;
    }
}
/// Whether the plan of the keys reads the elements for the rows that every other clause keeps.
fn reads_elements_last(keys: Root<'_>, elements: u32) -> Result<bool, SiftError> {
    let Some(path) = planner::final_path(keys, false)? else {
        return Ok(false);
    };
    let path = source_path(path.node(), false)?;
    if path.tag() == sys::NodeTag::T_CustomPath {
        return Ok(true);
    }
    let Some(join) = path.cast::<sys::NestPath>().map(|nest| nest.jpath()) else {
        return Ok(false);
    };
    if join.jointype() != sys::JoinType::JOIN_INNER || !join.joinrestrictinfo().is_empty() {
        return Ok(false);
    }
    let (Some(inner), Some(outer)) = (join.innerjoinpath(), join.outerjoinpath()) else {
        return Ok(false);
    };
    // SAFETY: every path starts with a `Path`.
    let inner = unsafe { planner::live::<sys::Path, _>(source_path(inner.node(), true)?.as_ptr())? };
    let (Some(inner), Some(outer)) = (inner.parent(), outer.parent()) else {
        return Ok(false);
    };
    let outer = rels(outer.relids());
    Ok(rels(inner.relids()).only() == Some(elements) && !outer.is_empty() && !outer.contains(elements))
}

/// A filter of the outer query, and how the test itself relates to it.
struct Filter<'a> {
    clause: Clause<'a>,
    is_test: bool,
}
struct Coverage<'a> {
    root: Root<'a>,
    shape: &'a KeyShape<'a>,
    /// The test whose keys are computed.
    test: Expr<'a>,
    map: Vec<u32>,
    /// The relations that the query of the keys reads.
    read: RelSet,
}
impl<'a> Coverage<'a> {
    fn filters(&self, list: PgListRef<'a, Node>) -> Result<Vec<Filter<'a>>, SiftError> {
        let mut filters = Vec::new();
        for clause in clauses(list) {
            let is_test = match self.test {
                Some(test) => {
                    clause.clause().is_some_and(|own| same(own, test))
                        || crate::pg::tagged(guarded_qual_impl(Some(self.root), Some(self.shape.fact), Some(clause))?)
                            == Some(test)
                }
                None => false,
            };
            filters.push(Filter { clause, is_test });
        }
        Ok(filters)
    }
    /// The filters other than the test and the copies that the planner made of a filter.
    fn others(&self, list: PgListRef<'a, Node>) -> Result<impl Iterator<Item = Clause<'a>> + use<'a>, SiftError> {
        let filters = self.filters(list)?.into_iter();
        Ok(filters.filter(|filter| !filter.is_test && !filter.clause.is_clone()).map(|filter| filter.clause))
    }
    /// Whether the query of the keys applies `clause` too.
    fn applies(&self, clause: Clause<'_>) -> Result<bool, SiftError> {
        let expr = clause.clause();
        Ok(rels(clause.required_relids()).is_subset(&self.read) && is_steady(expr)? && is_mapped(expr, &self.map)?)
    }
    fn applies_all(&self, list: PgListRef<'_, Node>) -> Result<bool, SiftError> {
        for clause in clauses(list) {
            if !self.applies(clause)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn is_plain_source(&self, rel: Rel<'_>) -> Result<bool, SiftError> {
        let Some(entry) = self.root.rte(rel.relid()) else {
            return Ok(false);
        };
        let table = entry.rtekind() == sys::RTEKind::RTE_RELATION;
        Ok(entry.tablesample().is_none()
            && entry.security_quals().is_empty()
            && !(table && (has_rls(self.root, entry)? || planner::has_children(entry.relid())?)))
    }
    fn is_plain_fact(&self) -> Result<bool, SiftError> {
        let Some(entry) = self.root.rte(self.shape.fact.relid()) else {
            return Ok(false);
        };
        Ok(entry.rtekind() == sys::RTEKind::RTE_RELATION
            && !(entry.inh() && planner::has_children(entry.relid())?)
            && !has_rls(self.root, entry)?
            && entry.security_quals().is_empty()
            && entry.tablesample().is_none())
    }
    /// Whether a dimension that drops rows reads columns of `optional`.
    fn dropping_dim_reads(&self, dims: &[KeyDim<'_>], optional: &RelSet) -> Result<bool, SiftError> {
        let drops = |mode| !star_keeps_fact(mode) && !star_preserves_dim(mode) && !star_anti(mode);
        for dim in dims.iter().filter(|dim| drops(dim.mode)) {
            for &probe in &dim.probes {
                if rels(planner::varnos(Some(self.root), probe)?).overlaps(optional) {
                    return Ok(true);
                }
            }
            if clauses(dim.on).any(|on| rels(on.clause_relids()).overlaps(optional)) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn is_collapsed_union(&self, dim: &KeyDim<'_>) -> bool {
        let entry = dim.relids.only().filter(|_| !dim.lateral).and_then(|rti| self.root.rte(rti));
        entry.is_some_and(|entry| {
            entry.rtekind() == sys::RTEKind::RTE_VALUES
                && entry.eref().and_then(|alias| alias.aliasname()) == Some(c"_sift_ub")
        })
    }
    /// The relations of dimensions that drop no row of the keys; `None` when another one can.
    fn dims(&self, at: usize, mains: usize) -> Result<Option<RelSet>, SiftError> {
        let (dims, outer_joins) = (&self.shape.dims[..mains], rels(self.root.outer_join_rels()));
        let mut keeping = RelSet::default();
        for (d, dim) in dims.iter().enumerate().take(at) {
            let closes = dim.closing && dim.mode == SAGG_J_RIGHT_EQUI && d + 1 == mains;
            if closes || (dim.mode == SAGG_J_RANGE_SMALL && self.is_collapsed_union(dim)) {
                keeping.union_with(&dim.relids);
                continue;
            }
            if star_preserves_dim(dim.mode) || star_anti(dim.mode) {
                return Ok(None);
            }
            if star_keeps_fact(dim.mode) {
                if self.dropping_dim_reads(dims, &dim.relids)? {
                    return Ok(None);
                }
                continue;
            }
            let read = dim.relids.minus(&outer_joins).is_subset(&self.read);
            if dim.lateral || !read || !self.applies_all(dim.on)? {
                return Ok(None);
            }
        }
        Ok(Some(keeping))
    }
    fn covers_relation(&self, rel: Rel<'a>, keeping: &RelSet, repeated: Option<u32>) -> Result<bool, SiftError> {
        let (rti, outer_joins) = (rel.relid(), rels(self.root.outer_join_rels()));
        let is_element = self.shape.elem.iter().chain(&self.shape.tests).any(|&elem| same(elem, rel));
        let filters = self.filters(rel.baserestrictinfo())?;
        if !self.read.contains(rti)
            && !keeping.contains(rti)
            && !is_element
            && filters.iter().any(|filter| filter.clause.is_pushed_down() && !filter.is_test)
        {
            return Ok(false);
        }
        for clause in self.others(rel.joininfo())? {
            let (reads, required) = (rels(clause.clause_relids()), rels(clause.required_relids()));
            let pseudo = clause.pseudoconstant();
            if (!pseudo && repeated.is_some_and(|elem| reads.contains(elem)))
                || (reads.overlaps(keeping) && reads.minus(keeping).is_subset(&self.read))
            {
                continue;
            }
            let filters = clause.is_pushed_down()
                || required.overlaps(&outer_joins)
                || (!pseudo && required.is_subset(&self.read));
            if filters && ((pseudo && !self.read.contains(rti)) || !self.applies(clause)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn covers_class(&self, class: PgRef<'a, sys::EquivalenceClass>, keeping: &RelSet) -> Result<bool, SiftError> {
        let relids = rels(class.ec_relids());
        if class.ec_merged().is_some() || class.ec_sources().is_empty() || relids.is_subset(keeping) {
            return Ok(true);
        }
        if class.ec_has_volatile() {
            return Ok(false);
        }
        for clause in self.others(class.ec_sources())? {
            if (clause.pseudoconstant() && !relids.is_subset(&self.read)) || !self.applies(clause)? {
                return Ok(false);
            }
        }
        for member in class.ec_members().of::<sys::EquivalenceMember>().filter(|member| !member.em_is_child()) {
            let expr = member.em_expr();
            if !rels(member.em_relids()).is_subset(&self.read) || !is_steady(expr)? || !is_mapped(expr, &self.map)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn covers_source(&self, rel: Rel<'a>) -> Result<bool, SiftError> {
        if !self.is_plain_source(rel)? {
            return Ok(false);
        }
        for clause in self.others(rel.baserestrictinfo())? {
            if !is_mapped(clause.clause(), &self.map)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    /// Whether the query of the keys applies every filter that decides which rows the test sees.
    fn covers_outer_filters(
        &self,
        among: &[Rel<'a>],
        at: usize,
        mains: usize,
        outer_filters: usize,
        repeated: Option<u32>,
    ) -> Result<bool, SiftError> {
        for clause in clauses(self.shape.resid).take(outer_filters) {
            let own = !clause.pseudoconstant() && repeated.is_some_and(|elem| clause.clause_relids().contains(elem));
            if !own && !self.applies(clause)? {
                return Ok(false);
            }
        }
        let sources = || among.iter().copied().filter(|rel| rel.rtekind() != sys::RTEKind::RTE_FUNCTION);
        for rel in sources() {
            if !self.covers_source(rel)? {
                return Ok(false);
            }
        }
        let Some(keeping) = self.dims(at, mains)? else {
            return Ok(false);
        };
        let base = |rel: &Rel<'_>| rel.reloptkind() == sys::RelOptKind::RELOPT_BASEREL;
        for rel in (1..self.root.simple_rel_array_size() as u32).filter_map(|rti| self.root.rel(rti)).filter(base) {
            if !self.covers_relation(rel, &keeping, repeated)? {
                return Ok(false);
            }
        }
        for class in self.root.eq_classes().of() {
            if !self.covers_class(class, &keeping)? {
                return Ok(false);
            }
        }
        for rel in sources().filter(|rel| self.root.rel(rel.relid()).is_some()) {
            let outer = self.read.minus(&rels(rel.relids()));
            if !self.applies_all(implied(self.root, &self.read, &outer, rel)?)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The function call that gives the elements, when the query of the keys has one such source.
struct Elements<'a> {
    rti: u32,
    entry: PgRef<'a, sys::RangeTblEntry>,
    arg: PgRef<'a, Node>,
    json_type: Option<&'static str>,
}
fn elements<'a>(keys: PgRef<'a, sys::Query>) -> Option<Elements<'a>> {
    let entries = (1..).zip(keys.rtable().of::<sys::RangeTblEntry>());
    let mut functions = entries.filter(|(_, entry)| entry.rtekind() == sys::RTEKind::RTE_FUNCTION);
    let ((rti, entry), None) = (functions.next()?, functions.next()) else {
        return None;
    };
    let mut calls = entry.functions().of::<sys::RangeTblFunction>();
    let (call, None) = (calls.next()?, calls.next()) else {
        return None;
    };
    let call = call.funcexpr()?.cast::<sys::FuncExpr>()?;
    let json_type = jsonb_srf_want_type(call.funcid());
    let known = json_type.is_some() || call.funcid() == F_JSONB_TO_RECORDSET_OID;
    let arg = call.args().get(0).filter(|_| known && call.args().len() == 1 && entry.security_quals().is_empty())?;
    Some(Elements { rti, entry, arg, json_type })
}
fn address<T>(node: PgRef<'_, T>) -> u64 {
    u64_p(node.as_ptr())
}
fn query_raises(root: Root<'_>) -> Result<bool, SiftError> {
    planned_query_may_raise_impl(root)
}
fn expr_raises(root: Root<'_>, expr: Expr<'_>) -> Result<bool, SiftError> {
    planned_expression_raises(root, expr)
}
fn mark_outer_covered(shape: &mut CSiftAggJoinShape) {
    match last_test(shape) {
        // SAFETY: the shape keeps its tests, and nothing else holds a reference to this one.
        Some(test) => unsafe { (*test.as_ptr()).outer_covered = true },
        None => shape.outer_covered = true,
    }
}
/// `dim` is the planned dimension, `test` the test it answers and `outer_filters` how many of the first
/// leftover filters are those of the outer query.
pub fn keyed_dim_may_raise(
    root: Root<'_>,
    shape: &mut CSiftAggJoinShape,
    at: usize,
    among: &[Rel<'_>],
    dim: Root<'_>,
    test: Expr<'_>,
    outer_filters: usize,
) -> Result<bool, SiftError> {
    let part = |rti| dim.rel(rti).and_then(|rel| rel.subroot());
    let (Some(keys), Some(probe)) = (part(1), part(2)) else {
        return query_raises(dim);
    };
    let Some((query, elements)) = keys.parse().and_then(|query| Some((query, elements(query)?))) else {
        return query_raises(dim);
    };
    let targets = dim.parse().and_then(|query| query.target_list().node());
    if expr_raises(keys, Some(elements.arg))?
        || query_raises(probe)?
        || expr_raises(dim, targets)?
        || planner::is_volatile(Some(query.node()))?
        || planner::without_functions(keys, elements.rti, elements.entry, query_raises)?
    {
        return Ok(true);
    }
    // SAFETY: the planner keeps the relations and the lists of the shape.
    let own = KeyShape::read(shape)?;
    if let Some(json_type) = elements.json_type
        && expr_typeof_checked(&mut PgAstBridge, address(root), own.fact.relid(), 1, address(elements.arg), json_type)?
    {
        return Ok(false);
    }
    let same_elements = repeats_elements(root, shape, &own)?;
    let filtered_elements = !shape.semi
        && !same_elements
        && own.elem.is_some_and(|elem| !elem.baserestrictinfo().is_empty() || !elem.joininfo().is_empty());
    if !shape.splits.is_null() || (shape.semi && !own.tests.is_empty()) || filtered_elements {
        return Ok(true);
    }
    let sources = among.iter().filter(|rel| rel.rtekind() != sys::RTEKind::RTE_FUNCTION);
    let read = sources.map(|rel| rel.relid()).collect();
    let coverage = Coverage { root, shape: &own, test, map: key_map(root, among), read };
    let repeated = own.elem.filter(|_| same_elements).map(|elem| elem.relid());
    if !reads_elements_last(keys, elements.rti)?
        || !coverage.is_plain_fact()?
        || !coverage.covers_outer_filters(among, at, shape.nmain.max(0) as usize, outer_filters, repeated)?
    {
        return Ok(true);
    }
    mark_outer_covered(shape);
    Ok(false)
}
