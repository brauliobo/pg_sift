use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use core::ffi::{c_int, c_void};
pub use sift_pg_f2_scope::shared::{
    CMapBindLayout, CMapFilterDim, CMapListBindCtx, CMapResidExpr, CMapTwoExtPlan, CMapUnCol,
    CMapUnStream,
};
pub use sift_pg_f2_storage::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDerivedBase {
    pub rel: *mut sift_abi::HostRel,
    pub store: *const CMapF2Store,
    pub leaf: *const c_int,
    pub _pad0: [u8; 8],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreaggStored {
    pub index: *mut sift_abi::HostRel,
    pub _pad0: [u8; 312],
    pub att_bloom: u64,
    pub inputs: *const sift_abi::PgBitmapset,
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
    pub implied: *mut sift_abi::PgBitmapset,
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
#[derive(Copy, Clone, Debug, Default)]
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
    pub implied: *const sift_abi::PgBitmapset,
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
pub struct CMapFamilyMeta {
    pub _pad0: [u8; 6],
    pub ncubes: u16,
    pub _pad1: [u8; 24],
    pub cube: [[u8; 72]; SIFT_PREAGG_MAX_CUBES],
}
sift_pg_base::from_zeros!(CMapFamilyMeta);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapF2Store {
    pub _pad0: [u8; 136],
    pub schema: *const sift_pg_f2_storage::storage::abi::structs::CSiftColSchema,
    pub _pad1: [u8; 36],
    pub ncols: c_int,
    pub _pad2: [u8; 8],
    pub att_first: *const c_int,
    pub leaf_attno: *const i16,
    pub _pad3: [u8; 384],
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
