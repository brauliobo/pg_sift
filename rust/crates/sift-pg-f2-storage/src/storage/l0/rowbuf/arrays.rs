//! The rows that a writer collects before it encodes them, column by column.

use core::ffi::{c_char, c_int};
use core::ops::Deref;
use core::ptr::NonNull;
type ColumnSlots<T> = Option<NonNull<Option<NonNull<T>>>>;
type Column<T> = fn(&RowBufArrays) -> ColumnSlots<T>;

use sift_pg_base::guard::{opt_slice, opt_slice_mut};

use super::{SIFT_BOUND_BYTES, SIFT_CELL_F8, SIFT_CELL_INT};
use crate::abi::sift_types::CSiftCell;

/// The arrays of a row buffer, as C reads them.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RowBufArrays {
    pub ncols: c_int,
    pub _pad0: c_int,
    pub kinds: *mut c_int,
    pub n: c_int,
    pub max: c_int,
    pub tid: *mut u64,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub subxid: *mut u32,
    pub keys: *mut [u8; SIFT_BOUND_BYTES],
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const c_char,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const c_char,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub ngroups: i16,
    pub _pad1: [u8; 6],
    pub groups: *mut i16,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub dropped_refs: bool,
    pub _pad2: [u8; 7],
    pub mem_bytes: u64,
    pub row_slot_bytes: u32,
    pub _pad3: u32,
    pub cx: *mut sift_abi::HostMemCtx,
    pub strs: [u64; 6],
}
sift_pg_base::from_zeros!(RowBufArrays);
const _: () = assert!(core::mem::size_of::<RowBufArrays>() == 272);

/// A row buffer. Anybody reads its arrays; to change them outside of this module takes `arrays_mut`, so this always
/// holds:
/// - `kinds`, `parent` and each table of columns have an entry per column or are null; `groups`, `child_off` and
///   `children` describe the groups among the columns;
/// - the array of a column is null or has room for `max` rows, or for `ecap` elements in a column of elements, and what
///   lies before row `n`, or before element `nelem` of its group, is set; so are the arrays of the rows themselves;
/// - the starts of a group are set until row `n`, ascend, and end at its `nelem`;
/// - a text and a payload are readable for their length.
#[repr(transparent)]
#[derive(Debug)]
pub struct CRowBuf(pub(super) RowBufArrays);
sift_pg_base::from_zeros!(CRowBuf);

impl Deref for CRowBuf {
    type Target = RowBufArrays;
    #[inline]
    fn deref(&self) -> &RowBufArrays {
        &self.0
    }
}

impl CRowBuf {
    /// # Safety
    /// `arrays` must hold what a row buffer promises, and nothing else may use them while it lives.
    pub const fn from_arrays(arrays: RowBufArrays) -> Self {
        Self(arrays)
    }

    /// # Safety
    /// The arrays must hold what a row buffer promises when the borrow ends.
    #[inline]
    pub const fn arrays_mut(&mut self) -> &mut RowBufArrays {
        &mut self.0
    }

    #[inline]
    pub fn rows(&self) -> usize {
        self.0.n.max(0) as usize
    }
    #[inline]
    pub fn columns(&self) -> usize {
        self.0.ncols.max(0) as usize
    }
    #[inline]
    pub fn kinds(&self) -> &[c_int] {
        // SAFETY: a row buffer has a kind per column.
        unsafe { opt_slice(self.0.kinds, self.columns()) }
    }
    #[inline]
    fn entry_at<T: Copy>(&self, table: fn(&RowBufArrays) -> Option<core::ptr::NonNull<T>>, c: usize) -> Option<T> {
        let p = table(&self.0)?;
        // SAFETY: `table` selects one of this buffer's per-column tables.
        (c < self.columns()).then(|| unsafe { p.add(c).read() })
    }
    #[inline]
    pub fn kind(&self, c: usize) -> c_int {
        self.kinds()[c]
    }
    #[inline]
    pub fn is_int(&self, c: usize) -> bool {
        self.kind(c) == SIFT_CELL_INT as c_int
    }
    #[inline]
    pub fn is_float(&self, c: usize) -> bool {
        self.kind(c) == SIFT_CELL_F8 as c_int
    }
    /// The group whose elements column `c` holds.
    #[inline]
    pub fn group_of(&self, c: usize) -> Option<usize> {
        self.entry_at(|a| core::ptr::NonNull::new(a.parent), c).and_then(|group| usize::try_from(group).ok())
    }
    #[inline]
    pub fn is_group(&self, c: usize) -> bool {
        !self.col_ptr(RowBufArrays::estart, c).is_null()
    }
    /// The columns that are groups.
    #[inline]
    pub fn groups(&self) -> &[i16] {
        // SAFETY: a row buffer lists its groups.
        unsafe { opt_slice(self.0.groups, self.0.ngroups.max(0) as usize) }
    }
    /// The columns of elements of the group at place `at` of `groups`.
    #[inline]
    pub fn members(&self, at: usize) -> &[i16] {
        // SAFETY: a row buffer has the first member of each group, and after them the number of all members.
        unsafe {
            let from = opt_slice(self.0.child_off, self.groups().len() + 1);
            let (begin, end) = (from[at] as usize, from[at + 1] as usize);
            &opt_slice(self.0.children, end)[begin..]
        }
    }
    /// The elements that the rows have in group `g`.
    #[inline]
    pub fn elems(&self, g: usize) -> usize {
        self.entry_at(|a| core::ptr::NonNull::new(a.nelem), g).map_or(0, |elems| elems as usize)
    }
    /// The first element of each row in group `g`, and after them the number of all elements.
    #[inline]
    pub fn starts(&self, g: usize) -> &[u32] {
        // SAFETY: a group has them set for each row and for the end.
        unsafe { opt_slice(self.col_ptr(RowBufArrays::estart, g), self.rows() + 1) }
    }

    /// The values of column `c`: one per row, or one per element of its group.
    #[inline]
    pub fn len_of(&self, c: usize) -> usize {
        self.group_of(c).map_or_else(|| self.rows(), |group| self.elems(group))
    }
    /// The values that the arrays of column `c` have room for.
    #[inline]
    pub(super) fn room_of(&self, c: usize) -> usize {
        match self.group_of(c) {
            Some(group) => self
                .entry_at(|a| core::ptr::NonNull::new(a.ecap), c)
                .map_or(0, |room| room as usize)
                .max(self.elems(group)),
            None => self.0.max.max(0) as usize,
        }
    }
    /// The array of column `c` in `table`; null when the column has none.
    #[inline]
    pub(super) fn col_ptr<T>(&self, table: Column<T>, c: usize) -> *mut T {
        self.entry_at(table, c).flatten().map_or(core::ptr::null_mut(), NonNull::as_ptr)
    }
    #[inline]
    fn col_slice<T>(&self, table: Column<T>, c: usize) -> &[T] {
        // SAFETY: the array of a column is set until the last value.
        unsafe { opt_slice(self.col_ptr(table, c), self.len_of(c)) }
    }
    #[inline]
    fn row_slice<T>(&self, field: fn(&RowBufArrays) -> Option<core::ptr::NonNull<T>>) -> &[T] {
        // SAFETY: each row has an entry in `field`.
        unsafe { field(&self.0).map_or(&[], |p| opt_slice(p.as_ptr(), self.rows())) }
    }
    #[inline]
    pub fn nulls(&self, c: usize) -> &[bool] {
        self.col_slice(RowBufArrays::isnull, c)
    }
    #[inline]
    pub fn ints(&self, c: usize) -> &[i64] {
        self.col_slice(RowBufArrays::i, c)
    }
    #[inline]
    pub fn floats(&self, c: usize) -> &[f64] {
        self.col_slice(RowBufArrays::f, c)
    }
    #[inline]
    pub fn texts(&self, c: usize) -> Texts<'_> {
        Texts { from: self.col_slice(RowBufArrays::s, c), lens: self.col_slice(RowBufArrays::slen, c) }
    }

    #[inline]
    pub fn tids(&self) -> &[u64] {
        self.row_slice(|a| core::ptr::NonNull::new(a.tid))
    }
    #[inline]
    pub fn xmins(&self) -> &[u32] {
        self.row_slice(|a| core::ptr::NonNull::new(a.xmin))
    }
    #[inline]
    pub fn cmins(&self) -> &[u32] {
        self.row_slice(|a| core::ptr::NonNull::new(a.cmin))
    }
    #[inline]
    pub fn keys(&self) -> &[[u8; SIFT_BOUND_BYTES]] {
        self.row_slice(|a| core::ptr::NonNull::new(a.keys))
    }
    /// The insert transaction, command and subtransaction of row `r`.
    #[inline]
    pub fn version_mut(&mut self, r: usize) -> [&mut u32; 3] {
        let n = self.rows();
        // SAFETY: each row has these, in three arrays.
        unsafe { [self.0.xmin, self.0.cmin, self.0.subxid].map(|versions| &mut opt_slice_mut(versions, n)[r]) }
    }

    /// Value `at` of column `c` as C takes it. It points into this buffer.
    #[inline]
    pub fn cell(&self, c: usize, at: usize) -> CSiftCell {
        assert!(at < self.len_of(c), "sift: a row buffer has no value {at} in column {c}");
        // SAFETY: the values of the rows are set.
        unsafe { self.written_cell(c, at) }
    }
    /// As `cell`, also for a row that is being added.
    ///
    /// # Safety
    /// Value `at` of column `c` must be set.
    #[inline]
    pub(super) unsafe fn written_cell(&self, c: usize, at: usize) -> CSiftCell {
        let room = self.room_of(c);
        assert!(at < room, "sift: a row buffer has no value {at} in column {c}");
        // SAFETY: each column array has room for `room` values, and the caller promises `at` is set.
        unsafe {
            let isnull_p = self.col_ptr(RowBufArrays::isnull, c);
            assert!(!isnull_p.is_null(), "sift: a row buffer has no value {at} in column {c}");
            let mut cell = CSiftCell { isnull: *isnull_p.add(at), ..CSiftCell::default() };
            let tag_p = self.col_ptr(RowBufArrays::tag, c);
            if !tag_p.is_null() {
                cell.tag = *tag_p.add(at);
            }
            if self.is_int(c) {
                let p = self.col_ptr(RowBufArrays::i, c);
                assert!(!p.is_null(), "sift: a row buffer has no value {at} in column {c}");
                cell.i = *p.add(at);
            } else if self.is_float(c) {
                let p = self.col_ptr(RowBufArrays::f, c);
                assert!(!p.is_null(), "sift: a row buffer has no value {at} in column {c}");
                cell.f = *p.add(at);
            } else {
                let (sp, lp) = (self.col_ptr(RowBufArrays::s, c), self.col_ptr(RowBufArrays::slen, c));
                assert!(!sp.is_null() && !lp.is_null(), "sift: a row buffer has no value {at} in column {c}");
                (cell.s, cell.slen) = (*sp.add(at), *lp.add(at));
            }
            let xp = self.col_ptr(RowBufArrays::xpay, c);
            if !xp.is_null() {
                let xlp = self.col_ptr(RowBufArrays::xplen, c);
                assert!(!xlp.is_null(), "sift: a row buffer has no value {at} in column {c}");
                (cell.xp, cell.xplen) = (*xp.add(at), *xlp.add(at));
            }
            cell
        }
    }
}

/// The texts of a column.
#[derive(Copy, Clone, Debug)]
pub struct Texts<'a> {
    from: &'a [*const c_char],
    lens: &'a [u32],
}

impl<'a> Texts<'a> {
    #[inline]
    pub fn get(self, at: usize) -> &'a [u8] {
        // SAFETY: a text of a row buffer is readable for its length, and only the buffer makes this.
        unsafe { opt_slice(self.from[at].cast(), self.lens[at] as usize) }
    }
}

pub(crate) struct RowArray<'a, T> {
    pub(crate) slot: &'a mut *mut T,
    pub(crate) cx: Option<&'a sift_abi::HostMemCtx>,
    pub(crate) room: usize,
}

impl RowBufArrays {
    pub(super) fn i(&self) -> ColumnSlots<i64> {
        NonNull::new(self.i.cast())
    }
    pub(super) fn f(&self) -> ColumnSlots<f64> {
        NonNull::new(self.f.cast())
    }
    pub(super) fn s(&self) -> ColumnSlots<*const core::ffi::c_char> {
        NonNull::new(self.s.cast())
    }
    pub(super) fn slen(&self) -> ColumnSlots<u32> {
        NonNull::new(self.slen.cast())
    }
    pub(super) fn xpay(&self) -> ColumnSlots<*const core::ffi::c_char> {
        NonNull::new(self.xpay.cast())
    }
    pub(super) fn xplen(&self) -> ColumnSlots<u32> {
        NonNull::new(self.xplen.cast())
    }
    pub(super) fn tag(&self) -> ColumnSlots<u8> {
        NonNull::new(self.tag.cast())
    }
    pub(super) fn estart(&self) -> ColumnSlots<u32> {
        NonNull::new(self.estart.cast())
    }
    pub(super) fn isnull(&self) -> ColumnSlots<bool> {
        NonNull::new(self.isnull.cast())
    }
}
