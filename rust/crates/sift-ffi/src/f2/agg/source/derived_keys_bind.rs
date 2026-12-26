//! Thin C-ABI FFI shims for `two_preagg_derived_keys.c` and `two_preagg_derived.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::two_preagg::{derived_keys, derived_bind}`.

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsDerivedKeySlotC {
    pub att: i16,
    pub src: u8,
    pub pad: u8,
    pub typid: u32,
    pub phys_leaf: i32,
}

impl F2RsDerivedKeySlotC {}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsConstEqPredC {
    pub op: u32,
    pub nvals: i32,
    pub phys_leaf: i32,
    pub isnull: bool,
    pub overflow: bool,
    pub pad: [u8; 2],
    pub val_i64: i64,
}

impl F2RsConstEqPredC {}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsJoinEqVarPairC {
    pub a_varno: u32,
    pub b_varno: u32,
    pub a_attno: i16,
    pub b_attno: i16,
}

impl F2RsJoinEqVarPairC {}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsBindDimsOutC {
    pub key_dim: i32,
    pub nf_dim: i32,
    pub nn_check_cube: i32,
    pub nn_check_dim_mask: u16,
    pub elem_only: bool,
    pub is_list: bool,
    pub reads_lookup: bool,
    pub pad: [u8; 3],
    pub gran_nn_mask: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsBindAggInC {
    pub src: u8,
    pub has_bin: bool,
    pub map_only_bin: bool,
    pub compiled_bin_ok: bool,
    pub compiled_bin_mask: u8,
    pub pad: [u8; 3],
    pub outer_kind: u32,
    pub arg_cls: u32,
    pub ecol: i32,
    pub agg_fclause: i32,
    pub meas_phys_leaf: i32,
    pub bin_phys_leaf: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsMonthDaySpanC {
    pub lo: i32,
    pub hi: i32,
    pub want_month: bool,
    pub pad: [u8; 3],
}
