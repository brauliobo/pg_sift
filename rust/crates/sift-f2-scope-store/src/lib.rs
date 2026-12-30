#![forbid(unsafe_code)]

//! Format 2.0–2.5 Scope Summary Store (`sift-f2-scope-store`):
//!
//! - [`chunk_planes`]: Byte-plane transposition (`chunk_planes`, `chunk_plane_spans`),
//!   L1 exact-member delta transposition, and span validation.
//! - [`chunk_wire`]: Exact Format 2.0–2.5 wire structures for `SCT2` v4..v6
//!   (`ScopeChunkTreeHdr`, `ScopeKeyRangeChunk`, `ScopeChunkExtent`, `ScopeSubChunk`,
//!   `ScopeOptSubEntry`, `ScopeCowDir`/`ScopeCowSpan`, `ScopeEmSpan` + delta-varint EM codec).
//! - [`opt_dir`]: `SEC_SCOPE_OPT_DIR` 8 KiB LZ4-9 blocks + 64 KiB ZSTD opt sub-chunks
//!   bridging directly to `sift_f2_cube::opt_stream`.
//! - [`chunk_tree`]: `ChunkTree` (`SCT2` v4..v6) packer, reader, verifier, cursor
//!   navigation (`ScopeChunkCursor`), `ChunkCow` CoW directory & repack metrics, and
//!   WAL-backed `ChunkTreeStore` with tail relocation (`am_tail`).
//! - [`delta_journal`]: `SEC_SCOPE_DELTA_JOURNAL` (`SDJ1` v1) persistent O(delta)
//!   journal + `SEC_SCOPE_ABSORBED` (`SABS`/`SABD`) settled delete/delta absorption.
//! - [`hot_cache`]: Bounded, key-validated, `'static`, `Arc`-backed [`HotCache`]
//!   with generation invalidation and zero dangling pointers.
//! - [`lineage`]: `ScopeLineage` (`SLNG` v1 + `TransformEventWire` handoff),
//!   `CompactionBridge` (retired part resolution & replacement skip-set), and
//!   `ScopeImpactPlan`.
//! - [`overlay`]: `ScopeOverlay` (merging committed chunks + delta journal + live
//!   uncommitted deltas without double-subtracting absorbed rows), `ScopeRouter`,
//!   and `PairProbe` / `ScopeMemberLookup`.
//! - [`spill`]: `Lz4SpillFile` (`SLZ4`), `HandoffChannel`, memory-bounded external
//!   `PairSpool`, and `TwoHopResolver`.
//! - [`plan_synopsis`]: `SiftScopePlanSynopsis` (`SPSY` v1) emitter/updater/Block-0
//!   tail applier and `SiblingPreaggBridge`.
//! - [`builder`]: `ScopeBuilder` (fresh build, incremental refresh policy, parallel
//!   and fused multi-worker summary merge).

pub mod store_cfg_structs_records;
pub mod store_pg_page_patch_records;
pub mod store_records;
pub mod store_syn_rt_records;
pub mod store_slot_records;
pub mod store_named_parts_records;
pub mod store_handoff_rt_records;
pub mod unnest_two_par_fold_records;
pub mod store_cfg_hooks_wire_types;
pub mod store_chunk_cow_wire_types;
pub mod store_unnamed_wire_types;
pub mod store_route_members_wire_types;
pub mod store_impact_slice_wire_types;
pub mod store_fuse_refresh_wire_types;
pub mod store_absorb_wire_types;
pub mod unnest_par_gen_wire_types;
pub mod store_dims_slot_ent_abi_types;
pub mod store_chunk_tree_abi_types;
pub mod store_common_abi_types;
pub mod store_build_cur_abi_types;
pub mod store_abi_types;
pub mod unnest_run_abi_types;
pub mod exec_run_abi_types;
pub mod build_scope_alg;
pub mod cfg_plan;
pub mod chunk_part_plan;
pub mod chunk_planes;
pub mod chunk_wire;
pub mod cow_select;
pub mod ctree_flip_exec;
pub mod cur_bridge_alg;
pub mod cur_twohop_exec;
pub mod delta_journal;
pub mod delta_plan;
pub mod dim_infer;
pub mod dims_decode;
pub mod dims_slot_ent_exec;
pub mod ent_slot_alg;
pub mod fuse_plan;
pub mod hooks_exec;
pub mod hooks_exec2;
pub mod lineage;
pub mod lineage_handoff;
pub mod lineage_handoff_exec;
pub mod list_meas;
pub mod named_parts;
pub mod over_exec;
pub mod part_epochs;
pub mod pck2_block;
pub mod pck2_keyset;
pub mod plan_synopsis;
pub mod refresh_exec;
pub mod route_reader;
pub mod scope_common_consts;
pub mod scope_journal;
pub mod scope_open;
pub mod sibling_preagg_exec;
pub mod sibling_preagg_match;
pub mod slot_abi_consts;
pub mod slot_dims;
pub mod spill;
pub mod telemetry;

pub use chunk_planes::{ScopePlaneSpan, chunk_planes, spans_valid};
pub use chunk_wire::{
    SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_CHUNK_MAX_RAW,
    SIFT_SCOPE_COMPACT_BYTES, SIFT_SCOPE_CTREE_MAGIC, SIFT_SCOPE_CTREE_MAX_CHUNKS,
    SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SCOPE_OPT_DIR_BLK,
    SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT, SIFT_SCOPE_PACK_LEVEL,
    SIFT_SCOPE_PREBUILT_HDR_PAD, SIFT_SCOPE_SUB_FLAGS, SIFT_SCOPE_SUB_L1_DELTA,
    SIFT_SCOPE_SUB_PLANES, ScopeEmSpan, decode_em_span,
};
pub use compress::ScopeCodec;
pub use delta_journal::{
    SIFT_SCOPE_DELTA_MAGIC, SIFT_SCOPE_DELTA_VER, SIFT_SCOPE_DJ_LZ4, SIFT_SCOPE_DJ_ZSTD,
};
pub use lineage::{SIFT_LINEAGE_MAGIC, SIFT_LINEAGE_VERSION};
pub use plan_synopsis::{
    PlanSynopsisInput, PlanSynopsisKeyStats, PlanSynopsisLayout, build_plan_synopsis,
};

pub(crate) mod le {
    pub(crate) use sift_abi::bytes::{u32_at, u64_at};
}

pub mod compress {
    use sift_host::{Host, SiftError};

    /// Compression codec abstraction automatically implemented for every [`Host`]
    /// (`CAbiHost`, `ShadowDisk`, `MemHost`, `dyn Host`) as well as lightweight
    /// pure-Rust test codecs.
    pub trait ScopeCodec {
        fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError>;
        fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError>;
        fn zstd_compress(&self, src: &[u8], level: i32, dst: &mut [u8])
        -> Result<usize, SiftError>;
        fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError>;

        fn as_host(&self) -> Option<&dyn Host> {
            None
        }
    }

    impl<H: Host> ScopeCodec for H {
        fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
            Host::lz4_compress(self, src, dst)
        }

        fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
            Host::lz4_decompress(self, src, dst)
        }

        fn zstd_compress(
            &self,
            src: &[u8],
            level: i32,
            dst: &mut [u8],
        ) -> Result<usize, SiftError> {
            Host::zstd_compress(self, src, level, dst)
        }

        fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
            Host::zstd_decompress(self, src, dst)
        }

        fn as_host(&self) -> Option<&dyn Host> {
            Some(self)
        }
    }

    impl ScopeCodec for dyn Host + '_ {
        fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
            Host::lz4_compress(self, src, dst)
        }

        fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
            Host::lz4_decompress(self, src, dst)
        }

        fn zstd_compress(
            &self,
            src: &[u8],
            level: i32,
            dst: &mut [u8],
        ) -> Result<usize, SiftError> {
            Host::zstd_compress(self, src, level, dst)
        }

        fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
            Host::zstd_decompress(self, src, dst)
        }

        fn as_host(&self) -> Option<&dyn Host> {
            Some(self)
        }
    }
}

pub(crate) use sift_host::corrupt_index as corrupt;

pub(crate) use sift_abi::bytes::range_within;
