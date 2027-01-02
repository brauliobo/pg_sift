//! Reading PostgreSQL tuple slots.

use core::ffi::c_int;

use sift_pg_sys::{TupleTableSlot, pg_slot_isnull, pg_slot_nvalid, pg_slot_values};

use super::externs;

crate::pg_plain_fns! {
    /// Returns the raw `tts_values` pointer of `slot` (zero FFI, null when `slot` is null).
    pub slot_values(slot: *const TupleTableSlot) -> *mut usize => if slot.is_null() { core::ptr::null_mut() } else { pg_slot_values(slot) };
    /// Returns the raw `tts_isnull` pointer of `slot` (zero FFI, null when `slot` is null).
    pub slot_isnull(slot: *const TupleTableSlot) -> *mut bool => if slot.is_null() { core::ptr::null_mut() } else { pg_slot_isnull(slot) };
    /// Deforms attributes `1..=attnum` into `slot`'s `tts_values`/`tts_isnull` arrays.
    pub slot_getsomeattrs(slot: *mut TupleTableSlot, attnum: i32) -> () => if !slot.is_null() && attnum > 0 && i32::from(pg_slot_nvalid(slot)) < attnum { externs::slot_getsomeattrs_int(slot, attnum as c_int); };
}
