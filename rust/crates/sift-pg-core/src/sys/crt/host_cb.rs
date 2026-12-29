use crate::guard::call_host;
use core::ffi::{c_int, c_void};
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub type PgOpCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: i64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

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
        call_host(|eb| unsafe { (self.cb)(self.ctx, op, a, b, c, &mut out, eb) })?;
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

sift_pg_base::pg_status! {
    fn sift_agg_node_list(nodes: *const u64, count: c_int, conjunction: bool, out: *mut u64);
    pub fn sift_agg_pg_children(node: u64, kind: c_int, flags: c_int, skip_const_list: bool, out: *mut u64, cap: c_int, n_out: *mut c_int);
}

#[inline]
fn ast_result(
    call: impl FnOnce(*mut u64, &mut SiftErrBuf) -> SiftStatus,
) -> Result<u64, SiftError> {
    let mut out = 0;
    call_host(|eb| call(&mut out, eb))?;
    Ok(out)
}

macro_rules! ast_node_raw {
    ($($pub_name:ident => $sym:ident),* $(,)?) => {
        unsafe extern "C" { $(fn $sym(node: *mut PgNode) -> u64;)* }
        $(#[inline] pub fn $pub_name(node: *const PgNode) -> u64 { unsafe { $sym(node.cast_mut()) } })*
    };
}
macro_rules! ast_node_try {
    ($($pub_name:ident => $sym:ident),* $(,)?) => {
        sift_pg_base::pg_status! { $(fn $sym(node: *mut PgNode, out: *mut u64);)* }
        $(#[inline] pub fn $pub_name(node: *const PgNode) -> Result<u64, SiftError> { ast_result(|out, eb| unsafe { $sym(node.cast_mut(), out, eb) }) })*
    };
}
macro_rules! ast_id_try {
    ($($pub_name:ident => $sym:ident),* $(,)?) => {
        sift_pg_base::pg_status! { $(fn $sym(id: u32, out: *mut u64);)* }
        $(#[inline] pub fn $pub_name(id: u32) -> Result<u64, SiftError> { ast_result(|out, eb| unsafe { $sym(id, out, eb) }) })*
    };
}
macro_rules! ast_id2_try {
    ($($pub_name:ident => $sym:ident),* $(,)?) => {
        sift_pg_base::pg_status! { $(fn $sym(id: u32, other: u32, out: *mut u64);)* }
        $(#[inline] pub fn $pub_name(id: u32, other: u32) -> Result<u64, SiftError> { ast_result(|out, eb| unsafe { $sym(id, other, out, eb) }) })*
    };
}

unsafe extern "C" {
    fn sift_ast_length(node: *const PgList) -> u64;
    fn sift_ast_nth(node: *const PgList, index: c_int) -> u64;
    fn sift_ast_rte(node: *mut PgNode, other: u32) -> u64;
    fn sift_ast_has_sortref(id: u32, other: *mut PgList) -> u64;
}
sift_pg_base::pg_status! {
    fn sift_ast_equal(node: *mut PgNode, other: *mut PgNode, out: *mut u64);
    fn sift_ast_explicit(node: *mut PgList, out: *mut u64);
    fn sift_ast_conjunction(node: *mut PgNode, other: *mut PgNode, out: *mut u64);
    fn sift_ast_sort_expr(node: *mut PgNode, other: *mut PgList, out: *mut u64);
}

#[inline]
pub fn length(list: *const PgList) -> u64 {
    unsafe { sift_ast_length(list) }
}
#[inline]
pub fn nth(list: *const PgList, index: i64) -> u64 {
    unsafe { sift_ast_nth(list, index as i32) }
}
#[inline]
pub fn rte(node: *const PgNode, other: u32) -> u64 {
    unsafe { sift_ast_rte(node.cast_mut(), other) }
}
#[inline]
pub fn has_sortref(id: u32, list: *const PgList) -> u64 {
    unsafe { sift_ast_has_sortref(id, list.cast_mut()) }
}
#[inline]
pub fn equal(node: *const PgNode, other: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_equal(node.cast_mut(), other.cast_mut(), out, eb) })
}
#[inline]
pub fn explicit(list: *const PgList) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_explicit(list.cast_mut(), out, eb) })
}
#[inline]
pub fn conjunction(node: *const PgNode, other: *const PgNode) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe {
        sift_ast_conjunction(node.cast_mut(), other.cast_mut(), out, eb)
    })
}
#[inline]
pub fn sort_expr(node: *const PgNode, list: *const PgList) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe { sift_ast_sort_expr(node.cast_mut(), list.cast_mut(), out, eb) })
}

ast_node_raw! {
    strip => sift_ast_strip, tag => sift_ast_tag, var_info => sift_ast_var_info,
    var_type => sift_ast_var_type, var_collation => sift_ast_var_collation,
    const_info => sift_ast_const_info, const_int => sift_ast_const_int,
    operator => sift_ast_operator, op_args => sift_ast_op_args, op_collation => sift_ast_op_collation,
    function => sift_ast_function, func_args => sift_ast_func_args, func_collation => sift_ast_func_collation,
    result_type => sift_ast_result_type, bool_kind => sift_ast_bool_kind, bool_args => sift_ast_bool_args,
    null_test => sift_ast_null_test, null_arg => sift_ast_null_arg,
    agg_info => sift_ast_agg_info, agg_args => sift_ast_agg_args, agg_filter => sift_ast_agg_filter, agg_flags => sift_ast_agg_flags,
    case_arg => sift_ast_case_arg, case_arms => sift_ast_case_arms, case_default => sift_ast_case_default, case_type => sift_ast_case_type,
    when_expr => sift_ast_when_expr, when_result => sift_ast_when_result,
    target_expr => sift_ast_target_expr, target_info => sift_ast_target_info,
    param => sift_ast_param, link_type => sift_ast_link_type, subselect => sift_ast_subselect, link_test => sift_ast_link_test,
    rtable => sift_ast_rtable, targets => sift_ast_targets, fromlist => sift_ast_fromlist, quals => sift_ast_quals,
    windows => sift_ast_windows, distinct => sift_ast_distinct, sort => sift_ast_sort, groups => sift_ast_groups,
    limit => sift_ast_limit, query_flags => sift_ast_query_flags,
    relid => sift_ast_relid, subquery => sift_ast_subquery, rtindex => sift_ast_rtindex,
    join_type => sift_ast_join_type, join_left => sift_ast_join_left, join_right => sift_ast_join_right,
    partition => sift_ast_partition, order => sift_ast_order, frame => sift_ast_frame,
    sortref => sift_ast_sortref, window => sift_ast_window, window_args => sift_ast_window_args,
    coalesce_args => sift_ast_coalesce_args, coalesce_type => sift_ast_coalesce_type,
    scalar_op => sift_ast_scalar_op, scalar_args => sift_ast_scalar_args, scalar_collation => sift_ast_scalar_collation,
}
ast_node_try! {
    copy => sift_ast_copy, expr_type => sift_ast_type, typmod => sift_ast_typmod, collation => sift_ast_collation,
    implicit => sift_ast_implicit, clauses => sift_ast_clauses, volatile => sift_ast_volatile, mutable => sift_ast_mutable,
    subplans => sift_ast_subplans, raises => sift_ast_raises, quiet => sift_ast_quiet, extern_param => sift_ast_extern_param,
    opcode => sift_ast_opcode, rte_flags => sift_ast_rte_flags,
}
ast_id_try! {
    base_type => sift_ast_base_type, builtin => sift_ast_builtin, aggregate_name => sift_ast_aggregate_name,
    arithmetic => sift_ast_arithmetic, strict => sift_ast_strict, typlen => sift_ast_typlen,
    array_type => sift_ast_array_type, type_flags => sift_ast_type_flags, byte_equal => sift_ast_byte_equal,
    type_class => sift_ast_type_class, element_type => sift_ast_element_type,
    commutator => sift_ast_commutator, negator => sift_ast_negator, deterministic => sift_ast_deterministic,
}
ast_id2_try! {
    mergeable => sift_ast_mergeable, image_equal => sift_ast_image_equal, strategy => sift_ast_strategy,
}

#[inline]
pub fn pg_node_list(nodes: &[u64], conjunction: bool) -> Result<u64, SiftError> {
    ast_result(|out, eb| unsafe {
        sift_agg_node_list(nodes.as_ptr(), nodes.len() as i32, conjunction, out, eb)
    })
}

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
    let total = pg_children_into(node, kind, flags, skip_const_list, &mut stack)?;
    if total <= stack.len() {
        return visit(&stack[..total]);
    }
    let mut buf = vec![0u64; total];
    pg_children_into(node, kind, flags, skip_const_list, &mut buf)?;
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
    call_host(|eb| unsafe {
        sift_agg_pg_children(
            node,
            kind,
            flags,
            skip_const_list,
            buf.as_mut_ptr(),
            buf.len() as i32,
            &mut n,
            eb,
        )
    })?;
    Ok(n as usize)
}
