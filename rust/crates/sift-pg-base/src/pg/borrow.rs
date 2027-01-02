//! PostgreSQL nodes, lists and sets as small `Copy` handles. The entry makes one with `from_raw`; everything after that is safe.
//! A handle never gives out a Rust reference to a node, because PostgreSQL changes nodes in place: it copies the field that is read.
use core::{ffi::c_int, marker::PhantomData, ptr::NonNull};
use sift_pg_sys::pg::{Bitmapset, List, ListCell, Node, NodeTag, Oid};

/// A live PostgreSQL object.
#[derive(Debug)]
#[repr(transparent)]
pub struct PgRef<'a, T> {
    ptr: NonNull<T>,
    borrow: PhantomData<&'a T>,
}

impl<T> Copy for PgRef<'_, T> {}

impl<T> Clone for PgRef<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> PartialEq for PgRef<'_, T> {
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<T> Eq for PgRef<'_, T> {}

impl<T> core::hash::Hash for PgRef<'_, T> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.ptr.hash(state);
    }
}

impl<'a, T> PgRef<'a, T> {
    /// # Safety
    /// NULL, or a complete `T` that stays readable for `'a`, and with it every node, list, set and string its fields point to.
    #[inline(always)]
    pub unsafe fn from_raw(ptr: *const T) -> Option<Self> {
        NonNull::new(ptr.cast_mut()).map(|ptr| unsafe { Self::from_non_null(ptr) })
    }

    /// # Safety
    /// The object and its fields must stay readable for `'a`, as for [`Self::from_raw`].
    pub unsafe fn from_non_null(ptr: NonNull<T>) -> Self {
        Self { ptr, borrow: PhantomData }
    }

    #[inline(always)]
    pub(super) fn live(ptr: NonNull<T>) -> Self {
        Self { ptr, borrow: PhantomData }
    }

    /// For calls of PostgreSQL.
    #[inline(always)]
    pub fn as_ptr(self) -> *mut T {
        self.ptr.as_ptr()
    }

    #[inline(always)]
    pub(super) fn inside<U>(self, offset: usize) -> PgRef<'a, U> {
        // SAFETY: the caller names a field of this live object.
        PgRef { ptr: unsafe { self.ptr.byte_add(offset) }.cast(), borrow: PhantomData }
    }

    #[inline(always)]
    pub(super) fn retype<U>(self) -> PgRef<'a, U> {
        PgRef { ptr: self.ptr.cast(), borrow: PhantomData }
    }
}

/// The pointer of a handle that can be missing, for calls of PostgreSQL: NULL for `None`.
pub trait PgRefOpt<T> {
    fn as_ptr(self) -> *mut T;
}

impl<T> PgRefOpt<T> for Option<PgRef<'_, T>> {
    #[inline(always)]
    fn as_ptr(self) -> *mut T {
        self.map_or(core::ptr::null_mut(), PgRef::as_ptr)
    }
}

/// What the cells of a list hold.
///
/// # Safety
/// A cell of a list with the tag `list_tag` begins with an `Item`.
pub unsafe trait PgCell: Copy {
    type Item: Copy;
    fn list_tag() -> NodeTag;
    fn cell(item: Self::Item) -> ListCell;
}

// SAFETY: a pointer cell; NULL is `None`, as for every transparent type around `NonNull`.
unsafe impl<T> PgCell for PgRef<'_, T> {
    type Item = Option<Self>;

    #[inline(always)]
    fn list_tag() -> NodeTag {
        NodeTag::T_List
    }

    #[inline(always)]
    fn cell(item: Option<Self>) -> ListCell {
        ListCell { ptr_value: item.map_or(core::ptr::null_mut(), Self::as_ptr).cast() }
    }
}

// SAFETY: an integer cell.
unsafe impl PgCell for c_int {
    type Item = c_int;

    #[inline(always)]
    fn list_tag() -> NodeTag {
        NodeTag::T_IntList
    }

    #[inline(always)]
    fn cell(item: c_int) -> ListCell {
        ListCell { int_value: item }
    }
}

// SAFETY: an OID cell.
unsafe impl PgCell for Oid {
    type Item = Oid;

    #[inline(always)]
    fn list_tag() -> NodeTag {
        NodeTag::T_OidList
    }

    #[inline(always)]
    fn cell(item: Oid) -> ListCell {
        ListCell { oid_value: item }
    }
}

/// A PostgreSQL list. NIL is empty.
#[derive(Debug)]
#[repr(transparent)]
pub struct PgCells<'a, C> {
    list: *const List,
    borrow: PhantomData<(&'a List, C)>,
}

pub type PgListRef<'a, T> = PgCells<'a, PgRef<'a, T>>;
pub type PgIntList<'a> = PgCells<'a, c_int>;
pub type PgOidList<'a> = PgCells<'a, Oid>;

// SAFETY: a nested list cell holds a List pointer, including NIL for an empty list.
unsafe impl<C: PgCell> PgCell for PgCells<'_, C> {
    type Item = Self;

    fn list_tag() -> NodeTag {
        NodeTag::T_List
    }

    fn cell(item: Self) -> ListCell {
        ListCell { ptr_value: item.as_ptr().cast() }
    }
}

impl<C> Copy for PgCells<'_, C> {}

impl<C> Clone for PgCells<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: PgCell> Default for PgCells<'_, C> {
    fn default() -> Self {
        Self::NIL
    }
}

impl<'a, C: PgCell> PgCells<'a, C> {
    pub const NIL: Self = Self { list: core::ptr::null(), borrow: PhantomData };

    /// # Safety
    /// NIL, or a list that stays readable for `'a` with cells of this kind; the nodes of its cells as in [`PgRef::from_raw`].
    #[inline(always)]
    pub unsafe fn from_raw(list: *const List) -> Self {
        #[cfg(any(debug_assertions, feature = "testing"))]
        // SAFETY: a list that is not NIL begins with its tag.
        assert!(
            list.is_null() || unsafe { (*list).type_ } == C::list_tag(),
            "the cells of this list are of another kind"
        );
        Self { list, borrow: PhantomData }
    }

    /// For calls of PostgreSQL.
    #[inline(always)]
    pub fn as_ptr(self) -> *mut List {
        self.list.cast_mut()
    }

    #[inline(always)]
    pub fn len(self) -> usize {
        // SAFETY: the list is NIL or readable.
        if self.list.is_null() { 0 } else { unsafe { (*self.list).length as usize } }
    }

    #[inline(always)]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    fn cell(self, index: usize) -> Option<C::Item> {
        let len = self.len();
        if index >= len {
            return None;
        }
        // SAFETY: `self.list` is non-null (`len > 0`) and `index < len`; each `ListCell` starts with `C::Item`.
        unsafe {
            let cell = crate::guard::opt_slice((*self.list).elements, len).get(index)?;
            Some(core::ptr::from_ref(cell).cast::<C::Item>().read())
        }
    }

    #[inline(always)]
    pub fn iter(self) -> PgCellIter<'a, C> {
        PgCellIter { list: self, index: 0 }
    }
}

impl<'a, T> PgListRef<'a, T> {
    /// The node at `index`; `None` past the end and for a NULL cell.
    #[inline(always)]
    pub fn get(self, index: usize) -> Option<PgRef<'a, T>> {
        self.cell(index).flatten()
    }
}

impl PgIntList<'_> {
    #[inline(always)]
    pub fn get(self, index: usize) -> Option<c_int> {
        self.cell(index)
    }
}

impl PgOidList<'_> {
    #[inline(always)]
    pub fn get(self, index: usize) -> Option<Oid> {
        self.cell(index)
    }
}

/// Like `foreach`, it sees cells appended while it runs.
#[derive(Debug)]
pub struct PgCellIter<'a, C> {
    list: PgCells<'a, C>,
    index: usize,
}

impl<C: PgCell> Iterator for PgCellIter<'_, C> {
    type Item = C::Item;

    #[inline(always)]
    fn next(&mut self) -> Option<C::Item> {
        let item = self.list.cell(self.index)?;
        self.index += 1;
        Some(item)
    }

    #[inline(always)]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rest = self.list.len().saturating_sub(self.index);
        (rest, Some(rest))
    }
}

impl<C: PgCell> ExactSizeIterator for PgCellIter<'_, C> {}

impl<'a, C: PgCell> IntoIterator for PgCells<'a, C> {
    type Item = C::Item;
    type IntoIter = PgCellIter<'a, C>;

    #[inline(always)]
    fn into_iter(self) -> PgCellIter<'a, C> {
        self.iter()
    }
}

/// An array of plain values that a node points to. NULL is empty.
#[derive(Clone, Copy, Debug)]
pub struct PgArray<'a, T> {
    items: *const T,
    len: usize,
    borrow: PhantomData<&'a T>,
}

impl<'a, T: Copy> PgArray<'a, T> {
    /// # Safety
    /// NULL, or `len` initialized elements that stay readable for `'a`.
    #[inline(always)]
    pub unsafe fn from_raw(items: *const T, len: c_int) -> Self {
        Self { items, len: if items.is_null() { 0 } else { len.max(0) as usize }, borrow: PhantomData }
    }

    #[inline(always)]
    pub fn len(self) -> usize {
        self.len
    }

    #[inline(always)]
    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub fn get(self, index: usize) -> Option<T> {
        self.iter().nth(index)
    }

    #[inline]
    pub fn iter(self) -> impl ExactSizeIterator<Item = T> + 'a {
        // SAFETY: `self.items` holds `self.len` readable elements for `'a`.
        unsafe { crate::guard::opt_slice(self.items, self.len) }.iter().copied()
    }
}

/// A PostgreSQL set of small integers. NULL is empty.
#[derive(Clone, Copy, Debug)]
pub struct PgSet<'a> {
    set: *const Bitmapset,
    borrow: PhantomData<&'a Bitmapset>,
}

impl Default for PgSet<'_> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<'a> PgSet<'a> {
    pub const EMPTY: Self = Self { set: core::ptr::null(), borrow: PhantomData };

    /// # Safety
    /// NULL, or a set that stays readable for `'a`.
    #[inline(always)]
    pub unsafe fn from_raw(set: *const Bitmapset) -> Self {
        Self { set, borrow: PhantomData }
    }

    /// For calls of PostgreSQL.
    #[inline(always)]
    pub fn as_ptr(self) -> *mut Bitmapset {
        self.set.cast_mut()
    }

    #[inline(always)]
    fn word(self, index: usize) -> Option<u64> {
        if self.set.is_null() {
            return None;
        }
        // SAFETY: the set is readable with `nwords` words.
        unsafe {
            let ptr = (&raw const (*self.set).words).cast::<u64>();
            crate::guard::opt_slice(ptr, (*self.set).nwords.max(0) as usize).get(index).copied()
        }
    }

    #[inline(always)]
    pub fn contains(self, member: u32) -> bool {
        self.word((member / 64) as usize).is_some_and(|word| word >> (member % 64) & 1 != 0)
    }

    pub fn words(self) -> impl Iterator<Item = u64> + 'a {
        (0..).map_while(move |index| self.word(index))
    }

    pub fn overlaps(self, other: PgSet<'_>) -> bool {
        self.words().zip(other.words()).any(|(a, b)| a & b != 0)
    }

    pub fn is_subset(self, other: PgSet<'_>) -> bool {
        self.words().enumerate().all(|(index, word)| word & !other.word(index).unwrap_or(0) == 0)
    }

    pub fn is_empty(self) -> bool {
        self.iter().next().is_none()
    }

    /// The members in ascending order.
    #[inline(always)]
    pub fn iter(self) -> PgSetIter<'a> {
        PgSetIter { set: self, index: 0, rest: self.word(0).unwrap_or(0) }
    }
}

#[derive(Debug)]
pub struct PgSetIter<'a> {
    set: PgSet<'a>,
    index: usize,
    rest: u64,
}

impl Iterator for PgSetIter<'_> {
    type Item = u32;

    #[inline(always)]
    fn next(&mut self) -> Option<u32> {
        while self.rest == 0 {
            self.index += 1;
            self.rest = self.set.word(self.index)?;
        }
        let bit = self.rest.trailing_zeros();
        self.rest &= self.rest - 1;
        Some(self.index as u32 * 64 + bit)
    }
}

impl<'a> IntoIterator for PgSet<'a> {
    type Item = u32;
    type IntoIter = PgSetIter<'a>;

    #[inline(always)]
    fn into_iter(self) -> PgSetIter<'a> {
        self.iter()
    }
}

mod tagged {
    use super::{Node, Oid, PgCell, PgRef, c_int};

    pub trait Cell<'a>: PgCell {}

    impl Cell<'_> for c_int {}
    impl Cell<'_> for Oid {}
    impl<'a> Cell<'a> for PgRef<'a, Node> {}
}

impl<'a> PgRef<'a, Node> {
    /// The list, when this node is one with cells of this kind.
    #[inline(always)]
    pub fn cells<C: tagged::Cell<'a>>(self) -> Option<PgCells<'a, C>> {
        // SAFETY: the tag gives the kind of the cells, and this borrow keeps them readable.
        (self.tag() == C::list_tag()).then(|| unsafe { PgCells::from_raw(self.as_ptr().cast()) })
    }

    #[inline(always)]
    pub fn list(self) -> Option<PgListRef<'a, Node>> {
        self.cells()
    }
}
