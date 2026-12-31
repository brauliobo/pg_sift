//! Rows of a table, read by the server's table access method.

use core::{marker::PhantomData, ops::ControlFlow, ops::Range, ptr::null_mut};
use sift_abi::hash::SIFT_FIB64;
use sift_pg_sys::pg::{
    self, ArrayType, Datum, DatumGetPointer, HeapTuple, InterruptPending, Relation, RelationData, RelationGetDescr,
    ScanDirection, Snapshot, TupleDescAttr, TupleTableSlot, VARDATA_ANY, VARSIZE, VARSIZE_ANY_EXHDR,
};

use super::{Pg, PgError, guard_with};

/// An open table and the snapshot its rows are read with.
#[derive(Clone, Copy, Debug)]
pub struct TableRows<'a> {
    table: Relation,
    snapshot: Snapshot,
    borrow: PhantomData<&'a RelationData>,
}

impl TableRows<'_> {
    /// Without a snapshot the active one is used.
    ///
    /// # Safety
    /// For `'a` the table must stay open and locked, and the snapshot registered or active.
    #[inline]
    pub const unsafe fn new(table: Relation, snapshot: Snapshot) -> Self {
        Self { table, snapshot, borrow: PhantomData }
    }

    /// Calls `each` for the visible rows of `blocks`, or of the whole table, until it breaks.
    ///
    /// After an error the scan stays open until the transaction or subtransaction rolls back.
    ///
    /// # Safety
    /// As [`guard_with`]: `each` holds no value that needs `Drop` while it passes the token on.
    pub unsafe fn scan(
        self,
        blocks: Option<Range<u32>>,
        mut each: impl FnMut(Pg<'_>, TableRow<'_>) -> ControlFlow<()>,
    ) -> Result<(), PgError> {
        let blocks = blocks.map(|blocks| (blocks.start, blocks.end.saturating_sub(blocks.start)));
        // SAFETY: the table and the snapshot are live, and `each` follows the contract of the token.
        unsafe {
            guard_with(|token| {
                let snapshot = if self.snapshot.is_null() { pg::GetActiveSnapshot() } else { self.snapshot };
                let scan = match blocks {
                    None => pg::table_beginscan(self.table, snapshot, 0, null_mut()),
                    Some((start, count)) => {
                        let scan = pg::table_beginscan_strat(self.table, snapshot, 0, null_mut(), true, false);
                        pg::heap_setscanlimits(scan, start, count);
                        scan
                    }
                };
                let slot = pg::table_slot_create(self.table, null_mut());
                loop {
                    if (&raw const InterruptPending).read_volatile() != 0 {
                        pg::ProcessInterrupts();
                    }
                    if !pg::table_scan_getnextslot(scan, ScanDirection::ForwardScanDirection, slot)
                        || each(token, TableRow::new(&mut *slot)).is_break()
                    {
                        break;
                    }
                }
                pg::ExecDropSingleTupleTableSlot(slot);
                pg::table_endscan(scan);
            })
        }
    }

    /// As [`Self::scan`], but `each` can fail. Its first error ends the scan and is returned.
    ///
    /// # Safety
    /// As [`Self::scan`].
    pub unsafe fn try_scan<E: From<PgError>>(
        self,
        blocks: Option<Range<u32>>,
        mut each: impl FnMut(Pg<'_>, TableRow<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut done = Ok(());
        // SAFETY: the caller passes on the contract, and the error is kept outside the guard.
        unsafe {
            self.scan(blocks, |token, row| {
                done = each(token, row);
                if done.is_ok() { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            })?;
        }
        done
    }

    /// Calls `each` for rows of the table that are already in memory.
    ///
    /// # Safety
    /// The tuples must be live rows of the table. For `each` see [`Self::scan`].
    pub unsafe fn stored(
        self,
        mut tuples: impl Iterator<Item = HeapTuple>,
        mut each: impl FnMut(Pg<'_>, TableRow<'_>),
    ) -> Result<(), PgError> {
        // SAFETY: the caller passes rows of this open table.
        unsafe {
            guard_with(|token| {
                let slot = pg::MakeSingleTupleTableSlot(RelationGetDescr(self.table), &raw const pg::TTSOpsHeapTuple);
                for tuple in &mut tuples {
                    pg::ExecStoreHeapTuple(tuple, slot, false);
                    each(token, TableRow::new(&mut *slot));
                }
                pg::ExecDropSingleTupleTableSlot(slot);
            })
        }
    }
}

/// A row in the slot of a running scan.
#[derive(Clone, Copy, Debug)]
pub struct TableRow<'r> {
    slot: *mut TupleTableSlot,
    borrow: PhantomData<&'r TupleTableSlot>,
}

impl<'r> TableRow<'r> {
    /// # Safety
    /// The slot must hold a row for `'r`.
    #[inline]
    pub const unsafe fn new(slot: &'r mut TupleTableSlot) -> Self {
        Self { slot, borrow: PhantomData }
    }

    /// The block and the offset where the row is stored.
    #[inline]
    pub fn address(self) -> (u32, u16) {
        // SAFETY: the slot holds a row for the borrow.
        let address = unsafe { (*self.slot).tts_tid };
        (u32::from(address.ip_blkid.bi_hi) << 16 | u32::from(address.ip_blkid.bi_lo), address.ip_posid)
    }

    /// The same as one number: the block above 16 bits of the offset.
    #[inline]
    pub fn tid(self) -> u64 {
        let (block, offset) = self.address();
        u64::from(block) << 16 | u64::from(offset)
    }

    /// Makes it the row that the expressions of `context` read.
    pub(super) const fn read_by(self, context: &mut pg::ExprContext) {
        context.ecxt_scantuple = self.slot;
    }

    /// The values of all columns, with `None` for NULL.
    pub fn values(self, token: Pg<'_>) -> impl Iterator<Item = Option<RowValue<'r>>> {
        // SAFETY: the slot holds a row for the borrow.
        let columns = unsafe { (*(*self.slot).tts_tupleDescriptor).natts };
        (1..=columns as i16).map(move |attribute| self.value(token, attribute))
    }

    /// The value of a column, or `None` for NULL. Raises an error for a column the table does not have.
    #[inline]
    pub fn value(self, _: Pg<'_>, attribute: i16) -> Option<RowValue<'r>> {
        // SAFETY: the slot holds a row for the borrow, and the attribute is checked against its descriptor.
        unsafe {
            let descriptor = (*self.slot).tts_tupleDescriptor;
            if attribute < 1 || i32::from(attribute) > (*descriptor).natts {
                pg::raise(|| _ = pg::errmsg_internal(c"invalid attribute number %d".as_ptr(), i32::from(attribute)));
            }
            let mut is_null = false;
            let datum = pg::slot_getattr(self.slot, i32::from(attribute), &mut is_null);
            let column = &*TupleDescAttr(descriptor, attribute as usize - 1);
            (!is_null).then_some(RowValue {
                datum,
                type_id: column.atttypid,
                length: column.attlen,
                by_value: column.attbyval,
                borrow: PhantomData,
            })
        }
    }
}

/// A value that is not NULL, with its type.
#[derive(Clone, Copy, Debug)]
pub struct RowValue<'r> {
    datum: Datum,
    type_id: u32,
    length: i16,
    by_value: bool,
    borrow: PhantomData<&'r ()>,
}

impl RowValue<'_> {
    #[inline]
    pub const fn type_id(self) -> u32 {
        self.type_id
    }

    #[inline]
    pub const fn datum(self) -> Datum {
        self.datum
    }

    /// A hash of the stored bytes: values that are equal but stored differently can differ.
    #[inline]
    pub fn hash(self, _: Pg<'_>) -> u64 {
        if self.by_value {
            return (self.datum as u64).wrapping_mul(SIFT_FIB64);
        }
        // SAFETY: a value that is not passed by value is `length` bytes, or a varlena when that is negative.
        unsafe {
            let stored = DatumGetPointer::<pg::varlena>(self.datum);
            if self.length > 0 {
                return pg::hash_bytes_extended(stored.cast(), i32::from(self.length), 0);
            }
            let plain = pg::pg_detoast_datum_packed(stored);
            pg::hash_bytes_extended(VARDATA_ANY(plain.cast()).cast(), VARSIZE_ANY_EXHDR(plain.cast()) as i32, 0)
        }
    }

    /// Reads the value as an array, or returns `None` when it is of another type.
    #[inline]
    pub fn read_array<R: 'static>(self, _: Pg<'_>, read: impl FnOnce(ArrayValue<'_>) -> R) -> Option<R> {
        // SAFETY: the type of the value is an array type, and the plain copy lives while `read` runs.
        unsafe {
            if pg::get_element_type(self.type_id) == pg::InvalidOid {
                return None;
            }
            let array = pg::pg_detoast_datum(DatumGetPointer(self.datum)).cast();
            Some(read(ArrayValue { array, borrow: PhantomData }))
        }
    }
}

/// An array in memory.
#[derive(Clone, Copy, Debug)]
pub struct ArrayValue<'r> {
    array: *mut ArrayType,
    borrow: PhantomData<&'r ArrayType>,
}

impl ArrayValue<'_> {
    #[inline]
    pub fn size(self) -> usize {
        // SAFETY: the array is a plain varlena for the borrow.
        unsafe { VARSIZE(self.array.cast()) }
    }

    #[inline]
    pub fn hash(self) -> u64 {
        // SAFETY: the array has as many bytes as its header says.
        unsafe { pg::hash_bytes_extended(self.array.cast(), self.size() as i32, 0) }
    }

    /// Calls `each` for the elements, with `None` for NULL, until it breaks.
    pub fn elements(self, _: Pg<'_>, mut each: impl FnMut(Option<RowValue<'_>>) -> ControlFlow<()>) {
        // SAFETY: the array lives while the iterator runs, and its elements have the type that it names.
        unsafe {
            let type_id = (*self.array).elemtype;
            let (mut length, mut by_value) = (0, false);
            pg::get_typlenbyval(type_id, &raw mut length, &raw mut by_value);
            let iterator = pg::array_create_iterator(self.array, 0, null_mut());
            let (mut datum, mut is_null) = (0, false);
            while pg::array_iterate(iterator, &raw mut datum, &raw mut is_null) {
                let value = RowValue { datum, type_id, length, by_value, borrow: PhantomData };
                if each((!is_null).then_some(value)).is_break() {
                    break;
                }
            }
            pg::array_free_iterator(iterator);
        }
    }
}
