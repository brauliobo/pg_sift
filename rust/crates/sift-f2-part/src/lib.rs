#![forbid(unsafe_code)]

//! Format 2.0–2.5 Immutable Part Format (`PHD2` v1..v4), Wide Column-Stream
//! Parts (`SFWP` v1..v3), Packed Inline Parts (`SFPK`), 64 KiB Blocked Section
//! Compression (`SFBS`), auxiliary lookup/summary sections (`SEC_TID_HASH`,
//! `SEC_TID_OFFSETS`, `SEC_POINT`, `SEC_AGG_TOTALS`, `SEC_GRANULE_STATE`,
//! `SEC_DYN_JSONB`, `SEC_SCHEMA_DEFAULTS`, `RDEP`), `PinWin` / `PartView` lazy
//! section loader, and `ZoneVerdict` / `PullPrune` pruning engine.

pub mod meta_defaults_records;
pub mod part_base_format_wire_types;
pub mod part_pull_prune_wire_types;
pub mod meta_ux_wire_types;
pub mod meta_lazy_wire_types;
pub mod meta_aux_budget_wire_types;
pub mod build_scan_wire_types;
pub mod meta_ttl_abi_types;
pub mod meta_stats_abi_types;
pub mod meta_mstats_abi_types;
pub mod build_core_validate_abi_types;
pub mod build_core_stage_abi_types;
pub mod agg_totals;
pub mod build_scan_consts;
pub mod container;
pub mod extlist;
pub mod f2_check;
pub mod granule_gp_consts;
pub mod granule_state;
pub mod lookup;
pub mod packed;
pub mod point_dir;
pub mod probe_write;
pub mod promo_codec;
pub mod prune;
pub mod rdep;
pub mod rel_view;
pub mod sec_comp;
pub mod sec_comp_cache;
pub mod skip_streams;
pub mod store;
pub mod tid;
pub mod tid_locate;
pub mod wide;
pub mod wide_abi_types;

pub use crate::lookup::codecs::RawCubeDecodeErr;
pub use crate::lookup::codecs::lookup_raw_decode_validate;
pub use crate::lookup::codecs::order_copied_dims_cells;
pub use crate::store::state::JpathLocalCache;
pub use crate::store::state::PredChunkCand;
pub use crate::store::state::StoreAttField;
pub use crate::store::state::StoreXactLookup;
pub use crate::store::state::StoreXactSlot;
pub use crate::store::state::StoreXactTable;
pub use crate::store::state::compute_att_sig;
pub use crate::store::state::compute_idx_sig;
pub use crate::store::state::plan_whole_granule_chunks;
pub use agg_totals::{
    AggTotalsCol, AggTotalsHdr, GranSum, SIFT_AGG_TOTALS_MAGIC, SIFT_AGG_TOTALS_VERSION,
    SIFT_AGGTOT_F_HAS_EXC, SIFT_AGGTOT_F_HAS_MINMAX, SIFT_AGGTOT_F_OVERFLOW, i128_add_checked,
};
pub use container::{Part, PartWriteOpts, PartWriteResult, SecInput, open_part, write_part};
pub use extlist::{PageAlloc, SIFT_EXTLIST_CAP, SiftExtent};
pub use granule_state::{
    GranuleColDigest, GranuleState, GranuleStateHeader, SIFT_GRANULE_STATE_MAGIC,
    SIFT_GRANULE_STATE_VERSION, SIFT_GRANULE_STATE_VERSION_LEGACY, SIFT_GSTATE_DV_SETTLED,
    SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV, SIFT_GSTATE_HASH_SEED0,
    SIFT_GSTATE_HASH_SEED1, SIFT_GSTATE_HDR_FOLDED, SIFT_GSTATE_HDR_KNOWN, SIFT_GSTATE_KNOWN,
    SIFT_GSTATE_NO_DV_SLICE,
};
pub use lookup::{
    DerivedHdrErr, DerivedListHdrCheck, RawCubeShape, RouteViewFields, SIFT_DERIVED_LEAF_BASE,
    SIFT_PGRP_HDR_BYTES, SIFT_PGRP_KEYS_OFF, SIFT_PGRP_MASK_OFF, build_raw_cube_dims,
    compute_route_view_hash, cube_has_lookup_out_dim, raw_cube_same_payload,
    sort_preagg_group_cells, validate_derived_list_hdr,
};
pub use packed::{is_part_consolidated, is_part_small};
pub use point_dir::{
    PointCol, PointHdr, SIFT_PCOL_UNIQUE, SIFT_POINT_LOAD, SIFT_POINT_MAGIC, SIFT_POINT_MAX_COLS,
    SIFT_POINT_MAX_COMP, SIFT_POINT_MAX_PCT, SIFT_POINT_MAX_VALUES, SIFT_POINT_MIN_ROWS,
    SIFT_POINT_NO_LEAF, SIFT_POINT_ROW_BITS, SIFT_POINT_VERSION, point_bucket, point_hash_bytes,
    point_hash_combine, point_hash_i64,
};
pub use prune::{
    SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT,
    SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_KEY_EXACT, SIFT_ZONE_NONE, SIFT_ZONE_PROMO,
    SIFT_ZONE_PROMO_EXC, SiftVariantExcSummary, SiftZone, ZoneVerdict,
};
pub use rdep::{
    RdepBuilder, RdepDirHdr, RdepEntry, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY,
    SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP, SIFT_RDEP_DOMAIN_SCOPE_MEMBER,
    SIFT_RDEP_ENC_BITMAP, SIFT_RDEP_ENC_DELTA, SIFT_RDEP_ENC_RUNS, SIFT_RDEP_ENC_SINGLETON,
    SIFT_RDEP_MAGIC, SIFT_RDEP_VERSION, encode_composite_key, rdep_i64_key, varint_get, varint_put,
};
pub use sec_comp::{SIFT_SEC_BLK_CACHE_SLOTS, SIFT_SEC_DECOMP_MAX, SiftSecCompression};
pub use tid::{
    SIFT_TID_HASH_FLAG_RPACK, SIFT_TID_HASH_MAGIC, SIFT_TID_HASH_MIN_ROWS, SIFT_TID_HASH_V2_LOAD,
    SIFT_TID_HASH_VER_V2, SIFT_TID_HASH_VER_V3, TidHashHdr, TidHashSlotV2, TidHashSlotV3,
    tid_hash_bucket, tid_hash_fp, tid_hash_log2,
};
pub use wide::SiftWideMeta;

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

pub(crate) use sift_abi::bytes::range_within;

pub(crate) use sift_host::{corrupt_data, corrupt_index as corrupt, invalid_param as invalid, unsupported};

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
}
