//! C-ABI struct mirrors and compile-time layout assertions for `src/col/f2/cube/`.

use core::ffi::{c_char, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

pub use crate::f2_storage::cube::{
    SiftCI128A8, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDSetC, SiftScopeDayEntryC,
    SiftScopeDayTableC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC,
    SiftScopeGroupMVal, SiftScopeLeafAggC, SiftScopeNeedMaskC, SiftScopeRollupDefC, SiftScopeRowsC,
    SiftScopeShapeC,
};
pub use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP, SIFT_SLA_SUMSQ_OVF};
pub use sift_f2_wire::meas_mask::SIFT_SCOPE_MEAS_CAP;

pub const SIFT_SCOPE_DIMS_CAP: usize = 8;
pub const SIFT_SCOPE_ROLLUPS_CAP: usize = 4;
pub const SIFT_SCOPE_RDIMS_CAP: usize = 6;
pub const SIFT_SCOPE_DSETS_CAP: usize = 4;
pub const SIFT_SCOPE_DIM_GROUPS: u32 = 4096;
pub const SIFT_SCOPE_ROLLUP_TUPLES: u32 = 4096;
pub const SIFT_SCOPE_DSET_CAP: u32 = 65_536;
pub const SIFT_SCOPE_TOPK_CAP: u32 = 64;
pub const SIFT_GRANULE_ROW_BITS: u32 = 13;
pub const SIFT_GRANULE_ROW_MASK: u32 = (1u32 << SIFT_GRANULE_ROW_BITS) - 1;
pub const SIFT_TOPK_COMPACT_GRANS: u32 = 1u32 << 19;
pub use sift_abi::format::SIFT_GRANULE_ROWS;
pub const SIFT_MEAS_ASIDE: u8 = 2;

pub const SIFT_SUB_BOUNDS: u32 = 1;
pub const SIFT_SUB_DSETS: u32 = 2;
pub const SIFT_SUB_FLOAT: u32 = 4;

pub const SIFT_SCOPE_ABSORBED_MAGIC: u32 = 0x5341_4253;
pub const SIFT_SCOPE_ABSORBED_DELTAS_MAGIC: u32 = 0x5341_4244;

pub const SIFT_SMETA_META_MAGIC: u32 = 0x5343_4D36;
pub const SIFT_SCOPE_META_VER: u16 = 2;
pub const SIFT_SCOPE_META_VER_V3: u16 = 3;
pub const SIFT_SMETA_CLUSTERED_11: u32 = 1u32 << 3;
pub const SIFT_SMETA_TOPK_WIDE: u32 = 1u32 << 4;
pub const SIFT_SMETA_MULTISET: u32 = 1u32 << 5;
pub const SIFT_SMETA_NULL_FILTERED: u32 = 1u32 << 6;
pub const SIFT_SMETA_CLUSTERED_PP: u32 = 1u32 << 7;
pub const SIFT_SMETA_MULTI_TOPK: u32 = 1u32 << 8;
pub const SIFT_SMETA_VAR_TOPK: u32 = 1u32 << 9;
pub const SIFT_SMETA_TOPK_DELTA: u32 = 1u32 << 10;
pub const SIFT_SMETA_MAP_MEAS: u32 = 1u32 << 11;
pub const SIFT_SMETA_OFF64: u32 = 1u32 << 12;
pub const SIFT_SMETA_DUAL_EXCL: u32 = 1u32 << 14;
pub const SIFT_SMETA_L0_OFF64: u32 = 1u32 << 17;
pub const SIFT_SMETA_L1_OFF64: u32 = 1u32 << 18;
pub const SIFT_SMETA_DSETS: u32 = 1u32 << 19;
pub const SIFT_SMETA_LIST_MEAS: u32 = 1u32 << 20;
pub const SIFT_SMETA_L1_MEAS_ONLY: u32 = 1u32 << 21;
pub const SIFT_SMETA_NATIVE_V3: u32 = 1u32 << 24;
pub const SIFT_SMETA_ENTITY_MONTH: u32 = 1u32 << 15;
pub const SIFT_SMETA_PART_ALIGNED: u32 = 1u32 << 23;
pub const SIFT_L1_HAS_IMPURE: u32 = 1u32 << 1;
pub const SIFT_L1_ALL_PURE: u32 = 1u32 << 2;
pub const SIFT_L1_FULL_SHAPE: u32 = 1u32 << 8;
pub const SIFT_L2_NULL_TIME_KNOWN: u32 = 1u32 << 6;
pub const SIFT_L2_HAS_NULL_TIME: u32 = 1u32 << 7;
pub const SIFT_SCOPE_INLINE_SCAN: u32 = u32::MAX - 1;
pub const SIFT_SCOPE_MIN_SLICE_ROWS: u32 = 32;
pub const SIFT_SCOPE_DELTA_GRAN_MAX: u32 = 1024;
pub const SIFT_SCOPE_DELTA_GRAN_PCT: u64 = 5;
pub const SIFT_SCOPE_DELTA_NODE_MAX: u64 = 512;
pub const SIFT_SCOPE_DELTA_ROOT_MAX: u64 = 2048;
pub const SIFT_SMETA_OPEN_LAZY_TOPK: u32 = 1;
pub const SIFT_SCOPE_PP_AUTO_PCT: u32 = 75;
pub const SIFT_SCOPE_RING_NONNULL_PCT: u64 = 50;
pub const SIFT_SCOPE_SECTIONS_CAP: usize = 32;
pub const SIFT_SCOPE_PURE_GRANULE: u32 = u32::MAX;
pub const SIFT_SCOPE_L1_CAP: usize = 64;
pub const SIFT_SCOPE_PATCH_MEMBERS: u32 = 64;
pub const SIFT_SCOPE_UNASSIGNED_KEY: i64 = i64::MIN;
pub const SIFT_SCOPE_NO_MONTH: i32 = i32::MIN;
pub const SIFT_SCOPE_TOPK_RINGS_CAP: u32 = 4;
pub const SIFT_SCOPE_SPILL_BLK: u32 = 64 * 1024;
pub const SIFT_TSTRIDE_ROWS: usize = 256;

pub const SIFT_MPOST_MAGIC: u32 = 0x534D_5031;
pub const SIFT_MPOST_VER: u16 = 1;
pub const SIFT_MPOST_V2_MAGIC: u32 = 0x534D_5032;
pub const SIFT_MPOST_V2_VER: u16 = 2;
pub const SIFT_MPOST_BLOCK: u32 = 256;
pub const SIFT_MPOST_HDR_RDEP: u16 = 1u16 << 0;
pub const SIFT_MPOST_PART_COARSE: u16 = 1u16 << 0;
pub const SIFT_MPOST_PART_BITMAP: u16 = 1u16 << 1;

pub const SIFT_L1_HAS_BLOOM: u32 = 1u32 << 0;
pub const SIFT_L1_HAS_MONTHS: u32 = 1u32 << 3;
pub const SIFT_L1_REL_OFF: u32 = 1u32 << 5;
pub const SIFT_L1_CELL_REL: u32 = 1u32 << 6;
pub const SIFT_L1_MONTHS_FROM_DAYS: u32 = 1u32 << 7;
pub const SIFT_L2_HAS_TOPK: u32 = 1u32 << 1;
pub const SIFT_L2_HAS_MONTHMAP: u32 = 1u32 << 2;
pub const SIFT_L2_HAS_MONTHS: u32 = 1u32 << 3;
pub const SIFT_L2_TOPK_PARTIAL: u32 = 1u32 << 5;
pub const SIFT_L2_REL_OFF: u32 = 1u32 << 8;
pub const SIFT_L2_CELL_REL: u32 = 1u32 << 9;
pub const SIFT_L2_PART_LOCAL: u32 = 1u32 << 10;
pub const SIFT_SEC_FOOTER_OFF64: u32 = 1u32 << 0;

pub const SIFT_MMAP_BITSET: u16 = 1u16 << 0;
pub const SIFT_MMAP_LIST16: u16 = 1u16 << 1;
pub const SIFT_MMAP_LIST32: u16 = 1u16 << 2;

pub const SIFT_RING_KIND_TIMESTAMP: u8 = 1;
pub const SIFT_RING_KIND_ORDINAL: u8 = 3;

pub const SIFT_HOMES_OTHER: u32 = 1;
pub const SIFT_HOMES_LACK: u32 = 2;
pub const SIFT_ENT_ROUTE_MAGIC: u32 = 0x4552_5436;
pub const SIFT_ENT_ROUTE_VER: u16 = 1;
pub const SIFT_ENT_ROUTE_MULTI: u32 = 1u32 << 31;
pub const SIFT_ENT_ROUTE_FENCE: u32 = 256;
pub const SIFT_ENT_ROUTE_HAS_PARTS: u16 = 1u16 << 0;
pub const SIFT_ENT_ROUTE_MULT: u16 = 1u16 << 1;
pub const SIFT_ENT_ROUTE_EXACT: u16 = 1u16 << 2;
pub const SIFT_ENT_ROUTE_PARTS_MAGIC: u32 = 0x4552_5032;

pub const SIFT_PAIR_CKPT_V2_MAGIC: u32 = 0x5043_4B32;
pub const SIFT_PAIR_CKPT_V2_VER: u16 = 2;
pub const SIFT_PAIR_CKPT_V2_BLOCK: u32 = 256;
pub const SIFT_PCK2_EXACT: u16 = 1u16 << 0;
pub const SIFT_PCK2_MULT: u16 = 1u16 << 1;
pub const SIFT_PCK2_BLK_SINGLETON: u16 = 1u16 << 0;
pub const SIFT_PCK2_BLK_HAS_MULT: u16 = 1u16 << 1;

pub const SIFT_ENT_MONTH_MAGIC: u32 = 0x454D_4E32;
pub const EM_FENCE: u32 = 256;
pub const EM_MAX_RUNS: usize = 496;
pub const EM_PARTS_MAX: usize = 8;
pub const EM_HLL_M: usize = 2048;

pub const SIFT_SCOPE_POOL_BLK: u32 = 8 * 1024;
pub const SIFT_SCOPE_SPILL_SLOTS: u32 = 32;

pub const SIFT_PAR_SHARD_MAGIC: u32 = 0x5350_4D31;
pub const SIFT_PAR_SHARD_L1_OFF64: u32 = 1u32 << 0;
pub const SIFT_PAR_SHARD_OFF64: u32 = 1u32 << 1;
pub const SIFT_L2_SINGLE_L1: u32 = 1u32 << 0;
pub const SIFT_SMETA_DICT64: u32 = 1u32 << 13;
pub const SIFT_SMETA_L2_ONLY: u32 = 1u32 << 22;
pub const SIFT_SMETA_EM_DAY_MASKS: u32 = 1u32 << 25;
pub const SIFT_SMETA_LIST_CUBE: u32 = 1u32 << 26;
pub const SIFT_SCOPE_PAR_MERGE_MAX_ITEMS: usize = 256;
pub const SIFT_SCOPE_PAR_MERGE_MAX_SRC: usize = 64;
pub const SIFT_SMETA_CODED_MEM: u32 = 1u32 << 1;

pub const SEC_SCOPE_HDR: u16 = 0x0401;
pub const SEC_SCOPE_DICT: u16 = 0x0402;
pub const SEC_SCOPE_L0_SLICE: u16 = 0x0403;
pub const SEC_SCOPE_L1: u16 = 0x0404;
pub const SEC_SCOPE_TOPK: u16 = 0x0405;
pub const SEC_SCOPE_MONTHMAP: u16 = 0x0406;
pub const SEC_SCOPE_L2: u16 = 0x0407;
pub const SEC_SCOPE_KEYDIR: u16 = 0x0408;
pub const SEC_SCOPE_ENT_ROUTE: u16 = 0x0409;
pub const SEC_SCOPE_MAP_MEAS: u16 = 0x040A;
pub const SEC_SCOPE_MEMBER_KEYS: u16 = 0x040B;
pub const SEC_SCOPE_DAYBLOCKS: u16 = 0x040C;
pub const SEC_SCOPE_L2_YEAR: u16 = 0x040D;
pub const SEC_SCOPE_EXCL: u16 = 0x040E;
pub const SEC_SCOPE_ENTITY_MONTH: u16 = 0x040F;
pub const SEC_SCOPE_DIMS_META: u16 = 0x0410;
pub const SEC_SCOPE_BASE_BINS: u16 = 0x0411;
pub const SEC_SCOPE_LIST_MEAS: u16 = 0x0412;
pub const SEC_SCOPE_PART_OWNER: u16 = 0x041A;
pub const SEC_SCOPE_PART_CONTRIB: u16 = 0x041B;
pub const SEC_SCOPE_DSET_STREAMS: u16 = 0x041E;
pub const SEC_SCOPE_PAIR_CKPT_V2: u16 = 0x041F;
pub const SEC_SCOPE_MEMBER_POSTINGS: u16 = 0x0420;
pub const SEC_SCOPE_LAZY_GROUPS: u16 = 0x0421;
pub const SEC_SCOPE_ABSORBED: u16 = 0x0423;
pub const SEC_SCOPE_OPT_DIR: u16 = 0x0424;
pub const SEC_SCOPE_LIST_CUBE: u16 = 0x0425;

pub const SIFT_OPT_STREAM_MAGIC_DSET: u32 = 0x5344_5331;
pub const SIFT_OPT_STREAM_MAGIC_GROUP: u32 = 0x534C_4731;
pub const SIFT_OPT_STREAM_VER: u16 = 1;
pub const SIFT_OPT_STREAM_RESTART: u32 = 256;

pub const SIFT_EM_DM_WIDE_LEN: u8 = 255;
pub const SIFT_EM_DM_WIRE_BYTES: usize = 2 + 4 + 2 + 3 * 2 * 8 + (SIFT_SCOPE_MEAS_CAP as usize) * 4;

pub const SIFT_PART_CONTRIB_MAGIC: u32 = 0x5350_4331;
pub const SIFT_SCOPE_ROOT_V3_MAGIC: u32 = 0x5352_5633;
pub const SIFT_SCOPE_ROOT_V3_VER: u16 = 3;
pub const SIFT_SCOPE_KEY_ROUTE_MAGIC: u32 = 0x534B_5233;
pub const SIFT_SRV3_NO_GLOBAL_L2: u16 = 1 << 0;
pub const SIFT_SSTREAM_PART_CUBES: u16 = 1;
pub const SIFT_SSTREAM_KEY_ROUTE: u16 = 2;
pub const SIFT_PCONTRIB_FLAG_BOUNDS: u32 = 1 << 0;
pub const SEC_SCOPE_PART_DIR: u16 = 0x041C;
pub const SEC_SCOPE_PART_CUBES: u16 = 0x041D;
pub const SEC_SCOPE_KEY_PART_ROUTE: u16 = 0x0422;

pub const SIFT_SCOPE_KEY_BLOCK: u32 = 256;
pub const SIFT_SEC_LZ4: u32 = 1 << 0;
pub const SIFT_SEC_TOPK_BLOCKS: u32 = 1 << 1;
pub const SIFT_SEC_TOPK_BLOCKS64: u32 = 1 << 2;
pub const SIFT_SCOPE_TOPK_LZ4_MIN_PCT: u64 = 10;

pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;

pub const SIFT_SCOPE_L1_MIN: u16 = 16;
pub const SIFT_SCOPE_BUILD_MEM_DEF: usize = 64 * 1024 * 1024;
pub const SIFT_SCOPE_POOL_INLINE: u64 = 16 * 1024 * 1024;
pub const SIFT_MEM_POOL_MAX_INLINE: u64 = (PG_MAX_ALLOC_SIZE as u64 / 2) - 1;
pub const SIFT_EMIT_STREAM_POOL_CAP: u64 = 2 * 1024 * 1024;
pub const SIFT_EMIT_STREAM_NPOOLS: usize = 15;
pub const SIFT_SMETA_TWO_HOP: u32 = 1 << 2;
pub const SIFT_SMETA_CLUSTERED: u32 = SIFT_SMETA_CLUSTERED_11 | SIFT_SMETA_CLUSTERED_PP;
pub use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
pub const SIFT_L1_ROWBUF_FOLD_SMALL: usize = 512 * 1024;
pub const SIFT_L1_ROWBUF_KEEP: usize = 64 * 1024;

mod direct_calls;
mod direct_calls_ext;
mod direct_fields;
mod direct_orch;
mod externs_build;
mod externs_core;
mod externs_cube;
mod externs_cube_bld;
mod externs_merge;
mod externs_refresh;
mod layout;
pub(crate) mod pg_leaf;
mod phase_visit;
mod probe_trampolines;
mod types_core;
mod types_io;
mod types_meta;
mod types_refresh;

pub(crate) use direct_calls::*;
pub(crate) use direct_calls_ext::*;
pub(crate) use direct_fields::*;
pub(crate) use direct_orch::*;
pub use externs_build::*;
pub use externs_core::*;
pub use externs_cube::*;
pub use externs_cube_bld::*;
pub use externs_merge::*;
pub use externs_refresh::*;
pub(crate) use pg_leaf::*;
pub(crate) use phase_visit::*;
pub(crate) use probe_trampolines::*;
pub use types_core::*;
pub use types_io::*;
pub use types_meta::*;
pub use types_refresh::*;
