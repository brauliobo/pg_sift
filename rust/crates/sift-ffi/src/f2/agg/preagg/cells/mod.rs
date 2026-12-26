//! C-ABI FFI cutover for `src/col/f2/agg/preagg_cells.c` (`col/f2/agg/preagg_internal.h`):
//! - `sift_agg_preagg_try_meas_acc`
//! - `sift_agg_preagg_merge_cells`
//! - `sift_agg_preagg_fold_cells`
//!
//! `sift_agg_preagg_meas_acc` stays a 4-line C wrapper in the host hooks file
//! so `float_overflow_error()` never `siglongjmp`s across Rust frames.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_cells_agg_info, sift_f2e_pg_cells_cond_lookup, sift_f2e_pg_cells_dist_batch_read,
    sift_f2e_pg_cells_ensure_fold_bufs, sift_f2e_pg_cells_f64_sum_acc,
    sift_f2e_pg_cells_has_bin_out, sift_f2e_pg_cells_hll_acc, sift_f2e_pg_cells_kb_bin_key,
    sift_f2e_pg_cells_line_acc, sift_f2e_pg_cells_scope_mult_scale, sift_f2e_pg_cells_scope_scale,
    sift_f2e_pg_cells_star_dim_info, sift_f2e_pg_cells_star_expand_all,
    sift_f2e_pg_cells_star_open, sift_f2e_pg_cells_view,
};
mod acc;
mod fold;

pub use acc::*;
pub(crate) use fold::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_cell_month;
use crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_dict_str_vec;
use crate::f2e_f2agg_ffi::preagg_elem::range::{
    sift_agg_preagg_month_cell_matches, sift_agg_preagg_range_month_aligned,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::f2e_f2agg_ffi::preagg_filter::SiftPreaggFcols;
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::f2e_f2agg_ffi::preagg_soa::fold::sift_agg_preagg_fold_soa;
use crate::flip5_agg_exec::CSiftGranuleDict;
use sift_abi::agg::{SAGG_AVG, SAGG_C_F64, SAGG_COUNT_STAR, SAGG_SUM};
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PDIM_IMAGE32,
    SIFT_PDIM_NULLFLAG,
};
use sift_abi::pg::UUIDOID;

const ASRC_ROWS: u32 = 0;
use crate::f2::agg::consts::ASRC_COND_STREAM;
use crate::f2::agg::consts::ASRC_DIM;
use crate::f2::agg::consts::ASRC_DIM_DIST;
use crate::f2::agg::consts::ASRC_DIST;
use crate::f2::agg::consts::ASRC_HLL;
use crate::f2::agg::consts::ASRC_MEAS;

use crate::f2::agg::consts::SIFT_PDIM_DATE_MONTH;

use crate::f2::agg::consts::SIFT_PDIST_EMPTY;
use crate::f2::agg::consts::SIFT_PDIST_I64_COUNTED;
use crate::f2::agg::consts::SIFT_PDIST_I64_DELTA;
use crate::f2::agg::consts::SIFT_PDIST_I64_DELTA_C;
use crate::f2::agg::consts::SIFT_PDIST_I64_FIXED;
use crate::f2::agg::consts::SIFT_PDIST_I64_LIST;
use crate::f2::agg::consts::SIFT_PDIST_INLINE_I64;
use crate::f2::agg::consts::SIFT_PDIST_MODE_MASK;
use crate::f2::agg::consts::SIFT_PDIST_OVERFLOW;

use crate::f2::agg::consts::SIFT_PAG_NBINS;
use crate::f2::storage::abi::consts::SIFT_PAG_DIST_BM_BITS;
const SIFT_PAG_BINS_SIZE: usize = 24;
const SIFT_PAG_ELEM_ENUM_SIZE: usize = 48;
const SIFT_PAG_ENUM_NN_SIZE: usize = 16;

#[allow(unused_imports)]
use crate::abi::consts::SAGG_J_RANGE_SMALL;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_STAR_MAX_KEYS;
use crate::f2::agg::consts::SIFT_PSCOPE_NONE;
use crate::f2::agg::consts::SIFT_STAR_MAX_DIMS;

#[allow(unused_imports)]
use crate::abi::consts::AGGGEN_INIT;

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

/// Union payload of `SiftPreaggMeasure`.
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
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggDistRef {
    pub off: u32,
    pub len: u16,
    pub mode: u8,
    pub count: u8,
}

const _: () = assert!(size_of::<CSiftPreaggDistRef>() == 8);

/// C-ABI mirror of `SiftPreaggSketchRef` (`src/col/f2/preagg/v2.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggSketchRef {
    pub off: u32,
    pub len: u32,
}

const _: () = assert!(size_of::<CSiftPreaggSketchRef>() == 8);

/// Extracted view of `SiftAggPreagg` + `PartBind` + `SiftPreaggGran` for `preagg_cells.rs`.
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
    pub gran_ncells: u32,
    pub gran_granule: u32,
    pub gran_cells: *const c_void,
    pub gran_pruned_all: bool,
    pub gran_soa: *const c_void,
}

impl Default for CPreaggCellsView {
    fn default() -> Self {
        Self {
            spec: ptr::null(),
            group: ptr::null_mut(),
            fc: ptr::null_mut(),
            star: ptr::null(),
            cd: ptr::null(),
            naggs: 0,
            nkeys: 0,
            has_ext: false,
            ext_ndims: 0,
            has_dist: false,
            eval_fclause_mask: 0,
            scope_mode: 0,
            key_dim: ptr::null(),
            key_scale: ptr::null(),
            key_type: ptr::null(),
            dict: ptr::null(),
            dist_dict: ptr::null(),
            kb_n: ptr::null_mut(),
            kb_vec: ptr::null_mut(),
            kb_vp: ptr::null_mut(),
            kb_data: ptr::null(),
            kb_valid: ptr::null_mut(),
            kb_any_null: ptr::null_mut(),
            dvec: ptr::null_mut(),
            ddata: ptr::null_mut(),
            scratch: ptr::null_mut(),
            gran_ncells: 0,
            gran_granule: 0,
            gran_cells: ptr::null(),
            gran_pruned_all: false,
            gran_soa: ptr::null(),
        }
    }
}

/// Extracted `AggBind` + `SiftAggCall` for aggregate `j`.
#[repr(C)]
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
    pub agg_call: *const c_void,
}

use crate::f2c_preagg_derived_ffi::preagg_api::am_bridge::sift_preagg_dist_values;
use crate::f2e_f2agg_ffi::preagg_core_ffi::pred::sift_agg_preagg_cell_passes;

#[inline]
fn f8_quiet(nan: f64) -> f64 {
    f64::from_bits(nan.to_bits() | 0x0008_0000_0000_0000)
}

#[inline]
fn f8_inf_nan() -> f64 {
    core::hint::black_box(f64::INFINITY) - core::hint::black_box(f64::INFINITY)
}

#[inline]
unsafe fn pm_nan(pm: &CSiftPreaggMeasure) -> f64 {
    // SAFETY: caller ensures float measure.
    let sh = unsafe { pm.u.f.sum_hi };
    if sh.is_nan() { sh } else { f64::NAN }
}

#[inline]
unsafe fn pm_nan_sum(pm: &CSiftPreaggMeasure) -> f64 {
    // SAFETY: caller ensures float measure.
    let (sl, fallback) = unsafe { (pm.u.f.sum_lo, pm_nan(pm)) };
    let nan = if sl.is_nan() { sl } else { fallback };
    if pm.count_nonnull == 1 {
        nan
    } else {
        f8_quiet(nan)
    }
}

#[inline]
unsafe fn pm_nan_avg(pm: &CSiftPreaggMeasure) -> f64 {
    // SAFETY: caller ensures float measure.
    let (mf, fallback) = unsafe { (pm.u.f.max_f, pm_nan_sum(pm)) };
    f8_quiet(if mf.is_nan() { mf } else { fallback })
}

#[inline]
fn pag_bins_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if cd.bin_meas != 0 {
        SIFT_PAG_BINS_SIZE
    } else {
        0
    }
}

#[inline]
fn pag_enum_size(cd: &CSiftPreaggCubeDesc) -> usize {
    let a = if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        SIFT_PAG_ELEM_ENUM_SIZE
    } else {
        0
    };
    let b = if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
        SIFT_PAG_ENUM_NN_SIZE
    } else {
        0
    };
    a + b
}

#[inline]
fn pag_fact_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        size_of::<u64>()
            + (cd.nmeasures as usize) * size_of::<CSiftPreaggMeasure>()
            + pag_bins_size(cd)
            + pag_enum_size(cd)
    } else {
        0
    }
}

#[inline]
fn pag_cell_ndist(cd: &CSiftPreaggCubeDesc) -> usize {
    (cd.ndistinct as usize)
        * if cd.bin_meas != 0 {
            SIFT_PAG_NBINS + 1
        } else {
            1
        }
}

#[inline]
fn pag_cell_size(cd: &CSiftPreaggCubeDesc) -> usize {
    size_of::<CSiftPreaggGroupHdr>()
        + (cd.nmeasures as usize) * size_of::<CSiftPreaggMeasure>()
        + pag_bins_size(cd)
        + pag_fact_size(cd)
        + pag_cell_ndist(cd) * size_of::<CSiftPreaggDistRef>()
        + (cd.nsketches as usize) * size_of::<CSiftPreaggSketchRef>()
}

#[inline]
unsafe fn pag_group(
    cd: &CSiftPreaggCubeDesc,
    cells: *const c_void,
    i: u32,
) -> *const CSiftPreaggGroupHdr {
    // SAFETY: `i` is a valid cell index within `cells`.
    unsafe {
        cells
            .cast::<u8>()
            .add((i as usize) * pag_cell_size(cd))
            .cast::<CSiftPreaggGroupHdr>()
    }
}

#[inline]
unsafe fn pag_measure(grp: *const CSiftPreaggGroupHdr, m: c_int) -> *const CSiftPreaggMeasure {
    // SAFETY: `m < cd.nmeasures`.
    unsafe {
        grp.cast::<u8>()
            .add(size_of::<CSiftPreaggGroupHdr>())
            .cast::<CSiftPreaggMeasure>()
            .add(m as usize)
    }
}

#[inline]
unsafe fn pag_dist(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    d: c_int,
) -> *const CSiftPreaggDistRef {
    let nd = pag_cell_ndist(cd);
    // SAFETY: `d < nd`.
    unsafe {
        grp.cast::<u8>()
            .add(pag_cell_size(cd))
            .cast::<CSiftPreaggDistRef>()
            .sub(nd)
            .add(d as usize)
    }
}

#[inline]
unsafe fn pag_sketch(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    s: c_int,
) -> *const CSiftPreaggSketchRef {
    // SAFETY: `s < cd.nsketches`.
    unsafe {
        pag_dist(cd, grp, 0)
            .cast::<CSiftPreaggSketchRef>()
            .sub(cd.nsketches as usize)
            .add(s as usize)
    }
}

#[inline]
fn pag_dist_integer(mode: u8) -> bool {
    matches!(
        mode,
        SIFT_PDIST_I64_LIST
            | SIFT_PDIST_I64_DELTA
            | SIFT_PDIST_I64_FIXED
            | SIFT_PDIST_INLINE_I64
            | SIFT_PDIST_I64_DELTA_C
            | SIFT_PDIST_I64_COUNTED
    )
}

#[inline]
fn preagg_dict_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32
}

#[inline]
fn dict_code(key: i64, d: &CSiftGranuleDict) -> u32 {
    if d.n == 0 {
        0
    } else {
        (key as u64 as u32).min(d.n - 1)
    }
}
