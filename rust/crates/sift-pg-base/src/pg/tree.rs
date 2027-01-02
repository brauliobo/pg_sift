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

unsafe extern "C-unwind" fn collect_child_walker(n: *mut Node, ctx: *mut c_void) -> bool {
    if !n.is_null() {
        // SAFETY: `ctx` points to our live `ChildBuf`.
        unsafe { (&mut *ctx.cast::<ChildBuf<'_>>()).push(n) };
    }
    false
}

unsafe fn is_const_array(n: *const Node) -> bool {
    // SAFETY: `n` is a non-null PG `Node`.
    unsafe {
        if (*n).type_ != NodeTag::T_ArrayExpr {
            return false;
        }
        let arr = &*n.cast::<sys::ArrayExpr>();
        if arr.multidims {
            return false;
        }
        for elem in PgListRef::<Node>::from_raw(arr.elements.cast()).iter().flatten() {
            if (*elem.as_ptr()).type_ != NodeTag::T_Const {
                return false;
            }
        }
        true
    }
}

unsafe fn collect_rte_fields(rte: *const sys::RangeTblEntry, flags: c_int, b: &mut ChildBuf<'_>) -> bool {
    if rte.is_null() {
        return true;
    }
    // SAFETY: `rte` is a valid PG `RangeTblEntry`.
    unsafe {
        let r = &*rte;
        if flags & sys::QTW_EXAMINE_RTES_BEFORE != 0 {
            b.push(rte.cast());
        }
        match r.rtekind {
            RTEKind::RTE_RELATION => b.push(r.tablesample.cast()),
            RTEKind::RTE_SUBQUERY => {
                if flags & sys::QTW_IGNORE_RT_SUBQUERIES == 0 {
                    b.push(r.subquery.cast());
                }
            }
            RTEKind::RTE_JOIN => {
                if flags & sys::QTW_IGNORE_JOINALIASES == 0 {
                    b.push(r.joinaliasvars.cast());
                }
            }
            RTEKind::RTE_FUNCTION => b.push(r.functions.cast()),
            RTEKind::RTE_TABLEFUNC => b.push(r.tablefunc.cast()),
            RTEKind::RTE_VALUES => b.push(r.values_lists.cast()),
            RTEKind::RTE_CTE | RTEKind::RTE_RESULT => {}
            k if k.0 == 7 => {} // RTE_NAMEDTUPLESTORE
            _ => return false,
        }
        b.push(r.securityQuals.cast());
        if flags & sys::QTW_EXAMINE_RTES_AFTER != 0 {
            b.push(rte.cast());
        }
        true
    }
}

unsafe fn collect_query_fields(q: *const sys::Query, flags: c_int, b: &mut ChildBuf<'_>) -> bool {
    // SAFETY: `q` is a valid PG `Query`.
    unsafe {
        let q = &*q;
        if q.commandType != CmdType::CMD_SELECT {
            return false;
        }
        #[cfg(not(feature = "pg17"))]
        if q.hasGroupRTE && flags & sys::QTW_IGNORE_GROUPEXPRS == 0 {
            return false;
        }
        b.push(q.targetList.cast());
        b.push(q.jointree.cast());
        b.push(q.setOperations.cast());
        b.push(q.havingQual.cast());
        b.push(q.limitOffset.cast());
        b.push(q.limitCount.cast());
        b.push(q.windowClause.cast());
        if flags & sys::QTW_EXAMINE_SORTGROUP != 0 {
            b.push(q.distinctClause.cast());
            b.push(q.groupClause.cast());
            b.push(q.sortClause.cast());
        }
        if flags & sys::QTW_IGNORE_CTE_SUBQUERIES == 0 {
            b.push(q.cteList.cast());
        }
        if flags & sys::QTW_IGNORE_RANGE_TABLE == 0 {
            for rte in PgListRef::<sys::RangeTblEntry>::from_raw(q.rtable.cast()).iter().flatten() {
                if !collect_rte_fields(rte.as_ptr(), flags, b) {
                    return false;
                }
            }
        }
        true
    }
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
    if n.is_null() {
        return Ok(0);
    }
    let mut b = ChildBuf { out: buf, n: 0 };
    // SAFETY: `n` is a live PG AST node matching `kind`.
    unsafe {
        let tag = (*n).type_;
        if (kind == 0 && matches!(tag, NodeTag::T_Var | NodeTag::T_Const | NodeTag::T_Param))
            || (skip_const_list && is_const_array(n))
        {
            return Ok(0);
        }
        let fast_ok = if sys::InterruptPending == 0 {
            match kind {
                1 => collect_query_fields(n.cast(), flags, &mut b),
                2 => collect_rte_fields(n.cast(), flags, &mut b),
                3 => {
                    let mut ok = true;
                    for rte in PgListRef::<sys::RangeTblEntry>::from_raw(n.cast()).iter().flatten() {
                        if !collect_rte_fields(rte.as_ptr(), flags, &mut b) {
                            ok = false;
                            break;
                        }
                    }
                    ok
                }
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
