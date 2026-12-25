#![forbid(unsafe_code)]

//! Format 2.0–2.5 Immutable Part Format (`PHD2` v1..v4), Wide Column-Stream
//! Parts (`SFWP` v1..v3), Packed Inline Parts (`SFPK`), 64 KiB Blocked Section
//! Compression (`SFBS`), auxiliary lookup/summary sections (`SEC_TID_HASH`,
//! `SEC_TID_OFFSETS`, `SEC_POINT`, `SEC_AGG_TOTALS`, `SEC_GRANULE_STATE`,
//! `SEC_DYN_JSONB`, `SEC_SCHEMA_DEFAULTS`, `RDEP`), `PinWin` / `PartView` lazy
//! section loader, and `ZoneVerdict` / `PullPrune` pruning engine.

pub mod agg_totals;
pub mod container;
pub mod defaults;
pub mod extlist;
pub mod f2_check;
pub mod granule_state;
pub mod lookup;
pub mod lookup_cache;
pub mod lookup_codecs;
pub mod lookup_decl;
pub mod lookup_deps_writer;
pub mod lookup_dict;
pub mod lookup_raw_cube;
pub mod lookup_route_engine;
pub mod packed;
pub mod pin_win;
pub mod point_dir;
pub mod probe_write;
pub mod prune;
pub mod rdep;
pub mod rel_view;
pub mod sec_comp;
pub mod store_cover;
pub mod store_filter;
pub mod store_ops;
pub mod store_rows;
pub mod store_scan;
pub mod store_state;
pub mod tid;
pub mod tid_locate;
pub mod wide;

pub use agg_totals::{
    AggTotalsBuilder, AggTotalsCol, AggTotalsHdr, AggTotalsKind, AggTotalsReader, GranSum,
    SIFT_AGG_TOTALS_MAGIC, SIFT_AGG_TOTALS_VERSION, SIFT_AGGTOT_F_HAS_EXC,
    SIFT_AGGTOT_F_HAS_MINMAX, SIFT_AGGTOT_F_OVERFLOW, i128_add_checked, join_agg_totals,
};
pub use container::{
    ByteRange, Part, PartWriteOpts, PartWriteResult, SecInput, move_part_tail, open_part,
    open_part_packed_slot, verify_part, write_part, write_part_in_memory,
};
pub use defaults::{
    CodecPolicyAdvice, DefaultKind, DefaultVal, DefaultsEnt, DefaultsHdr, DefaultsStatus,
    PartChoiceRow, PartChoicesSummary, SIFT_DEFAULT_FLAG_NULL, SIFT_DEFAULTS_MAGIC,
    SIFT_DEFAULTS_MAX_ATTNUM, SIFT_DEFAULTS_MAX_BYTES, SIFT_DEFAULTS_MAX_VALUE,
    SIFT_DEFAULTS_VERSION, SchemaDefaults, advise_part_policy, tally_part_choices,
};
pub use extlist::{
    BumpAlloc, PageAlloc, PreferredExtents, SIFT_EXTLIST_CAP, SIFT_EXTLIST_MAGIC, ShadowAlloc,
    SiftExtent, SiftExtentListPageData, read_extlist, write_extlist,
};
pub use granule_state::{
    DvGran, DvJoinIn, DvSet, GranuleColDigest, GranuleLiveness, GranuleState, GranuleStateBitmap,
    GranuleStateHeader, GranuleStateSec, GranuleVisClass, SIFT_GRANULE_STATE_MAGIC,
    SIFT_GRANULE_STATE_VERSION, SIFT_GRANULE_STATE_VERSION_LEGACY, SIFT_GSTATE_DV_SETTLED,
    SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV, SIFT_GSTATE_HASH_SEED0,
    SIFT_GSTATE_HASH_SEED1, SIFT_GSTATE_HDR_APPLIED, SIFT_GSTATE_HDR_FOLDED, SIFT_GSTATE_HDR_KNOWN,
    SIFT_GSTATE_KNOWN, SIFT_GSTATE_NO_DV_SLICE, dv_concat_shifted, dv_join_keeps_sketch,
    dv_join_sparse, granule_vis_class, part_vis_class,
};
pub use lookup::{
    DerivedHdrErr, DerivedListHdrCheck, RawCubeMap, RawCubeShape, RouteViewFields,
    SIFT_DERIVED_LEAF_BASE, SIFT_DERIVED_LIST_BYPASS_ONLY, SIFT_DERIVED_LIST_DEPS,
    SIFT_DERIVED_LIST_HDR_BYTES, SIFT_DERIVED_LIST_REFS, SIFT_DERIVED_MAGIC, SIFT_DERIVED_VERSION,
    SIFT_PGRP_HDR_BYTES, SIFT_PGRP_KEYS_OFF, SIFT_PGRP_MASK_OFF, build_raw_cube_dims,
    canonicalize_raw_dims, compute_route_view_hash, cube_has_lookup_out_dim, raw_cube_same_payload,
    route_find_payload, route_plan_folds, sort_preagg_group_cells, validate_derived_list_hdr,
};
pub use lookup_codecs::{
    DecodedRawCube, DecodedRawDict, RawCubeDecodeErr, SIFT_LDEP_CODEC_FIXED64,
    SIFT_LDEP_SLOT_BYPASS, SIFT_LOOKUP_RAW_MAGIC, SIFT_LOOKUP_RAW_VERSION, encode_pooled_deps_ref,
    finalize_deps_slot_offsets, lookup_dict_decode_validate, lookup_dict_write_wire,
    lookup_raw_decode_validate, order_copied_dims_cells, put_svarint, put_uvarint,
    serialize_deps_string_pool,
};
pub use packed::{
    PACKED_PGLZ_MAGIC, PackItem, is_part_consolidated, is_part_packable, is_part_small,
    open_packed_slot, pack_fit, read_packed_page, verify_packed_page, write_packed_page,
};
pub use pin_win::{PartView, PinSlot, PinWin, PinWinStats, SIFT_PIN_WIN_SLOTS_MAX};
pub use point_dir::{
    PointCands, PointCol, PointDir, PointDirBuilder, PointHdr, PointKeyKind, PointLookupKey,
    SIFT_PCOL_UNIQUE, SIFT_POINT_LOAD, SIFT_POINT_MAGIC, SIFT_POINT_MAX_COLS, SIFT_POINT_MAX_COMP,
    SIFT_POINT_MAX_PCT, SIFT_POINT_MAX_VALUES, SIFT_POINT_MIN_ROWS, SIFT_POINT_NO_LEAF,
    SIFT_POINT_ROW_BITS, SIFT_POINT_VERSION, point_bucket, point_col_bytes, point_dir_fits,
    point_hash_bytes, point_hash_combine, point_hash_i64, verify_point_dir,
};
pub use prune::{
    PullPrune, PullPruneSpec, PullPruneStats, SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT,
    SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_KEY_EXACT,
    SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC, SiftVariantExcSummary, SiftZone,
    ZoneVerdict, decode_zones, encode_zones, zone_verdict,
};
pub use rdep::{
    RdepBuilder, RdepDir, RdepDirHdr, RdepEntry, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY,
    SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP, SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
    SIFT_RDEP_ENC_BITMAP, SIFT_RDEP_ENC_DELTA, SIFT_RDEP_ENC_RUNS, SIFT_RDEP_ENC_SINGLETON,
    SIFT_RDEP_MAGIC, SIFT_RDEP_VERSION, encode_composite_key, rdep_i64_key, varint_get, varint_put,
};
pub use sec_comp::{
    BlockedSecStats, SIFT_SEC_BLK_CACHE_SLOTS, SIFT_SEC_DECOMP_MAX, SecBlockDir, SecCompAlg,
    SiftSecCompression, check_blocked_section, compress_section_blocked, compress_section_whole,
    decompress_section_whole, prepare_sections,
};
pub use store_state::{
    FNV1A_OFFSET_BASIS, FNV1A_PRIME, JPATH_CACHE_SLOTS, JpathLocalCache, PredChunkCand,
    STORE_XACT_MAX, StoreAttField, StoreXactLookup, StoreXactSlot, StoreXactTable, compute_att_sig,
    compute_idx_sig, fnv_u64, inval_hits, plan_whole_granule_chunks,
};
pub use tid::{
    SIFT_TID_HASH_FLAG_RPACK, SIFT_TID_HASH_MAGIC, SIFT_TID_HASH_MIN_ROWS, SIFT_TID_HASH_V2_LOAD,
    SIFT_TID_HASH_VER_V2, SIFT_TID_HASH_VER_V3, TidDir, TidHashBuilder, TidHashHdr, TidHashHit,
    TidHashReader, TidHashSlotV2, TidHashSlotV3, decode_tid_offsets, encode_tid_offsets,
    tid_hash_bucket, tid_hash_fp, tid_hash_log2, verify_tid_hash, verify_tid_offsets,
};
pub use wide::{
    SIFT_WIDE_BLOCK_SIZE, SIFT_WIDE_DEFAULT_GRANULE_BYTES, SIFT_WIDE_FORMAT_VER,
    SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_FORMAT_VER_V2, SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC,
    SIFT_WIDE_MIN_COLS, SIFT_WIDE_STREAM_HDR, SIFT_WIDE_STREAM_MAGIC, SiftWideAdaptiveMark,
    SiftWideBlockDesc, SiftWideChunkLoc, SiftWideGranIdx, SiftWideMeta, SiftWideNonGranSeg,
    SiftWideStreamHdr, SiftWideStreamLoc, WideIdxHdr, WidePart, WideWriteOpts,
    build_dyn_jsonb_section, open_dyn_jsonb_section, wide_should_write, write_wide_part,
};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{BlockNo, CommitProof, Host, RelHandle, SiftError, SiftPageValidator, XlogTx};

/// Storage, WAL, hashing, and compression host interface for `sift-f2-part`.
///
/// Blanket-implemented for every `sift_host::Host` (`ShadowDisk`, `MemHost`,
/// `CAbiHost`) and for [`PinWin`] so bounded page-pin caching plugs directly
/// into every part reader, verifier, and `PartView`.
pub trait PartHost {
    fn read_page(
        &self,
        rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError>;

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64;

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError>;
    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError>;
    fn zstd_compress(&self, src: &[u8], level: i32, dst: &mut [u8]) -> Result<usize, SiftError>;
    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError>;

    fn xlog_write_full_pages(
        &self,
        rel: RelHandle,
        pages: &[(u32, [u8; SIFT_RS_BLCKSZ])],
    ) -> Result<Option<CommitProof>, SiftError>;
}

impl<H: Host> PartHost for H {
    fn read_page(
        &self,
        rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        Host::read_page(self, rel, blkno, dst)
    }

    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        Host::hash_bytes_ext(self, data, seed)
    }

    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        Host::lz4_compress(self, src, dst)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        Host::lz4_decompress(self, src, dst)
    }

    fn zstd_compress(&self, src: &[u8], level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        Host::zstd_compress(self, src, level, dst)
    }

    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        Host::zstd_decompress(self, src, dst)
    }

    fn xlog_write_full_pages(
        &self,
        rel: RelHandle,
        pages: &[(u32, [u8; SIFT_RS_BLCKSZ])],
    ) -> Result<Option<CommitProof>, SiftError> {
        let mut last_proof = None;
        for chunk in pages.chunks(sift_host::MAX_GENERIC_XLOG_PAGES) {
            let mut tx = XlogTx::start(self, rel)?;
            for &(blkno, ref page) in chunk {
                let slot = tx.register_full(BlockNo::new(blkno))?;
                tx.page_mut(slot).copy_from_slice(page);
            }
            last_proof = Some(tx.commit(&SiftPageValidator)?);
        }
        Ok(last_proof)
    }
}

pub use sift_abi::pg::INVALID_BLOCK_NUMBER;

#[inline]
pub(crate) const fn rup8(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
pub(crate) const fn rup8_u64(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
pub(crate) fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[inline]
pub(crate) fn corrupt(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}

#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}

#[inline]
pub(crate) fn invalid(msg: impl Into<String>) -> SiftError {
    SiftError::invalid(msg)
}

#[inline]
pub(crate) fn unsupported(msg: impl Into<String>, hint: impl Into<String>) -> SiftError {
    SiftError::unsupported(msg, hint)
}

/// Writes full-image pages through `PartHost` GenericXLog batches (at most 4 pages
/// per WAL record matching `MAX_GENERIC_XLOG_PAGES`), validating every page
/// layout before commit and returning the final [`CommitProof`].
pub(crate) fn write_pages_xlog<H: PartHost>(
    host: &H,
    rel: RelHandle,
    pages: &[(u32, [u8; SIFT_RS_BLCKSZ])],
) -> Result<Option<CommitProof>, SiftError> {
    host.xlog_write_full_pages(rel, pages)
}

pub(crate) mod le {
    pub(crate) use sift_abi::bytes::{
        i16_at, i32_at, i64_at, put_i16_at, put_i32_at, put_i64_at, put_u16_at, put_u32_at,
        put_u64_at, u16_at, u32_at, u64_at,
    };

    #[inline]
    pub(crate) fn f64_at(b: &[u8], o: usize) -> f64 {
        f64::from_bits(u64_at(b, o))
    }
}
