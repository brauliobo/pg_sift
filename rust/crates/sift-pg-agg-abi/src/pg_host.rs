pub use sift_pg_agg_exec::shared::pg_host::CTgvIo;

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
