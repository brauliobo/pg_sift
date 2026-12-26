//! C-ABI FFI cutover for `src/col/f2/agg/preagg_filter.c` (`col/f2/agg/preagg_internal.h`):
//! FILTER (WHERE ...) column vectors, clause zone proofs, residual fraction sampling,
//! and cell/distinct delivery into `SiftAggGroup`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_bind_cond_stream, sift_f2e_pg_clause_npred, sift_f2e_pg_clause_pred_at,
    sift_f2e_pg_col_def_flags, sift_f2e_pg_fcols_alloc_init, sift_f2e_pg_filter_agg_info,
    sift_f2e_pg_group_dist_cells_prov, sift_f2e_pg_group_update_cells_prov,
    sift_f2e_pg_pb_fcols_info, sift_f2e_pg_pb_set_agg_filter_state, sift_f2e_pg_pred_info,
    sift_f2e_pg_pred_set_val, sift_f2e_pg_residual_part_zone_check,
    sift_f2e_pg_residual_sample_frac, sift_f2e_pg_schema_defs,
};
pub(crate) mod stream;
pub(crate) mod zone;

pub use stream::*;
pub use zone::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2c_preagg_derived_ffi::preagg_path::sift_preagg_dimension_kind;
use crate::f2e_f2agg_ffi::preagg_core_ffi::sift_agg_preagg_row_dim;
use crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_dict_str_vec;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DATE_DAY,
};
use crate::flip5_agg_exec::CSiftGranuleDict;
use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT,
    SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL,
    SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTNULL, SIFT_COLS_F4, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_NUMERIC,
};
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PDIM_IMAGE32, SIFT_PDIM_INT64};
use sift_abi::pg::{BYTEAOID, NUMERICOID, UUIDOID};

use crate::abi::SAGG_SRC_ATTR;
use crate::f2::agg::consts::SAGG_SRC_DIM;

use crate::f2::agg::consts::ASRC_COND_STREAM;

const SIFT_CELL_AGG_FILTER: u8 = 0;
const SIFT_CELL_AGG_DIRECT: u8 = 1;
const SIFT_CELL_AGG_SKIP: u8 = 2;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CLAUSE_MAX_PREDS;

#[allow(unused_imports)]
use crate::abi::consts::SPO_NE;
use crate::f2::agg::consts::SPO_EQ;
const SPO_LT: u32 = 2;
const SPO_LE: u32 = 3;
#[allow(unused_imports)]
use crate::abi::consts::SPO_GT;
const SPO_GE: u32 = 5;
#[allow(unused_imports)]
use crate::abi::consts::SPO_IN;
#[allow(unused_imports)]
use crate::abi::consts::SPO_IS_NULL;
#[allow(unused_imports)]
use crate::abi::consts::SPO_NOT_NULL;

#[allow(unused_imports)]
use crate::abi::consts::SPK_F64;
#[allow(unused_imports)]
use crate::abi::consts::SPK_INT;

/// Opaque C struct `SiftPreaggFcols` (`src/col/f2/agg/preagg_internal.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftPreaggFcols {
    pub spec: *const c_void,
    pub nfcols: c_int,
    pub nfilters: c_int,
    pub vec: *mut CSiftVec,
    pub valid: *mut u64,
    pub argvec: *mut *mut CSiftVec,
    pub clauses: *mut c_void,
    pub clause_ok: *mut bool,
}

/// Extracted `SiftAggCol` for FILTER column checks.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFcolInfo {
    pub src: u32,
    pub derive: c_int,
    pub jleaf: c_int,
    pub jmember: c_int,
    pub jtype: bool,
    pub attno: i16,
    pub dim: c_int,
    pub slot: c_int,
    pub typid: u32,
    pub agg_class: u32,
}

/// Extracted `SiftPred` fields for zone checks.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFilterPredInfo {
    pub op: u32,
    pub kind: u32,
    pub group: c_int,
    pub vec: c_int,
    pub i: i64,
    pub f: f64,
    pub empty_array: bool,
    pub set_empty: bool,
    pub set_has_nan: bool,
    pub set_n: u32,
}

/// Extracted `SiftAggCall` + `PartBind` fields for `bind_cond_agg` / `bind_agg_filter`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFilterAggBindInfo {
    pub agg_kind: u32,
    pub fclause: c_int,
    pub arg_jleaf: c_int,
    pub arg_derive: c_int,
    pub agg_leaf: c_int,
    pub pb_src: u32,
    pub has_cond_streams: bool,
    pub fc: *mut SiftPreaggFcols,
    pub first: *const c_int,
    pub fcol_dim: *mut c_int,
}

#[inline]
unsafe fn sift_agg_preagg_star_ok(spec: *const c_void) -> bool {
    unsafe { crate::r3_agv_ffi::cube_approx::agg_preagg_star_ok_inner(spec.cast()) }
}

#[inline]
fn sift_cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as i32 as u32) & 63)
}

#[inline]
unsafe fn offer_leaf(o: &CSiftF2GranOffer, leaf: c_int) -> c_int {
    if o.phys.is_null() {
        leaf
    } else {
        // SAFETY: `leaf` is a valid scan leaf index.
        i32::from(unsafe { *o.phys.add(leaf as usize) })
    }
}

#[inline]
fn dict_code(key: i64, d: &CSiftGranuleDict) -> u32 {
    if d.n == 0 {
        0
    } else {
        (key as u64 as u32).min(d.n - 1)
    }
}

#[inline]
fn fcol_dim(spec: *const c_void, fc: &CFcolInfo, ndims: c_int) -> bool {
    let scalar_ok = fc.agg_class == SAGG_C_I32
        || (fc.agg_class == SAGG_C_I64 && fc.typid != NUMERICOID)
        || fc.agg_class == SAGG_C_F64
        || fc.agg_class == SAGG_C_BOOL
        || fc.agg_class == SAGG_C_TEXT;

    if fc.derive != 0 {
        return false;
    }
    if fc.src == SAGG_SRC_DIM {
        // SAFETY: `spec` is valid.
        return unsafe { sift_agg_preagg_star_ok(spec) }
            && fc.dim >= 0
            && fc.dim < ndims
            && scalar_ok;
    }
    if fc.src != SAGG_SRC_ATTR {
        return false;
    }
    if fc.jleaf > 0 {
        return fc.jmember == 0
            && !fc.jtype
            && (scalar_ok || fc.typid == UUIDOID || fc.typid == BYTEAOID);
    }
    fc.attno > 0 && (scalar_ok || fc.typid == UUIDOID || fc.typid == BYTEAOID)
}

/// Return true if every FILTER column of `spec` can live in a cube or covered star dim.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_fcols_cubeable(spec: *const c_void) -> bool {
    let mut nfcols: c_int = 0;
    let mut nfilters: c_int = 0;
    let mut ndims: c_int = 0;
    // SAFETY: `spec` is valid.
    unsafe { crate::f2e_f2agg_ffi::fcol_spec_counts(spec, &mut nfcols, &mut nfilters, &mut ndims) };
    for c in 0..nfcols {
        let mut fc = CFcolInfo::default();
        // SAFETY: `c < nfcols`.
        unsafe { crate::f2e_f2agg_ffi::fcol_at(spec, c, &mut fc) };
        if !fcol_dim(spec, &fc, ndims) {
            return false;
        }
    }
    true
}

/// Allocate and bind `SiftPreaggFcols` in `CurrentMemoryContext`, or return null if no filters.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn sift_agg_preagg_fcols_begin(spec: *const c_void) -> *mut SiftPreaggFcols {
    let mut nfcols: c_int = 0;
    let mut nfilters: c_int = 0;
    let mut ndims: c_int = 0;
    // SAFETY: `spec` is valid.
    unsafe { crate::f2e_f2agg_ffi::fcol_spec_counts(spec, &mut nfcols, &mut nfilters, &mut ndims) };
    if nfilters == 0 {
        return ptr::null_mut();
    }
    // SAFETY: allocates in PG `CurrentMemoryContext`.
    let f = unsafe {
        crate::f2e_f2agg_ffi::host_alloc_in(ptr::null_mut(), size_of::<SiftPreaggFcols>(), 8, true)
    }
    .cast::<SiftPreaggFcols>();
    if f.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `f` is newly allocated and writable.
    unsafe {
        (*f).spec = spec;
        (*f).nfcols = nfcols;
        (*f).nfilters = nfilters;
        if !sift_f2e_pg_fcols_alloc_init(spec, f, SiftErrBuf::uninit_header().as_mut_ptr()) {
            return ptr::null_mut();
        }
    }
    f
}

unsafe fn bind_one_fcol(
    fc: &CFcolInfo,
    first: *const c_int,
    o: &CSiftF2GranOffer,
    cd: &CSiftPreaggCubeDesc,
) -> Option<c_int> {
    if fc.src == SAGG_SRC_DIM {
        return Some(-2);
    }
    let fleaf = if fc.jleaf > 0 {
        fc.jleaf - 1
    } else {
        // SAFETY: `fc.attno` indexes `first`.
        unsafe { *first.offset(fc.attno as isize) }
    };
    let mut defs: *const SiftColDef = ptr::null();
    let mut ndefs: c_int = 0;
    // SAFETY: `o.schema` is valid.
    unsafe { sift_f2e_pg_schema_defs(o.schema.cast::<c_void>(), &mut defs, &mut ndefs) };
    if fleaf < 0 || fleaf >= ndefs {
        return None;
    }
    // SAFETY: `fleaf < ndefs`.
    let d = unsafe { &*defs.add(fleaf as usize) };
    // SAFETY: `d` is valid.
    let kind = unsafe { sift_preagg_dimension_kind(ptr::from_ref(d).cast()) } as u8;
    // SAFETY: `d` is valid.
    let is_row_dim = unsafe { sift_agg_preagg_row_dim(d) };
    if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0
        || !is_row_dim
        || kind == 0
        || (kind == SIFT_PDIM_INT64 && d.col_type == SIFT_COLT_NUMERIC)
    {
        return None;
    }
    // SAFETY: `fleaf` is a valid scan leaf.
    let leaf = unsafe { offer_leaf(o, fleaf) };
    for k in 0..(cd.ndims as usize) {
        if i32::from(cd.dim_leaf[k]) == leaf
            && (cd.dim_kind[k] == kind
                || (d.col_type == SIFT_COLT_DATE && cd.dim_kind[k] == SIFT_PDIM_DATE_DAY))
        {
            return Some(k as c_int);
        }
    }
    None
}

pub(crate) unsafe fn checked_fclause<'a>(
    f: *const SiftPreaggFcols,
    fclause: c_int,
) -> Option<(&'a SiftPreaggFcols, c_int)> {
    // SAFETY: `f` is null or valid per caller contract.
    let fr = unsafe { f.as_ref()? };
    if fclause < 1 || fclause > fr.nfilters {
        return None;
    }
    let fidx = fclause - 1;
    // SAFETY: `fidx < fr.nfilters`.
    if unsafe { !*fr.clause_ok.add(fidx as usize) } {
        return None;
    }
    Some((fr, fidx))
}

/// Bind FILTER columns read by 1-based `fclause` into `fcol_dim_of`.
///
/// # Safety
/// `f` (may be null), `first`, `o`, `cd`, and `fcol_dim_of` must be valid pointers.
pub unsafe fn sift_agg_preagg_fcols_bind_clause(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    fclause: c_int,
    fcol_dim_of: *mut c_int,
) -> bool {
    // SAFETY: validates `f` and `fclause`.
    let Some((fr, fidx)) = (unsafe { checked_fclause(f, fclause) }) else {
        return false;
    };
    // SAFETY: `fr.clauses` has `nfilters` entries.
    let npred = unsafe { sift_f2e_pg_clause_npred(fr.clauses, fidx) };
    let mut bound = [0i32; SIFT_CLAUSE_MAX_PREDS];
    let mut vecs = [0i32; SIFT_CLAUSE_MAX_PREDS];
    // SAFETY: `o` and `cd` are valid.
    let oref = unsafe { &*o };
    // SAFETY: `cd` is valid.
    let cdref = unsafe { &*cd };

    for p in 0..npred {
        let mut pred_ptr: *const c_void = ptr::null();
        let mut _grp: c_int = 0;
        let mut c: c_int = -1;
        // SAFETY: `p < npred`.
        unsafe {
            sift_f2e_pg_clause_pred_at(fr.clauses, fidx, p, &mut pred_ptr, &mut _grp, &mut c);
        }
        if c < 0 || c >= fr.nfcols {
            return false;
        }
        vecs[p as usize] = c;
        // SAFETY: `c < fr.nfcols`.
        let cur = unsafe { *fcol_dim_of.add(c as usize) };
        if cur != -1 {
            bound[p as usize] = cur;
            continue;
        }
        let mut fc = CFcolInfo::default();
        // SAFETY: `c < fr.nfcols`.
        unsafe { crate::f2e_f2agg_ffi::fcol_at(fr.spec, c, &mut fc) };
        // SAFETY: `first`, `oref`, `cdref` are valid.
        let Some(dim) = (unsafe { bind_one_fcol(&fc, first, oref, cdref) }) else {
            return false;
        };
        bound[p as usize] = dim;
    }
    for p in 0..npred {
        // SAFETY: `vecs[p] < fr.nfcols`.
        unsafe { *fcol_dim_of.add(vecs[p as usize] as usize) = bound[p as usize] };
    }
    true
}

/// Bind a filtered aggregate to a stored conditional stream when one matches.
///
/// # Safety
/// `pa`, `o`, `pb`, and `out` must be valid pointers.
pub unsafe fn sift_agg_preagg_bind_cond_agg(
    pa: *const c_void,
    o: *const CSiftF2GranOffer,
    pb: *const c_void,
    j: c_int,
    out: *mut c_void,
) -> bool {
    let mut info = CFilterAggBindInfo::default();
    // SAFETY: `pa`, `pb` are valid.
    unsafe { sift_f2e_pg_filter_agg_info(pa, pb, j, &mut info) };
    if info.fclause <= 0 || !info.has_cond_streams {
        return false;
    }
    let is_count_star = info.agg_kind == SAGG_COUNT_STAR;
    if !is_count_star
        && info.agg_kind != SAGG_COUNT
        && info.agg_kind != SAGG_SUM
        && info.agg_kind != SAGG_AVG
        && info.agg_kind != SAGG_MIN
        && info.agg_kind != SAGG_MAX
    {
        return false;
    }
    // SAFETY: `o` is valid.
    let oref = unsafe { &*o };
    let leaf = if info.agg_leaf < 0 {
        info.agg_leaf
    } else {
        // SAFETY: `info.agg_leaf` is a valid scan leaf.
        unsafe { offer_leaf(oref, info.agg_leaf) }
    };
    if !is_count_star && (leaf < 0 || info.arg_jleaf > 0 || info.arg_derive != 0) {
        return false;
    }
    // SAFETY: delegated to PG_TRY-guarded C hook.
    unsafe {
        sift_f2e_pg_bind_cond_stream(
            pa,
            o,
            pb,
            info.fclause,
            leaf,
            is_count_star,
            out,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}

/// Resolve per-measure FILTER provenance for aggregate `j` into `pb`.
///
/// # Safety
/// `pa`, `o`, `cd`, and `pb` must be valid pointers.
pub unsafe fn sift_agg_preagg_bind_agg_filter(
    pa: *const c_void,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut c_void,
    j: c_int,
    bound: bool,
    allow_residual: bool,
) -> bool {
    let mut info = CFilterAggBindInfo::default();
    // SAFETY: `pa`, `pb` are valid.
    unsafe { sift_f2e_pg_filter_agg_info(pa, pb, j, &mut info) };
    if bound && info.pb_src == ASRC_COND_STREAM {
        // SAFETY: updates `pb` fields.
        unsafe {
            sift_f2e_pg_pb_set_agg_filter_state(
                pb,
                j,
                true,
                false,
                0,
                false,
                false,
                SIFT_CELL_AGG_DIRECT,
            );
        }
        return true;
    }
    if info.fclause == 0 {
        // SAFETY: sets cell mode to DIRECT.
        unsafe {
            sift_f2e_pg_pb_set_agg_filter_state(
                pb,
                j,
                false,
                false,
                0,
                false,
                false,
                SIFT_CELL_AGG_DIRECT,
            );
        }
        return bound;
    }
    let bit = 1u64 << ((info.fclause - 1) as u32);
    // SAFETY: `info.fc` checked for null inside callee.
    let bound_fcols = bound
        && !info.fc.is_null()
        && unsafe {
            sift_agg_preagg_fcols_bind_clause(
                info.fc,
                info.first,
                o,
                cd,
                info.fclause,
                info.fcol_dim,
            )
        };
    if bound_fcols {
        // SAFETY: updates eval mask and mode.
        unsafe {
            sift_f2e_pg_pb_set_agg_filter_state(
                pb,
                j,
                false,
                false,
                bit,
                true,
                false,
                SIFT_CELL_AGG_FILTER,
            );
        }
        return true;
    }
    // SAFETY: `o` is valid.
    let schema = unsafe { (*o).schema.cast::<c_void>() };
    // SAFETY: checks clause zone provability.
    let zone_ok = allow_residual
        && !info.fc.is_null()
        && unsafe {
            sift_agg_preagg_clause_zone_provable(info.fc, info.first, schema, info.fclause)
        };
    if zone_ok {
        // SAFETY: marks residual bind and SKIP mode.
        unsafe {
            sift_f2e_pg_pb_set_agg_filter_state(
                pb,
                j,
                false,
                true,
                bit,
                false,
                true,
                SIFT_CELL_AGG_SKIP,
            );
        }
        return true;
    }
    false
}
