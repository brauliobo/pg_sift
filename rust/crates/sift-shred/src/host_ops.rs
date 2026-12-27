//! Pure-Rust host metadata helpers for `src/col/shred/pg_host.c`:
//! PostgreSQL array element layout metadata, recheck input function OIDs,
//! and error-save SQLSTATE codes.

use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
pub const TYPALIGN_SHORT: u8 = b's';
pub const TYPALIGN_INT: u8 = b'i';
pub const TYPALIGN_DOUBLE: u8 = b'd';

/// PostgreSQL `fmgroids.h` built-in input function OIDs.
pub const F_BOOLIN: u32 = 1242;
pub(crate) const F_INT2IN: u32 = 38;
pub const F_INT4IN: u32 = 42;
pub(crate) const F_INT8IN: u32 = 460;
pub(crate) const F_FLOAT4IN: u32 = 200;
pub const F_FLOAT8IN: u32 = 214;

/// `SiftShredType` discriminant values matching `src/col/shred/shred.h`.
pub const SHRED_BOOL: i32 = 0;
pub(crate) const SHRED_INT2: i32 = 1;
pub const SHRED_INT4: i32 = 2;
pub(crate) const SHRED_INT8: i32 = 3;
pub(crate) const SHRED_FLOAT4: i32 = 4;
pub const SHRED_FLOAT8: i32 = 5;

/// Packed PostgreSQL `ArrayMetaState` element descriptor.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PgArrayElemMeta {
    pub typlen: i16,
    pub typbyval: bool,
    pub typalign: u8,
}

/// Computes `ArrayMetaState` `(typlen, typbyval, typalign)` for a supported shred array element OID.
#[inline]
pub const fn array_elem_meta(elem_oid: u32, float8_byval: bool) -> PgArrayElemMeta {
    let typlen = match elem_oid {
        INT2OID => 2,
        INT4OID => 4,
        INT8OID => 8,
        _ => -1,
    };
    let typbyval = match elem_oid {
        INT2OID | INT4OID => true,
        INT8OID => float8_byval,
        _ => false,
    };
    let typalign = match elem_oid {
        INT2OID => TYPALIGN_SHORT,
        INT8OID => TYPALIGN_DOUBLE,
        _ => TYPALIGN_INT,
    };
    PgArrayElemMeta {
        typlen,
        typbyval,
        typalign,
    }
}

/// Returns whether `elem_oid` is an integer array element type (`int2`/`int4`/`int8`).
#[inline]
pub const fn array_elem_is_int(elem_oid: u32) -> bool {
    matches!(elem_oid, INT2OID | INT4OID | INT8OID)
}

/// Maps `SiftShredType` to its PostgreSQL scalar input function OID (`InvalidOid` = 0 for others).
#[inline]
pub const fn recheck_input_fn_oid(shred_ty: i32) -> u32 {
    match shred_ty {
        SHRED_BOOL => F_BOOLIN,
        SHRED_INT2 => F_INT2IN,
        SHRED_INT4 => F_INT4IN,
        SHRED_INT8 => F_INT8IN,
        SHRED_FLOAT4 => F_FLOAT4IN,
        SHRED_FLOAT8 => F_FLOAT8IN,
        _ => 0,
    }
}

#[inline]
const fn sixbit(ch: u8) -> i32 {
    ((ch.wrapping_sub(b'0')) & 0x3F) as i32
}

/// Maps `code_tag` in `sift_r3_recheck_save_error` to packed PostgreSQL SQLSTATE.
#[inline]
pub const fn recheck_save_sqlstate(code_tag: i32) -> i32 {
    if code_tag == 2 {
        // ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE ("22003")
        sixbit(b'2')
            | (sixbit(b'2') << 6)
            | (sixbit(b'0') << 12)
            | (sixbit(b'0') << 18)
            | (sixbit(b'3') << 24)
    } else {
        // ERRCODE_INVALID_PARAMETER_VALUE ("22023")
        sixbit(b'2')
            | (sixbit(b'2') << 6)
            | (sixbit(b'0') << 12)
            | (sixbit(b'2') << 18)
            | (sixbit(b'3') << 24)
    }
}
