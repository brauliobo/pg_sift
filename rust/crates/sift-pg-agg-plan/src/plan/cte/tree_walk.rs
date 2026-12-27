//! Fast expression/query tree walkers and single-frame mutators for CTE planning.

#![cfg(feature = "host-pg")]

use crate::plan::cte::leaf::{NK_QUERY, NK_RTE};
use crate::plan::host::pg;
use core::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use sift_host::SiftError;
use sift_pg_sys::ApField;

/// What a `walk_expr` visitor answers per node (`AP_WALK_*` in `agg_plan_pg_ast.c`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WalkCtrl {
    Recurse,
    Skip,
    Stop,
}

type WalkFn<'a> = &'a mut dyn FnMut(u64) -> Result<WalkCtrl, SiftError>;

struct DynVisitor<'a> {
    f: WalkFn<'a>,
    err: Option<SiftError>,
}

struct DeepWalkState<'a> {
    f: WalkFn<'a>,
    target: u64,
    skip_const_list: bool,
    fields: &'static [ApField],
    tags: &'static [[u8; 3]],
    invalid_tag: u8,
    err: Option<SiftError>,
}

impl DeepWalkState<'_> {
    #[inline(always)]
    fn node_ast(&self, node: u64) -> (i32, u8) {
        // SAFETY: `node` is a live PostgreSQL `Node` whose first field is `NodeTag` (`i32`).
        let raw = unsafe { *(node as *const i32) };
        let ast = self.tags.get(raw as usize).map_or(0, |entry| entry[0]);
        (raw, if ast == 0 { self.invalid_tag } else { ast })
    }

    #[inline(always)]
    fn fd_ptr(&self, np: *const c_void, id: u16) -> u64 {
        let Some(field) = self.fields.get(usize::from(id)).copied() else {
            return 0;
        };
        // SAFETY: all `FD_*` child links in `deep_walk_rs` are 8-byte pointers.
        unsafe { field.read_ptr(np) }
    }
}

/// # Safety
/// `cx` must be the `DynVisitor` that `deep_walk_dyn` handed to the C walker.
unsafe extern "C-unwind" fn visit_dyn(node: *mut c_void, cx: *mut c_void) -> u32 {
    // SAFETY: caller contract; the walker never re-enters the same `DynVisitor`.
    let cx = unsafe { &mut *cx.cast::<DynVisitor<'_>>() };
    match (cx.f)(node as usize as u64) {
        Ok(ctrl) => ctrl as u32,
        Err(e) => {
            cx.err = Some(e);
            WalkCtrl::Stop as u32
        }
    }
}

#[inline]
fn walk_list_rs(list: u64, depth: u32, cx: &mut DeepWalkState<'_>) -> bool {
    if list == 0 {
        return false;
    }
    for &item in crate::plan::host::client::ptr_list_slice(list as *const _) {
        if item != 0 && deep_walk_rs(item, depth, cx) {
            return true;
        }
    }
    false
}

/// Runs `cx.f` over an expression tree directly in Rust for all common AST nodes,
/// returning `bool` in a register (storing any error in `cx.err`) and reading `node_tags`
/// once per node. Falls back to C `expression_tree_walker` only for rare tags or depth > 64.
fn deep_walk_rs(node: u64, depth: u32, cx: &mut DeepWalkState<'_>) -> bool {
    use crate::plan::host::client::read;
    use crate::plan::host::fields::*;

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
        match (cx.f)(node) {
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
        let np = node as *const c_void;
        match ast {
            2 | 6 | 7 | 8 | 32 | 41 | 60 | 61 | 62 => return false,
            20 => return walk_list_rs(node, next, cx),
            9 | 38 | 39 => return walk_list_rs(read::op_args(node), next, cx),
            10 => return walk_list_rs(read::func_args(node), next, cx),
            12 => return walk_list_rs(read::bool_args(node), next, cx),
            19 => return deep_walk_rs(read::tle_expr(node), next, cx),
            16 => {
                // SAFETY: node is a live RelabelType.
                let arg = unsafe { sift_pg_sys::pg_relabel_arg(node as *const _) as u64 };
                return deep_walk_rs(arg, next, cx);
            }
            11 => return deep_walk_rs(read::null_arg(node), next, cx),
            13 => return deep_walk_rs(read::boolean_arg(node), next, cx),
            3 => {
                return walk_list_rs(read::from_list(node), next, cx)
                    || deep_walk_rs(read::from_quals(node), next, cx);
            }
            4 => {
                return deep_walk_rs(read::join_left(node), next, cx)
                    || deep_walk_rs(read::join_right(node), next, cx)
                    || deep_walk_rs(read::join_quals(node), next, cx);
            }
            15 => {
                return deep_walk_rs(read::sublink_test(node), next, cx)
                    || deep_walk_rs(read::sublink_select(node), next, cx);
            }
            14 => {
                return walk_list_rs(
                    cx.fd_ptr(np, crate::plan::cte::leaf::FD_SCALAR_ARR_ARGS),
                    next,
                    cx,
                );
            }
            18 => return walk_list_rs(cx.fd_ptr(np, FD_COALESCEEXPR_ARGS), next, cx),
            21 => return deep_walk_rs(cx.fd_ptr(np, FD_PLACEHOLDERVAR_PHEXPR), next, cx),
            22 => return walk_list_rs(cx.fd_ptr(np, FD_GROUPINGFUNC_ARGS), next, cx),
            25 => return deep_walk_rs(cx.fd_ptr(np, FD_COMMONTABLEEXPR_CTEQUERY), next, cx),
            29 => {
                return walk_list_rs(cx.fd_ptr(np, FD_WINDOWFUNC_ARGS), next, cx)
                    || deep_walk_rs(cx.fd_ptr(np, FD_WINDOWFUNC_AGGFILTER), next, cx);
            }
            30 => {
                return deep_walk_rs(cx.fd_ptr(np, FD_CASEEXPR_ARG), next, cx)
                    || walk_list_rs(cx.fd_ptr(np, FD_CASEEXPR_ARGS), next, cx)
                    || deep_walk_rs(cx.fd_ptr(np, FD_CASEEXPR_DEFRESULT), next, cx);
            }
            31 => {
                return deep_walk_rs(cx.fd_ptr(np, FD_CASEWHEN_EXPR), next, cx)
                    || deep_walk_rs(cx.fd_ptr(np, FD_CASEWHEN_RESULT), next, cx);
            }
            33 => return deep_walk_rs(cx.fd_ptr(np, FD_COERCEVIAIO_ARG), next, cx),
            36 => return deep_walk_rs(cx.fd_ptr(np, FD_FIELDSELECT_ARG), next, cx),
            42 => return deep_walk_rs(cx.fd_ptr(np, FD_RESTRICTINFO_CLAUSE), next, cx),
            46 => return walk_list_rs(read::array_elements(node), next, cx),
            50 => return deep_walk_rs(cx.fd_ptr(np, FD_COLLATEEXPR_ARG), next, cx),
            51 => return walk_list_rs(cx.fd_ptr(np, FD_ROWEXPR_ARGS), next, cx),
            17 => {
                return walk_list_rs(read::agg_directargs(node), next, cx)
                    || walk_list_rs(read::agg_args(node), next, cx)
                    || walk_list_rs(read::agg_order(node), next, cx)
                    || walk_list_rs(read::agg_distinct(node), next, cx)
                    || deep_walk_rs(read::agg_filter(node), next, cx);
            }
            _ => {}
        }
    }
    let mut dcx = DynVisitor { f: cx.f, err: None };
    let res = catch_unwind(AssertUnwindSafe(|| {
        pg::deep_expr_children(
            node as *mut _,
            visit_dyn as *mut c_void,
            (&raw mut dcx).cast(),
            cx.skip_const_list,
            cx.target,
        )
    }));
    let hit = match res {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            cx.err = Some(e);
            return true;
        }
        Err(panic) => resume_unwind(panic),
    };
    if let Some(e) = dcx.err {
        cx.err = Some(e);
        return true;
    }
    hit != 0
}

/// Pure-Rust equivalent of PostgreSQL `query_tree_walker_impl` + `range_table_walker_impl`
/// for `CMD_SELECT` queries without `GROUP` RTEs (falling back to C for DML/DDL/GROUP RTE).
fn walk_query_rs(q: u64, flags: i32, cx: &mut DeepWalkState<'_>) -> Option<bool> {
    use crate::plan::consts::{
        QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_CTE_SUBQUERIES_INT, QTW_IGNORE_JOINALIASES_INT,
        QTW_IGNORE_RANGE_TABLE_INT, QTW_IGNORE_RT_SUBQUERIES_INT,
    };
    use crate::plan::host::client::{fd_get, ptr_list_slice, read};
    use crate::plan::host::fields::{FD_QUERY_HASGROUPRTE, FD_RANGETBLENTRY_TABLEFUNC};

    const QTW_EXAMINE_RTES_AFTER: i32 = 0x20;
    const QTW_EXAMINE_SORTGROUP: i32 = 0x80;
    const QTW_IGNORE_GROUPEXPRS: i32 = 0x100;

    if read::query_command_type(q) != 1 {
        return None;
    }
    if fd_get(q as *const _, FD_QUERY_HASGROUPRTE) != 0 && (flags & QTW_IGNORE_GROUPEXPRS) == 0 {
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

    walk!(read::query_target_list(q));
    walk!(read::query_jointree(q));
    walk!(read::query_set_operations(q));
    walk!(read::query_having_qual(q));
    walk!(read::query_limit_offset(q));
    walk!(read::query_limit_count(q));
    walk!(read::query_window_clause(q));
    if (flags & QTW_EXAMINE_SORTGROUP) != 0 {
        walk!(read::query_distinct_clause(q));
        walk!(read::query_group_clause(q));
        walk!(read::query_sort_clause(q));
    }
    if (flags & QTW_IGNORE_CTE_SUBQUERIES_INT) == 0 {
        walk!(read::query_cte_list(q));
    }
    if (flags & QTW_IGNORE_RANGE_TABLE_INT) == 0 {
        for &rte in ptr_list_slice(read::query_rtable(q) as *const _) {
            if rte == 0 {
                continue;
            }
            if (flags & QTW_EXAMINE_RTES_BEFORE) != 0 {
                match (cx.f)(rte) {
                    Ok(WalkCtrl::Stop) => return Some(true),
                    Ok(_) => {}
                    Err(e) => {
                        cx.err = Some(e);
                        return Some(true);
                    }
                }
            }
            match read::rte_kind(rte) {
                0 => walk!(read::rte_tablesample(rte)),
                1 => {
                    if (flags & QTW_IGNORE_RT_SUBQUERIES_INT) == 0 {
                        walk!(read::rte_subquery(rte));
                    }
                }
                2 => {
                    if (flags & QTW_IGNORE_JOINALIASES_INT) == 0 {
                        walk!(read::rte_joinaliasvars(rte));
                    }
                }
                3 => walk!(read::rte_functions(rte)),
                4 => walk!(cx.fd_ptr(rte as *const _, FD_RANGETBLENTRY_TABLEFUNC)),
                5 => walk!(read::rte_values_lists(rte)),
                _ => {}
            }
            walk!(read::rte_security_quals(rte));
            if (flags & QTW_EXAMINE_RTES_AFTER) != 0 {
                match (cx.f)(rte) {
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

fn deep_walk_dyn(
    node: u64,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: WalkFn<'_>,
) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    let (fields, tags, invalid_tag) = sift_pg_sys::pg_ap_tables();
    let mut cx = DeepWalkState {
        f,
        target,
        skip_const_list,
        fields,
        tags,
        invalid_tag,
        err: None,
    };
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
    let mut dcx = DynVisitor { f: cx.f, err: None };
    let hit = match catch_unwind(AssertUnwindSafe(|| {
        pg::deep_query(
            node as *mut _,
            visit_dyn as *mut c_void,
            (&raw mut dcx).cast(),
            skip_const_list,
            target,
            flags,
        )
    })) {
        Ok(res) => res?,
        Err(panic) => resume_unwind(panic),
    };
    match dcx.err {
        Some(e) => Err(e),
        None => Ok(hit != 0),
    }
}

/// Runs `f` over a tree: pure Rust for expression trees and SELECT queries,
/// falling back to C `SIFT_HOST_TRY` only for DML/DDL queries or rare node tags.
#[inline]
pub(crate) fn deep_walk<F>(
    node: u64,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    deep_walk_dyn(node, flags, target, skip_const_list, f)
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
    match (cx.f)(node as usize as u64) {
        Ok(None) => 0,
        Ok(Some(r)) => {
            // SAFETY: `repl_out` is a valid stack pointer from `ap_deep_mut_cb`.
            unsafe { *repl_out = r as usize as *mut c_void };
            1
        }
        Err(e) => {
            cx.err = Some(e);
            2
        }
    }
}

pub(crate) fn deep_mutate<F>(
    node: u64,
    is_query: bool,
    flags: i32,
    f: &mut F,
) -> Result<u64, SiftError>
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
{
    if node == 0 {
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
        None => Ok(out as usize as u64),
    }
}
