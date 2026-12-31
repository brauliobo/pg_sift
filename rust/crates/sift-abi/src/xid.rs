//! PostgreSQL transaction id order (`TransactionIdPrecedes` and friends): special ids compare as
//! plain integers, normal ids modulo 2^32.

pub const XID_STATUS_RUNNING: i32 = 5;

use crate::pg::FIRST_NORMAL_XID;

#[inline]
pub const fn xid_is_normal(xid: u32) -> bool {
    xid >= FIRST_NORMAL_XID
}

#[inline]
const fn xid_diff(a: u32, b: u32) -> i64 {
    if xid_is_normal(a) && xid_is_normal(b) { a.wrapping_sub(b) as i32 as i64 } else { a as i64 - b as i64 }
}

#[inline]
pub const fn xid_precedes(a: u32, b: u32) -> bool {
    xid_diff(a, b) < 0
}

#[inline]
pub const fn xid_precedes_or_equals(a: u32, b: u32) -> bool {
    xid_diff(a, b) <= 0
}

#[inline]
pub const fn xid_follows(a: u32, b: u32) -> bool {
    xid_diff(a, b) > 0
}

#[inline]
pub const fn xid_follows_or_equals(a: u32, b: u32) -> bool {
    xid_diff(a, b) >= 0
}

/// Multixact ids have no special values: all of them compare modulo 2^32.
#[inline]
pub const fn mxid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[inline]
pub const fn fxid_is_normal(fxid: u64) -> bool {
    xid_is_normal(fxid as u32)
}

/// The transaction before `fxid`, past the special ones, which every epoch would have again.
#[inline]
pub const fn fxid_before(fxid: u64) -> u64 {
    let mut before = fxid.wrapping_sub(1);
    while before >= FIRST_NORMAL_XID as u64 && (before as u32) < FIRST_NORMAL_XID {
        before -= 1;
    }
    before
}

/// The older of two full transaction ids. A frozen or missing id never hides a normal one.
#[inline]
pub const fn fxid_older(a: u64, b: u64) -> u64 {
    match (fxid_is_normal(a), fxid_is_normal(b)) {
        (true, true) => {
            if b < a {
                b
            } else {
                a
            }
        }
        (true, false) => a,
        (false, true) => b,
        (false, false) => {
            if a != 0 {
                a
            } else {
                b
            }
        }
    }
}
