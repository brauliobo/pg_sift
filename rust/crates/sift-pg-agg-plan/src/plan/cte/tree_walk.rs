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

    #[inline(always)]
    fn visit_tagged(&mut self, node: u64, _ast: u8) -> Result<WalkCtrl, SiftError> {
        self.visit(node)
    }
}

struct FnVisitor<'a, F>(&'a mut F);

impl<F> WalkVisitor for FnVisitor<'_, F>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    #[inline(always)]
    fn visit(&mut self, node: u64) -> Result<WalkCtrl, SiftError> {
        (self.0)(node)
    }
}

type WalkFn<'a> = &'a mut dyn FnMut(u64) -> Result<WalkCtrl, SiftError>;

struct DynVisitor<'a> {
    f: WalkFn<'a>,
    err: Option<SiftError>,
}

struct DeepWalkState<V> {
    v: V,
    target: u64,
    target_ast: u8,
    skip_const_list: bool,
    tags_ptr: *const [u8; 3],
    tags_len: usize,
    layout: &'static sift_pg_sys::SiftPgLayout,
    rewrite_codes: &'static [u8; 1024],
    err: Option<SiftError>,
}

impl<V> DeepWalkState<V> {
    #[inline(always)]
    fn node_ast(&self, node: u64) -> (i32, u8) {
        // SAFETY: `node` is a live PostgreSQL `Node` whose first field is `NodeTag` (`i32`).
        let raw = unsafe { core::ptr::read_unaligned(node as *const i32) };
        let idx = raw as usize;
        let ast = if idx < self.tags_len {
            // SAFETY: `idx < self.tags_len` and `self.tags_ptr` points to the static PG tag table.
            unsafe { (*self.tags_ptr.add(idx))[0] }
        } else {
            0
        };
        (raw, ast)
    }

    #[inline(always)]
    fn read_u64(&self, node: u64, off: usize) -> u64 {
        // SAFETY: `node` is non-zero and `off` is a valid pointer/u64 field offset from `sift_pg_layout`.
        unsafe { core::ptr::read_unaligned((node as *const u8).add(off).cast::<u64>()) }
    }
}

/// # Safety
/// `cx` must be the `DynVisitor` that `deep_expr_fallback` or `deep_walk_with` handed to C.
unsafe extern "C-unwind" fn visit_dyn(
    node: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
) -> u32 {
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
    let res = match catch_unwind(AssertUnwindSafe(|| {
        pg::deep_expr_children(
            node as *mut _,
            visit_dyn as *mut sift_abi::PgNode,
            (&raw mut dcx).cast(),
            skip_const_list,
            target,
        )
    })) {
        Ok(r) => r,
        Err(panic) => resume_unwind(panic),
    };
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
    // SAFETY: `list` is a live PostgreSQL `List` and `cx.layout` holds its field offsets.
    let (len, elems) = unsafe {
        let base = list as *const u8;
        let len = core::ptr::read_unaligned(base.add(cx.layout.list_length).cast::<i32>());
        if len <= 0 {
            return false;
        }
        let elems =
            core::ptr::read_unaligned(base.add(cx.layout.list_elements).cast::<*const u64>());
        (len as usize, elems)
    };
    for i in 0..len {
        // SAFETY: `i < len` within the live PostgreSQL `List` element array.
        let item = unsafe { *elems.add(i) };
        if item != 0 && deep_walk_rs(item, depth, cx) {
            return true;
        }
    }
    false
}

/// Runs `cx.v` over an expression tree directly in Rust for all common AST nodes,
/// reading direct `sift_pg_sys` compile-time struct offsets with no `catch_unwind`
/// inside the recursion (the single outer `catch_unwind` lives in `deep_walk_with`).
fn deep_walk_rs<V: WalkVisitor>(mut node: u64, mut depth: u32, cx: &mut DeepWalkState<V>) -> bool {
    loop {
        if node == 0 {
            return false;
        }
        let (raw_tag, ast) = cx.node_ast(node);
        if ast == 46
            && cx.skip_const_list
            && crate::plan::host::rewrite::throwing::is_const_list(node as *mut _)
        {
            return false;
        }
        let should_visit = if cx.target == 0 || ast == NK_QUERY || ast == NK_RTE {
            true
        } else if cx.target_ast != 0 {
            ast == cx.target_ast
        } else {
            let idx = raw_tag as usize;
            let code = if idx < 1024 {
                // SAFETY: `idx < 1024 == cx.rewrite_codes.len()`.
                unsafe { *cx.rewrite_codes.as_ptr().add(idx) }
            } else {
                0
            };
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
            let l = cx.layout;
            node = match ast {
                2 | 6 | 7 | 8 | 32 | 41 | 43 | 52 | 53 | 54 | 55 | 56 | 57 | 60 | 61 | 62 | 64 => {
                    return false;
                }
                20 => return walk_list_rs(node, next, cx),
                9 | 38 | 39 => return walk_list_rs(cx.read_u64(node, l.op_args), next, cx),
                10 => return walk_list_rs(cx.read_u64(node, l.func_args), next, cx),
                12 => return walk_list_rs(cx.read_u64(node, l.bool_args), next, cx),
                14 => return walk_list_rs(cx.read_u64(node, l.saop_args), next, cx),
                18 => return walk_list_rs(cx.read_u64(node, l.coalesce_args), next, cx),
                22 => return walk_list_rs(cx.read_u64(node, l.grouping_args), next, cx),
                46 => return walk_list_rs(cx.read_u64(node, l.array_elements), next, cx),
                51 => return walk_list_rs(cx.read_u64(node, l.row_args), next, cx),
                19 => cx.read_u64(node, l.tle_expr),
                16 => cx.read_u64(node, l.relabel_arg),
                11 => cx.read_u64(node, l.null_arg),
                13 => cx.read_u64(node, l.boolean_arg),
                21 => cx.read_u64(node, l.phv_expr),
                25 => cx.read_u64(node, l.cte_query),
                33 => cx.read_u64(node, l.coerceio_arg),
                36 => cx.read_u64(node, l.fieldselect_arg),
                42 => cx.read_u64(node, l.rinfo_clause),
                50 => cx.read_u64(node, l.collate_arg),
                5 | 26 | 27 | 28 | 63 => {
                    let Some((lists, nodes)) =
                        crate::plan::host::client::extra_expr_children(p_u64(node), ast)
                    else {
                        break;
                    };
                    if walk_list_rs(lists[0], next, cx)
                        || walk_list_rs(lists[1], next, cx)
                        || deep_walk_rs(nodes[0], next, cx)
                    {
                        return true;
                    }
                    nodes[1]
                }
                3 | 15 | 29 | 31 => {
                    let (first_off, tail_off, first_is_list) = match ast {
                        3 => (l.from_list, l.from_quals, true),
                        29 => (l.winfunc_args, l.winfunc_aggfilter, true),
                        15 => (l.sublink_test, l.sublink_select, false),
                        _ => (l.casewhen_expr, l.casewhen_result, false),
                    };
                    let first = cx.read_u64(node, first_off);
                    let hit = if first_is_list {
                        walk_list_rs(first, next, cx)
                    } else {
                        deep_walk_rs(first, next, cx)
                    };
                    if hit {
                        return true;
                    }
                    cx.read_u64(node, tail_off)
                }
                4 | 30 => {
                    let (a_off, b_off, tail_off, b_is_list) = if ast == 4 {
                        (l.join_left, l.join_right, l.join_quals, false)
                    } else {
                        (l.case_arg, l.case_args, l.case_defresult, true)
                    };
                    if deep_walk_rs(cx.read_u64(node, a_off), next, cx) {
                        return true;
                    }
                    let b = cx.read_u64(node, b_off);
                    if if b_is_list {
                        walk_list_rs(b, next, cx)
                    } else {
                        deep_walk_rs(b, next, cx)
                    } {
                        return true;
                    }
                    cx.read_u64(node, tail_off)
                }
                17 => {
                    for off in [l.agg_directargs, l.agg_args, l.agg_order, l.agg_distinct] {
                        if walk_list_rs(cx.read_u64(node, off), next, cx) {
                            return true;
                        }
                    }
                    cx.read_u64(node, l.agg_filter)
                }
                _ => break,
            };
            depth = next;
            continue;
        }
        break;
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
    use crate::plan::host::fields::FD_RANGETBLENTRY_GROUPEXPRS;

    const QTW_EXAMINE_RTES_AFTER: i32 = 0x20;
    const QTW_EXAMINE_SORTGROUP: i32 = 0x80;
    const QTW_IGNORE_GROUPEXPRS: i32 = 0x100;

    let qp = p_u64::<c_void>(q);
    if read::query_command_type(qp) != 1 {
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

    walk!(u64_p(read::query_target_list(qp)));
    walk!(u64_p(read::query_jointree(qp)));
    walk!(u64_p(read::query_set_operations(qp)));
    walk!(u64_p(read::query_having_qual(qp)));
    walk!(u64_p(read::query_limit_offset(qp)));
    walk!(u64_p(read::query_limit_count(qp)));
    walk!(u64_p(read::query_window_clause(qp)));
    if (flags & QTW_EXAMINE_SORTGROUP) != 0 {
        walk!(u64_p(read::query_distinct_clause(qp)));
        walk!(u64_p(read::query_group_clause(qp)));
        walk!(u64_p(read::query_sort_clause(qp)));
    }
    if (flags & QTW_IGNORE_CTE_SUBQUERIES_INT) == 0 {
        walk!(u64_p(read::query_cte_list(qp)));
    }
    if (flags & QTW_IGNORE_RANGE_TABLE_INT) == 0 {
        let rte_group = sift_pg_sys::pg_layout().sift_rte_group;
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
            let rp = p_u64::<c_void>(rte);
            match read::rte_kind(rp) as i32 {
                0 => walk!(u64_p(read::rte_tablesample(rp))),
                1 => {
                    if (flags & QTW_IGNORE_RT_SUBQUERIES_INT) == 0 {
                        walk!(u64_p(read::rte_subquery(rp)));
                    }
                }
                2 => {
                    if (flags & QTW_IGNORE_JOINALIASES_INT) == 0 {
                        walk!(u64_p(read::rte_joinaliasvars(rp)));
                    }
                }
                3 => walk!(u64_p(read::rte_functions(rp))),
                4 => walk!(read::rte_tablefunc(rp)),
                5 => walk!(u64_p(read::rte_values_lists(rp))),
                k if k == rte_group => {
                    if (flags & QTW_IGNORE_GROUPEXPRS) == 0 {
                        walk!(fd_get(rp.cast_const().cast(), FD_RANGETBLENTRY_GROUPEXPRS));
                    }
                }
                _ => {}
            }
            walk!(u64_p(read::rte_security_quals(rp)));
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
    let hit = match catch_unwind(AssertUnwindSafe(|| {
        pg::deep_query(
            p_u64(node),
            visit_dyn as *mut sift_abi::PgNode,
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

/// Runs a monomorphized `WalkVisitor` over an expression or query tree with a single
/// outer `catch_unwind` covering any C walker fallback.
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
    let target_ast = match target {
        1 => 1,   // Query
        10 => 6,  // Var
        26 => 15, // SubLink
        28 => 17, // Aggref
        29 => 29, // WindowFunc
        31 => 21, // PlaceHolderVar
        _ => 0,
    };
    let (_, tags, _) = sift_pg_sys::pg_ap_tables();
    let mut cx = DeepWalkState {
        v: visitor,
        target,
        target_ast,
        skip_const_list,
        tags_ptr: tags.as_ptr(),
        tags_len: tags.len(),
        layout: sift_pg_sys::pg_layout(),
        rewrite_codes: sift_pg_sys::pg_rewrite_codes(),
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
    let mut cb = |n: u64| cx.v.visit(n);
    deep_query_fallback(node, flags, target, skip_const_list, &mut cb)
}

/// Runs `f` over a tree: pure Rust for expression trees and SELECT queries,
/// falling back to C `SIFT_HOST_TRY` only for DML/DDL queries or rare node tags.
#[inline]
pub(crate) fn deep_walk<F>(
    node: *mut sift_abi::PgNode,
    flags: Option<i32>,
    target: u64,
    skip_const_list: bool,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    deep_walk_with(u64_p(node), flags, target, skip_const_list, FnVisitor(f))
}

struct MutVisitor<'a, F> {
    f: &'a mut F,
    err: Option<SiftError>,
}

/// # Safety
/// `cx` must be the `MutVisitor<F>` that `deep_mutate` handed to the C mutator.
unsafe extern "C-unwind" fn mut_visit<F>(
    node: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
    repl_out: *mut *mut sift_abi::PgNode,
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
    node: *mut sift_abi::PgNode,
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
            mut_visit::<F> as *mut sift_abi::PgNode,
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
