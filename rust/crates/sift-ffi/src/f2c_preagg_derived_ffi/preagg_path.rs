//! Thin C-ABI FFI bridge for `src/col/f2/preagg/path.c`, backed by
//! `#![forbid(unsafe_code)]` `sift-f2-preagg::path`.

use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;

use sift_f2_preagg::path::{
    ListLookupDecl, MeasureFn, PreaggPathMeasure, PreaggPathSpec, dimension_kind, filter_kind,
    find_group, validate_paths, validate_sketch_path,
};
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_DIMS;

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::guard::{opt_slice, opt_slice_mut};

use super::preagg_decl::{
    SiftColDef, SiftColSchema, c_col_to_safe, c_schema_to_safe, cstr_str, host_alloc_cstr,
};
use super::preagg_soa_pack::SiftPreaggSketchSpec;

/// C-ABI mirror of `SiftListLookupDecl` in `src/col/api/lookup_decl.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftListLookupDecl {
    pub list_path: *mut c_char,
    pub fk: *mut c_char,
    pub schema: [*mut c_char; 2],
    pub relation: [*mut c_char; 2],
    pub entity_pk: *mut c_char,
    pub entity_attr: *mut c_char,
    pub lk_attr: *mut c_char,
    pub key: [*mut c_char; 2],
    pub raw: [*mut c_char; 2],
    pub out: [*mut c_char; 2],
    pub where_clause: *mut c_char,
    pub bypass: *mut c_char,
}

/// C-ABI mirror of `SiftPreaggPathMeasure` in `src/col/f2/preagg/path.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggPathMeasure {
    pub name: *const c_char,
    pub fn_kind: u32,
    pub fact: bool,
}

/// C-ABI mirror of `SiftPreaggPathSpec` in `src/col/f2/preagg/path.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggPathSpec {
    pub unnest: *const c_char,
    pub dims: *const *const c_char,
    pub ndims: c_int,
    pub measures: *const SiftPreaggPathMeasure,
    pub nmeasures: c_int,
    pub bucket: *const c_char,
    pub element_enum: *const c_char,
    pub cuts: [f64; 2],
    pub per_fact: bool,
    pub list_lookup: *const SiftListLookupDecl,
}

/// C-ABI mirror of `SiftPreaggPaths` in `src/col/f2/preagg/path.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggPaths {
    pub group: c_int,
    pub dim: [c_int; SIFT_PREAGG_MAX_DIMS],
    pub measure: *mut c_int,
    pub bucket: c_int,
    pub enum_leaf: c_int,
    pub fk: c_int,
    pub raw: [c_int; 2],
    pub bypass: c_int,
}

#[inline]
unsafe fn opt_cstr(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        // SAFETY: `p` is non-null and NUL-terminated per caller contract.
        Some(unsafe { cstr_str(p) }.to_owned())
    }
}

fn measure_fn_from_u32(v: u32) -> MeasureFn {
    match v {
        0 => MeasureFn::CountStar,
        1 => MeasureFn::Count,
        2 => MeasureFn::Sum,
        3 => MeasureFn::Avg,
        4 => MeasureFn::Min,
        5 => MeasureFn::Max,
        _ => MeasureFn::CountDistinct,
    }
}

/// Finds the shredded group leaf matching `name` in `base`.
///
/// # Safety
/// `base` and `name` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_find_group(
    base: *const SiftColSchema,
    name: *const c_char,
) -> c_int {
    if name.is_null() {
        return -1;
    }
    // SAFETY: `base` and `name` are valid per caller contract.
    let (Some(schema), nm) = (unsafe { c_schema_to_safe(base) }, unsafe { cstr_str(name) }) else {
        return -1;
    };
    find_group(&schema, nm).map_or(-1, |idx| idx as c_int)
}

/// Returns the `SiftPreaggDimKind` for a column leaf, or 0 if unsupported as a dimension.
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dimension_kind(d: *const SiftColDef) -> u32 {
    // SAFETY: `d` is null or valid per caller contract.
    let Some(dr) = (unsafe { d.as_ref() }) else {
        return 0;
    };
    // SAFETY: `dr` holds valid C strings.
    let col = unsafe { c_col_to_safe(dr) };
    dimension_kind(&col).map_or(0, |k| k as u32)
}

/// Returns the filter dimension kind for a column leaf, or 0 if unsupported.
///
/// # Safety
/// `d` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_filter_kind(d: *const SiftColDef) -> u32 {
    // SAFETY: `d` is null or valid per caller contract.
    let Some(dr) = (unsafe { d.as_ref() }) else {
        return 0;
    };
    // SAFETY: `dr` holds valid C strings.
    let col = unsafe { c_col_to_safe(dr) };
    filter_kind(&col).map_or(0, |k| k as u32)
}

/// Validates and resolves all paths of a `SiftPreaggPathSpec` against `base`.
///
/// # Safety
/// `base`, `spec`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_paths_validate(
    base: *const SiftColSchema,
    spec: *const SiftPreaggPathSpec,
    out: *mut SiftPreaggPaths,
) -> *const c_char {
    // SAFETY: `base` and `spec` are valid per caller contract.
    let (Some(schema), sp) = (unsafe { c_schema_to_safe(base) }, unsafe { &*spec }) else {
        // SAFETY: active PG memory context.
        return unsafe { host_alloc_cstr("invalid preagg schema") };
    };
    if sp.ndims > SIFT_PREAGG_MAX_DIMS as c_int {
        // SAFETY: active PG memory context.
        return unsafe { host_alloc_cstr("too many preagg dimensions") };
    }
    if sp.nmeasures < 0 {
        // SAFETY: active PG memory context.
        return unsafe { host_alloc_cstr("invalid number of preagg measures") };
    }
    // SAFETY: `sp.dims`, `sp.measures`, `sp.list_lookup`, and strings are valid per caller contract.
    let safe_spec = unsafe {
        let dim_ptrs = opt_slice(sp.dims, sp.ndims.max(0) as usize);
        let dims = dim_ptrs.iter().map(|&p| cstr_str(p).to_owned()).collect();
        let meas_c = opt_slice(sp.measures, sp.nmeasures as usize);
        let measures = meas_c
            .iter()
            .map(|m| PreaggPathMeasure {
                name: opt_cstr(m.name),
                func: measure_fn_from_u32(m.fn_kind),
                fact: m.fact,
            })
            .collect();
        let list_lookup = sp.list_lookup.as_ref().map(|ll| ListLookupDecl {
            list_path: opt_cstr(ll.list_path.cast_const()),
            fk: cstr_str(ll.fk.cast_const()).to_owned(),
            raw: [
                opt_cstr(ll.raw[0].cast_const()),
                opt_cstr(ll.raw[1].cast_const()),
            ],
            out: [
                opt_cstr(ll.out[0].cast_const()),
                opt_cstr(ll.out[1].cast_const()),
            ],
            bypass: opt_cstr(ll.bypass.cast_const()),
        });
        PreaggPathSpec {
            unnest: opt_cstr(sp.unnest),
            dims,
            measures,
            bucket: opt_cstr(sp.bucket),
            element_enum: opt_cstr(sp.element_enum),
            cuts: sp.cuts,
            per_fact: sp.per_fact,
            list_lookup,
        }
    };
    let resolved = match validate_paths(&schema, &safe_spec) {
        Ok(p) => p,
        // SAFETY: active PG memory context.
        Err(e) => return unsafe { host_alloc_cstr(&e.to_string()) },
    };

    let mut dim_arr = [0; SIFT_PREAGG_MAX_DIMS];
    for (i, &leaf) in resolved.dims.iter().enumerate() {
        dim_arr[i] = leaf as c_int;
    }
    let nm = resolved.measures.len();
    let meas_ptr = if nm > 0 {
        // SAFETY: allocates `nm` zeroed `c_int`s in the host memory context.
        let p = unsafe { host_alloc_bytes(nm * size_of::<c_int>(), true) }.cast::<c_int>();
        // SAFETY: `p` covers `nm` writable `c_int`s.
        let dst = unsafe { opt_slice_mut(p, nm) };
        for (slot, m) in dst.iter_mut().zip(resolved.measures.iter()) {
            *slot = m.map_or(-1, |idx| idx as c_int);
        }
        p
    } else {
        ptr::null_mut()
    };

    // SAFETY: `out` is valid and writable per caller contract.
    unsafe {
        *out = SiftPreaggPaths {
            group: resolved.group.map_or(-1, |g| g as c_int),
            dim: dim_arr,
            measure: meas_ptr,
            bucket: resolved.bucket.map_or(-1, |b| b as c_int),
            enum_leaf: resolved.enum_leaf.map_or(-1, |e| e as c_int),
            fk: resolved.fk.map_or(-1, |f| f as c_int),
            raw: [
                resolved.raw[0].map_or(-1, |r| r as c_int),
                resolved.raw[1].map_or(-1, |r| r as c_int),
            ],
            bypass: resolved.bypass.map_or(-1, |b| b as c_int),
        };
    }
    ptr::null()
}

/// Validates and resolves a sketch path (HLL or KLL) against `base`.
///
/// # Safety
/// `base`, `name`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_sketch_path(
    base: *const SiftColSchema,
    group: c_int,
    name: *const c_char,
    kll: bool,
    k: u16,
    out: *mut SiftPreaggSketchSpec,
) -> *const c_char {
    // SAFETY: `base` and `name` are valid per caller contract.
    let (Some(schema), nm) = (unsafe { c_schema_to_safe(base) }, unsafe { cstr_str(name) }) else {
        // SAFETY: active PG memory context.
        return unsafe { host_alloc_cstr("invalid preagg schema") };
    };
    let grp = (group >= 0).then_some(group as usize);
    match validate_sketch_path(&schema, grp, nm, kll, k) {
        Ok(spec) => {
            // SAFETY: `out` is valid and writable per caller contract.
            unsafe {
                *out = SiftPreaggSketchSpec {
                    leaf: spec.leaf,
                    kind: spec.kind,
                    k: spec.k,
                    pad: spec.pad,
                };
            }
            ptr::null()
        }
        // SAFETY: active PG memory context.
        Err(e) => unsafe { host_alloc_cstr(&e.to_string()) },
    }
}
