use super::*;

pub use sift_pg_f2_storage::host::CSiftF2PullGroup;

pub use sift_pg_f2_storage::host::CSiftF2ElemStream;

pub use sift_pg_f2_storage::host::CSiftF2PullCol;

pub use sift_pg_f2_storage::host::CSiftF2PullMask;

pub use sift_pg_f2_storage::host::CSiftF2ExtBatch;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CInterval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoCoverage {
    pub cx: *mut HostMemCtx,
    pub date_leaf: c_int,
    pub any_covered: bool,
    pub any_uncovered: bool,
    pub _pad0: [u8; 2],
    pub all_arms_mask: u32,
    pub partial_arms: bool,
    pub _pad1: [u8; 3],
    pub entries: *mut CSiftTwoGranCov,
    pub nentries: c_int,
    pub cap: c_int,
    pub ht: *mut u32,
    pub hmask: u32,
    pub _pad2: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTwoKeyPlan {
    pub kind: u8,
    pub _pad0: [u8; 3],
    pub idx: c_int,
    pub dim: c_int,
    pub pay: c_int,
    pub attno: i16,
    pub _pad1: [u8; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoDeadLookupPlan {
    pub lookup_relid: u32,
    pub out_attnum: [i16; TWO_STAR_MAX_PAY],
    pub key_attnum: [i16; TWO_STAR_MAX_KEYS],
    pub out_slot: [i16; TWO_STAR_MAX_PAY],
    pub key_slot: [i16; TWO_STAR_MAX_KEYS],
    pub _pad0: [u8; 4],
    pub static_quals: *mut c_void,
    pub unique_keys: *mut c_void,
    pub has_limit_one: bool,
    pub parameterized: bool,
    pub _pad1: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoDeadLookup {
    pub key: [CSiftAggCol; TWO_STAR_MAX_KEYS],
    pub key_mask: u32,
    pub raw_elem_cols: u64,
    pub resid_dead_pay: [i8; TWO_XELEM_COLS],
    pub jexpr_dead_pay: *mut i8,
    pub dim_states: *const c_void,
    pub plan: CSiftTwoDeadLookupPlan,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftTwoExtPlan {
    pub base: crate::f2::scope::exec::two_scope::exec_collect::CSiftTwoCellsPlan,
    pub magic: u32,
    pub keys: [CSiftTwoKeyPlan; TWO_MAX_KEYS],
    pub n_spine_keys: c_int,
    pub spine_keys: [CSiftTwoKeyPlan; TWO_STAR_MAX_KEYS],
    pub has_month: bool,
    pub month_shifted: bool,
    pub _pad0: [u8; 2],
    pub month_unit: u32,
    pub month_date_col: CSiftAggCol,
    pub month_date_rcol: c_int,
    pub month_iv_pay: c_int,
    pub _pad1: [u8; 4],
    pub month_const_iv: CInterval,
    pub mapped_elem_quals: *mut c_void,
    pub mapped_elem_where_cols: u64,
    pub mapped_elem_multi_in_cols: u64,
    pub elem_where_cols: u64,
    pub elem_where_multi_cols: u64,
    pub elem_notnull_cols: u64,
    pub filter_ecol: c_int,
    pub agg_fclause: [c_int; TWO_MAX_AGGS],
    pub mapping_entity_dim: c_int,
    pub lookup_dims: u32,
    pub lookup_group_pay: [u32; TWO_STAR_MAX_DIMS],
    pub lookup_common_pay: [u32; TWO_STAR_MAX_DIMS],
    pub bail_no_cube: bool,
    pub _pad2: [u8; 3],
    pub data_bailed: *mut bool,
    pub jexpr_keys: *mut c_void,
    pub derive_mask: u32,
    pub _pad3: [u8; 4],
    pub spine_hash: *mut c_void,
    pub arm_desc: *mut c_void,
    pub outer_inputs: *const c_void,
    pub spine_cell_keys: *const c_void,
    pub nconsts: c_int,
    pub _pad4: [u8; 4],
    pub consts: [*const c_void; TWO_MAX_KEYS + TWO_STAR_MAX_KEYS],
    pub dead_left_dim: c_int,
    pub _pad5: [u8; 4],
    pub dead_lookup: CSiftTwoDeadLookup,
    pub mapped_raw_leaf: c_int,
    pub _pad6: [u8; 4],
    pub mapped_notnull_elem_mask: u64,
    pub mapped_null_elem_mask: u64,
    pub njexpr: c_int,
    pub _pad7: [u8; 4],
    pub jexpr_elem_slot: *mut i8,
    pub pair_disjoint_ecol: c_int,
    pub pair_rollup_ok: bool,
    pub _pad8: [u8; 3],
    pub pair_ok_grans: *mut c_void,
    pub pair_check_grans: *mut c_void,
    pub jexpr_cache: *mut *mut c_void,
}
