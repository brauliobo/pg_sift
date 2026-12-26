//! Format 2 granule encoding, decoding, filtering, promotion, and vectorized access.

pub mod api;
pub mod codes;
pub mod core;
pub mod dec;
pub mod enc;
pub mod enc_str;
pub mod filter;
pub mod frame;
pub mod fsst;
pub mod part;
pub mod promo;
pub mod put;
pub mod str_simd;
pub mod vec;
