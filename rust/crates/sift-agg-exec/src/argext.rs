//! Safe Rust decision, wire-header codec, and function-name resolution logic for
//! `sift.arg_max` / `sift.arg_min` (`src/agg/argext/sql.h`), `#![forbid(unsafe_code)]`.

pub const SIFT_ARG_MAX: i32 = 0;
pub const SIFT_ARG_MIN: i32 = 1;

/// Wire header size matching `SiftArgWire` (`cmp_type, val_type, collation, has, val_null` + 2-byte pad).
pub const ARGEXT_WIRE_HDR_BYTES: usize = 16;

/// Returns whether `cmp` improves upon the current winning value under `dir`.
#[inline]
#[must_use]
pub const fn argext_is_better(dir: i32, cmp_res: i32) -> bool {
    if dir == SIFT_ARG_MAX {
        cmp_res > 0
    } else {
        cmp_res < 0
    }
}

/// Decoded wire header for serialized `arg_max`/`arg_min` aggregate state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArgextWireHdr {
    pub cmp_type: u32,
    pub val_type: u32,
    pub collation: u32,
    pub has: bool,
    pub val_null: bool,
}

/// Encodes `ArgextWireHdr` into native-endian `SiftArgWire` bytes (matching C struct layout).
#[must_use]
pub fn argext_wire_encode(h: ArgextWireHdr) -> [u8; ARGEXT_WIRE_HDR_BYTES] {
    let mut out = [0u8; ARGEXT_WIRE_HDR_BYTES];
    out[0..4].copy_from_slice(&h.cmp_type.to_ne_bytes());
    out[4..8].copy_from_slice(&h.val_type.to_ne_bytes());
    out[8..12].copy_from_slice(&h.collation.to_ne_bytes());
    out[12] = u8::from(h.has);
    out[13] = u8::from(h.val_null);
    out
}

/// Decodes native-endian `SiftArgWire` bytes into `ArgextWireHdr`.
#[must_use]
pub fn argext_wire_decode(bytes: &[u8]) -> Option<ArgextWireHdr> {
    if bytes.len() < ARGEXT_WIRE_HDR_BYTES {
        return None;
    }
    let cmp_type = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let val_type = u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let collation = u32::from_ne_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    Some(ArgextWireHdr {
        cmp_type,
        val_type,
        collation,
        has: bytes[12] != 0,
        val_null: bytes[13] != 0,
    })
}

/// Classifies an `Aggref` function name in schema `sift` into `SIFT_ARG_MAX`,
/// `SIFT_ARG_MIN`, or `-1`.
#[must_use]
pub fn argext_aggref_dir(
    name: &[u8],
    in_sift_ns: bool,
    has_distinct: bool,
    has_order: bool,
    is_normal_kind: bool,
    is_variadic: bool,
) -> i32 {
    if !in_sift_ns || has_distinct || has_order || !is_normal_kind || is_variadic {
        return -1;
    }
    match name {
        b"arg_max" => SIFT_ARG_MAX,
        b"arg_min" => SIFT_ARG_MIN,
        _ => -1,
    }
}
