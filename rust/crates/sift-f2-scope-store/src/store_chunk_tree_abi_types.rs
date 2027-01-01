//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeSubChunk {
    pub off: u64,
    pub len: u32,
    pub crc: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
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
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopePackedRange {
    pub raw_off: u64,
    pub raw_len: u64,
    pub blob_off: u64,
    pub blob_len: u64,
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
