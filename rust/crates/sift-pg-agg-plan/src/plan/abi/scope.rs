use crate::plan::scope::dim_compose::dimension_groups::CScopeTopkDim;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, PgList};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggCol, CSiftAggSpec};
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::PgInterval;
use sift_pg_sys::pg;
pub use sift_scope_plan::abi_scope_abi_types::{
    CScopeDimFilter, CScopeKeyGroup, CScopeListCubeFilter, CSiftScopeLayoutDim, CSiftScopeLayoutListCube,
    CSiftScopeLayoutRollup, SCOPE_GSET_BAND_ROLLUP, SCOPE_GSET_GRAND_TOTAL, SCOPE_LAYOUT_FLAG_LEN, SCOPE_LAYOUT_FLAGS,
    SCOPE_LAYOUT_LC_STR, SCOPE_LAYOUT_LC_VAL, SCOPE_LAYOUT_LIST_CUBES, SCOPE_LAYOUT_MEAS, SCOPE_LOOKUP_MAX_KEYS_C,
    SCOPE_MAX_BIN_BANDS_C, SCOPE_MAX_LC_COLS_C, SCOPE_MAX_LC_FILTERS_C,
};
pub const SCOPE_LAYOUT_DIMS: usize = 8;
pub const SCOPE_LAYOUT_ROLLUPS: usize = 4;
pub use sift_f2_wire::meas_mask::SiftMeasMask as CSiftMeasMask;
/// C-ABI mirror of `SiftScopeLayout` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeLayout {
    pub summary_gen: u64,
    pub ring_cols: *mut sift_abi::PgBitmapset,
    pub topk: c_int,
    pub member_col: c_int,
    pub time_col: c_int,
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub nmeas: c_int,
    pub meas_col: [c_int; SCOPE_LAYOUT_MEAS],
    pub meas_path: [c_int; SCOPE_LAYOUT_MEAS],
    pub meas_key: [[c_char; 64]; SCOPE_LAYOUT_MEAS],
    pub entity_month_pages: u32,
    pub float_meas: CSiftMeasMask,
    pub bin_meas: CSiftMeasMask,
    pub complete_map_meas: CSiftMeasMask,
    pub bin_cut: [[f64; 2]; SCOPE_LAYOUT_MEAS],
    pub meas_scale: [u8; SCOPE_LAYOUT_MEAS],
    pub ndims: c_int,
    pub dims: [CSiftScopeLayoutDim; SCOPE_LAYOUT_DIMS],
    pub nrollups: c_int,
    pub rollups: [CSiftScopeLayoutRollup; SCOPE_LAYOUT_ROLLUPS],
    pub nlist_cubes: u8,
    pub list_cubes: [CSiftScopeLayoutListCube; SCOPE_LAYOUT_LIST_CUBES],
}
sift_pg_base::from_zeros!(CSiftScopeLayout);
/// C-ABI mirror of `SiftScopeLeg` (`src/col/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeLeg {
    pub rel: u32,
    pub member: i16,
    pub key: i16,
    pub btree: u32,
    pub pred: *mut PgList,
    pub via_rel: u32,
    pub via_join: i16,
    pub via_member: i16,
    pub via_btree: u32,
    pub via_pred: *mut PgList,
}
sift_pg_base::from_zeros!(CSiftScopeLeg);
/// C-ABI mirror of `ScopeDimGroup` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeDimGroup {
    pub expr: *mut sift_pg_sys::pg::Expr,
    pub dim: c_int,
    pub r#type: u32,
    pub coll: u32,
    pub join: c_int,
    pub attr: c_int,
}
/// C-ABI mirror of `ScopeDimJoin` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeDimJoin {
    pub dim: c_int,
    pub nout: c_int,
    pub nfilters: c_int,
    pub left: bool,
    pub check_dup: bool,
    pub out_exprs: *mut PgList,
    pub filter_exprs: *mut PgList,
}
/// C-ABI mirror of `ScopeLookupKey` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeLookupKey {
    pub kind: u8,
    pub dim: c_int,
    pub r#type: u32,
    pub coll: u32,
    pub pk_att: i16,
    pub fk_att: i16,
    pub opno: u32,
    pub ec: *const sift_pg_sys::pg::EquivalenceClass,
}
/// C-ABI mirror of `ScopeLookupJoin` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupJoin {
    pub left: bool,
    pub nkeys: c_int,
    pub keys: [CScopeLookupKey; SCOPE_LOOKUP_MAX_KEYS_C],
    pub nout: c_int,
    pub out_exprs: *mut PgList,
}
sift_pg_base::from_zeros!(CScopeLookupJoin);
/// C-ABI mirror of `ScopeLookupGroup` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupGroup {
    pub expr: *mut sift_pg_sys::pg::Expr,
    pub r#type: u32,
    pub coll: u32,
    pub lookup: c_int,
    pub attr: c_int,
    pub is_key: bool,
    pub has_map_key: bool,
}
#[derive(Copy, Clone, Debug)]
pub struct LookupRelation<'p> {
    pub rel: PgRef<'p, pg::RelOptInfo>,
    pub left: bool,
    pub nkeys: c_int,
    pub keys: [CScopeLookupKey; SCOPE_LOOKUP_MAX_KEYS_C],
}
impl<'p> LookupRelation<'p> {
    pub fn new(rel: PgRef<'p, pg::RelOptInfo>, left: bool) -> Self {
        Self { rel, left, nkeys: 0, keys: [CScopeLookupKey::default(); SCOPE_LOOKUP_MAX_KEYS_C] }
    }
}
#[derive(Copy, Clone, Debug)]
pub struct ScopeDimension<'p> {
    pub rel: PgRef<'p, pg::RelOptInfo>,
    pub pk_att: i16,
    pub fk_att: i16,
    pub pk_type: u32,
    pub pk_index: u32,
    pub left: bool,
    pub check_dup: bool,
}
/// C-ABI mirror of `ScopeSpec` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeSpec {
    pub relid: u32,
    pub summary_oid: u32,
    pub summary_gen: u64,
    pub is_table: bool,
    pub ord: c_int,
    pub by_key: bool,
    pub key_type: u32,
    pub key_given: bool,
    pub key_array: bool,
    pub key_rel: bool,
    pub grouped_const: bool,
    pub once: bool,
    pub by_member: bool,
    pub member_rollup: bool,
    pub gset_flags: u8,
    pub by_month: bool,
    pub month_utc: bool,
    pub month_zoned: bool,
    pub month_grain: u8,
    pub month_shifted: bool,
    pub shift_months: i32,
    pub shift_days: i32,
    pub shift_time: i64,
    pub has_period_shift: bool,
    pub period_shift: *mut PgInterval,
    pub month_type: u32,
    pub ranged: bool,
    pub nlo: c_int,
    pub nhi: c_int,
    pub bound_strat: *mut c_int,
    pub time_type: u32,
    pub excl_col: c_int,
    pub scan: bool,
    pub member_col: c_int,
    pub topk: bool,
    pub ring_col: c_int,
    pub nulls_first: bool,
    pub leaf_not_null: bool,
    pub limit: c_int,
    pub offset: c_int,
    pub tie_col: c_int,
    pub tie_desc: bool,
    pub ncols: c_int,
    pub col: *mut c_int,
    pub map_meas: *mut PgList,
    pub naggs: c_int,
    pub agg: *mut CSiftAggCall,
    pub group_dim: c_int,
    pub group_dim_type: u32,
    pub ngroup_dims: c_int,
    pub ngroup_key_dims: c_int,
    pub dim_groups: *mut CScopeDimGroup,
    pub use_rollup: c_int,
    pub ndim_filters: c_int,
    pub dim_filters: *mut CScopeDimFilter,
    pub ndim_joins: c_int,
    pub dim_joins: *mut CScopeDimJoin,
    pub join_filter_refs: *mut PgList,
    pub dim_mask: u32,
    pub has_dim_usage: bool,
    pub dim_strs: *mut PgList,
    pub nkey_rel_groups: c_int,
    pub nkey_rel_key_groups: c_int,
    pub key_rel_groups: *mut CScopeKeyGroup,
    pub ntopk_dims: c_int,
    pub topk_dims: *mut CScopeTopkDim,
    pub topk_dim_exprs: *mut PgList,
    pub nperiods: c_int,
    pub nlabels: c_int,
    pub period_labels: *mut PgList,
    pub fetch_index: u32,
    pub fetch_col: c_int,
    pub map_each: bool,
    pub map_distinct_id: bool,
    pub nmap_groups: c_int,
    pub nmap_active: c_int,
    pub map_slots: [u8; SCOPE_LAYOUT_MEAS],
    pub map_agg_mask: u32,
    pub map_slot_vals: *mut PgList,
    pub has_member_cover: bool,
    pub has_member_rel: bool,
    pub has_member_subset: bool,
    pub has_cover_probe: bool,
    pub cover_scope_ix: u32,
    pub cover_scope_ord: i32,
    pub cover_key: i64,
    pub fallback_final: bool,
    pub nlookups: c_int,
    pub lookups: *mut CScopeLookupJoin,
    pub nlookup_groups: c_int,
    pub nlookup_key_groups: c_int,
    pub lookup_groups: *mut CScopeLookupGroup,
    pub nbin_bands: c_int,
    pub bin_band_meas: c_int,
    pub bin_band_masks: [u8; SCOPE_MAX_BIN_BANDS_C],
    pub bin_band_vals: *mut PgList,
    pub list_cube: bool,
    pub lc_group_idx: u8,
    pub lc_ngroup_strs: u8,
    pub lc_group_str: [u8; SCOPE_LAYOUT_LC_STR],
    pub lc_nfilters: u8,
    pub lc_filters: [CScopeListCubeFilter; SCOPE_MAX_LC_FILTERS_C],
    pub lc_filter_vals: *mut PgList,
}
impl ScopePlan<'_> {
    pub fn table_opfamily_at(&self, col: usize) -> u32 {
        self.table_opfamily.get(col).copied().unwrap_or(0)
    }
}
impl CScopeSpec {
    pub fn dim_filters(&self) -> &[CScopeDimFilter] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_filters` holds `ndim_filters` items when non-null.
        unsafe { opt_slice(self.dim_filters, self.ndim_filters.max(0) as usize) }
    }
    pub fn dim_groups(&self) -> &[CScopeDimGroup] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_groups` holds `ngroup_dims` items when non-null.
        unsafe { opt_slice(self.dim_groups, self.ngroup_dims.max(0) as usize) }
    }
    pub fn dim_key_groups(&self) -> &[CScopeDimGroup] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_groups` holds at least `ngroup_key_dims` items when non-null.
        unsafe { opt_slice(self.dim_groups, self.ngroup_key_dims.max(0) as usize) }
    }
    pub fn dim_joins(&self) -> &[CScopeDimJoin] {
        // SAFETY: `CScopeSpec` invariant guarantees `dim_joins` holds `ndim_joins` items when non-null.
        unsafe { opt_slice(self.dim_joins, self.ndim_joins.max(0) as usize) }
    }
    pub fn lookups(&self) -> &[CScopeLookupJoin] {
        // SAFETY: `CScopeSpec` invariant guarantees `lookups` holds `nlookups` items when non-null.
        unsafe { opt_slice(self.lookups, self.nlookups.max(0) as usize) }
    }
    pub fn lookup_groups(&self) -> &[CScopeLookupGroup] {
        // SAFETY: `CScopeSpec` invariant guarantees `lookup_groups` holds `nlookup_groups` items when non-null.
        unsafe { opt_slice(self.lookup_groups, self.nlookup_groups.max(0) as usize) }
    }
    pub fn aggs(&self) -> &[CSiftAggCall] {
        // SAFETY: `CScopeSpec` invariant guarantees `agg` holds `naggs` items when non-null.
        unsafe { opt_slice(self.agg, self.naggs.max(0) as usize) }
    }
    pub fn cols(&self) -> &[c_int] {
        // SAFETY: `CScopeSpec` invariant guarantees `col` holds `ncols` items when non-null.
        unsafe { opt_slice(self.col, self.ncols.max(0) as usize) }
    }
    pub fn topk_dims(&self) -> &[CScopeTopkDim] {
        // SAFETY: a spec has `ntopk_dims` dimensions.
        unsafe { opt_slice(self.topk_dims, self.ntopk_dims.max(0) as usize) }
    }
    /// The strategies of the lower and of the upper bounds of each period.
    pub fn bounds(&self) -> (&[c_int], &[c_int]) {
        let lower = self.nlo.max(0) as usize;
        // SAFETY: a spec has one strategy per bound.
        let all = unsafe { opt_slice(self.bound_strat, lower + self.nhi.max(0) as usize) };
        all.split_at_checked(lower).unwrap_or_default()
    }
    /// What each period adds to the truncated time.
    pub fn period_shifts(&self) -> &[PgInterval] {
        let periods = if self.has_period_shift { self.nperiods.max(0) as usize } else { 0 };
        // SAFETY: a spec with shifts has one per period.
        unsafe { opt_slice(self.period_shift, periods) }
    }
}
sift_pg_base::from_zeros!(CScopeSpec);
/// How one table and the rows that select its groups are answered from a scope summary.
#[derive(Clone, Debug)]
pub struct ScopePlan<'p> {
    pub scope: &'p CSiftScopeOpsPrefix,
    pub ops: Option<&'p CSiftStoreOps>,
    pub root: PgRef<'p, pg::PlannerInfo>,
    pub fact: PgRef<'p, pg::RelOptInfo>,
    pub leaf: Option<PgRef<'p, pg::RelOptInfo>>,
    pub leaf_index: Option<PgRef<'p, pg::IndexOptInfo>>,
    pub pairs: Option<PgRef<'p, pg::RelOptInfo>>,
    pub index: Option<PgRef<'p, pg::IndexOptInfo>>,
    pub opened: Option<std::rc::Rc<crate::plan::scope::store::OpenScopeRelations>>,
    pub summary_index: Option<PgRef<'p, pg::IndexOptInfo>>,
    pub table_opfamily: &'p [u32],
    pub layout: CSiftScopeLayout,
    pub leg: CSiftScopeLeg,
    pub pairs_query: Option<PgRef<'p, pg::Query>>,
    pub pairs_raw: Option<PgRef<'p, pg::Query>>,
    pub key_expr: Option<PgRef<'p, pg::Node>>,
    pub scan_key_var: Option<PgRef<'p, pg::Var>>,
    pub lo_exprs: PgListRef<'p, pg::Node>,
    pub hi_exprs: PgListRef<'p, pg::Node>,
    pub month_expr: Option<PgRef<'p, pg::Node>>,
    pub scan_tlist: PgListRef<'p, pg::TargetEntry>,
    pub spec: CScopeSpec,
    pub scan_spec: CSiftAggSpec,
    pub scan_top: CSiftAggSpec,
    pub fact_tlist: PgListRef<'p, pg::TargetEntry>,
    pub cap_aggs: c_int,
    pub cap_groups: c_int,
    pub cap_filters: c_int,
    pub cap_cols: c_int,
    pub f8_aggs: Vec<i32>,
    pub semi: bool,
    pub outer: bool,
    pub why: Option<String>,
    pub written_once: bool,
    pub once: bool,
    pub route: bool,
    pub folded: u32,
    pub folded_member_att: i16,
    pub dim_null_exprs: PgListRef<'p, pg::Node>,
    pub dim_flt_null_exprs: PgListRef<'p, pg::Node>,
    pub dim_rels: Vec<ScopeDimension<'p>>,
    pub dim_set_exprs: PgListRef<'p, pg::Node>,
    pub key_rel_group_exprs: PgListRef<'p, pg::Node>,
    pub key_path: Option<PgRef<'p, pg::Path>>,
    pub period_rel: Option<PgRef<'p, pg::RelOptInfo>>,
    pub period_exprs: PgListRef<'p, pg::Node>,
    pub map_rel: Option<PgRef<'p, pg::RelOptInfo>>,
    pub map_out_exprs: PgListRef<'p, pg::Node>,
    pub map_col: c_int,
    pub map_is_text: bool,
    pub map_has_cuts: bool,
    pub map_cuts: [f64; 2],
    pub has_map_distinct_id: bool,
    pub has_map_distinct_ent: bool,
    pub member_cover_expr: Option<PgRef<'p, pg::Node>>,
    pub member_cover_path: Option<PgRef<'p, pg::Path>>,
    pub pairs_member_att: i16,
    pub lookup_rels: Vec<LookupRelation<'p>>,
    pub lookup_null_exprs: PgListRef<'p, pg::Node>,
    pub cap_lookup_groups: c_int,
    pub has_distinct_agg: bool,
    pub bin_band_expr: Option<PgRef<'p, pg::Node>>,
    pub bin_qual_meas: c_int,
    pub bin_qual_mask: c_int,
    pub lc_rel: Option<PgRef<'p, pg::RelOptInfo>>,
    pub lc_ncols: c_int,
    pub lc_col_str: [i8; SCOPE_MAX_LC_COLS_C],
    pub lc_col_val: [i8; SCOPE_MAX_LC_COLS_C],
}
impl<'p> ScopePlan<'p> {
    pub fn new(
        scope: &'p CSiftScopeOpsPrefix,
        root: PgRef<'p, pg::PlannerInfo>,
        fact: PgRef<'p, pg::RelOptInfo>,
    ) -> Self {
        Self {
            scope,
            ops: None,
            root,
            fact,
            leaf: None,
            leaf_index: None,
            pairs: None,
            index: None,
            opened: None,
            summary_index: None,
            table_opfamily: &[],
            layout: FromZeros::new_zeroed(),
            leg: FromZeros::new_zeroed(),
            pairs_query: None,
            pairs_raw: None,
            key_expr: None,
            scan_key_var: None,
            lo_exprs: PgListRef::NIL,
            hi_exprs: PgListRef::NIL,
            month_expr: None,
            scan_tlist: PgListRef::NIL,
            spec: FromZeros::new_zeroed(),
            scan_spec: FromZeros::new_zeroed(),
            scan_top: FromZeros::new_zeroed(),
            fact_tlist: PgListRef::NIL,
            cap_aggs: 0,
            cap_groups: 0,
            cap_filters: 0,
            cap_cols: 0,
            f8_aggs: Vec::new(),
            semi: false,
            outer: false,
            why: None,
            written_once: false,
            once: false,
            route: false,
            folded: 0,
            folded_member_att: 0,
            dim_null_exprs: PgListRef::NIL,
            dim_flt_null_exprs: PgListRef::NIL,
            dim_rels: Vec::new(),
            dim_set_exprs: PgListRef::NIL,
            key_rel_group_exprs: PgListRef::NIL,
            key_path: None,
            period_rel: None,
            period_exprs: PgListRef::NIL,
            map_rel: None,
            map_out_exprs: PgListRef::NIL,
            map_col: 0,
            map_is_text: false,
            map_has_cuts: false,
            map_cuts: FromZeros::new_zeroed(),
            has_map_distinct_id: false,
            has_map_distinct_ent: false,
            member_cover_expr: None,
            member_cover_path: None,
            pairs_member_att: 0,
            lookup_rels: Vec::new(),
            lookup_null_exprs: PgListRef::NIL,
            cap_lookup_groups: 0,
            has_distinct_agg: false,
            bin_band_expr: None,
            bin_qual_meas: 0,
            bin_qual_mask: 0,
            lc_rel: None,
            lc_ncols: 0,
            lc_col_str: FromZeros::new_zeroed(),
            lc_col_val: FromZeros::new_zeroed(),
        }
    }
}
pub use sift_pg_base::abi::agg_types::{CSiftScopeMemberWeight, CSiftScopeWeights};
/// C-ABI mirror of `SiftScopeUnionProbe` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeUnionProbe {
    pub scope_ix: u32,
    pub scope_ord: i32,
    pub target_key: i64,
    pub legs: [CSiftScopeLeg; 2],
    pub leg0_rel: *mut sift_abi::HostRel,
    pub leg0_idx: *mut sift_abi::HostRel,
    pub leg1_rel: *mut sift_abi::HostRel,
    pub leg1_idx: *mut sift_abi::HostRel,
    pub via_rel: *mut sift_abi::HostRel,
    pub via_idx: *mut sift_abi::HostRel,
    pub via_pred_state: *mut sift_pg_sys::pg::ExprState,
    pub l0_mtype: u32,
    pub l0_ktype: u32,
    pub l1_vtype: u32,
    pub l1_ktype: u32,
    pub via_mtype: u32,
    pub via_vtype: u32,
    pub leg0_ok: bool,
    pub leg1_ok: bool,
}
/// C-ABI mirror of `SiftScopeSemi` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeSemi {
    pub base: *mut sift_abi::PgBitmapset,
    pub rels: *mut c_void,
    pub folded: u32,
    pub folded_att: i16,
}
type RouterBuilder = unsafe extern "C" fn(
    *mut HostRel,
    *mut HostRel,
    i32,
    *mut HostSnap,
    *const i64,
    i32,
    *mut sift_abi::HostMemCtx,
) -> *const sift_abi::handles::SiftScopeRouter;
/// C-ABI prefix mirror of `SiftScopeOps` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeOpsPrefix {
    pub readable: unsafe extern "C" fn(*mut HostRel) -> bool,
    pub readiness: unsafe extern "C" fn(*mut HostRel, *mut HostSnap) -> u32,
    pub derived_readiness: Option<unsafe extern "C" fn(*mut HostRel, *mut HostRel, *mut HostSnap) -> u32>,
    pub nscopes: unsafe extern "C" fn(*mut HostRel) -> c_int,
    pub layout: Option<unsafe extern "C" fn(*mut HostRel, c_int, *mut CSiftScopeLayout) -> bool>,
    pub derived_layout: Option<unsafe extern "C" fn(*mut HostRel, *mut HostRel, *mut CSiftScopeLayout) -> bool>,
    pub excl_ok: Option<unsafe extern "C" fn(*mut HostRel, c_int, c_int) -> bool>,
    pub ring_col: Option<unsafe extern "C" fn(*mut HostRel, c_int) -> bool>,
    pub key_codes: Option<unsafe extern "C" fn(u32, u32) -> bool>,
    pub exec: *const pg::CustomScanMethods,
    pub key_members: Option<
        unsafe extern "C" fn(
            *mut HostRel,
            *mut HostRel,
            i32,
            *mut HostSnap,
            u32,
            *const usize,
            i32,
            u32,
            *const pg::ScanKeyData,
            i32,
            *mut sift_abi::HostMemCtx,
            bool,
            *mut sift_pg_base::abi::agg_types::CScopeMemberArrays,
            *mut *const sift_abi::handles::SiftScopeRouter,
        ),
    >,
    pub upper_paths: Option<
        unsafe extern "C" fn(
            *mut pg::PlannerInfo,
            *mut pg::RelOptInfo,
            *mut pg::RelOptInfo,
            *mut sift_abi::PgGroupPathExtra,
        ),
    >,
    pub topk_paths: Option<unsafe extern "C" fn(*mut pg::PlannerInfo, *mut pg::RelOptInfo, *mut pg::RelOptInfo)>,
    pub route_key: Option<
        unsafe extern "C" fn(
            *mut pg::PlannerInfo,
            *mut pg::RelOptInfo,
            *mut pg::RelOptInfo,
            *mut pg::IndexOptInfo,
            i16,
            i16,
            *mut i32,
            *mut *mut pg::Expr,
            *mut u32,
        ) -> bool,
    >,
    pub route_member: Option<
        unsafe extern "C" fn(
            *mut pg::PlannerInfo,
            *mut pg::RelOptInfo,
            *mut pg::RelOptInfo,
            *mut pg::IndexOptInfo,
            i16,
            *mut i32,
            *mut u32,
        ) -> bool,
    >,
    pub key_rows: Option<
        unsafe extern "C" fn(u32, u32, i32, *const i64, i32, *mut sift_f2_wire::store_abi_types::ScopeKeyStats) -> bool,
    >,
    pub topk_window_in_reach: Option<unsafe extern "C" fn(u32, u32, i32, *const i64, i32, i64, i32) -> bool>,
    pub members_covered: Option<unsafe extern "C" fn(u32, u32, i32, i64, *const i64, i32) -> bool>,
    pub key_summary_state:
        Option<unsafe extern "C" fn(u32, u32, i32, *const i64, i32, *mut bool, *mut i32, *mut f64) -> bool>,
    pub route_share_est: Option<unsafe extern "C" fn(u32, i32, *const i64, i32, *mut f64) -> bool>,
    pub build_router: Option<RouterBuilder>,
    pub build_member_router: Option<RouterBuilder>,
    pub router_nparts: sift_pg_agg_exec::c_callback!(*const sift_abi::handles::SiftScopeRouter => u32),
    pub router_counts: sift_pg_agg_exec::c_callback!(*const sift_abi::handles::SiftScopeRouter, *mut i64, *mut i64),
    pub router_equal: sift_pg_agg_exec::c_callback!(
        *const sift_abi::handles::SiftScopeRouter,
        *const sift_abi::handles::SiftScopeRouter => bool
    ),
    pub router_intersect: sift_pg_agg_exec::c_callback!(
        *const sift_abi::handles::SiftScopeRouter,
        *const sift_abi::handles::SiftScopeRouter,
        *mut sift_abi::HostMemCtx => *const sift_abi::handles::SiftScopeRouter
    ),
    pub probe_members: *const (),
}
pub unsafe fn pg_regrow_array<T>(ptr: &mut *mut T, len: c_int, cap: &mut c_int, init_cap: c_int) {
    if len == *cap {
        let new_cap = if *cap == 0 { init_cap } else { *cap * 2 };
        let bytes = (new_cap as usize) * core::mem::size_of::<T>();
        let raw = unsafe {
            let mut eb = sift_abi::SiftErrBuf::uninit_header();
            if (*ptr).is_null() {
                sift_pg_base::c::sift_host_alloc(
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    bytes.max(1),
                    0,
                    false,
                    eb.as_mut_ptr(),
                )
            } else {
                sift_pg_base::c::sift_host_realloc((*ptr).cast(), core::ptr::null_mut(), bytes.max(1), eb.as_mut_ptr())
            }
        };
        *ptr = raw.cast();
        *cap = new_cap;
    }
}
pub fn pg_palloc_map<S, T: Copy>(items: &[S], f: impl Fn(&S) -> T) -> Result<*mut T, SiftError> {
    if items.is_empty() {
        return Ok(core::ptr::null_mut());
    }
    let made = items.iter().map(f).collect::<Vec<_>>();
    // SAFETY: the caller frees the copy with the current memory.
    let memory = unsafe { <McxtRef<'_>>::from_raw(ptr::null_mut()) };
    Ok(memory.alloc_slice(&made)?.as_mut_ptr())
}
#[inline]
pub const fn plain_agg_col(attno: i32, typid: u32, scale: i32) -> CSiftAggCol {
    CSiftAggCol {
        attno,
        typid,
        scale,
        jleaf: 0,
        jmember: 0,
        jtype: false,
        jsonb_cast: false,
        jint: false,
        src: 0,
        dim: 0,
        slot: 0,
        derive: 0,
        collid: 0,
    }
}
