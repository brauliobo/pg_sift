//! Companion C-ABI struct mirrors for `map_preagg` (`map_abi/ext.rs`).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};

pub use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapResidExpr {
    pub owned: bool,
    pub _pad0: [u8; 7],
    pub pg: *mut c_void,
    pub nin: c_int,
    pub src_kind: [u8; 256],
    pub pay: [c_int; 256],
    pub _pad1: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapUnCol {
    pub leaf: c_int,
    pub cls: u32,
    pub month: bool,
    pub json: bool,
    pub jtype: bool,
    pub _pad0: [u8; 25],
    pub member: bool,
    pub _pad1: [u8; 35],
    pub mask: c_int,
    pub _pad2: [u8; 28],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapUnStream {
    pub _pad0: [u8; 140],
    pub etype: [u32; 16],
    pub _pad1: [u8; 28],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapFilterDim {
    pub _pad0: [u8; 8],
    pub raw_leaf: c_int,
    pub _pad1: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapBindLayout {
    pub ncubes: c_int,
    pub _pad0: [u8; 4],
    pub cube: [CSiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapListBindCtx {
    pub u: *mut c_void,
    pub ext: *mut c_void,
    pub cache_cx: *mut c_void,
    pub _pad0: [u8; 8],
    pub mvcc_cache: *mut c_void,
    pub _pad1: [u8; 16],
    pub validations: *mut c_void,
    pub validation_mem: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapTwoExtPlan {
    pub _pad0: [u8; 5152],
    pub mapped_elem_quals: *mut c_void,
    pub mapped_elem_where_cols: u64,
    pub _pad1: [u8; 292],
    pub mapping_entity_dim: c_int,
    pub lookup_dims: u32,
    pub _pad2: [u8; 516],
    pub dead_left_dim: c_int,
    pub _pad3: [u8; 4],
    pub dead_lookup_pad0: [u8; 360],
    pub dead_lookup_raw_elem_cols: u64,
    pub dead_lookup_pad1: [u8; 24],
    pub dead_lookup_dim_states: *mut c_void,
    pub dead_lookup_relid: u32,
    pub dead_lookup_pad2: [u8; 124],
    pub mapped_raw_leaf: c_int,
    pub _pad4: [u8; 4],
    pub mapped_notnull_elem_mask: u64,
    pub mapped_null_elem_mask: u64,
    pub njexpr: c_int,
    pub _pad5: [u8; 4],
    pub jexpr_elem_slot: *mut i8,
    pub _pad6: [u8; 32],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDerivedBase {
    pub rel: *mut c_void,
    pub store: *const CMapF2Store,
    pub leaf: *const c_int,
    pub _pad0: [u8; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreaggStored {
    pub index: *mut c_void,
    pub _pad0: [u8; 312],
    pub att_bloom: u64,
    pub inputs: *const c_void,
    pub _pad1: [u8; 8],
    pub binding: CMapDerivedBase,
    pub granularity: u32,
    pub has_lookup: bool,
    pub _pad2: [u8; 27],
    pub plan_layout: CMapBindLayout,
    pub _pad3: [u8; 2],
    pub rejected: bool,
    pub _pad4: [u8; 61],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreaggPart {
    pub part: *const c_void,
    pub _pad0: [u8; 6],
    pub ncubes: u16,
    pub ngranules: u32,
    pub _pad1: [u8; 20],
    pub cube: [CSiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub _pad2: [u8; 6160],
    pub sec_tag: u16,
    pub _pad3: [u8; 2],
    pub wire_layout: u32,
    pub _pad4: [u8; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDerivedListPart {
    pub _pad0: [u8; 140],
    pub out_attnum: [i16; 2],
    pub _pad1: [u8; 128],
    pub preagg: *const CMapPreaggPart,
    pub _pad2: [u8; 128],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCellCountsHdr {
    pub _pad0: [u8; 6],
    pub ncubes: u16,
    pub ngranules: u32,
    pub _pad1: [u8; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapLazyStored {
    pub oid: u32,
    pub _pad0: [u8; 4],
    pub plan_layout: CMapBindLayout,
    pub implied: *mut c_void,
    pub opened: bool,
    pub _pad1: [u8; 7],
    pub rej_part_gen: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreaggIndexSpec {
    pub granularity: u32,
    pub _pad0: [u8; 8],
    pub plan_ncubes: c_int,
    pub _pad1: [u8; 24],
    pub plan_cube: [CSiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub _pad2: [u8; 6144],
    pub group_leaf: c_int,
    pub _pad3: [u8; 148],
    pub lookup_decl: *const c_void,
    pub _pad4: [u8; 5512],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreaggCubeStats {
    pub bytes: u64,
    pub est_cells: f64,
    pub cell_size: u32,
    pub ndims: u8,
    pub _pad0: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPlanPredQuery {
    pub layout: *const CMapBindLayout,
    pub offer: *const CSiftF2GranOffer,
    pub _pad0: [u8; 8],
    pub preds: *const SiftColPred,
    pub npred: c_int,
    pub _pad1: [u8; 4],
    pub implied: *const c_void,
    pub psets: *mut c_void,
    pub want_kind: c_int,
    pub reject_all_uncovered_without_zones: bool,
    pub _pad2: [u8; 3],
    pub cube_ok: Option<unsafe extern "C" fn(*const CSiftPreaggCubeDesc, *mut c_void) -> bool>,
    pub cube_arg: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCovReq {
    pub preds: *const SiftColPred,
    pub npred: c_int,
    pub _pad0: [u8; 4],
    pub req_leaves: *const c_int,
    pub req_is_str: *const bool,
    pub req_month_inv: *const bool,
    pub nreq: c_int,
    pub range_leaf: c_int,
    pub range_month_aligned: bool,
    pub _pad1: [u8; 3],
    pub month_leaf: c_int,
    pub cal_stride: i64,
    pub cal_date_source: bool,
    pub _pad2: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCostInput {
    pub cube_bytes: f64,
    pub est_cells: f64,
    pub uncovered_rows: f64,
    pub _pad0: [u8; 8],
    pub fallback_work: f64,
    pub cell_size: u32,
    pub ndims: u8,
    pub _pad1: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapFamilyMeta {
    pub _pad0: [u8; 6],
    pub ncubes: u16,
    pub _pad1: [u8; 24],
    pub cube: [[u8; 72]; SIFT_PREAGG_MAX_CUBES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapF2Store {
    pub _pad0: [u8; 136],
    pub schema: *const crate::f2d_storage_ffi::abi_structs::CSiftColSchema,
    pub _pad1: [u8; 36],
    pub ncols: c_int,
    pub _pad2: [u8; 8],
    pub att_first: *const c_int,
    pub leaf_attno: *const i16,
    pub _pad3: [u8; 384],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapColRel {
    pub _pad0: [u8; 8],
    pub schema: *const crate::f2d_storage_ffi::abi_structs::CSiftColSchema,
    pub _pad1: [u8; 688],
    pub first: *const c_int,
    pub _pad2: [u8; 112],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAggExec {
    pub ps: *mut c_void,
    pub _pad0: [u8; 16],
    pub item: *mut *mut c_void,
    pub _pad1: [u8; 16],
    pub map_joined: *mut *mut c_void,
    pub map_resid: *mut *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAggPgIn {
    pub typid: u32,
    pub scale: c_int,
}

const _: () = {
    assert!(size_of::<CMapResidExpr>() == 1304);
    assert!(offset_of!(CMapResidExpr, pg) == 8);
    assert!(offset_of!(CMapResidExpr, src_kind) == 20);
    assert!(offset_of!(CMapResidExpr, pay) == 276);
    assert!(size_of::<CMapUnCol>() == 104);
    assert!(offset_of!(CMapUnCol, member) == 36);
    assert!(offset_of!(CMapUnCol, mask) == 72);
    assert!(size_of::<CMapUnStream>() == 232);
    assert!(offset_of!(CMapUnStream, etype) == 140);
    assert!(size_of::<CMapFilterDim>() == 16);
    assert!(offset_of!(CMapFilterDim, raw_leaf) == 8);
    assert!(size_of::<CMapBindLayout>() == 7304);
    assert!(offset_of!(CMapBindLayout, cube) == 8);
    assert!(size_of::<CMapListBindCtx>() == 72);
    assert!(offset_of!(CMapListBindCtx, mvcc_cache) == 32);
    assert!(offset_of!(CMapListBindCtx, validations) == 56);
    assert!(offset_of!(CMapListBindCtx, validation_mem) == 64);
    assert!(size_of::<CMapTwoExtPlan>() == 6592);
    assert!(offset_of!(CMapTwoExtPlan, mapped_elem_quals) == 5152);
    assert!(offset_of!(CMapTwoExtPlan, mapping_entity_dim) == 5460);
    assert!(offset_of!(CMapTwoExtPlan, lookup_dims) == 5464);
    assert!(offset_of!(CMapTwoExtPlan, dead_left_dim) == 5984);
    assert!(offset_of!(CMapTwoExtPlan, dead_lookup_raw_elem_cols) == 5992 + 360);
    assert!(offset_of!(CMapTwoExtPlan, dead_lookup_dim_states) == 5992 + 392);
    assert!(offset_of!(CMapTwoExtPlan, dead_lookup_relid) == 5992 + 400);
    assert!(offset_of!(CMapTwoExtPlan, mapped_raw_leaf) == 6520);
    assert!(offset_of!(CMapTwoExtPlan, mapped_notnull_elem_mask) == 6528);
    assert!(offset_of!(CMapTwoExtPlan, njexpr) == 6544);
    assert!(offset_of!(CMapTwoExtPlan, jexpr_elem_slot) == 6552);
    assert!(size_of::<CMapDerivedBase>() == 32);
    assert!(offset_of!(CMapDerivedBase, store) == 8);
    assert!(offset_of!(CMapDerivedBase, leaf) == 16);
    assert!(size_of::<CMapPreaggStored>() == 7776);
    assert!(offset_of!(CMapPreaggStored, att_bloom) == 320);
    assert!(offset_of!(CMapPreaggStored, binding) == 344);
    assert!(offset_of!(CMapPreaggStored, granularity) == 376);
    assert!(offset_of!(CMapPreaggStored, has_lookup) == 380);
    assert!(offset_of!(CMapPreaggStored, plan_layout) == 408);
    assert!(offset_of!(CMapPreaggStored, rejected) == 7714);
    assert!(size_of::<CMapPreaggPart>() == 13512);
    assert!(offset_of!(CMapPreaggPart, ncubes) == 14);
    assert!(offset_of!(CMapPreaggPart, ngranules) == 16);
    assert!(offset_of!(CMapPreaggPart, cube) == 40);
    assert!(offset_of!(CMapPreaggPart, sec_tag) == 13496);
    assert!(offset_of!(CMapPreaggPart, wire_layout) == 13500);
    assert!(size_of::<CMapDerivedListPart>() == 408);
    assert!(offset_of!(CMapDerivedListPart, out_attnum) == 140);
    assert!(offset_of!(CMapDerivedListPart, preagg) == 272);
    assert!(size_of::<CMapCellCountsHdr>() == 16);
    assert!(offset_of!(CMapCellCountsHdr, ncubes) == 6);
    assert!(offset_of!(CMapCellCountsHdr, ngranules) == 8);
    assert!(size_of::<CMapLazyStored>() == 7336);
    assert!(offset_of!(CMapLazyStored, plan_layout) == 8);
    assert!(offset_of!(CMapLazyStored, implied) == 7312);
    assert!(offset_of!(CMapLazyStored, opened) == 7320);
    assert!(offset_of!(CMapLazyStored, rej_part_gen) == 7328);
    assert!(size_of::<CMapPreaggIndexSpec>() == 19152);
    assert!(offset_of!(CMapPreaggIndexSpec, plan_ncubes) == 12);
    assert!(offset_of!(CMapPreaggIndexSpec, plan_cube) == 40);
    assert!(offset_of!(CMapPreaggIndexSpec, group_leaf) == 13480);
    assert!(offset_of!(CMapPreaggIndexSpec, lookup_decl) == 13632);
    assert!(size_of::<CMapPreaggCubeStats>() == 24);
    assert!(size_of::<CMapPlanPredQuery>() == 80);
    assert!(offset_of!(CMapPlanPredQuery, preds) == 24);
    assert!(offset_of!(CMapPlanPredQuery, cube_ok) == 64);
    assert!(size_of::<CMapCovReq>() == 72);
    assert!(offset_of!(CMapCovReq, range_month_aligned) == 48);
    assert!(offset_of!(CMapCovReq, cal_stride) == 56);
    assert!(size_of::<CMapCostInput>() == 48);
    assert!(offset_of!(CMapCostInput, fallback_work) == 32);
    assert!(size_of::<CMapFamilyMeta>() == 3488);
    assert!(offset_of!(CMapFamilyMeta, ncubes) == 6);
    assert!(offset_of!(CMapFamilyMeta, cube) == 32);
    assert!(size_of::<CMapF2Store>() == 592);
    assert!(offset_of!(CMapF2Store, schema) == 136);
    assert!(offset_of!(CMapF2Store, ncols) == 180);
    assert!(offset_of!(CMapF2Store, att_first) == 192);
    assert!(offset_of!(CMapF2Store, leaf_attno) == 200);
    assert!(size_of::<CMapColRel>() == 824);
    assert!(offset_of!(CMapColRel, schema) == 8);
    assert!(offset_of!(CMapColRel, first) == 704);
    assert!(size_of::<CMapAggExec>() == 64);
    assert!(offset_of!(CMapAggExec, item) == 24);
    assert!(offset_of!(CMapAggExec, map_joined) == 48);
    assert!(offset_of!(CMapAggExec, map_resid) == 56);
    assert!(size_of::<CMapAggPgIn>() == 8);
};
