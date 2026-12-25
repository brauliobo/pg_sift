#![forbid(unsafe_code)]

//! Format 2.0–2.5 `PAG2` v2..v9 SoA Preaggregate Engine (`sift-f2-preagg`):
//! - 100% `PAG2` v2..v8 backward-compatible reader & Format 2.5 v9 (`SIFT_F25_PAG2_SEEK`)
//!   64-cell micro-block + lead-key Bloom + sparse seek directory writer/reader
//! - Vectorized `FOR_BP`, `DELTA_FOR`, bitmap, zone-map, and `cond_stream` kernels
//!   via `sift-simd`
//! - Zero-UAF `Arc<PreaggCellSlab>` shared slabs & `PreaggStream` cumulative counters
//! - Multi-way merge, exact delta subtraction, distinct sets, and HLL/KLL sketches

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
pub mod image;
pub mod merge;
pub mod merge_exec;
pub mod merge_plan;
pub mod merge_runs_exec;
pub mod path;
pub mod quantile_walk;
pub mod reader;
pub mod soa_codec;
pub mod soa_fact;
pub mod soa_float;
pub mod soa_pack;
pub mod soa_prune;
pub mod soa_read;
pub mod spec;
pub mod spec_parse;
pub mod stream;
pub mod wire;

pub use assemble::{assemble_section, assemble_section_legacy, gran_cell_count};
pub use cond_stream::{CondColData, CondOp, CondPred, CondTerm, CondValKind, eval_cond_batch};
pub use delta::{DeletedRow, apply_row_deletes, subtract_cell, subtract_sections};
pub use distinct::{
    DistinctSet, SketchState, decode_distinct_values, decode_int_distinct, remap_dict_distinct,
    retract_int_distinct, write_sorted_int_set,
};
pub use family_meta::{
    PreaggCellCounts, PreaggCellCountsHdr, PreaggCubeMeta, PreaggFamilyMeta, PreaggFamilyMetaHdr,
    PreaggGranCount, PreaggRouteInput, cube_route_cost, serialize_cell_counts,
    serialize_family_meta,
};
pub use merge::{
    DictRemap, MergePartInput, PreaggGranularity, coalesce_fragmented_slices, merge_cell,
    merge_dictionaries, merge_sections,
};
pub use path::{
    ColDef, ColKind, ColSchema, ColStore, ColType, ListLookupDecl, MeasureFn, PreaggPathMeasure,
    PreaggPathSpec, PreaggPaths, bucket_check, dimension_kind, filter_kind, find_group, find_leaf,
    numeric_leaf, validate_paths, validate_sketch_path,
};
pub use reader::{
    BytesPartSource, PartDict, PreaggCellSlab, PreaggGran, PreaggGranCells, PreaggPartReader,
    PreaggPartSource, SharedDimCacheEntry, SharedPreaggScanCache,
};
pub use soa_codec::{decode_u64, encode_u64, get_bitmap, put_bitmap};
pub use soa_pack::{
    SIFT_PAG_SOA_BLK_MAX, SIFT_PAG_SOA_BLK_MIN, SIFT_PAG_SOA_MICRO_MAX, SIFT_PAG_SOA_MICRO_MIN,
    SIFT_PAG_SOA_MIN_CELLS, SIFT_PAG_SOA_SEEK_MIN_KEYS, SIFT_SOA_SLICE_BLOCKS, SIFT_SOA_SLICE_ROW,
    SIFT_SOA_SLICE_SEEK_BLOCKS, SoaPackOptions, soa_gran_pack, soa_should_use,
};
pub use soa_prune::{
    DimBound, PreaggReadSpec, SoaBlockMeta, SoaDecodeStats, SoaSkipVerdict, block_matches,
    filter_blocks, parse_block_dir, soa_try_skip,
};
pub use soa_read::{
    PreaggSoaGran, SoaReuseResult, SoaUnpackResult, soa_gran_lead_keys, soa_gran_unpack_projected,
    soa_gran_unpack_projected_into_soa,
};
pub use spec::{
    PreaggPlan, add_per_fact_rollups, add_rollup_prefixes, build_plan_from_spec,
    cube_cal_transforms, cube_dims_hash, cube_dims_subset, cube_state_caps, date_month,
    month_first_day, trunc_aligned, trunc_refines, trunc_stride, trunc_value,
};
pub use stream::{ColInput, PreaggStream};
pub use wire::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggDistRef, PreaggElemEnum,
    PreaggGranNulls, PreaggGroupHdr, PreaggMeasure, PreaggSecHdr, PreaggSketchRef,
    PreaggSketchSpec, SIFT_PREAGG_MAGIC, SIFT_PREAGG_PACKED_VERSION, SIFT_PREAGG_SEEK_VERSION,
    SIFT_PREAGG_SKETCH_VERSION, SIFT_PREAGG_SOA_VERSION, SIFT_PREAGG_V2_PACKED_VERSION,
    SIFT_PREAGG_V2_SKETCH_VERSION, SIFT_PREAGG_V2_VERSION, SIFT_PREAGG_VERSION, SketchKind,
    WireLayout, detect_wire_layout, lead_bloom_bits,
};
