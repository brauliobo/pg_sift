use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try_uninit;

/// Generic PostgreSQL host callback signature guarded by `SIFT_HOST_TRY` in C.
pub type PgOpCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Reusable thin host handle forwarding opcodes to a C `SIFT_HOST_TRY` dispatcher.
#[derive(Copy, Clone, Debug)]
pub struct PgHost {
    pub ctx: *mut c_void,
    pub cb: PgOpCb,
}

impl PgHost {
    #[inline]
    pub const fn new(ctx: *mut c_void, cb: PgOpCb) -> Self {
        Self { ctx, cb }
    }

    #[inline]
    pub fn call(&self, op: u32, a: u64, b: u64, c: i64) -> Result<u64, SiftError> {
        let mut out = 0u64;
        host_try_uninit(|eb| {
            // SAFETY: caller ensures `self.ctx` and `self.cb` stay valid for this FFI call.
            unsafe { (self.cb)(self.ctx, op, a, b, c, &mut out, eb) }
        })?;
        Ok(out)
    }

    #[inline]
    pub fn call_bool(&self, op: u32, a: u64, b: u64, c: i64) -> Result<bool, SiftError> {
        Ok(self.call(op, a, b, c)? != 0)
    }

    #[inline]
    pub fn call_i64(&self, op: u32, a: u64, b: u64, c: i64) -> Result<i64, SiftError> {
        Ok(self.call(op, a, b, c)? as i64)
    }
}

unsafe extern "C" {
    fn sift_agg_node_list(
        nodes: *const u64,
        count: c_int,
        conjunction: bool,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_agg_pg_children(
        node: u64,
        kind: c_int,
        flags: c_int,
        skip_const_list: bool,
        out: *mut u64,
        cap: c_int,
        n_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" {
    fn sift_ast_length(node: *mut c_void) -> u64;
    fn sift_ast_nth(node: *mut c_void, index: c_int) -> u64;
    fn sift_ast_equal(
        node: *mut c_void,
        other: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_copy(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_strip(node: *mut c_void) -> u64;
    fn sift_ast_type(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_typmod(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_collation(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_base_type(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_implicit(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_explicit(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_conjunction(
        node: *mut c_void,
        other: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_clauses(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_volatile(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_mutable(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_subplans(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_raises(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_quiet(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_extern_param(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_tag(node: *mut c_void) -> u64;
    fn sift_ast_var_info(node: *mut c_void) -> u64;
    fn sift_ast_var_type(node: *mut c_void) -> u64;
    fn sift_ast_var_collation(node: *mut c_void) -> u64;
    fn sift_ast_const_info(node: *mut c_void) -> u64;
    fn sift_ast_const_int(node: *mut c_void) -> u64;
    fn sift_ast_operator(node: *mut c_void) -> u64;
    fn sift_ast_op_args(node: *mut c_void) -> u64;
    fn sift_ast_op_collation(node: *mut c_void) -> u64;
    fn sift_ast_opcode(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_function(node: *mut c_void) -> u64;
    fn sift_ast_func_args(node: *mut c_void) -> u64;
    fn sift_ast_func_collation(node: *mut c_void) -> u64;
    fn sift_ast_result_type(node: *mut c_void) -> u64;
    fn sift_ast_bool_kind(node: *mut c_void) -> u64;
    fn sift_ast_bool_args(node: *mut c_void) -> u64;
    fn sift_ast_null_test(node: *mut c_void) -> u64;
    fn sift_ast_null_arg(node: *mut c_void) -> u64;
    fn sift_ast_agg_info(node: *mut c_void) -> u64;
    fn sift_ast_agg_args(node: *mut c_void) -> u64;
    fn sift_ast_agg_filter(node: *mut c_void) -> u64;
    fn sift_ast_agg_flags(node: *mut c_void) -> u64;
    fn sift_ast_case_arg(node: *mut c_void) -> u64;
    fn sift_ast_case_arms(node: *mut c_void) -> u64;
    fn sift_ast_case_default(node: *mut c_void) -> u64;
    fn sift_ast_case_type(node: *mut c_void) -> u64;
    fn sift_ast_when_expr(node: *mut c_void) -> u64;
    fn sift_ast_when_result(node: *mut c_void) -> u64;
    fn sift_ast_target_expr(node: *mut c_void) -> u64;
    fn sift_ast_target_info(node: *mut c_void) -> u64;
    fn sift_ast_param(node: *mut c_void) -> u64;
    fn sift_ast_link_type(node: *mut c_void) -> u64;
    fn sift_ast_subselect(node: *mut c_void) -> u64;
    fn sift_ast_link_test(node: *mut c_void) -> u64;
    fn sift_ast_rtable(node: *mut c_void) -> u64;
    fn sift_ast_targets(node: *mut c_void) -> u64;
    fn sift_ast_fromlist(node: *mut c_void) -> u64;
    fn sift_ast_quals(node: *mut c_void) -> u64;
    fn sift_ast_windows(node: *mut c_void) -> u64;
    fn sift_ast_distinct(node: *mut c_void) -> u64;
    fn sift_ast_sort(node: *mut c_void) -> u64;
    fn sift_ast_groups(node: *mut c_void) -> u64;
    fn sift_ast_limit(node: *mut c_void) -> u64;
    fn sift_ast_query_flags(node: *mut c_void) -> u64;
    fn sift_ast_rte(node: *mut c_void, other: u32) -> u64;
    fn sift_ast_rte_flags(node: *mut c_void, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_relid(node: *mut c_void) -> u64;
    fn sift_ast_subquery(node: *mut c_void) -> u64;
    fn sift_ast_rtindex(node: *mut c_void) -> u64;
    fn sift_ast_join_type(node: *mut c_void) -> u64;
    fn sift_ast_join_left(node: *mut c_void) -> u64;
    fn sift_ast_join_right(node: *mut c_void) -> u64;
    fn sift_ast_partition(node: *mut c_void) -> u64;
    fn sift_ast_order(node: *mut c_void) -> u64;
    fn sift_ast_frame(node: *mut c_void) -> u64;
    fn sift_ast_sort_expr(
        node: *mut c_void,
        other: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_has_sortref(id: u32, other: *mut c_void) -> u64;
    fn sift_ast_sortref(node: *mut c_void) -> u64;
    fn sift_ast_window(node: *mut c_void) -> u64;
    fn sift_ast_window_args(node: *mut c_void) -> u64;
    fn sift_ast_builtin(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_aggregate_name(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_arithmetic(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_strict(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_mergeable(id: u32, other: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_typlen(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_array_type(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_type_flags(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_byte_equal(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_image_equal(id: u32, other: u32, out: *mut u64, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_ast_type_class(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_element_type(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_commutator(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_negator(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_strategy(id: u32, other: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_deterministic(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_coalesce_args(node: *mut c_void) -> u64;
    fn sift_ast_coalesce_type(node: *mut c_void) -> u64;
    fn sift_ast_scalar_op(node: *mut c_void) -> u64;
    fn sift_ast_scalar_args(node: *mut c_void) -> u64;
    fn sift_ast_scalar_collation(node: *mut c_void) -> u64;
}

#[inline]
fn ast_result(
    call: impl FnOnce(*mut u64, *mut SiftErrBuf) -> SiftStatus,
) -> Result<u64, SiftError> {
    let mut out = 0;
    host_try_uninit(|eb| call(&mut out, eb))?;
    Ok(out)
}

#[inline]
pub fn pg_op(op: u32, a: u64, b: u64, c: i64) -> Result<u64, SiftError> {
    // SAFETY: each selector identifies the PG node type and arguments supplied by the caller.
    Ok(unsafe {
        match (op, c) {
            (1, _) => sift_ast_length(a as *mut c_void),
            (2, _) => sift_ast_nth(a as *mut c_void, c as c_int),
            (3, _) => {
                ast_result(|out, eb| sift_ast_equal(a as *mut c_void, b as *mut c_void, out, eb))?
            }
            (4, _) => ast_result(|out, eb| sift_ast_copy(a as *mut c_void, out, eb))?,
            (5, _) => sift_ast_strip(a as *mut c_void),
            (6, 0) => ast_result(|out, eb| sift_ast_type(a as *mut c_void, out, eb))?,
            (6, 1) => ast_result(|out, eb| sift_ast_typmod(a as *mut c_void, out, eb))?,
            (6, 2) => ast_result(|out, eb| sift_ast_collation(a as *mut c_void, out, eb))?,
            (6, _) => ast_result(|out, eb| sift_ast_base_type(a as u32, out, eb))?,
            (7, 0) => ast_result(|out, eb| sift_ast_implicit(a as *mut c_void, out, eb))?,
            (7, 1) => ast_result(|out, eb| sift_ast_explicit(a as *mut c_void, out, eb))?,
            (7, 2) => ast_result(|out, eb| {
                sift_ast_conjunction(a as *mut c_void, b as *mut c_void, out, eb)
            })?,
            (7, _) => ast_result(|out, eb| sift_ast_clauses(a as *mut c_void, out, eb))?,
            (8, 0) => ast_result(|out, eb| sift_ast_volatile(a as *mut c_void, out, eb))?,
            (8, 1) => ast_result(|out, eb| sift_ast_mutable(a as *mut c_void, out, eb))?,
            (8, 2) => ast_result(|out, eb| sift_ast_subplans(a as *mut c_void, out, eb))?,
            (8, 3) => ast_result(|out, eb| sift_ast_raises(a as *mut c_void, out, eb))?,
            (8, 4) => ast_result(|out, eb| sift_ast_quiet(a as *mut c_void, out, eb))?,
            (8, _) => ast_result(|out, eb| sift_ast_extern_param(a as *mut c_void, out, eb))?,
            (9, _) => sift_ast_tag(a as *mut c_void),
            (10, 0) => sift_ast_var_info(a as *mut c_void),
            (10, 1) => sift_ast_var_type(a as *mut c_void),
            (10, _) => sift_ast_var_collation(a as *mut c_void),
            (11, 0) => sift_ast_const_info(a as *mut c_void),
            (11, _) => sift_ast_const_int(a as *mut c_void),
            (12, 0) => sift_ast_operator(a as *mut c_void),
            (12, 1) => sift_ast_op_args(a as *mut c_void),
            (12, 2) => sift_ast_op_collation(a as *mut c_void),
            (12, _) => ast_result(|out, eb| sift_ast_opcode(a as *mut c_void, out, eb))?,
            (13, 0) => sift_ast_function(a as *mut c_void),
            (13, 1) => sift_ast_func_args(a as *mut c_void),
            (13, 2) => sift_ast_func_collation(a as *mut c_void),
            (13, _) => sift_ast_result_type(a as *mut c_void),
            (14, 0) => sift_ast_bool_kind(a as *mut c_void),
            (14, _) => sift_ast_bool_args(a as *mut c_void),
            (15, 0) => sift_ast_null_test(a as *mut c_void),
            (15, _) => sift_ast_null_arg(a as *mut c_void),
            (16, 0) => sift_ast_agg_info(a as *mut c_void),
            (16, 1) => sift_ast_agg_args(a as *mut c_void),
            (16, 2) => sift_ast_agg_filter(a as *mut c_void),
            (16, _) => sift_ast_agg_flags(a as *mut c_void),
            (17, 0) => sift_ast_case_arg(a as *mut c_void),
            (17, 1) => sift_ast_case_arms(a as *mut c_void),
            (17, 2) => sift_ast_case_default(a as *mut c_void),
            (17, 3) => sift_ast_case_type(a as *mut c_void),
            (17, 4) => sift_ast_when_expr(a as *mut c_void),
            (17, _) => sift_ast_when_result(a as *mut c_void),
            (18, 0) => sift_ast_target_expr(a as *mut c_void),
            (18, _) => sift_ast_target_info(a as *mut c_void),
            (19, _) => sift_ast_param(a as *mut c_void),
            (20, 0) => sift_ast_link_type(a as *mut c_void),
            (20, 1) => sift_ast_subselect(a as *mut c_void),
            (20, _) => sift_ast_link_test(a as *mut c_void),
            (21, 0) => sift_ast_rtable(a as *mut c_void),
            (21, 1) => sift_ast_targets(a as *mut c_void),
            (21, 2) => sift_ast_fromlist(a as *mut c_void),
            (21, 3) => sift_ast_quals(a as *mut c_void),
            (21, 4) => sift_ast_windows(a as *mut c_void),
            (21, 5) => sift_ast_distinct(a as *mut c_void),
            (21, 6) => sift_ast_sort(a as *mut c_void),
            (21, 7) => sift_ast_groups(a as *mut c_void),
            (21, 8) => sift_ast_limit(a as *mut c_void),
            (21, _) => sift_ast_query_flags(a as *mut c_void),
            (22, 0) => sift_ast_rte(a as *mut c_void, b as u32),
            (22, 1) => ast_result(|out, eb| sift_ast_rte_flags(a as *mut c_void, out, eb))?,
            (22, 2) => sift_ast_relid(a as *mut c_void),
            (22, _) => sift_ast_subquery(a as *mut c_void),
            (23, 0) => sift_ast_rtindex(a as *mut c_void),
            (23, 1) => sift_ast_join_type(a as *mut c_void),
            (23, 2) => sift_ast_join_left(a as *mut c_void),
            (23, _) => sift_ast_join_right(a as *mut c_void),
            (24, 0) => sift_ast_partition(a as *mut c_void),
            (24, 1) => sift_ast_order(a as *mut c_void),
            (24, 2) => sift_ast_frame(a as *mut c_void),
            (24, 3) => ast_result(|out, eb| {
                sift_ast_sort_expr(a as *mut c_void, b as *mut c_void, out, eb)
            })?,
            (24, 4) => sift_ast_has_sortref(a as u32, b as *mut c_void),
            (24, 5) => sift_ast_sortref(a as *mut c_void),
            (24, 6) => sift_ast_window(a as *mut c_void),
            (24, _) => sift_ast_window_args(a as *mut c_void),
            (25, 0) => ast_result(|out, eb| sift_ast_builtin(a as u32, out, eb))?,
            (25, 1) => ast_result(|out, eb| sift_ast_aggregate_name(a as u32, out, eb))?,
            (25, 2) => ast_result(|out, eb| sift_ast_arithmetic(a as u32, out, eb))?,
            (25, 3) => ast_result(|out, eb| sift_ast_strict(a as u32, out, eb))?,
            (25, 4) => ast_result(|out, eb| sift_ast_mergeable(a as u32, b as u32, out, eb))?,
            (25, 5) => ast_result(|out, eb| sift_ast_typlen(a as u32, out, eb))?,
            (25, 6) => ast_result(|out, eb| sift_ast_array_type(a as u32, out, eb))?,
            (25, 7) => ast_result(|out, eb| sift_ast_type_flags(a as u32, out, eb))?,
            (25, 8) => ast_result(|out, eb| sift_ast_byte_equal(a as u32, out, eb))?,
            (25, 9) => ast_result(|out, eb| sift_ast_image_equal(a as u32, b as u32, out, eb))?,
            (25, 10) => ast_result(|out, eb| sift_ast_type_class(a as u32, out, eb))?,
            (25, 11) => ast_result(|out, eb| sift_ast_element_type(a as u32, out, eb))?,
            (25, 12) => ast_result(|out, eb| sift_ast_commutator(a as u32, out, eb))?,
            (25, 13) => ast_result(|out, eb| sift_ast_negator(a as u32, out, eb))?,
            (25, 14) => ast_result(|out, eb| sift_ast_strategy(a as u32, b as u32, out, eb))?,
            (25, _) => ast_result(|out, eb| sift_ast_deterministic(a as u32, out, eb))?,
            (26, 0) => sift_ast_coalesce_args(a as *mut c_void),
            (26, _) => sift_ast_coalesce_type(a as *mut c_void),
            (27, 0) => sift_ast_scalar_op(a as *mut c_void),
            (27, 1) => sift_ast_scalar_args(a as *mut c_void),
            (27, _) => sift_ast_scalar_collation(a as *mut c_void),
            _ => 0,
        }
    })
}
#[inline]
pub fn pg_bool(op: u32, a: u64, b: u64, c: i64) -> Result<bool, SiftError> {
    Ok(pg_op(op, a, b, c)? != 0)
}

#[inline]
pub fn pg_i64(op: u32, a: u64, b: u64, c: i64) -> Result<i64, SiftError> {
    Ok(pg_op(op, a, b, c)? as i64)
}

#[inline]
pub fn pg_node_list(nodes: &[u64], conjunction: bool) -> Result<u64, SiftError> {
    let mut out = 0;
    host_try_uninit(|eb| {
        // SAFETY: nodes contains one live PG pointer per item and out receives the result.
        unsafe {
            sift_agg_node_list(
                nodes.as_ptr(),
                nodes.len() as c_int,
                conjunction,
                &mut out,
                eb,
            )
        }
    })?;
    Ok(out)
}

/// Collects direct child pointers of a PG AST node (`kind`: 0=expr, 1=query, 2=rte, 3=rtable).
pub fn pg_children(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
) -> Result<Vec<u64>, SiftError> {
    with_pg_children(node, kind, flags, skip_const_list, |items| {
        Ok(items.to_vec())
    })
}

pub fn with_pg_children<T>(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
    visit: impl FnOnce(&[u64]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    if node == 0 {
        return visit(&[]);
    }
    let mut stack = [0u64; 32];
    let mut n: c_int = 0;
    host_try_uninit(|eb| {
        // SAFETY: `stack` has capacity 32 and `sift_agg_pg_children` is `SIFT_HOST_TRY`-guarded.
        unsafe {
            sift_agg_pg_children(
                node,
                kind,
                flags,
                skip_const_list,
                stack.as_mut_ptr(),
                stack.len() as c_int,
                &mut n,
                eb,
            )
        }
    })?;
    let total = n.max(0) as usize;
    if total <= stack.len() {
        return visit(&stack[..total]);
    }
    let mut buf = vec![0u64; total];
    let mut n2: c_int = 0;
    host_try_uninit(|eb| {
        // SAFETY: `buf` has capacity `total` and `sift_agg_pg_children` is `SIFT_HOST_TRY`-guarded.
        unsafe {
            sift_agg_pg_children(
                node,
                kind,
                flags,
                skip_const_list,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut n2,
                eb,
            )
        }
    })?;
    buf.truncate((n2.max(0) as usize).min(buf.len()));
    visit(&buf)
}
