//! Shared Format 2 storage and cross-domain C-ABI constants.

#![allow(dead_code)]

#[allow(unused_imports)]
use core::ffi::{c_char, c_int};

pub const BTEQUAL_STRATEGY: i32 = 3;
pub const COL_IN_SIZE: usize = 120;
pub const F2T_AM_PREAGG: u16 = 6;
pub const F2T_CC_ALG_LZ4: i32 = 1;
pub const F2T_CC_ALG_ZSTD: i32 = 2;
pub const F2T_DV_MASK_WORDS: usize = 128;
pub const F2T_PART_COMPACT: i32 = 20987;
pub const F2T_PDIST_I64_COUNTED: u8 = 10;
pub const F2T_PDIST_I64_DELTA_C: u8 = 9;
pub const F2T_PDIST_I64_LIST: u8 = 3;
pub const F2T_PDIST_INLINE_I64: u8 = 7;
pub const F2T_PDIST_INLINE_U32: u8 = 8;
pub const F2T_PDIST_U32_LIST: u8 = 2;
pub const F2T_POINT_MAGIC: u32 = 0x4454_4E50;
pub const F2T_POINT_NO_LEAF: u16 = 0xFFFF;
pub const F2T_POINT_ROW_BITS: u32 = 13;
pub const F2T_POINT_VERSION: u16 = 2;
pub const F2T_PREAGG_MAGIC: u32 = 0x3247_4150;
pub const F2T_SOURCE_PAGE_PARTS: usize = 16;
pub const F2T_SPLIT_LOCK_BLKNO: u32 = 0xFFFF_FFFE;
pub const F2T_TIER_HOT_L0: i32 = 1;
pub const F2T_TIER_WARM_L1: i32 = 2;
pub const F2T_VEC_LEN: usize = 2048;
pub const F2T_VEC_PAD: usize = 64;
pub const F2_NCOLS: usize = 4;
#[allow(unused_imports)]
pub use crate::abi::consts::FROZEN_TRANSACTION_ID;
#[allow(unused_imports)]
pub use crate::abi::consts::INDEX_MAX_KEYS;
pub const MAX_GENERIC_XLOG_PAGES: usize = 4;
pub const OFF_PART_REMOTE: usize = 176;
#[allow(unused_imports)]
pub use crate::abi::consts::PAGE_DATA_OFF;
pub const PART_ENTRY_SIZE: usize = 192;
#[allow(unused_imports)]
pub use crate::f2::consts::PART_LOCK_CHANGE;
pub const PG_EXCLUSIVE_LOCK: c_int = 7;
pub const PG_FROZEN_XID: u32 = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::SEC_GRANULES;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_AGG_TOTALS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_COL_STATS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_DERIVED_LIST;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_DICTS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_GRANULE_DIR;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_GRANULE_TSTRIDE;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_KEY_MARKS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_KLL;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_LOOKUP_DEPS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_LOOKUP_RAW_CUBE;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_LOOKUP_ROUTE;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_MERGEABLE_STATS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_PREAGG;
pub const SEC_PREAGG_CELL_COUNTS: u16 = 0x0221;
#[allow(unused_imports)]
pub use crate::abi::consts::SEC_SCHEMA;
#[allow(unused_imports)]
pub use crate::abi::consts::SEC_SCHEMA_DEFAULTS;
#[allow(unused_imports)]
pub use crate::abi::consts::SEC_TID_HASH;
#[allow(unused_imports)]
pub use crate::abi::consts::SEC_TID_INDEX;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_PREAGG_ROLLUP;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_TID_OFFSETS;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_TIME_DAYMASK;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_VARIANT_EXC;
#[allow(unused_imports)]
pub use crate::f2::consts::SEC_VERS;
pub const SIFT_AUX_SKIP_AGG_CAP: u64 = 67_108_864;
pub const SIFT_AUX_SKIP_COMP_PERMILLE: u64 = 5;
pub const SIFT_BASE_COMPRESSED: u32 = 4;
pub const SIFT_BASE_REBUILT: u32 = 8;
pub const SIFT_BUILD_MAX_PARTS: u64 = 65536;
pub const SIFT_BUILD_SAMPLE_RANGES: u32 = 32;
pub const SIFT_BUILD_SAMPLE_ROWS: u64 = 8192;
pub const SIFT_CCM_LAYER: u8 = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CDCOL_HAS_TAG;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CDLA_DIRTY_TIME0;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CDLA_DIRTY_TIME1;
pub const SIFT_CENC_ALL_NULL: u16 = 9;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_CENC_DICT_CODE;
pub const SIFT_CENC_FIXED16: u16 = 23;
pub const SIFT_CENC_KEY_PRESENT: u16 = 24;
pub const SIFT_CENC_LIST_LEN: u16 = 8;
pub const SIFT_CENC_STR_BLOCK: u16 = 22;
pub const SIFT_CENC_STR_FSST: u16 = 21;
pub const SIFT_CENC_STR_PROMO: u16 = 26;
pub const SIFT_CFILT_ALL_FALSE: c_int = 0;
pub const SIFT_CFILT_ALL_TRUE: c_int = 1;
pub const SIFT_CFILT_BITS: c_int = 2;
pub const SIFT_CFILT_UNSUPPORTED: c_int = 3;
pub const SIFT_CFILT_WORDS: usize = 128;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_ASTEXT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_AUTO;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_BOOL;
pub const SIFT_CHINT_INTERVAL: u8 = 4;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_NUM64;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_UUID;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_CHINT_NUM128;
pub const SIFT_CHINT_VIEW: u8 = 6;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHUNK_ALL_NULL;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHUNK_ALL_VALID;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHUNK_COMPRESSED;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHUNK_ELEMS;
pub const SIFT_CHUNK_GROUP_SHIFT: u16 = 6;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHUNK_HAS_KINDS;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHUNK_HAS_OVERFLOW;
pub const SIFT_CHUNK_OWN_RAW: u8 = 1;
pub const SIFT_CHUNK_WIDE_STR_MIN: u64 = 1_069_481_729;
pub const SIFT_COL_DELTA_FOLD_MAX_PAGES: u32 = 16;
pub const SIFT_COL_TID_IDX: c_int = 0;
pub const SIFT_COMPACT_FOREGROUND: c_int = 0;
pub const SIFT_COMPACT_JOIN_ONLY: c_int = 1;
pub const SIFT_COMPACT_LIGHT: c_int = 2;
pub const SIFT_COMPACT_PAR_DONE: c_int = 1;
pub const SIFT_COMPACT_PAR_OFF: c_int = 0;
pub const SIFT_COMPACT_PAR_UNSETTLED: c_int = 2;
pub const SIFT_COMPACT_TRY_JOIN: c_int = 0;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_COMPAT_PACK_OWNERS;
pub const SIFT_COMPAT_TRACK_DELETES: u32 = 4;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_DEFAULTS_OK;
pub const SIFT_DEL_SLAB_BUSY: c_int = -2;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_BASE_DICT_REF;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_BATCH_CD;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_GLOBAL_MEMBER;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_HAS_WHERE_EXC;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_LIST_BYPASS_ONLY;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_PAYLOAD_SLICE;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_RETAINED;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_UNSETTLED_DV;
pub const SIFT_DICTS_CHUNK: u32 = 16384;
pub const SIFT_DICT_KIND_FSST: c_int = 1;
pub const SIFT_DICT_KIND_ZSTD: u16 = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_ENC_FRAMED;
pub const SIFT_ENC_KEY_ALL_ABSENT: u16 = 4096;
pub const SIFT_ENC_KEY_ALL_PRESENT: u16 = 2048;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_ENC_KEY_ANY;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_ENC_MASK;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_ENC_PART_DICT;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_EPOCH_NONE;
pub const SIFT_EXC_CLS_SHORT_STR: u16 = 0x800;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_EXC_CLS_VALID;
pub const SIFT_EXC_CLS_WIDE_BLOB: u16 = 0x400;
pub const SIFT_EXTLIST_CAP: u64 = 1016;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_F24_LOGICAL_LINEAGE;
pub const SIFT_F25_COL_LINEAGE_DIGEST: u64 = 1u64 << 58;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_F2_HOST_INDEX;
pub const SIFT_F2_MAX_RANGES: usize = 16;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_F2_SPLIT_LOCK_BLKNO;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_F2_PHASE_SAMPLE;
pub const SIFT_FORMAT2_MAJOR: c_int = 2;
pub const SIFT_FRAME_ROWS: c_int = 256;
pub const SIFT_FSM_MAX_EXTENT: u32 = 1024;
pub const SIFT_FSST_SIZE: usize = 7176;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_GDESC_ALL_FROZEN;
pub const SIFT_GDESC_HAS_PREAGG: u16 = 1 << 1;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_GDESC_SINGLE_XACT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_GRANULE_MAGIC;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_GDESC_PREAGG_SKIP;
pub const SIFT_GSTATE_HDR_FOLDED: u16 = 1 << 0;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_H_ABORTED;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_H_COMMITTED_NEW;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_H_COMMITTED_OLD;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_IOS_MAINT_SEQ;
pub const SIFT_IOS_SELECTIVE: c_int = 2;
pub const SIFT_KEY_BYTES_MAX: usize = 40;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KEY_COLS_MAX;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_KEY_PLAN_EMPTY;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_KEY_PLAN_FULL;
pub const SIFT_KLL_K_MAX: u16 = 1024;
pub const SIFT_KLL_K_MIN: u16 = 64;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KOP_EQ;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KOP_GE;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KOP_GT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KOP_IN;
pub const SIFT_KOP_ISNULL: u8 = 8;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KOP_LE;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_KOP_LT;
pub const SIFT_KOP_NOTNULL: u8 = 9;
pub const SIFT_KOP_PREFIX: u8 = 10;
pub const SIFT_L0B_HAS_KEYS: u32 = 2;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_L0B_HAS_TIME0;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_L0B_HAS_TIME1;
pub const SIFT_L0B_NONEMPTY: u32 = 1;
pub const SIFT_L0_BATCH_BYTES_OFF: usize = 4;
pub const SIFT_L0_BATCH_FLAGS_OFF: usize = 2;
pub const SIFT_L0_BATCH_HDR_SIZE: usize = 96;
pub const SIFT_L0_BATCH_KEY_HI_OFF: usize = 56;
pub const SIFT_L0_BATCH_KEY_LO_OFF: usize = 16;
pub const SIFT_L0_BATCH_ROW_COMPACT: u16 = 1;
pub const SIFT_L0_COMPACT_HDR: usize = 16;
pub const SIFT_L0_DIR_PD_PAGES: u16 = 2;
pub const SIFT_L0_FRESH_MAX: usize = 12;
pub const SIFT_L0_GC_SHARD_MASK: u32 = 255;
pub const SIFT_L0_SLAB_FLUSH_ROWS: u32 = 4096;
pub const SIFT_L0_SLAB_HDR: usize = 40;
pub const SIFT_L0_SLAB_HEAPREF: u16 = 1 << 3;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_L0_SLAB_MAGIC;
pub const SIFT_L0_SLAB_ROOM: usize = 8112;
pub const SIFT_L0_TABLE_HOT_OFF: usize = 4_196_352;
pub const SIFT_L0_TO_L1_DIRECT_ROWS: c_int = 1024;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_MAGIC;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_MANIFEST_TIME_COLS;
pub const SIFT_MAX_PART_LEVEL: u8 = 2;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_MEM_INIT_BLOCK;
pub const SIFT_META_FLAG_AUTO_PENDING: u32 = 4;
pub const SIFT_META_FLAG_DELETES_HEARD: u32 = 1 << 3;
pub const SIFT_META_FLAG_L0_COUNT: u32 = 1 << 7;
pub const SIFT_META_FLAG_QUARANTINED: u32 = 1u32 << 0;
pub const SIFT_META_FLAG_TRACK_PROBED: u32 = 1u32 << 5;
pub const SIFT_META_FLAG_UNKEYED: u32 = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_MK_COMPACT_L2;
pub const SIFT_MK_L0_SETTLE: c_int = 13;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_MK_TAIL_SHRINK;
pub const SIFT_MSTATS_JOINT_MAX: usize = 8;
pub const SIFT_OPT_STREAM_RESTART: usize = 256;
pub const SIFT_PACKED_MAGIC: u32 = 0x5346_504B;
pub const SIFT_PACKED_SLOT_MAX_BYTES: u64 = 2000;
pub const SIFT_PACKED_VERSION: u16 = 1;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PAG_BUDGET_SLACK;
pub const SIFT_PAG_DIST_BM_BITS: u32 = 32768;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PAG_ENUM_SLOTS;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PAG_WIRE_SOA;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PARTENTRY_HAS_TIME0;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PARTENTRY_HAS_TIME1;
pub const SIFT_PARTENTRY_L1_COUNT_BIT: u32 = 1 << 4;
pub const SIFT_PARTENTRY_L1_SHIFT: u32 = 16;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PARTENTRY_TAIL_BACKED;
pub const SIFT_PARTHDR_VERSION_2_1: u16 = 2;
pub const SIFT_PARTHDR_VERSION_2_3: u16 = 3;
pub const SIFT_PARTITION_MERGE_BYTES: u64 = 50_331_648;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PART_CHANGE;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PART_COMPACT;
pub const SIFT_PART_DESC_AGG_TOTALS: u32 = 0x2000;
pub const SIFT_PART_DESC_DV_TAIL_KNOWN: u16 = 32;
pub const SIFT_PART_DESC_HAS_DELTA_TAIL: u16 = 64;
pub const SIFT_PART_F21_DYN_JSONB: u32 = 2;
pub const SIFT_PART_F21_WIDE: u32 = 1;
pub const SIFT_PART_F24_COMPACT_VERS: u32 = 0x20;
pub const SIFT_PAR_VIEW_MAGIC: u64 = 0x5349_4654_5056_3200;
pub const SIFT_PD_CHAIN_ALL: c_int = 0;
pub const SIFT_PD_CHAIN_UNSETTLED: c_int = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PD_TID_MASK;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PD_TID_SUCC;
pub const SIFT_PEND_DEL_SEALED: u16 = 1 << 0;
pub const SIFT_PEND_DEL_SETTLED: u16 = 1 << 3;
pub const SIFT_PEND_DEL_WAITING: u16 = 1 << 5;
pub const SIFT_PEND_DEL_WAIT_INDEX: u32 = 64;
pub const SIFT_PEND_DEL_WAIT_SLAB: u16 = 1 << 7;
pub const SIFT_PF_WINDOW_GRANULES: usize = 8;
pub const SIFT_PK_INT64: u8 = 1;
pub const SIFT_PK_TEXT: u8 = 3;
pub const SIFT_PK_UUID16: u8 = 2;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PMEAS_F4;
pub const SIFT_POINT_MAX_COMP: usize = 4;
pub const SIFT_POINT_MIN_ROWS: u64 = 16384;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_POINT_ROWS_MAX;
pub const SIFT_POINT_ROW_BITS: u32 = 13;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_MAX_CUBES;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_MAX_DIMS;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_MAX_MEAS;
pub const SIFT_PREAGG_PLAN_SIZE: usize = 13472;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PROJ_MAX_COLS;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PRED_BOTH;
pub const SIFT_PROMO_NONE: u8 = 0;
pub const SIFT_PROMO_PREFIX_INT: u8 = 8;
pub const SIFT_PSK_HLL32: u16 = 1;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PSK_KLL;
pub const SIFT_PSK_KLL_TIMESTAMP: u16 = 6;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PT_DATA;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SCOPE_LINEAGE_ORD;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SCOPEREF_LINEAGE;
pub const SIFT_SEC_FLAG_INLINE: u16 = 0x2;
pub const SIFT_SEC_FLAG_NO_CRC: u16 = 8;
pub const SIFT_SEC_FLAG_REQUIRED: u16 = 1 << 0;
pub const SIFT_SEL_SLACK: usize = 8;
pub const SIFT_SHRED_DEFAULT_TEXT: u32 = 255;
pub const SIFT_SKIP_ALL_MATCH: c_int = 2;
pub const SIFT_SKIP_DECL_TRIGRAM: u8 = 2;
pub const SIFT_SKIP_MAY_MATCH: c_int = 1;
pub const SIFT_SKIP_NKINDS: usize = 5;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_SKIP_PRUNE;
pub const SIFT_SLAB_ABSENT: c_int = 0;
pub const SIFT_SLAB_DUE: c_int = 2;
pub const SIFT_SLAB_WAITING: c_int = 1;
pub const SIFT_STAGE_HEAP_REFS: c_int = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_TIDPROBE_NO;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_TIER_COLD_L2;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TIER_FETCH_BATCH;
pub const SIFT_TIER_HOT_L0: c_int = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_TIER_WARM_L1;
pub const SIFT_TRIGRAM_SATURATE: usize = 16384;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TSTRIDE_ROWS;
pub const SIFT_UNIQ_BLOOM_BLOCK_BITS: u64 = 512;
pub const SIFT_UNIQ_FILTER_MAGIC: u32 = 0x5546_4C54;
pub const SIFT_UNIQ_FILTER_VERSION: u16 = 1;
pub const SIFT_VALIDATION_VM_FLAG: u32 = 1 << 0;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_VEC_ALIGN;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_VEC_PAD;
pub const SIFT_VIS_PART_CLEAN: c_int = 1;
pub const SIFT_XSTAT_ABORTED: c_int = 3;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_XSTAT_COMMITTED;
pub const SKIP_TAB_N: usize = 16384;
pub const SK_ISNULL: i32 = 0x0001;
pub const SK_SEARCHNULL: i32 = 0x0040;
#[allow(unused_imports)]
pub use crate::abi::consts::SNAPSHOT_ANY;
#[allow(unused_imports)]
pub use crate::abi::consts::SNAPSHOT_MVCC;
pub const VALIDATE_BLOCKS_PER_WORD: u32 = 64;
pub const VALIDATE_QUEUE_BYTES: c_int = 16 * 1024;
pub const VALIDATE_STORE_KB: c_int = 256;
pub const VISIBILITYMAP_ALL_VISIBLE: u32 = 0x01;
pub const WALK_MAX: u32 = 1_048_576;
