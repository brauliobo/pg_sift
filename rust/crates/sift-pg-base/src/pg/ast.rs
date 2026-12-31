//! Direct, zero-`PG_TRY` AST, List, Bitmapset, and Planner helpers over `sift-pg-sys`
//! and verified PostgreSQL 17/18/19 `extern "C"` symbols.

use core::marker::PhantomData;
use core::ptr;

use sift_pg_sys::{
    Bitmapset, Expr, List, Node, Var, pg_bitmap_words, pg_layout, pg_list_len, pg_list_nth_ptr,
    pg_node_tag, pg_var_attno, pg_var_collid, pg_var_levelsup, pg_var_location, pg_var_no,
    pg_var_nosyn, pg_var_type, pg_var_typmod,
};

use super::borrow::{PgCellIter, PgIntList, PgOidList, PgRef, PgRefOpt};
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

/// Strips outer `RelabelType` wrappers from an expression without FFI hops.
///
/// # Safety
/// If non-null, `expr` must point to a live PostgreSQL `Expr` tree.
#[inline(always)]
pub unsafe fn strip_relabel(expr: *mut Expr) -> *mut Expr {
    unsafe { PgRef::from_raw(expr.cast()) }.and_then(super::exprs::unrelabeled).as_ptr().cast()
}

/// Decoded fields of a PostgreSQL `Var` node (zero-FFI).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PgVarInfo {
    pub varno: i32,
    pub varattno: i16,
    pub varlevelsup: u32,
    pub vartype: u32,
    pub vartypmod: i32,
    pub varcollid: u32,
    pub varnosyn: u32,
    pub location: i32,
}

/// Decodes a PostgreSQL `Var` node without FFI hops, returning `None` if `var`
/// is null or its `NodeTag` is not `T_Var`.
///
/// # Safety
/// If non-null, `var` must point to a live PostgreSQL `Node`.
#[inline]
pub unsafe fn var_info(var: *const Var) -> Option<PgVarInfo> {
    if var.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `var` is a live `Node`; we verify tag `T_Var` before reading `Var` fields.
    unsafe {
        if pg_node_tag(var.cast::<Node>()) != pg_layout().t_var {
            return None;
        }
        Some(PgVarInfo {
            varno: pg_var_no(var),
            varattno: pg_var_attno(var),
            varlevelsup: pg_var_levelsup(var),
            vartype: pg_var_type(var),
            vartypmod: pg_var_typmod(var),
            varcollid: pg_var_collid(var),
            varnosyn: pg_var_nosyn(var),
            location: pg_var_location(var),
        })
    }
}

pub use sift_pg_sys::{pg_list_len as list_len, pg_list_nth_ptr as list_nth};
pub use sift_pg_sys::pg::{contain_volatile_functions as contain_volatile, exprCollation as expr_collation, exprType as expr_type};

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
    PgListPtrIter { list, index: 0, len, _marker: PhantomData }
}

pub type PgListIntIter = PgCellIter<'static, i32>;
pub type PgListOidIter = PgCellIter<'static, u32>;

/// Iterates over every `i32` element in a PostgreSQL `IntList`.
///
/// # Safety
/// `list` must be null (`NIL`) or a live `IntList` for the lifetime of the iterator.
#[inline(always)]
pub unsafe fn list_iter_int(list: *const List) -> PgListIntIter {
    // SAFETY: Caller guarantees `list` is null or a live `IntList`.
    unsafe { PgIntList::from_raw(list) }.iter()
}

pub use crate::pg::list::list_oids;

/// Iterates over every `Oid` element in a PostgreSQL `OidList`.
///
/// # Safety
/// `list` must be null (`NIL`) or a live `OidList` for the lifetime of the iterator.
#[inline(always)]
pub unsafe fn list_iter_oid(list: *const List) -> PgListOidIter {
    // SAFETY: Caller guarantees `list` is null or a live `OidList`.
    unsafe { PgOidList::from_raw(list) }.iter()
}

/// Frees the cells of a PostgreSQL `List` via `list_free()` (no-op for `NIL`).
///
/// # Safety
/// `list` must be null (`NIL`) or a live PostgreSQL `List` owned by the caller.
#[inline(always)]
pub unsafe fn list_free(list: *mut List) {
    if !list.is_null() {
        // SAFETY: Caller guarantees `list` is a live PostgreSQL `List`.
        unsafe { externs::list_free(list.cast()) };
    }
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
    PgBmsIter { words, word_idx: 0, cur_word }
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
