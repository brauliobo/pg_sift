use super::*;
pub const INT4_LESS_OP: u32 = 97;
pub const SIFT_MEM_GEN_BLOCK: usize = 65536;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggDictPred {
    pub node: *const sift_abi::PgNode,
    pub attno: i16,
    pub typid: u32,
    pub typmod: i32,
    pub collid: u32,
    pub leaf: c_int,
}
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
    pub cube: [CSiftPreaggCubeDesc; crate::consts::SIFT_PREAGG_MAX_CUBES],
}
sift_pg_base::from_zeros!(CMapBindLayout);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapListBindCtx {
    pub u: *mut c_void,
    pub ext: *mut c_void,
    pub cache_cx: *mut sift_abi::HostMemCtx,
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
sift_pg_base::from_zeros!(CMapTwoExtPlan);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapReqLeaf {
    pub raw_leaf: c_int,
    pub is_str: bool,
    pub month_inv: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapReqBind {
    pub dim: c_int,
    pub phys_leaf: c_int,
    pub is_month: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAttrKey {
    pub req_idx: c_int,
    pub slot: c_int,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDimBind {
    pub req: [CMapReqBind; MAP_REQ_CAP],
    pub req_zones: *mut *const SiftZone,
    pub req_zones_done: *mut bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreaggVqual {
    pub always_true: bool,
    pub _pad0: [u8; 11],
    pub leaf: c_int,
    pub _pad0b: [u8; 8],
    pub excl: [SiftColPred; 32],
    pub nexcl: c_int,
    pub _pad1: [u8; 4],
    pub dpred: [SiftColPred; 32],
    pub ndpred: c_int,
    pub nspans: c_int,
    pub lo: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub hi: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMapElemBind {
    pub pred_dim: *mut c_int,
    pub excl_dim: [c_int; 32],
    pub dpred_dim: [c_int; 32],
    pub _pad0: [u8; 16],
    pub vq: *const CMapPreaggVqual,
    pub _pad1: [u8; 8],
    pub vq_zones: *const SiftZone,
    pub _pad2: [u8; 4],
    pub vq_month_dim: c_int,
    pub range_month_dim: c_int,
    pub range_day_only: bool,
    pub _pad3: [u8; 3],
    pub month_key_dim: c_int,
    pub _pad3b: [u8; 4],
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub _pad4a: [u8; 27],
    pub nfdims: c_int,
    pub fdim_cube: [c_int; 16],
    pub _pad4b: [u8; 4],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPredBind {
    pub implied: *const c_void,
    pub nf_dim: c_int,
    pub nf_want: u8,
    pub _pad1a: [u8; 27],
    pub pred_zones: *mut *const SiftZone,
    pub pred_zones_done: *mut bool,
    pub _pad1b: [u8; 16],
    pub exc: *const c_void,
    pub nexc: c_int,
    pub _pad2: [u8; 4],
}
sift_pg_base::from_zeros!(CMapPredBind);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapBind {
    pub usable: bool,
    pub has_dist: bool,
    pub is_per_fact: bool,
    pub key_eq_exact: bool,
    pub key_eq_code: i32,
    pub pp: *const u8,
    pub derived: *mut c_void,
    pub stored: *mut c_void,
    pub stored_idx: c_int,
    pub record: *const crate::f2::preagg::derived::abi::SiftDerivedRecord,
    pub cube: c_int,
    pub nn_dim: c_int,
    pub nn_meas: c_int,
    pub scope: CSiftPreaggScopeBind,
    pub key_dim: c_int,
    pub cdim: [c_int; F2_XELEM_COLS],
    pub meas: *mut c_int,
    pub dist_mode: *mut u8,
    pub dist: *mut c_int,
    pub dist_str: *mut bool,
    pub dist_nn_meas: *mut c_int,
    pub dist_zones: *mut *const SiftZone,
    pub dist_zones_done: *mut bool,
    pub pbind: CMapPredBind,
    pub eb: CMapElemBind,
    pub db: CMapDimBind,
    pub bcol: c_int,
    pub bin_direct: bool,
    pub where_bin_mask: u8,
    pub bin_mask: *mut u8,
    pub enum_direct: bool,
    pub enum_where: bool,
    pub enum_nn: bool,
    pub enum_group_col: c_int,
    pub enum_dict: *const c_void,
    pub enum_where_hash: u64,
    pub enum_hash: *mut u64,
    pub dict: [CPreaggKeyDict; crate::consts::SIFT_PREAGG_MAX_DIMS],
    pub ddict: [CPreaggKeyDict; crate::consts::SIFT_PREAGG_MAX_DIST],
    pub cd_att_bloom: u64,
    pub cd_inputs: *const sift_abi::PgBitmapset,
}
sift_pg_base::from_zeros!(CMapBind);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapStoredPartCache {
    pub stored: *mut c_void,
    pub cx: *mut sift_abi::HostMemCtx,
    pub derived_gen: u64,
    pub rec: crate::f2::preagg::derived::abi::SiftDerivedRecord,
    pub pb: CMapBind,
    pub usable: bool,
    pub has_budget_rej: bool,
    pub rej_part_nbytes: u64,
    pub rej_wlen: u64,
    pub rej_work: f64,
    pub rej_time_frac: f64,
    pub rej_bound_mask: u16,
    pub rej_all_blocks: bool,
    pub rej_has_dist: bool,
    pub part_gen_cached: u64,
    pub part: *const c_void,
    pub derived: *mut c_void,
    pub counts: *mut c_void,
    pub rej_cube: c_int,
    pub _pad_re: [u8; 4],
    pub row_elems_gen: u64,
    pub row_elems: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapJExpr {
    pub is_jexpr: bool,
    pub owned: bool,
    pub idx: c_int,
    pub pg: *mut c_void,
    pub nin: c_int,
    pub src_kind: [u8; 256],
    pub pay: [c_int; 256],
    pub out_vec: CSiftVec,
    pub _pad_out: [u8; 520],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDimCtx {
    pub ldim: c_int,
    pub ldim_req: c_int,
    pub ldim_has_bounds: bool,
    pub ldim_min: i64,
    pub ldim_max: i64,
    pub ldim_nkeys: u32,
    pub has_mem_filter: bool,
    pub mem_leaf: c_int,
    pub mem_in_pred: c_int,
    pub mem_has_bounds: bool,
    pub mem_min: i64,
    pub mem_max: i64,
    pub mem_nkeys: u32,
    pub mem_in_vals: *mut i64,
    pub mem_in_nvals: u32,
    pub ldim_row: u32,
    pub ldim_pay_used: u32,
    pub lvec: [CSiftVec; sift_pg_base::abi::consts_shared::SIFT_STAR_MAX_PAY],
    pub lvalid: [*mut u64; sift_pg_base::abi::consts_shared::SIFT_STAR_MAX_PAY],
    pub kdim: c_int,
    pub kdim_elem_key: c_int,
    pub kdim_attr_key: c_int,
    pub kdim_req: c_int,
    pub kdim_row: u32,
    pub kdim_pay_used: u32,
    pub kvec: [CSiftVec; sift_pg_base::abi::consts_shared::SIFT_STAR_MAX_PAY],
    pub kvalid: [*mut u64; sift_pg_base::abi::consts_shared::SIFT_STAR_MAX_PAY],
    pub nreq: c_int,
    pub req: [CMapReqLeaf; MAP_REQ_CAP],
    pub nattr: c_int,
    pub attr: [CMapAttrKey; MAP_REQ_CAP],
    pub month_shifted: bool,
    pub month_in_jexpr: bool,
    pub month_unit: u32,
    pub month_derive_idx: c_int,
    pub month_jexpr_idx: c_int,
    pub month_date_slot: c_int,
    pub month_iv_pay: c_int,
    pub month_const_iv: [u8; 16],
    pub shift_data: *mut i64,
    pub shift_valid: *mut u64,
    pub shift_vec: CSiftVec,
    pub njexpr: c_int,
    pub jexpr: [CMapJExpr; crate::consts::SIFT_AGG_MAX_KEYS],
    pub key_jexpr: [c_int; crate::consts::SIFT_AGG_MAX_KEYS],
    pub nresid: c_int,
    pub _pad_resid0: [u8; 4],
    pub resid: [CMapResidExpr; crate::consts::SIFT_AGG_MAX_KEYS],
    pub resid_uses_elem0: bool,
    pub has_ldim_derive: bool,
    pub derive_on: [bool; 64],
    pub _pad_end: [u8; 6],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapUnEmit {
    pub _pad0: [u8; 16],
    pub pipe: *mut CMapAggPipe,
    pub _pad1: [u8; 8],
    pub obs: *mut CSiftBatchSel,
    pub ncols: c_int,
    pub nel: c_int,
    pub _pad2: [u8; 24],
    pub eused: *const bool,
    pub _pad3: [u8; 40],
    pub pgslot: *const *const c_int,
    pub _pad3b: [u8; 16],
    pub out: *mut *mut CSiftVec,
    pub out_valid: *mut *mut u64,
    pub _pad4: [u8; 8],
    pub out_data: *mut *mut c_void,
    pub outv: *mut CSiftVec,
    pub _pad5: [u8; 8],
    pub eidx: *mut u32,
    pub _pad6: [u8; 16],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapAggPipe {
    pub _pad0: [u8; 8],
    pub group: *mut c_void,
    pub sink: *const c_void,
    pub _pad0b: [u8; 8],
    pub rows: *mut c_void,
    pub _pad1: [u8; 16],
    pub dim: [*const c_void; 16],
    pub found: [*const c_void; 16],
    pub _pad1b: [u8; 64],
    pub nparts: [u32; 16],
    pub _pad1c: [u8; 68],
    pub fslot: [[c_int; 8]; 16],
    pub _pad2a: [u8; 1156],
    pub r#type: *const u32,
    pub typlen: *const i16,
    pub typbyval: *const bool,
    pub _pad2b: [u8; 8],
    pub rslot: [c_int; 16],
    pub _pad2c: [u8; 64],
    pub key_slot: *const c_int,
    pub arg_slot: *const c_int,
    pub _pad3: [u8; 368],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPullSpec {
    pub _pad0: [u8; 48],
    pub npred: c_int,
    pub pred: *const SiftColPred,
    pub _pad1: [u8; 64],
    pub router: *const c_void,
    pub _pad2: [u8; 32],
}
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CMapUnRun {
    pub _pad0: [u8; 8],
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub host: *mut c_void,
    pub table: bool,
    pub _pad1: [u8; 7],
    pub stats: *mut CSiftAggScanStats,
    pub vet_heap: *mut c_void,
    pub vet_rest: [u8; 72],
    pub vis: [u8; 152],
    pub _pad2a: [u8; 16],
    pub star: *mut c_void,
    pub _pad2b: [u8; 80],
    pub pipe: *mut CMapAggPipe,
    pub _pad3a: [u8; 8888],
    pub ncols: c_int,
    pub _pad3b: [u8; 4],
    pub cols: *mut CMapUnCol,
    pub _pad3c: [u8; 4],
    pub nel: c_int,
    pub _pad4a: [u8; 24],
    pub st: [CMapUnStream; 4],
    pub _pad4b: [u8; 2114],
    pub where_preds: bool,
    pub where_empty: bool,
    pub _pad4c: [u8; 4],
    pub vqual_exact: *mut c_void,
    pub _pad4d: [u8; 2144],
    pub eev: *mut sift_abi::handles::SiftAggElemEval,
    pub _pad4e: [u8; 28528],
    pub em: CMapUnEmit,
    pub _pad5: [u8; 40],
    pub ps: CMapPullSpec,
    pub _pad6: [u8; 3328],
    pub budget: *mut c_void,
    pub _pad7a: [u8; 2320],
    pub scope_col: c_int,
    pub _pad7b: [u8; 132],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPreagg {
    pub u: *mut CMapUnRun,
    pub stored_granules: bool,
    pub spec: *const CSiftAggSpec,
    pub dims: u64,
    pub fonly: u64,
    pub eev: *mut sift_abi::handles::SiftAggElemEval,
    pub mapped_eev: *mut sift_abi::handles::SiftAggElemEval,
    pub mapped_eev_cols: u64,
    pub list_ext: *mut CMapTwoExtPlan,
    pub list_bind: CMapListBindCtx,
    pub validation_mem: [u8; 112],
    pub cur_derived: *mut c_void,
    pub layout_mapped: bool,
    pub _pad0a: u8,
    pub layout_outputs: [i16; 2],
    pub _pad0b: [u8; 2],
    pub nn_col: c_int,
    pub has_count_rows: bool,
    pub rows_tag: u64,
    pub range_dim: c_int,
    pub range_leaf: c_int,
    pub month_key_idx: c_int,
    pub month_leaf: c_int,
    pub fdims: [CMapFilterDim; 16],
    pub nfdims: c_int,
    pub _pad1a: [u8; 4],
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub use_vq_cells: bool,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub const_month: i64,
    pub has_period_row: bool,
    pub period_row: u32,
    pub scope_mult: u32,
    pub rpay: [c_int; crate::consts::SIFT_AGG_MAX_KEYS],
    pub dist_rpay: [c_int; crate::consts::SIFT_AGG_MAX_KEYS],
    pub _pad2: [u8; 4],
    pub rvec: [CSiftVec; crate::consts::SIFT_AGG_MAX_KEYS],
    pub rvalid: [*mut u64; crate::consts::SIFT_AGG_MAX_KEYS],
    pub keyvec: *mut *mut CSiftVec,
    pub argvec: *mut *mut CSiftVec,
    pub psets: *mut c_void,
    pub match_rows: *mut u32,
    pub match_cap: u32,
    pub ev: [CSiftVec; F2_XELEM_COLS],
    pub dv: CSiftVec,
    pub dvals: *mut i64,
    pub dist_aggs: *mut c_int,
    pub dist_seen: *mut bool,
    pub dvals_cap: u32,
    pub keep: [u64; sift_vec::types::VEC_WORDS + 1],
    pub acc: *mut sift_pg_base::abi::sift_types::CAggAcc,
    pub pcx: *mut c_void,
    pub bcx: *mut sift_abi::HostMemCtx,
    pub payload_cx: *mut sift_abi::HostMemCtx,
    pub gcx: *mut c_void,
    pub part_gen: u64,
    pub part_bound: bool,
    pub part_exc_loaded: bool,
    pub _pad_zc: [u8; 6],
    pub zone_cache: [*const SiftZone; 2],
    pub zone_cache_leaf: [c_int; 2],
    pub zone_cache_loaded: [bool; 2],
    pub bound: bool,
    pub emb_checked: bool,
    pub emb_unusable: bool,
    pub preds_checked: bool,
    pub _pad3a: [u8; 2],
    pub dict_gen: u64,
    pub bound_record: crate::f2::preagg::derived::abi::SiftDerivedRecord,
    pub layout: CMapBindLayout,
    pub part_preds: CMapPredBind,
    pub pb: CMapBind,
    pub part_cache: *mut CMapStoredPartCache,
    pub part_cache_n: c_int,
    pub cur_cache: *mut CMapStoredPartCache,
    pub members_read: u64,
    pub member_rows_read: u64,
    pub stored: *mut c_void,
    pub lazy_stored: *mut c_void,
    pub stored_rejected_mask: u64,
    pub part_rejected_mask: u64,
    pub permanent_no_cube: bool,
    pub part_no_cube: bool,
    pub dim_ctx: CMapDimCtx,
    pub req_const_null: [bool; MAP_REQ_CAP],
    pub req_const_val: [i64; MAP_REQ_CAP],
    pub span_lo: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub span_hi: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub misses: [u8; 200],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedBase {
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut c_void,
    pub leaf: *mut i16,
    pub required: *mut sift_abi::PgBitmapset,
}
impl Default for CSiftDerivedBase {
    fn default() -> Self {
        Self {
            rel: core::ptr::null_mut(),
            store: core::ptr::null_mut(),
            leaf: core::ptr::null_mut(),
            required: core::ptr::null_mut(),
        }
    }
}
/// C-ABI mirror of `SiftPreaggStored` (`src/col/f2/journal.h`, 7776 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggStored {
    pub index: *mut sift_abi::HostRel,
    pub heap: *mut sift_abi::HostRel,
    pub ledger: crate::f2::preagg::derived::abi::SiftDerivedLedger,
    pub cursor: *mut c_void,
    pub att_bloom: u64,
    pub inputs: *const sift_abi::PgBitmapset,
    pub live: bool,
    pub _pad0: [u8; 7],
    pub binding: CSiftDerivedBase,
    pub granularity: u32,
    pub has_lookup: bool,
    pub ndims: u8,
    pub _pad1: [u8; 2],
    pub cell_size: u32,
    pub _pad2: u32,
    pub derived_bytes: u64,
    pub nblocks: u32,
    pub _pad3: u32,
    pub plan_layout: CSiftPreaggBindLayout,
    pub guarded: bool,
    pub scanned: bool,
    pub rejected: bool,
    pub ledger_loaded: bool,
    pub ledger_ready: bool,
    pub open_noted: bool,
    pub attached: bool,
    pub _pad4: u8,
    pub open_cx: *mut sift_abi::HostMemCtx,
    pub dv_cx: *mut sift_abi::HostMemCtx,
    pub dv: *const c_void,
    pub dv_part_gen: u64,
    pub cd_cx: *mut sift_abi::HostMemCtx,
    pub cd: *const c_void,
    pub cd_part_gen: u64,
}
sift_pg_base::from_zeros!(CSiftPreaggStored);
/// C-ABI mirror of `SiftStoreQuals` (`src/col/f2/scan/int.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStoreQuals {
    pub keys: *mut sift_abi::handles::ScanKeyData,
    pub nkeys: c_int,
    pub _pad0: u32,
    pub preds: *mut SiftColPred,
    pub npreds: c_int,
    pub possible: bool,
    pub recheck: bool,
    pub _pad1: [u8; 2],
    pub cx: *mut sift_abi::HostMemCtx,
    pub nrt: c_int,
    pub _pad2: u32,
    pub rt: *mut c_void,
}
sift_pg_base::from_zeros!(CSiftStoreQuals);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggVisibleParts {
    pub clean: *mut *const SiftPartDesc,
    pub cd_bloom: *mut u64,
    pub nclean: c_int,
    pub nparts: c_int,
}
sift_pg_base::from_zeros!(CSiftPreaggVisibleParts);
/// C-ABI mirror of `SiftPreaggVqual` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggVqual {
    pub always_true: bool,
    pub key_absent: bool,
    pub vartype: u32,
    pub attno: c_int,
    pub leaf: c_int,
    pub absent_zones: *mut sift_abi::PgList,
    pub excl: [SiftColPred; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub nexcl: c_int,
    pub dpred: [CSiftPreaggDictPred; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub ndpred: c_int,
    pub nspans: c_int,
    pub lo: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub hi: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
}
pub use sift_pg_f2_storage::host::{CSiftF2GranOffer, CSiftPartDescHead};
/// C-ABI mirror of `SiftKeyDict` (`src/agg/gen/gen.h`).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct CPreaggKeyDict {
    pub d: sift_pg_base::abi::sift_types::SiftGranuleDict,
    pub gen_id: u64,
}
sift_pg_base::from_zeros!(CPreaggKeyDict);
impl CPreaggKeyDict {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            d: sift_pg_base::abi::sift_types::SiftGranuleDict {
                n: 0,
                off: ptr::null(),
                bytes: ptr::null(),
                part: false,
                gcx_gen: 0,
            },
            gen_id: 0,
        }
    }
}
/// C-ABI mirror of `SiftPreaggScopeBind` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggScopeBind {
    pub mode: u32,
    pub scope_dim: c_int,
    pub weights: *const c_void,
}
/// C-ABI mirror of `SiftPreaggBindLayout` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggBindLayout {
    pub ncubes: c_int,
    pub cube: [CSiftPreaggCubeDesc; crate::consts::SIFT_PREAGG_MAX_CUBES],
}
/// C-ABI mirror of `UnDictPairSlot` (`src/col/f2/agg/unnest/dict_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnDictPairSlot {
    pub attr_val: u64,
    pub dict_code: u32,
    pub dim_row: u32,
    pub multi: u8,
    pub used: u8,
}
pub use self::CPreaggKeyDict as CSiftKeyDict;
