//! C-ABI FFI cutover for `src/col/f2/agg/preagg_scope.c` (`col/f2/agg/preagg_scope.h`):
//! - `sift_agg_preagg_scope_bind`
//! - `sift_agg_preagg_scope_cell_mult`
//! - `sift_agg_preagg_scope_scale_cell`

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::agg_plan_ffi::scope_scan::sift_agg_scope_weight_i64;
use crate::agg_plan_ffi::scope_scan_rt::sift_agg_scope_weight_str;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2c_preagg_derived_ffi::preagg_path::sift_preagg_dimension_kind;
use crate::f2e_f2agg_ffi::preagg_core_ffi::sift_agg_preagg_row_dim;
use crate::f2e_f2agg_ffi::preagg_dist::sift_agg_preagg_find_dim_kind;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PREAGG_MAX_DIMS,
};
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_f2as_ffi::agg_table_arms::sift_f2_agg_unit_weights;

use crate::f2::agg::consts::SIFT_PSCOPE_NONE;
const SIFT_PSCOPE_MEMBERSHIP: u32 = 1;
const SIFT_PSCOPE_MULTIPLICITY: u32 = 2;

/// C-ABI mirror of `SiftKeyDict` (`src/agg/group/fast.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyDict {
    pub d: CSiftGranuleDict,
    pub gen_id: u64,
}

impl CSiftKeyDict {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            d: CSiftGranuleDict {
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

/// C-ABI mirror of `SiftPreaggGroupHdr` (`src/col/f2/preagg/v2.h`, 144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggGroupHdr {
    pub row_count: u64,
    pub dim_null_mask: u16,
    pub flags: u8,
    pub pad: u8,
    pub pad2: u32,
    pub keys: [i64; SIFT_PREAGG_MAX_DIMS],
}

/// C-ABI mirror of `SiftPreaggScopeBind` (`src/col/f2/agg/preagg_scope.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggScopeBind {
    pub mode: u32,
    pub scope_dim: c_int,
    pub weights: *const c_void,
}

const _: () = {
    assert!(size_of::<CSiftKeyDict>() == 48);
    assert!(size_of::<CSiftPreaggGroupHdr>() == 144);
    assert!(size_of::<CSiftPreaggScopeBind>() == 16);
};

/// Binds scope membership/multiplicity onto a preagg cube dimension (`sift_agg_preagg_scope_bind`).
///
/// # Safety
/// `o`, `cd`, and `out` must be valid pointers; `weights` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_scope_bind(
    weights: *const c_void,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    out: *mut CSiftPreaggScopeBind,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: `out` is valid.
    unsafe {
        *out = CSiftPreaggScopeBind {
            mode: SIFT_PSCOPE_NONE,
            scope_dim: -1,
            weights: ptr::null(),
        };
    }
    if weights.is_null() {
        return true;
    }
    if o.is_null() || cd.is_null() {
        return false;
    }
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
    // SAFETY: `or.schema` is valid.
    let ncols = unsafe { (*or.schema).ncols };
    if raw_leaf < 0 || raw_leaf >= ncols {
        return false;
    }
    // SAFETY: `raw_leaf < ncols` within `or.schema.cols`.
    let sd = unsafe {
        (*or.schema)
            .cols
            .cast::<SiftColDef>()
            .add(raw_leaf as usize)
    };
    // SAFETY: `sd` is valid.
    if !unsafe { sift_agg_preagg_row_dim(sd) } {
        return false;
    }
    // SAFETY: `sd` is valid.
    let skind = unsafe { sift_preagg_dimension_kind(sd.cast()) };
    if skind != u32::from(SIFT_PDIM_INT64) && skind != u32::from(SIFT_PDIM_DICT32) {
        return false;
    }
    // SAFETY: `raw_leaf < ncols` within `or.phys`.
    let phys = unsafe { or.offer_leaf(raw_leaf) };
    if phys < 0 {
        return false;
    }
    // SAFETY: `cd` is valid.
    let dim = unsafe { sift_agg_preagg_find_dim_kind(cd, phys, skind) };
    if dim < 0 {
        return false;
    }
    // SAFETY: `weights` is non-null.
    let unit = unsafe { sift_f2_agg_unit_weights(weights) };
    // SAFETY: `out` is valid.
    unsafe {
        (*out).mode = if unit {
            SIFT_PSCOPE_MEMBERSHIP
        } else {
            SIFT_PSCOPE_MULTIPLICITY
        };
        (*out).scope_dim = dim;
        (*out).weights = weights;
    }
    true
}

/// Computes effective cell multiplicity under scope binding `sb` (`sift_agg_preagg_scope_cell_mult`).
///
/// # Safety
/// `sb`, `cd`, `dicts`, and `grp` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_scope_cell_mult(
    sb: *const CSiftPreaggScopeBind,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
) -> u32 {
    if sb.is_null() {
        return 1;
    }
    // SAFETY: `sb` is non-null.
    let sbr = unsafe { &*sb };
    if sbr.mode == SIFT_PSCOPE_NONE || sbr.weights.is_null() {
        return 1;
    }
    if cd.is_null() || grp.is_null() || sbr.scope_dim < 0 {
        return 0;
    }
    let sd = sbr.scope_dim as usize;
    // SAFETY: `grp` and `cd` are non-null.
    let gr = unsafe { &*grp };
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    if sd >= SIFT_PREAGG_MAX_DIMS || ((gr.dim_null_mask >> sd) & 1) != 0 {
        return 0;
    }
    let w = if cdr.dim_kind[sd] == SIFT_PDIM_DICT32 {
        if dicts.is_null() {
            return 0;
        }
        // SAFETY: `sd < cd.ndims` within `dicts`.
        let d = unsafe { &(*dicts.add(sd)).d };
        let key = gr.keys[sd];
        if key < 0 || (key as u64) >= u64::from(d.n) || d.off.is_null() || d.bytes.is_null() {
            return 0;
        }
        let code = key as usize;
        // SAFETY: `code + 1 <= d.n` within `d.off`.
        let start = unsafe { *d.off.add(code) };
        // SAFETY: `code + 1 <= d.n` within `d.off`.
        let end = unsafe { *d.off.add(code + 1) };
        // SAFETY: `d.bytes + start` has `end - start` readable bytes.
        unsafe {
            sift_agg_scope_weight_str(
                sbr.weights.cast(),
                d.bytes.add(start as usize),
                (end - start) as c_int,
            )
        }
    } else {
        // SAFETY: `sbr.weights` is valid.
        unsafe { sift_agg_scope_weight_i64(sbr.weights.cast(), gr.keys[sd]) }
    };
    if sbr.mode == SIFT_PSCOPE_MEMBERSHIP {
        u32::from(w > 0)
    } else {
        w
    }
}

/// Scales cell accumulators by join multiplicity `mult` (skipping `COUNT(DISTINCT)`)
/// (`sift_agg_preagg_scope_scale_cell`).
///
/// # Safety
/// `sb`, `spec`, and `acc` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_scope_scale_cell(
    sb: *const CSiftPreaggScopeBind,
    spec: *const c_void,
    acc: *mut c_void,
    mult: u32,
) -> bool {
    if sb.is_null() {
        return true;
    }
    // SAFETY: `sb` is non-null.
    let sbr = unsafe { &*sb };
    if sbr.mode != SIFT_PSCOPE_MULTIPLICITY || mult <= 1 {
        return true;
    }
    // SAFETY: PG_TRY-guarded C helper loops over `spec->agg[j]` and calls `sift_agg_scope_scale_acc`.
    unsafe { crate::f2e_f2agg_ffi::scope_scale_all(spec, acc, mult) }
}
