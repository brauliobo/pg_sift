pub use sift_pg_agg_exec::shared::pg_host::CTgvIo;

pub const ORD_BSORT_CTX_NEW: u32 = 1;

pub const ORD_PAR_RUN: u32 = 3;

pub const ORD_BSORT_TUPLE_INIT: u32 = 7;

pub const ORD_BSORT_TUPLE_FREE: u32 = 8;

pub use sift_pg_agg_exec::shared::pg_host::ORD_RANK_CXT_NEW;

pub const ORD_RANK_APPLY_CMP: u32 = 10;

pub const ORD_RANK_DETOAST: u32 = 11;

pub const ORD_RANK_TOAST_RAW_SIZE: u32 = 12;

pub const ORD_SLOT_NEW: u32 = 13;

pub const ORD_SLOT_DROP: u32 = 14;

pub const ORD_RANK_SLOT_GETATTR: u32 = 15;

pub const ORD_RANK_EXEC_CHILD: u32 = 16;

pub const ORD_RANK_RSTAT_SKIP: u32 = 18;

pub const ORD_RANK_BEGIN_PG: u32 = 19;

pub const ORD_RANK_SET_RS: u32 = 20;

pub const ORD_RANK_GET_INFO: u32 = 21;

pub const ORD_RANK_END_PG: u32 = 22;

pub const ORD_RANK_RESCAN_PG: u32 = 23;

pub const ORD_RANK_EXPLAIN_KEYS: u32 = 24;

pub const VX_ROW_NUM_ARITH: u32 = 1;

pub const VX_ROW_CAST_NUM: u32 = 2;

pub const VX_ROW_NUM_CMP: u32 = 3;

pub const VX_ROW_NUM_IN: u32 = 4;

pub const VX_ROW_VARSTR_CMP: u32 = 5;

pub const VX_ROW_LIKE_FB: u32 = 6;

pub const VX_ROW_REGEX: u32 = 7;

pub const VX_ROW_JSONB_TEXT: u32 = 8;

pub const VX_ROW_STR_UNARY: u32 = 9;

pub const VX_OP_INSPECT: u32 = 1;

pub const VX_OP_INPUT_INIT: u32 = 2;

pub const VX_OP_VAR_INFO: u32 = 3;

pub const VX_OP_INPUT_HOLDS: u32 = 4;

pub const VX_OP_DATUM_COPY_VARLENA: u32 = 5;

pub const VX_OP_NUMERIC_CONST: u32 = 6;

pub use sift_pg_agg_exec::shared::pg_host::VX_OP_TEXT_PARTS;

pub const VX_OP_PARAM_EVAL: u32 = 8;

pub const VX_OP_ZONE_RESOLVE: u32 = 9;

pub const VX_OP_DATE_COERCED: u32 = 10;

pub const VX_OP_UNWRAP_CONST: u32 = 11;

pub use sift_pg_agg_exec::shared::pg_host::VX_OP_LIST_NTH;

pub const VX_OP_CASE_WHEN_NTH: u32 = 13;

pub const VX_OP_ARRAY_UNPACK: u32 = 14;

pub const VX_OP_QUAL_PREPASS: u32 = 15;

pub const VX_OP_TEXT_CONST: u32 = 16;

pub use sift_pg_agg_exec::shared::pg_host::VX_OP_COLL_INFO;

pub const VX_OP_EXT_PAT_TEXT: u32 = 18;

pub const VX_OP_EXT_NODE_INFO: u32 = 19;

pub use sift_pg_agg_exec::shared::pg_host::VX_OP_LIST_LEN;

pub const VX_OP_IN_SET_ADD_NUM: u32 = 21;

pub const VX_OP_VEXPR_FILTER: u32 = 22;

pub const VX_OP_GROUP_ORDER_INIT: u32 = 23;

pub const VX_OP_GROUP_ORDER_STEP: u32 = 24;

pub const VX_OP_GROUP_ORDER_NEXT_SLOT: u32 = 25;

pub const VX_OP_GROUP_ORDER_END: u32 = 26;

pub const VX_OP_GROUP_ORDER_SPREAD: u32 = 27;

pub const VX_OP_GROUP_ORDER_SWEEP: u32 = 28;

pub use sift_pg_agg_exec::shared::pg_host::VX_OP_EXPLAIN_META;

pub const VX_OP_IN_SET_NUM_COPY: u32 = 30;

pub const GPU_OP_FUSE_CURSOR_BITS: u32 = 29;
