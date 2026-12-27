//! C-ABI struct mirrors and compile-time layout assertions for `src/col/f2/cube/`.

use core::ffi::{c_char, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

pub use crate::shared::SiftCI128A8;
pub use crate::shared::SiftMeasMaskC;
pub use crate::shared::SiftScopeCubeAccC;
pub use crate::shared::SiftScopeDSetC;
pub use crate::shared::SiftScopeDayEntryC;
pub use crate::shared::SiftScopeDayTableC;
pub use crate::shared::SiftScopeDimC;
pub use crate::shared::SiftScopeGroupBinsC;
pub use crate::shared::SiftScopeGroupExtC;
pub use crate::shared::SiftScopeGroupMC;
pub use crate::shared::SiftScopeLeafAggC;
pub use crate::shared::SiftScopeNeedMaskC;
pub use crate::shared::SiftScopeRollupDefC;
pub use crate::shared::SiftScopeRowsC;
pub use crate::shared::SiftScopeShapeC;
pub use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP, SIFT_SLA_SUMSQ_OVF};
pub use sift_f2_wire::meas_mask::SIFT_SCOPE_MEAS_CAP;

pub use crate::f2::consts::{
    SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_DSETS_CAP, SIFT_SCOPE_RDIMS_CAP,
    SIFT_SCOPE_ROLLUPS_CAP,
};
pub const SIFT_SCOPE_ROLLUP_TUPLES: u32 = 4096;
pub const SIFT_SCOPE_DSET_CAP: u32 = 65_536;

pub use crate::f2::consts::SIFT_SCOPE_TOPK_CAP;
pub const SIFT_GRANULE_ROW_BITS: u32 = 13;
pub const SIFT_GRANULE_ROW_MASK: u32 = (1u32 << SIFT_GRANULE_ROW_BITS) - 1;

pub use crate::f2::consts::{SIFT_MEAS_ASIDE, SIFT_TOPK_COMPACT_GRANS};
pub use sift_abi::format::SIFT_GRANULE_ROWS;

pub const SIFT_SUB_BOUNDS: u32 = 1;
pub const SIFT_SUB_DSETS: u32 = 2;
pub const SIFT_SUB_FLOAT: u32 = 4;

pub const SIFT_SCOPE_ABSORBED_MAGIC: u32 = 0x5341_4253;
pub const SIFT_SCOPE_ABSORBED_DELTAS_MAGIC: u32 = 0x5341_4244;

pub const SIFT_SMETA_META_MAGIC: u32 = 0x5343_4D36;
pub const SIFT_SCOPE_META_VER: u16 = 2;
pub const SIFT_SCOPE_META_VER_V3: u16 = 3;
pub const SIFT_SMETA_CLUSTERED_11: u32 = 1u32 << 3;
pub use crate::f2::consts::{SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED, SIFT_SMETA_TOPK_WIDE};
pub const SIFT_SMETA_CLUSTERED_PP: u32 = 1u32 << 7;
pub use crate::f2::consts::SIFT_SMETA_MULTI_TOPK;
pub const SIFT_SMETA_VAR_TOPK: u32 = 1u32 << 9;
pub const SIFT_SMETA_TOPK_DELTA: u32 = 1u32 << 10;
pub use crate::f2::consts::{
    SIFT_SMETA_DSETS, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_L0_OFF64,
    SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_L1_OFF64, SIFT_SMETA_LIST_MEAS, SIFT_SMETA_MAP_MEAS,
    SIFT_SMETA_NATIVE_V3, SIFT_SMETA_OFF64,
};
pub const SIFT_SMETA_PART_ALIGNED: u32 = 1u32 << 23;
pub const SIFT_L1_HAS_IMPURE: u32 = 1u32 << 1;
pub const SIFT_L1_ALL_PURE: u32 = 1u32 << 2;
pub const SIFT_L1_FULL_SHAPE: u32 = 1u32 << 8;
pub use crate::f2::consts::{SIFT_L2_HAS_NULL_TIME, SIFT_L2_NULL_TIME_KNOWN};
pub const SIFT_SCOPE_INLINE_SCAN: u32 = u32::MAX - 1;
pub const SIFT_SCOPE_MIN_SLICE_ROWS: u32 = 32;
pub const SIFT_SCOPE_DELTA_GRAN_MAX: u32 = 1024;
pub const SIFT_SCOPE_DELTA_GRAN_PCT: u64 = 5;
pub const SIFT_SCOPE_DELTA_NODE_MAX: u64 = 512;
pub use crate::f2::consts::{SIFT_SCOPE_DELTA_ROOT_MAX, SIFT_SMETA_OPEN_LAZY_TOPK};
pub const SIFT_SCOPE_RING_NONNULL_PCT: u64 = 50;
pub use crate::f2::consts::SIFT_SCOPE_SECTIONS_CAP;
pub const SIFT_SCOPE_PURE_GRANULE: u32 = u32::MAX;
pub use crate::f2::consts::SIFT_SCOPE_L1_CAP;
pub const SIFT_SCOPE_PATCH_MEMBERS: u32 = 64;
pub const SIFT_SCOPE_UNASSIGNED_KEY: i64 = i64::MIN;
pub use crate::f2::consts::SIFT_SCOPE_NO_MONTH;

pub use crate::f2::consts::{SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_TOPK_RINGS_CAP};

pub use crate::f2::consts::SIFT_TSTRIDE_ROWS;

pub use crate::f2::consts::{SIFT_MPOST_MAGIC, SIFT_MPOST_VER};
pub const SIFT_MPOST_V2_MAGIC: u32 = 0x534D_5032;
pub const SIFT_MPOST_V2_VER: u16 = 2;
pub const SIFT_MPOST_BLOCK: u32 = 256;
pub const SIFT_MPOST_HDR_RDEP: u16 = 1u16 << 0;
pub const SIFT_MPOST_PART_COARSE: u16 = 1u16 << 0;
pub const SIFT_MPOST_PART_BITMAP: u16 = 1u16 << 1;

pub use crate::f2::consts::SIFT_L1_HAS_BLOOM;
pub const SIFT_L1_HAS_MONTHS: u32 = 1u32 << 3;
pub use crate::f2::consts::SIFT_L1_REL_OFF;
pub const SIFT_L1_CELL_REL: u32 = 1u32 << 6;
pub const SIFT_L1_MONTHS_FROM_DAYS: u32 = 1u32 << 7;
pub use crate::f2::consts::{
    SIFT_L2_CELL_REL, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_MONTHS, SIFT_L2_HAS_TOPK,
    SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_L2_TOPK_PARTIAL, SIFT_SEC_FOOTER_OFF64,
};

pub const SIFT_MMAP_BITSET: u16 = 1u16 << 0;
pub const SIFT_MMAP_LIST16: u16 = 1u16 << 1;
pub const SIFT_MMAP_LIST32: u16 = 1u16 << 2;

pub const SIFT_RING_KIND_TIMESTAMP: u8 = 1;

pub use crate::f2::consts::SIFT_RING_KIND_ORDINAL;

pub const SIFT_HOMES_OTHER: u32 = 1;
pub const SIFT_HOMES_LACK: u32 = 2;
pub use crate::f2::consts::{
    SIFT_ENT_ROUTE_EXACT, SIFT_ENT_ROUTE_FENCE, SIFT_ENT_ROUTE_HAS_PARTS, SIFT_ENT_ROUTE_MAGIC,
    SIFT_ENT_ROUTE_MULT, SIFT_ENT_ROUTE_MULTI, SIFT_ENT_ROUTE_PARTS_MAGIC, SIFT_ENT_ROUTE_VER,
};

pub const SIFT_PAIR_CKPT_V2_MAGIC: u32 = 0x5043_4B32;
pub const SIFT_PAIR_CKPT_V2_VER: u16 = 2;
pub const SIFT_PAIR_CKPT_V2_BLOCK: u32 = 256;
pub const SIFT_PCK2_EXACT: u16 = 1u16 << 0;
pub const SIFT_PCK2_MULT: u16 = 1u16 << 1;
pub use crate::f2::consts::{SIFT_PCK2_BLK_HAS_MULT, SIFT_PCK2_BLK_SINGLETON};

pub const SIFT_ENT_MONTH_MAGIC: u32 = 0x454D_4E32;
pub const EM_FENCE: u32 = 256;
pub const EM_MAX_RUNS: usize = 496;
pub const EM_PARTS_MAX: usize = 8;
pub use crate::f2::cube::common::EM_HLL_M;

pub const SIFT_SCOPE_POOL_BLK: u32 = 8 * 1024;
pub use crate::f2::consts::SIFT_SCOPE_SPILL_SLOTS;

pub const SIFT_PAR_SHARD_MAGIC: u32 = 0x5350_4D31;
pub const SIFT_PAR_SHARD_L1_OFF64: u32 = 1u32 << 0;
pub const SIFT_PAR_SHARD_OFF64: u32 = 1u32 << 1;
pub use crate::f2::consts::{
    SIFT_L2_SINGLE_L1, SIFT_SMETA_DICT64, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_L2_ONLY,
    SIFT_SMETA_LIST_CUBE,
};
pub const SIFT_SCOPE_PAR_MERGE_MAX_ITEMS: usize = 256;

pub use crate::f2::consts::{SIFT_SCOPE_PAR_MERGE_MAX_SRC, SIFT_SMETA_CODED_MEM};

pub use crate::f2::consts::{
    SEC_SCOPE_DICT, SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_HDR, SEC_SCOPE_KEYDIR, SEC_SCOPE_L0_SLICE,
    SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_MONTHMAP, SEC_SCOPE_TOPK,
};
pub const SEC_SCOPE_MAP_MEAS: u16 = 0x040A;
pub use crate::f2::consts::{
    SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_ENTITY_MONTH, SEC_SCOPE_EXCL, SEC_SCOPE_L2_YEAR,
    SEC_SCOPE_MEMBER_KEYS,
};
pub const SEC_SCOPE_DIMS_META: u16 = 0x0410;
pub const SEC_SCOPE_BASE_BINS: u16 = 0x0411;
pub const SEC_SCOPE_LIST_MEAS: u16 = 0x0412;
pub use crate::f2::consts::{
    SEC_SCOPE_ABSORBED, SEC_SCOPE_DSET_STREAMS, SEC_SCOPE_LAZY_GROUPS, SEC_SCOPE_MEMBER_POSTINGS,
    SEC_SCOPE_OPT_DIR, SEC_SCOPE_PAIR_CKPT_V2, SEC_SCOPE_PART_CONTRIB, SEC_SCOPE_PART_OWNER,
};
pub const SEC_SCOPE_LIST_CUBE: u16 = 0x0425;

pub use crate::f2::consts::{
    SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP, SIFT_OPT_STREAM_RESTART,
    SIFT_OPT_STREAM_VER,
};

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
pub use crate::f2::consts::{SEC_SCOPE_KEY_PART_ROUTE, SEC_SCOPE_PART_CUBES, SEC_SCOPE_PART_DIR};

pub use crate::f2::consts::SIFT_SCOPE_KEY_BLOCK;
pub const SIFT_SEC_LZ4: u32 = 1 << 0;

pub use crate::f2::consts::SIFT_SEC_TOPK_BLOCKS;
pub const SIFT_SEC_TOPK_BLOCKS64: u32 = 1 << 2;

pub use crate::f2::consts::SIFT_SCOPE_TOPK_LZ4_MIN_PCT;

pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;

pub use crate::f2::consts::SIFT_SCOPE_L1_MIN;
pub const SIFT_SCOPE_BUILD_MEM_DEF: usize = 64 * 1024 * 1024;
pub use crate::f2::cube::common::SIFT_SCOPE_POOL_INLINE;

pub use crate::f2::consts::SIFT_MEM_POOL_MAX_INLINE;
pub use crate::f2::cube::common::SIFT_EMIT_STREAM_POOL_CAP;
pub const SIFT_EMIT_STREAM_NPOOLS: usize = 15;
pub const SIFT_SMETA_TWO_HOP: u32 = 1 << 2;
pub use crate::f2::consts::SIFT_SMETA_CLUSTERED;
pub use crate::f2::cube::common::SIFT_L1_ROWBUF_FOLD_SMALL;
pub use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
pub const SIFT_L1_ROWBUF_KEEP: usize = 64 * 1024;

mod direct_calls;
mod direct_fields;
pub(crate) mod direct_orch;
pub(crate) mod externs;
mod layout;
pub mod pg;
mod phase_visit;
mod preagg_calls;
mod probe_trampolines;
mod types;
mod types_io;
mod types_meta;
mod types_refresh;

pub use crate::cube::abi::externs::build::*;
pub use crate::cube::abi::externs::core::*;
pub use crate::cube::abi::externs::cube::*;
pub use crate::cube::abi::externs::cube_bld::*;
pub use crate::cube::abi::externs::merge::*;
pub use crate::cube::abi::externs::refresh::*;
pub(crate) use crate::cube::abi::pg::*;
pub use crate::cube::abi::types::*;
pub(crate) use direct_calls::*;
pub(crate) use direct_fields::*;
pub(crate) use direct_orch::*;
pub(crate) use phase_visit::*;
pub(crate) use preagg_calls::*;
pub(crate) use probe_trampolines::*;
pub use types_io::*;
pub use types_meta::*;
pub use types_refresh::*;
