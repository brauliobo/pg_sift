//! Fast expression/query tree walkers and single-frame mutators for CTE planning.

#![cfg(feature = "host-pg")]

use crate::pg::NodeOpt;
use crate::pg::borrow_node;

use crate::plan::cte::leaf::{NK_QUERY, NK_RTE};
use crate::plan::host::pg;
use core::ptr;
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
pub(crate) trait WalkVisitor {
    fn visit(&mut self, node: crate::pg::NodeOpt<'_>) -> Result<WalkCtrl, SiftError>;

    #[inline(always)]
    fn visit_tagged(&mut self, node: crate::pg::NodeOpt<'_>, _ast: u8) -> Result<WalkCtrl, SiftError> {
        self.visit(node)
    }
}

struct FnVisitor<'a, F>(&'a mut F);

impl<F> WalkVisitor for FnVisitor<'_, F>
where
    F: FnMut(*mut PgNode) -> Result<WalkCtrl, SiftError>,
{
    #[inline(always)]
    fn visit(&mut self, node: crate::pg::NodeOpt<'_>) -> Result<WalkCtrl, SiftError> {
        (self.0)(node.as_ptr())
    }
}

type WalkFn<'a> = &'a mut dyn FnMut(*mut PgNode) -> Result<WalkCtrl, SiftError>;

struct DynVisitor<'a> {
    f: WalkFn<'a>,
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
    let cx = unsafe { &mut *cx.cast::<DynVisitor<'_>>() };
    match (cx.f)(node) {
        Ok(ctrl) => ctrl as u32,
        Err(e) => {
            cx.err = Some(e);
            WalkCtrl::Stop as u32
        }
    }
}

#[cold]
#[inline(never)]
fn deep_expr_fallback(
    node: NodeOpt<'_>,
    skip_const_list: bool,
    target: u64,
    f: WalkFn<'_>,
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
fn deep_walk_rs<V: WalkVisitor>(node: NodeOpt<'_>, depth: u32, cx: &mut DeepWalkState<V>) -> bool {
    if node.is_none() {
        return false;
    }
    let (raw_tag, ast, _, _, _) = crate::plan::host::client::node_tags(node.as_ptr(), false);
    if ast == 46 && cx.skip_const_list && crate::plan::host::rewrite::throwing::is_const_list(node.as_ptr()) {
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
            false,
            |child| Ok(deep_walk_rs(unsafe { borrow_node(child) }, next, cx)),
        ) {
            return hit;
        }
    }
    let mut cb = |n: *mut PgNode| cx.v.visit(unsafe { borrow_node(n) });
    deep_expr_fallback(node, cx.skip_const_list, cx.target, &mut cb, &mut cx.err)
}

/// Pure-Rust equivalent of PostgreSQL `query_tree_walker_impl` + `range_table_walker_impl`
/// for `CMD_SELECT` queries without `GROUP` RTEs (falling back to C for DML/DDL/GROUP RTE).
fn walk_query_rs<V: WalkVisitor>(q: NodeOpt<'_>, flags: i32, cx: &mut DeepWalkState<V>) -> Option<bool> {
    let q = q.as_ptr();
    use crate::plan::consts::{
        QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES_INT, QTW_IGNORE_JOINALIASES_INT, QTW_IGNORE_RANGE_TABLE_INT,
        QTW_IGNORE_RT_SUBQUERIES_INT,
    };
    use crate::plan::host::client::{fd_ptr, ptr_list_ptrs, read};
    use crate::plan::host::fields::FD_RANGETBLENTRY_GROUPEXPRS;

    const QTW_EXAMINE_RTES_AFTER: i32 = 0x20;
    const QTW_EXAMINE_SORTGROUP: i32 = 0x80;
    const QTW_IGNORE_GROUPEXPRS: i32 = 0x100;

    if read::query_command_type(crate::pg::planner_node(&q)) != 1 {
        return None;
    }

    macro_rules! walk {
        ($n:expr) => {{
            let child: *mut PgNode = ($n).cast();
            if !child.is_null() && deep_walk_rs(unsafe { borrow_node(child) }, 1, cx) {
                return Some(true);
            }
        }};
    }

    walk!(read::query_target_list(crate::pg::planner_node(&q)));
    walk!(read::query_jointree(crate::pg::planner_node(&q)));
    walk!(read::query_set_operations(crate::pg::planner_node(&q)));
    walk!(read::query_having_qual(crate::pg::planner_node(&q)));
    walk!(read::query_limit_offset(crate::pg::planner_node(&q)));
    walk!(read::query_limit_count(crate::pg::planner_node(&q)));
    walk!(read::query_window_clause(crate::pg::planner_node(&q)));
    if (flags & QTW_EXAMINE_SORTGROUP) != 0 {
        walk!(read::query_distinct_clause(crate::pg::planner_node(&q)));
        walk!(read::query_group_clause(crate::pg::planner_node(&q)));
        walk!(read::query_sort_clause(crate::pg::planner_node(&q)));
    }
    if (flags & QTW_IGNORE_CTE_SUBQUERIES_INT) == 0 {
        walk!(read::query_cte_list(crate::pg::planner_node(&q)));
    }
    if (flags & QTW_IGNORE_RANGE_TABLE_INT) == 0 {
        let rte_group = sift_pg_sys::pg_layout().sift_rte_group;
        for &rte in ptr_list_ptrs(read::query_rtable(crate::pg::planner_node(&q)).cast_const()) {
            if rte.is_null() {
                continue;
            }
            if (flags & QTW_EXAMINE_RTES_BEFORE) != 0 {
                match cx.v.visit(unsafe { borrow_node(rte) }) {
                    Ok(WalkCtrl::Stop) => return Some(true),
                    Ok(_) => {}
                    Err(e) => {
                        cx.err = Some(e);
                        return Some(true);
                    }
                }
            }
            match read::rte_kind(crate::pg::planner_node(&rte)) as i32 {
                0 => walk!(read::rte_tablesample(crate::pg::planner_node(&rte))),
                1 => {
                    if (flags & QTW_IGNORE_RT_SUBQUERIES_INT) == 0 {
                        walk!(read::rte_subquery(crate::pg::planner_node(&rte)));
                    }
                }
                2 => {
                    if (flags & QTW_IGNORE_JOINALIASES_INT) == 0 {
                        walk!(read::rte_joinaliasvars(crate::pg::planner_node(&rte)));
                    }
                }
                3 => walk!(read::rte_functions(crate::pg::planner_node(&rte))),
                4 => walk!(crate::pg::node_ptr(read::rte_tablefunc(crate::pg::planner_node(&rte)))),
                5 => walk!(read::rte_values_lists(crate::pg::planner_node(&rte))),
                k if k == rte_group => {
                    if (flags & QTW_IGNORE_GROUPEXPRS) == 0 {
                        walk!(fd_ptr(rte, FD_RANGETBLENTRY_GROUPEXPRS));
                    }
                }
                _ => {}
            }
            walk!(read::rte_security_quals(crate::pg::planner_node(&rte)));
            if (flags & QTW_EXAMINE_RTES_AFTER) != 0 {
                match cx.v.visit(unsafe { borrow_node(rte) }) {
                    Ok(WalkCtrl::Stop) => return Some(true),
                    Ok(_) => {}
                    Err(e) => {
                        cx.err = Some(e);
                        return Some(true);
                    }
                }
            }
        }
    }
    Some(false)
}

#[cold]
#[inline(never)]
fn deep_query_fallback(
    node: NodeOpt<'_>,
    flags: i32,
    target: u64,
    skip_const_list: bool,
    f: WalkFn<'_>,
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
pub(crate) fn deep_walk_with<V: WalkVisitor>(
    node: *mut PgNode,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    visitor: V,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let node_p = unsafe { borrow_node(node) };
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
    let mut cb = |n: *mut PgNode| cx.v.visit(unsafe { borrow_node(n) });
    deep_query_fallback(node_p, flags, target, skip_const_list, &mut cb)
}

/// Runs `f` over a tree: pure Rust for expression trees and SELECT queries,
/// falling back to C `SIFT_HOST_TRY` only for DML/DDL queries or rare node tags.
#[inline]
pub(crate) fn deep_walk<F>(
    node: *mut PgNode,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(*mut PgNode) -> Result<WalkCtrl, SiftError>,
{
    deep_walk_with(node, flags, target, skip_const_list, FnVisitor(f))
}

struct MutVisitor<'a, F> {
    f: &'a mut F,
    err: Option<SiftError>,
}

/// # Safety
/// `cx` must be the `MutVisitor<F>` that `deep_mutate` handed to the C mutator.
unsafe extern "C-unwind" fn mut_visit<F>(node: *mut PgNode, cx: *mut PgNode, repl_out: *mut *mut PgNode) -> u32
where
    F: FnMut(*mut PgNode) -> Result<Option<*mut PgNode>, SiftError>,
{
    // SAFETY: caller contract; the mutator never re-enters the same `MutVisitor`.
    let cx = unsafe { &mut *cx.cast::<MutVisitor<'_, F>>() };
    match (cx.f)(node) {
        Ok(None) => 0,
        Ok(Some(r)) => {
            // SAFETY: `repl_out` is a valid stack pointer from `ap_deep_mut_cb`.
            unsafe { *repl_out = r };
            1
        }
        Err(e) => {
            cx.err = Some(e);
            2
        }
    }
}

pub(crate) fn deep_mutate<F>(node: *mut PgNode, is_query: bool, flags: i32, f: &mut F) -> Result<*mut PgNode, SiftError>
where
    F: FnMut(*mut PgNode) -> Result<Option<*mut PgNode>, SiftError>,
{
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut cx = MutVisitor { f, err: None };
    let out = pg::deep_mutate(node, is_query, flags, mut_visit::<F>, (&raw mut cx).cast())?;
    match cx.err {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
