use super::{CPreaggPart, CSiftPreaggStored, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_PAY, SiftDerivedListPart};
use crate::preagg::dist::CSiftPreaggElemBind;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_f2_agg::bound_agg::BoundAgg;
use sift_f2_agg::shared_f2_agg_abi_types::{CMapAttrKey, CMapReqBind, CMapReqLeaf};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::shared::{CPreaggKeyDict, CSiftPreaggScopeBind, F2_XELEM_COLS, MAP_REQ_CAP};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
/// How the predicates of a query apply to the cells of a part (`SiftPreaggPredBind`, `src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPredBind {
    pub implied: *const sift_abi::PgBitmapset,
    pub nf_dim: c_int,
    pub nf_want: u8,
    pub pred_nf_dim: *mut c_int,
    pub pred_nf_want: *mut u8,
    pub pred_class: *mut u8,
    pub pred_zones: *mut *const SiftZone,
    pub pred_zones_done: *mut bool,
    pub range_zones: *const SiftZone,
    pub range_zones_done: bool,
    pub exc: *const c_void,
    pub nexc: c_int,
}
sift_pg_base::from_zeros!(CSiftPreaggPredBind);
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
/// The bound aggregates of a cube, in the memory context of its binding.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BoundAggs {
    aggs: *const BoundAgg,
    n: usize,
}
impl BoundAggs {
    pub(crate) const EMPTY: Self = Self { aggs: ptr::null(), n: 0 };
    /// # Safety
    /// Nobody reads the result or a copy of it after `cx` is reset or deleted.
    pub(crate) unsafe fn copy_in(cx: McxtRef<'_>, aggs: &[BoundAgg]) -> Result<Self, SiftError> {
        let aggs = cx.alloc_slice(aggs)?;
        Ok(Self { aggs: aggs.as_ptr(), n: aggs.len() })
    }
    pub(crate) fn as_slice(&self) -> &[BoundAgg] {
        // SAFETY: `copy_in` stored `n` aggregates, which nobody writes, and its caller promises that they are still there.
        unsafe { opt_slice(self.aggs, self.n) }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapBind {
    pub usable: bool,
    pub has_dist: bool,
    pub is_per_fact: bool,
    pub key_eq_exact: bool,
    pub key_eq_code: i32,
    pub pp: *const CPreaggPart,
    pub derived: *mut SiftDerivedListPart,
    pub stored: *mut CSiftPreaggStored,
    pub stored_idx: c_int,
    pub record: *const SiftDerivedRecord,
    pub cube: c_int,
    pub nn_dim: c_int,
    pub nn_meas: c_int,
    pub scope: CSiftPreaggScopeBind,
    pub key_dim: c_int,
    pub cdim: [c_int; F2_XELEM_COLS],
    pub aggs: BoundAggs,
    pub dist_zones: *mut Option<core::ptr::NonNull<SiftZone>>,
    pub dist_zones_done: *mut bool,
    pub pbind: CSiftPreaggPredBind,
    pub eb: CSiftPreaggElemBind,
    pub db: CMapDimBind,
    pub bcol: c_int,
    pub bin_direct: bool,
    pub where_bin_mask: u8,
    pub enum_direct: bool,
    pub enum_where: bool,
    pub enum_nn: bool,
    pub enum_group_col: c_int,
    pub enum_dict: *const c_void,
    pub enum_where_hash: u64,
    pub dict: [CPreaggKeyDict; crate::preagg::elem_month::SIFT_PREAGG_MAX_DIMS],
    pub ddict: [CPreaggKeyDict; crate::consts::SIFT_PREAGG_MAX_DIST],
    pub cd_att_bloom: u64,
    pub cd_inputs: *const sift_abi::PgBitmapset,
}
sift_pg_base::from_zeros!(CMapBind);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapStoredPartCache {
    pub stored: *mut CSiftPreaggStored,
    pub cx: *mut sift_abi::HostMemCtx,
    pub derived_gen: u64,
    pub rec: SiftDerivedRecord,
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
    pub derived: *mut SiftDerivedListPart,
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
pub struct CMapDimBind {
    pub req: [CMapReqBind; MAP_REQ_CAP],
    pub req_zones: *mut *const SiftZone,
    pub req_zones_done: *mut bool,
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
    pub lvec: [CSiftVec; SIFT_STAR_MAX_PAY],
    pub lvalid: [*mut u64; SIFT_STAR_MAX_PAY],
    pub kdim: c_int,
    pub kdim_elem_key: c_int,
    pub kdim_attr_key: c_int,
    pub kdim_req: c_int,
    pub kdim_row: u32,
    pub kdim_pay_used: u32,
    pub kvec: [CSiftVec; SIFT_STAR_MAX_PAY],
    pub kvalid: [*mut u64; SIFT_STAR_MAX_PAY],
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
    pub month_const_iv: sift_pg_agg_abi::exec_unnest_leaf::CPgInterval,
    pub shift_data: *mut i64,
    pub shift_valid: *mut u64,
    pub shift_vec: CSiftVec,
    pub njexpr: c_int,
    pub jexpr: [CMapJExpr; SIFT_AGG_MAX_KEYS],
    pub key_jexpr: [c_int; SIFT_AGG_MAX_KEYS],
    pub nresid: c_int,
    pub _pad_resid0: [u8; 4],
    pub resid: [CMapResidExpr; SIFT_AGG_MAX_KEYS],
    pub resid_uses_elem0: bool,
    pub has_ldim_derive: bool,
    pub derive_on: [bool; 64],
    pub _pad_end: [u8; 6],
}
sift_pg_base::from_zeros!(CMapResidExpr);
