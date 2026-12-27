//! `ScopeSpec`, slot encoding (`SCOPE_COL_*`), dimension/list-cube/bin-band/period
//! descriptors (`src/agg/scope/ffi.h`).

use sift_plan_ir::{IndexId, RelId};

pub const SCOPE_COL_KEY: i32 = -1;
pub const SCOPE_COL_MONTH: i32 = -2;
pub const SCOPE_COL_KEYS: i32 = -3;
pub const SCOPE_TOPK_MAX: i32 = 1000;
pub(crate) const SCOPE_MAX_BIN_BANDS: usize = 6;

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
#[allow(dead_code)]
pub(crate) enum ScopeDimFilterOp {
    EqInt,
    EqStr,
    KeyExists,
    ArrFlagHas,
    JoinKeys,
    IsNull,
    IsNotNull,
    InSet,
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) struct ScopeDimFilter {
    pub dim: u8,
    pub op: ScopeDimFilterOp,
    pub negated: bool,
    pub ival: i64,
    pub sval: Option<String>,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
#[allow(dead_code)]
pub(crate) enum ScopeLcFilterOp {
    Eq,
    Ne,
    IsNull,
    IsNotNull,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub(crate) struct ScopeListCubeFilter {
    pub str_idx: u8,
    pub op: ScopeLcFilterOp,
    pub is_where: bool,
    pub val: Option<String>,
}

/// Single bin-band bucket over `bin_n[5]` + `nnull` (6-bit mask).
#[derive(Clone, Eq, PartialEq, Debug)]
pub(crate) struct ScopeBinBand {
    /// Bits 0..4 = `bin_n[0..4]`, bit 5 = `nnull`.
    pub mask: u8,
    pub label: String,
}

/// Deferred unique lookup over retained scope keys.
#[derive(Clone, Eq, PartialEq, Debug)]
pub(crate) struct ScopeLookupSpec {
    pub dim_rel: RelId,
    pub dim_pk_att: i16,
    pub fact_fk_att: i16,
    pub is_left: bool,
}

/// Period slice for multi-period cube scans.
#[derive(Clone, Eq, PartialEq, Debug)]
pub(crate) struct ScopePeriodSlice {
    pub lo: i64,
    pub hi: i64,
    pub label: String,
}

/// Granule router binding attached to a `ScopeScan` or star-join plan.
#[derive(Clone, PartialEq, Debug)]
pub struct ScopeRouteBinding {
    pub index_id: IndexId,
    pub summary_oid: u32,
    pub scope_ord: u32,
    pub bound_keys: Vec<i64>,
    pub est_route_share: f64,
}

/// Compiled scope execution specification (`ScopeSpec`).
#[derive(Clone, Default, PartialEq, Debug)]
pub(crate) struct ScopeSpec {
    pub fact_rel: RelId,
    pub index_id: IndexId,
    pub summary_oid: u32,
    pub summary_gen: u64,
    pub ord: u32,
    pub by_key: bool,
    pub key_given: bool,
    pub key_array: bool,
    pub bound_keys: Vec<i64>,
    pub once: bool,
    pub by_member: bool,
    pub member_rollup: bool,
    pub by_month: bool,
    pub ranged: bool,
    pub time_lo: Option<i64>,
    pub time_hi: Option<i64>,
    pub excl_col: Option<i32>,
    pub scan: bool,
    pub topk: bool,
    pub ring_col: Option<i32>,
    pub limit: i32,
    pub offset: i32,
    pub use_rollup: Option<u8>,
    pub group_dims: Vec<u8>,
    pub dim_filters: Vec<ScopeDimFilter>,
    pub bin_bands: Vec<ScopeBinBand>,
    pub bin_band_meas: Option<usize>,
    pub list_cube_idx: Option<u8>,
    pub lc_group_strs: Vec<u8>,
    pub lc_filters: Vec<ScopeListCubeFilter>,
    pub map_each: bool,
    pub map_slots: Vec<u8>,
    pub periods: Vec<ScopePeriodSlice>,
    pub lookups: Vec<ScopeLookupSpec>,
    pub has_member_cover: bool,
    pub has_member_rel: bool,
    pub has_member_subset: bool,
    pub has_cover_probe: bool,
    pub cover_key: Option<i64>,
}
