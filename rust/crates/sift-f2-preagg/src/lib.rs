#![forbid(unsafe_code)]

//! Format 2.0–2.5 `PAG2` v2..v9 SoA Preaggregate Engine (`sift-f2-preagg`):
//! - 100% `PAG2` v2..v8 backward-compatible reader & Format 2.5 v9 (`SIFT_F25_PAG2_SEEK`)
//!   64-cell micro-block + lead-key Bloom + sparse seek directory writer/reader
//! - Vectorized `FOR_BP`, `DELTA_FOR`, bitmap, zone-map, and `cond_stream` kernels
//!   via `sift-simd`
//! - Zero-UAF `Arc<PreaggCellSlab>` shared slabs & `PreaggStream` cumulative counters
//! - Multi-way merge, exact delta subtraction, distinct sets, and HLL/KLL sketches

pub mod derived_ledger_api_dir_records;
pub mod lookup_cache_records;
pub mod proj_build_records;
pub mod derived_sched_wire_types;
pub mod derived_maint_api_wire_types;
pub mod lookup_route_wire_types;
pub mod pdl_abi_types;
pub mod api_test_oracle_abi_types;
pub mod api_abi_types;
pub mod ops_abi_types;
pub mod meta_abi_types;
pub mod corr_abi_types;
pub mod contrib_cd_abi_types;
pub mod assemble;
pub mod cd_stamp;
pub mod compact;
pub mod cond_parse;
pub mod cond_stream;
pub mod contrib_tree;
pub mod corr_apply;
pub mod decl;
pub mod delta;
pub mod delta_exec;
pub mod delta_rows;
pub mod distinct;
pub mod family_meta;
pub mod fold;
pub mod freshness;
pub mod global_finish;
pub mod host_abi_types;
pub mod image;
pub mod maint_common_consts;
pub mod merge;
pub mod merge_exec;
pub mod merge_plan;
pub mod merge_runs_exec;
pub mod path;
pub mod quantile_walk;
pub mod reader;
pub mod rollup_elide;
pub mod soa;
pub mod soa_read;
pub mod spec;
pub mod spec_parse;
pub mod v2_wire_rules;
pub mod wire;

pub use crate::soa::codec::decode_u64;
pub use crate::soa::codec::encode_u64;
pub use crate::soa::codec::put_bitmap;
pub use crate::soa::pack::SIFT_PAG_SOA_MIN_CELLS;
pub use crate::soa::pack::SIFT_SOA_SLICE_BLOCKS;
pub use crate::soa::pack::SIFT_SOA_SLICE_ROW;
pub use crate::soa::pack::SIFT_SOA_SLICE_SEEK_BLOCKS;
pub use crate::soa::pack::soa_gran_pack;
pub use crate::soa::prune::DimBound;
pub use crate::soa::prune::PreaggReadSpec;
pub use crate::soa::prune::SoaBlockMeta;
pub use crate::soa::prune::SoaKeptBlock;
pub use crate::soa::prune::SoaSkipPlan;
pub use crate::soa::prune::soa_plan_blocks;
pub use crate::soa::prune::soa_try_skip;
pub use assemble::gran_cell_count;
pub use cond_stream::{CondOp, CondPred, CondTerm, CondValKind};
pub use delta::subtract_cell;
pub use merge::merge_cell;
pub use path::{
    ColDef, ColKind, ColSchema, ColStore, ColType, ListLookupDecl, MeasureFn, PreaggPathMeasure,
    PreaggPathSpec, bucket_check, dimension_kind, filter_kind, find_group, validate_paths,
    validate_sketch_path,
};
pub use soa_read::{
    PreaggSoaGran, soa_decode_planned_blocks_into, soa_decode_planned_blocks_into_soa,
    soa_gran_lead_keys, soa_gran_unpack_projected_into_soa,
};
pub use spec::{
    cube_dims_subset, cube_state_caps, date_month, month_first_day, trunc_refines, trunc_stride,
    trunc_value,
};
pub use wire::{
    DimKind, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggGroupHdr, PreaggMeasure,
    PreaggSketchSpec, SIFT_PREAGG_MAGIC, SIFT_PREAGG_PACKED_VERSION, SIFT_PREAGG_SEEK_VERSION,
    SIFT_PREAGG_SKETCH_VERSION, SIFT_PREAGG_SOA_VERSION, SIFT_PREAGG_V2_PACKED_VERSION,
    SIFT_PREAGG_V2_SKETCH_VERSION, SIFT_PREAGG_V2_VERSION, SIFT_PREAGG_VERSION, WireLayout,
    detect_wire_layout,
};
