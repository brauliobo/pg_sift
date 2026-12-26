//! C-ABI FFI cutover for `src/col/f2/agg/preagg_elem.c` (`col/f2/agg/preagg_elem.h`):
//! cube dimension/measure/distinct lookup, dictionary loading, distinct-cell validation,
//! nullflag & dimension predicate classification/evaluation, and range-month matching.

use crate::f2c_preagg_derived_ffi::lookup_host_rs::sift_derived_list_dict;
pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_bms_is_member, sift_f2e_pg_gran_hdr_chunk_no_overflow, sift_f2e_pg_part_dict_load,
    sift_f2e_pg_part_gran_nrows,
};
pub(crate) mod dicts;
pub(crate) mod preds;
pub(crate) mod range;

pub use dicts::*;
pub use preds::*;
pub use range::*;

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;

use crate::agg2_planner_ffi::star_probe::sift_star_gather_bits;
use crate::agg2_planner_ffi::star_probe::sift_star_gather_str;
use crate::agg2_planner_ffi::star_push::sift_star_dim_range;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftZone};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2e_f2agg_ffi::preagg_core_ffi::{sift_agg_dict_gen, sift_agg_preagg_row_dim};
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_cell_month;
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_month_pred_verdict;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftPreaggCubeDesc, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DATE_YEAR,
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH,
};
use crate::flip5_agg_exec::distinct_key::sift_distinct_f64_bits;
use crate::r3_f2as_ffi::sink_ext_slice::make_strview;
use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLD_DERIVED, SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_GE,
    SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE,
    SIFT_COLOP_NOTCONTAINS, SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX,
    SIFT_COLOP_SUFFIX, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_DATE, SIFT_COLT_TEXT,
    SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PDIM_IMAGE32,
    SIFT_PDIM_NULLFLAG, SIFT_ZONE_FLOAT, SIFT_ZONE_NONE,
};

// SiftAggElemFn (`src/agg/ext.h`)
use crate::abi::SAGG_E_RECORDSET;
const SAGG_E_ELEMS_TEXT: u32 = 3;
const SAGG_E_MEMBERS: u32 = 6;
const SAGG_E_EACH: u32 = 7;

use crate::f2::agg::consts::SIFT_DERIVED_LEAF_BASE;
use crate::f2::agg::consts::SIFT_DICT_KIND_STR;

// SiftPreaggDimKind extras

// SiftPreaggDistRef / bins / cell layout
use crate::f2::agg::consts::SIFT_PAG_NBINS;
use crate::f2::storage::abi::consts::SIFT_PAG_ENUM_SLOTS;

use crate::f2::agg::consts::SIFT_PDIST_EMPTY;
const SIFT_PDIST_DICT_BM: u8 = 1;
use crate::f2::agg::consts::SIFT_PDIST_I64_COUNTED;
use crate::f2::agg::consts::SIFT_PDIST_I64_DELTA;
use crate::f2::agg::consts::SIFT_PDIST_I64_DELTA_C;
use crate::f2::agg::consts::SIFT_PDIST_I64_FIXED;
use crate::f2::agg::consts::SIFT_PDIST_I64_LIST;
use crate::f2::agg::consts::SIFT_PDIST_INLINE_I64;
use crate::f2::agg::consts::SIFT_PDIST_MODE_MASK;
use crate::f2::agg::consts::SIFT_PDIST_OVERFLOW;
use crate::f2::agg::consts::SIFT_PDIST_U32_LIST;

// SiftColStore / Type / Flags / Op

// SiftPreaggPredClass / SiftPreaggPredPass
use crate::f2::agg::consts::SIFT_PPRED_UNRESOLVED;
const SIFT_PPRED_IMPLIED: u8 = 1;
const SIFT_PPRED_CELL: u8 = 2;
const SIFT_PPRED_ZONE: u8 = 3;

const SIFT_PPASS_NONE: u32 = 0;
const SIFT_PPASS_FULL: u32 = 1;
const SIFT_PPASS_PARTIAL_MONTH: u32 = 2;

use crate::f2::agg::consts::SSC_F64;
use crate::f2::agg::consts::SSC_STR;

/// C-ABI mirror of `SiftPartDict` (`src/col/granule/granule.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDict {
    pub col: u16,
    pub kind: u8,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const c_void,
}

pub use crate::f2::agg::preagg::cells::CSiftPreaggDistRef;

/// C-ABI mirror of the leading fields of `SiftPreaggGran` (`src/col/f2/preagg/v2_read.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggGranPrefix {
    pub ncells: u32,
    pub granule: u32,
    pub cells: *mut c_void,
}

/// C-ABI mirror of `SiftPreaggPredBind` (`src/col/f2/agg/preagg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPredBind {
    pub implied: *const c_void,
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

const _: () = {
    assert!(size_of::<CSiftPreaggDistRef>() == 8);
    assert!(size_of::<CSiftPreaggPredBind>() == 88);
};

#[inline]
const fn is_dict_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32
}

#[inline]
const fn is_month_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH
}

#[inline]
const fn is_date_day_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_INT64 || kind == SIFT_PDIM_DATE_DAY
}

#[inline]
const fn trunc_is_date(kind: u8) -> bool {
    kind >= SIFT_PDIM_DATE_DAY && kind <= SIFT_PDIM_DATE_YEAR
}

#[inline]
const fn trunc_stride(kind: u8) -> i64 {
    crate::f2e_f2agg_ffi::preagg_trunc_stride(kind)
}

#[inline]
const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

#[inline]
const fn calendar_date_ts(day: i64) -> Option<i64> {
    sift_f2_preagg::spec::date_to_timestamp(day)
}

#[inline]
const fn calendar_trunc(ts: i64, stride: i64) -> Option<i64> {
    sift_f2_preagg::spec::calendar_trunc(ts, stride)
}

#[inline]
const fn preagg_trunc_aligned(kind: u8, raw: i64) -> bool {
    let ts = if trunc_is_date(kind) {
        match calendar_date_ts(raw) {
            Some(v) => v,
            None => return false,
        }
    } else {
        raw
    };
    if !ts_finite(ts) {
        return false;
    }
    match calendar_trunc(ts, trunc_stride(kind)) {
        Some(t) => t == ts,
        None => false,
    }
}

#[inline]
const fn pag_bins_size(c: &CSiftPreaggCubeDesc) -> u32 {
    if c.bin_meas != 0 { 24 } else { 0 }
}

#[inline]
const fn pag_enum_size(c: &CSiftPreaggCubeDesc) -> u32 {
    let a = if (c.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        48
    } else {
        0
    };
    let b = if (c.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
        SIFT_PAG_ENUM_SLOTS * 4
    } else {
        0
    };
    a + b
}

#[inline]
const fn pag_fact_size(c: &CSiftPreaggCubeDesc) -> u32 {
    if (c.flags & SIFT_PCUBE_PER_FACT) != 0 {
        8 + (c.nmeasures as u32) * 48 + pag_bins_size(c) + pag_enum_size(c)
    } else {
        0
    }
}

#[inline]
const fn pag_cell_ndist(c: &CSiftPreaggCubeDesc) -> u32 {
    (c.ndistinct as u32)
        * if c.bin_meas != 0 {
            (SIFT_PAG_NBINS as u32) + 1
        } else {
            1
        }
}

#[inline]
const fn pag_cell_size(c: &CSiftPreaggCubeDesc) -> u32 {
    144 + (c.nmeasures as u32) * 48
        + pag_bins_size(c)
        + pag_fact_size(c)
        + pag_cell_ndist(c) * 8
        + (c.nsketches as u32) * 8
}

#[inline]
const fn pag_dist_offset(c: &CSiftPreaggCubeDesc, idx: u32) -> u32 {
    pag_cell_size(c) - pag_cell_ndist(c) * 8 + idx * 8
}

#[inline]
const fn pag_dist_integer(mode: u8) -> bool {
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
const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
}

#[inline]
unsafe fn def_has_kinds(d: &SiftColDef) -> bool {
    if d.store == SIFT_COLS_VAR || d.lane != 0 || (d.flags & SIFT_COLD_DERIVED) != 0 {
        return false;
    }
    // SAFETY: `d.path` is a NUL-terminated C string.
    !d.path.is_null() && unsafe { *d.path } != 0
}
