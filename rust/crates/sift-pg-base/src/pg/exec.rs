//! Reading PostgreSQL tuple slots.

use core::ffi::c_int;

use sift_pg_sys::{TupleTableSlot, pg_slot_desc, pg_slot_isnull, pg_slot_nvalid, pg_slot_values};

use super::externs;

/// Returns the number of attributes in `slot`'s descriptor (zero FFI, `0` when null).
///
/// # Safety
/// `slot` must be null or a live `TupleTableSlot` with an initialized `tts_tupleDescriptor`.
#[inline(always)]
pub unsafe fn slot_natts(slot: *const TupleTableSlot) -> usize {
    if slot.is_null() {
        return 0;
    }
    let desc = unsafe { pg_slot_desc(slot).cast::<sift_pg_sys::pg::TupleDescData>().as_ref() };
    desc.map_or(0, |desc| desc.natts.max(0) as usize)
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
    unsafe {
        if i32::from(pg_slot_nvalid(slot)) < attnum {
            externs::slot_getsomeattrs_int(slot, attnum as c_int);
        }
    }
}
