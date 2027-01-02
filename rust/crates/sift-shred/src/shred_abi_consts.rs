//! Pure-Rust JSONB shredder ABI constants (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_SHRED_MAX_STEPS: usize = 16;
pub const MAX_FRAMES: usize = 2 * SIFT_SHRED_MAX_STEPS + 2;
pub const SIFT_SHRED_DEFAULT_ELEMS: u32 = 1 << 20;
pub const SIFT_SHRED_DEFAULT_BYTES: u32 = 16 << 20;
pub const SIFT_SHRED_DEFAULT_KEYS: u32 = 65_536;
pub const SIFT_SHRED_MAX_KEY_BYTES: i64 = 255;
pub const SIFT_SHRED_NO_KEY: u32 = u32::MAX;
pub const SIFT_SHRED_RETAIN: u32 = 64 * 1024;
pub const PAY_HT_MIN_PAYLOADS: u32 = 16;
pub const PAY_STANDALONE_MIN: u32 = 8193;
pub const SIFT_SHRED_BOOL: c_int = 0;
pub const SIFT_SHRED_INT2: c_int = 1;
pub const SIFT_SHRED_INT4: c_int = 2;
pub const SIFT_SHRED_INT8: c_int = 3;
pub const SIFT_SHRED_FLOAT4: c_int = 4;
pub const SIFT_SHRED_FLOAT8: c_int = 5;
pub const SIFT_SHRED_TEXT: c_int = 6;
pub const SIFT_SHRED_ASTEXT: c_int = 7;
pub const SIFT_SHRED_ABSENT: u8 = 0;
pub const SIFT_SHRED_NULL: u8 = 1;
pub const SIFT_SHRED_OVF_SHAPE: u32 = 0x01;
pub const SIFT_SHRED_OVF_TYPE: u32 = 0x02;
pub const SIFT_SHRED_OVF_RANGE: u32 = 0x04;
pub const SIFT_SHRED_OVF_LENGTH: u32 = 0x08;
pub const SIFT_SHRED_OVF_TRUNC: u32 = 0x10;
pub const SIFT_SHRED_OVF_KEYS: u32 = 0x20;
pub const SIFT_SHRED_MAP: c_int = 2;
pub const N_OBJ: c_int = 0;
pub const N_LEAF: c_int = 1;
pub const N_LIST: c_int = 2;
pub const N_MAP: c_int = 3;
pub const SIFT_SHRED_SKIP: c_int = 0;
pub const SIFT_SHRED_TAKE: c_int = 1;
pub const SIFT_SHRED_STOP: c_int = 2;
