//! Shared C-ABI constants for `f2_source`.

#[allow(unused_imports)]
use core::ffi::{c_char, c_int};

pub const AGG_COL_SIZE: usize = 760;
pub const AGG_DCAP_BLOCK: u8 = 1 << 7;
pub const AGG_SCAN_SIZE: usize = 6208;
pub const BTEQUAL: u16 = 3;
pub const BTGREATER: u16 = 5;
pub const BTGREATEREQUAL: u16 = 4;
pub const BTLESS: u16 = 1;
pub const BTLESSEQUAL: u16 = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::DATERANGEOID;
pub const ERRCODE_INVALID_PARAMETER_VALUE: i32 = 0x0202_0082;
pub const ERRCODE_UNDEFINED_COLUMN: i32 = 0x0407_0382;
pub const FIRST_LOW_INVALID_HEAP_ATTNO: i32 = -7;
pub const F_LOWER_ANYRANGE: u32 = 3848;
pub const F_RANGE_CONTAINED_BY: u32 = 3861;
pub const F_RANGE_CONTAINS: u32 = 3859;
pub const F_RANGE_CONTAINS_ELEM: u32 = 3858;
pub const F_RANGE_OVERLAPS: u32 = 3857;
pub const F_UPPER_ANYRANGE: u32 = 3849;
pub const INT8LESS_OP: u32 = 412;
pub const OFF_AC_CLS: usize = 24;
pub const OFF_AC_DICT_CAPS: usize = 617;
pub const OFF_AC_JSON: usize = 12;
pub const OFF_AC_LEAF: usize = 0;
pub const OFF_AC_VEC: usize = 32;
pub const OFF_AS_BS: usize = 384;
pub const OFF_AS_COLS: usize = 256;
pub const OFF_AS_EMIT: usize = 24;
pub const OFF_AS_GATE: usize = 5352;
pub const OFF_AS_GRANS: usize = 5960;
pub const OFF_AS_GROUP: usize = 8;
pub const OFF_AS_HOST: usize = 328;
pub const OFF_AS_IS_TABLE: usize = 320;
pub const OFF_AS_MEMBERS: usize = 232;
pub const OFF_AS_NCOLS: usize = 248;
pub const OFF_AS_PIPE: usize = 5264;
pub const OFF_AS_ROUTER: usize = 5368;
pub const OFF_AS_ROWS: usize = 16;
pub const OFF_AS_ROWS_REL: usize = 136;
pub const OFF_AS_ROWS_SNAP: usize = 144;
pub const OFF_AS_SCOPE_MEMBER: usize = 264;
pub const OFF_AS_SPEC: usize = 0;
pub const OFF_AS_STATS: usize = 48;
pub const OFF_AS_STORE_SCAN: usize = 5392;
pub const OFF_AS_UNSAT: usize = 5400;
pub const OFF_BS_ALL_ACT: usize = 4372;
pub const OFF_BS_MASK: usize = 0;
pub const OFF_BS_NACT: usize = 4370;
pub const OFF_BS_NRAW: usize = 4368;
pub const OFF_COLREL_SCHEMA: usize = 8;
pub const OFF_CTX_F: usize = 24;
pub const OFF_CTX_INDEX: usize = 8;
pub const OFF_CTX_SCHEMA: usize = 32;
pub const OFF_CTX_SNAP: usize = 56;
pub const OFF_CTX_VET: usize = 72;
pub const OFF_C_CACHED: usize = 316;
pub const OFF_C_D: usize = 280;
pub const OFF_C_E: usize = 272;
pub const OFF_C_LOADED: usize = 472;
pub const OFF_C_NGRAN: usize = 468;
pub const OFF_C_NROWS: usize = 496;
pub const OFF_C_OS: usize = 0;
pub const OFF_C_PCX_PP: usize = 56;
pub const OFF_C_PIN: usize = 8;
pub const OFF_C_POS: usize = 504;
pub const OFF_C_PX: usize = 288;
pub const OFF_C_ROWS: usize = 488;
pub const OFF_C_SLAB_CURSOR: usize = 552;
pub const OFF_C_SLAB_FWD: usize = 560;
pub const OFF_C_SLAB_NROWS: usize = 536;
pub const OFF_C_SLAB_POS: usize = 544;
pub const OFF_C_SLAB_SLOT_VALID: usize = 562;
pub const OFF_C_SLAB_SORT: usize = 512;
pub const OFF_C_SPANS: usize = 320;
pub const OFF_C_SPAN_ENDS: usize = 456;
pub const OFF_C_WIN: usize = 476;
pub const OFF_EM_OUT: usize = 144;
pub const OFF_GRANS_AIO_BATCHES: usize = 168;
pub const OFF_GRANS_AIO_BLOCKS: usize = 176;
pub const OFF_GRANS_PRUNED_ZONE: usize = 8;
pub const OFF_ORDROW_RET: usize = 48;
pub const OFF_OS_ALL_LEAVES: usize = 232;
pub const OFF_OS_BYREF_LEAVES: usize = 376;
pub const OFF_OS_CUR: usize = 880;
pub const OFF_OS_DESC: usize = 83;
pub const OFF_OS_ENDED: usize = 669;
pub const OFF_OS_FWD: usize = 668;
pub const OFF_OS_HEAP: usize = 896;
pub const OFF_OS_ITUP_OK: usize = 912;
pub const OFF_OS_LAST: usize = 908;
pub const OFF_OS_MAT_CX: usize = 688;
pub const OFF_OS_MAT_VALID: usize = 708;
pub const OFF_OS_NALL_LEAVES: usize = 372;
pub const OFF_OS_NBYREF_LEAVES: usize = 504;
pub const OFF_OS_NCUR: usize = 888;
pub const OFF_OS_NHEAP: usize = 904;
pub const OFF_OS_NKEY: usize = 64;
pub const OFF_OS_NULLS_FIRST: usize = 80;
pub const OFF_OS_PART: usize = 664;
pub const OFF_OS_PCX: usize = 672;
pub const OFF_OS_PHI: usize = 660;
pub const OFF_OS_PLAN: usize = 24;
pub const OFF_OS_PLO: usize = 656;
pub const OFF_OS_REL: usize = 8;
pub const OFF_OS_RET_SLOT: usize = 508;
pub const OFF_OS_ROWCX: usize = 680;
pub const OFF_OS_S: usize = 0;
pub const OFF_OS_SCHEMA: usize = 40;
pub const OFF_OS_STRIDE: usize = 640;
pub const OFF_OS_WINDOW_ROWS: usize = 648;
pub const OFF_PART_CD: usize = 112;
pub const OFF_PART_CX: usize = 0;
pub const OFF_PART_D: usize = 16;
pub const OFF_PART_NGRANULES: usize = 120;
pub const OFF_PART_PIN: usize = 24;
pub const OFF_PLAN_PARTLISTS: usize = 96;
pub const OFF_PP_CD_MAP: usize = 24;
pub const OFF_PP_EXC: usize = 32;
pub const OFF_PP_NEXC: usize = 40;
pub const OFF_PP_NPATCH: usize = 56;
pub const OFF_PP_PATCH: usize = 48;
pub const OFF_SCAN_OPAQUE: usize = 56;
pub const OFF_SCAN_SNAP: usize = 16;
pub const OFF_SPEC_CPU_ROWS: usize = 0;
pub const OFF_SPEC_TID_RANGE: usize = 26496;
pub const OFF_STATS_BATCHES: usize = 0;
pub const OFF_S_BOUND: usize = 48;
pub const OFF_S_BOUND_SINK_LEAF: usize = 56;
pub const OFF_S_BRIDGE: usize = 3952;
pub const OFF_S_CANDS: usize = 88;
pub const OFF_S_CX: usize = 128;
pub const OFF_S_GET: usize = 2368;
pub const OFF_S_GRANS: usize = 5512;
pub const OFF_S_GRAN_ARG: usize = 64;
pub const OFF_S_GRAN_SINK: usize = 72;
pub const OFF_S_ITUPDESC: usize = 2048;
pub const OFF_S_NPRED: usize = 168;
pub const OFF_S_NRET: usize = 2076;
pub const OFF_S_NROWCMP: usize = 5408;
pub const OFF_S_NSINK_LEAVES: usize = 112;
pub const OFF_S_NSKIP_GENS: usize = 4064;
pub const OFF_S_N_EXT_PREDS: usize = 4032;
pub const OFF_S_ORD: usize = 5424;
pub const OFF_S_ORD_OFF: usize = 5432;
pub const OFF_S_PART: usize = 80;
pub const OFF_S_PART_DICT_SINK: usize = 32;
pub const OFF_S_PART_SINK: usize = 24;
pub const OFF_S_PINNED_PLAN: usize = 4080;
pub const OFF_S_PINWIN: usize = 5528;
pub const OFF_S_PREDS: usize = 152;
pub const OFF_S_PREPARED: usize = 2041;
pub const OFF_S_RECHECK_ALL: usize = 2043;
pub const OFF_S_RESCAN: usize = 5440;
pub const OFF_S_RESCANS: usize = 5436;
pub const OFF_S_RET_ATT: usize = 2080;
pub const OFF_S_RET_LEAF: usize = 2208;
pub const OFF_S_ROUTER: usize = 4008;
pub const OFF_S_ROWCMP: usize = 4096;
pub const OFF_S_ROW_MASK: usize = 4072;
pub const OFF_S_SINK: usize = 8;
pub const OFF_S_SINK_ARG: usize = 16;
pub const OFF_S_SINK_DICT: usize = 120;
pub const OFF_S_SINK_LEAVES: usize = 104;
pub const OFF_S_SINK_MAYBE: usize = 116;
pub const OFF_S_SORT: usize = 2352;
pub const OFF_S_SURVEY: usize = 4038;
pub const OFF_S_TID_RANGE: usize = 3984;
pub const OFF_S_ZONE_SINK: usize = 40;
pub const ORD_CURSOR_SIZE: usize = 608;
pub const RELKIND_INDEX: c_char = b'i' as c_char;
pub const RELKIND_MATVIEW: c_char = b'm' as c_char;
pub const RELKIND_RELATION: c_char = b'r' as c_char;
pub const ROW_BOUND_SIZE: usize = 328;
pub const SAGG_J_RANGE_SMALL: i32 = 5;
pub const SAGG_P_MAX: usize = 32;
pub const SCANKEY_SIZE: usize = 72;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
pub const SIFT_AGG_MAX_KEYS: i32 = 32;
pub const SIFT_AGG_MAX_SETS: i32 = 4;
pub(crate) use crate::f2::storage::abi::consts::SIFT_CCM_LAYER;
pub const SIFT_CCM_NONE: u8 = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CDCOL_GROUP_REPLACE;
pub(crate) use crate::f2::storage::abi::consts::SIFT_CHINT_NUM64;
pub const SIFT_COLW_R_CONTAINED: i32 = 17;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_COLW_R_CONTAINS;
pub const SIFT_COLW_R_ELEM: i32 = 24;
pub const SIFT_COLW_R_OVERLAPS: i32 = 18;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_COL_SHAPE_PREDS;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DYNP_I64_EQ;
pub(crate) use crate::f2::storage::abi::consts::SIFT_DERIVED_HAS_WHERE_EXC;
pub const SIFT_DYNP_I64_RANGE: i32 = 0;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DYNP_STR_EQ;
pub const SIFT_FORMAT2_MAJOR: i32 = 2;
pub const SIFT_GVIS_HEAP: u32 = 0;
pub const SIFT_GVIS_SETTLED: i32 = 1;
pub(crate) use crate::f2::storage::abi::consts::SIFT_KEY_PLAN_EMPTY;
pub(crate) use crate::f2::storage::abi::consts::SIFT_KEY_PLAN_FULL;
pub const SIFT_KOP_GE: i32 = 5;
pub const SIFT_KOP_GT: i32 = 4;
pub const SIFT_KOP_LE: i32 = 3;
pub const SIFT_KOP_LT: i32 = 2;
pub const SIFT_MUNIT_MONTH: i32 = 0;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PART_ID_ANY;
pub const SIFT_PART_READ_PAGE_SZ: usize = 8240;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PDIM_DATE_DAY;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PF_WINDOW_GRANULES;
pub const SIFT_PREAGG_GRANULE: i32 = 1;
pub const SIFT_PREAGG_PART: i32 = 0;
pub const SIFT_PREAGG_UNIT_SINGLE_GRAN: i32 = 3;
pub const SIFT_PREAGG_UNIT_WHOLE_PART: i32 = 1;
pub const SIFT_PROJLINK_HAS_WHERE_EXC: u32 = 2;
pub const SIFT_ROW_BOUNDS_MAX: usize = 4;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_VET_NONE;
pub const SIFT_VET_UNSETTLED: i32 = 2;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_VET_VM;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_VIS_PART_SETTLED_DV;
pub(crate) use crate::f2::storage::abi::consts::SK_ISNULL;
pub const SK_ROW_END: i32 = 0x0010;
pub const SK_ROW_HEADER: i32 = 0x0004;
#[allow(unused_imports)]
pub use crate::f2::consts::SK_SEARCHARRAY;
pub const SK_SEARCHNOTNULL: i32 = 0x0080;
pub(crate) use crate::f2::storage::abi::consts::SK_SEARCHNULL;
pub const SPO_IN: i32 = 6;
#[allow(unused_imports)]
pub use crate::f2::consts::STWO_KEY_CONST;
pub const STWO_KEY_DERIVE: u8 = 8;
pub const STWO_KEY_DIM: u8 = 6;
pub const STWO_KEY_ELEM: u8 = 1;
pub const STWO_KEY_JEXPR: u8 = 7;
pub const STWO_KEY_NONE: u8 = 0;
#[allow(unused_imports)]
pub use crate::f2::consts::STWO_KEY_RDIM_PAY;
#[allow(unused_imports)]
pub use crate::f2::consts::STWO_KEY_SPINE;
pub const TEXT_EQ_OP: u32 = 98;
pub const TSRANGEOID: u32 = 3908;
pub const TSTZRANGEOID: u32 = 3910;
pub const AGG_DCAP_COUNT: u8 = 1 << 3;
pub const AGG_DCAP_DIST: u8 = 1 << 1;
pub const AGG_DCAP_FILTER: u8 = 1 << 2;
pub const AGG_DCAP_GROUP: u8 = 1 << 0;
pub const ASRC_COND_STREAM: u32 = 6;
pub const ASRC_DIM: u32 = 2;
pub const ASRC_DIM_DIST: u32 = 5;
pub const ASRC_DIST: u32 = 3;
pub const ASRC_HLL: u32 = 4;
pub const ASRC_MEAS: u32 = 1;
pub const ASRC_RESIDUAL: u32 = 7;
pub const BT_EQUAL_STRATEGY: c_int = 3;
#[allow(unused_imports)]
pub use crate::abi::consts::C_COLLATION_OID;
pub const DIST_SRC_DIM: u8 = 1;
pub const DIST_SRC_LIST: u8 = 3;
pub const DIST_SRC_NONE: u8 = 0;
pub const DIST_SRC_ZONE_CONST: u8 = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::F_JSONB_ARRAY_LENGTH;
#[allow(unused_imports)]
pub use crate::abi::consts::F_LOWER_TEXT;
#[allow(unused_imports)]
pub use crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT;
#[allow(unused_imports)]
pub use crate::f2::consts::FIRST_LOW_INVALID_HEAP_ATTNUM;
pub const HEAP_TABLE_AM_OID: u32 = 2;
pub const INT4_LESS_OP: u32 = 97;
pub const MAP_BIN_COUNT: c_int = 16;
pub const MAP_DIST_ONLY: c_int = -100;
pub const MAP_ROWS_COUNT: c_int = -101;
pub const MAP_ROWS_ONLY: c_int = -1;
pub const MJ_SRC_ATTR: u8 = 0;
pub const MJ_SRC_ELEM0: u8 = 3;
pub const MJ_SRC_KDIM: u8 = 2;
pub const MJ_SRC_LDIM: u8 = 1;
pub const NOT_EXPR: i32 = 2;
pub const PQ_AND: u32 = 1;
pub const PQ_PRED: u32 = 0;
pub const PREAGG_QUAL_MAX_LEAVES: c_int = 32;
pub const SAGG_JX_RAISES: c_int = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_J_SEMI_EQUI;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_SRC_DIM;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_SRC_ELEM;
#[allow(unused_imports)]
pub use crate::f2::consts::SAGG_JX_VALUE;
pub const SAGG_STAGE_UNCAST_WHERE: u8 = 0;
pub const SAGG_STAGE_WHERE: u8 = 1;
pub const SEC_ZONES: u32 = 0x0200;
pub const SIFT_AGG_CARD_PARTS: usize = 16;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_ELEM_VATT;
pub const SIFT_AGG_JOINED_DIM: c_int = 16;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JVIRT_SPAN;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JVIRT_VATT;
pub const SIFT_AGG_MAX_BOUNDS: usize = 8;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_MAX_COLS;
pub const SIFT_AGG_XELEM_COLS: usize = 16;
pub const SIFT_AM_PREAGG: u32 = 6;
pub const SIFT_ARR_END: i32 = 0;
pub const SIFT_CARD_HIST_BUCKETS: usize = 16;
pub const SIFT_CARD_MAX_PREDS: usize = 32;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
pub const SIFT_COL_ARRLEN_LANES: u8 = 3;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_COL_MAX_LANES;
pub const SIFT_COL_SYNOPSIS_MAX_COLS: u32 = 64;
pub const SIFT_CSTAT_HAS_HIST: u16 = 1 << 3;
pub const SIFT_CSTAT_HAS_MCV: u16 = 1 << 4;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CSTAT_HAS_NDV;
pub const SIFT_CSTAT_HIST_REST: u16 = 1 << 10;
pub const SIFT_CSYN_ALL_PARTS: u16 = 1 << 0;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DATEBIN_DAY;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DATEBIN_MONTH;
pub const SIFT_DATEBIN_QUARTER: i64 = -3;
pub const SIFT_DATEBIN_WEEK: i64 = -2;
pub const SIFT_DATEBIN_YEAR: i64 = -4;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_DERIVED_LEAF_BASE;
pub const SIFT_DERIVED_READY: u32 = 2;
pub const SIFT_DICT_KIND_STR: u32 = 0;
pub const SIFT_GVIS_PER_ROW: u32 = 2;
pub const SIFT_MEM_GEN_BLOCK: usize = 65536;
pub const SIFT_MEM_MAX_BLOCK: u64 = 262144;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PAG_NBINS;
pub const SIFT_PAR_PART_L0_SLAB: u32 = 1;
pub const SIFT_PDIM_DATE_MONTH: u8 = 13;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PDIM_DATE_YEAR;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PDIM_MONTH;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PDIM_TS_DAY;
pub const SIFT_PDIM_TS_MONTH: u8 = 6;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PDIST_EMPTY;
pub const SIFT_PDIST_I64_COUNTED: u8 = 10;
pub const SIFT_PDIST_I64_DELTA: u8 = 5;
pub const SIFT_PDIST_I64_DELTA_C: u8 = 9;
pub const SIFT_PDIST_I64_FIXED: u8 = 6;
pub const SIFT_PDIST_I64_LIST: u8 = 3;
pub const SIFT_PDIST_INLINE_I64: u8 = 7;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PDIST_MODE_MASK;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PDIST_OVERFLOW;
pub const SIFT_PDIST_U32_LIST: u8 = 2;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PMEAS_F8;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PMEAS_INT64;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PMEAS_NUM64;
pub const SIFT_PPRED_UNRESOLVED: u8 = 0;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_DEAD_MAX;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_MAX_DIST;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PREAGG_VQUAL_MAX_SPANS;
pub const SIFT_PSCOPE_NONE: u32 = 0;
pub const SIFT_PSYN_HAS_CUBE_STATS: u32 = 1 << 0;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_STAR_MAX_DIMS;
#[allow(unused_imports)]
pub use crate::abi::consts::SPK_STR;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PSYN_HAS_FAMILY_META;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_SERVE_DELTA_CUBE;
pub const SPO_EQ: u32 = 0;
#[allow(unused_imports)]
pub use crate::abi::consts::SSC_F64;
#[allow(unused_imports)]
pub use crate::abi::consts::SSC_STR;
#[allow(unused_imports)]
pub use crate::abi::consts::SVD_PG_EXPR;
