#![forbid(unsafe_code)]

pub mod abi_bm_abi_types;
pub mod abi_src_abi_types;
pub mod ahead;
pub mod bound;
pub mod build_pg_ops_records;
pub mod conn_keys_probe_records;
pub mod core_store_card_wire_types;
pub mod dml_leaf_abi_types;
pub mod dml_scan_reader_abi_types;
pub mod engine_planner_wire_types;
pub mod keycols_cube_records;
pub mod keycols_gorder_point_records;
pub mod lane;
pub mod live;
pub mod pagg_records;
pub mod root_c_logic_exports_wire_types;
pub mod seg_net_records;
pub mod space;
pub mod store_abi_types;
pub mod store_eng_records;
pub mod store_host_wire_types;
pub mod store_space_relocation_records;
pub mod tomb_ops_records;
pub mod track_transaction_hooks_records;
pub mod wire;

/// Isolated Format 1 directory substrate (`bm25 ⊥ f1` boundary — zero imports from `tomb` or `col/f1`).
pub mod dir_substrate {
    pub use crate::{live, space, wire};
}

pub mod abi_consts;
pub mod bm_abi_consts;
pub mod chunk;
pub mod chunk_codec;
pub mod chunk_enc;
pub mod dict;
pub mod dirchain;
pub mod dml_leaf_consts;
pub mod enc;
pub mod f1_preagg;
pub mod gorder;
pub mod live_audit;
pub mod mirror;
pub mod scan_consts;
pub mod seg_blocks;
pub mod seg_header;
pub mod super_leaf;
pub mod tomb;
mod tomb_dv;
mod unit;
pub mod unit_find;
pub mod ver_xstamp;
pub mod ws_abi_consts;
pub mod ws_abi_types;
