//! Fast expression/query tree walkers and single-frame mutators for CTE planning.

#![cfg(feature = "host-pg")]

use crate::pg::NodeOpt;
use crate::pg::{borrow_node, opt_abi, planner_node};

use crate::plan::cte::leaf::{NK_QUERY, NK_RTE};
use crate::plan::host::pg;

use sift_abi::PgNode;

use sift_host::SiftError;

/// What a `walk_expr` visitor answers per node (`AP_WALK_*` in `agg_plan_pg_ast.c`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WalkCtrl {
    Recurse,
    Skip,
    Stop,
}

/// Visitor trait for monomorphized hot tree walks (zero `&mut dyn FnMut` dispatch).
pub(crate) trait WalkVisitor<'pg> {
    fn visit(&mut self, node: crate::pg::NodeOpt<'pg>) -> Result<WalkCtrl, SiftError>;

    #[inline(always)]
    fn visit_tagged(&mut self, node: crate::pg::NodeOpt<'pg>, _ast: u8) -> Result<WalkCtrl, SiftError> {
        self.visit(node)
    }
}

struct FnVisitor<'a, F>(&'a mut F);

impl<'pg, F> WalkVisitor<'pg> for FnVisitor<'_, F>
where
    F: FnMut(NodeOpt<'pg>) -> Result<WalkCtrl, SiftError>,
{
    #[inline(always)]
    fn visit(&mut self, node: crate::pg::NodeOpt<'pg>) -> Result<WalkCtrl, SiftError> {
        (self.0)(node)
    }
}

struct TaggedFnVisitor<'a, F>(&'a mut F);

impl<'pg, F> WalkVisitor<'pg> for TaggedFnVisitor<'_, F>
where
    F: FnMut(NodeOpt<'pg>, u8) -> Result<WalkCtrl, SiftError>,
{
    #[inline(always)]
    fn visit(&mut self, node: NodeOpt<'pg>) -> Result<WalkCtrl, SiftError> {
        let ast = crate::plan::host::client::node_tags(node.as_ptr(), false).1;
        (self.0)(node, ast)
    }

    #[inline(always)]
    fn visit_tagged(&mut self, node: NodeOpt<'pg>, ast: u8) -> Result<WalkCtrl, SiftError> {
        (self.0)(node, ast)
    }
}

type WalkFn<'a, 'pg> = &'a mut dyn FnMut(NodeOpt<'pg>) -> Result<WalkCtrl, SiftError>;

struct DynVisitor<'a, 'pg> {
    f: WalkFn<'a, 'pg>,
    err: Option<SiftError>,
}

struct DeepWalkState<V> {
    v: V,
    target: u64,
    target_ast: u8,
    skip_const_list: bool,
    rewrite_codes: &'static [u8; 1024],
    err: Option<SiftError>,
}

/// # Safety
/// `cx` must be the `DynVisitor` that `deep_expr_fallback` or `deep_walk_with` handed to C.
unsafe extern "C-unwind" fn visit_dyn(node: *mut PgNode, cx: *mut PgNode) -> u32 {
    // SAFETY: caller contract; the walker never re-enters the same `DynVisitor`.
    unsafe {
        let cx = &mut *cx.cast::<DynVisitor<'_, '_>>();
        match (cx.f)(borrow_node(node)) {
            Ok(ctrl) => ctrl as u32,
            Err(e) => {
                cx.err = Some(e);
                WalkCtrl::Stop as u32
            }
        }
    }
}

#[cold]
#[inline(never)]
fn deep_expr_fallback<'pg>(
    node: NodeOpt<'pg>,
    skip_const_list: bool,
    target: u64,
    f: WalkFn<'_, 'pg>,
    err: &mut Option<SiftError>,
) -> bool {
    let mut dcx = DynVisitor { f, err: None };
    let res = pg::deep_expr_children(node.as_ptr(), visit_dyn, (&raw mut dcx).cast(), skip_const_list, target);
    let hit = match res {
        Ok(v) => v,
        Err(e) => {
            *err = Some(e);
            return true;
        }
    };
    if let Some(e) = dcx.err {
        *err = Some(e);
        return true;
    }
    hit != 0
}

/// Runs `cx.v` over an expression tree directly in Rust for all common AST nodes,
/// using `host::client::try_visit_expr_children` with no `catch_unwind`
/// inside the recursion (the single outer `catch_unwind` lives in `deep_walk_with`).
fn deep_walk_rs<'pg, V: WalkVisitor<'pg>>(node: NodeOpt<'pg>, depth: u32, cx: &mut DeepWalkState<V>) -> bool {
    if node.is_none() {
        return false;
    }
    let (raw_tag, ast, _, _, _) = crate::plan::host::client::node_tags(node.as_ptr(), false);
    if ast == 46
        && cx.skip_const_list
        && crate::plan::host::rewrite::throwing::is_const_list(planner_node(&node.as_ptr().cast()))
    {
        return false;
    }
    let should_visit = if cx.target == 0 || ast == NK_QUERY || ast == NK_RTE {
        true
    } else if cx.target_ast != 0 {
        ast == cx.target_ast
    } else {
        let idx = raw_tag as usize;
        let code = if idx < 1024 { cx.rewrite_codes[idx] } else { 0 };
        u64::from(if code == 0 { 99 } else { code }) == cx.target
    };
    if should_visit {
        match cx.v.visit_tagged(node, ast) {
            Ok(WalkCtrl::Stop) => return true,
            Ok(WalkCtrl::Skip) => return false,
            Ok(WalkCtrl::Recurse) => {}
            Err(e) => {
                cx.err = Some(e);
                return true;
            }
        }
    }
    if depth <= 64 {
        let next = depth + 1;
        if let Ok(Some(hit)) = crate::plan::host::client::try_visit_expr_children::<core::convert::Infallible>(
            node.as_ptr(),
            Some(ast),
            false,
            |child| Ok(deep_walk_rs(unsafe { borrow_node(child) }, next, cx)),
        ) {
            return hit;
        }
    }
    let mut cb = |n: NodeOpt<'pg>| cx.v.visit(n);
    deep_expr_fallback(node, cx.skip_const_list, cx.target, &mut cb, &mut cx.err)
}

fn walk_query_rs<'pg, V: WalkVisitor<'pg>>(q: NodeOpt<'pg>, flags: i32, cx: &mut DeepWalkState<V>) -> Option<bool> {
    use crate::plan::consts::{
        QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES_INT, QTW_IGNORE_JOINALIASES_INT, QTW_IGNORE_RANGE_TABLE_INT,
        QTW_IGNORE_RT_SUBQUERIES_INT,
    };
    use crate::plan::fields::{Child, group_expressions, typed};
    use sift_pg_sys::pg::{CmdType, Query, RangeTblEntry};
    const QTW_EXAMINE_RTES_AFTER: i32 = 0x20;
    const QTW_EXAMINE_SORTGROUP: i32 = 0x80;
    const QTW_IGNORE_GROUPEXPRS: i32 = 0x100;
    let q = typed::<Query>(q)?;
    if q.command_type() != CmdType::CMD_SELECT {
        return None;
    }
    macro_rules! walk {
        ($($n:expr),+) => {{
            $(if let Some(child) = $n.node_opt() && deep_walk_rs(Some(child), 1, cx) {
                return Some(true);
            })+
        }};
    }
    walk!(q.target_list(), q.jointree(), q.set_operations(), q.having_qual());
    walk!(q.limit_offset(), q.limit_count(), q.window_clause());
    if flags & QTW_EXAMINE_SORTGROUP != 0 {
        walk!(q.distinct_clause(), q.group_clause(), q.sort_clause());
    }
    if flags & QTW_IGNORE_CTE_SUBQUERIES_INT == 0 {
        walk!(q.cte_list());
    }
    if flags & QTW_IGNORE_RANGE_TABLE_INT != 0 {
        return Some(false);
    }
    let rte_group = sift_pg_sys::pg_layout().sift_rte_group;
    for rte in q.rtable().of::<RangeTblEntry>() {
        let entry = opt_abi(Some(rte));
        if flags & QTW_EXAMINE_RTES_BEFORE != 0 && visit_entry(cx, entry) {
            return Some(true);
        }
        match rte.rtekind().0 as i32 {
            0 => walk!(rte.tablesample()),
            1 if flags & QTW_IGNORE_RT_SUBQUERIES_INT == 0 => walk!(rte.subquery()),
            2 if flags & QTW_IGNORE_JOINALIASES_INT == 0 => walk!(rte.joinaliasvars()),
            3 => walk!(rte.functions()),
            4 => walk!(rte.tablefunc()),
            5 => walk!(rte.values_lists()),
            k if k == rte_group && flags & QTW_IGNORE_GROUPEXPRS == 0 => walk!(group_expressions(entry)),
            _ => {}
        }
        walk!(rte.security_quals());
        if flags & QTW_EXAMINE_RTES_AFTER != 0 && visit_entry(cx, entry) {
            return Some(true);
        }
    }
    Some(false)
}

fn visit_entry<'pg, V: WalkVisitor<'pg>>(cx: &mut DeepWalkState<V>, entry: NodeOpt<'pg>) -> bool {
    match cx.v.visit(entry) {
        Ok(ctrl) => ctrl == WalkCtrl::Stop,
        Err(e) => {
            cx.err = Some(e);
            true
        }
    }
}

#[cold]
#[inline(never)]
fn deep_query_fallback<'pg>(
    node: NodeOpt<'pg>,
    flags: i32,
    target: u64,
    skip_const_list: bool,
    f: WalkFn<'_, 'pg>,
) -> Result<bool, SiftError> {
    let mut dcx = DynVisitor { f, err: None };
    let hit = pg::deep_query(node.as_ptr(), visit_dyn, (&raw mut dcx).cast(), skip_const_list, target, flags)?;
    match dcx.err {
        Some(e) => Err(e),
        None => Ok(hit != 0),
    }
}

/// Runs a monomorphized `WalkVisitor` over an expression or query tree with a single
/// outer `catch_unwind` covering any C walker fallback.
pub(crate) fn deep_walk_with<'pg, V: WalkVisitor<'pg>>(
    node: NodeOpt<'pg>,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    visitor: V,
) -> Result<bool, SiftError> {
    if node.is_none() {
        return Ok(false);
    }
    let node_p = node;
    let target_ast = match target {
        1 => 1,   // Query
        10 => 6,  // Var
        26 => 15, // SubLink
        28 => 17, // Aggref
        29 => 29, // WindowFunc
        31 => 21, // PlaceHolderVar
        _ => 0,
    };
    let mut cx = DeepWalkState {
        v: visitor,
        target,
        target_ast,
        skip_const_list,
        rewrite_codes: sift_pg_sys::pg_rewrite_codes(),
        err: None,
    };
    let Some(flags) = flags else {
        let hit = deep_walk_rs(node_p, 0, &mut cx);
        return match cx.err {
            Some(e) => Err(e),
            None => Ok(hit),
        };
    };
    if let Some(hit) = walk_query_rs(node_p, flags, &mut cx) {
        return match cx.err {
            Some(e) => Err(e),
            None => Ok(hit),
        };
    }
    let mut cb = |n: NodeOpt<'pg>| cx.v.visit(n);
    deep_query_fallback(node_p, flags, target, skip_const_list, &mut cb)
}

/// Runs `f` over a tree: pure Rust for expression trees and SELECT queries,
/// falling back to C `SIFT_HOST_TRY` only for DML/DDL queries or rare node tags.
#[inline]
pub(crate) fn deep_walk<'pg, F>(
    node: NodeOpt<'pg>,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(NodeOpt<'pg>) -> Result<WalkCtrl, SiftError>,
{
    deep_walk_with(node, flags, target, skip_const_list, FnVisitor(f))
}

#[inline]
pub(crate) fn deep_walk_tagged<'pg, F>(
    node: NodeOpt<'pg>,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(NodeOpt<'pg>, u8) -> Result<WalkCtrl, SiftError>,
{
    deep_walk_with(node, flags, target, skip_const_list, TaggedFnVisitor(f))
}

struct MutVisitor<'a, F> {
    f: &'a mut F,
    err: Option<SiftError>,
}

/// # Safety
/// `cx` must be the `MutVisitor<F>` that `deep_mutate` handed to the C mutator.
unsafe extern "C-unwind" fn mut_visit<'pg, F>(node: *mut PgNode, cx: *mut PgNode, repl_out: *mut *mut PgNode) -> u32
where
    F: FnMut(NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError>,
{
    // SAFETY: caller contract; the mutator never re-enters the same `MutVisitor` and `repl_out` is a valid stack pointer.
    unsafe {
        let cx = &mut *cx.cast::<MutVisitor<'_, F>>();
        match (cx.f)(borrow_node(node)) {
            Ok(None) => 0,
            Ok(Some(r)) => {
                *repl_out = r.as_ptr();
                1
            }
            Err(e) => {
                cx.err = Some(e);
                2
            }
        }
    }
}

pub(crate) fn deep_mutate<'pg, F>(
    node: NodeOpt<'pg>,
    is_query: bool,
    flags: i32,
    f: &mut F,
) -> Result<NodeOpt<'pg>, SiftError>
where
    F: FnMut(NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError>,
{
    if node.is_none() {
        return Ok(None);
    }
    let mut cx = MutVisitor { f, err: None };
    let out = pg::deep_mutate(node.as_ptr(), is_query, flags, mut_visit::<F>, (&raw mut cx).cast())?;
    match cx.err {
        Some(e) => Err(e),
        None => Ok(unsafe { borrow_node(out) }),
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
