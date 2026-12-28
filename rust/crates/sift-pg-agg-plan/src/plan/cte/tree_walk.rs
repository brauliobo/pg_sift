//! Fast expression/query tree walkers and single-frame mutators for CTE planning.

#![cfg(feature = "host-pg")]

use crate::plan::cte::leaf::{NK_QUERY, NK_RTE};
use crate::plan::host::pg;
use crate::plan::join::pg::{p_u64, u64_p};
use core::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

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
    fn visit(&mut self, node: u64) -> Result<WalkCtrl, SiftError>;
}

type WalkFn<'a> = &'a mut dyn FnMut(u64) -> Result<WalkCtrl, SiftError>;

impl WalkVisitor for WalkFn<'_> {
    #[inline(always)]
    fn visit(&mut self, node: u64) -> Result<WalkCtrl, SiftError> {
        (*self)(node)
    }
}

struct DynVisitor<'a> {
    f: WalkFn<'a>,
    err: Option<SiftError>,
}

struct DeepWalkState<V> {
    v: V,
    target: u64,
    skip_const_list: bool,
    tags_ptr: *const [u8; 3],
    tags_len: usize,
    invalid_tag: u8,
    err: Option<SiftError>,
}

impl<V> DeepWalkState<V> {
    #[inline(always)]
    fn node_ast(&self, node: u64) -> (i32, u8) {
        // SAFETY: `node` is a live PostgreSQL `Node` whose first field is `NodeTag` (`i32`).
        let raw = unsafe { *(node as *const i32) };
        let idx = raw as usize;
        let ast = if idx < self.tags_len {
            // SAFETY: `idx < self.tags_len` and `self.tags_ptr` points to the static PG tag table.
            unsafe { (*self.tags_ptr.add(idx))[0] }
        } else {
            0
        };
        (raw, if ast == 0 { self.invalid_tag } else { ast })
    }
}

/// # Safety
/// `cx` must be the `DynVisitor` that `deep_expr_fallback` or `deep_walk_with` handed to C.
unsafe extern "C-unwind" fn visit_dyn(node: *mut c_void, cx: *mut c_void) -> u32 {
    // SAFETY: caller contract; the walker never re-enters the same `DynVisitor`.
    let cx = unsafe { &mut *cx.cast::<DynVisitor<'_>>() };
    match (cx.f)(u64_p(node)) {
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
    node: u64,
    skip_const_list: bool,
    target: u64,
    f: WalkFn<'_>,
    err: &mut Option<SiftError>,
) -> bool {
    let mut dcx = DynVisitor { f, err: None };
    let res = pg::deep_expr_children(
        node as *mut _,
        visit_dyn as *mut c_void,
        (&raw mut dcx).cast(),
        skip_const_list,
        target,
    );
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

#[inline(always)]
fn walk_list_rs<V: WalkVisitor>(list: u64, depth: u32, cx: &mut DeepWalkState<V>) -> bool {
    if list == 0 {
        return false;
    }
    for &item in crate::plan::host::client::ptr_list_slice(p_u64::<sift_abi::PgList>(list)) {
        if item != 0 && deep_walk_rs(item, depth, cx) {
            return true;
        }
    }
    false
}

/// Runs `cx.v` over an expression tree directly in Rust for all common AST nodes,
/// reading direct `sift_pg_sys` compile-time struct offsets with no `catch_unwind`
/// inside the recursion (the single outer `catch_unwind` lives in `deep_walk_with`).
fn deep_walk_rs<V: WalkVisitor>(node: u64, depth: u32, cx: &mut DeepWalkState<V>) -> bool {
    use crate::plan::host::client::read;

    if node == 0 {
        return false;
    }
    let (raw_tag, ast) = cx.node_ast(node);
    if cx.skip_const_list && ast == 46 && pg::ast_const_list(node as *mut _) != 0 {
        return false;
    }
    if cx.target == 0
        || ast == NK_QUERY
        || ast == NK_RTE
        || sift_pg_sys::pg_rewrite_tag_code(raw_tag as usize) == cx.target
    {
        match cx.v.visit(node) {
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
        match ast {
            2 | 6 | 7 | 8 | 32 | 41 | 60 | 61 | 62 => return false,
            9 | 10 | 12 | 14 | 18 | 20 | 22 | 38 | 39 | 46 | 51 => {
                let list = match ast {
                    20 => node,
                    9 | 38 | 39 => u64_p(read::op_args(p_u64::<c_void>(node))),
                    10 => u64_p(read::func_args(p_u64::<c_void>(node))),
                    12 => u64_p(read::bool_args(p_u64::<c_void>(node))),
                    14 => read::saop_args(p_u64::<c_void>(node)),
                    18 => read::coalesce_args(p_u64::<c_void>(node)),
                    22 => read::grouping_args(p_u64::<c_void>(node)),
                    46 => u64_p(read::array_elements(p_u64::<c_void>(node))),
                    _ => read::row_args(p_u64::<c_void>(node)),
                };
                return walk_list_rs(list, next, cx);
            }
            11 | 13 | 16 | 19 | 21 | 25 | 33 | 36 | 42 | 50 => {
                let child = match ast {
                    19 => u64_p(read::tle_expr(p_u64::<c_void>(node))),
                    16 => {
                        // SAFETY: node is a live RelabelType.
                        unsafe { sift_pg_sys::pg_relabel_arg(node as *const _) as u64 }
                    }
                    11 => u64_p(read::null_arg(p_u64::<c_void>(node))),
                    13 => u64_p(read::boolean_arg(p_u64::<c_void>(node))),
                    21 => read::phv_expr(p_u64::<c_void>(node)),
                    25 => read::cte_query(p_u64::<c_void>(node)),
                    33 => read::coerceio_arg(p_u64::<c_void>(node)),
                    36 => read::fieldselect_arg(p_u64::<c_void>(node)),
                    42 => read::rinfo_clause(p_u64::<c_void>(node)),
                    _ => read::collate_arg(p_u64::<c_void>(node)),
                };
                return deep_walk_rs(child, next, cx);
            }
            3 => {
                return walk_list_rs(u64_p(read::from_list(p_u64::<c_void>(node))), next, cx)
                    || deep_walk_rs(u64_p(read::from_quals(p_u64::<c_void>(node))), next, cx);
            }
            4 | 15 | 31 => {
                let kids = match ast {
                    4 => [
                        (u64_p(read::join_left(p_u64::<c_void>(node)))),
                        (u64_p(read::join_right(p_u64::<c_void>(node)))),
                        (u64_p(read::join_quals(p_u64::<c_void>(node)))),
                    ],
                    15 => [
                        (u64_p(read::sublink_test(p_u64::<c_void>(node)))),
                        (u64_p(read::sublink_select(p_u64::<c_void>(node)))),
                        0,
                    ],
                    _ => [
                        (read::casewhen_expr(p_u64::<c_void>(node))),
                        (read::casewhen_result(p_u64::<c_void>(node))),
                        0,
                    ],
                };
                return kids.into_iter().any(|k| deep_walk_rs(k, next, cx));
            }
            29 => {
                return walk_list_rs(read::winfunc_args(p_u64::<c_void>(node)), next, cx)
                    || deep_walk_rs(read::winfunc_aggfilter(p_u64::<c_void>(node)), next, cx);
            }
            30 => {
                return deep_walk_rs(read::case_arg(p_u64::<c_void>(node)), next, cx)
                    || walk_list_rs(read::case_args(p_u64::<c_void>(node)), next, cx)
                    || deep_walk_rs(read::case_defresult(p_u64::<c_void>(node)), next, cx);
            }
            17 => {
                let lists = [
                    (u64_p(read::agg_directargs(p_u64::<c_void>(node)))),
                    (u64_p(read::agg_args(p_u64::<c_void>(node)))),
                    (u64_p(read::agg_order(p_u64::<c_void>(node)))),
                    (u64_p(read::agg_distinct(p_u64::<c_void>(node)))),
                ];
                return lists.into_iter().any(|l| walk_list_rs(l, next, cx))
                    || deep_walk_rs(u64_p(read::agg_filter(p_u64::<c_void>(node))), next, cx);
            }
            _ => {}
        }
    }
    let mut cb = |n: u64| cx.v.visit(n);
    deep_expr_fallback(node, cx.skip_const_list, cx.target, &mut cb, &mut cx.err)
}

/// Pure-Rust equivalent of PostgreSQL `query_tree_walker_impl` + `range_table_walker_impl`
/// for `CMD_SELECT` queries without `GROUP` RTEs (falling back to C for DML/DDL/GROUP RTE).
fn walk_query_rs<V: WalkVisitor>(q: u64, flags: i32, cx: &mut DeepWalkState<V>) -> Option<bool> {
    use crate::plan::consts::{
        QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES_INT, QTW_IGNORE_JOINALIASES_INT,
        QTW_IGNORE_RANGE_TABLE_INT, QTW_IGNORE_RT_SUBQUERIES_INT,
    };
    use crate::plan::host::client::{fd_get, ptr_list_slice, read};
    use crate::plan::host::fields::FD_QUERY_HASGROUPRTE;

    const QTW_EXAMINE_RTES_AFTER: i32 = 0x20;
    const QTW_EXAMINE_SORTGROUP: i32 = 0x80;
    const QTW_IGNORE_GROUPEXPRS: i32 = 0x100;

    let qp = p_u64::<c_void>(q);
    if read::query_command_type(qp) != 1 {
        return None;
    }
    if fd_get(qp, FD_QUERY_HASGROUPRTE) != 0 && (flags & QTW_IGNORE_GROUPEXPRS) == 0 {
        return None;
    }

    macro_rules! walk {
        ($n:expr) => {{
            let child = $n;
            if child != 0 && deep_walk_rs(child, 1, cx) {
                return Some(true);
            }
        }};
    }

    walk!(u64_p(read::query_target_list(p_u64::<c_void>(q))));
    walk!(u64_p(read::query_jointree(p_u64::<c_void>(q))));
    walk!(u64_p(read::query_set_operations(p_u64::<c_void>(q))));
    walk!(u64_p(read::query_having_qual(p_u64::<c_void>(q))));
    walk!(u64_p(read::query_limit_offset(p_u64::<c_void>(q))));
    walk!(u64_p(read::query_limit_count(p_u64::<c_void>(q))));
    walk!(u64_p(read::query_window_clause(p_u64::<c_void>(q))));
    if (flags & QTW_EXAMINE_SORTGROUP) != 0 {
        walk!(crate::plan::host::client::fd_get(
            qp,
            crate::plan::host::fields::FD_QUERY_DISTINCTCLAUSE
        ));
        walk!(crate::plan::host::client::fd_get(
            qp,
            crate::plan::host::fields::FD_QUERY_GROUPCLAUSE
        ));
        walk!(crate::plan::host::client::fd_get(
            qp,
            crate::plan::host::fields::FD_QUERY_SORTCLAUSE
        ));
    }
    if (flags & QTW_IGNORE_CTE_SUBQUERIES_INT) == 0 {
        walk!(crate::plan::host::client::fd_get(
            qp,
            crate::plan::host::fields::FD_QUERY_CTELIST
        ));
    }
    if (flags & QTW_IGNORE_RANGE_TABLE_INT) == 0 {
        for &rte in ptr_list_slice(read::query_rtable(qp).cast_const()) {
            if rte == 0 {
                continue;
            }
            if (flags & QTW_EXAMINE_RTES_BEFORE) != 0 {
                match cx.v.visit(rte) {
                    Ok(WalkCtrl::Stop) => return Some(true),
                    Ok(_) => {}
                    Err(e) => {
                        cx.err = Some(e);
                        return Some(true);
                    }
                }
            }
            match read::rte_kind(p_u64::<c_void>(rte)) {
                0 => walk!(u64_p(read::rte_tablesample(p_u64::<c_void>(rte)))),
                1 => {
                    if (flags & QTW_IGNORE_RT_SUBQUERIES_INT) == 0 {
                        walk!(crate::plan::host::client::fd_get(
                            rte as usize as *mut c_void,
                            crate::plan::host::fields::FD_RANGETBLENTRY_SUBQUERY
                        ));
                    }
                }
                2 => {
                    if (flags & QTW_IGNORE_JOINALIASES_INT) == 0 {
                        walk!(crate::plan::host::client::fd_get(
                            rte as usize as *mut c_void,
                            crate::plan::host::fields::FD_RANGETBLENTRY_JOINALIASVARS
                        ));
                    }
                }
                3 => walk!(u64_p(read::rte_functions(p_u64::<c_void>(rte)))),
                4 => walk!(read::rte_tablefunc(p_u64::<c_void>(rte))),
                5 => walk!(u64_p(read::rte_values_lists(p_u64::<c_void>(rte)))),
                _ => {}
            }
            walk!(crate::plan::host::client::fd_get(
                rte as usize as *mut c_void,
                crate::plan::host::fields::FD_RANGETBLENTRY_SECURITYQUALS
            ));
            if (flags & QTW_EXAMINE_RTES_AFTER) != 0 {
                match cx.v.visit(rte) {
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
    node: u64,
    flags: i32,
    target: u64,
    skip_const_list: bool,
    f: WalkFn<'_>,
) -> Result<bool, SiftError> {
    let mut dcx = DynVisitor { f, err: None };
    let hit = pg::deep_query(
        p_u64(node),
        visit_dyn as *mut c_void,
        (&raw mut dcx).cast(),
        skip_const_list,
        target,
        flags,
    )?;
    match dcx.err {
        Some(e) => Err(e),
        None => Ok(hit != 0),
    }
}

/// Runs a monomorphized `WalkVisitor` over an expression or query tree with a single
/// outer `catch_unwind` covering any C walker fallback.
#[inline]
pub(crate) fn deep_walk_with<V: WalkVisitor>(
    node: u64,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    visitor: V,
) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    let (_, tags, invalid_tag) = sift_pg_sys::pg_ap_tables();
    let mut cx = DeepWalkState {
        v: visitor,
        target,
        skip_const_list,
        tags_ptr: tags.as_ptr(),
        tags_len: tags.len(),
        invalid_tag,
        err: None,
    };
    let res = catch_unwind(AssertUnwindSafe(|| -> Result<bool, SiftError> {
        let Some(flags) = flags else {
            let hit = deep_walk_rs(node, 0, &mut cx);
            return match cx.err {
                Some(e) => Err(e),
                None => Ok(hit),
            };
        };
        if let Some(hit) = walk_query_rs(node, flags, &mut cx) {
            return match cx.err {
                Some(e) => Err(e),
                None => Ok(hit),
            };
        }
        let mut cb = |n: u64| cx.v.visit(n);
        deep_query_fallback(node, flags, target, skip_const_list, &mut cb)
    }));
    match res {
        Ok(out) => out,
        Err(panic) => resume_unwind(panic),
    }
}

fn deep_walk_dyn(
    node: u64,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: WalkFn<'_>,
) -> Result<bool, SiftError> {
    deep_walk_with(node, flags, target, skip_const_list, f)
}

/// Runs `f` over a tree: pure Rust for expression trees and SELECT queries,
/// falling back to C `SIFT_HOST_TRY` only for DML/DDL queries or rare node tags.
#[inline]
pub(crate) fn deep_walk<F>(
    node: *mut c_void,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    deep_walk_dyn(u64_p(node), flags, target, skip_const_list, f)
}

struct MutVisitor<'a, F> {
    f: &'a mut F,
    err: Option<SiftError>,
}

/// # Safety
/// `cx` must be the `MutVisitor<F>` that `deep_mutate` handed to the C mutator.
unsafe extern "C-unwind" fn mut_visit<F>(
    node: *mut c_void,
    cx: *mut c_void,
    repl_out: *mut *mut c_void,
) -> u32
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
{
    // SAFETY: caller contract; the mutator never re-enters the same `MutVisitor`.
    let cx = unsafe { &mut *cx.cast::<MutVisitor<'_, F>>() };
    match (cx.f)(u64_p(node)) {
        Ok(None) => 0,
        Ok(Some(r)) => {
            // SAFETY: `repl_out` is a valid stack pointer from `ap_deep_mut_cb`.
            unsafe { *repl_out = p_u64(r) };
            1
        }
        Err(e) => {
            cx.err = Some(e);
            2
        }
    }
}

pub(crate) fn deep_mutate<F>(
    node: *mut core::ffi::c_void,
    is_query: bool,
    flags: i32,
    f: &mut F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
{
    if node.is_null() {
        return Ok(0);
    }
    let mut cx = MutVisitor { f, err: None };
    let out = match catch_unwind(AssertUnwindSafe(|| {
        pg::deep_mutate(
            node as *mut _,
            is_query,
            flags,
            mut_visit::<F> as *mut c_void,
            (&raw mut cx).cast(),
        )
    })) {
        Ok(res) => res?,
        Err(panic) => resume_unwind(panic),
    };
    match cx.err {
        Some(e) => Err(e),
        None => Ok(u64_p(out)),
    }
}
