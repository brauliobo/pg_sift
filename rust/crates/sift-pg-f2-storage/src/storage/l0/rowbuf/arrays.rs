//! The rows that a writer collects before it encodes them, column by column.

use super::CColIn;
use core::ffi::{c_char, c_int};
use core::ops::Deref;
use core::ptr::NonNull;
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
    #[inline(always)]
    pub(super) fn entry_at<T: Copy>(&self, table: Option<NonNull<T>>, c: usize) -> Option<T> {
        let p = table?;
        // SAFETY: `table` selects one of this buffer's per-column tables.
        unsafe { opt_slice(p.as_ptr(), self.columns()) }.get(c).copied()
    }
    #[inline(always)]
    pub(crate) fn table_mut<T>(&mut self, table: *mut T) -> &mut [T] {
        // SAFETY: `table` is one of this buffer's per-column tables of length `columns()`.
        unsafe { opt_slice_mut(table, self.columns()) }
    }
    #[inline(always)]
    pub(super) fn col_room<T>(&self, table: *mut *mut T, c: usize) -> &[T] {
        let p = self.entry_at(NonNull::new(table), c).unwrap_or(core::ptr::null_mut());
        // SAFETY: column `c` has room for `room_of(c)` values (or is null).
        unsafe { opt_slice(p, self.room_of(c)) }
    }
    #[inline(always)]
    pub(super) fn col_room_mut<T>(&mut self, table: *mut *mut T, c: usize) -> &mut [T] {
        let p = self.entry_at(NonNull::new(table), c).unwrap_or(core::ptr::null_mut());
        // SAFETY: column `c` has room for `room_of(c)` values (or is null).
        unsafe { opt_slice_mut(p, self.room_of(c)) }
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
        self.entry_at(NonNull::new(self.0.parent), c).and_then(|group| usize::try_from(group).ok())
    }
    #[inline]
    pub fn is_group(&self, c: usize) -> bool {
        self.entry_at(NonNull::new(self.0.estart), c).is_some_and(|p| !p.is_null())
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
        self.entry_at(NonNull::new(self.0.nelem), g).map_or(0, |elems| elems as usize)
    }
    #[inline]
    pub(super) fn ecap_mut(&mut self) -> &mut [u32] {
        // SAFETY: a buffer with groups has a capacity entry per column.
        unsafe { opt_slice_mut(self.0.ecap, self.columns()) }
    }
    #[inline]
    pub(super) fn nelem_mut(&mut self) -> &mut [u32] {
        // SAFETY: a buffer with groups has an element count per column.
        unsafe { opt_slice_mut(self.0.nelem, self.columns()) }
    }
    /// The first element of each row in group `g`, and after them the number of all elements.
    #[inline]
    pub fn starts(&self, g: usize) -> &[u32] {
        // SAFETY: a group has them set for each row and for the end.
        unsafe {
            opt_slice(self.entry_at(NonNull::new(self.0.estart), g).unwrap_or(core::ptr::null_mut()), self.rows() + 1)
        }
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
            Some(group) => {
                self.entry_at(NonNull::new(self.0.ecap), c).map_or(0, |room| room as usize).max(self.elems(group))
            }
            None => self.0.max.max(0) as usize,
        }
    }
    #[inline]
    pub(super) fn column(&self, c: usize) -> CColIn {
        CColIn {
            i: self.entry_at(NonNull::new(self.0.i), c).unwrap_or(core::ptr::null_mut()).cast_const(),
            f: self.entry_at(NonNull::new(self.0.f), c).unwrap_or(core::ptr::null_mut()).cast_const(),
            s: self.entry_at(NonNull::new(self.0.s), c).unwrap_or(core::ptr::null_mut()).cast_const(),
            slen: self.entry_at(NonNull::new(self.0.slen), c).unwrap_or(core::ptr::null_mut()).cast_const(),
            isnull: self.entry_at(NonNull::new(self.0.isnull), c).unwrap_or(core::ptr::null_mut()).cast_const(),
            tag: self.entry_at(NonNull::new(self.0.tag), c).unwrap_or(core::ptr::null_mut()).cast_const(),
            eoff: self.entry_at(NonNull::new(self.0.estart), c).unwrap_or(core::ptr::null_mut()).cast_const(),
            _res0: self.entry_at(NonNull::new(self.0.xpay), c).unwrap_or(core::ptr::null_mut()).cast(),
            _res1: self.entry_at(NonNull::new(self.0.xplen), c).unwrap_or(core::ptr::null_mut()).cast(),
            ..Default::default()
        }
    }
    #[inline]
    fn row_slice<T>(&self, field: fn(&RowBufArrays) -> Option<core::ptr::NonNull<T>>) -> &[T] {
        // SAFETY: each row has an entry in `field`.
        unsafe { field(&self.0).map_or(&[], |p| opt_slice(p.as_ptr(), self.rows())) }
    }
    #[inline]
    pub fn nulls(&self, c: usize) -> &[bool] {
        self.col_room(self.0.isnull, c).get(..self.len_of(c)).unwrap_or(&[])
    }
    #[inline]
    pub fn ints(&self, c: usize) -> &[i64] {
        self.col_room(self.0.i, c).get(..self.len_of(c)).unwrap_or(&[])
    }
    #[inline]
    pub fn floats(&self, c: usize) -> &[f64] {
        self.col_room(self.0.f, c).get(..self.len_of(c)).unwrap_or(&[])
    }
    #[inline]
    pub fn texts(&self, c: usize) -> Texts<'_> {
        let len = self.len_of(c);
        Texts {
            from: self.col_room(self.0.s, c).get(..len).unwrap_or(&[]),
            lens: self.col_room(self.0.slen, c).get(..len).unwrap_or(&[]),
        }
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
        self.written_cell(c, at)
    }
    /// As `cell`, also for a row that is being added.
    ///
    /// # Safety
    /// Value `at` of column `c` must be set.
    #[inline]
    pub(super) fn written_cell(&self, c: usize, at: usize) -> CSiftCell {
        let nulls = self.col_room(self.0.isnull, c);
        assert!(at < nulls.len(), "sift: a row buffer has no value {at} in column {c}");
        let tags = self.col_room(self.0.tag, c);
        let mut cell = CSiftCell { isnull: nulls[at], tag: tags.get(at).copied().unwrap_or(0), ..CSiftCell::default() };
        let kind = self.kind(c);
        if kind == SIFT_CELL_INT as c_int {
            cell.i = self.col_room(self.0.i, c)[at];
        } else if kind == SIFT_CELL_F8 as c_int {
            cell.f = self.col_room(self.0.f, c)[at];
        } else {
            (cell.s, cell.slen) = (self.col_room(self.0.s, c)[at], self.col_room(self.0.slen, c)[at]);
        }
        let xpay = self.col_room(self.0.xpay, c);
        if !xpay.is_empty() {
            (cell.xp, cell.xplen) = (xpay[at], self.col_room(self.0.xplen, c)[at]);
        }
        cell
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
