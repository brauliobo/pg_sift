#![forbid(unsafe_code)]

//! Format 2.0–2.5 Cold Object Tiering (`sift-f2-tier`):
//! - `.siftpart` v1 (`SFP2`/`SFPF`) and Format 2.4 v2 (`SFR2`/`SF2T`/`SF2I`,
//!   compat bit 49 `SIFT_F24_REMOTE_OBJECT_V2`) streaming writer, root/index
//!   parser, range-coalescing reader, and CRC32C/SHA-256 verification.
//! - Zero-dependency pure-Rust FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256,
//!   incremental Castagnoli CRC32C, and AWS Signature Version 4 signer.
//! - Abstract `ObjectStore` transport trait with `InMemoryObjectStore`,
//!   `LocalDirObjectStore` (`file://`), and `S3RequestBuilder` / `S3ObjectStore`.
//! - Bounded local `FileCache` (sharded `.chk` files with LRU eviction) and
//!   crash-safe persistent `NvmeSegCache` (`SNVM`/`SNVF` multi-64 KiB segments).
//! - Ranged `PrefetchPlan` coalescer, `TierPolicy` / `TtlPolicy` classification,
//!   and `TierMaint` tier-out, rehydrate, and 2-phase safe orphan sweep.

use core::fmt;

use sift_host::SiftError;

pub mod test_sql_stats_records;
pub mod test_sql_pull_prune_records;
pub mod test_sql_decoders_records;
pub mod test_sql_check_preagg_records;
pub mod test_sql_check_records;
pub mod tier_prefetch_records;
pub mod tier_curl_cb_records;
pub mod test_sql_host_wire_types;
pub mod tier_sweep_wire_types;
pub mod tier_prefetch_wire_types;
pub mod tier_fc_shm_wire_types;
pub mod compact_vac_run_wire_types;
pub mod tier_upload_abi_types;
pub mod cache;
pub mod cache_engine;
pub mod crypto;
pub mod curl_state;
pub mod fc_shm;
pub mod maint;
pub mod nvmeseg;
pub mod obj;
pub mod writer;
pub mod policy;
pub mod prefetch;
pub mod refs_cache;
pub mod s3;
pub mod sigv4;
pub mod step;
pub mod store;
pub mod wire;

pub use cache::{
    TierReadReq, chunk_bytes_of, chunk_hash, chunk_shard, fc_key_hash, fc_shard_and_home,
    format_chunk_path, next_covered_chunk, parse_chk_filename, parse_hex_shard,
    quota_evict_local_cap,
};
pub use crypto::{
    EMPTY_SHA256_HEX, SHA256_LEN, Sha256, crc32c_extend, fmix64, fnv1a_dir_hash, hex_encode,
    sha256_hex,
};
pub use maint::{SweepGate, is_disposable_artifact, mark_is_due, parse_orphan_marker};
pub use nvmeseg::{
    CHUNK_MAGIC, ChunkTrailer, NVME_SEG_MAGIC, NVME_SEG_MAX_ENTRIES, NVME_SEG_VERSION,
    NvmeSegCache, NvmeSegEntry, NvmeSegFooter, NvmeSegHeader, parse_tmp_pid,
};
pub use obj::{
    ParsedV2IdxBlock, parse_base_tail, parse_header, parse_v2_idx_block, parse_v2_root,
    ranges_cover, v2_index_plan,
};
pub use policy::{
    PartMeta, SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_ALL_VISIBLE,
    SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_UNFROZEN, TtlVerdict, classify_ttl, compute_cutoff,
    part_eligible_for_tier, plan_ttl, tier_batch_size, ttl_cut_gens, ttl_due_deletes,
    validate_tier_cache_dir,
};
pub use prefetch::{
    PrefetchConfig, PrefetchPlan, RawRange, SIFT_TIER_PF_MAX_CONCURRENT,
    SIFT_TIER_PF_MAX_OUTSTANDING, SIFT_TIER_PF_WINDOW_GRANULES,
};
pub use s3::{
    S3Config, S3RangeResponse, S3RequestBuilder, parse_complete_etag_xml, parse_list_v2_xml,
    parse_upload_id_xml, retryable_http_status,
};
pub use sigv4::{SigHeader, SigV4Input, sigv4_sign, uri_encode};
pub use store::{TierScheme, parse_uri};
pub use wire::{
    RemoteFooter, RemoteIdxBlockHdr, RemoteIdxEntry, RemotePartHeader, RemoteRange, RemoteRootMeta,
    RemoteTrailerV2, SIFT_REMOTE_FOOTER_MAGIC, SIFT_REMOTE_IDX_BLK_MAGIC, SIFT_REMOTE_MAX_BYTES,
    SIFT_REMOTE_PART_MAGIC, SIFT_REMOTE_PART_VERSION, SIFT_REMOTE_PART_VERSION_V2,
    SIFT_REMOTE_TRAILER_V2_MAGIC, SIFT_REMOTE_V2_INT_FANOUT, SIFT_REMOTE_V2_LEAF_RANGES,
    SIFT_REMOTE_V2_MAX_LEVELS, SIFT_REMOTE_V2_ROOT_MAGIC, SIFT_REMOTE_V2_ROOT_MAX,
    SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2, SIFT_TIER_REMOTE_ONLY, TierPartRef, TierRefTail,
    TierRefV2, key_ok, object_key, parse_object_key,
};

/// Status codes matching `enum SiftTierStatus` in `src/col/f2/tier/ffi.h`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum TierStatus {
    Arg,
    Uri,
    NoCurl,
    NoCred,
    Io,
    NotFound,
    Corrupt,
    Mismatch,
    TooLarge,
}

/// Error returned by tiering operations. Never carries credentials or secrets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierError {
    pub status: TierStatus,
    pub msg: String,
}

impl TierError {
    pub fn new(status: TierStatus, msg: impl Into<String>) -> Self {
        Self {
            status,
            msg: msg.into(),
        }
    }

    pub fn arg(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Arg, msg)
    }

    pub(crate) fn uri(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Uri, msg)
    }

    pub fn io(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Io, msg)
    }

    pub(crate) fn corrupt(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Corrupt, msg)
    }

    pub(crate) fn mismatch(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Mismatch, msg)
    }
}

impl fmt::Display for TierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.status, self.msg)
    }
}

impl std::error::Error for TierError {}

impl From<std::io::Error> for TierError {
    fn from(err: std::io::Error) -> Self {
        let status = if err.kind() == std::io::ErrorKind::NotFound {
            TierStatus::NotFound
        } else {
            TierStatus::Io
        };
        Self::new(status, err.to_string())
    }
}

impl From<SiftError> for TierError {
    fn from(err: SiftError) -> Self {
        match err.into_kind() {
            sift_host::SiftErrorKind::CorruptIndex { msg, .. }
            | sift_host::SiftErrorKind::CorruptData { msg, .. }
            | sift_host::SiftErrorKind::CorruptOtherData { msg, .. }
            | sift_host::SiftErrorKind::CorruptOtherIndex { msg, .. } => Self::corrupt(msg),
            sift_host::SiftErrorKind::InvalidParam { msg }
            | sift_host::SiftErrorKind::Range { msg } => Self::arg(msg),
            other => Self::io(SiftError::new(other).to_string()),
        }
    }
}

/// Convenience result alias for `sift-f2-tier`.
pub(crate) type TierResult<T> = Result<T, TierError>;

pub(crate) use sift_f2_wire::le;
