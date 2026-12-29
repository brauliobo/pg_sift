//! Direct PostgreSQL 17/18/19-portable executor, slot, index scan, and datum helpers.

use core::ffi::c_int;

use sift_abi::handles::{HeapTupleData, Varlena};
use sift_pg_sys::{
    IndexScanDescData, TupleDescData, TupleTableSlot, pg_layout, pg_slot_desc, pg_slot_flags,
    pg_slot_isnull, pg_slot_nvalid, pg_slot_table_oid, pg_slot_values, pg_tupdesc_natts,
};

use super::externs;

/// Checks remaining C stack space via `check_stack_depth()` (may `ereport(ERROR)`).
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; wrap in [`super::pg_try_call`] if
/// stack overflow must be caught as `SiftError`.
#[inline(always)]
pub unsafe fn check_stack_depth() {
    // SAFETY: Caller guarantees a PG backend thread.
    unsafe { externs::check_stack_depth() };
}

/// Returns the `TupleDesc` pointer of `slot` (zero FFI, null when `slot` is null).
///
/// # Safety
/// `slot` must be null or a live `TupleTableSlot`.
#[inline(always)]
pub unsafe fn slot_desc(slot: *const TupleTableSlot) -> *mut TupleDescData {
    if slot.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: Caller guarantees `slot` is live.
    unsafe { pg_slot_desc(slot) }
}

/// Returns the number of attributes in `slot`'s descriptor (zero FFI, `0` when null).
///
/// # Safety
/// `slot` must be null or a live `TupleTableSlot` with an initialized `tts_tupleDescriptor`.
#[inline(always)]
pub unsafe fn slot_natts(slot: *const TupleTableSlot) -> usize {
    if slot.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `slot` and its descriptor are live.
    let desc = unsafe { pg_slot_desc(slot) };
    if desc.is_null() {
        return 0;
    }
    // SAFETY: `desc` is non-null and live.
    unsafe { pg_tupdesc_natts(desc).max(0) as usize }
}

/// Returns the raw `tts_values` pointer of `slot` (zero FFI, null when `slot` is null).
///
/// # Safety
/// `slot` must be null or a live `TupleTableSlot`.
#[inline(always)]
pub unsafe fn slot_values(slot: *const TupleTableSlot) -> *mut usize {
    if slot.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: Caller guarantees `slot` is live.
    unsafe { pg_slot_values(slot) }
}

/// Returns the raw `tts_isnull` pointer of `slot` (zero FFI, null when `slot` is null).
///
/// # Safety
/// `slot` must be null or a live `TupleTableSlot`.
#[inline(always)]
pub unsafe fn slot_isnull(slot: *const TupleTableSlot) -> *mut bool {
    if slot.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: Caller guarantees `slot` is live.
    unsafe { pg_slot_isnull(slot) }
}

/// Returns `true` when `slot` is null or `TTS_FLAG_EMPTY` is set on `slot` (zero FFI).
///
/// # Safety
/// `slot` must be null or a live `TupleTableSlot`.
#[inline(always)]
pub unsafe fn slot_is_empty(slot: *const TupleTableSlot) -> bool {
    if slot.is_null() {
        return true;
    }
    // SAFETY: Caller guarantees `slot` is live.
    (unsafe { pg_slot_flags(slot) } & (pg_layout().tts_flag_empty as u16)) != 0
}

/// Returns `tts_tableOid` of `slot` (zero FFI, `InvalidOid` when `slot` is null).
///
/// # Safety
/// `slot` must be null or a live `TupleTableSlot`.
#[inline(always)]
pub unsafe fn slot_table_oid(slot: *const TupleTableSlot) -> u32 {
    if slot.is_null() {
        return pg_layout().invalidoid;
    }
    // SAFETY: Caller guarantees `slot` is live.
    unsafe { pg_slot_table_oid(slot) }
}

/// Deforms attributes `1..=attnum` into `slot`'s `tts_values`/`tts_isnull` arrays.
///
/// Mirrors PostgreSQL's inline `slot_getsomeattrs()` guard (`slot->tts_nvalid < attnum`):
/// `slot_getsomeattrs_int()` asserts `slot->tts_nvalid < attnum` and assumes the slot has
/// not already deformed or materialized past `attnum`.
///
/// # Safety
/// `slot` must be null or a live non-empty `TupleTableSlot`.
#[inline(always)]
pub unsafe fn slot_getsomeattrs(slot: *mut TupleTableSlot, attnum: i32) {
    if slot.is_null() || attnum <= 0 {
        return;
    }
    // SAFETY: Caller guarantees `slot` is live and `attnum` is in range.
    if i32::from(unsafe { pg_slot_nvalid(slot) }) < attnum {
        unsafe { externs::slot_getsomeattrs_int(slot, attnum as c_int) };
    }
}

/// Stores `tuple` into `slot` via `ExecStoreHeapTuple()`.
///
/// # Safety
/// `tuple` and `slot` must be live; `should_free` controls ownership transfer.
#[inline(always)]
pub unsafe fn slot_store_heap(
    tuple: *mut HeapTupleData,
    slot: *mut TupleTableSlot,
    should_free: bool,
) -> *mut TupleTableSlot {
    // SAFETY: Caller guarantees `tuple` and `slot` are live.
    unsafe { externs::ExecStoreHeapTuple(tuple, slot, should_free) }
}

/// Detoasts and copies `datum` via `pg_detoast_datum_copy()`.
///
/// # Safety
/// `datum` must be a valid varlena pointer. May `ereport(ERROR)`.
#[inline(always)]
pub unsafe fn detoast_datum_copy(datum: *mut Varlena) -> *mut Varlena {
    // SAFETY: Caller guarantees `datum` is a live varlena pointer.
    unsafe { externs::pg_detoast_datum_copy(datum) }
}

/// Detoasts a byte slice of `datum` via `pg_detoast_datum_slice()`.
///
/// # Safety
/// `datum` must be a valid varlena pointer. May `ereport(ERROR)`.
#[inline(always)]
pub unsafe fn detoast_datum_slice(datum: *mut Varlena, first: i32, count: i32) -> *mut Varlena {
    // SAFETY: Caller guarantees `datum` is a live varlena pointer.
    unsafe { externs::pg_detoast_datum_slice(datum, first, count) }
}

/// Compares two PostgreSQL `Datum`s bitwise via `datumIsEqual()`.
///
/// # Safety
/// Both datums must match `(typ_by_val, typ_len)`.
#[inline(always)]
pub unsafe fn datum_is_equal(a: usize, b: usize, typ_by_val: bool, typ_len: i32) -> bool {
    // SAFETY: Caller guarantees both datums match `(typ_by_val, typ_len)`.
    unsafe { externs::datumIsEqual(a, b, typ_by_val, typ_len as c_int) }
}

/// Fetches the next TID from an `IndexScanDesc` via `index_getnext_tid()`.
///
/// # Safety
/// `scan` must be a live `IndexScanDesc`.
#[inline(always)]
pub unsafe fn index_getnext_tid(scan: *mut IndexScanDescData, direction: i32) -> *mut u8 {
    // SAFETY: Caller guarantees `scan` is live.
    unsafe { externs::index_getnext_tid(scan, direction as c_int) }
}
