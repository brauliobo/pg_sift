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

pub mod cache;
pub mod cache_engine;
pub mod crypto;
pub mod curl_state;
pub mod fc_shm;
pub mod maint;
pub mod nvmeseg;
pub mod obj;
pub mod policy;
pub mod prefetch;
pub mod reader;
pub mod s3;
pub mod sigv4;
pub mod step;
pub mod store;
pub mod wire;

pub use cache::{
    CacheStats, FileCache, ReadStage, TierReadReq, chunk_bytes_of, chunk_hash, chunk_shard,
    fc_key_hash, fc_shard_and_home, fc_shard_dir_bytes_and_oldest, fc_shard_probe,
    format_chunk_path, next_covered_chunk, parse_chk_filename, parse_hex_shard,
    quota_evict_local_cap,
};
pub use crypto::{
    EMPTY_SHA256_HEX, SHA256_HEX_LEN, SHA256_LEN, Sha256, crc32c_extend, fmix64, fnv1a_dir_hash,
    hex_encode, hmac_sha256, sha256, sha256_hex,
};
pub use maint::{
    OrphanMarker, RehydrateCandidate, RehydratePlan, SweepGate, SweepTally, TierMaint,
    TierOutCandidate, TierOutPlan, is_disposable_artifact, is_named_by_refs, mark_is_due,
    parse_orphan_marker, sweep_key, sweep_scope,
};
pub use nvmeseg::{
    CHUNK_MAGIC, ChunkTrailer, NVME_FTR_MAGIC, NVME_SEG_MAGIC, NVME_SEG_MAX_BYTES,
    NVME_SEG_MAX_ENTRIES, NVME_SEG_MIN_BYTES, NVME_SEG_UNIT, NVME_SEG_VERSION, NvmeChunkLoc,
    NvmeSegCache, NvmeSegEntry, NvmeSegFooter, NvmeSegHeader, NvmeSegStats, encode_entries,
    parse_tmp_pid,
};
pub use obj::{
    BuiltSiftPart, ByteRange, ParsedV2IdxBlock, ParsedV2Root, PartBuildInput, SiftPartVersion,
    build_siftpart, check_object, parse_base_tail, parse_header, parse_v2_idx_block, parse_v2_root,
    ranges_cover, upload_part, v2_index_plan,
};
pub use policy::{
    PartMeta, SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_ALL_VISIBLE,
    SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_UNFROZEN, SIFT_TIER_BATCH_MAX, SIFT_TIER_BATCH_MIN,
    SIFT_TIER_CACHE_CHUNK, TierClass, TierDecision, TierPolicy, TierPolicyInput, TtlPlan,
    TtlPolicy, TtlVerdict, classify_tier, classify_ttl, compute_cutoff, parse_tier_policy_row,
    part_eligible_for_tier, plan_ttl, tier_batch_size, ttl_cut_gens, ttl_due_deletes,
    validate_tier_cache_dir,
};
pub use prefetch::{
    PlanRange, PrefetchConfig, PrefetchPlan, PrefetchStats, PrefetchWindow, RawRange,
    SIFT_TIER_PF_MAX_CONCURRENT, SIFT_TIER_PF_MAX_GAP_BYTES, SIFT_TIER_PF_MAX_GET_BYTES,
    SIFT_TIER_PF_MAX_OUTSTANDING, SIFT_TIER_PF_OVERFETCH_DEN, SIFT_TIER_PF_WINDOW_GRANULES,
};
pub use reader::RemotePartReader;
pub use s3::{
    S3Config, S3Credentials, S3HttpResponse, S3HttpTransport, S3ObjectStore, S3RequestBuilder,
    SignedHttpRequest, parse_complete_etag_xml, parse_content_range_full, parse_list_v2_xml,
    parse_upload_id_xml, retryable_http_status, validate_range_fields, validate_range_response,
    xml_unescape,
};
pub use sigv4::{
    SigHeader, SigV4Input, SigV4Output, canonicalize_query, canonicalize_query_str, sigv4_sign,
    uri_encode,
};
pub use store::{
    InMemoryObjectStore, ListPage, LocalDirObjectStore, ObjectInfo, ObjectStore, RangeGet,
    StoreStats, TierScheme, TierUri, parse_uri, uri_check,
};
pub use wire::{
    ParsedObjectKey, RemoteFooter, RemoteIdxBlockHdr, RemoteIdxEntry, RemotePartHeader,
    RemoteRange, RemoteRootMeta, RemoteTrailerV2, SIFT_REMOTE_FOOTER_MAGIC,
    SIFT_REMOTE_IDX_BLK_MAGIC, SIFT_REMOTE_MAX_BYTES, SIFT_REMOTE_PART_MAGIC,
    SIFT_REMOTE_PART_VERSION, SIFT_REMOTE_PART_VERSION_V2, SIFT_REMOTE_TRAILER_V2_MAGIC,
    SIFT_REMOTE_V2_INLINE_RANGES, SIFT_REMOTE_V2_INT_FANOUT, SIFT_REMOTE_V2_LEAF_RANGES,
    SIFT_REMOTE_V2_MAX_LEVELS, SIFT_REMOTE_V2_ROOT_MAGIC, SIFT_REMOTE_V2_ROOT_MAX,
    SIFT_TIER_DELETE_GRACE_US, SIFT_TIER_DELETE_PENDING, SIFT_TIER_LOCAL_CACHE, SIFT_TIER_MAX_REFS,
    SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2, SIFT_TIER_REMOTE_ONLY, SIFT_TIER_SINGLE_PUT_MAX,
    SIFT_TIERDIR_CAP, SIFT_TIERDIR_MAGIC, SIFT_TIERDIR_VERSION, TierDirPage, TierPartRef,
    TierRefTail, TierRefV2, key_ok, object_key, parse_object_key, ref_key, refs_check, refs_find,
};

/// Status codes matching `enum SiftTierStatus` in `src/col/f2/tier/tier.h`.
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

    pub fn uri(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Uri, msg)
    }

    pub fn no_cred(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::NoCred, msg)
    }

    pub fn io(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Io, msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::NotFound, msg)
    }

    pub fn corrupt(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Corrupt, msg)
    }

    pub fn mismatch(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::Mismatch, msg)
    }

    pub fn too_large(msg: impl Into<String>) -> Self {
        Self::new(TierStatus::TooLarge, msg)
    }

    /// Returns `true` when the error represents damage to a tiered object
    /// (`NotFound`, `Mismatch`, `Corrupt`), matching `is_damage()` in `check.c`.
    #[inline]
    pub const fn is_damage(&self) -> bool {
        matches!(
            self.status,
            TierStatus::NotFound | TierStatus::Mismatch | TierStatus::Corrupt
        )
    }

    /// Maps a tier error to `SiftError` matching `sift_tier_raise()` in `policy.c`.
    pub fn into_sift_error(self, what: &str) -> SiftError {
        let msg = format!("sift: {what}: {}", self.msg);
        match self.status {
            TierStatus::NoCurl => SiftError::unsupported(
                msg,
                "Install libcurl or configure an HTTP transport for remote object stores.",
            ),
            TierStatus::NoCred => SiftError::InvalidParam { msg },
            TierStatus::Arg | TierStatus::Uri | TierStatus::TooLarge => {
                SiftError::InvalidParam { msg }
            }
            TierStatus::Corrupt | TierStatus::Mismatch => SiftError::CorruptData {
                msg,
                detail: String::new(),
            },
            TierStatus::NotFound | TierStatus::Io => SiftError::HostPropagate {
                msg,
                detail: String::new(),
                hint: String::new(),
            },
        }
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
        match err {
            SiftError::CorruptIndex { msg, .. }
            | SiftError::CorruptData { msg, .. }
            | SiftError::CorruptOtherData { msg, .. }
            | SiftError::CorruptOtherIndex { msg, .. } => Self::corrupt(msg),
            SiftError::InvalidParam { msg } | SiftError::Range { msg } => Self::arg(msg),
            other => Self::io(other.to_string()),
        }
    }
}

/// Convenience result alias for `sift-f2-tier`.
pub type TierResult<T> = Result<T, TierError>;

pub(crate) mod le {
    pub(crate) use sift_abi::bytes::{
        i64_at, put_i64_at, put_u16_at, put_u32_at, put_u64_at, u16_at, u32_at, u64_at,
    };
}
