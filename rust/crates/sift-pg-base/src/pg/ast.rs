//! Direct, zero-`PG_TRY` AST, List, Bitmapset, and Planner helpers over `sift-pg-sys`
//! and verified PostgreSQL 17/18/19 `extern "C"` symbols.

use core::marker::PhantomData;
use core::ptr;

use sift_pg_sys::{
    Bitmapset, Expr, List, Node, PlannerInfo, RelabelType, pg_bitmap_words, pg_cell_int, pg_layout,
    pg_list_len, pg_list_nth_cell, pg_list_nth_ptr, pg_node_tag, pg_relabel_arg,
};

use super::externs;
use super::server;

/// Reads the `NodeTag` of a nullable PostgreSQL `Node`, returning `T_Invalid` for null.
///
/// # Safety
/// If non-null, `node` must point to a live PostgreSQL `Node`.
#[inline(always)]
pub unsafe fn node_tag(node: *const Node) -> i32 {
    if node.is_null() {
        return pg_layout().t_invalid;
    }
    // SAFETY: Caller guarantees `node` is a live PostgreSQL `Node`.
    unsafe { pg_node_tag(node) }
}

/// Returns `true` when `node` is non-null and its `NodeTag` equals `tag`.
///
/// # Safety
/// If non-null, `node` must point to a live PostgreSQL `Node`.
#[inline(always)]
pub unsafe fn node_is(node: *const Node, tag: i32) -> bool {
    !node.is_null() && unsafe { pg_node_tag(node) } == tag
}

/// Strips outer `RelabelType` wrappers from an expression without FFI hops.
///
/// # Safety
/// If non-null, `expr` must point to a live PostgreSQL `Expr` tree.
#[inline(always)]
pub unsafe fn strip_relabel(mut expr: *mut Expr) -> *mut Expr {
    let relabel_tag = pg_layout().t_relabeltype;
    while !expr.is_null() && unsafe { pg_node_tag(expr.cast::<Node>()) } == relabel_tag {
        // SAFETY: `expr` has tag `T_RelabelType`, so it is a live `RelabelType`.
        expr = unsafe { pg_relabel_arg(expr.cast::<RelabelType>()) };
    }
    expr
}

/// Returns the length of a nullable PostgreSQL `List` (`NIL` has length 0).
///
/// # Safety
/// `list` must be null (`NIL`) or a live PostgreSQL `List`.
#[inline(always)]
pub unsafe fn list_len(list: *const List) -> usize {
    // SAFETY: Caller upholds the `List` liveness contract.
    unsafe { pg_list_len(list) }
}

/// Returns the `index`-th pointer element of a PostgreSQL pointer `List`.
///
/// # Safety
/// `list` must be null (`NIL`) or a live PostgreSQL pointer `List`.
#[inline(always)]
pub unsafe fn list_nth<T>(list: *const List, index: usize) -> Option<*mut T> {
    // SAFETY: Caller guarantees `list` is a live pointer list.
    unsafe { pg_list_nth_ptr::<T>(list, index) }
}

/// Zero-allocation iterator over a PostgreSQL pointer `List`.
#[derive(Debug)]
pub struct PgListPtrIter<T> {
    list: *const List,
    index: usize,
    len: usize,
    _marker: PhantomData<*mut T>,
}

impl<T> Iterator for PgListPtrIter<T> {
    type Item = *mut T;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let idx = self.index;
        self.index += 1;
        // SAFETY: `self.list` was validated at construction and `idx < self.len`.
        unsafe { pg_list_nth_ptr::<T>(self.list, idx) }
    }

    #[inline(always)]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl<T> ExactSizeIterator for PgListPtrIter<T> {}

/// Iterates over every pointer element in a PostgreSQL pointer `List`.
///
/// # Safety
/// `list` must be null (`NIL`) or a live pointer `List` for the lifetime of the iterator.
#[inline(always)]
pub unsafe fn list_iter_ptr<T>(list: *const List) -> PgListPtrIter<T> {
    // SAFETY: Caller guarantees `list` is null or a live `List`.
    let len = unsafe { pg_list_len(list) };
    PgListPtrIter {
        list,
        index: 0,
        len,
        _marker: PhantomData,
    }
}

/// Zero-allocation iterator over a PostgreSQL `IntList`.
#[derive(Debug)]
pub struct PgListIntIter {
    list: *const List,
    index: usize,
    len: usize,
}

impl Iterator for PgListIntIter {
    type Item = i32;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let idx = self.index;
        self.index += 1;
        // SAFETY: `self.list` is a live `IntList` and `idx < self.len`.
        unsafe { pg_list_nth_cell(self.list, idx).map(|c| pg_cell_int(c)) }
    }

    #[inline(always)]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for PgListIntIter {}

/// Iterates over every `i32` element in a PostgreSQL `IntList`.
///
/// # Safety
/// `list` must be null (`NIL`) or a live `IntList` for the lifetime of the iterator.
#[inline(always)]
pub unsafe fn list_iter_int(list: *const List) -> PgListIntIter {
    // SAFETY: Caller guarantees `list` is null or a live `IntList`.
    let len = unsafe { pg_list_len(list) };
    PgListIntIter {
        list,
        index: 0,
        len,
    }
}

pub use crate::pg::list::PgListOidIter;

/// Iterates over every `Oid` element in a PostgreSQL `OidList`.
///
/// # Safety
/// `list` must be null (`NIL`) or a live `OidList` for the lifetime of the iterator.
#[inline(always)]
pub unsafe fn list_iter_oid(list: *const List) -> PgListOidIter {
    // SAFETY: Caller guarantees `list` is null or a live `OidList`.
    unsafe { PgListOidIter::new(list.cast()) }
}

/// Returns `true` when `bms` is null or has no set bits (zero FFI).
///
/// # Safety
/// `bms` must be null or a live PostgreSQL `Bitmapset`.
#[inline(always)]
pub unsafe fn bms_is_empty(bms: *const Bitmapset) -> bool {
    // SAFETY: Caller guarantees `bms` is null or a live `Bitmapset`.
    unsafe { pg_bitmap_words(bms) }.iter().all(|&w| w == 0)
}

/// Returns `true` when non-negative `member` is set in `bms` (zero FFI).
///
/// # Safety
/// `bms` must be null or a live PostgreSQL `Bitmapset`.
#[inline(always)]
pub unsafe fn bms_contains(bms: *const Bitmapset, member: i32) -> bool {
    if member < 0 || bms.is_null() {
        return false;
    }
    let bit = member as usize;
    let word_bits = usize::BITS as usize;
    let word_idx = bit / word_bits;
    // SAFETY: Caller guarantees `bms` is a live `Bitmapset`.
    let words = unsafe { pg_bitmap_words(bms) };
    words
        .get(word_idx)
        .is_some_and(|&w| (w & (1usize << (bit % word_bits))) != 0)
}

/// Zero-FFI iterator over all set member indices in a PostgreSQL `Bitmapset`.
#[derive(Debug)]
pub struct PgBmsIter<'a> {
    words: &'a [usize],
    word_idx: usize,
    cur_word: usize,
}

impl<'a> Iterator for PgBmsIter<'a> {
    type Item = i32;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        while self.cur_word == 0 {
            self.word_idx += 1;
            self.cur_word = *self.words.get(self.word_idx)?;
        }
        let tz = self.cur_word.trailing_zeros() as usize;
        self.cur_word &= self.cur_word - 1;
        Some((self.word_idx * (usize::BITS as usize) + tz) as i32)
    }
}

/// Iterates over all set bits of `bms` in ascending order without FFI calls.
///
/// # Safety
/// `bms` must be null or a live, immutable `Bitmapset` for `'a`.
#[inline(always)]
pub unsafe fn bms_iter<'a>(bms: *const Bitmapset) -> PgBmsIter<'a> {
    // SAFETY: Caller guarantees `bms` is null or live for `'a`.
    let words = unsafe { pg_bitmap_words(bms) };
    let cur_word = words.first().copied().unwrap_or(0);
    PgBmsIter {
        words,
        word_idx: 0,
        cur_word,
    }
}

/// Returns the PostgreSQL type OID of `expr` via `exprType()`.
///
/// # Safety
/// `expr` must be a valid PostgreSQL expression `Node` (may `ereport` on unknown tags).
#[inline(always)]
pub unsafe fn expr_type(expr: *const Node) -> u32 {
    // SAFETY: `sift_pg_sys::Node` and `sift_abi::PgNode` are both opaque PG `Node` handles.
    unsafe { server::exprType(expr.cast()) }
}

/// Returns the PostgreSQL collation OID of `expr` via `exprCollation()`.
///
/// # Safety
/// `expr` must be a valid PostgreSQL expression `Node`.
#[inline(always)]
pub unsafe fn expr_collation(expr: *const Node) -> u32 {
    // SAFETY: `sift_pg_sys::Node` and `sift_abi::PgNode` are both opaque PG `Node` handles.
    unsafe { server::exprCollation(expr.cast()) }
}

/// Deep-copies a PostgreSQL `Node` tree via `copyObjectImpl()`.
///
/// # Safety
/// `node` must be null or a valid PostgreSQL `Node`; caller must handle `ereport(ERROR)`.
#[inline(always)]
pub unsafe fn copy_node<T>(node: *const T) -> *mut T {
    if node.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees `node` is a live PostgreSQL node.
    unsafe { server::copyObjectImpl(node.cast()) }.cast()
}

/// Structural equality of two PostgreSQL `Node` trees via `equal()`.
///
/// # Safety
/// Both pointers must be null or live PostgreSQL `Node`s.
#[inline(always)]
pub unsafe fn nodes_equal(a: *const Node, b: *const Node) -> bool {
    // SAFETY: Caller guarantees both pointers are null or live `Node`s.
    unsafe { server::equal(a.cast(), b.cast()) }
}

/// Returns `true` if `clause` contains any volatile function call.
///
/// # Safety
/// `clause` must be null or a live `Node`.
#[inline(always)]
pub unsafe fn contain_volatile(clause: *mut Node) -> bool {
    // SAFETY: Caller guarantees `clause` is null or a live `Node`.
    unsafe { server::contain_volatile_functions(clause.cast()) }
}

/// Returns `true` if `clause` contains any mutable (volatile or stable) function call.
///
/// # Safety
/// `clause` must be null or a live `Node`.
#[inline(always)]
pub unsafe fn contain_mutable(clause: *mut Node) -> bool {
    // SAFETY: Caller guarantees `clause` is null or a live `Node`.
    unsafe { externs::contain_mutable_functions(clause) }
}

/// Simplifies constant subexpressions via `eval_const_expressions()`.
///
/// # Safety
/// `root` may be null; `node` must be null or a live `Node`. May `ereport(ERROR)`.
#[inline(always)]
pub unsafe fn eval_const_expr(root: *mut PlannerInfo, node: *mut Node) -> *mut Node {
    if node.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: Caller guarantees `root` and `node` are valid for `eval_const_expressions`.
    unsafe { externs::eval_const_expressions(root, node) }
}
