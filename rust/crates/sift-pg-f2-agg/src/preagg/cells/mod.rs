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

use crate::consts::{
    ASRC_COND_STREAM, ASRC_DIM, ASRC_DIM_DIST, ASRC_DIST, ASRC_HLL, ASRC_MEAS, SIFT_PDIM_DATE_MONTH, SIFT_PDIST_EMPTY,
    SIFT_PDIST_MODE_MASK, SIFT_PDIST_OVERFLOW, SIFT_PSCOPE_NONE, SIFT_STAR_MAX_DIMS,
};
pub(crate) use fold::*;
use sift_abi::agg::{SAGG_AVG, SAGG_C_F64, SAGG_COUNT_STAR, SAGG_SUM};
use sift_abi::format::{SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG};
use sift_abi::pg::UUIDOID;
use sift_f2_agg::preagg::core_bind::ASRC_ROWS;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec};
use sift_pg_base::abi::consts::{AGGGEN_INIT, SAGG_J_RANGE_SMALL, SIFT_STAR_MAX_KEYS};
use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_DIST_BM_BITS;
use sift_vec::VEC_WORDS;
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
impl CSiftPreaggMeasure {
    #[inline]
    pub(crate) fn as_int(&self) -> CSiftPreaggMeasI {
        // SAFETY: `CSiftPreaggMeasI` is all `i64`s; every bit pattern is valid.
        unsafe { self.u.i }
    }
    #[inline]
    pub(crate) fn as_float(&self) -> CSiftPreaggMeasF {
        // SAFETY: `CSiftPreaggMeasF` is all `f64`s; every bit pattern is valid.
        unsafe { self.u.f }
    }
}
const _: () = assert!(size_of::<CSiftPreaggMeasure>() == 48);
const _: () = assert!(size_of::<CSiftPreaggGroupHdr>() == 144);
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;

pub(crate) struct CellFold<'a> {
    pub(super) spec: &'a CSiftAggSpec,
    pub(super) group: *mut c_void,
    pub(super) fc: *mut SiftPreaggFcols,
    pub(super) cd: &'a CSiftPreaggCubeDesc,
    pub(super) naggs: c_int,
    pub(super) has_ext: bool,
    pub(super) has_dist: bool,
    pub(super) eval_fclause_mask: u64,
    pub(super) scope_mode: u32,
    pub(super) key_dim: &'a [c_int],
    pub(super) key_scale: &'a [c_int],
    pub(super) key_type: &'a [u32],
    pub(super) dict: &'a [CSiftKeyDict],
    dist_dict: &'a [CSiftKeyDict],
    pub(super) kb_n: &'a mut c_int,
    pub(super) kb_vec: &'a mut [CSiftVec],
    pub(super) kb_vp: &'a mut [*mut CSiftVec],
    pub(super) kb_data: &'a [*mut u8],
    pub(super) kb_valid: &'a mut [[u64; VEC_WORDS]],
    pub(super) kb_any_null: &'a mut [bool],
    pub(super) dvec: &'a mut CSiftVec,
    pub(super) ddata: *mut c_void,
    pub(super) scratch: &'a mut [i64],
    pub(super) bin_out: [*mut i64; sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS],
}
impl<'a> CellFold<'a> {
    fn distinct_dict(&self, ai: &CCellsAggInfo, j: c_int) -> &CSiftKeyDict {
        if ai.src == ASRC_DIM_DIST { &self.dict[ai.idx as usize] } else { &self.dist_dict[j as usize] }
    }

    fn new(state: &'a sift_abi::handles::SiftAggPreagg, pb: &'a crate::preagg::core::abi::CPartBind) -> Self {
        unsafe {
            let raw = state.as_ptr().cast::<crate::preagg::core::abi::CSiftAggPreagg>();
            let pa = &mut *raw;
            let plan = &*pa.spec;
            let kb = &mut *pa.kb.cast::<crate::preagg::core::abi::CKeyBatch>();
            let nkeys = plan.keys.len();
            Self {
                spec: plan,
                group: pa.group,
                fc: pa.fc.cast(),
                cd: &(*pb.pp).cube[pb.cube as usize],
                naggs: plan.calls.count(),
                has_ext: !plan.ext.is_null(),
                has_dist: pb.has_dist,
                eval_fclause_mask: pb.eval_fclause_mask,
                scope_mode: pb.scope.mode,
                key_dim: &pb.key_dim[..nkeys],
                key_scale: &pb.key_scale[..nkeys],
                key_type: &pa.key_type[..nkeys],
                dict: &pb.dict,
                dist_dict: sift_pg_base::guard::opt_slice(pb.dist_dict, plan.calls.len()),
                kb_n: &mut kb.n,
                kb_vec: &mut kb.vec[..nkeys],
                kb_vp: &mut kb.vp[..nkeys],
                kb_data: &kb.data[..nkeys],
                kb_valid: &mut kb.valid[..nkeys],
                kb_any_null: &mut kb.any_null[..nkeys],
                dvec: &mut pa.dvec,
                ddata: pa.ddata,
                scratch: sift_pg_base::guard::opt_slice_mut(pa.scratch, SIFT_PAG_DIST_BM_BITS),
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
    let sh = pm.as_float().sum_hi;
    if sh.is_nan() { sh } else { f64::NAN }
}
#[inline]
fn pm_nan_sum(pm: &CSiftPreaggMeasure) -> f64 {
    let (sl, fallback) = (pm.as_float().sum_lo, pm_nan(pm));
    let nan = if sl.is_nan() { sl } else { fallback };
    if pm.count_nonnull == 1 { nan } else { f8_quiet(nan) }
}
#[inline]
fn pm_nan_avg(pm: &CSiftPreaggMeasure) -> f64 {
    let (mf, fallback) = (pm.as_float().max_f, pm_nan_sum(pm));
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
