use core::ffi::{c_int, c_void};

use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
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
    fn sift_ast_length(node: *const PgList) -> u64;
    fn sift_ast_nth(node: *const PgList, index: c_int) -> u64;
    fn sift_ast_equal(
        node: *mut PgNode,
        other: *mut PgNode,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_copy(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_strip(node: *mut PgNode) -> u64;
    fn sift_ast_type(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_typmod(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_collation(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_base_type(id: u32, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_implicit(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_explicit(node: *mut PgList, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_conjunction(
        node: *mut PgNode,
        other: *mut PgNode,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_clauses(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_volatile(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_mutable(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_subplans(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_raises(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_quiet(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_extern_param(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_tag(node: *mut PgNode) -> u64;
    fn sift_ast_var_info(node: *mut PgNode) -> u64;
    fn sift_ast_var_type(node: *mut PgNode) -> u64;
    fn sift_ast_var_collation(node: *mut PgNode) -> u64;
    fn sift_ast_const_info(node: *mut PgNode) -> u64;
    fn sift_ast_const_int(node: *mut PgNode) -> u64;
    fn sift_ast_operator(node: *mut PgNode) -> u64;
    fn sift_ast_op_args(node: *mut PgNode) -> u64;
    fn sift_ast_op_collation(node: *mut PgNode) -> u64;
    fn sift_ast_opcode(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_function(node: *mut PgNode) -> u64;
    fn sift_ast_func_args(node: *mut PgNode) -> u64;
    fn sift_ast_func_collation(node: *mut PgNode) -> u64;
    fn sift_ast_result_type(node: *mut PgNode) -> u64;
    fn sift_ast_bool_kind(node: *mut PgNode) -> u64;
    fn sift_ast_bool_args(node: *mut PgNode) -> u64;
    fn sift_ast_null_test(node: *mut PgNode) -> u64;
    fn sift_ast_null_arg(node: *mut PgNode) -> u64;
    fn sift_ast_agg_info(node: *mut PgNode) -> u64;
    fn sift_ast_agg_args(node: *mut PgNode) -> u64;
    fn sift_ast_agg_filter(node: *mut PgNode) -> u64;
    fn sift_ast_agg_flags(node: *mut PgNode) -> u64;
    fn sift_ast_case_arg(node: *mut PgNode) -> u64;
    fn sift_ast_case_arms(node: *mut PgNode) -> u64;
    fn sift_ast_case_default(node: *mut PgNode) -> u64;
    fn sift_ast_case_type(node: *mut PgNode) -> u64;
    fn sift_ast_when_expr(node: *mut PgNode) -> u64;
    fn sift_ast_when_result(node: *mut PgNode) -> u64;
    fn sift_ast_target_expr(node: *mut PgNode) -> u64;
    fn sift_ast_target_info(node: *mut PgNode) -> u64;
    fn sift_ast_param(node: *mut PgNode) -> u64;
    fn sift_ast_link_type(node: *mut PgNode) -> u64;
    fn sift_ast_subselect(node: *mut PgNode) -> u64;
    fn sift_ast_link_test(node: *mut PgNode) -> u64;
    fn sift_ast_rtable(node: *mut PgNode) -> u64;
    fn sift_ast_targets(node: *mut PgNode) -> u64;
    fn sift_ast_fromlist(node: *mut PgNode) -> u64;
    fn sift_ast_quals(node: *mut PgNode) -> u64;
    fn sift_ast_windows(node: *mut PgNode) -> u64;
    fn sift_ast_distinct(node: *mut PgNode) -> u64;
    fn sift_ast_sort(node: *mut PgNode) -> u64;
    fn sift_ast_groups(node: *mut PgNode) -> u64;
    fn sift_ast_limit(node: *mut PgNode) -> u64;
    fn sift_ast_query_flags(node: *mut PgNode) -> u64;
    fn sift_ast_rte(node: *mut PgNode, other: u32) -> u64;
    fn sift_ast_rte_flags(node: *mut PgNode, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ast_relid(node: *mut PgNode) -> u64;
    fn sift_ast_subquery(node: *mut PgNode) -> u64;
    fn sift_ast_rtindex(node: *mut PgNode) -> u64;
    fn sift_ast_join_type(node: *mut PgNode) -> u64;
    fn sift_ast_join_left(node: *mut PgNode) -> u64;
    fn sift_ast_join_right(node: *mut PgNode) -> u64;
    fn sift_ast_partition(node: *mut PgNode) -> u64;
    fn sift_ast_order(node: *mut PgNode) -> u64;
    fn sift_ast_frame(node: *mut PgNode) -> u64;
    fn sift_ast_sort_expr(
        node: *mut PgNode,
        other: *mut PgList,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ast_has_sortref(id: u32, other: *mut PgList) -> u64;
    fn sift_ast_sortref(node: *mut PgNode) -> u64;
    fn sift_ast_window(node: *mut PgNode) -> u64;
    fn sift_ast_window_args(node: *mut PgNode) -> u64;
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
    fn sift_ast_coalesce_args(node: *mut PgNode) -> u64;
    fn sift_ast_coalesce_type(node: *mut PgNode) -> u64;
    fn sift_ast_scalar_op(node: *mut PgNode) -> u64;
    fn sift_ast_scalar_args(node: *mut PgNode) -> u64;
    fn sift_ast_scalar_collation(node: *mut PgNode) -> u64;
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
    let node = a as *mut PgNode;
    // SAFETY: each selector identifies the PG node type and arguments supplied by the caller.
    Ok(unsafe {
        match (op, c) {
            (1, _) => sift_ast_length(a as *const PgList),
            (2, _) => sift_ast_nth(a as *const PgList, c as c_int),
            (3, _) => ast_result(|out, eb| sift_ast_equal(node, b as *mut PgNode, out, eb))?,
            (4, _) => ast_result(|out, eb| sift_ast_copy(node, out, eb))?,
            (5, _) => sift_ast_strip(node),
            (6, 0) => ast_result(|out, eb| sift_ast_type(node, out, eb))?,
            (6, 1) => ast_result(|out, eb| sift_ast_typmod(node, out, eb))?,
            (6, 2) => ast_result(|out, eb| sift_ast_collation(node, out, eb))?,
            (6, _) => ast_result(|out, eb| sift_ast_base_type(a as u32, out, eb))?,
            (7, 0) => ast_result(|out, eb| sift_ast_implicit(node, out, eb))?,
            (7, 1) => ast_result(|out, eb| sift_ast_explicit(a as *mut PgList, out, eb))?,
            (7, 2) => ast_result(|out, eb| sift_ast_conjunction(node, b as *mut PgNode, out, eb))?,
            (7, _) => ast_result(|out, eb| sift_ast_clauses(node, out, eb))?,
            (8, 0) => ast_result(|out, eb| sift_ast_volatile(node, out, eb))?,
            (8, 1) => ast_result(|out, eb| sift_ast_mutable(node, out, eb))?,
            (8, 2) => ast_result(|out, eb| sift_ast_subplans(node, out, eb))?,
            (8, 3) => ast_result(|out, eb| sift_ast_raises(node, out, eb))?,
            (8, 4) => ast_result(|out, eb| sift_ast_quiet(node, out, eb))?,
            (8, _) => ast_result(|out, eb| sift_ast_extern_param(node, out, eb))?,
            (9, _) => sift_ast_tag(node),
            (10, 0) => sift_ast_var_info(node),
            (10, 1) => sift_ast_var_type(node),
            (10, _) => sift_ast_var_collation(node),
            (11, 0) => sift_ast_const_info(node),
            (11, _) => sift_ast_const_int(node),
            (12, 0) => sift_ast_operator(node),
            (12, 1) => sift_ast_op_args(node),
            (12, 2) => sift_ast_op_collation(node),
            (12, _) => ast_result(|out, eb| sift_ast_opcode(node, out, eb))?,
            (13, 0) => sift_ast_function(node),
            (13, 1) => sift_ast_func_args(node),
            (13, 2) => sift_ast_func_collation(node),
            (13, _) => sift_ast_result_type(node),
            (14, 0) => sift_ast_bool_kind(node),
            (14, _) => sift_ast_bool_args(node),
            (15, 0) => sift_ast_null_test(node),
            (15, _) => sift_ast_null_arg(node),
            (16, 0) => sift_ast_agg_info(node),
            (16, 1) => sift_ast_agg_args(node),
            (16, 2) => sift_ast_agg_filter(node),
            (16, _) => sift_ast_agg_flags(node),
            (17, 0) => sift_ast_case_arg(node),
            (17, 1) => sift_ast_case_arms(node),
            (17, 2) => sift_ast_case_default(node),
            (17, 3) => sift_ast_case_type(node),
            (17, 4) => sift_ast_when_expr(node),
            (17, _) => sift_ast_when_result(node),
            (18, 0) => sift_ast_target_expr(node),
            (18, _) => sift_ast_target_info(node),
            (19, _) => sift_ast_param(node),
            (20, 0) => sift_ast_link_type(node),
            (20, 1) => sift_ast_subselect(node),
            (20, _) => sift_ast_link_test(node),
            (21, 0) => sift_ast_rtable(node),
            (21, 1) => sift_ast_targets(node),
            (21, 2) => sift_ast_fromlist(node),
            (21, 3) => sift_ast_quals(node),
            (21, 4) => sift_ast_windows(node),
            (21, 5) => sift_ast_distinct(node),
            (21, 6) => sift_ast_sort(node),
            (21, 7) => sift_ast_groups(node),
            (21, 8) => sift_ast_limit(node),
            (21, _) => sift_ast_query_flags(node),
            (22, 0) => sift_ast_rte(node, b as u32),
            (22, 1) => ast_result(|out, eb| sift_ast_rte_flags(node, out, eb))?,
            (22, 2) => sift_ast_relid(node),
            (22, _) => sift_ast_subquery(node),
            (23, 0) => sift_ast_rtindex(node),
            (23, 1) => sift_ast_join_type(node),
            (23, 2) => sift_ast_join_left(node),
            (23, _) => sift_ast_join_right(node),
            (24, 0) => sift_ast_partition(node),
            (24, 1) => sift_ast_order(node),
            (24, 2) => sift_ast_frame(node),
            (24, 3) => ast_result(|out, eb| sift_ast_sort_expr(node, b as *mut PgList, out, eb))?,
            (24, 4) => sift_ast_has_sortref(a as u32, b as *mut PgList),
            (24, 5) => sift_ast_sortref(node),
            (24, 6) => sift_ast_window(node),
            (24, _) => sift_ast_window_args(node),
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
            (26, 0) => sift_ast_coalesce_args(node),
            (26, _) => sift_ast_coalesce_type(node),
            (27, 0) => sift_ast_scalar_op(node),
            (27, 1) => sift_ast_scalar_args(node),
            (27, _) => sift_ast_scalar_collation(node),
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

/// Stack-buffered iterator over direct child pointers of a PG AST node (zero heap allocation for <= 16 children).
#[derive(Debug)]
pub struct PgChildrenIter {
    stack: [u64; 16],
    heap: Vec<u64>,
    len: usize,
    idx: usize,
}

impl Iterator for PgChildrenIter {
    type Item = u64;

    #[inline]
    fn next(&mut self) -> Option<u64> {
        if self.idx >= self.len {
            return None;
        }
        let item = if self.heap.is_empty() {
            self.stack[self.idx]
        } else {
            self.heap[self.idx]
        };
        self.idx += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len - self.idx;
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for PgChildrenIter {}

/// Iterates direct child pointers of a PG AST node without heap allocation when `len <= 16`.
#[inline]
pub fn pg_children_iter(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
) -> Result<PgChildrenIter, SiftError> {
    let mut stack = [0u64; 16];
    if node == 0 {
        return Ok(PgChildrenIter {
            stack,
            heap: Vec::new(),
            len: 0,
            idx: 0,
        });
    }
    let total = pg_children_into(node, kind, flags, skip_const_list, &mut stack)?;
    let mut heap = Vec::new();
    if total > stack.len() {
        heap.resize(total, 0);
        pg_children_into(node, kind, flags, skip_const_list, &mut heap)?;
    }
    Ok(PgChildrenIter {
        stack,
        heap,
        len: total,
        idx: 0,
    })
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
    let collect = |buf: &mut [u64]| pg_children_into(node, kind, flags, skip_const_list, buf);
    let total = collect(&mut stack)?;
    if total <= stack.len() {
        return visit(&stack[..total]);
    }
    let mut buf = vec![0u64; total];
    collect(&mut buf)?;
    visit(&buf)
}

pub fn pg_children_into(
    node: u64,
    kind: i32,
    flags: i32,
    skip_const_list: bool,
    buf: &mut [u64],
) -> Result<usize, SiftError> {
    let mut n = 0;
    host_try_uninit(|eb| {
        // SAFETY: the collector writes at most buf.len() children and reports the full count.
        unsafe {
            sift_agg_pg_children(
                node,
                kind,
                flags,
                skip_const_list,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut n,
                eb,
            )
        }
    })?;
    Ok(n as usize)
}
