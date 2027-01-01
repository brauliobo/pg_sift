pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_cells_agg_info, sift_f2e_pg_cells_cond_lookup, sift_f2e_pg_cells_ensure_fold_bufs,
    sift_f2e_pg_cells_f64_sum_acc, sift_f2e_pg_cells_kb_bin_key, sift_f2e_pg_cells_line_acc,
    sift_f2e_pg_cells_scope_mult_scale, sift_f2e_pg_cells_scope_scale, sift_f2e_pg_cells_star_dim_info,
    sift_f2e_pg_cells_star_expand_all, sift_f2e_pg_cells_star_open,
};
use sift_pg_f2_storage::host::SiftPreaggSketchRef;
use view::{PreaggCells, StoredCell};
mod acc;
mod fold;
pub mod view;
use crate::preagg::dist::bind::sift_agg_preagg_cell_month;
use crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::preagg::filter::SiftPreaggFcols;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::preagg::soa::fold::sift_agg_preagg_fold_soa;
pub(crate) use acc::{put_image, sift_agg_preagg_try_meas_acc, try_meas_acc_inner};
use core::ffi::{c_int, c_void};
use core::mem::size_of;

pub(crate) use fold::*;
use sift_abi::agg::{SAGG_AVG, SAGG_C_F64, SAGG_COUNT_STAR, SAGG_SUM};
use sift_abi::format::{SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG};
use sift_abi::pg::UUIDOID;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec};
use sift_vec::VEC_WORDS;
const ASRC_ROWS: u32 = 0;
use crate::consts::{
    ASRC_COND_STREAM, ASRC_DIM, ASRC_DIM_DIST, ASRC_DIST, ASRC_HLL, ASRC_MEAS, SIFT_PDIM_DATE_MONTH, SIFT_PDIST_EMPTY,
    SIFT_PDIST_MODE_MASK, SIFT_PDIST_OVERFLOW, SIFT_PSCOPE_NONE, SIFT_STAR_MAX_DIMS,
};
use sift_pg_base::abi::consts::{AGGGEN_INIT, SAGG_J_RANGE_SMALL, SIFT_STAR_MAX_KEYS};
use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_DIST_BM_BITS;
/// C-ABI mirror of `SiftPreaggMeasure` (`src/col/f2/preagg/v2.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftPreaggMeasure {
    pub count_nonnull: u64,
    pub flags: u32,
    pub scale_or_special: u32,
    pub u: CSiftPreaggMeasureU,
}
impl core::fmt::Debug for CSiftPreaggMeasure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CSiftPreaggMeasure")
            .field("count_nonnull", &self.count_nonnull)
            .field("flags", &self.flags)
            .finish()
    }
}
#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftPreaggMeasureU {
    pub i: CSiftPreaggMeasI,
    pub f: CSiftPreaggMeasF,
}
impl core::fmt::Debug for CSiftPreaggMeasureU {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CSiftPreaggMeasureU")
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggMeasI {
    pub sum_lo: i64,
    pub sum_hi: i64,
    pub min_i: i64,
    pub max_i: i64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggMeasF {
    pub sum_hi: f64,
    pub sum_lo: f64,
    pub min_f: f64,
    pub max_f: f64,
}
const _: () = assert!(size_of::<CSiftPreaggMeasure>() == 48);
const _: () = assert!(size_of::<CSiftPreaggGroupHdr>() == 144);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggCellsView {
    pub spec: *const c_void,
    pub group: *mut c_void,
    pub fc: *mut SiftPreaggFcols,
    pub star: *const c_void,
    pub cd: *const CSiftPreaggCubeDesc,
    pub naggs: c_int,
    pub nkeys: c_int,
    pub has_ext: bool,
    pub ext_ndims: c_int,
    pub has_dist: bool,
    pub eval_fclause_mask: u64,
    pub scope_mode: u32,
    pub key_dim: *const c_int,
    pub key_scale: *const c_int,
    pub key_type: *const u32,
    pub dict: *const CSiftKeyDict,
    pub dist_dict: *const CSiftKeyDict,
    pub kb_n: *mut c_int,
    pub kb_vec: *mut CSiftVec,
    pub kb_vp: *mut *mut CSiftVec,
    pub kb_data: *const *mut c_void,
    pub kb_valid: *mut [u64; VEC_WORDS],
    pub kb_any_null: *mut bool,
    pub dvec: *mut CSiftVec,
    pub ddata: *mut c_void,
    pub scratch: *mut i64,
    pub bin_out: [*mut i64; sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS],
}
impl CPreaggCellsView {
    pub(crate) unsafe fn new(
        state: &sift_abi::handles::SiftAggPreagg,
        pb: &crate::preagg::core::abi::CPartBind,
    ) -> Self {
        unsafe {
            let raw = state.as_ptr().cast::<crate::preagg::core::abi::CSiftAggPreagg>();
            let pa = &*raw;
            let plan = &*pa.spec;
            let kb = pa.kb.cast::<crate::preagg::core::abi::CKeyBatch>();
            Self {
                spec: pa.spec.cast(),
                group: pa.group,
                fc: pa.fc.cast(),
                star: pa.star,
                cd: &(*pb.pp).cube[pb.cube as usize],
                naggs: plan.calls.count(),
                nkeys: plan.keys.count(),
                has_ext: !plan.ext.is_null(),
                ext_ndims: plan.ext.as_ref().map_or(0, |e| e.ndims as i32),
                has_dist: pb.has_dist,
                eval_fclause_mask: pb.eval_fclause_mask,
                scope_mode: pb.scope.mode,
                key_dim: pb.key_dim.as_ptr(),
                key_scale: pb.key_scale.as_ptr(),
                key_type: pa.key_type.as_ptr(),
                dict: pb.dict.as_ptr(),
                dist_dict: pb.dist_dict,
                kb_n: &raw mut (*kb).n,
                kb_vec: (&raw mut (*kb).vec).cast(),
                kb_vp: (&raw mut (*kb).vp).cast(),
                kb_data: (&raw const (*kb).data).cast(),
                kb_valid: (&raw mut (*kb).valid).cast(),
                kb_any_null: (&raw mut (*kb).any_null).cast(),
                dvec: &raw mut (*raw).dvec,
                ddata: pa.ddata,
                scratch: pa.scratch,
                bin_out: pa.bin_out,
            }
        }
    }
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CCellsAggInfo {
    pub src: u32,
    pub idx: c_int,
    pub dist_kind: u8,
    pub linear: bool,
    pub agg_kind: u32,
    pub arg_typid: u32,
    pub arg_scale: c_int,
    pub arg_class: u32,
}
use crate::preagg::core::pred::sift_agg_preagg_cell_passes;
use sift_pg_f2_scope::preagg::api::am::sift_preagg_dist_values;
#[inline]
fn f8_quiet(nan: f64) -> f64 {
    f64::from_bits(nan.to_bits() | 0x0008_0000_0000_0000)
}
#[inline]
fn f8_inf_nan() -> f64 {
    core::hint::black_box(f64::INFINITY) - core::hint::black_box(f64::INFINITY)
}
#[inline]
fn pm_nan(pm: &CSiftPreaggMeasure) -> f64 {
    let sh = unsafe { pm.u.f.sum_hi };
    if sh.is_nan() { sh } else { f64::NAN }
}
#[inline]
fn pm_nan_sum(pm: &CSiftPreaggMeasure) -> f64 {
    let (sl, fallback) = unsafe { (pm.u.f.sum_lo, pm_nan(pm)) };
    let nan = if sl.is_nan() { sl } else { fallback };
    if pm.count_nonnull == 1 { nan } else { f8_quiet(nan) }
}
#[inline]
fn pm_nan_avg(pm: &CSiftPreaggMeasure) -> f64 {
    let (mf, fallback) = unsafe { (pm.u.f.max_f, pm_nan_sum(pm)) };
    f8_quiet(if mf.is_nan() { mf } else { fallback })
}
#[inline]
fn preagg_dict_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32
}
#[inline]
pub fn dict_code(key: i64, d: &CSiftGranuleDict) -> Result<u32, SiftError> {
    u32::try_from(key).ok().filter(|&code| code < d.n).ok_or_else(code_past_dictionary)
}
#[cold]
pub(crate) fn code_past_dictionary() -> SiftError {
    SiftError::corrupt_data("sift: a dictionary code is past its dictionary")
}
