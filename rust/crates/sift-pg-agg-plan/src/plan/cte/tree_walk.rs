//! Fast expression/query tree walkers and single-frame mutators for CTE planning.

#![cfg(feature = "host-pg")]

use crate::plan::cte::leaf::{NK_QUERY, NK_RTE, node_tags};
use crate::plan::host::pg;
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

struct Visitor<'a, F> {
    f: &'a mut F,
    failed: Option<std::thread::Result<SiftError>>,
}

/// # Safety
/// `cx` must be the `Visitor<F>` that `deep_walk` handed to the C walker.
unsafe extern "C" fn visit<F>(node: *mut c_void, cx: *mut c_void) -> u32
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    // SAFETY: caller contract; the walker never re-enters the same `Visitor`.
    let cx = unsafe { &mut *cx.cast::<Visitor<'_, F>>() };
    let failed = match catch_unwind(AssertUnwindSafe(|| (cx.f)(node as usize as u64))) {
        Ok(Ok(ctrl)) => return ctrl as u32,
        Ok(Err(e)) => Ok(e),
        Err(panic) => Err(panic),
    };
    cx.failed = Some(failed);
    WalkCtrl::Stop as u32
}

/// Runs `f` over an expression tree directly in Rust for all common AST nodes,
/// falling back to C `expression_tree_walker` only for rare node tags or depth > 64.
fn deep_walk_rs<F>(
    node: u64,
    target: u64,
    skip_const_list: bool,
    depth: u32,
    f: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<WalkCtrl, SiftError>,
{
    if node == 0 {
        return Ok(false);
    }
    let (raw_tag, ast, _) = node_tags(node);
    if skip_const_list
        && raw_tag == sift_pg_base::sys::pg_layout().t_arrayexpr as u32
        && pg::ast_const_list(node as *mut _) != 0
    {
        return Ok(false);
    }
    if target == 0
        || ast == NK_QUERY
        || ast == NK_RTE
        || sift_pg_sys::pg_rewrite_tag_code(raw_tag as usize) == target
    {
        match f(node)? {
            WalkCtrl::Stop => return Ok(true),
            WalkCtrl::Skip => return Ok(false),
            WalkCtrl::Recurse => {}
        }
    }
    if depth <= 64 {
        if let Some(hit) =
            crate::plan::host::client::try_visit_expr_children(node, false, |child| {
                deep_walk_rs(child, target, skip_const_list, depth + 1, f)
            })?
        {
            return Ok(hit);
        }
    }
    let mut cx = Visitor { f, failed: None };
    let hit = pg::deep_expr_children(
        node as *mut _,
        visit::<F> as *mut c_void,
        (&raw mut cx).cast(),
        skip_const_list,
        target,
    )?;
    match cx.failed {
        Some(Ok(e)) => Err(e),
        Some(Err(panic)) => resume_unwind(panic),
        None => Ok(hit != 0),
    }
}

/// Runs `f` over a tree: pure Rust for expression trees, single `SIFT_HOST_TRY` for queries.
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
    if node == 0 {
        return Ok(false);
    }
    let Some(flags) = flags else {
        return deep_walk_rs(node, target, skip_const_list, 0, f);
    };
    let mut cx = Visitor { f, failed: None };
    let hit = pg::deep_query(
        node as *mut _,
        visit::<F> as *mut c_void,
        (&raw mut cx).cast(),
        skip_const_list,
        target,
        flags,
    )?;
    match cx.failed {
        Some(Ok(e)) => Err(e),
        Some(Err(panic)) => resume_unwind(panic),
        None => Ok(hit != 0),
    }
}

struct MutVisitor<'a, F> {
    f: &'a mut F,
    failed: Option<std::thread::Result<SiftError>>,
}

/// # Safety
/// `cx` must be the `MutVisitor<F>` that `deep_mutate` handed to the C mutator.
unsafe extern "C" fn mut_visit<F>(
    node: *mut c_void,
    cx: *mut c_void,
    repl_out: *mut *mut c_void,
) -> u32
where
    F: FnMut(u64) -> Result<Option<u64>, SiftError>,
{
    // SAFETY: caller contract; the mutator never re-enters the same `MutVisitor`.
    let cx = unsafe { &mut *cx.cast::<MutVisitor<'_, F>>() };
    let failed = match catch_unwind(AssertUnwindSafe(|| (cx.f)(node as usize as u64))) {
        Ok(Ok(None)) => return 0,
        Ok(Ok(Some(r))) => {
            // SAFETY: `repl_out` is a valid stack pointer from `ap_deep_mut_cb`.
            unsafe { *repl_out = r as usize as *mut c_void };
            return 1;
        }
        Ok(Err(e)) => Ok(e),
        Err(panic) => Err(panic),
    };
    cx.failed = Some(failed);
    2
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
    let mut cx = MutVisitor { f, failed: None };
    let out = pg::deep_mutate(
        node as *mut _,
        is_query,
        flags,
        mut_visit::<F> as *mut c_void,
        (&raw mut cx).cast(),
    )?;
    match cx.failed {
        Some(Ok(e)) => Err(e),
        Some(Err(panic)) => resume_unwind(panic),
        None => Ok(out as usize as u64),
    }
}
