//! Pure-Rust scope key type classification, column validation, and 64-bit FNV-1a member hashing
//! mirroring `src/col/scope/keys.c`.

use sift_abi::pg::{
    BPCHAROID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID,
    VARCHAROID,
};

/// True for integer types (`int2`, `int4`, `int8`).
#[inline]
pub(crate) const fn is_conn_integer_type(typid: u32) -> bool {
    matches!(typid, INT2OID | INT4OID | INT8OID)
}

/// True for non-integer scope key types managed through a scope key store (`text`, `varchar`, `uuid`).
#[inline]
pub const fn keymap_type(typid: u32) -> bool {
    matches!(typid, TEXTOID | VARCHAROID | UUIDOID)
}

/// True for scope key types whose values are their own 64-bit integer codes.
#[inline]
pub const fn scope_word_type(typid: u32) -> bool {
    matches!(
        typid,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}

/// True when two scope columns belong to the same equality kind:
/// integer with integer, uuid with uuid, or text/varchar with text/varchar.
#[inline]
pub const fn keymap_same_kind(a: u32, b: u32) -> bool {
    (is_conn_integer_type(a) && is_conn_integer_type(b))
        || (a == UUIDOID && b == UUIDOID)
        || (a != UUIDOID && b != UUIDOID && keymap_type(a) && keymap_type(b))
}

/// Returns the user-facing refusal reason for a scope column, or `None` when accepted.
#[inline]
pub const fn keymap_column_refusal(
    typid: u32,
    is_domain: bool,
    is_citext: bool,
    nondet_collation: bool,
) -> Option<&'static str> {
    if is_conn_integer_type(typid) {
        return None;
    }
    if typid == BPCHAROID {
        return Some(
            "is a char(n) column, whose values are equal when they differ in blank padding: declare it text or varchar",
        );
    }
    if is_domain {
        return Some(
            "is a domain: declare the column with its base type, an integer, text, varchar or uuid",
        );
    }
    if !keymap_type(typid) {
        return Some(if is_citext {
            "is a citext column, whose values are equal when they differ in case: declare it text with a deterministic collation"
        } else {
            "is not an integer, text, varchar or uuid column"
        });
    }
    if typid != UUIDOID && nondet_collation {
        return Some(
            "has a nondeterministic collation, whose equal values may differ in their bytes: use a deterministic one (COLLATE \"C\")",
        );
    }
    None
}

/// Stable 64-bit FNV-1a hash of a text/varchar/uuid member's raw bytes, with optional
/// testing bit-mask truncation (`test_bits in 1..64`).
#[inline]
pub fn member_hash_bytes(bytes: &[u8], test_bits: i32) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    if test_bits > 0 && test_bits < 64 {
        h &= (1u64 << test_bits) - 1;
    }
    h
}
