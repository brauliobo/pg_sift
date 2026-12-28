//! Whether evaluating a tree may raise for some row (`agg_*_may_raise`): functions and operators,
//! sub-selects, sub-plans, CTEs, `CASE` guards and inlined SQL functions.

use crate::expr_plan::{PARAM_EXEC, TAG_SUBPLAN};
use crate::pg::{TAG_CASEEXPR, TAG_CONST, TAG_OPEXPR, TAG_SUBLINK};
use sift_host::SiftError;

use super::tree::{
    CteRef, OuterRefs, QueryWalk, TAG_AGGREF, TAG_PARAM, TAG_QUERY, TAG_RTE, TAG_VAR, TreeHost,
    any_of,
};

const TAG_WINDOW_FUNC: u64 = 13;
const TAG_ROW_COMPARE: u64 = 26;
const TAG_MINMAX: u64 = 27;
const TAG_INT_LIST: u64 = 35;
const TAG_OID_LIST: u64 = 36;
const TAG_XID_LIST: u64 = 37;

use sift_abi::pg::{ARRAY_SUBLINK, FIRST_NORMAL_OID};

const EXPR_SUBLINK: u32 = 4;
const MULTIEXPR_SUBLINK: u32 = 5;
const ROWCOMPARE_SUBLINK: u32 = 3;
const ANY_SUBLINK: u32 = 2;
const MAX_INLINE_DEPTH: usize = 8;

/// A function call as the walk judges it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Call {
    pub fid: u32,
    pub args: u64,
    pub result: u32,
    pub collation: u32,
    pub input_collation: u32,
    pub inlinable: bool,
    pub unfolded: bool,
}

/// What a call's arguments may be proven by: the clauses that run first and the query levels.
#[derive(Clone, Copy, Debug)]
pub struct CallScope<'a> {
    pub quals: u64,
    pub queries: &'a [u64],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkFlags {
    pub outer_ctes: bool,
    pub unrun: bool,
    pub unplanned: bool,
    pub virtual_top: bool,
    pub ignore_bc_trunc: bool,
    pub top_quals: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Volatility {
    #[default]
    Immutable,
    Stable,
    Volatile,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SubPlanInfo {
    pub plan_id: u32,
    pub kind: u32,
    pub first_col_type: u32,
    pub hashed: bool,
    pub testexpr: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SubLinkInfo {
    pub kind: u32,
    pub subselect: u64,
    pub testexpr: u64,
}

#[derive(Clone, Debug, Default)]
pub struct CaseParts {
    pub arg: u64,
    pub whens: Vec<(u64, u64)>,
    pub default: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct QueryParts {
    pub jointree: u64,
    pub set_operations: u64,
}

/// A range table entry of a planned query, as far as the plan reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlannedRte {
    Skipped,
    Scan(u64),
    Planned { security_quals: u64, subroot: u64 },
    Appended { security_quals: u64, rti: u32 },
    Unplanned { security_quals: u64, subquery: u64 },
    Dummy { security_quals: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendChild {
    Planned(u64),
    Scan(u64),
}

pub trait RaiseHost: TreeHost {
    fn rte_raises_itself(&self, rte: u64) -> Result<bool, SiftError>;
    fn node_raises_itself(&self, node: u64) -> Result<bool, SiftError>;
    fn check_stack(&self) -> Result<(), SiftError>;
    /// A statement kind, limit, permission, sort or derived equality of the query itself raises.
    fn query_refused(&self, query: u64, check_permissions: bool) -> Result<bool, SiftError>;
    fn query_parts(&self, query: u64) -> Result<QueryParts, SiftError>;
    /// The children of the query without its range table, CTEs, join tree and set operations.
    fn output_children(&self, query: u64) -> Result<Vec<u64>, SiftError>;
    fn inner_quals(&self, jointree: u64) -> Result<u64, SiftError>;
    fn one_row(&self, query: u64) -> Result<bool, SiftError>;
    fn and_clause(&self, left: u64, right: u64) -> Result<u64, SiftError>;

    fn subplan(&self, node: u64) -> Result<SubPlanInfo, SiftError>;
    fn subroot(&self, glob: u64, plan_id: u32) -> Result<u64, SiftError>;
    fn root_glob(&self, root: u64) -> Result<u64, SiftError>;
    fn sublink(&self, node: u64) -> Result<SubLinkInfo, SiftError>;
    fn first_column_type(&self, query: u64) -> Result<u32, SiftError>;
    fn accumulates_arrays(&self, kind: u32, column_type: u32) -> Result<bool, SiftError>;
    fn hashed_test_raises(&self, testexpr: u64, walk: &mut RaiseWalk) -> Result<bool, SiftError>;
    fn exec_param_raises(&self, inits: u64, param: u64) -> Result<bool, SiftError>;
    fn aggregate_raises(&self, aggref: u64) -> Result<bool, SiftError>;
    fn window_func_raises(&self, window_func: u64) -> Result<bool, SiftError>;
    fn case_parts(&self, node: u64) -> Result<CaseParts, SiftError>;
    fn row_compare_calls(&self, node: u64) -> Result<Vec<Call>, SiftError>;
    fn min_max_call(&self, node: u64) -> Result<Call, SiftError>;
    fn call_of(&self, node: u64) -> Result<Option<Call>, SiftError>;
    fn op_support_raises(&self, op: u64, walk: &mut RaiseWalk) -> Result<bool, SiftError>;
    /// An index holds the expression's value, so PostgreSQL reads it instead of computing it.
    fn indexed_expr(&self, node: u64, walk: &RaiseWalk) -> Result<bool, SiftError>;

    fn foldable(&self, fid: u32, result: u32) -> Result<bool, SiftError>;
    fn quiet_text_search(&self, call: &Call, queries: &[u64]) -> Result<bool, SiftError>;
    /// `None` for a function of no handled extension.
    fn extension_call_raises(
        &self,
        call: &Call,
        scope: CallScope<'_>,
        walk: &RaiseWalk,
    ) -> Result<Option<bool>, SiftError>;
    fn builds_variadic_json(&self, fid: u32) -> Result<bool, SiftError>;
    fn builtin_raises(
        &self,
        call: &Call,
        scope: CallScope<'_>,
        walk: &RaiseWalk,
    ) -> Result<bool, SiftError>;

    fn volatility(&self, fid: u32) -> Result<Volatility, SiftError>;
    fn polymorphic(&self, typid: u32) -> Result<bool, SiftError>;
    fn simple_sql_function(&self, fid: u32, args: u64) -> Result<bool, SiftError>;
    fn parallel_mode(&self) -> Result<bool, SiftError>;
    /// Runs [`RaiseWalk::inlined_body_raises`] in a subtransaction; an error there raises.
    fn inlined_in_subxact(&self, call: &Call, walk: &mut RaiseWalk) -> Result<bool, SiftError>;
    /// The folded body of the call, and the call itself when folding left it in place.
    fn inline_call(&self, call: &Call) -> Result<(u64, Option<u64>), SiftError>;
    /// The rewritten queries of a SQL function body; empty when it cannot be judged.
    fn sql_body(&self, call_expr: u64) -> Result<Vec<u64>, SiftError>;
    fn sql_body_returns(&self, last_query: u64, call_expr: u64) -> Result<bool, SiftError>;

    /// `None` when the planner holds no relation array for the root.
    fn planned_rtes(&self, root: u64) -> Result<Option<Vec<PlannedRte>>, SiftError>;
    fn append_children(&self, root: u64, rti: u32) -> Result<Vec<AppendChild>, SiftError>;
    fn rtable_children(&self, query: u64) -> Result<Vec<u64>, SiftError>;
    fn rte_children(&self, rte: u64) -> Result<Vec<u64>, SiftError>;
    fn find_cte(&self, owner: u64, rte: u64) -> Result<u64, SiftError>;
}

#[derive(Clone, Debug, Default)]
pub struct RaiseWalk {
    /// The root whose init plans run at node start: any executor parameter raises.
    pub root: u64,
    pub inits: u64,
    pub planned: u64,
    pub glob: u64,
    pub quals: u64,
    pub base_queries: usize,
    pub queries: Vec<u64>,
    pub quiet_ctes: Vec<u64>,
    pub active: Vec<u32>,
    pub in_body: u32,
    pub flags: WalkFlags,
}

fn row_sublink(kind: u32) -> bool {
    matches!(kind, EXPR_SUBLINK | ROWCOMPARE_SUBLINK | MULTIEXPR_SUBLINK)
}

impl RaiseWalk {
    /// Every query of a planned root, the way a dimension reads it.
    pub(crate) fn planned_query(root: u64, glob: u64) -> Self {
        RaiseWalk {
            inits: root,
            glob,
            planned: root,
            base_queries: 1,
            flags: WalkFlags {
                unrun: true,
                top_quals: true,
                ..WalkFlags::default()
            },
            ..RaiseWalk::default()
        }
    }

    pub fn raises(&mut self, host: &impl RaiseHost, node: u64) -> Result<bool, SiftError> {
        if node == 0 {
            return Ok(false);
        }
        let tag = host.tag(node)?;
        match tag {
            // Leaves (Var, Const, RangeTblRef, Int/Oid/Xid lists) never raise and have no children.
            TAG_VAR | TAG_CONST | 15 | TAG_INT_LIST | TAG_OID_LIST | TAG_XID_LIST => {
                return Ok(false);
            }
            // Pure structural expression nodes never raise themselves and have no function call.
            6 | 7 | 8 | 11 | 16 | 18 | 19 | 20 | 23 | 24 | 38 | 42 | 59 | 92 => {
                return host.any_child(node, |child| self.raises(host, child));
            }
            TAG_RTE => {
                return Ok(host.rte_raises_itself(node)?
                    || match host.cte_ref(node)? {
                        Some(cte) => self.cte_raises(host, node, cte)?,
                        None => false,
                    });
            }
            _ => {}
        }
        if host.node_raises_itself(node)? {
            return Ok(true);
        }
        let done = match tag {
            TAG_QUERY => return self.query_raises(host, node),
            TAG_SUBPLAN => return self.subplan_raises(host, node),
            TAG_PARAM => {
                host.param_kind(node)? == PARAM_EXEC
                    && (self.root != 0
                        || (self.inits != 0 && host.exec_param_raises(self.inits, node)?))
            }
            TAG_AGGREF => host.aggregate_raises(node)?,
            TAG_WINDOW_FUNC => host.window_func_raises(node)?,
            TAG_SUBLINK => self.sublink_raises(host, node)?,
            TAG_CASEEXPR => return self.case_raises(host, node),
            TAG_ROW_COMPARE => {
                let mut bad = false;
                for call in host.row_compare_calls(node)? {
                    bad = bad || self.support_raises(host, call)?;
                }
                bad
            }
            TAG_MINMAX => self.support_raises(host, host.min_max_call(node)?)?,
            _ => false,
        };
        if done {
            return Ok(true);
        }
        let mut raises = if matches!(tag, TAG_OPEXPR | 5 | 9 | 28 | 29) {
            match host.call_of(node)? {
                Some(call) if call.fid != 0 => self.call_raises(host, &call)?,
                _ => false,
            }
        } else {
            false
        };
        raises = raises || (tag == TAG_OPEXPR && host.op_support_raises(node, self)?);
        if raises {
            return Ok(!host.indexed_expr(node, self)?);
        }
        host.any_child(node, |child| self.raises(host, child))
    }

    fn any_raises(&mut self, host: &impl RaiseHost, nodes: Vec<u64>) -> Result<bool, SiftError> {
        any_of(nodes, |node| self.raises(host, node))
    }

    /// A support function PostgreSQL calls by fmgr, never inlined or folded.
    pub fn support_raises(&mut self, host: &impl RaiseHost, call: Call) -> Result<bool, SiftError> {
        if call.fid == 0 {
            return Ok(true);
        }
        self.call_raises(
            host,
            &Call {
                collation: 0,
                inlinable: false,
                unfolded: true,
                ..call
            },
        )
    }

    fn call_raises(&mut self, host: &impl RaiseHost, call: &Call) -> Result<bool, SiftError> {
        let level = self.queries.len();
        let quals = if self.active.is_empty() && level == self.base_queries {
            self.quals
        } else {
            0
        };
        let queries = if self.flags.virtual_top && level == 1 {
            Vec::new()
        } else {
            self.queries.clone()
        };
        let scope = CallScope {
            quals,
            queries: &queries,
        };
        if call.fid >= FIRST_NORMAL_OID {
            if self.folds_to_const(host, call)? || host.quiet_text_search(call, &queries)? {
                return Ok(false);
            }
            return match host.extension_call_raises(call, scope, self)? {
                Some(raises) => Ok(raises),
                None => self.user_call_raises(host, call),
            };
        }
        if !call.inlinable && host.builds_variadic_json(call.fid)? {
            return Ok(true);
        }
        host.builtin_raises(call, scope, self)
    }

    fn folds_to_const(&self, host: &impl RaiseHost, call: &Call) -> Result<bool, SiftError> {
        if call.unfolded
            || self.in_body != 0
            || self.flags.unplanned
            || !host.foldable(call.fid, call.result)?
        {
            return Ok(false);
        }
        if call.args == 0 {
            return Ok(true);
        }
        Ok(!host.any_child(call.args, |arg| Ok(host.tag(arg)? != TAG_CONST))?)
    }

    fn user_call_raises(&mut self, host: &impl RaiseHost, call: &Call) -> Result<bool, SiftError> {
        if !call.inlinable
            || (self.flags.unrun && host.volatility(call.fid)? == Volatility::Volatile)
            || (call.args == 0 && host.volatility(call.fid)? == Volatility::Immutable)
            || host.polymorphic(call.result)?
            || self.active.len() == MAX_INLINE_DEPTH
            || self.active.contains(&call.fid)
            || !host.simple_sql_function(call.fid, call.args)?
        {
            return Ok(true);
        }
        host.check_stack()?;
        self.active.push(call.fid);
        let raises = if self.active.len() > 1 {
            self.inlined_body_raises(host, call)
        } else if host.parallel_mode()? {
            Ok(true)
        } else {
            host.inlined_in_subxact(call, self)
        };
        self.active.pop();
        raises
    }

    pub fn inlined_body_raises(
        &mut self,
        host: &impl RaiseHost,
        call: &Call,
    ) -> Result<bool, SiftError> {
        let (body, kept) = host.inline_call(call)?;
        let Some(call_expr) = kept else {
            return self.raises(host, body);
        };
        let queries = host.sql_body(call_expr)?;
        let Some(&last) = queries.last() else {
            return Ok(true);
        };
        self.in_body += 1;
        let mut raises = false;
        for query in queries {
            raises |= self.raises(host, query)?;
        }
        self.in_body -= 1;
        Ok(raises || !host.sql_body_returns(last, call_expr)?)
    }

    fn query_raises(&mut self, host: &impl RaiseHost, query: u64) -> Result<bool, SiftError> {
        host.check_stack()?;
        if host.query_refused(query, !self.active.is_empty())? {
            return Ok(true);
        }
        self.queries.push(query);
        let top =
            self.flags.top_quals && self.planned != 0 && query == host.root_parse(self.planned)?;
        let raises = if top {
            self.top_query_raises(host, query)
        } else {
            let children = host.query_children(query, QueryWalk::RtesBefore)?;
            self.any_raises(host, children)
        };
        self.queries.pop();
        raises
    }

    /// The planned query: its WHERE guards only what is computed after it.
    fn top_query_raises(&mut self, host: &impl RaiseHost, query: u64) -> Result<bool, SiftError> {
        let (quals, base) = (self.quals, self.base_queries);
        (self.quals, self.base_queries) = (0, self.queries.len());
        let parts = host.query_parts(query)?;
        let mut raises = self.planned_rtable_raises(host, self.planned)?
            || self.raises(host, parts.jointree)?
            || self.raises(host, parts.set_operations)?;
        for cte in host.cte_queries(query)? {
            raises = raises || self.raises(host, cte)?;
        }
        self.quals = if !raises && parts.jointree != 0 {
            host.inner_quals(parts.jointree)?
        } else {
            0
        };
        raises = raises || {
            let outputs = host.output_children(query)?;
            self.any_raises(host, outputs)?
        };
        (self.quals, self.base_queries) = (quals, base);
        Ok(raises)
    }

    fn planned_rte_raises(&mut self, host: &impl RaiseHost, rte: u64) -> Result<bool, SiftError> {
        Ok(self.raises(host, rte)? || {
            let children = host.rte_children(rte)?;
            self.any_raises(host, children)?
        })
    }

    fn planned_rtable_raises(
        &mut self,
        host: &impl RaiseHost,
        root: u64,
    ) -> Result<bool, SiftError> {
        let Some(rtes) = host.planned_rtes(root)? else {
            let children = host.rtable_children(host.root_parse(root)?)?;
            return self.any_raises(host, children);
        };
        let mut raises = false;
        for rte in rtes {
            raises |= match rte {
                PlannedRte::Skipped => false,
                PlannedRte::Scan(rte) => self.planned_rte_raises(host, rte)?,
                PlannedRte::Planned {
                    security_quals,
                    subroot,
                } => {
                    if self.raises(host, security_quals)? {
                        return Ok(true);
                    }
                    self.subroot_raises(host, subroot)?
                }
                PlannedRte::Appended {
                    security_quals,
                    rti,
                } => {
                    if self.raises(host, security_quals)?
                        || self.appended_raises(host, root, rti)?
                    {
                        return Ok(true);
                    }
                    false
                }
                PlannedRte::Unplanned {
                    security_quals,
                    subquery,
                } => {
                    if self.raises(host, security_quals)? {
                        return Ok(true);
                    }
                    self.raises(host, subquery)?
                }
                PlannedRte::Dummy { security_quals } => {
                    if self.raises(host, security_quals)? {
                        return Ok(true);
                    }
                    false
                }
            };
            if raises {
                break;
            }
        }
        Ok(raises)
    }

    fn appended_raises(
        &mut self,
        host: &impl RaiseHost,
        root: u64,
        rti: u32,
    ) -> Result<bool, SiftError> {
        for child in host.append_children(root, rti)? {
            let raises = match child {
                AppendChild::Planned(subroot) => self.subroot_raises(host, subroot)?,
                AppendChild::Scan(rte) => self.planned_rte_raises(host, rte)?,
            };
            if raises {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn subroot_raises(&mut self, host: &impl RaiseHost, subroot: u64) -> Result<bool, SiftError> {
        let glob = host.root_glob(subroot)?;
        let parse = host.root_parse(subroot)?;
        RaiseWalk::planned_query(subroot, glob).raises(host, parse)
    }

    fn cte_raises(
        &mut self,
        host: &impl RaiseHost,
        rte: u64,
        cte: CteRef,
    ) -> Result<bool, SiftError> {
        if cte.self_reference {
            return Ok(false);
        }
        let level = self.queries.len() as i64 - 1 - i64::from(cte.levels_up);
        let mut root = self.planned;
        for _ in level..0 {
            if root == 0 {
                break;
            }
            root = host.parent_root(root)?;
        }
        if level < 0 && root == 0 {
            return Ok(!self.flags.outer_ctes);
        }
        let owner = match usize::try_from(level) {
            Ok(level) => self.queries[level],
            Err(_) => host.root_parse(root)?,
        };
        let body = host.find_cte(owner, rte)?;
        if self.quiet_ctes.contains(&body) {
            return Ok(false);
        }
        let planned = self.planned;
        let outer = match usize::try_from(level) {
            Ok(level) => {
                let outer = self.queries.clone();
                self.queries.truncate(level + 1);
                outer
            }
            Err(_) => {
                self.planned = root;
                std::mem::replace(&mut self.queries, vec![owner])
            }
        };
        let raises = self.raises(host, body);
        (self.queries, self.planned) = (outer, planned);
        if matches!(raises, Ok(false)) {
            self.quiet_ctes.push(body);
        }
        raises
    }

    fn subplan_raises(&mut self, host: &impl RaiseHost, node: u64) -> Result<bool, SiftError> {
        let plan = host.subplan(node)?;
        let sub = if self.glob != 0 {
            host.subroot(self.glob, plan.plan_id)?
        } else {
            0
        };
        let mut inner = self.clone();
        let mut raises = sub == 0
            || (row_sublink(plan.kind) && !host.one_row(host.root_parse(sub)?)?)
            || host.accumulates_arrays(plan.kind, plan.first_col_type)?
            || (plan.hashed && host.hashed_test_raises(plan.testexpr, self)?);
        (inner.inits, inner.planned) = (sub, sub);
        inner.queries.clear();
        (inner.base_queries, inner.quals) = (0, 0);
        inner.flags.virtual_top = false;
        inner.flags.unrun = true;
        raises = raises || inner.raises(host, host.root_parse(sub)?)?;
        self.quiet_ctes = inner.quiet_ctes;
        Ok(raises || host.any_child(node, |child| self.raises(host, child))?)
    }

    fn sublink_raises(&mut self, host: &impl RaiseHost, node: u64) -> Result<bool, SiftError> {
        let link = host.sublink(node)?;
        Ok((row_sublink(link.kind) && !host.one_row(link.subselect)?)
            || (link.kind == ARRAY_SUBLINK
                && host
                    .accumulates_arrays(ARRAY_SUBLINK, host.first_column_type(link.subselect)?)?)
            || (link.kind == ANY_SUBLINK && host.hashed_test_raises(link.testexpr, self)?))
    }

    /// A branch of a `CASE` without test expression runs only where its condition holds.
    fn case_raises(&mut self, host: &impl RaiseHost, node: u64) -> Result<bool, SiftError> {
        let case = host.case_parts(node)?;
        let (quals, base, level) = (self.quals, self.base_queries, self.queries.len());
        if self.raises(host, case.arg)? {
            return Ok(true);
        }
        for (when, result) in case.whens {
            if self.raises(host, when)? {
                return Ok(true);
            }
            if case.arg == 0 && when != 0 {
                self.quals = if quals != 0 && level == base {
                    host.and_clause(quals, when)?
                } else {
                    when
                };
                self.base_queries = level;
            }
            let raises = self.raises(host, result)?;
            (self.quals, self.base_queries) = (quals, base);
            if raises {
                return Ok(true);
            }
        }
        self.raises(host, case.default)
    }

    /// An initplan or lookup sub-plan of `root` that may run when the node starts.
    pub fn runs_quietly_at_start(
        host: &impl RaiseHost,
        root: u64,
        sub: u64,
        glob: u64,
    ) -> Result<bool, SiftError> {
        let query = host.root_parse(sub)?;
        let mut walk = RaiseWalk {
            root,
            glob,
            planned: sub,
            flags: WalkFlags {
                unrun: true,
                ..WalkFlags::default()
            },
            ..RaiseWalk::default()
        };
        Ok(!walk.raises(host, query)?
            && !OuterRefs {
                root: sub,
                depth: 0,
            }
            .in_query(host, query)?)
    }
}
