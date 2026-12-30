#[cfg(feature = "testing")]
use core::ffi::c_int;
pub use sift_f2_agg::map_preagg::contract_emit::{SPO_EQ, SPO_GE, SPO_LE, SPO_LT};
pub use sift_f2_compact::hybrid::SIFT_KEY_BYTES_MAX;
pub use sift_f2_compact::vac::orch::SIFT_MK_COMPACT_PART;
pub use sift_f2_compact::vac::orch::SIFT_MSTEP_MORE;
pub use sift_f2_compact::vac::orch::{
    SIFT_MK_SLAB_FLUSH, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE,
};
pub use sift_f2_wire::abi_consts::shared::*;
pub use sift_f2_wire::page::MAX_GENERIC_XLOG_PAGES;
pub use sift_pg_base::abi::consts::EXCLUSIVE_LOCK;
pub use sift_pg_base::abi::consts_shared::JOINED_DIMENSION;
pub use sift_pg_base::abi::consts_shared::MONTH_UNIT;
pub use sift_pg_col::host::types::SIFT_IOS_SELECTIVE;
pub use sift_pg_table::types::SIFT_F2_MAX_RANGES;
#[cfg(feature = "testing")]
pub const F2C_PV_SOA_UNPACK_BINS: c_int = 10;
#[cfg(feature = "testing")]
pub const F2C_PV_SOA_GET_MEAS_HEAD: c_int = 11;
#[cfg(feature = "testing")]
pub const F2C_PV_SOA_UNPACK_FACT: c_int = 14;
pub use self::{
    CARDINALITY_SAMPLE_CAPACITY as SIFT_CARD_SAMPLE_GRANULES, FORMAT_MAJOR as SIFT_FORMAT2_MAJOR,
    INDEX_RELKIND as RELKIND_INDEX, JOINED_DIMENSION as SIFT_AGG_JOINED_DIM,
    KEY_GREATER as SIFT_KEY_PRED_GT, KEY_GREATER_OR_EQUAL as SIFT_KEY_PRED_GE,
    KEY_LESS as SIFT_KEY_PRED_LT, MONTH_UNIT as SIFT_MUNIT_MONTH,
    SMALL_RANGE_JOIN as SAGG_J_RANGE_SMALL, TABLE_RELKIND as RELKIND_RELATION,
};
pub const WRONG_OBJECT_SQLSTATE: i32 = sift_pg_base::abi::consts::ERRCODE_WRONG_OBJECT_TYPE as i32;
pub const INDEX_RELKIND: i32 = sift_pg_base::abi::consts::RELKIND_INDEX as i32;
pub const TABLE_RELKIND: i32 = sift_pg_base::abi::consts::RELKIND_RELATION as i32;
pub const SMALL_RANGE_JOIN: i32 = sift_pg_base::abi::consts_shared::SAGG_J_RANGE_SMALL as i32;
pub const NO_DERIVED_TRIGGER: i32 = sift_pg_base::abi::consts_shared::SIFT_DTRIG_NONE as i32;
pub const KEY_GREATER_OR_EQUAL: u32 = sift_pg_base::abi::consts_shared::SIFT_KEY_PRED_GE as u32;
pub const KEY_GREATER: u32 = sift_pg_base::abi::consts_shared::SIFT_KEY_PRED_GT as u32;
pub const KEY_LESS: u32 = sift_pg_base::abi::consts_shared::SIFT_KEY_PRED_LT as u32;
pub const DERIVED_REFRESH_KIND: i32 = sift_pg_base::abi::consts::SIFT_MK_DERIVED_REFRESH as i32;
pub const MAINT_STEP_GONE: i32 = sift_pg_base::abi::consts::SIFT_MSTEP_GONE as i32;
