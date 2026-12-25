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
pub mod host_ops;
pub mod jsonb;
mod jsonb_enc;
pub mod like;
mod like_needle;
pub mod numeric;
pub mod path;
pub mod schema;
pub mod shred;
mod shred_batch;
mod shred_doc;
pub mod suggest;

pub use dec::{F8_EXACT_INT, ShredDec, f8_exact_int, int_fits};
pub use dyn_jsonb::{
    DYN_RES_WIRE_SIZE, DYN_VARIANT_WIRE_SIZE, DYN_WIRE_HDR_SIZE, DYN_WIRE_SUBCOL_SIZE,
    DYN_ZONE_WIRE_SIZE, DynBuilder, DynConfig, DynPart, DynStats, DynTypeTag, DynValue, DynZone,
    SIFT_DYN_BLOB_THRESHOLD, SIFT_DYN_DEFAULT_GRAN_ROWS, SIFT_DYN_MAGIC, SIFT_DYN_SUBCOL_DEFAULT,
    SIFT_DYN_VERSION, SIFT_DYN_WIRE_LZ4, SIFT_DYN_WIRE_ZSTD, dyn_bloom_i64, dyn_bloom_str,
};
pub use hash::{crc32c, sift_fib64, sift_fmix64, sift_term_hash, sift_term_hash64};
pub use jsonb::{
    DEFAULT_MAX_DEPTH, JB_CMASK, JB_FARRAY, JB_FOBJECT, JB_FSCALAR, JB_OFFSET_STRIDE,
    JENTRY_HAS_OFF, JENTRY_ISBOOL_FALSE, JENTRY_ISBOOL_TRUE, JENTRY_ISCONTAINER, JENTRY_ISNULL,
    JENTRY_ISNUMERIC, JENTRY_ISSTRING, JENTRY_OFFLENMASK, JENTRY_TYPEMASK, JsonbArrayIter,
    JsonbContainer, JsonbObjectIter, JsonbOwned, JsonbValueRef, PgNumeric, PgNumericSpecial,
    cmp_jsonb_key, encode_pg_numeric_i64, encode_pg_numeric_str, shred_held_int, unwrap_varlena,
};
pub use like::{
    LikeNeedle, LikePattern, LikeShape, LikeVerdict, fold_ascii, has_high_byte, parse_like_shape,
};
pub use path::{
    PathStep, SpecLimits, StepKind, is_bare_char, parse_spec, parse_spec_one_level,
    parse_spec_with_limits, push_flat_key,
};
pub use schema::{
    ColDef, ColTag, DEFAULT_MAX_BYTES, DEFAULT_MAX_ELEMS, DEFAULT_MAX_KEYS, DEFAULT_TEXT_LEN,
    GroupDef, GroupKind, MAX_COLS, MAX_GROUPS, MAX_KEY_BYTES, MAX_SPEC_BYTES, MAX_STEPS,
    MAX_TEXT_LEN, Member, NO_KEY, NodeKind, ShredNode, ShredSpec, ShredState, ShredType, ovf_flags,
};
pub use shred::{
    BatchException, BatchShredder, ColData, KeyDict, ShredBatch, ShredCol, ShredDoc, ShredGroup,
    ShredKeyAction, ShredLimits, ShredPayload, ShredTarget, Shredder, expand_parents, minmax_f64,
    minmax_i64, state_bits, state_counts,
};
