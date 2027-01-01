//! Finds two rows with the same key while a unique index is built.

use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::f2::storage::abi::base::CColValue;
use crate::f2::storage::abi::structs::CSiftF2Rel;
use crate::f2::storage::l0::uniq::key::{UniqueKey, UniqueKeyValues};
use crate::f2::storage::l0::uniq::row::{ExecutorSlot, keep};
use crate::f2::storage::l0::uniq::sift_r3_uniq_key_exact;
use crate::f2::storage::l0::uniq::violation::violation;
use crate::f2::storage::root::stor::compact_prune::schema_of;
use core::ffi::{CStr, c_int};
use core::ptr::{self, NonNull};
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_LOSSY, SIFT_COLK_SCALAR};
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgError, RelFields as _, SqlState, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{self, Tuplesortstate};

const HINT: &str = "The key of a unique index is made of smallint, integer, bigint, boolean, date, timestamp, timestamptz, numeric, uuid, text and varchar (deterministic collation) columns; put other columns in INCLUDE.";

/// Sorts the keys of the rows, so that equal ones follow each other. Drop ends the sort.
#[derive(Debug)]
pub struct KeySort<'a> {
    index: &'a HostRel,
    table: &'a HostRel,
    key: UniqueKey,
    sort: NonNull<Tuplesortstate>,
    row: ExecutorSlot,
    columns: pg::TupleDesc,
}

fn unsupported(name: &[u8], type_id: u32) -> SiftError {
    // SAFETY: the function takes any number, and its text is copied.
    let kind =
        guard(|| unsafe { pg::format_type_be(type_id) }).map(|text| unsafe { CStr::from_ptr(text) }.to_string_lossy());
    let kind = match kind {
        Ok(kind) => kind,
        Err(error) => return error.into(),
    };
    let name = String::from_utf8_lossy(name);
    let message = format!("a UNIQUE sift_col index cannot have the key column \"{name}\" of type {kind}");
    PgError::new(SqlState::FEATURE_NOT_SUPPORTED, message).hint(HINT).into()
}

/// Whether every column of the key is of a type whose equal values the index can tell.
fn check_types(index: &HostRel, keys: usize) -> Result<(), SiftError> {
    for at in 0..keys {
        let (Some(column), Some(key)) = (index.column(at), index.index_key(at)) else {
            return Err(SiftError::invariant("an index has fewer columns than keys"));
        };
        if !sift_r3_uniq_key_exact(column.type_id, key.collation) {
            return Err(unsupported(column.name(), column.type_id));
        }
    }
    Ok(())
}

impl<'a> KeySort<'a> {
    /// `None` for an index that is not unique. `coordinate` is that of a parallel sort, or null.
    ///
    /// # Safety
    /// The sort lives no longer than the current context and than `coordinate`.
    pub unsafe fn new(
        table: &'a HostRel,
        index: &'a HostRel,
        participants: c_int,
        coordinate: Option<&mut crate::storage::build::core::par::CSortCoordinateData>,
    ) -> Result<Option<Self>, SiftError> {
        let Some(shape) = index.index().filter(|shape| shape.unique) else { return Ok(None) };
        check_types(index, shape.keys)?;
        let budget = (crate::host::bindings().crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, participants, 2) / 1024;
        // SAFETY: the caller vouches for the current context.
        let key = unsafe { UniqueKey::new(index, McxtRef::from_raw(ptr::null_mut()))? };
        let (mut orders, mut collations): (Vec<_>, Vec<_>) = key.order().unzip();
        let mut attnos: Vec<i16> = (1..).take(shape.keys).collect();
        let (mut nulls_first, count) = (vec![false; shape.keys], shape.keys as c_int);
        let (attnos, orders) = (attnos.as_mut_ptr(), orders.as_mut_ptr());
        let (collations, nulls_first) = (collations.as_mut_ptr(), nulls_first.as_mut_ptr());
        // SAFETY: the arrays have an entry for each key, and the sort copies them.
        unsafe {
            let (columns, sort) = guard(|| {
                let described = (*index.as_ptr().cast::<pg::RelationData>()).rd_att;
                let columns = pg::tuple_desc(count, |columns| {
                    for at in 1..=shape.keys as i16 {
                        pg::TupleDescCopyEntry(columns, at, described, at);
                    }
                });
                let (memory, coordinate) =
                    (budget as c_int, coordinate.map_or(ptr::null_mut(), |c| ptr::from_mut(c).cast()));
                let sort = pg::tuplesort_begin_heap(
                    columns,
                    count,
                    attnos,
                    orders,
                    collations,
                    nulls_first,
                    memory,
                    coordinate,
                    0,
                );
                (columns, sort)
            })?;
            let row = ExecutorSlot::new(NonNull::new(guard(|| {
                pg::MakeSingleTupleTableSlot(columns, &raw const pg::TTSOpsVirtual)
            })?))?;
            let sort = NonNull::new(sort).ok_or_else(|| SiftError::invariant("PostgreSQL made no sort"))?;
            Ok(Some(Self { index, table, key, sort, row, columns }))
        }
    }

    /// Adds the key of a row.
    ///
    /// # Safety
    /// As [`UniqueKey::values`].
    pub unsafe fn add(&mut self, values: &[core::mem::MaybeUninit<u64>], nulls: &[bool]) -> Result<(), SiftError> {
        // SAFETY: the caller vouches for the arrays.
        let n = self.key.len();
        let values = &values[..n];
        let nulls = &nulls[..n];
        if self.key.values_are_free(nulls) {
            return Ok(());
        }
        let (sort, row) = (self.sort.as_ptr(), self.row.0.as_ptr());
        // SAFETY: the slot has room for each key, and the sort copies the row.
        Ok(guard(|| unsafe {
            pg::ExecClearTuple(row);
            (*row).tts_values.cast::<core::mem::MaybeUninit<u64>>().copy_from_nonoverlapping(values.as_ptr(), n);
            (*row).tts_isnull.copy_from_nonoverlapping(nulls.as_ptr(), n);
            pg::ExecStoreVirtualTuple(row);
            pg::tuplesort_puttupleslot(sort, row);
        })?)
    }

    fn sorted_slot(&self) -> Result<ExecutorSlot, SiftError> {
        // SAFETY: the descriptor lives as long as the sort.
        unsafe {
            ExecutorSlot::new(NonNull::new(guard(|| {
                pg::MakeSingleTupleTableSlot(self.columns, &raw const pg::TTSOpsMinimalTuple)
            })?))
        }
    }

    fn next(&self, into: &ExecutorSlot) -> Result<Option<UniqueKeyValues<'_>>, SiftError> {
        let (sort, slot) = (self.sort.as_ptr(), into.0.as_ptr());
        // SAFETY: the slot has the columns of the sort. It keeps its copy of the row until it gets another one.
        unsafe {
            let found = guard(|| {
                let found = pg::tuplesort_gettupleslot(sort, true, true, slot, ptr::null_mut());
                if found {
                    pg::slot_getsomeattrs(slot, self.key.len() as c_int);
                }
                found
            })?;
            Ok(found.then(|| {
                self.key.values(
                    sift_pg_base::guard::opt_slice((*slot).tts_values, self.key.len()),
                    sift_pg_base::guard::opt_slice((*slot).tts_isnull, self.key.len()),
                )
            }))
        }
    }

    /// Ends the sort. A sort that is only `part` of a parallel one compares nothing.
    pub fn finish(self, part: bool) -> Result<(), SiftError> {
        let sort = self.sort.as_ptr();
        // SAFETY: the sort has all its rows.
        guard(|| unsafe { pg::tuplesort_performsort(sort) })?;
        if part {
            return Ok(());
        }
        let (mut slot, mut other, mut before) = (self.sorted_slot()?, self.sorted_slot()?, None::<UniqueKeyValues<'_>>);
        while let Some(key) = self.next(&slot)? {
            if let Some(before) = before
                && before.equals(&key)?
            {
                return Err(violation(self.index, self.table, &key, true));
            }
            before = Some(key);
            core::mem::swap(&mut slot, &mut other);
        }
        Ok(())
    }
}

impl Drop for KeySort<'_> {
    fn drop(&mut self) {
        let sort = self.sort.as_ptr();
        // SAFETY: this value owns the sort.
        keep(guard(|| unsafe { pg::tuplesort_end(sort) }));
    }
}

/// Whether the order of the rows in the index is that of its unique key.
pub fn order_is_unique(index: &HostRel, f: &CSiftF2Rel) -> Result<bool, SiftError> {
    let Some(shape) = index.index().filter(|shape| shape.unique && f.nkey() >= shape.keys) else {
        return Ok(false);
    };
    // SAFETY: the schema lists each column of the index.
    let columns = unsafe {
        let schema = schema_of(index)?;
        opt_slice(schema.cols_ptr(), schema.ncols_raw() as usize)
    };
    for (at, &leaf) in f.key_cols()[..shape.keys].iter().enumerate() {
        let (Some(column), Some(key)) = (index.column(at), index.index_key(at)) else { return Ok(false) };
        let def = &columns[usize::from(leaf)];
        // SAFETY: a path is null or ends with a zero byte.
        let is_whole = def.path.is_null() || unsafe { *def.path.cast::<u8>() } == 0;
        let stored = usize::try_from(def.attno).is_ok_and(|attno| attno == at + 1)
            && is_whole
            && def.lane == 0
            && def.kind == SIFT_COLK_SCALAR
            && def.flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED) == 0;
        // SAFETY: the function takes any type.
        if !stored
            || guard(|| unsafe { pg::getBaseType(column.type_id) })? == NUMERICOID
            || !sift_r3_uniq_key_exact(column.type_id, key.collation)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The error for two rows with the key `encoded`: for each column its length, or `u32::MAX` for a null, and its bytes.
pub fn order_violation(table: &HostRel, index: &HostRel, f: &CSiftF2Rel, encoded: &[u8]) -> SiftError {
    decoded(index, f, encoded, |key| violation(index, table, key, true)).unwrap_or_else(|error| error)
}

fn decoded<R>(
    index: &HostRel,
    f: &CSiftF2Rel,
    mut encoded: &[u8],
    read: impl FnOnce(&UniqueKeyValues<'_>) -> R,
) -> Result<R, SiftError> {
    let short = || SiftError::invariant("a key ends too early");
    // SAFETY: the current context outlives this call.
    let memory = unsafe { McxtRef::from_raw(ptr::null_mut()) };
    // SAFETY: the key is used only here.
    let (schema, key) = (schema_of(index)?, unsafe { UniqueKey::new(index, memory)? });
    let (mut values, mut nulls) = (Vec::with_capacity(key.len()), Vec::with_capacity(key.len()));
    for (at, &leaf) in f.key_cols()[..key.len()].iter().enumerate() {
        let (len, rest) = encoded.split_first_chunk().ok_or_else(short)?;
        let len = u32::from_ne_bytes(*len);
        nulls.push(len == u32::MAX);
        if len == u32::MAX {
            (encoded, _) = (rest, values.push(0));
            continue;
        }
        let (bytes, rest) = rest.split_at_checked(len as usize).ok_or_else(short)?;
        encoded = rest;
        let mut cell: CColValue = FromZeros::new_zeroed();
        if f.kinds()[usize::from(leaf)] == SIFT_CELL_INT as i32 {
            cell.v_bits = u64::from_ne_bytes(*bytes.first_chunk().ok_or_else(short)?);
        } else {
            (cell.v_bits, cell.len) = (bytes.as_ptr() as u64, len);
        }
        let column = index.column(at).ok_or_else(short)?;
        // SAFETY: the cell holds a value of this column. The new value lives in the memory.
        values.push(guard(|| unsafe {
            let (def, cell) = (schema.cols_ptr().add(usize::from(leaf)).cast(), (&raw const cell).cast());
            let (len, by_value) = (column.len, column.by_value);
            (crate::host::bindings().root.sift_col_values_datum)(
                def,
                column.type_id,
                len,
                by_value,
                cell,
                memory.as_ptr(),
            )
        })?);
    }
    // SAFETY: the values were made for this key.
    Ok(read(&unsafe { key.values(&values, &nulls) }))
}
