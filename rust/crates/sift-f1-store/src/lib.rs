#![forbid(unsafe_code)]

pub mod bound;
pub mod live;
mod live2;
pub mod space;
pub mod wire;
mod wire_cursor;

/// Isolated Format 1 directory substrate (`bm25 ⊥ f1` boundary — zero imports from `tomb` or `col/f1`).
pub mod dir_substrate {
    pub use crate::{live, space, wire};
}

pub mod abi_consts;
pub mod bm_abi_consts;
pub mod chunk_codec;
pub mod chunk_enc;
pub mod dict;
pub mod dml_leaf_consts;
pub mod enc;
pub mod f1_preagg;
pub mod gorder;
pub mod live_audit;
pub mod scan_consts;
pub mod seg_blocks;
pub mod super_leaf;
pub mod tomb;
mod tomb_dv;
mod unit;
pub mod unit_find;
pub mod ver_xstamp;
pub mod ws_abi_consts;
pub mod ws_abi_types;
