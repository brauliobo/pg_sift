//! Whether an expression or query may raise an error for some row.

mod calls;
mod names;
pub(super) mod outputs;
pub(super) mod refs;
pub(super) mod rls;
pub(super) mod support;

use super::key_rels::{Expr, Root, same};
use super::keys_src::query_one_row_at_most_impl;
use crate::abi::consts::RELKIND_MATVIEW;
use crate::ile::{leaf, native};
use crate::plan::consts::RELKIND_FOREIGN_TABLE;
use crate::plan::host::snapshot::ast_memo_gen;
use calls::Call;
use core::cell::RefCell;
use sift_abi::pg::{BYTEAOID, FIRST_NORMAL_OID};
use sift_host::SiftError;
use sift_pg_base::backend_cell::PgBackendStatic;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::tree::{self, OuterRefs, QueryWalk, any_child};
use sift_pg_base::pg::{exprs, planner};
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, NodeTag, RTEKind, SubLinkType};

type Found = Result<bool, SiftError>;
type Item<'a> = PgRef<'a, Node>;
pub(super) type Query<'a> = PgRef<'a, sys::Query>;
pub(super) type Entry<'a> = PgRef<'a, sys::RangeTblEntry>;
type Plan<'a> = PgRef<'a, sys::SubPlan>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct RaiseFlags {
    /// A CTE of a query outside of the walk raises nothing.
    pub outer_ctes: bool,
    /// The query does not run the expression itself, so a volatile function has an effect of its own.
    pub unrun: bool,
    /// The planner has not folded the constants of the expression.
    pub unplanned: bool,
    /// The columns of the first query are not those of its relations.
    pub virtual_top: bool,
    pub ignore_bc_trunc: bool,
    /// The WHERE clause of the planned query guards what is computed after it.
    pub top_quals: bool,
}
impl RaiseFlags {
    fn bits(self) -> u64 {
        let flags =
            [self.outer_ctes, self.unrun, self.unplanned, self.virtual_top, self.ignore_bc_trunc, self.top_quals];
        flags.iter().fold(0, |bits, &flag| bits << 1 | u64::from(flag))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct RaiseWalk<'a> {
    /// The expression runs when its node starts, so no other init plan has run.
    pub at_start: bool,
    /// The query whose init plans give the executor parameters.
    pub inits: Option<Root<'a>>,
    pub planned: Option<Root<'a>>,
    /// What holds for each row of the query at level `base_queries`.
    pub quals: Expr<'a>,
    pub base_queries: usize,
    pub queries: Vec<Query<'a>>,
    pub quiet_ctes: Vec<Item<'a>>,
    /// The SQL functions the walk is in.
    pub active: Vec<u32>,
    pub in_body: u32,
    pub flags: RaiseFlags,
}

/// The conditions that hold for each row of a FROM clause.
pub(super) fn inner_quals<'a>(from: Expr<'a>) -> Result<Expr<'a>, SiftError> {
    fn add<'a>(node: Expr<'a>, quals: &mut Vec<Item<'a>>) {
        let Some(node) = node else { return };
        if let Some(from) = node.cast::<sys::FromExpr>() {
            exprs::conjuncts(from.quals(), quals);
            from.fromlist().iter().for_each(|item| add(item, quals));
        } else if let Some(join) =
            node.cast::<sys::JoinExpr>().filter(|join| join.jointype() == sys::JoinType::JOIN_INNER)
        {
            add(join.larg(), quals);
            add(join.rarg(), quals);
            exprs::conjuncts(join.quals(), quals);
        }
    }
    let mut quals = Vec::new();
    add(from, &mut quals);
    exprs::conjunction(&quals)
}
pub(super) fn query_quals<'a>(query: Query<'a>) -> Result<Expr<'a>, SiftError> {
    inner_quals(query.jointree().map(PgRef::node))
}

fn is_row_link(kind: SubLinkType) -> bool {
    matches!(kind, SubLinkType::EXPR_SUBLINK | SubLinkType::ROWCOMPARE_SUBLINK | SubLinkType::MULTIEXPR_SUBLINK)
}
fn accumulates_arrays(kind: SubLinkType, of: u32) -> Found {
    Ok(kind == SubLinkType::ARRAY_SUBLINK && native::type_info_bool(5, u64::from(of))?)
}
fn first_output<'a>(query: Query<'a>) -> Expr<'a> {
    query.target_list().get(0)?.cast::<sys::TargetEntry>()?.expr()
}

pub(super) fn entry_raises_itself(entry: Entry<'_>) -> Found {
    if entry.rtekind() != RTEKind::RTE_RELATION {
        return Ok(entry.rtekind() == RTEKind::RTE_TABLEFUNC);
    }
    let kind = u64::from(entry.relkind() as u8);
    if entry.tablesample().is_some() || kind == RELKIND_FOREIGN_TABLE {
        return Ok(true);
    }
    if entry.inh() {
        for relid in exprs::relation_tree(entry.relid())? {
            if leaf::relation_kind(u64::from(relid))? == RELKIND_FOREIGN_TABLE {
                return Ok(true);
            }
        }
    }
    Ok(kind == u64::from(RELKIND_MATVIEW) && !native::populated_bool(0, u64::from(entry.relid()), 0)?)
}

/// Whether a node raises whatever its functions and parts do.
pub(super) fn node_raises_itself(node: Item<'_>) -> Found {
    match node.tag() {
        NodeTag::T_CoerceToDomain
        | NodeTag::T_JsonExpr
        | NodeTag::T_JsonConstructorExpr
        | NodeTag::T_XmlExpr
        | NodeTag::T_TableFunc
        | NodeTag::T_NextValueExpr => Ok(true),
        NodeTag::T_CoerceViaIO => node.cast().map_or(Ok(false), outputs::cast_raises),
        NodeTag::T_ArrayExpr => Ok(node.cast::<sys::ArrayExpr>().is_some_and(PgRef::<sys::ArrayExpr>::multidims)),
        NodeTag::T_SubscriptingRef => node.cast::<sys::SubscriptingRef>().map_or(Ok(false), |item| {
            let handler = leaf::subscript_handler(u64::from(item.refcontainertype()))?;
            Ok(item.refassgnexpr().is_some() || handler as u32 >= FIRST_NORMAL_OID)
        }),
        NodeTag::T_JsonIsPredicate => node
            .cast::<sys::JsonIsPredicate>()
            .map_or(Ok(false), |test| Ok(leaf::base_type(exprs::type_of(test.expr())?)? as u32 == BYTEAOID)),
        _ => Ok(false),
    }
}

fn is_quiet_operator(operator: u32, function: u32) -> bool {
    operator < FIRST_NORMAL_OID
        && matches!(
            function,
            60 | 63 | 64 | 65 | 66 | 67 | 84 | 144..=151 | 157..=169 | 287..=298 | 467..=472
                | 474..=479 | 740..=743 | 852..=857 | 1086..=1091 | 1152..=1157 | 2052..=2057
        )
}
/// Whether the kinds of the nodes alone tell that nothing raises.
fn is_quiet(node: Item<'_>) -> Found {
    let quiet = match node.tag() {
        NodeTag::T_Var | NodeTag::T_Const | NodeTag::T_RangeTblRef | NodeTag::T_CaseTestExpr => return Ok(true),
        NodeTag::T_Param => {
            return Ok(node
                .cast::<sys::Param>()
                .is_some_and(|param| param.paramkind() == sys::ParamKind::PARAM_EXTERN));
        }
        NodeTag::T_List
        | NodeTag::T_TargetEntry
        | NodeTag::T_RelabelType
        | NodeTag::T_BooleanTest
        | NodeTag::T_BoolExpr
        | NodeTag::T_CoalesceExpr
        | NodeTag::T_CaseExpr
        | NodeTag::T_CaseWhen => true,
        NodeTag::T_NullTest => node.cast::<sys::NullTest>().is_some_and(|test| !test.argisrow()),
        NodeTag::T_OpExpr => {
            node.cast::<sys::OpExpr>().is_some_and(|call| is_quiet_operator(call.opno(), call.opfuncid()))
        }
        NodeTag::T_ScalarArrayOpExpr => {
            node.cast::<sys::ScalarArrayOpExpr>().is_some_and(|call| is_quiet_operator(call.opno(), call.opfuncid()))
        }
        NodeTag::T_FuncExpr => node
            .cast::<sys::FuncExpr>()
            .is_some_and(|call| matches!(call.funcid(), 3214 | 3478 | 4047) && !call.funcvariadic()),
        NodeTag::T_Aggref => node.cast::<sys::Aggref>().is_some_and(outputs::is_quiet_aggregate),
        NodeTag::T_RestrictInfo => node.cast::<sys::RestrictInfo>().is_some_and(|clause| clause.orclause().is_none()),
        _ => false,
    };
    Ok(quiet && !any_child(node, |part| Ok(!is_quiet(part)?))?)
}

/// Answers for expressions that live until the planner reads another query.
#[derive(Debug)]
pub(super) struct PlanMemo<const N: usize>([(u64, [u64; 6], bool); N]);

impl<const N: usize> PlanMemo<N> {
    pub(super) const fn new() -> Self {
        Self([(0, [0; 6], false); N])
    }
    fn slot(key: &[u64; 6]) -> usize {
        let hash =
            key.iter().fold(0u64, |hash, &word| (hash.rotate_left(23) ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        (hash >> 32) as usize % N
    }
    pub(super) fn answer(
        memo: &'static PgBackendStatic<RefCell<Self>>,
        key: Option<[u64; 6]>,
        ask: impl FnOnce() -> Found,
    ) -> Found {
        let epoch = ast_memo_gen();
        let Some(key) = key.filter(|_| epoch != 0) else { return ask() };
        let slot = Self::slot(&key);
        let known = memo.with_borrow(|memo| memo.0[slot]);
        if (known.0, known.1) == (epoch, key) {
            return Ok(known.2);
        }
        let answer = ask()?;
        memo.with_borrow_mut(|memo| memo.0[slot] = (epoch, key, answer));
        Ok(answer)
    }
}
pub(super) fn address<T>(node: Option<PgRef<'_, T>>) -> u64 {
    node.map_or(0, |node| node.as_ptr().addr() as u64)
}

sift_pg_base::pg_backend_local! {
    static RAISE_MEMO: RefCell<PlanMemo<512>> = const { RefCell::new(PlanMemo::new()) };
}

impl<'a> RaiseWalk<'a> {
    pub(super) fn of_query(query: Query<'a>) -> Self {
        Self { queries: vec![query], ..Self::default() }
    }
    pub(super) fn planned(root: Root<'a>) -> Self {
        Self { inits: Some(root), planned: Some(root), queries: root.parse().into_iter().collect(), ..Self::default() }
    }
    /// The query of a planned root itself, as a dimension reads it.
    fn planned_query(root: Root<'a>) -> Self {
        let flags = RaiseFlags { unrun: true, top_quals: true, ..RaiseFlags::default() };
        Self { inits: Some(root), planned: Some(root), base_queries: 1, flags, ..Self::default() }
    }
    pub(super) fn planned_query_raises(root: Root<'a>) -> Found {
        Self::planned_query(root).answer(root.parse().map(PgRef::node))
    }

    pub(super) fn answer(mut self, node: Expr<'a>) -> Found {
        let Some(node) = node else { return Ok(false) };
        if is_quiet(node)? {
            return Ok(false);
        }
        let known = self.queries.len() <= 2
            && self.quiet_ctes.is_empty()
            && address(self.inits) == address(self.planned)
            && !self.flags.top_quals;
        let levels = (self.base_queries as u64) << 32 | (self.queries.len() as u64) << 48;
        let key = known.then(|| {
            let query = |level: usize| address(self.queries.get(level).copied());
            let meta = self.flags.bits() | levels;
            [address(self.planned), query(0), query(1), address(self.quals), address(Some(node)), meta]
        });
        PlanMemo::answer(&RAISE_MEMO, key, || self.raises(node))
    }

    fn may_raise(&mut self, node: Expr<'a>) -> Found {
        node.map_or(Ok(false), |node| self.raises(node))
    }

    fn raises(&mut self, node: Item<'a>) -> Found {
        let raises = match node.tag() {
            NodeTag::T_RangeTblEntry => return node.cast().map_or(Ok(false), |entry| self.entry_raises(entry)),
            NodeTag::T_Query => return node.cast().map_or(Ok(false), |query| self.query_raises(query)),
            NodeTag::T_SubPlan => return node.cast().map_or(Ok(false), |plan| self.subplan_raises(plan)),
            NodeTag::T_CaseExpr => return node.cast().map_or(Ok(false), |case| self.case_raises(case)),
            NodeTag::T_Param => node.cast().map_or(Ok(false), |param| self.param_raises(param))?,
            NodeTag::T_Aggref => node.cast().map_or(Ok(false), |call| outputs::aggregate_raises(call, false))?,
            NodeTag::T_WindowFunc => node.cast().map_or(Ok(false), outputs::window_function_raises)?,
            NodeTag::T_SubLink => node.cast().map_or(Ok(false), |link| self.sublink_raises(link))?,
            NodeTag::T_RowCompareExpr => node.cast().map_or(Ok(false), |test| self.row_compare_raises(test))?,
            NodeTag::T_MinMaxExpr => node.cast().map_or(Ok(false), |call| self.min_max_raises(call))?,
            NodeTag::T_FuncExpr
            | NodeTag::T_OpExpr
            | NodeTag::T_DistinctExpr
            | NodeTag::T_NullIfExpr
            | NodeTag::T_ScalarArrayOpExpr => {
                let call = Call::of(node)?.filter(|call| call.function != 0);
                let raises = call.map_or(Ok(false), |call| self.call_raises(&call))?
                    || node.cast().map_or(Ok(false), |call| self.operator_support_raises(call))?;
                // PostgreSQL reads the value of an indexed expression instead of computing it.
                if raises {
                    return Ok(!refs::is_indexed(node, &self.queries, self.flags.virtual_top)?);
                }
                false
            }
            _ => node_raises_itself(node)?,
        };
        Ok(raises || any_child(node, |part| self.raises(part))?)
    }

    fn param_raises(&mut self, param: PgRef<'a, sys::Param>) -> Found {
        if param.paramkind() != sys::ParamKind::PARAM_EXEC || self.at_start {
            return Ok(param.paramkind() == sys::ParamKind::PARAM_EXEC);
        }
        let plan = self.inits.and_then(|root| Some((root, init_plan_of(root, param)?)));
        plan.map_or(Ok(false), |(root, plan)| Ok(!init_plan_is_quiet(root, plan)?))
    }

    fn row_compare_raises(&mut self, test: PgRef<'a, sys::RowCompareExpr>) -> Found {
        let (operators, families) = (test.opnos().iter(), test.opfamilies().iter());
        let sides = test.largs().iter().zip(test.rargs().iter());
        for (((operator, family), collation), (left, right)) in
            operators.zip(families).zip(test.inputcollids().iter()).zip(sides)
        {
            let types = native::operators_raw(2, u64::from(operator), 0, 0, 0)?;
            let function = support::order_function(family, types[0], types[1])?;
            let args = [left, right].into_iter().flatten().collect::<Vec<_>>();
            if self.support_raises(function, exprs::list_of(&args)?, sift_abi::pg::INT4OID, collation)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn min_max_raises(&mut self, call: PgRef<'a, sys::MinMaxExpr>) -> Found {
        let compare = native::type_cache_raw(u64::from(call.minmaxtype()))?[2] as u32;
        self.support_raises(compare, call.args(), sift_abi::pg::INT4OID, call.inputcollid())
    }

    fn query_raises(&mut self, query: Query<'a>) -> Found {
        exprs::check_stack()?;
        if query.command_type() != sys::CmdType::CMD_SELECT
            || query.utility_stmt().is_some()
            || !query.row_marks().is_empty()
            || query.has_modifying_cte()
            || outputs::limit_raises(query.limit_count())?
            || outputs::limit_raises(query.limit_offset())?
            || (!self.active.is_empty() && !exprs::may_read(query)?)
            || outputs::sorts_raise(query)?
            || support::derives_raising(query)?
        {
            return Ok(true);
        }
        self.queries.push(query);
        let planned = self.planned.filter(|_| self.flags.top_quals);
        let raises = match planned.filter(|root| root.parse().is_some_and(|parse| same(parse, query))) {
            Some(root) => self.top_query_raises(root, query),
            None => tree::any_query_child(query, QueryWalk::EntriesFirst, |part| self.raises(part)),
        };
        self.queries.pop();
        raises
    }

    fn top_query_raises(&mut self, root: Root<'a>, query: Query<'a>) -> Found {
        let outer = (self.quals.take(), self.base_queries);
        self.base_queries = self.queries.len();
        let mut raises = self.planned_entries_raise(root, query)?
            || self.may_raise(query.jointree().map(PgRef::node))?
            || self.may_raise(query.set_operations())?
            || self.may_raise(query.cte_list().node())?;
        if !raises {
            self.quals = query_quals(query)?;
            raises = tree::any_output_child(query, |part| self.raises(part))?;
        }
        (self.quals, self.base_queries) = outer;
        Ok(raises)
    }

    fn scan_raises(&mut self, entry: Entry<'a>) -> Found {
        Ok(self.entry_raises(entry)? || tree::any_entry_child(entry, true, |part| self.raises(part))?)
    }

    fn planned_entries_raise(&mut self, root: Root<'a>, query: Query<'a>) -> Found {
        let entries = query.rtable().indexed::<sys::RangeTblEntry>().map(|(slot, entry)| (entry, slot as u32 + 1));
        if root.simple_rel_array_size() <= 0 {
            for (entry, _) in entries {
                if self.scan_raises(entry)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let read = root.all_baserels();
        let whole = query.set_operations().is_some() || read.is_empty();
        for (entry, rti) in entries {
            let Some(rel) = root.rel(rti) else { continue };
            if entry.rtekind() != RTEKind::RTE_SUBQUERY {
                if self.scan_raises(entry)? {
                    return Ok(true);
                }
                continue;
            }
            let dummy = planner::is_dummy(rel)?;
            let is_read =
                if whole { rel.reloptkind() == sys::RelOptKind::RELOPT_BASEREL && !dummy } else { read.contains(rti) };
            if !is_read {
                continue;
            }
            if self.may_raise(entry.security_quals().node())? {
                return Ok(true);
            }
            let raises = match rel.subroot() {
                Some(subroot) => Self::planned_query(subroot).may_raise(subroot.parse().map(PgRef::node))?,
                None if entry.inh() => self.appended_raises(root, rti)?,
                None => !dummy && self.may_raise(entry.subquery().map(PgRef::node))?,
            };
            if raises {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn appended_raises(&mut self, root: Root<'a>, parent: u32) -> Found {
        let parts = root.append_rel_list().of::<sys::AppendRelInfo>().filter(|part| part.parent_relid() == parent);
        for child in parts.map(PgRef::<sys::AppendRelInfo>::child_relid) {
            let Some(rel) = root.rel(child) else { continue };
            if planner::is_dummy(rel)? {
                continue;
            }
            let raises = match rel.subroot().filter(|_| rel.rtekind() == RTEKind::RTE_SUBQUERY) {
                Some(subroot) => Self::planned_query(subroot).may_raise(subroot.parse().map(PgRef::node))?,
                None => root.rte(child).map_or(Ok(false), |entry| self.scan_raises(entry))?,
            };
            if raises {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn entry_raises(&mut self, entry: Entry<'a>) -> Found {
        Ok(entry_raises_itself(entry)?
            || (entry.rtekind() == RTEKind::RTE_CTE && !entry.self_reference() && self.cte_raises(entry)?))
    }

    fn cte_raises(&mut self, entry: Entry<'a>) -> Found {
        let up = entry.ctelevelsup() as usize;
        let level = self.queries.len().checked_sub(up + 1);
        let mut outer = self.planned.filter(|_| level.is_none());
        for _ in self.queries.len()..=up {
            outer = outer.and_then(PgRef::<sys::PlannerInfo>::parent_root);
        }
        let owner = match level {
            Some(level) => Some(self.queries[level]),
            None if outer.is_none() => return Ok(!self.flags.outer_ctes),
            None => outer.and_then(PgRef::<sys::PlannerInfo>::parse),
        };
        let ctes = owner.into_iter().flat_map(|owner| owner.cte_list().of::<sys::CommonTableExpr>());
        let body = ctes
            .filter(|cte| cte.ctename() == entry.ctename())
            .last()
            .and_then(PgRef::<sys::CommonTableExpr>::ctequery);
        let body = body.ok_or_else(|| SiftError::invariant("the CTE a scan reads is one of its query"))?;
        if self.quiet_ctes.iter().any(|&quiet| same(quiet, body)) {
            return Ok(false);
        }
        let planned = self.planned;
        let queries = match level {
            Some(level) => self.queries[..=level].to_vec(),
            None => {
                self.planned = outer;
                owner.into_iter().collect()
            }
        };
        let queries = core::mem::replace(&mut self.queries, queries);
        let raises = self.raises(body);
        (self.queries, self.planned) = (queries, planned);
        if matches!(raises, Ok(false)) {
            self.quiet_ctes.push(body);
        }
        raises
    }

    fn subplan_raises(&mut self, plan: Plan<'a>) -> Found {
        let Some((root, query)) = self.planned.and_then(|root| planned_as(root, plan)) else { return Ok(true) };
        let kind = plan.sub_link_type();
        if (is_row_link(kind) && !outputs::gives_one_row(query))
            || accumulates_arrays(kind, plan.first_col_type())?
            || (plan.use_hash_table() && self.hashed_test_raises(plan.testexpr())?)
        {
            return Ok(true);
        }
        let mut inner = Self {
            at_start: self.at_start,
            inits: Some(root),
            planned: Some(root),
            quiet_ctes: core::mem::take(&mut self.quiet_ctes),
            active: self.active.clone(),
            in_body: self.in_body,
            flags: RaiseFlags { virtual_top: false, unrun: true, ..self.flags },
            ..Self::default()
        };
        let raises = inner.raises(query.node())?;
        self.quiet_ctes = inner.quiet_ctes;
        Ok(raises || any_child(plan.node(), |part| self.raises(part))?)
    }

    fn sublink_raises(&mut self, link: PgRef<'a, sys::SubLink>) -> Found {
        let (kind, query) = (link.sub_link_type(), link.subselect().and_then(PgRef::cast::<sys::Query>));
        Ok((is_row_link(kind) && !query.is_some_and(outputs::gives_one_row))
            || (kind == SubLinkType::ARRAY_SUBLINK
                && accumulates_arrays(kind, exprs::type_of(query.and_then(first_output))?)?)
            || (kind == SubLinkType::ANY_SUBLINK && self.hashed_test_raises(link.testexpr())?))
    }

    /// A branch of a CASE without argument runs only where its condition holds.
    fn case_raises(&mut self, case: PgRef<'a, sys::CaseExpr>) -> Found {
        let (quals, base, level) = (self.quals, self.base_queries, self.queries.len());
        if self.may_raise(case.arg())? {
            return Ok(true);
        }
        for when in case.args().of::<sys::CaseWhen>() {
            if self.may_raise(when.expr())? {
                return Ok(true);
            }
            if let Some(test) = when.expr().filter(|_| case.arg().is_none()) {
                self.quals = match quals.filter(|_| level == base) {
                    Some(quals) => exprs::conjunction(&[quals, test])?,
                    None => Some(test),
                };
                self.base_queries = level;
            }
            let raises = self.may_raise(when.result())?;
            (self.quals, self.base_queries) = (quals, base);
            if raises {
                return Ok(true);
            }
        }
        self.may_raise(case.defresult())
    }
}

/// The planner state and the query of a subplan.
pub(crate) fn planned_as<'a>(root: Root<'a>, plan: Plan<'_>) -> Option<(Root<'a>, Query<'a>)> {
    subquery(root, plan.plan_id())
}
pub(super) fn subquery(root: Root<'_>, plan_id: i32) -> Option<(Root<'_>, Query<'_>)> {
    let at = usize::try_from(plan_id).ok()?.checked_sub(1)?;
    let subroot = root.glob()?.subroots().get(at)?.cast::<sys::PlannerInfo>()?;
    Some((subroot, subroot.parse()?))
}
pub(crate) fn init_plan_of<'a>(root: Root<'a>, param: PgRef<'_, sys::Param>) -> Option<Plan<'a>> {
    root.init_plans().of::<sys::SubPlan>().find(|plan| plan.set_param().iter().any(|id| id == param.paramid()))
}
/// Whether a subplan of `root` may run when the node that uses it starts.
fn runs_at_start(root: Root<'_>, plan: Plan<'_>) -> Found {
    let Some((subroot, query)) = planned_as(root, plan) else { return Ok(false) };
    let flags = RaiseFlags { unrun: true, ..RaiseFlags::default() };
    let mut walk = RaiseWalk { at_start: true, planned: Some(subroot), flags, ..RaiseWalk::default() };
    Ok(query.row_marks().is_empty()
        && !planner::is_volatile(Some(query.node()))?
        && !walk.raises(query.node())?
        && !OuterRefs { root: Some(subroot), depth: 0 }.in_query(query)?)
}
pub(super) fn init_plan_is_quiet(root: Root<'_>, plan: Plan<'_>) -> Found {
    if !plan.par_param().is_empty() || !plan.args().is_empty() || !runs_at_start(root, plan)? {
        return Ok(false);
    }
    match plan.sub_link_type() {
        SubLinkType::ARRAY_SUBLINK => Ok(!accumulates_arrays(SubLinkType::ARRAY_SUBLINK, plan.first_col_type())?),
        SubLinkType::EXPR_SUBLINK => {
            planned_as(root, plan).map_or(Ok(false), |(_, query)| query_one_row_at_most_impl(query.as_ptr().cast()))
        }
        _ => Ok(false),
    }
}
/// Whether the rows of a hashed subplan can be looked up without running it for each row.
pub(crate) fn hashed_plan_is_quiet(root: Root<'_>, plan: Plan<'_>) -> Found {
    let mut walk = RaiseWalk { inits: None, ..RaiseWalk::planned(root) };
    Ok(plan.sub_link_type() == SubLinkType::ANY_SUBLINK
        && plan.use_hash_table()
        && plan.testexpr().is_some()
        && plan.par_param().is_empty()
        && plan.args().is_empty()
        && plan.set_param().is_empty()
        && runs_at_start(root, plan)?
        && !walk.hashed_test_raises(plan.testexpr())?)
}
