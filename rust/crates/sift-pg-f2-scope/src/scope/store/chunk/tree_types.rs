//! Exact C ABI struct definitions for `ScopeChunkReader` and chunk-packing types
//! matching `src/col/skip/skip.h` (verified via `StaticAssertDecl`).

use core::ffi::c_void;

use crate::scope::store::CRelFileLocator;
use crate::scope::store::CScopeEmSpan;
use crate::scope::store::CScopePlaneSpan;
use crate::scope::store::SIFT_SCOPE_SECTIONS_CAP;
use crate::scope::store::chunk::cow::CScopeCowDir;
use crate::scope::store::chunk::cow::CScopeHotSubKey;
use crate::scope::store::chunk::part_pack::CScopeOptSubEntry;
use crate::scope::store::impact_members::CScopeKeyRangeChunk;

pub use crate::f2::consts::SIFT_SCOPE_SUB_LRU_SLOTS;
pub const SIFT_SCOPE_IDX_WIN_SLOTS: usize = 8;
pub const SIFT_SCOPE_IDX_WIN_LEN: usize = 64;
pub const SIFT_SCOPE_OPT_INLINE_ENTS: usize = 128;
pub const SIFT_SCOPE_OPT_MAX_CACHED_ENTS: u32 = 65536;
pub const SIFT_SCOPE_OPT_LRU_SLOTS: usize = 4;

pub const SIFT_SCOPE_STREAM_HOT_BASE: u32 = 0;
pub const SIFT_SCOPE_STREAM_COLD_BASE: u32 = 1024;
pub const SIFT_SCOPE_STREAM_DICT: u32 = 2048;
pub const SIFT_SCOPE_STREAM_EM: u32 = 2049;
pub const SIFT_SCOPE_STREAM_ROUTE: u32 = 2050;
pub const SIFT_SCOPE_STREAM_HOT_HDR: u32 = 2051;
pub const SIFT_SCOPE_STREAM_COMPACT: u32 = 2052;
pub const SIFT_SCOPE_STREAM_MONTHMAP: u32 = 2053;
pub const SIFT_SCOPE_STREAM_DSET: u32 = 2054;
pub const SIFT_SCOPE_STREAM_LAZY_GROUPS: u32 = 2055;
pub const SIFT_SCOPE_STREAM_OPT_DIR: u32 = 2056;
pub const SIFT_SCOPE_STREAM_EM_RANGE: u32 = 2057;

pub use crate::f2::scope::store::common::CScopeChunkExtent;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeSubChunk {
    pub off: u64,
    pub len: u32,
    pub crc: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeChunkTreeHdr {
    pub magic: u32,
    pub version: u16,
    pub nchunks: u16,
    pub hot_hdr_off: u32,
    pub hot_hdr_len: u32,
    pub hot_hdr_raw_len: u32,
    pub hot_hdr_crc: u32,
    pub cold_stream_off: u64,
    pub raw_total_len: u64,
    pub chunks_off: u64,
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopePackedRange {
    pub raw_off: u64,
    pub raw_len: u64,
    pub blob_off: u64,
    pub blob_len: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeSubIndexPatch {
    pub idx_off: u64,
    pub nsub: u32,
    pub pad: u32,
    pub index: *mut CScopeSubChunk,
}

impl Default for CScopeSubIndexPatch {
    fn default() -> Self {
        Self {
            idx_off: 0,
            nsub: 0,
            pad: 0,
            index: core::ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeSubLruSlot {
    pub stream_id: u32,
    pub sub_idx: u32,
    pub len: u32,
    pub pad: u32,
    pub used: u64,
    pub bytes: *mut u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeSubIdxWin {
    pub stream_id: u32,
    pub first_idx: u32,
    pub count: u32,
    pub nsub: u32,
    pub used: u64,
    pub entries: [CScopeSubChunk; SIFT_SCOPE_IDX_WIN_LEN],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeExtentReader {
    pub cx: *mut sift_abi::HostMemCtx,
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub slot: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeOptSubSlot {
    pub valid: bool,
    pub pad0: [u8; 3],
    pub sub_idx: u32,
    pub sub_len: u32,
    pub sub_cap: u32,
    pub used: u64,
    pub sub_bytes: *mut u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeOptCache {
    pub checked: bool,
    pub is_var: bool,
    pub has_entries: bool,
    pub pad0: u8,
    pub cnt: u32,
    pub idx_off: u64,
    pub lru_clock: u64,
    pub ext_entries: *mut CScopeOptSubEntry,
    pub entries: [CScopeOptSubEntry; SIFT_SCOPE_OPT_INLINE_ENTS],
    pub lru: [CScopeOptSubSlot; SIFT_SCOPE_OPT_LRU_SLOTS],
}

/// Exact C ABI layout of `ScopeChunkReader` (31,368 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeChunkReader {
    pub rel: *mut sift_abi::HostRel,
    pub locator: CRelFileLocator,
    pub relhash: u32,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub sec: *const c_void,
    pub cow: *const CScopeCowDir,
    pub cow_parts: *mut *mut sift_pg_col::host::types::CSiftPart,
    pub cow_ends: *mut u64,
    pub cow_read_page: *mut c_void,
    pub root_prefix: u32,
    pub nextents: u32,
    pub extents: *mut CScopeChunkExtent,
    pub extent_readers: [CScopeExtentReader; 2],
    pub cx: *mut sift_abi::HostMemCtx,
    pub hdr: CScopeChunkTreeHdr,
    pub chunks: *mut CScopeKeyRangeChunk,
    pub key_chunks: *mut u16,
    pub key_chunk_max_hi: *mut i64,
    pub nkey_chunks: u16,
    pub pad0: [u8; 6],
    pub hot_start: *mut u64,
    pub cold_start: *mut u64,
    pub spans: [CScopePlaneSpan; SIFT_SCOPE_SECTIONS_CAP],
    pub nspans: u32,
    pub pad1: u32,
    pub cold_end: u64,
    pub hot_hdr_start: u64,
    pub dict_start: u64,
    pub dict_off: u64,
    pub dict_len: u64,
    pub em_start: u64,
    pub em_off: u64,
    pub em_len: u64,
    pub monthmap: CScopePackedRange,
    pub dset_stream: CScopePackedRange,
    pub lazy_groups: CScopePackedRange,
    pub opt_dir: CScopePackedRange,
    pub em_spans: *mut CScopeEmSpan,
    pub nem_spans: u32,
    pub em_cached: u32,
    pub em_entries: *mut u8,
    pub route_start: u64,
    pub tail_start: u64,
    pub rawlen: u64,
    pub hot_hdr_raw: *mut u8,
    pub verify: bool,
    pub no_put: bool,
    pub pad2: [u8; 6],
    pub lru_clock: u64,
    pub trim_clock: u64,
    pub idx_clock: u64,
    pub nlru: u32,
    pub pad3: u32,
    pub lru: [CScopeSubLruSlot; SIFT_SCOPE_SUB_LRU_SLOTS],
    pub idx_win: [CScopeSubIdxWin; SIFT_SCOPE_IDX_WIN_SLOTS],
    pub opt_cache: [CScopeOptCache; 5],
}

/// Exact C ABI layout of `ScopeStreamChunkPlan` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeStreamChunkPlan {
    pub off: u64,
    pub rlen: u32,
    pub old_off: u64,
    pub old_len: u32,
    pub old_crc: u32,
    pub can_reuse: bool,
    pub borrowed: bool,
    pub action: u8,
    pub job_idx: u32,
    pub crc: u32,
}

const _: () = {
    use core::mem::size_of;
    assert!(size_of::<CScopeChunkExtent>() == 24);
    assert!(size_of::<CScopeSubChunk>() == 16);
    assert!(size_of::<CScopeChunkTreeHdr>() == 64);
    assert!(size_of::<CScopePackedRange>() == 32);
    assert!(size_of::<CScopeSubIndexPatch>() == 24);
    assert!(size_of::<CScopeSubLruSlot>() == 32);
    assert!(size_of::<CScopeSubIdxWin>() == 1048);
    assert!(size_of::<CScopeOptSubSlot>() == 32);
    assert!(size_of::<CScopeOptCache>() == 4256);
    assert!(size_of::<CScopeChunkReader>() == 31368);
    assert!(size_of::<CScopeStreamChunkPlan>() == 48);
    assert!(size_of::<CSiftScopeChunkStats>() == 232);
};

/// Exact C ABI layout of `SiftScopeChunkStats` (232 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeChunkStats {
    pub last_reused_chunks: i64,
    pub last_total_chunks: i64,
    pub decompressed_bytes: i64,
    pub packed_read_blocks: i64,
    pub extent_writes: i64,
    pub extent_reuses: i64,
    pub reused_bytes_written: i64,
    pub extent_payload_written: i64,
    pub root_payload_written: i64,
    pub extent_bytes_written: i64,
    pub reused_decompressed_bytes: i64,
    pub reused_hot_hits: i64,
    pub reused_hot_misses: i64,
    pub hot_packed_bytes: i64,
    pub cold_packed_bytes: i64,
    pub header_packed_bytes: i64,
    pub route_packed_bytes: i64,
    pub entity_month_packed_bytes: i64,
    pub dict_packed_bytes: i64,
    pub monthmap_packed_bytes: i64,
    pub scope_chunks_rewritten: i64,
    pub clean_payload_bytes_reencoded: i64,
    pub cow_spans_reused_early: i64,
    pub cow_spans_deduped_late: i64,
    pub em_spans_reused_early: i64,
    pub em_spans_rebuilt: i64,
    pub em_cubes_reencoded: i64,
    pub packed_temp_bytes: i64,
    pub cow_bytes_written: i64,
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_f2_scope_chunk_stats: crate::scope::store::CStaticCell<CSiftScopeChunkStats> =
    crate::scope::store::CStaticCell::new(CSiftScopeChunkStats {
        last_reused_chunks: 0,
        last_total_chunks: 0,
        decompressed_bytes: 0,
        packed_read_blocks: 0,
        extent_writes: 0,
        extent_reuses: 0,
        reused_bytes_written: 0,
        extent_payload_written: 0,
        root_payload_written: 0,
        extent_bytes_written: 0,
        reused_decompressed_bytes: 0,
        reused_hot_hits: 0,
        reused_hot_misses: 0,
        hot_packed_bytes: 0,
        cold_packed_bytes: 0,
        header_packed_bytes: 0,
        route_packed_bytes: 0,
        entity_month_packed_bytes: 0,
        dict_packed_bytes: 0,
        monthmap_packed_bytes: 0,
        scope_chunks_rewritten: 0,
        clean_payload_bytes_reencoded: 0,
        cow_spans_reused_early: 0,
        cow_spans_deduped_late: 0,
        em_spans_reused_early: 0,
        em_spans_rebuilt: 0,
        em_cubes_reencoded: 0,
        packed_temp_bytes: 0,
        cow_bytes_written: 0,
    });

pub(crate) use crate::f2::scope::store::chunk::cow::range_within;

/// Computes `ScopeHotSubKey` matching `sift_scope_sub_key` in `chunk_tree.h`.
pub(crate) fn compute_sub_key(
    r: &CScopeChunkReader,
    part_gen: u64,
    off: u64,
    len: u64,
    stream: u32,
    sub: u32,
) -> CScopeHotSubKey {
    let mut key = CScopeHotSubKey {
        locator: r.locator,
        pad: 0,
        chunk_gen: part_gen,
        stream_id: stream,
        sub_idx: sub,
    };
    if (off & crate::scope::store::SIFT_SCOPE_EXTENT_BIT) != 0 {
        let slot = ((off & !crate::scope::store::SIFT_SCOPE_EXTENT_BIT) >> 32) as u32;
        if slot < r.nextents && !r.extents.is_null() {
            // SAFETY: `slot < r.nextents`.
            let ext = unsafe { *r.extents.add(slot as usize) };
            key.chunk_gen = ext.chunk_gen;
        }
    } else if !r.cow.is_null() {
        // SAFETY: `r.cow` is a valid `ScopeCowDir *`.
        unsafe { crate::scope::store::chunk::cow::sift_scope_cow_key(r.cow, off, len, &mut key) };
    }
    key
}
