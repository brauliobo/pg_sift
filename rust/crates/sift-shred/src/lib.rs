#![forbid(unsafe_code)]
//! `sift-shred`: pure-Rust PostgreSQL JSONB binary reader, declarative path
//! shredder, `SEC_DYN_JSONB` dynamic-key codec/pruner, and LIKE/ILIKE engine.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with byte-for-byte parity with
//! C `src/col/shred/` and `src/col/like/`.

pub mod dec;
pub mod dyn_jsonb;
mod dyn_types;
mod dyn_wire;
pub mod hash;
pub mod host;
pub mod jsonb;
mod jsonb_enc;
pub mod like_needle;
pub use like_needle as like;
pub mod numeric;
pub mod path;
pub mod schema;
pub mod shred_abi_consts;
pub mod suggest;

pub use dec::{ShredDec, f8_exact_int, int_fits};
pub use dyn_jsonb::{
    DynBuilder, DynConfig, DynPart, DynStats, DynTypeTag, DynValue, DynZone, dyn_bloom_i64,
    dyn_bloom_str,
};
pub use hash::{crc32c, sift_fib64, sift_fmix64, sift_term_hash64};
pub use jsonb::{
    JsonbContainer, JsonbValueRef, PgNumeric, PgNumericSpecial, cmp_jsonb_key, shred_held_int,
};
pub use like_needle::{
    LikeNeedle, LikeShape, LikeVerdict, fold_ascii, has_high_byte, parse_like_shape,
};
pub use path::{SpecLimits, parse_spec_with_limits};
pub use schema::{ShredNode, ShredSpec, ShredType, ovf_flags};
