use core::ffi::{c_char, c_int, c_void};
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggCol, CSiftAggSpec};
pub const SCOPE_LAYOUT_MEAS: usize = 128;
pub const SCOPE_LAYOUT_DIMS: usize = 8;
pub const SCOPE_LAYOUT_ROLLUPS: usize = 4;
pub const SCOPE_LAYOUT_FLAGS: usize = 3;
pub const SCOPE_LAYOUT_FLAG_LEN: usize = 64;
pub const SCOPE_LAYOUT_LIST_CUBES: usize = 4;
pub const SCOPE_LAYOUT_LC_STR: usize = 3;
pub const SCOPE_LAYOUT_LC_VAL: usize = 2;
pub const SCOPE_MAX_BIN_BANDS_C: usize = 6;
pub const SCOPE_GSET_BAND_ROLLUP: u8 = 1;
pub const SCOPE_GSET_GRAND_TOTAL: u8 = 2;
pub const SCOPE_MAX_LC_FILTERS_C: usize = 16;
pub const SCOPE_MAX_LC_COLS_C: usize = 32;
pub const SCOPE_LOOKUP_MAX_KEYS_C: usize = 8;
pub use sift_f2_wire::meas_mask::SiftMeasMask as CSiftMeasMask;
/// C-ABI mirror of `SiftScopeLayoutDim` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeLayoutDim {
    pub col: c_int,
    pub path: c_int,
    pub kind: u8,
    pub nflags: u8,
    pub flags: [[c_char; SCOPE_LAYOUT_FLAG_LEN]; SCOPE_LAYOUT_FLAGS],
}
/// C-ABI mirror of `SiftScopeLayoutRollup` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeLayoutRollup {
    pub nd: u8,
    pub dim: [u8; 3],
}
/// C-ABI mirror of `SiftScopeLayoutListCube` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeLayoutListCube {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub str_leaf: [u16; SCOPE_LAYOUT_LC_STR],
    pub val_leaf: [u16; SCOPE_LAYOUT_LC_VAL],
    pub val_is_float: [u8; SCOPE_LAYOUT_LC_VAL],
}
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
    pub pred: *mut sift_abi::PgList,
    pub via_rel: u32,
    pub via_join: i16,
    pub via_member: i16,
    pub via_btree: u32,
    pub via_pred: *mut sift_abi::PgList,
}
sift_pg_base::from_zeros!(CSiftScopeLeg);
/// C-ABI mirror of `ScopeListCubeFilter` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeListCubeFilter {
    pub str_idx: u8,
    pub op: u8,
    pub is_where: u8,
    pub val_idx: i16,
}
/// C-ABI mirror of `ScopeDimFilter` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeDimFilter {
    pub dim: c_int,
    pub op: u8,
    pub neg: u8,
    pub ival: i64,
    pub str_idx: c_int,
    pub funcid: u32,
    pub collid: u32,
}
/// C-ABI mirror of `ScopeDimGroup` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeDimGroup {
    pub expr: *mut sift_abi::handles::Expr,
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
    pub out_exprs: *mut sift_abi::PgList,
    pub filter_exprs: *mut sift_abi::PgList,
}
/// C-ABI mirror of `ScopeLookupKey` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupKey {
    pub kind: u8,
    pub dim: c_int,
    pub r#type: u32,
    pub coll: u32,
    pub pk_att: i16,
    pub fk_att: i16,
    pub opno: u32,
    pub ec: *const sift_abi::handles::EquivalenceClass,
}
/// C-ABI mirror of `ScopeLookupJoin` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupJoin {
    pub left: bool,
    pub nkeys: c_int,
    pub keys: [CScopeLookupKey; SCOPE_LOOKUP_MAX_KEYS_C],
    pub nout: c_int,
    pub out_exprs: *mut sift_abi::PgList,
}
sift_pg_base::from_zeros!(CScopeLookupJoin);
/// C-ABI mirror of `ScopeLookupGroup` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupGroup {
    pub expr: *mut sift_abi::handles::Expr,
    pub r#type: u32,
    pub coll: u32,
    pub lookup: c_int,
    pub attr: c_int,
    pub is_key: bool,
    pub has_map_key: bool,
}
/// C-ABI mirror of `ScopeLookupRel` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupRel {
    pub rel: *mut sift_abi::HostRelOptInfo,
    pub left: bool,
    pub nkeys: c_int,
    pub keys: [CScopeLookupKey; SCOPE_LOOKUP_MAX_KEYS_C],
}
/// C-ABI mirror of `ScopeKeyGroup` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeKeyGroup {
    pub r#type: u32,
    pub coll: u32,
}
/// C-ABI mirror of `ScopeDimRel` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeDimRel {
    pub rel: *mut sift_abi::HostRelOptInfo,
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
    pub month_shifted: bool,
    pub shift_months: i32,
    pub shift_days: i32,
    pub shift_time: i64,
    pub has_period_shift: bool,
    pub period_shift: *mut sift_abi::handles::Interval,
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
    pub map_meas: *mut sift_abi::PgList,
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
    pub join_filter_refs: *mut sift_abi::PgList,
    pub dim_mask: u32,
    pub has_dim_usage: bool,
    pub dim_strs: *mut sift_abi::PgList,
    pub nkey_rel_groups: c_int,
    pub nkey_rel_key_groups: c_int,
    pub key_rel_groups: *mut c_void,
    pub ntopk_dims: c_int,
    pub topk_dims: *mut c_void,
    pub topk_dim_exprs: *mut sift_abi::PgList,
    pub nperiods: c_int,
    pub nlabels: c_int,
    pub period_labels: *mut sift_abi::PgList,
    pub fetch_index: u32,
    pub fetch_col: c_int,
    pub map_each: bool,
    pub map_distinct_id: bool,
    pub nmap_groups: c_int,
    pub nmap_active: c_int,
    pub map_slots: [u8; SCOPE_LAYOUT_MEAS],
    pub map_agg_mask: u32,
    pub map_slot_vals: *mut sift_abi::PgList,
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
    pub bin_band_vals: *mut sift_abi::PgList,
    pub list_cube: bool,
    pub lc_group_idx: u8,
    pub lc_ngroup_strs: u8,
    pub lc_group_str: [u8; SCOPE_LAYOUT_LC_STR],
    pub lc_nfilters: u8,
    pub lc_filters: [CScopeListCubeFilter; SCOPE_MAX_LC_FILTERS_C],
    pub lc_filter_vals: *mut sift_abi::PgList,
}
sift_pg_base::from_zeros!(CScopeSpec);
/// C-ABI mirror of `ScopePlan` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CScopePlan {
    pub scope: *const c_void,
    pub ops: *const c_void,
    pub root: *mut sift_abi::HostPlannerInfo,
    pub fact: *mut sift_abi::HostRelOptInfo,
    pub leaf: *mut sift_abi::HostRelOptInfo,
    pub leaf_index: *mut sift_abi::HostIndexOptInfo,
    pub pairs: *mut sift_abi::HostRelOptInfo,
    pub index: *mut sift_abi::HostIndexOptInfo,
    pub irel: *mut sift_abi::HostRel,
    pub summary: *mut sift_abi::HostRel,
    pub summary_index: *const sift_abi::HostIndexOptInfo,
    pub table_opfamily: *const u32,
    pub layout: CSiftScopeLayout,
    pub leg: CSiftScopeLeg,
    pub pairs_query: *mut sift_abi::handles::Query,
    pub pairs_raw: *mut sift_abi::handles::Query,
    pub key_expr: *mut sift_abi::handles::Expr,
    pub scan_key_var: *mut sift_abi::handles::Var,
    pub lo_exprs: *mut sift_abi::PgList,
    pub hi_exprs: *mut sift_abi::PgList,
    pub lo_strats: *mut sift_abi::PgList,
    pub hi_strats: *mut sift_abi::PgList,
    pub month_expr: *mut sift_abi::handles::Expr,
    pub scan_tlist: *mut sift_abi::PgList,
    pub spec: CScopeSpec,
    pub scan_spec: CSiftAggSpec,
    pub scan_top: CSiftAggSpec,
    pub fact_tlist: *mut sift_abi::PgList,
    pub cap_aggs: c_int,
    pub cap_groups: c_int,
    pub cap_filters: c_int,
    pub cap_cols: c_int,
    pub f8_aggs: *mut sift_abi::PgBitmapset,
    pub semi: bool,
    pub outer: bool,
    pub why: *const c_char,
    pub written_once: bool,
    pub once: bool,
    pub route: bool,
    pub folded: u32,
    pub folded_member_att: i16,
    pub dim_group_expr: *mut sift_abi::handles::Expr,
    pub dim_null_exprs: *mut sift_abi::PgList,
    pub dim_flt_null_exprs: *mut sift_abi::PgList,
    pub ndim_rels: c_int,
    pub dim_rels: *mut CScopeDimRel,
    pub dim_set_exprs: *mut sift_abi::PgList,
    pub key_rel_group_exprs: *mut sift_abi::PgList,
    pub key_path: *mut sift_abi::handles::Path,
    pub period_rel: *mut sift_abi::HostRelOptInfo,
    pub period_or: *mut sift_abi::handles::Expr,
    pub period_exprs: *mut sift_abi::PgList,
    pub period_shift_var: *const sift_abi::handles::Var,
    pub period_shift_neg: bool,
    pub map_rel: *mut sift_abi::HostRelOptInfo,
    pub map_out_exprs: *mut sift_abi::PgList,
    pub map_col: c_int,
    pub map_is_text: bool,
    pub map_has_cuts: bool,
    pub map_cuts: [f64; 2],
    pub has_map_distinct_id: bool,
    pub has_map_distinct_ent: bool,
    pub member_cover_expr: *mut sift_abi::handles::Expr,
    pub member_cover_path: *mut sift_abi::handles::Path,
    pub pairs_member_att: i16,
    pub nlookup_rels: c_int,
    pub lookup_rels: *mut CScopeLookupRel,
    pub lookup_null_exprs: *mut sift_abi::PgList,
    pub cap_lookup_groups: c_int,
    pub has_distinct_agg: bool,
    pub bin_band_expr: *mut sift_abi::handles::Expr,
    pub bin_qual_meas: c_int,
    pub bin_qual_mask: c_int,
    pub lc_rel: *mut sift_abi::HostRelOptInfo,
    pub lc_ncols: c_int,
    pub lc_col_str: [i8; SCOPE_MAX_LC_COLS_C],
    pub lc_col_val: [i8; SCOPE_MAX_LC_COLS_C],
}
sift_pg_base::from_zeros!(CScopePlan);
pub use sift_pg_agg_exec::abi::win_topn::CSiftScopeMemberWeight;
pub type CSiftScopeWeights = sift_pg_agg_exec::abi::win_topn::CSiftScopeWeights<CSiftAggCol>;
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
    pub via_pred_state: *mut sift_abi::handles::ExprState,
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
/// C-ABI prefix mirror of `SiftScopeOps` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeOpsPrefix {
    pub readable: *const c_void,
    pub readiness: *const c_void,
    pub derived_readiness: *const c_void,
    pub nscopes: *const c_void,
    pub layout: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut CSiftScopeLayout) -> bool>,
    pub derived_layout:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut CSiftScopeLayout) -> bool>,
    pub excl_ok: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int) -> bool>,
    pub ring_col: *const c_void,
    pub key_codes: Option<unsafe extern "C" fn(u32, u32) -> bool>,
    pub exec: *const c_void,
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
                sift_pg_base::c::sift_host_realloc(
                    (*ptr).cast(),
                    core::ptr::null_mut(),
                    bytes.max(1),
                    eb.as_mut_ptr(),
                )
            }
        };
        *ptr = raw.cast();
        *cap = new_cap;
    }
}
pub unsafe fn pg_palloc_map<S, T>(items: &[S], f: impl Fn(&S) -> T) -> *mut T {
    unsafe {
        if items.is_empty() {
            return core::ptr::null_mut();
        }
        let raw: *mut T = (sift_pg_base::palloc(items.len() * core::mem::size_of::<T>())).cast();
        let dst = crate::guard::opt_slice_mut(raw, items.len());
        for (d, s) in dst.iter_mut().zip(items.iter()) {
            *d = f(s);
        }
        raw
    }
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
        _pad0: 0,
        src: 0,
        dim: 0,
        slot: 0,
        derive: 0,
        collid: 0,
    }
}
