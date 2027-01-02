use crate::plan::bridge::support::sift_pg_path_disabled_nodes;
pub use crate::plan::consts::{AGG_REFUSE_WHERE_WORD as AGG_REFUSE_WHERE, F_JSONB_TYPEOF};
pub use crate::plan::consts::{
    CMD_SELECT, CMD_UTILITY, F_DATE_PART_TEXT_DATE, F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ,
    F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ,
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT, F_EXTRACT_TEXT_DATE, F_EXTRACT_TEXT_TIMESTAMP, F_EXTRACT_TEXT_TIMESTAMPTZ,
    F_JSONB_ARRAY_LENGTH, F_JSONB_EXISTS, F_JSONB_OBJECT_FIELD, F_JSONB_OBJECT_FIELD_TEXT, F_TIMESTAMP_DATE,
    RELOPT_JOINREL, RTE_RELATION_WORD as RTE_RELATION, RTE_SUBQUERY_WORD as RTE_SUBQUERY,
};
pub const PG_CK_NUMBER: u8 = 0;
pub const PG_CK_PLAIN: u8 = 1;
pub const PG_CK_LOCAL: u8 = 2;
pub const PG_CK_UTC: u8 = 3;
pub use crate::plan::qual::normalize::CELL_ALL as ALL_CELLS;
pub use sift_abi::agg::{
    CELL_DAY as SIFT_AGG_CELL_DAY, CELL_MONTH as SIFT_AGG_CELL_MONTH, CELL_YEAR as SIFT_AGG_CELL_YEAR,
};
pub const F_TIMEZONE_TEXT_TIMESTAMPTZ: u32 = 1159;
pub use crate::abi::consts::F_TIMESTAMPTZ_DATE;
/* ---- 1. PG path disabled comparators ---- */
pub extern "C" fn sift_pg_path_more_disabled(
    a: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Path>>,
    b: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Path>>,
) -> bool {
    use sift_pg_base::pg::borrow::PgRefOpt;
    unsafe { sift_pg_path_disabled_nodes(a.as_ptr().cast()) > sift_pg_path_disabled_nodes(b.as_ptr().cast()) }
}
pub extern "C" fn sift_pg_path_less_disabled(
    a: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Path>>,
    b: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Path>>,
) -> bool {
    use sift_pg_base::pg::borrow::PgRefOpt;
    unsafe { sift_pg_path_disabled_nodes(a.as_ptr().cast()) < sift_pg_path_disabled_nodes(b.as_ptr().cast()) }
}
pub use crate::plan::ir::extract_grain::*;
