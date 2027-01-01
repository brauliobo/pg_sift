//! Rows of a column index in memory, behind types that check what they are asked for.

use crate::common::key_to_tid;
use crate::core::batch::{SiftColRowC, SiftColRowRefC};
use crate::core::batch_copy::{batch_add_row, sift_cbatch_value};
use crate::core::{SiftCValsC, SiftColBatchC};
use crate::order::crun_key;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use core::marker::PhantomData;
use core::ops::{Deref, Range};
use core::ptr::{self, NonNull};
use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLTAG_UNKNOWN};
use sift_abi::ffi::CItemPointerData;
use sift_codec::f8_key;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

pub(crate) const NULL_VALUE: SiftColValueC = SiftColValueC {
    v: 0,
    len: 0,
    lo: 0,
    isnull: true,
    overflow: false,
    xp: ptr::null(),
    xplen: 0,
    tag: SIFT_COLTAG_UNKNOWN,
};

/// The leaves of a column index.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Columns<'a>(&'a SiftColSchema);

impl<'a> Columns<'a> {
    /// # Safety
    /// `schema` lives unchanged for `'a`, with its leaves.
    pub(crate) unsafe fn of(schema: *const SiftColSchema) -> Self {
        // SAFETY: as promised.
        Self(unsafe { &*schema })
    }

    pub(crate) fn leaves(self) -> &'a [SiftColDef] {
        // SAFETY: a schema holds this many leaves, for as long as itself.
        self.0.cols()
    }

    /// Whether rows of `other` have the same kinds of values.
    fn fits(self, other: Columns<'_>) -> bool {
        let kinds = |leaf: &SiftColDef| (leaf.parent, leaf.kind, leaf.store);
        ptr::eq(self.0, other.0) || self.leaves().iter().map(kinds).eq(other.leaves().iter().map(kinds))
    }

    pub(crate) fn check(self, row: &LeafRow<'_>) -> Result<(), SiftError> {
        if self.fits(row.columns) {
            return Ok(());
        }
        Err(SiftError::invariant("a row has the columns of another index"))
    }
}

/// Whether the values of a leaf are bytes at an address.
pub(crate) const fn is_bytes(leaf: &SiftColDef) -> bool {
    leaf.store == SIFT_COLS_STR || leaf.store == SIFT_COLS_VAR
}

/// The number that puts a value in the order of its leaf, whose values are no bytes.
pub(crate) fn sort_number(leaf: &SiftColDef, value: &SiftColValueC) -> i64 {
    if leaf.store == SIFT_COLS_INT { value.v as i64 } else { crun_key(leaf, f8_key(f64::from_bits(value.v as u64))) }
}

/// One row: a value for each leaf, and the elements of its arrays.
#[derive(Copy, Clone, Debug)]
pub(crate) struct LeafRow<'r> {
    raw: SiftColRowC,
    values: &'r [SiftColValueC],
    arrays: &'r [*mut SiftColValueC],
    columns: Columns<'r>,
}

impl<'r> LeafRow<'r> {
    /// # Safety
    /// `raw` holds a value for each leaf of `columns`, and the elements of each array. They live for `'r`, with
    /// the bytes that they point to.
    pub(crate) unsafe fn of(raw: SiftColRowC, columns: Columns<'r>) -> Self {
        // SAFETY: as promised, `raw.val` holds one value per leaf of `columns` for `'r`.
        let values = unsafe { opt_slice(raw.val, columns.leaves().len()) };
        let arrays = if raw.elem.is_null() { &[] } else { unsafe { opt_slice(raw.elem, values.len()) } };
        Self { raw, values, arrays, columns }
    }

    pub(crate) const fn raw(&self) -> &SiftColRowC {
        &self.raw
    }

    pub(crate) const fn tid(&self) -> CItemPointerData {
        self.raw.tid
    }

    pub(crate) const fn values(&self) -> &'r [SiftColValueC] {
        self.values
    }

    /// The number that puts the row in the order of `leaf`, or `None` when the value is NULL.
    pub(crate) fn number(&self, leaf: usize) -> Option<i64> {
        let (leaf, value) = (&self.columns.leaves()[leaf], &self.values[leaf]);
        (!value.isnull && !value.overflow).then(|| sort_number(leaf, value))
    }

    /// The elements of `leaf`, or `None` when the row has no array for it.
    pub(crate) fn elements(&self, leaf: usize) -> Option<&'r [SiftColValueC]> {
        let leaves = self.columns.leaves();
        let array = self.values.get(usize::try_from(leaves[leaf].parent).ok()?)?;
        let &first = self.arrays.get(leaf)?;
        // SAFETY: each array holds the number of elements given by its parent value.
        (!first.is_null()).then(|| unsafe { opt_slice(first, if array.isnull { 0 } else { array.v }) })
    }
}

/// Room for the values of one row. The next row takes the same room.
#[derive(Debug, Default)]
pub(crate) struct RowBuf {
    values: Vec<SiftColValueC>,
    elements: Vec<SiftColValueC>,
    /// Where the elements of each leaf start, if the row has an array for it.
    first: Vec<Option<usize>>,
    starts: Vec<*mut SiftColValueC>,
}

impl RowBuf {
    pub(super) fn clear(&mut self, leaves: usize) {
        self.elements.clear();
        self.values.clear();
        self.values.resize(leaves, NULL_VALUE);
        self.first.clear();
        self.first.resize(leaves, None);
    }

    pub(super) fn set(&mut self, leaf: usize, value: SiftColValueC) {
        self.values[leaf] = value;
    }

    pub(super) fn value(&self, leaf: usize) -> &SiftColValueC {
        &self.values[leaf]
    }

    pub(super) fn start_elements(&mut self, leaf: usize) {
        self.first[leaf] = Some(self.elements.len());
    }

    pub(super) fn push_element(&mut self, value: SiftColValueC) {
        self.elements.push(value);
    }

    /// # Safety
    /// The values and elements fit `columns`, and the bytes that they point to live for `'r`.
    pub(super) unsafe fn row<'r>(&'r mut self, tid: CItemPointerData, columns: Columns<'r>) -> LeafRow<'r> {
        let elements = self.elements.as_mut_ptr();
        self.starts.clear();
        self.starts.extend(self.first.iter().map(|at| at.map_or(ptr::null_mut(), |at| elements.wrapping_add(at))));
        let (val, elem) = (self.values.as_mut_ptr(), self.starts.as_mut_ptr());
        // SAFETY: as promised, and the lists have an entry for each leaf.
        unsafe { LeafRow::of(SiftColRowC { tid, ncols: self.values.len() as i32, val, elem }, columns) }
    }
}

/// What the rows of a scope segment have in place of the values of the table.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Scoped<'a> {
    /// The leaf of numbers that holds the key of the scope.
    pub leaf: usize,
    pub key: i64,
    /// The leaves that keep their values. The others are NULL.
    pub kept: &'a [bool],
}

impl Scoped<'_> {
    fn value(&self, at: usize, leaf: &SiftColDef) -> Option<SiftColValueC> {
        if at == self.leaf && !is_bytes(leaf) {
            return Some(SiftColValueC { v: self.key as usize, isnull: false, ..NULL_VALUE });
        }
        let dropped = self.kept.get(at) == Some(&false);
        (dropped && leaf.kind != SIFT_COLK_GROUP && leaf.store != SIFT_COLS_VAR).then_some(NULL_VALUE)
    }
}

/// Rows held by column.
#[derive(Debug)]
#[repr(transparent)]
pub(crate) struct RowBatch(SiftColBatchC);

impl RowBatch {
    /// # Safety
    /// `raw` is a batch of `sift_cbatch_create` that lives for `'a`, and nothing changes it for so long.
    pub(crate) const unsafe fn of<'a>(raw: *const SiftColBatchC) -> &'a Self {
        // SAFETY: as promised, and the two types have one layout.
        unsafe { &*raw.cast() }
    }

    pub(crate) const fn rows(&self) -> u32 {
        self.0.nrows
    }

    pub(crate) fn columns(&self) -> Columns<'_> {
        // SAFETY: a batch lives no longer than its schema.
        unsafe { Columns::of(self.0.schema) }
    }

    /// The addresses of the rows in the table, as numbers.
    pub(crate) fn addresses(&self) -> &[u64] {
        // SAFETY: a batch holds the address of each of its rows.
        unsafe { opt_slice(self.0.keys, self.0.nrows as usize) }
    }

    fn values(&self) -> &[SiftCValsC] {
        // SAFETY: a batch holds a list of values for each leaf of its schema.
        unsafe { opt_slice(self.0.col, self.columns().leaves().len()) }
    }

    /// The transaction and command that wrote `row`, zero when all may see it.
    pub(crate) fn version(&self, row: u32) -> [u32; 2] {
        if !self.0.hasver {
            return [0; 2];
        }
        let (rows, at) = (self.0.nrows as usize, row as usize);
        // SAFETY: a batch with versions holds both numbers for each of its rows.
        unsafe { [opt_slice(self.0.xmin, rows)[at], opt_slice(self.0.cmin, rows)[at]] }
    }

    fn value(&self, leaf: usize, slot: u32) -> SiftColValueC {
        assert!(slot < self.values()[leaf].n, "a batch has no such value");
        let mut value = NULL_VALUE;
        // SAFETY: the leaf has this value.
        unsafe { sift_cbatch_value(&raw const self.0, leaf as i32, slot, &raw mut value) };
        value
    }

    fn array(&self, leaf: usize, row: u32) -> Range<u32> {
        // SAFETY: a leaf of arrays holds where the elements of each row start, and where those of the last one end.
        let starts = unsafe { opt_slice(self.values()[leaf].eoff, self.0.nrows as usize + 1) };
        starts[row as usize]..starts[row as usize + 1]
    }

    pub(crate) fn read<'r>(&'r self, row: u32, buf: &'r mut RowBuf) -> LeafRow<'r> {
        self.read_scoped(row, None, buf)
    }

    pub(crate) fn read_scoped<'r>(&'r self, row: u32, scoped: Option<&Scoped<'_>>, buf: &'r mut RowBuf) -> LeafRow<'r> {
        let (columns, tid) = (self.columns(), key_to_tid(self.addresses()[row as usize]));
        let leaves = columns.leaves();
        buf.clear(leaves.len());
        for (at, leaf) in leaves.iter().enumerate().filter(|(_, leaf)| leaf.parent < 0) {
            buf.set(at, scoped.and_then(|scoped| scoped.value(at, leaf)).unwrap_or_else(|| self.value(at, row)));
            if leaf.kind != SIFT_COLK_GROUP {
                continue;
            }
            let array = self.array(at, row);
            for child in (at + 1..leaves.len()).filter(|&child| leaves[child].parent as usize == at) {
                buf.start_elements(child);
                buf.elements.extend(array.clone().map(|slot| self.value(child, slot)));
            }
        }
        // SAFETY: the values come from this batch, which holds the bytes that they point to.
        unsafe { buf.row(tid, columns) }
    }
}

/// A row of a batch.
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub(crate) struct RowRef<'r> {
    pub batch: &'r RowBatch,
    pub row: u32,
}

const _: () = assert!(size_of::<RowRef<'_>>() == size_of::<SiftColRowRefC>());

/// A batch that rows can be added to. It lives in a memory context.
#[derive(Debug)]
#[repr(transparent)]
pub(crate) struct BatchMut<'a> {
    batch: NonNull<RowBatch>,
    context: PhantomData<&'a mut SiftColBatchC>,
}

impl<'a> BatchMut<'a> {
    /// # Safety
    /// `raw` is null or a batch of `sift_cbatch_create` that lives for `'a`, and only this value uses it for so long.
    pub(crate) unsafe fn of(raw: *mut SiftColBatchC) -> Result<Self, SiftError> {
        let batch =
            NonNull::new(raw.cast()).ok_or_else(|| SiftError::invariant("no memory for the rows of a batch"))?;
        Ok(Self { batch, context: PhantomData })
    }

    const fn raw(&self) -> *mut SiftColBatchC {
        self.batch.as_ptr().cast()
    }

    /// Lets the rows come from any superblock and in any order.
    pub(crate) fn any_order(mut self) -> Self {
        self.take_any_order();
        self
    }

    pub(crate) fn take_any_order(&mut self) {
        // SAFETY: only this value uses the batch.
        unsafe { ((*self.raw()).keyed, (*self.raw()).unsorted) = (true, true) };
    }

    pub(crate) fn add(&mut self, row: &LeafRow<'_>, version: [u32; 2]) -> Result<(), SiftError> {
        self.columns().check(row)?;
        // SAFETY: only this value uses the batch, and the row has a value for each of its leaves.
        unsafe { batch_add_row(&mut *self.raw(), row.raw(), version) }
    }
}

impl Deref for BatchMut<'_> {
    type Target = RowBatch;

    fn deref(&self) -> &RowBatch {
        // SAFETY: the batch is live, and changes only through this value.
        unsafe { self.batch.as_ref() }
    }
}
