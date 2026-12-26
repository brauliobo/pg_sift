//! Shared C-ABI constants for `agg_core`.

#![cfg_attr(not(feature = "host-pg"), allow(dead_code))]

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::END_TIMESTAMP;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT;
pub(crate) const F_JSONB_TYPEOF: u32 = 3210;
pub(crate) const PVC_RECURSE_PLACEHOLDERS: i64 = 1 << 4;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_J_INNER_EQUI;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_J_LEFT_EQUI;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_J_SEMI_EQUI;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SAGG_SRC_ATTR;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SAGG_SRC_DIM;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SAGG_SRC_ELEM;
pub(crate) const SDB_OK: u32 = 0;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SEEK_SET;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_BQ_RELID;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_AGG_SCORE_ATTNO;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_CLAUSE_MAX_PREDS;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_KEY_COLS_MAX;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_VEC_ALIGN;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_VEC_PAD;
pub const SSC_INT: u32 = 0;
#[allow(unused_imports)]
pub use crate::abi::consts::SSC_STR;
#[allow(unused_imports)]
pub use crate::abi::consts::SSP_EXACT;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SVD_PG_EXPR;
pub(crate) const TAG_AGGREF: u64 = 12;
pub(crate) const TAG_PARAM: u64 = 3;
pub(crate) const TAG_PHV: u64 = 24;
pub(crate) const TAG_VAR: u64 = 1;
pub(crate) const TAG_WINDOWFUNC: u64 = 13;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::UUID_LEN;
