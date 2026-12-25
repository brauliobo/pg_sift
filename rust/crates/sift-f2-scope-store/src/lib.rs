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

pub mod build_scope_alg;
pub mod builder;
pub mod cfg_plan;
pub mod chunk_pack;
pub mod chunk_planes;
pub mod chunk_store;
pub mod chunk_tree;
pub mod chunk_wire;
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
pub mod hot_cache;
pub mod lineage;
pub mod lineage_handoff;
pub mod lineage_handoff_exec;
pub mod list_meas;
pub mod named_parts;
pub mod opt_dir;
pub mod over_exec;
pub mod overlay;
pub mod plan_synopsis;
pub mod refresh_exec;
pub mod route_reader;
pub mod scope_journal;
pub mod scope_open;
pub mod sibling_preagg_exec;
pub mod sibling_preagg_match;
pub mod slot_dims;
pub mod spill;
pub mod telemetry;

pub use builder::{
    BuildRefreshMode, FusedWorkerOutput, RefreshDecision, ScopeBuildInput, ScopeBuildOutput,
    ScopeBuilder, ScopeRefreshPolicy, ScopeV3RefreshOutput,
};
pub use chunk_planes::{
    ScopePlaneSpan, chunk_planes, extract_plane_spans, l1_exact_delta, planes_move,
    spans_match_relative, spans_valid,
};
pub use chunk_store::{
    ChunkCowPlanner, ChunkCowStats, ChunkTreeStore, PersistedChunkTreeRef, TailRelocationResult,
};
pub use chunk_tree::{ChunkPackStats, ChunkTree, ChunkTreePackOptions, ScopeChunkCursor};
pub use chunk_wire::{
    SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_CHUNK_MAX_RAW,
    SIFT_SCOPE_COMPACT_BYTES, SIFT_SCOPE_COW_DEAD_PCT, SIFT_SCOPE_COW_PART_LIVE_DENOM,
    SIFT_SCOPE_COW_VERSION, SIFT_SCOPE_CTREE_MAGIC, SIFT_SCOPE_CTREE_MAX_CHUNKS,
    SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SCOPE_CTREE_VER_V4,
    SIFT_SCOPE_EXTENT_BIT, SIFT_SCOPE_OPT_DIR_BLK, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT,
    SIFT_SCOPE_PACK_LEVEL, SIFT_SCOPE_PREBUILT_HDR_PAD, SIFT_SCOPE_STREAM_COLD_BASE,
    SIFT_SCOPE_STREAM_COMPACT, SIFT_SCOPE_STREAM_DICT, SIFT_SCOPE_STREAM_DSET,
    SIFT_SCOPE_STREAM_EM, SIFT_SCOPE_STREAM_EM_RANGE, SIFT_SCOPE_STREAM_HOT_BASE,
    SIFT_SCOPE_STREAM_HOT_HDR, SIFT_SCOPE_STREAM_LAZY_GROUPS, SIFT_SCOPE_STREAM_MONTHMAP,
    SIFT_SCOPE_STREAM_OPT_DIR, SIFT_SCOPE_STREAM_ROUTE, SIFT_SCOPE_SUB_FLAGS,
    SIFT_SCOPE_SUB_L1_DELTA, SIFT_SCOPE_SUB_PLANES, ScopeChunkDirEntry, ScopeChunkExtent,
    ScopeChunkTreeHdr, ScopeCowDir, ScopeCowSpan, ScopeEmSpan, ScopeKeyRangeChunk,
    ScopeOptSubEntry, ScopePackedRange, ScopeSubChunk, decode_em_span, extent_slots_for_version,
    pack_em_section,
};
pub use compress::ScopeCodec;
pub use delta_journal::{
    AbsorbedCell, AbsorbedDeltaPart, AbsorbedGranuleEntry, DeltaJournal, DeltaJournalPayload,
    SIFT_SCOPE_ABSORBED_DELTAS_MAGIC, SIFT_SCOPE_ABSORBED_MAGIC, SIFT_SCOPE_DELTA_MAGIC,
    SIFT_SCOPE_DELTA_VER, SIFT_SCOPE_DJ_LZ4, SIFT_SCOPE_DJ_ZSTD, ScopeAbsorbed,
    ScopeDeltaJournalHdr, SettledDeleteInput, SettledDeltaInput,
};
pub use hot_cache::{
    DvDeltaEntry, DvDeltaKey, ExactMaskKey, HotCache, HotCacheStats, HotSubKey, LiveCubeKey,
    RelLocatorKey, SlabCacheEntry, SlabCacheKey, SlabExactMask, need_columns_cover, need_covers,
};
pub use lineage::{
    BridgeEntry, BridgePin, CompactionBridge, HandoffPlan, LineageEvent, LineageEventHdr,
    LineageFoldedRow, LineageGranMap, LineageLog, LineageLogHdr, LineagePartRef, PartGenSwap,
    PartMapEntry, SIFT_LINEAGE_F_FOLDED_DEL, SIFT_LINEAGE_F_FOLDED_DELTA,
    SIFT_LINEAGE_F_GRANULE_MAP, SIFT_LINEAGE_F_OVERFLOW, SIFT_LINEAGE_F_PARTIAL_MAP,
    SIFT_LINEAGE_F_PURE, SIFT_LINEAGE_MAGIC, SIFT_LINEAGE_VERSION, ScopeImpactPlan, ScopeLineage,
    ScopePartDiff,
};
pub use opt_dir::{OptDirBlob, OptDirReader, OptSubChunkBlob, OptSubChunkReader};
pub use overlay::{
    LiveAddedRow, LiveDeletedRow, LiveMeasurePatch, LiveOverlayResult, OverlayQuery, PairProbe,
    PairRow, ScopeMemberLookup, ScopeOverlay, ScopeRoutePart, ScopeRouter,
};
pub use plan_synopsis::{
    PlanSynopsisInput, PlanSynopsisKeyStats, PlanSynopsisLayout, SiblingPreaggBridge,
    apply_synopsis_to_block0, build_plan_synopsis, read_synopsis_from_block0,
};
pub use spill::{
    HandoffChannel, HandoffLen, Lz4SpillReader, Lz4SpillWriter, PairSpool, SIFT_LZ4F_MAGIC,
    TwoHopResolver,
};

pub(crate) mod le {
    pub(crate) use sift_abi::bytes::{i16_at, i64_at, put_u64_at, u16_at, u32_at, u64_at};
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

    #[inline]
    pub(crate) fn lz4_bound(n: usize) -> usize {
        n.saturating_add(n / 255).saturating_add(16)
    }

    #[inline]
    pub(crate) fn zstd_bound(n: usize) -> usize {
        let margin = if n < 128 * 1024 {
            (128 * 1024 - n) >> 11
        } else {
            0
        };
        n.saturating_add(n >> 8)
            .saturating_add(margin)
            .saturating_add(64)
    }

    fn try_compress_strict(
        codec: Option<&dyn ScopeCodec>,
        src: &[u8],
        bound: usize,
        compress: impl FnOnce(&dyn ScopeCodec, &[u8], &mut [u8]) -> Result<usize, SiftError>,
    ) -> Option<Vec<u8>> {
        let h = codec?;
        if src.is_empty() {
            return None;
        }
        let mut dst = vec![0u8; bound];
        let clen = compress(h, src, &mut dst).ok()?;
        (clen > 0 && clen < src.len()).then(|| {
            dst.truncate(clen);
            dst
        })
    }

    /// Attempts LZ4 compression via `codec`, returning `Some(comp)` only if strictly smaller.
    pub(crate) fn try_lz4_compress(codec: Option<&dyn ScopeCodec>, src: &[u8]) -> Option<Vec<u8>> {
        try_compress_strict(codec, src, lz4_bound(src.len()), |h, s, d| {
            h.lz4_compress(s, d)
        })
    }

    fn decompress_exact_with(
        codec: Option<&dyn ScopeCodec>,
        src: &[u8],
        dst: &mut [u8],
        empty_err: &str,
        missing_msg: &str,
        missing_hint: &str,
        decompress: impl FnOnce(&dyn ScopeCodec, &[u8], &mut [u8]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        if src.is_empty() {
            return Err(SiftError::CorruptIndex {
                msg: empty_err.to_owned(),
                detail: String::new(),
            });
        }
        let h = codec.ok_or_else(|| SiftError::unsupported(missing_msg, missing_hint))?;
        decompress(h, src, dst)
    }

    /// Decompresses LZ4 `src` into exact-sized `dst`, enforcing the 255:1 expansion bound.
    pub(crate) fn lz4_decompress_exact(
        codec: Option<&dyn ScopeCodec>,
        src: &[u8],
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        if !dst.is_empty() && (dst.len() as u64) > (src.len() as u64).saturating_mul(255) {
            return Err(SiftError::CorruptIndex {
                msg: "LZ4 scope block violates 255:1 expansion bound".to_owned(),
                detail: String::new(),
            });
        }
        decompress_exact_with(
            codec,
            src,
            dst,
            "LZ4 scope block violates 255:1 expansion bound",
            "LZ4 scope block requires a compression-capable ScopeCodec/Host",
            "Provide a ScopeCodec or Host implementing lz4_decompress.",
            |h, s, d| h.lz4_decompress(s, d),
        )
    }

    /// Attempts Zstd compression via `codec` at `level`, returning `Some(comp)` only if strictly smaller.
    pub(crate) fn try_zstd_compress(
        codec: Option<&dyn ScopeCodec>,
        level: i32,
        src: &[u8],
    ) -> Option<Vec<u8>> {
        try_compress_strict(codec, src, zstd_bound(src.len()), |h, s, d| {
            h.zstd_compress(s, level, d)
        })
    }

    /// Decompresses Zstd `src` into exact-sized `dst`.
    pub(crate) fn zstd_decompress_exact(
        codec: Option<&dyn ScopeCodec>,
        src: &[u8],
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        decompress_exact_with(
            codec,
            src,
            dst,
            "empty compressed Zstd scope block",
            "Zstd scope block requires a compression-capable ScopeCodec/Host",
            "Provide a ScopeCodec or Host implementing zstd_decompress.",
            |h, s, d| h.zstd_decompress(s, d),
        )
    }
}

pub(crate) fn corrupt(msg: impl Into<String>) -> sift_host::SiftError {
    sift_host::SiftError::corrupt_index(msg)
}

pub(crate) fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}
