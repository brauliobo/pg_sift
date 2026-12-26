//! Thin FFI bridges for `src/agg/unnest/{cells,jsonb,cells_two_dead}.c` backed by
//! `#![forbid(unsafe_code)]` `sift_agg_exec::unnest_plan`.

use crate::agg::exec::abi::misc::sift_agg_exact_float;
use core::ffi::c_int;
use core::slice;

use sift_agg_exec::unnest_plan::{
    CellsDimMeta, SAGG_J_RANGE_SMALL, SAGG_SRC_ELEM, cells_agg_ok, cells_attr_col_ok,
    cells_filter_dims_f2_ok, cells_filter_dims_ok, leaf_stored_type, two_fact_probe_ok,
};

use crate::agg::exec::abi::spec::{
    CSiftAggCall, CSiftAggExt, CSiftAggSpec, CSiftAggXDim, SIFT_AGG_XELEM_COLS, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS,
};
use crate::agg::exec::common::agg_class_of_oid;
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;

/// Returns the scalar SQL type OID stored in a leaf, or `0` (`leaf_type`).
pub(crate) fn sift_rs_un_leaf_type(
    kind: u32,
    lane: c_int,
    flags: u32,
    store: u32,
    col_type: u32,
) -> u32 {
    leaf_stored_type(kind, lane, flags, store, col_type)
}

/// Direct C-ABI implementation of `sift_agg_cells_agg_ok` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `spec` and `a` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cells_agg_ok(
    spec: *const CSiftAggSpec,
    a: *const CSiftAggCall,
    allow_f2: bool,
) -> bool {
    if spec.is_null() || a.is_null() {
        return false;
    }
    // SAFETY: caller provides valid `spec` and `a`, and `sift_agg_exact_float` is a C GUC global.
    let (sp, call, exact_float) = unsafe { (&*spec, &*a, &sift_agg_exact_float) };
    let (has_ext, elem_fn) = if sp.ext.is_null() {
        (false, 0)
    } else {
        // SAFETY: non-null `sp.ext` is valid.
        (true, unsafe { (*sp.ext).elem.r#fn })
    };
    let cls = agg_class_of_oid(call.arg.typid);
    cells_agg_ok(
        call.kind,
        call.nxcols,
        call.arg.src,
        call.arg.derive,
        call.arg.scale,
        call.arg.jleaf,
        call.arg.jtype,
        call.arg.jsonb_cast,
        call.arg.jmember,
        call.arg.jint,
        cls,
        has_ext,
        elem_fn,
        allow_f2,
        exact_float.load(core::sync::atomic::Ordering::Relaxed),
    )
}

/// Computes raw element-column bitmask from `spec` aggregates & keys (`sift_agg_raw_elem_cols`).
///
/// # Safety
/// `spec` must be valid.
pub(crate) unsafe fn sift_rs_un_raw_elem_cols(spec: *const CSiftAggSpec, init_mask: u64) -> u64 {
    if spec.is_null() {
        return init_mask;
    }
    // SAFETY: `spec` is valid; `agg[..naggs]` and `key[..nkeys]` cover their declared lengths.
    let sp = unsafe { &*spec };
    let mut mask = init_mask;
    if !sp.agg.is_null() && sp.naggs > 0 {
        // SAFETY: `sp.agg` covers `sp.naggs` entries.
        let aggs = unsafe { slice::from_raw_parts(sp.agg, sp.naggs as usize) };
        for a in aggs {
            let c = &a.arg;
            if c.src == SAGG_SRC_ELEM && c.slot >= 0 && (c.slot as usize) < SIFT_AGG_XELEM_COLS {
                mask |= 1u64 << (c.slot as u32);
            }
        }
    }
    if !sp.key.is_null() && sp.nkeys > 0 {
        // SAFETY: `sp.key` covers `sp.nkeys` entries.
        let keys = unsafe { slice::from_raw_parts(sp.key, sp.nkeys as usize) };
        for k in keys {
            if k.derive == 0 && k.src == SAGG_SRC_ELEM && k.slot >= 0 && (k.slot as usize) < 64 {
                mask |= 1u64 << (k.slot as u32);
            }
        }
    }
    mask
}

/// Direct C-ABI implementation of `sift_agg_cells_range_dim` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `x` may be null or a valid `CSiftAggExt`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cells_range_dim(x: *const CSiftAggExt) -> c_int {
    if x.is_null() {
        return -1;
    }
    // SAFETY: `x` is valid.
    let ext = unsafe { &*x };
    let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
    for d in 0..nd {
        if ext.dim[d].mode == SAGG_J_RANGE_SMALL {
            return d as c_int;
        }
    }
    -1
}

#[inline]
fn dim_to_meta(
    ext: &CSiftAggExt,
    d: usize,
    ftype_base: [u32; SIFT_STAR_MAX_KEYS],
    ktype_base: [u32; SIFT_STAR_MAX_KEYS],
) -> CellsDimMeta {
    let xd = &ext.dim[d];
    CellsDimMeta {
        mode: xd.mode,
        first_row: xd.first_row,
        probed: xd.probed,
        has_on: !ext.on[d].is_null(),
        nkeys: (xd.nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS),
        npay: xd.npay,
        null_safe: xd.null_safe,
        fsrc: xd.fsrc,
        fatt: xd.fatt,
        fslot: xd.fslot,
        kx: xd.kx,
        ftype_base,
        ktype_base,
    }
}

/// Direct C-ABI implementation of `sift_agg_cells_filter_dims` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `x` must be a valid `CSiftAggExt`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_cells_filter_dims(x: *const CSiftAggExt) -> bool {
    if x.is_null() {
        return false;
    }
    // SAFETY: `x` is valid.
    let ext = unsafe { &*x };
    let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
    let metas: Vec<CellsDimMeta> = (0..nd)
        .map(|d| dim_to_meta(ext, d, ext.dim[d].ftype, ext.dim[d].ktype))
        .collect();
    cells_filter_dims_ok(&metas)
}

/// Checks `filter_dims_f2` using pre-resolved base OIDs for `ftype`/`ktype`.
///
/// # Safety
/// `x`, `ftype_base[..ndims * 8]`, `ktype_base[..ndims * 8]`, `ldim_out`, and `kdim_out` must be valid.
pub(crate) unsafe fn sift_rs_un_filter_dims_f2(
    x: *const CSiftAggExt,
    ftype_base: *const u32,
    ktype_base: *const u32,
    ldim_out: *mut c_int,
    kdim_out: *mut c_int,
) -> bool {
    // SAFETY: `ldim_out` and `kdim_out` are writable.
    unsafe {
        if !ldim_out.is_null() {
            *ldim_out = -1;
        }
        if !kdim_out.is_null() {
            *kdim_out = -1;
        }
    }
    if x.is_null() {
        return false;
    }
    // SAFETY: `x` is valid; `ftype_base` and `ktype_base` cover `nd * 8` OIDs.
    let (ext, ft, kt) = unsafe {
        let ext = &*x;
        let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
        (
            ext,
            slice::from_raw_parts(ftype_base, nd * SIFT_STAR_MAX_KEYS),
            slice::from_raw_parts(ktype_base, nd * SIFT_STAR_MAX_KEYS),
        )
    };
    let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
    let mut metas = Vec::with_capacity(nd);
    for d in 0..nd {
        let mut fb = [0u32; SIFT_STAR_MAX_KEYS];
        let mut kb = [0u32; SIFT_STAR_MAX_KEYS];
        let base = d * SIFT_STAR_MAX_KEYS;
        fb.copy_from_slice(&ft[base..base + SIFT_STAR_MAX_KEYS]);
        kb.copy_from_slice(&kt[base..base + SIFT_STAR_MAX_KEYS]);
        metas.push(dim_to_meta(ext, d, fb, kb));
    }
    let Some((ld, kd)) = cells_filter_dims_f2_ok(&metas) else {
        return false;
    };
    // SAFETY: output pointers are writable.
    unsafe {
        if !ldim_out.is_null() {
            *ldim_out = ld;
        }
        if !kdim_out.is_null() {
            *kdim_out = kd;
        }
    }
    true
}

/// Evaluates `attr_key_ok` (`allow_bool = false`) or `sift_agg_cells_attr_input_ok` (`allow_bool = true`).
///
/// # Safety
/// `k` must be a valid `CSiftAggCol`.
pub(crate) unsafe fn sift_rs_un_attr_col_ok(
    k: *const CSiftAggCol,
    is_native: bool,
    allow_bool: bool,
) -> bool {
    if k.is_null() {
        return false;
    }
    // SAFETY: `k` is valid.
    let c = unsafe { &*k };
    cells_attr_col_ok(
        c.src,
        c.derive,
        c.attno,
        c.scale,
        c.jleaf,
        c.jtype,
        c.jsonb_cast,
        c.jmember,
        c.jint,
        c.typid,
        agg_class_of_oid(c.typid),
        is_native,
        allow_bool,
    )
}

/// Direct C-ABI implementation of `sift_agg_two_fact_probe` (`src/agg/unnest/cells_two_dead.c`).
///
/// # Safety
/// `xd` must be a valid `CSiftAggXDim`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_two_fact_probe(xd: *const CSiftAggXDim, repeated: bool) -> bool {
    if xd.is_null() {
        return false;
    }
    // SAFETY: `xd` is valid.
    let d = unsafe { &*xd };
    let nk = (d.nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS);
    two_fact_probe_ok(nk, &d.fsrc, &d.kx, &d.fatt, &d.ftype, repeated)
}
