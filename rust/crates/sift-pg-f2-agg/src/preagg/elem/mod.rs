//! C-ABI FFI cutover for `src/col/f2/agg/preagg_elem.c` (`col/f2/agg/preagg_elem.h`):
//! cube dimension/measure/distinct lookup, dictionary loading, distinct-cell validation,
//! nullflag & dimension predicate classification/evaluation, and range-month matching.

pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_bms_is_member, sift_f2e_pg_gran_hdr_chunk_no_overflow, sift_f2e_pg_part_dict_load,
    sift_f2e_pg_part_gran_nrows,
};
use sift_pg_f2_scope::preagg::lookup_host_rs::sift_derived_list_dict;
pub mod dicts;
pub(crate) mod preds;
pub(crate) mod range;

pub use dicts::*;
pub use preds::*;
pub use range::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;

use crate::preagg::core::{sift_agg_dict_gen, sift_agg_preagg_row_dim};
use crate::preagg::dist::bind::{sift_agg_preagg_cell_month, sift_agg_preagg_month_pred_verdict};
use crate::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DICT32, SIFT_PDIM_MONTH,
};
use crate::sink::slice::make_strview;
use sift_abi::col::{
    SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN,
    SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE,
    SIFT_COL_CMP_NOTCONTAINS, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SUFFIX, SIFT_COLD_ASTEXT, SIFT_COLD_DERIVED, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLS_VAR, SIFT_COLT_DATE, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PDIM_IMAGE32,
    SIFT_PDIM_NULLFLAG, SIFT_ZONE_NONE,
};
use sift_pg_agg_exec::distinct_key::sift_distinct_f64_bits;
use sift_pg_agg_plan::plan::star::probe::{sift_star_gather_bits, sift_star_gather_str};
use sift_pg_agg_plan::plan::star::push::sift_star_dim_range;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;

// SiftAggElemFn (`src/agg/ext.h`)
use sift_pg_agg_plan::plan::abi::unnest::SAGG_E_MEMBERS;
use sift_pg_agg_plan::plan::consts::SAGG_E_EACH;
use sift_pg_base::abi::SAGG_E_RECORDSET;
use sift_pg_base::abi::consts::SAGG_E_ELEMS_TEXT;

use crate::consts::{SIFT_DERIVED_LEAF_BASE, SIFT_DICT_KIND_STR};

// SiftPreaggDimKind extras

// SiftPreaggDistRef / bins / cell layout
use crate::consts::SIFT_PAG_NBINS;
use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_ENUM_SLOTS;

use crate::consts::SIFT_PDIST_EMPTY;
const SIFT_PDIST_DICT_BM: u8 = 1;
use crate::consts::{
    SIFT_PDIST_I64_COUNTED, SIFT_PDIST_I64_DELTA, SIFT_PDIST_I64_DELTA_C, SIFT_PDIST_I64_FIXED,
    SIFT_PDIST_I64_LIST, SIFT_PDIST_INLINE_I64, SIFT_PDIST_MODE_MASK, SIFT_PDIST_OVERFLOW,
    SIFT_PDIST_U32_LIST,
};

// SiftColStore / Type / Flags / Op

// SiftPreaggPredClass / SiftPreaggPredPass
use crate::consts::SIFT_PPRED_UNRESOLVED;
const SIFT_PPRED_IMPLIED: u8 = 1;
const SIFT_PPRED_CELL: u8 = 2;
const SIFT_PPRED_ZONE: u8 = 3;

const SIFT_PPASS_NONE: u32 = 0;
const SIFT_PPASS_FULL: u32 = 1;
const SIFT_PPASS_PARTIAL_MONTH: u32 = 2;

use crate::consts::{SSC_F64, SSC_STR};

/// C-ABI mirror of `SiftPartDict` (`src/col/granule/granule.h`).
pub use sift_pg_f2_storage::storage::abi::base::CPartDict as CSiftPartDict;

pub use crate::preagg::cells::CSiftPreaggDistRef;

/// C-ABI mirror of the leading fields of `SiftPreaggGran` (`src/col/f2/preagg/v2_read.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggGranPrefix {
    pub ncells: u32,
    pub granule: u32,
    pub cells: *mut c_void,
}

/// C-ABI mirror of `SiftPreaggPredBind` (`src/col/f2/agg/ffi.h`).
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

const _: () = {
    assert!(size_of::<CSiftPreaggDistRef>() == 8);
    assert!(size_of::<CSiftPreaggPredBind>() == 88);
};

#[inline]
pub(crate) const fn is_dict_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32
}

#[inline]
pub(crate) const fn is_month_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH
}

use crate::preagg::dist::is_date_day_dim;

use crate::preagg::dist::trunc_is_date;

use crate::preagg::dist::trunc_stride;

#[inline]
pub(crate) const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

use crate::preagg::dist::calendar_date_ts;

use crate::preagg::dist::calendar_trunc;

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

use crate::preagg::dist::zone_has_int_range;

#[inline]
pub(crate) fn def_has_kinds(d: &SiftColDef) -> bool {
    if d.store == SIFT_COLS_VAR || d.lane != 0 || (d.flags & SIFT_COLD_DERIVED) != 0 {
        return false;
    }
    // SAFETY: `d.path` is a NUL-terminated C string.
    !d.path.is_null() && unsafe { *d.path } != 0
}
