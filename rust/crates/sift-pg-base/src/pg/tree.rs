//! Walks over borrowed expressions and queries.

use super::borrow::{PgListRef, PgRef};
use super::guard;
use core::ffi::{c_int, c_void};
use sift_host::SiftError;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self as sys, CmdType, NodeTag, RTEKind};

type Found = Result<bool, SiftError>;
type Expr<'a> = PgRef<'a, Node>;
type Query<'a> = PgRef<'a, sys::Query>;
type Entry<'a> = PgRef<'a, sys::RangeTblEntry>;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;

/// The parts of a query that a walk visits besides its own expressions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueryWalk {
    /// Subqueries and CTEs.
    All,
    /// Also the range table entries, each before its parts.
    EntriesFirst,
    Expressions,
}

#[inline]
fn any_item<'a>(list: PgListRef<'a, Node>, found: &mut impl FnMut(Expr<'a>) -> Found) -> Found {
    for item in list.iter().flatten() {
        if found(item)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `found` holds for a direct part of `node`; the items of a list count as parts of its owner.
#[inline]
pub fn any_child<'a>(node: Expr<'a>, mut found: impl FnMut(Expr<'a>) -> Found) -> Found {
    macro_rules! part {
        (list $list:expr) => {
            any_item($list, &mut found)?
        };
        (node $node:expr) => {
            $node.map_or(Ok(false), &mut found)?
        };
    }
    macro_rules! typed {
        ($($tag:ident $ty:ident [$($kind:ident $field:ident),+])+) => {
            match node.tag() {
                $(NodeTag::$tag => {
                    if let Some(node) = node.cast::<sys::$ty>() {
                        return Ok($(part!($kind node.$field()))||+);
                    }
                })+
                _ => {}
            }
        };
    }
    match node.tag() {
        NodeTag::T_Var
        | NodeTag::T_Const
        | NodeTag::T_Param
        | NodeTag::T_RangeTblRef
        | NodeTag::T_CaseTestExpr
        | NodeTag::T_SQLValueFunction
        | NodeTag::T_NextValueExpr
        | NodeTag::T_SortGroupClause
        | NodeTag::T_Query
        | NodeTag::T_IntList
        | NodeTag::T_OidList
        | NodeTag::T_Integer
        | NodeTag::T_Float
        | NodeTag::T_Boolean
        | NodeTag::T_String
        | NodeTag::T_BitString => return Ok(false),
        NodeTag::T_List => {
            if let Some(items) = node.list() {
                return any_item(items, &mut found);
            }
        }
        NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr => {
            if let Some((_, call)) = node.operator() {
                return any_item(call.args(), &mut found);
            }
        }
        _ => {}
    }
    typed! {
        T_FuncExpr FuncExpr [list args] T_BoolExpr BoolExpr [list args] T_TargetEntry TargetEntry [node expr]
        T_RelabelType RelabelType [node arg] T_NullTest NullTest [node arg] T_BooleanTest BooleanTest [node arg]
        T_FromExpr FromExpr [list fromlist, node quals] T_JoinExpr JoinExpr [node larg, node rarg, node quals]
        T_SetOperationStmt SetOperationStmt [node larg, node rarg] T_ScalarArrayOpExpr ScalarArrayOpExpr [list args]
        T_CoalesceExpr CoalesceExpr [list args] T_MinMaxExpr MinMaxExpr [list args]
        T_RowCompareExpr RowCompareExpr [list largs, list rargs] T_ArrayExpr ArrayExpr [list elements]
        T_RowExpr RowExpr [list args] T_GroupingFunc GroupingFunc [list args]
        T_PlaceHolderVar PlaceHolderVar [node phexpr] T_CoerceViaIO CoerceViaIO [node arg]
        T_CoerceToDomain CoerceToDomain [node arg] T_CollateExpr CollateExpr [node arg]
        T_FieldSelect FieldSelect [node arg]
        T_SubscriptingRef SubscriptingRef [list refupperindexpr, list reflowerindexpr, node refexpr, node refassgnexpr]
        T_CaseExpr CaseExpr [node arg, list args, node defresult] T_CaseWhen CaseWhen [node expr, node result]
        T_Aggref Aggref [list aggdirectargs, list args, node aggfilter]
        T_WindowFunc WindowFunc [list args, node aggfilter]
        T_WindowClause WindowClause [node start_offset, node end_offset]
        T_SubLink SubLink [node testexpr, node subselect] T_SubPlan SubPlan [node testexpr, list args]
        T_AlternativeSubPlan AlternativeSubPlan [list subplans] T_RestrictInfo RestrictInfo [node clause]
        T_CommonTableExpr CommonTableExpr [node ctequery] T_RangeTblFunction RangeTblFunction [node funcexpr]
    }
    // SAFETY: the callback gets the vector of `walked`, and the node is live.
    let parts =
        walked(|parts| unsafe { sys::expression_tree_walker_impl(node.as_ptr().cast(), Some(add_part), parts) })?;
    any_part(parts, found)
}

/// Direct children as PostgreSQL's `expression_tree_walker` visits them (preserving list wrappers
/// for `CaseExpr`, `FromExpr`, `Aggref`, and `WindowFunc` so callers never receive bare `CaseWhen`).
pub fn expression_children<'a>(node: Expr<'a>) -> Result<Vec<Expr<'a>>, SiftError> {
    let mut items = Vec::new();
    let tag = node.tag();
    if matches!(tag, NodeTag::T_CaseExpr | NodeTag::T_FromExpr | NodeTag::T_Aggref | NodeTag::T_WindowFunc) {
        // SAFETY: tag verified above; child pointers live inside the borrowed `node`.
        unsafe {
            let mut push = |ptr: *mut sys::Node| {
                if let Some(child) = Expr::from_raw(ptr.cast()) {
                    items.push(child);
                }
            };
            match tag {
                NodeTag::T_CaseExpr => {
                    let c = &*node.as_ptr().cast::<sys::CaseExpr>();
                    push(c.arg.cast());
                    push(c.args.cast());
                    push(c.defresult.cast());
                }
                NodeTag::T_FromExpr => {
                    let f = &*node.as_ptr().cast::<sys::FromExpr>();
                    push(f.fromlist.cast());
                    push(f.quals);
                }
                NodeTag::T_Aggref => {
                    let a = &*node.as_ptr().cast::<sys::Aggref>();
                    push(a.aggdirectargs.cast());
                    push(a.args.cast());
                    push(a.aggorder.cast());
                    push(a.aggdistinct.cast());
                    push(a.aggfilter.cast());
                }
                NodeTag::T_WindowFunc => {
                    let w = &*node.as_ptr().cast::<sys::WindowFunc>();
                    push(w.args.cast());
                    push(w.aggfilter.cast());
                    push(w.runCondition.cast());
                }
                _ => {}
            }
        }
        return Ok(items);
    }
    any_child(node, |child| {
        items.push(child);
        Ok(false)
    })?;
    Ok(items)
}

fn any_part<'a>(parts: Vec<Expr<'a>>, mut found: impl FnMut(Expr<'a>) -> Found) -> Found {
    for part in parts {
        if found(part)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The nodes that a walker of PostgreSQL passes to [`add_part`].
fn walked<'a>(walk: impl Fn(*mut c_void) -> bool) -> Result<Vec<Expr<'a>>, SiftError> {
    let mut parts = Vec::<Expr<'a>>::new();
    let (found, walk) = ((&raw mut parts).cast(), &walk);
    guard(|| walk(found))?;
    Ok(parts)
}

/// # Safety
/// `parts` is the vector of [`walked`].
unsafe extern "C-unwind" fn add_part(node: *mut sys::Node, parts: *mut c_void) -> bool {
    // SAFETY: the walker passes null or a complete part of a borrowed node.
    unsafe {
        if let Some(part) = Expr::from_raw(node.cast()) {
            (*parts.cast::<Vec<Expr<'_>>>()).push(part);
        }
    }
    false
}

/// As [`any_child`] for the parts of a query, which has none there.
pub fn any_query_child<'a>(query: Query<'a>, walk: QueryWalk, mut found: impl FnMut(Expr<'a>) -> Found) -> Found {
    if query.command_type() != CmdType::CMD_SELECT {
        let flags = match walk {
            QueryWalk::All => 0,
            QueryWalk::EntriesFirst => sys::QTW_EXAMINE_RTES_BEFORE,
            QueryWalk::Expressions => {
                sys::QTW_IGNORE_RT_SUBQUERIES | sys::QTW_IGNORE_CTE_SUBQUERIES | sys::QTW_IGNORE_JOINALIASES
            }
        };
        // SAFETY: the callback gets the vector of `walked`, and the query is live.
        let parts = walked(|parts| unsafe {
            sys::query_tree_walker_impl(query.as_ptr(), Some(add_part), parts, flags as c_int)
        })?;
        return any_part(parts, found);
    }
    if any_output_child(query, &mut found)?
        || query.jointree().map_or(Ok(false), |tree| found(tree.node()))?
        || query.set_operations().map_or(Ok(false), &mut found)?
        || (walk != QueryWalk::Expressions && any_item(query.cte_list(), &mut found)?)
    {
        return Ok(true);
    }
    for entry in query.rtable().of::<sys::RangeTblEntry>() {
        if (walk == QueryWalk::EntriesFirst && found(entry.node())?)
            || any_entry_child(entry, walk != QueryWalk::Expressions, &mut found)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// As [`any_query_child`] for the parts of a SELECT that are computed after its joins and set operations.
#[inline]
pub fn any_output_child<'a>(query: Query<'a>, mut found: impl FnMut(Expr<'a>) -> Found) -> Found {
    Ok(any_item(query.target_list(), &mut found)?
        || any_item(query.window_clause(), &mut found)?
        || query.having_qual().map_or(Ok(false), &mut found)?
        || query.limit_offset().map_or(Ok(false), &mut found)?
        || query.limit_count().map_or(Ok(false), &mut found)?)
}

/// As [`any_child`] for the parts of a range table entry.
pub fn any_entry_child<'a>(entry: Entry<'a>, subqueries: bool, mut found: impl FnMut(Expr<'a>) -> Found) -> Found {
    let part = match entry.rtekind() {
        RTEKind::RTE_RELATION => entry.tablesample().map(PgRef::node),
        RTEKind::RTE_SUBQUERY => entry.subquery().filter(|_| subqueries).map(PgRef::node),
        RTEKind::RTE_JOIN => entry.joinaliasvars().node(),
        RTEKind::RTE_FUNCTION => entry.functions().node(),
        RTEKind::RTE_TABLEFUNC => entry.tablefunc().map(PgRef::node),
        RTEKind::RTE_VALUES => entry.values_lists().node(),
        RTEKind::RTE_CTE | RTEKind::RTE_RESULT => None,
        _ => {
            // SAFETY: the callback gets the vector of `walked`, and the entry is live.
            let parts = walked(|parts| unsafe {
                sys::range_table_entry_walker_impl(entry.as_ptr(), Some(add_part), parts, 0)
            })?;
            return any_part(parts, found);
        }
    };
    Ok(part.map_or(Ok(false), &mut found)? || any_item(entry.security_quals(), &mut found)?)
}

/// The first answer `look` gives for `node` or a node below it; `nested` walks also go into queries.
#[inline]
pub fn finds<'a>(
    node: Option<Expr<'a>>,
    nested: bool,
    look: &mut impl FnMut(Expr<'a>) -> Result<Option<bool>, SiftError>,
) -> Found {
    let Some(node) = node else { return Ok(false) };
    if let Some(answer) = look(node)? {
        return Ok(answer);
    }
    match node.cast().filter(|_| nested) {
        Some(query) => any_query_child(query, QueryWalk::All, |child| finds(Some(child), nested, look)),
        None => any_child(node, |child| finds(Some(child), nested, look)),
    }
}

/// How many query levels above its own a node reads; `None` for a node without a level.
fn levels_up(node: Expr<'_>) -> Option<u32> {
    match node.tag() {
        NodeTag::T_Var => node.cast::<sys::Var>().map(PgRef::<sys::Var>::varlevelsup),
        NodeTag::T_Aggref => node.cast::<sys::Aggref>().map(PgRef::<sys::Aggref>::agglevelsup),
        NodeTag::T_GroupingFunc => node.cast::<sys::GroupingFunc>().map(PgRef::<sys::GroupingFunc>::agglevelsup),
        NodeTag::T_PlaceHolderVar => node.cast::<sys::PlaceHolderVar>().map(PgRef::<sys::PlaceHolderVar>::phlevelsup),
        _ => None,
    }
}

/// Looks for a reference to something outside of `depth` query levels.
#[derive(Clone, Copy, Debug)]
pub struct OuterRefs<'a> {
    pub root: Option<Root<'a>>,
    pub depth: u32,
}

impl<'a> OuterRefs<'a> {
    pub fn in_node(self, node: Expr<'a>) -> Found {
        if levels_up(node).is_some_and(|levels| levels > self.depth) {
            return Ok(true);
        }
        match node.tag() {
            NodeTag::T_RangeTblEntry => node.cast().map_or(Ok(false), |entry| self.in_cte_read(entry)),
            NodeTag::T_Query => {
                let below = Self { depth: self.depth + 1, ..self };
                node.cast().map_or(Ok(false), |query| below.in_query(query))
            }
            _ => any_child(node, |child| self.in_node(child)),
        }
    }

    pub fn in_query(self, query: Query<'a>) -> Found {
        any_query_child(query, QueryWalk::EntriesFirst, |child| self.in_node(child))
    }

    /// A CTE of the top level gives every reader the same rows; one of a level between may read further out.
    fn in_cte_read(self, entry: Entry<'a>) -> Found {
        if entry.rtekind() != RTEKind::RTE_CTE || entry.ctelevelsup() <= self.depth {
            return Ok(false);
        }
        let mut owner = self.root;
        for _ in self.depth..entry.ctelevelsup() {
            owner = owner.and_then(PgRef::<sys::PlannerInfo>::parent_root);
        }
        let Some(owner) = owner else { return Ok(true) };
        match owner.parse().filter(|_| owner.parent_root().is_some()) {
            Some(query) => Self { root: Some(owner), depth: 0 }.in_query(query),
            None => Ok(false),
        }
    }
}

/// Whether `secured` holds for a range table entry of the query, its subqueries, CTEs or sublinks, or it has a policy.
pub fn reads_secured<'a>(query: Query<'a>, secured: &mut impl FnMut(Query<'a>, Entry<'a>) -> Found) -> Found {
    if query.has_row_security() {
        return Ok(true);
    }
    for entry in query.rtable().iter() {
        let Some(entry) = entry.and_then(PgRef::cast::<sys::RangeTblEntry>) else { return Ok(true) };
        let subquery = entry.subquery().filter(|_| entry.rtekind() == RTEKind::RTE_SUBQUERY);
        if secured(query, entry)? || subquery.map_or(Ok(false), |query| reads_secured(query, secured))? {
            return Ok(true);
        }
    }
    for cte in query.cte_list().of::<sys::CommonTableExpr>() {
        if cte.ctequery().and_then(PgRef::cast).map_or(Ok(false), |query| reads_secured(query, secured))? {
            return Ok(true);
        }
    }
    let mut sublinks = |child| {
        finds(Some(child), false, &mut |node: Expr<'a>| {
            node.cast().map(|query| reads_secured(query, secured)).transpose()
        })
    };
    Ok(query.has_sub_links() && any_query_child(query, QueryWalk::Expressions, &mut sublinks)?)
}

struct ChildBuf<'a> {
    out: &'a mut [u64],
    n: usize,
}

impl ChildBuf<'_> {
    #[inline]
    fn push(&mut self, ptr: *const Node) {
        if !ptr.is_null() {
            if self.n < self.out.len() {
                self.out[self.n] = ptr.addr() as u64;
            }
            self.n += 1;
        }
    }
}

unsafe extern "C-unwind" fn collect_child_walker(n: *mut Node, ctx: VoidPtr) -> bool {
    if !n.is_null() {
        // SAFETY: `ctx` points to our live `ChildBuf`.
        unsafe { (&mut *ctx.cast::<ChildBuf<'_>>()).push(n) };
    }
    false
}

fn is_const_array(n: PgRef<'_, Node>) -> bool {
    let Some(arr) = n.cast::<sys::ArrayExpr>() else { return false };
    !arr.multidims() && arr.elements().iter().flatten().all(|elem| elem.tag() == NodeTag::T_Const)
}

fn collect_rte_fields(rte: PgRef<'_, sys::RangeTblEntry>, flags: c_int, b: &mut ChildBuf<'_>) -> bool {
    if flags & sys::QTW_EXAMINE_RTES_BEFORE != 0 {
        b.push(rte.as_ptr().cast());
    }
    match rte.rtekind() {
        RTEKind::RTE_RELATION => b.push(rte.tablesample().map_or(core::ptr::null(), |n| n.as_ptr().cast())),
        RTEKind::RTE_SUBQUERY => {
            if flags & sys::QTW_IGNORE_RT_SUBQUERIES == 0 {
                b.push(rte.subquery().map_or(core::ptr::null(), |n| n.as_ptr().cast()));
            }
        }
        RTEKind::RTE_JOIN => {
            if flags & sys::QTW_IGNORE_JOINALIASES == 0 {
                b.push(rte.joinaliasvars().as_ptr().cast());
            }
        }
        RTEKind::RTE_FUNCTION => b.push(rte.functions().as_ptr().cast()),
        RTEKind::RTE_TABLEFUNC => b.push(rte.tablefunc().map_or(core::ptr::null(), |n| n.as_ptr().cast())),
        RTEKind::RTE_VALUES => b.push(rte.values_lists().as_ptr().cast()),
        RTEKind::RTE_CTE | RTEKind::RTE_RESULT => {}
        k if k.0 == 7 => {} // RTE_NAMEDTUPLESTORE
        _ => return false,
    }
    b.push(rte.security_quals().as_ptr().cast());
    if flags & sys::QTW_EXAMINE_RTES_AFTER != 0 {
        b.push(rte.as_ptr().cast());
    }
    true
}

fn collect_query_fields(q: PgRef<'_, sys::Query>, flags: c_int, b: &mut ChildBuf<'_>) -> bool {
    if q.command_type() != CmdType::CMD_SELECT {
        return false;
    }
    #[cfg(not(feature = "pg17"))]
    if q.has_group_rte() && flags & sys::QTW_IGNORE_GROUPEXPRS == 0 {
        return false;
    }
    b.push(q.target_list().as_ptr().cast());
    b.push(q.jointree().map_or(core::ptr::null(), |n| n.as_ptr().cast()));
    b.push(q.set_operations().map_or(core::ptr::null(), |n| n.as_ptr().cast()));
    b.push(q.having_qual().map_or(core::ptr::null(), |n| n.as_ptr().cast()));
    b.push(q.limit_offset().map_or(core::ptr::null(), |n| n.as_ptr().cast()));
    b.push(q.limit_count().map_or(core::ptr::null(), |n| n.as_ptr().cast()));
    b.push(q.window_clause().as_ptr().cast());
    if flags & sys::QTW_EXAMINE_SORTGROUP != 0 {
        b.push(q.distinct_clause().as_ptr().cast());
        b.push(q.group_clause().as_ptr().cast());
        b.push(q.sort_clause().as_ptr().cast());
    }
    if flags & sys::QTW_IGNORE_CTE_SUBQUERIES == 0 {
        b.push(q.cte_list().as_ptr().cast());
    }
    if flags & sys::QTW_IGNORE_RANGE_TABLE == 0 {
        for rte in q.rtable().of::<sys::RangeTblEntry>() {
            if !collect_rte_fields(rte, flags, b) {
                return false;
            }
        }
    }
    true
}

/// Collects direct child pointers of a PG AST node (`kind`: 0=expr, 1=query, 2=rte, 3=rtable) into `buf`.
pub fn pg_children_into(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
    buf: &mut [u64],
) -> Result<usize, SiftError> {
    let n: *mut Node = core::ptr::with_exposed_provenance_mut(node as usize);
    // SAFETY: `n` is null or a live PG AST node matching `kind`.
    unsafe {
        let Some(node_ref) = PgRef::<Node>::from_raw(n) else {
            return Ok(0);
        };
        let mut b = ChildBuf { out: buf, n: 0 };
        let tag = node_ref.tag();
        if (kind == 0 && matches!(tag, NodeTag::T_Var | NodeTag::T_Const | NodeTag::T_Param))
            || (skip_const_list && is_const_array(node_ref))
        {
            return Ok(0);
        }
        let fast_ok = if sys::InterruptPending == 0 {
            match kind {
                1 => node_ref.cast::<sys::Query>().is_some_and(|q| collect_query_fields(q, flags, &mut b)),
                2 => node_ref.cast::<sys::RangeTblEntry>().is_some_and(|r| collect_rte_fields(r, flags, &mut b)),
                3 => PgListRef::<sys::RangeTblEntry>::from_raw(n.cast())
                    .iter()
                    .flatten()
                    .all(|rte| collect_rte_fields(rte, flags, &mut b)),
                _ => false,
            }
        } else {
            false
        };
        if fast_ok {
            return Ok(b.n);
        }
        b.n = 0;
        super::check_interrupts()?;
        let ctx = (&raw mut b).cast::<c_void>();
        super::pg_try_call(|| {
            sys::check_stack_depth();
            match kind {
                0 => {
                    let _ = sys::expression_tree_walker_impl(n, Some(collect_child_walker), ctx);
                }
                1 => {
                    let _ = sys::query_tree_walker_impl(n.cast(), Some(collect_child_walker), ctx, flags);
                }
                2 => {
                    let _ = sys::range_table_entry_walker_impl(n.cast(), Some(collect_child_walker), ctx, flags);
                }
                3 => {
                    for rte in PgListRef::<sys::RangeTblEntry>::from_raw(n.cast()).iter().flatten() {
                        if sys::range_table_entry_walker_impl(rte.as_ptr(), Some(collect_child_walker), ctx, flags) {
                            break;
                        }
                    }
                }
                _ => {}
            }
        })?;
        Ok(b.n)
    }
}

type RawPgNode = *mut sift_abi::PgNode;
type VoidPtr = *mut c_void;
type DeepMutVisit = unsafe extern "C-unwind" fn(RawPgNode, RawPgNode, *mut RawPgNode) -> u32;

#[repr(C)]
struct DeepMutCtx {
    visit: DeepMutVisit,
    ctx: RawPgNode,
    failed: bool,
}

unsafe extern "C-unwind" fn deep_mut_cb(n: *mut Node, ctx: VoidPtr) -> *mut Node {
    // SAFETY: `ctx` points to a stack-allocated `DeepMutCtx` inside `deep_mutate`.
    unsafe {
        let m = &mut *ctx.cast::<DeepMutCtx>();
        if n.is_null() || m.failed {
            return core::ptr::null_mut();
        }
        let mut repl: RawPgNode = core::ptr::null_mut();
        let ctrl = (m.visit)(n.cast(), m.ctx, &mut repl);
        if ctrl == 1 {
            return repl.cast();
        }
        if ctrl == 2 {
            m.failed = true;
            return core::ptr::null_mut();
        }
        sys::expression_tree_mutator_impl(n, Some(deep_mut_cb), ctx)
    }
}

/// Deeply mutate an expression or query tree with a control-code visitor callback.
pub fn deep_mutate(
    node: RawPgNode,
    is_query: bool,
    flags: c_int,
    visit: DeepMutVisit,
    ctx: RawPgNode,
) -> Result<RawPgNode, SiftError> {
    if node.is_null() {
        return Ok(core::ptr::null_mut());
    }
    let mut state = DeepMutCtx { visit, ctx, failed: false };
    // SAFETY: `node` is a live PostgreSQL node; `state` lives for the call.
    unsafe {
        super::pg_try_call(|| {
            let m = (&raw mut state).cast::<c_void>();
            if is_query {
                sys::query_tree_mutator_impl(node.cast(), Some(deep_mut_cb), m, flags).cast()
            } else {
                deep_mut_cb(node.cast(), m).cast()
            }
        })
    }
}

unsafe extern "C-unwind" fn leader_only_fn_cb(fid: sys::Oid, _ctx: VoidPtr) -> bool {
    // SAFETY: `fid` is a PostgreSQL function OID passed by `check_functions_in_node`.
    unsafe { sys::func_parallel(fid) != sys::PROPARALLEL_SAFE }
}

/// Whether `node` contains a non-parallel-safe function call.
pub fn ast_leader_only(node: Option<PgRef<'_, Node>>) -> Result<bool, SiftError> {
    let Some(node) = node else {
        return Ok(false);
    };
    if matches!(
        node.tag(),
        NodeTag::T_Var
            | NodeTag::T_Const
            | NodeTag::T_Param
            | NodeTag::T_RelabelType
            | NodeTag::T_NullTest
            | NodeTag::T_BooleanTest
            | NodeTag::T_TargetEntry
            | NodeTag::T_BoolExpr
    ) {
        return Ok(false);
    }
    // SAFETY: `node` is a live PostgreSQL node.
    unsafe {
        super::pg_try_call(|| {
            sys::check_functions_in_node(node.as_ptr(), Some(leader_only_fn_cb), core::ptr::null_mut())
        })
    }
}

type CVisitCb = unsafe extern "C-unwind" fn(*mut Node, VoidPtr) -> bool;

/// Fast direct-child visitor for C callers (`postgres/ast/{node,walk}.c`).
#[unsafe(no_mangle)]
pub extern "C-unwind" fn sift_expr_visit_children(
    node: Option<PgRef<'_, Node>>,
    flatten_lists: bool,
    cb: Option<CVisitCb>,
    ctx: VoidPtr,
    stopped: Option<&mut bool>,
) -> bool {
    let (Some(node), Some(cb), Some(stopped)) = (node, cb, stopped) else {
        return false;
    };
    // SAFETY: `node` is a live PostgreSQL node and `cb` is a valid C callback.
    unsafe {
        let visit_list = |args: *mut sys::List, flat: bool| -> bool {
            if !flat {
                return cb(args.cast(), ctx);
            }
            for item in PgListRef::<Node>::from_raw(args).iter().flatten() {
                if cb(item.as_ptr(), ctx) {
                    return true;
                }
            }
            false
        };
        let raw = node.as_ptr();
        macro_rules! single {
            ($ty:ident . $field:ident) => {{
                *stopped = cb((*raw.cast::<sys::$ty>()).$field.cast(), ctx);
                return true;
            }};
        }
        macro_rules! multi {
            ($ty:ident => |$v:ident| $expr:expr) => {{
                let $v = &*raw.cast::<sys::$ty>();
                *stopped = $expr;
                return true;
            }};
        }
        let args: *mut sys::List = match node.tag() {
            NodeTag::T_Var
            | NodeTag::T_Const
            | NodeTag::T_Param
            | NodeTag::T_RangeTblRef
            | NodeTag::T_SortGroupClause
            | NodeTag::T_CaseTestExpr
            | NodeTag::T_SQLValueFunction
            | NodeTag::T_NextValueExpr => {
                *stopped = false;
                return true;
            }
            NodeTag::T_List => {
                *stopped = visit_list(raw.cast(), true);
                return true;
            }
            NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr => (*raw.cast::<sys::OpExpr>()).args,
            NodeTag::T_FuncExpr => (*raw.cast::<sys::FuncExpr>()).args,
            NodeTag::T_BoolExpr => (*raw.cast::<sys::BoolExpr>()).args,
            NodeTag::T_ScalarArrayOpExpr => (*raw.cast::<sys::ScalarArrayOpExpr>()).args,
            NodeTag::T_CoalesceExpr => (*raw.cast::<sys::CoalesceExpr>()).args,
            NodeTag::T_MinMaxExpr => (*raw.cast::<sys::MinMaxExpr>()).args,
            NodeTag::T_RowExpr => (*raw.cast::<sys::RowExpr>()).args,
            NodeTag::T_GroupingFunc => (*raw.cast::<sys::GroupingFunc>()).args,
            NodeTag::T_ArrayExpr => (*raw.cast::<sys::ArrayExpr>()).elements,
            NodeTag::T_TargetEntry => single!(TargetEntry.expr),
            NodeTag::T_RelabelType => single!(RelabelType.arg),
            NodeTag::T_NullTest => single!(NullTest.arg),
            NodeTag::T_BooleanTest => single!(BooleanTest.arg),
            NodeTag::T_CoerceViaIO => single!(CoerceViaIO.arg),
            NodeTag::T_FieldSelect => single!(FieldSelect.arg),
            NodeTag::T_CollateExpr => single!(CollateExpr.arg),
            NodeTag::T_CoerceToDomain => single!(CoerceToDomain.arg),
            NodeTag::T_PlaceHolderVar => single!(PlaceHolderVar.phexpr),
            NodeTag::T_RestrictInfo => single!(RestrictInfo.clause),
            NodeTag::T_CaseWhen => multi!(CaseWhen => |w| cb(w.expr.cast(), ctx) || cb(w.result.cast(), ctx)),
            NodeTag::T_CaseExpr => {
                multi!(CaseExpr => |c| cb(c.arg.cast(), ctx) || visit_list(c.args, flatten_lists) || cb(c.defresult.cast(), ctx))
            }
            NodeTag::T_FromExpr => multi!(FromExpr => |f| visit_list(f.fromlist, flatten_lists) || cb(f.quals, ctx)),
            NodeTag::T_JoinExpr => multi!(JoinExpr => |j| cb(j.larg, ctx) || cb(j.rarg, ctx) || cb(j.quals, ctx)),
            NodeTag::T_SubLink => multi!(SubLink => |s| cb(s.testexpr, ctx) || cb(s.subselect, ctx)),
            NodeTag::T_Aggref => {
                multi!(Aggref => |a| visit_list(a.aggdirectargs, flatten_lists) || visit_list(a.args, flatten_lists) || visit_list(a.aggorder, flatten_lists) || visit_list(a.aggdistinct, flatten_lists) || cb(a.aggfilter.cast(), ctx))
            }
            NodeTag::T_WindowFunc => {
                multi!(WindowFunc => |w| visit_list(w.args, flatten_lists) || cb(w.aggfilter.cast(), ctx))
            }
            _ => return false,
        };
        *stopped = visit_list(args, flatten_lists);
        true
    }
}

type DeepWalkVisit = unsafe extern "C-unwind" fn(RawPgNode, RawPgNode) -> u32;

struct DeepWalkCtx {
    visit: DeepWalkVisit,
    ctx: RawPgNode,
    skip_const_list: bool,
    in_try: bool,
    target: u64,
    err: Option<SiftError>,
}

struct DeepWalkStep {
    walk: *mut DeepWalkCtx,
    depth: c_int,
}

unsafe extern "C-unwind" fn deep_walk_cb(n: *mut Node, ctx: VoidPtr) -> bool {
    // SAFETY: `ctx` points to a live `DeepWalkCtx` and `n` is null or a live `Node`.
    unsafe { deep_walk_fast(PgRef::from_raw(n), &mut *ctx.cast::<DeepWalkCtx>(), 0) }
}

unsafe extern "C-unwind" fn deep_walk_child(child: *mut Node, ctx: VoidPtr) -> bool {
    // SAFETY: `ctx` points to a stack-allocated `DeepWalkStep` and `child` is null or a live `Node`.
    unsafe {
        let step = &*ctx.cast::<DeepWalkStep>();
        deep_walk_fast(PgRef::from_raw(child), &mut *step.walk, step.depth)
    }
}

unsafe fn deep_walk_guarded(n: PgRef<'_, Node>, w: &mut DeepWalkCtx) -> bool {
    // SAFETY: `n` is a live PG node and `w` is live for the duration of the walk.
    unsafe {
        let w_ptr = core::ptr::from_mut(w).cast::<c_void>();
        if w.in_try {
            if (&raw const sys::InterruptPending).read_volatile() != 0 {
                sys::ProcessInterrupts();
            }
            sys::check_stack_depth();
            return sys::expression_tree_walker_impl(n.as_ptr(), Some(deep_walk_cb), w_ptr);
        }
        w.in_try = true;
        let res = super::pg_try_call(|| {
            if (&raw const sys::InterruptPending).read_volatile() != 0 {
                sys::ProcessInterrupts();
            }
            sys::check_stack_depth();
            sys::expression_tree_walker_impl(n.as_ptr(), Some(deep_walk_cb), w_ptr)
        });
        w.in_try = false;
        match res {
            Ok(hit) => hit,
            Err(e) => {
                w.err = Some(e);
                true
            }
        }
    }
}

unsafe fn deep_walk_fast(n: Option<PgRef<'_, Node>>, w: &mut DeepWalkCtx, depth: c_int) -> bool {
    let Some(n) = n else {
        return false;
    };
    if w.err.is_some() {
        return false;
    }
    // SAFETY: `n` is a live PG node.
    unsafe {
        let tag = n.tag();
        if tag == NodeTag::T_ArrayExpr && w.skip_const_list {
            let ae = &*n.as_ptr().cast::<sys::ArrayExpr>();
            if !ae.multidims
                && PgListRef::<Node>::from_raw(ae.elements).iter().flatten().all(|e| e.tag() == NodeTag::T_Const)
            {
                return false;
            }
        }
        let codes = sift_pg_sys::pg_rewrite_codes();
        let code_hit = codes.get(tag.0 as usize).is_some_and(|&c| u64::from(c) == w.target);
        if w.target == 0 || tag == NodeTag::T_Query || tag == NodeTag::T_RangeTblEntry || code_hit {
            let ctrl = (w.visit)(n.as_ptr().cast(), w.ctx);
            if ctrl != 0 {
                return ctrl == 2;
            }
        }
        if tag == NodeTag::T_RangeTblEntry {
            return false;
        }
        if depth > 64 || (&raw const sys::InterruptPending).read_volatile() != 0 {
            return deep_walk_guarded(n, w);
        }
        let mut step = DeepWalkStep { walk: core::ptr::from_mut(w), depth: depth + 1 };
        let mut stopped = false;
        if sift_expr_visit_children(
            Some(n),
            true,
            Some(deep_walk_child),
            core::ptr::from_mut(&mut step).cast(),
            Some(&mut stopped),
        ) {
            return stopped;
        }
        deep_walk_guarded(n, w)
    }
}

/// Deeply walk expression children with optional const-list skipping and target-code filtering.
pub fn deep_expr_children(
    node: Option<PgRef<'_, Node>>,
    visit: DeepWalkVisit,
    ctx: u64,
    skip_const_list: bool,
    target: u64,
) -> Result<u64, SiftError> {
    let Some(node) = node else {
        return Ok(0);
    };
    let mut w = DeepWalkCtx {
        visit,
        ctx: core::ptr::with_exposed_provenance_mut(ctx as usize),
        skip_const_list,
        in_try: false,
        target,
        err: None,
    };
    // SAFETY: `node` is a live PG node.
    let hit = unsafe { deep_walk_guarded(node, &mut w) };
    if let Some(err) = w.err {
        return Err(err);
    }
    Ok(u64::from(hit))
}

/// Deeply walk a PostgreSQL `Query` tree with optional const-list skipping and target-code filtering.
pub fn deep_query(
    node: Option<PgRef<'_, Node>>,
    visit: DeepWalkVisit,
    ctx: u64,
    skip_const_list: bool,
    target: u64,
    flags: c_int,
) -> Result<u64, SiftError> {
    let Some(node) = node else {
        return Ok(0);
    };
    let mut w = DeepWalkCtx {
        visit,
        ctx: core::ptr::with_exposed_provenance_mut(ctx as usize),
        skip_const_list,
        in_try: true,
        target,
        err: None,
    };
    // SAFETY: `node` is a live PG `Query`.
    let hit = unsafe {
        super::pg_try_call(|| {
            sys::query_tree_walker_impl(
                node.as_ptr().cast(),
                Some(deep_walk_cb),
                core::ptr::from_mut(&mut w).cast(),
                flags,
            )
        })?
    };
    if let Some(err) = w.err {
        return Err(err);
    }
    Ok(u64::from(hit))
}
