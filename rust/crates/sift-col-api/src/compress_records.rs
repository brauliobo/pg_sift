//! Pure-Rust data records and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

use core::ffi::{c_int, c_uint};

pub const LZ4_MAX_INPUT_SIZE: usize = 0x7E00_0000;

pub const SIFT_ZSTD_DICT_MIN_SAMPLES: c_uint = 64;

pub const ZSTD_RESET_SESSION_AND_PARAMETERS: c_int = 3;

pub const ZSTD_DLM_BY_REF: c_int = 1;

pub const ZSTD_DCT_AUTO: c_int = 0;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ZstdCompressionParameters {
    pub window_log: c_uint,
    pub chain_log: c_uint,
    pub hash_log: c_uint,
    pub search_log: c_uint,
    pub min_match: c_uint,
    pub target_length: c_uint,
    pub strategy: c_int,
}
