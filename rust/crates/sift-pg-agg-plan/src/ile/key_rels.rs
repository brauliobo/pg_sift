//! The relations whose rows give the keys of a lateral dimension.
use super::keys_src::{CSiftAggKey, rel_unique_on_impl};
use super::lat_keys::{keys_query_build, remap_columns_impl};
use super::safety::{has_any_param_impl, node_may_raise_impl, rinfos_may_raise_impl, root_rte_has_rls_impl};
use super::{leaf, native};
use crate::ile::pg::{copy_object, expr_type, remap_var, u64_ptr};
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinShape};
use crate::plan::abi::star::{
    SAGG_J_INNER_EQUI, SAGG_J_RANGE_SEMI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI, star_preserves_dim,
};
use crate::plan::join::pg::u64_p;
use crate::plan::join::search::exports::join_key_op;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, FIRST_NORMAL_OID};
use sift_abi::{HostPlannerInfo, PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::nodes::PgSetRef;
use sift_pg_base::pg::planner;
use sift_pg_sys::{Node, pg as sys};
use sift_plan_ir::query::RelSet;

pub type Rel<'a> = PgRef<'a, sys::RelOptInfo>;
pub type Root<'a> = PgRef<'a, sys::PlannerInfo>;
pub(super) type Clause<'a> = PgRef<'a, sys::RestrictInfo>;
pub(super) type Expr<'a> = Option<PgRef<'a, Node>>;

const DEFAULT_DISTINCT: f64 = 200.0;
const MAX_KEYS: usize = 8;

/// A dimension of a join, read once.
#[derive(Debug)]
pub(super) struct KeyDim<'a> {
    pub relids: RelSet,
    pub mode: u32,
    pub lateral: bool,
    pub closing: bool,
    pub joined: bool,
    pub on: PgListRef<'a, Node>,
    pub probes: Vec<PgRef<'a, Node>>,
}
/// The relations of a join, read once.
#[derive(Debug)]
pub struct KeyShape<'a> {
    pub(super) fact: Rel<'a>,
    pub(super) elem: Option<Rel<'a>>,
    pub(super) tests: Vec<Rel<'a>>,
    pub(super) dims: Vec<KeyDim<'a>>,
    pub(super) resid: PgListRef<'a, Node>,
}
enum Role {
    Fact,
    Elem,
    Dim(usize),
}
impl<'a> KeyShape<'a> {
    /// SAFETY: as `PgRef::from_raw` for every pointer of `shape`.
    pub unsafe fn read(shape: &CSiftAggJoinShape) -> Result<Self, SiftError> {
        // SAFETY: the caller gives live pointers of these types.
        unsafe {
            let tests = PgListRef::<CSiftAggExistsTestDim>::from_raw(shape.test_dims.cast());
            let dims = shape.dim[..shape.nd.max(0) as usize].iter().map(|dim| KeyDim {
                relids: rels(PgSetRef::from_raw(dim.rels.cast())),
                mode: dim.mode,
                lateral: dim.lateral,
                closing: dim.closing,
                joined: !dim.rel.is_null(),
                on: PgListRef::from_raw(dim.on.cast()),
                probes: dim.probe[..dim.nkeys.max(0) as usize]
                    .iter()
                    .filter_map(|&probe| PgRef::from_raw(probe.cast()))
                    .collect(),
            });
            Ok(Self {
                fact: planner::live(shape.fact)?,
                elem: PgRef::from_raw(shape.elem.cast()),
                tests: tests.iter().flatten().filter_map(|t| PgRef::from_raw((*t.as_ptr()).elem_rel.cast())).collect(),
                dims: dims.collect(),
                resid: PgListRef::from_raw(shape.resid.cast()),
            })
        }
    }
    /// The relation of array elements with this range table index.
    fn element(&self, rti: u32) -> Option<Rel<'a>> {
        self.elem.iter().chain(&self.tests).copied().find(|rel| rel.relid() == rti)
    }
    fn role(&self, rti: u32) -> Option<Role> {
        if self.fact.relid() == rti {
            return Some(Role::Fact);
        }
        self.element(rti)
            .map(|_| Role::Elem)
            .or_else(|| self.dims.iter().position(|dim| dim.relids.contains(rti)).map(Role::Dim))
    }
}

pub(super) fn rels(set: PgSetRef<'_>) -> RelSet {
    RelSet::from_words(set.words())
}
pub(super) fn same<T>(a: PgRef<'_, T>, b: PgRef<'_, T>) -> bool {
    core::ptr::eq(a.as_ptr(), b.as_ptr())
}
fn raw(expr: Expr<'_>) -> *mut PgNode {
    expr.map_or(core::ptr::null_mut(), |expr| expr.as_ptr().cast_mut().cast())
}
pub(super) fn raw_root(root: Root<'_>) -> *mut HostPlannerInfo {
    root.as_ptr().cast_mut().cast()
}
pub(super) fn may_raise(expr: Expr<'_>) -> Result<bool, SiftError> {
    node_may_raise_impl(raw(expr))
}
/// Raises no error, and gives the same result each time.
pub(super) fn is_steady(expr: Expr<'_>) -> Result<bool, SiftError> {
    Ok(!may_raise(expr)? && !planner::is_volatile(expr)?)
}
fn is_closed(expr: Expr<'_>) -> Result<bool, SiftError> {
    Ok(!planner::has_subplans(expr)? && !has_any_param_impl(raw(expr))?)
}
/// Reads only columns of relations that `map` gives a new index.
pub(super) fn is_mapped(expr: Expr<'_>, map: &[u32]) -> Result<bool, SiftError> {
    Ok(remap_columns_impl(raw(expr), map)?.1)
}
pub(super) fn has_rls(root: Root<'_>, entry: PgRef<'_, sys::RangeTblEntry>) -> Result<bool, SiftError> {
    root_rte_has_rls_impl(raw_root(root), entry.as_ptr().cast())
}
pub(super) fn clauses<'a>(list: PgListRef<'a, Node>) -> impl Iterator<Item = Clause<'a>> {
    list.of::<sys::RestrictInfo>()
}
fn is_base(rel: Rel<'_>) -> bool {
    rel.reloptkind() == sys::RelOptKind::RELOPT_BASEREL
}
fn plain_base<'a>(root: Root<'a>, rti: u32) -> Option<Rel<'a>> {
    root.rel(rti).filter(|&rel| is_base(rel) && rel.lateral_relids().is_empty())
}
pub(super) fn implied<'a>(
    root: Root<'a>,
    all: &RelSet,
    outer: &RelSet,
    rel: Rel<'_>,
) -> Result<PgListRef<'a, Node>, SiftError> {
    let members = |set: &RelSet| set.iter().collect::<Vec<_>>();
    planner::implied_equalities(root, &members(all), &members(outer), rel)
}
/// The clauses that join `rel` to the other relations of `all`.
fn joins<'a>(root: Root<'a>, all: &RelSet, rel: Rel<'a>) -> Result<impl Iterator<Item = Clause<'a>>, SiftError> {
    let implied = implied(root, all, &all.minus(&rels(rel.relids())), rel)?;
    Ok(clauses(implied).chain(clauses(rel.joininfo())))
}
fn all_relids(root: Root<'_>, among: &[Rel<'_>]) -> RelSet {
    let known = among.iter().filter(|rel| root.rel(rel.relid()).is_some());
    known.fold(RelSet::default(), |all, rel| all.union(&rels(rel.relids())))
}
fn append_new<'a, T>(items: &mut Vec<PgRef<'a, T>>, item: PgRef<'a, T>) {
    if !items.iter().any(|&other| same(other, item)) {
        items.push(item);
    }
}

fn common_query<'a>(root: Root<'a>, entry: PgRef<'a, sys::RangeTblEntry>) -> Expr<'a> {
    let owner = (0..entry.ctelevelsup()).try_fold(root, |owner, _| owner.parent_root())?;
    let ctes = owner.parse()?.cte_list().of::<sys::CommonTableExpr>();
    let found = ctes.filter(|cte| cte.ctename() == entry.ctename()).last()?;
    found.ctequery().filter(|_| !found.cterecursive())
}
fn is_steady_subquery(entry: PgRef<'_, sys::RangeTblEntry>) -> Result<bool, SiftError> {
    let Some(query) = entry.subquery().filter(|_| !entry.security_barrier() && !entry.lateral()) else {
        return Ok(false);
    };
    let node = Some(query.node());
    Ok(!query.has_modifying_cte()
        && query.row_marks().is_empty()
        && !planner::reads_level(node, 1)?
        && is_steady(node)?)
}
/// `level` is the query level whose columns the rows must not read.
fn is_steady_values(entry: PgRef<'_, sys::RangeTblEntry>, level: u32) -> Result<bool, SiftError> {
    let rows = entry.values_lists().node();
    Ok(is_steady(rows)? && !planner::reads_level(rows, level)? && is_closed(rows)?)
}
fn is_steady_filter(root: Root<'_>, rel: Rel<'_>) -> Result<bool, SiftError> {
    let Some(entry) = root.rte(rel.relid()) else {
        return Ok(false);
    };
    if entry.tablesample().is_some() || !entry.security_quals().is_empty() || has_rls(root, entry)? {
        return Ok(false);
    }
    let source = match entry.rtekind() {
        sys::RTEKind::RTE_RELATION => true,
        sys::RTEKind::RTE_CTE => {
            let query = common_query(root, entry).filter(|_| !entry.self_reference());
            query.is_some() && is_steady(query)?
        }
        sys::RTEKind::RTE_SUBQUERY => is_steady_subquery(entry)?,
        sys::RTEKind::RTE_VALUES => is_steady_values(entry, 1)?,
        _ => false,
    };
    let filters = rel.baserestrictinfo();
    Ok(source && !rinfos_may_raise_impl(filters.as_ptr().cast())? && !planner::is_volatile(filters.node())?)
}

fn ties_scope(clause: Clause<'_>, all: &RelSet, rel: Rel<'_>) -> Result<bool, SiftError> {
    let (required, expr) = (rels(clause.required_relids()), clause.clause());
    if !required.is_subset(all)
        || !required.overlaps(&rels(rel.relids()))
        || required.len() < 2
        || !is_steady(expr)?
        || !is_closed(expr)?
    {
        return Ok(false);
    }
    let Some(expr) = expr else {
        return Ok(false);
    };
    Ok(planner::vars(expr)?.of::<sys::Var>().all(|var| var.varlevelsup() == 0 && all.contains(var.varno() as u32)))
}
/// Whether the rows of a relation of the scope can be read again to give keys.
fn is_steady_scope(root: Root<'_>, rel: Rel<'_>) -> Result<bool, SiftError> {
    let Some(entry) = root.rte(rel.relid()) else {
        return Ok(false);
    };
    let inner_side = |join: PgRef<'_, sys::SpecialJoinInfo>| {
        !matches!(join.jointype(), sys::JoinType::JOIN_INNER | sys::JoinType::JOIN_SEMI)
            && join.syn_righthand().contains(rel.relid())
    };
    if root.join_info_list().of().any(inner_side) {
        return Ok(false);
    }
    let source = match entry.rtekind() {
        sys::RTEKind::RTE_RELATION => !has_rls(root, entry)? && !planner::has_children(entry.relid())?,
        sys::RTEKind::RTE_CTE => !entry.self_reference(),
        sys::RTEKind::RTE_SUBQUERY => is_steady_subquery(entry)?,
        sys::RTEKind::RTE_VALUES => is_steady_values(entry, 0)?,
        _ => false,
    };
    if !source || rinfos_may_raise_impl(rel.baserestrictinfo().as_ptr().cast())? {
        return Ok(false);
    }
    for clause in clauses(rel.baserestrictinfo()) {
        if planner::is_volatile(clause.clause())? || !is_closed(clause.clause())? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn add_scope_rel<'a>(root: Root<'a>, rti: u32, found: &mut Vec<Rel<'a>>) -> Result<(), SiftError> {
    let Some(rel) = plain_base(root, rti) else {
        return Ok(());
    };
    if found.iter().any(|&other| same(other, rel)) || !is_steady_scope(root, rel)? {
        return Ok(());
    }
    let all = all_relids(root, found).union(&rels(rel.relids()));
    for clause in joins(root, &all, rel)? {
        if ties_scope(clause, &all, rel)? {
            found.push(rel);
            break;
        }
    }
    Ok(())
}

/// The relations from which clauses reach further ones.
struct Reach {
    relids: RelSet,
    map: Vec<u32>,
}
impl Reach {
    fn is_reached_by(&self, clause: Clause<'_>, rti: u32, with: &RelSet) -> Result<bool, SiftError> {
        let required = rels(clause.required_relids());
        Ok(!clause.pseudoconstant()
            && required.contains(rti)
            && required.overlaps(&self.relids)
            && required.is_subset(with)
            && is_steady(clause.clause())?
            && is_mapped(clause.clause(), &self.map)?)
    }
    fn reaches(&mut self, root: Root<'_>, rel: Rel<'_>) -> Result<bool, SiftError> {
        let rti = rel.relid();
        let with = self.relids.clone().union(&RelSet::single(rti));
        let implied = implied(root, &with, &self.relids, rel)?;
        self.map[rti as usize] = 1;
        let mut reached = false;
        for clause in clauses(implied).chain(clauses(rel.joininfo())) {
            if self.is_reached_by(clause, rti, &with)? {
                reached = true;
                break;
            }
        }
        self.map[rti as usize] = u32::from(reached);
        if reached {
            self.relids.insert(rti);
        }
        Ok(reached)
    }
    /// Reaches all of `relations`, or none.
    fn extend(&mut self, root: Root<'_>, relations: &[Rel<'_>]) -> Result<bool, SiftError> {
        let before = self.relids.clone();
        let mut left = relations.to_vec();
        loop {
            let waiting = left.len();
            let mut next = Vec::new();
            for rel in left {
                if !self.relids.contains(rel.relid()) && !self.reaches(root, rel)? {
                    next.push(rel);
                }
            }
            if next.is_empty() {
                return Ok(true);
            }
            if next.len() == waiting {
                break;
            }
            left = next;
        }
        for rel in relations.iter().filter(|rel| !before.contains(rel.relid())) {
            self.map[rel.relid() as usize] = 0;
        }
        self.relids = before;
        Ok(false)
    }
}
/// Adds the filtered dimensions before `at` that clauses connect to `found`.
fn add_filter_rels<'a>(
    root: Root<'a>,
    shape: &KeyShape<'a>,
    at: usize,
    found: &mut Vec<Rel<'a>>,
) -> Result<(), SiftError> {
    let mut reach =
        Reach { relids: all_relids(root, found), map: vec![0; root.simple_rel_array_size().max(1) as usize] };
    for rti in found.iter().map(|rel| rel.relid()).filter(|&rti| root.rel(rti).is_some()) {
        reach.map[rti as usize] = 1;
    }
    let outer_joins = rels(root.outer_join_rels());
    for dim in &shape.dims[..at] {
        if dim.lateral || !dim.joined || !matches!(dim.mode, SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI) {
            continue;
        }
        let nulls = |join: PgRef<'_, sys::SpecialJoinInfo>| {
            join.jointype() != sys::JoinType::JOIN_SEMI
                && (rels(join.min_righthand()).overlaps(&dim.relids)
                    || (join.jointype() == sys::JoinType::JOIN_FULL && rels(join.min_lefthand()).overlaps(&dim.relids))
                    || (join.ojrelid() != 0 && dim.relids.contains(join.ojrelid())))
        };
        if root.join_info_list().of().any(nulls) {
            continue;
        }
        let members = dim.relids.minus(&outer_joins);
        let relations: Vec<_> = members.iter().filter_map(|rti| plain_base(root, rti)).collect();
        let filters = dim.mode == SAGG_J_SEMI_EQUI
            || members.len() > 1
            || relations.iter().any(|rel| !rel.baserestrictinfo().is_empty());
        if relations.is_empty() || relations.len() != members.len() || !filters {
            continue;
        }
        let mut steady = true;
        for &rel in &relations {
            steady = steady && is_steady_filter(root, rel)?;
        }
        if steady && reach.extend(root, &relations)? {
            relations.into_iter().for_each(|rel| append_new(found, rel));
        }
    }
    Ok(())
}

fn builtin_operators(class: PgRef<'_, sys::EquivalenceClass>) -> bool {
    class.ec_opfamilies().iter().any(|family| family < FIRST_NORMAL_OID)
        && clauses(class.ec_sources()).all(|source| {
            source
                .clause()
                .and_then(PgRef::cast::<sys::OpExpr>)
                .is_some_and(|operator| operator.opno() < FIRST_NORMAL_OID)
        })
}
fn class_key(
    root: Root<'_>,
    class: PgRef<'_, sys::EquivalenceClass>,
    rel: &RelSet,
    have: &RelSet,
) -> Result<Option<CSiftAggKey>, SiftError> {
    if class.ec_has_const() || class.ec_has_volatile() || class.ec_broken() || !builtin_operators(class) {
        return Ok(None);
    }
    let (mut probe, mut key) = (None, None);
    for member in class.ec_members().of::<sys::EquivalenceMember>().filter(|member| !member.em_is_child()) {
        let Some(expr) = member.em_expr() else {
            continue;
        };
        let read = rels(planner::varnos(Some(root), expr)?);
        if read.is_empty() || !is_steady(Some(expr))? {
            continue;
        }
        if read.is_subset(rel) && key.is_none() {
            key = Some(expr);
        } else if read.is_subset(have) && probe.is_none() {
            probe = Some(expr);
        }
    }
    let (Some(probe), Some(key)) = (probe, key) else {
        return Ok(None);
    };
    let (left, right) = (u64::from(expr_type(raw(Some(probe)))?), u64::from(expr_type(raw(Some(key)))?));
    let mut equality = 0;
    for family in class.ec_opfamilies().iter().filter(|&family| family < FIRST_NORMAL_OID) {
        equality = leaf::family_member(u64::from(family), left, right, BTEQUAL_STRATEGY_NUMBER as u64)? as u32;
        if equality != 0 {
            break;
        }
    }
    let builtin = equality != 0 && equality < FIRST_NORMAL_OID;
    let expr = raw(Some(key)).cast();
    Ok(builtin.then(|| CSiftAggKey { expr, opno: equality, collid: class.ec_collation(), null_safe: false }))
}
/// The key of `rel` in `clause`, compared with columns of `have`.
fn clause_key(clause: Clause<'_>, rel: &RelSet, have: &RelSet) -> Result<Option<CSiftAggKey>, SiftError> {
    let (operator, null_safe) = join_key_op(u64_p(clause.as_ptr()))?;
    // SAFETY: the operator is part of the live clause.
    let operator = unsafe { PgRef::<Node>::from_raw(u64_ptr(operator)) }.filter(|_| !null_safe);
    let Some(operator) = operator.and_then(PgRef::cast::<sys::OpExpr>) else {
        return Ok(None);
    };
    let (Some(a), Some(b)) = (operator.args().get(0), operator.args().get(1)) else {
        return Ok(None);
    };
    let (reads_a, reads_b) = (rels(planner::varnos(None, a)?), rels(planner::varnos(None, b)?));
    let key = if reads_a.is_subset(rel) && reads_b.is_subset(have) {
        a
    } else if reads_b.is_subset(rel) && reads_a.is_subset(have) {
        b
    } else {
        return Ok(None);
    };
    let (opno, collid) = (operator.opno(), operator.inputcollid());
    Ok(Some(CSiftAggKey { expr: raw(Some(key)).cast(), opno, collid, null_safe: false }))
}
/// Whether the relations `have` give a unique key of `rel`; a semijoin needs any key.
fn has_unique_key(root: Root<'_>, rel: Rel<'_>, have: &RelSet, semi: bool, table: bool) -> Result<bool, SiftError> {
    let own = rels(rel.relids());
    let both = have.clone().union(&own);
    let mut keys = Vec::new();
    for other in both.iter().filter_map(|rti| root.rel(rti)) {
        for clause in clauses(other.joininfo()) {
            let required = rels(clause.required_relids());
            if !required.overlaps(&own) {
                continue;
            }
            if !required.is_subset(&both) || !is_steady(clause.clause())? {
                return Ok(false);
            }
            if keys.len() < MAX_KEYS {
                keys.extend(clause_key(clause, &own, have)?);
            }
        }
    }
    for class in root.eq_classes().of::<sys::EquivalenceClass>() {
        if keys.len() < MAX_KEYS {
            keys.extend(class_key(root, class, &own, have)?);
        }
    }
    Ok(!keys.is_empty() && (semi || (table && rel_unique_on_impl(rel.as_ptr().cast(), &keys)?)))
}
/// Adds the dimensions that only filter the rows of `found`.
fn add_filter_dims<'a>(
    root: Root<'a>,
    shape: &KeyShape<'a>,
    at: usize,
    found: &mut Vec<Rel<'a>>,
) -> Result<(), SiftError> {
    if shape.dims.iter().any(|dim| star_preserves_dim(dim.mode)) {
        return Ok(());
    }
    let mut have = found.iter().fold(RelSet::default(), |all, rel| all.union(&rels(rel.relids())));
    let mut added = true;
    while added {
        added = false;
        for (i, dim) in shape.dims.iter().enumerate() {
            let semi = dim.mode == SAGG_J_SEMI_EQUI;
            if i == at || dim.lateral || !(semi || (i < at && dim.mode == SAGG_J_INNER_EQUI)) {
                continue;
            }
            let Some(rel) = dim.relids.only().and_then(|rti| plain_base(root, rti)) else {
                continue;
            };
            let table = rel.rtekind() == sys::RTEKind::RTE_RELATION;
            if found.iter().any(|&other| same(other, rel))
                || !is_steady_filter(root, rel)?
                || !has_unique_key(root, rel, &have, semi, table)?
            {
                continue;
            }
            found.push(rel);
            have.union_with(&rels(rel.relids()));
            added = true;
        }
    }
    Ok(())
}

fn key_rel<'a>(root: Root<'a>, shape: &KeyShape<'a>, at: usize, rti: u32) -> Option<Rel<'a>> {
    let kind = root.rte(rti)?.rtekind();
    match shape.role(rti)? {
        Role::Elem => shape.element(rti).filter(|_| kind == sys::RTEKind::RTE_FUNCTION),
        Role::Fact => root.rel(rti),
        Role::Dim(dim) => root.rel(rti).filter(|rel| {
            use sys::RTEKind;
            dim < at
                && !shape.dims[dim].lateral
                && rel.lateral_relids().is_empty()
                && matches!(
                    kind,
                    RTEKind::RTE_RELATION | RTEKind::RTE_SUBQUERY | RTEKind::RTE_CTE | RTEKind::RTE_VALUES
                )
        }),
    }
}
/// The relations that give the values of `columns` before dimension `at` joins; `None` when they do not.
pub fn key_rels<'a>(
    root: Root<'a>,
    shape: &KeyShape<'a>,
    at: usize,
    columns: PgListRef<'_, Node>,
) -> Result<Option<Vec<Rel<'a>>>, SiftError> {
    let mut found = vec![shape.fact];
    for column in columns.of::<sys::Var>() {
        let Some(rel) = key_rel(root, shape, at, column.varno() as u32) else {
            return Ok(None);
        };
        append_new(&mut found, rel);
    }
    add_filter_dims(root, shape, at, &mut found)?;
    add_filter_rels(root, shape, at, &mut found)?;
    for dim in shape.dims[..at].iter().filter(|dim| !dim.lateral) {
        if matches!(dim.mode, SAGG_J_INNER_EQUI | SAGG_J_SEMI_EQUI | SAGG_J_RANGE_SMALL | SAGG_J_RANGE_SEMI) {
            for rti in dim.relids.iter() {
                add_scope_rel(root, rti, &mut found)?;
            }
        }
    }
    Ok(Some(found))
}
/// The clauses that join the relations `among` to each other.
pub fn key_ties<'a>(root: Root<'a>, among: &[Rel<'a>]) -> Result<Vec<PgRef<'a, Node>>, SiftError> {
    let all = all_relids(root, among);
    let mut ties = Vec::new();
    for &rel in among.iter().filter(|rel| root.rel(rel.relid()).is_some()) {
        for clause in joins(root, &all, rel)? {
            if rels(clause.required_relids()).is_subset(&all) && is_steady(clause.clause())? {
                clause.clause().into_iter().for_each(|expr| append_new(&mut ties, expr));
            }
        }
    }
    Ok(ties)
}
/// How many rows the query of the keys gives.
pub fn key_rows(root: Root<'_>, among: &[Rel<'_>], columns: PgListRef<'_, Node>) -> Result<f64, SiftError> {
    let mut rows = 1.0;
    for (i, rel) in among.iter().enumerate() {
        if i == 0 {
            let filtered = planner::selectivity(root, rel.baserestrictinfo(), 0)?;
            rows = native::clamp_rows(rel.tuples() * filtered);
        } else if !rel.lateral_relids().is_empty() || rel.rtekind() == sys::RTEKind::RTE_FUNCTION {
            rows *= rel.rows().max(1.0);
        } else if rel.rtekind() == sys::RTEKind::RTE_RELATION && rel.tuples() > 0.0 {
            rows *= (rel.rows().max(1.0) / rel.tuples()).min(1.0);
        }
    }
    let mut keys = 1.0;
    for column in columns.of::<sys::Var>() {
        keys *= if root.rel(column.varno() as u32).is_some() {
            let own = copy_object(column.as_ptr().cast())?;
            remap_var(own, None, None, Some(0));
            // SAFETY: the copy is a new node.
            planner::expected_distinct_values(root, unsafe { planner::live(own)? })?
        } else {
            DEFAULT_DISTINCT
        };
    }
    Ok(f64::min(rows, keys))
}
/// Where the query of the keys has each relation; 0 when it does not.
pub(super) fn key_map(root: Root<'_>, among: &[Rel<'_>]) -> Vec<u32> {
    let entries = root.parse().map_or(0, |query| query.rtable().len()) + 1;
    let mut map = vec![0; entries.max(root.simple_rel_array_size() as usize)];
    for (rel, at) in among.iter().zip(1..) {
        if let Some(place) = map.get_mut(rel.relid() as usize) {
            *place = at;
        }
    }
    map
}
pub fn keys_query(
    root: Root<'_>,
    among: &[Rel<'_>],
    quals: *mut PgList,
    columns: *mut PgList,
) -> Result<*mut PgNode, SiftError> {
    keys_query_build(raw_root(root), among, quals, columns, &key_map(root, among))
}
