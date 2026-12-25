//! Thin C-ABI FFI bridge for `src/col/f2/preagg/decl.c`, backed by
//! `#![forbid(unsafe_code)]` `sift-f2-preagg::{decl, path}`.

use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_limit_preagg_dims;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_limit_preagg_meas;
use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_limit_preagg_rleaves;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
pub use sift_abi::col::SIFT_COLK_GROUP;
pub use sift_abi::col::SIFT_COLK_SCALAR;
pub use sift_abi::col::SIFT_COLS_F4;
pub use sift_abi::col::SIFT_COLS_F8;
pub use sift_abi::col::SIFT_COLS_INT;
pub use sift_abi::col::SIFT_COLS_STR;

use sift_f2_preagg::decl::{
    DeclLimits, decl_disabled, is_cube_declared, parse_buckets, parse_decl,
};
use sift_f2_preagg::path::{
    ColDef, ColKind, ColSchema, ColStore, ColType, PATH_FLAG_DERIVED, PATH_FLAG_LOSSY,
    PATH_FLAG_WIDE, bucket_check,
};
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::guard::opt_slice;

pub const SIFT_PREAGG_MAX_RLEAVES: usize = 16;

const C_COLD_LOSSY: u16 = 0x0001;
const C_COLD_DERIVED: u16 = 0x0020 | 0x0040;

const C_COLT_BOOL: u8 = 1;
const C_COLT_INT2: u8 = 2;
const C_COLT_INT4: u8 = 3;
const C_COLT_INT8: u8 = 4;
const C_COLT_FLOAT4: u8 = 5;
const C_COLT_FLOAT8: u8 = 6;
const C_COLT_NUMERIC: u8 = 7;
const C_COLT_TEXT: u8 = 8;
const C_COLT_BYTEA: u8 = 9;
const C_COLT_DATE: u8 = 10;
const C_COLT_TIMESTAMP: u8 = 11;
const C_COLT_TIMESTAMPTZ: u8 = 12;
const C_COLT_UUID: u8 = 13;

/// C-ABI mirror of `SiftColDef` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub name: *const c_char,
}

/// C-ABI mirror of `SiftColSchema` in `src/col/api/schema.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColSchema {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub cols: *mut SiftColDef,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub hash: u32,
}

/// C-ABI mirror of `SiftPreaggDecl` in `src/col/f2/preagg/v2.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggDecl {
    pub ndims: c_int,
    pub dim: [c_int; SIFT_PREAGG_MAX_DIMS],
    pub nmeas: c_int,
    pub meas: [c_int; SIFT_PREAGG_MAX_MEAS],
    pub ndist: c_int,
    pub dist: [c_int; SIFT_PREAGG_MAX_DIST],
    pub nrdims: c_int,
    pub rdim: [c_int; SIFT_PREAGG_MAX_RLEAVES],
    pub nrmeas: c_int,
    pub rmeas: [c_int; SIFT_PREAGG_MAX_RLEAVES],
    pub nbuckets: c_int,
    pub bleaf: [c_int; SIFT_PREAGG_MAX_RLEAVES],
    pub bcut: [[f64; 2]; SIFT_PREAGG_MAX_RLEAVES],
}

/// Allocates a NUL-terminated copy of `s` in the active host memory context.
///
/// # Safety
/// Must be called on a host thread with an active memory context.
pub(crate) unsafe fn host_alloc_cstr(s: &str) -> *const c_char {
    let bytes = s.as_bytes();
    // SAFETY: allocates in host memory context and copies NUL-terminated bytes.
    unsafe {
        let dst = host_alloc_bytes(bytes.len() + 1, false);
        if dst.is_null() {
            return ptr::null();
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        *dst.add(bytes.len()) = 0;
        dst.cast::<c_char>()
    }
}

/// Helper converting a C string pointer to `&[u8]` (empty if null).
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated C string.
pub(crate) unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `p` is NUL-terminated.
        unsafe { CStr::from_ptr(p).to_bytes() }
    }
}

/// Helper converting a C string pointer to `&str` (lossy fallback to empty on invalid UTF-8).
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated C string.
pub(crate) unsafe fn cstr_str<'a>(p: *const c_char) -> &'a str {
    // SAFETY: `cstr_bytes` validates nullability.
    let b = unsafe { cstr_bytes(p) };
    core::str::from_utf8(b).unwrap_or("")
}

/// Converts a C `SiftColDef` to a safe `ColDef`.
///
/// # Safety
/// `d.name` and `d.path` must be null or valid NUL-terminated C strings.
pub(crate) unsafe fn c_col_to_safe(d: &SiftColDef) -> ColDef {
    // SAFETY: `d.name` and `d.path` are null or NUL-terminated per caller contract.
    let (name_b, path_b) = unsafe { (cstr_bytes(d.name), cstr_bytes(d.path)) };
    let mut flags = 0u32;
    if (d.flags & C_COLD_DERIVED) != 0 {
        flags |= PATH_FLAG_DERIVED;
    }
    if (d.flags & C_COLD_LOSSY) != 0 {
        flags |= PATH_FLAG_LOSSY;
    }
    if d.lanes > 1 {
        flags |= PATH_FLAG_WIDE;
    }
    ColDef {
        name: String::from_utf8_lossy(name_b).into_owned(),
        path: (!path_b.is_empty()).then(|| String::from_utf8_lossy(path_b).into_owned()),
        parent: (d.parent >= 0).then_some(d.parent as usize),
        kind: if d.kind == SIFT_COLK_GROUP {
            ColKind::Group
        } else {
            ColKind::Scalar
        },
        store: match d.store {
            SIFT_COLS_INT => ColStore::Int,
            SIFT_COLS_F4 => ColStore::F4,
            SIFT_COLS_F8 => ColStore::F8,
            SIFT_COLS_STR => ColStore::Str,
            _ => ColStore::Other,
        },
        col_type: match d.col_type {
            C_COLT_BOOL => ColType::Bool,
            C_COLT_INT2 => ColType::Int2,
            C_COLT_INT4 => ColType::Int4,
            C_COLT_INT8 => ColType::Int8,
            C_COLT_FLOAT4 => ColType::Float4,
            C_COLT_FLOAT8 => ColType::Float8,
            C_COLT_NUMERIC => ColType::Numeric,
            C_COLT_TEXT => ColType::Text,
            C_COLT_BYTEA => ColType::Bytea,
            C_COLT_DATE => ColType::Date,
            C_COLT_TIMESTAMP => ColType::Timestamp,
            C_COLT_TIMESTAMPTZ => ColType::Timestamptz,
            C_COLT_UUID => ColType::Uuid,
            _ => ColType::Other,
        },
        scale: d.scale,
        lane: d.lane,
        flags,
        is_map_key: false,
    }
}

/// Converts a C `SiftColSchema` into an owned safe `ColSchema`.
///
/// # Safety
/// `s` must be null or point to a valid `SiftColSchema`.
pub(crate) unsafe fn c_schema_to_safe(s: *const SiftColSchema) -> Option<ColSchema> {
    // SAFETY: `s` is null or valid per caller contract.
    let sr = unsafe { s.as_ref() }?;
    let n = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` holds `n` valid entries when non-null.
    let cols_c = unsafe { opt_slice(sr.cols, n) };
    let cols = cols_c
        .iter()
        // SAFETY: each `SiftColDef` in `cols_c` has valid C strings.
        .map(|d| unsafe { c_col_to_safe(d) })
        .collect();
    Some(ColSchema { cols })
}

fn copy_slice_to_arr(src: &[i32], dst: &mut [c_int], count_out: &mut c_int) {
    let n = src.len().min(dst.len());
    dst[..n].copy_from_slice(&src[..n]);
    *count_out = n as c_int;
}

/// Returns true if the `preagg` option string is `"off"`.
///
/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_decl_disabled(opt: *const c_char) -> bool {
    if opt.is_null() {
        return false;
    }
    // SAFETY: `opt` is NUL-terminated.
    decl_disabled(unsafe { cstr_bytes(opt) })
}

/// Parses a `preagg` reloption declaration into `SiftPreaggDecl`.
///
/// # Safety
/// `opt` must be null or NUL-terminated; `schema` null or valid; `decl` and `off` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_decl_parse(
    opt: *const c_char,
    schema: *const SiftColSchema,
    strict: bool,
    decl: *mut SiftPreaggDecl,
    off: *mut bool,
) -> *const c_char {
    // SAFETY: `decl` and `off` are writable; `opt` and `schema` are valid per caller contract.
    let (bytes, safe_schema, limits) = unsafe {
        ptr::write_bytes(decl, 0, 1);
        *off = false;
        let b = cstr_bytes(opt);
        let sc = c_schema_to_safe(schema);
        let lim = DeclLimits {
            max_dims: sift_f2c_limit_preagg_dims().max(0) as usize,
            max_meas: sift_f2c_limit_preagg_meas().max(0) as usize,
            max_rleaves: sift_f2c_limit_preagg_rleaves().max(0) as usize,
        };
        (b, sc, lim)
    };
    match parse_decl(bytes, safe_schema.as_ref(), strict, limits) {
        Ok((parsed, is_off)) => {
            // SAFETY: `decl` and `off` are valid and writable per caller contract.
            let (d, o) = unsafe { (&mut *decl, &mut *off) };
            *o = is_off;
            copy_slice_to_arr(&parsed.dims, &mut d.dim, &mut d.ndims);
            copy_slice_to_arr(&parsed.meas, &mut d.meas, &mut d.nmeas);
            copy_slice_to_arr(&parsed.dist, &mut d.dist, &mut d.ndist);
            copy_slice_to_arr(&parsed.rdims, &mut d.rdim, &mut d.nrdims);
            copy_slice_to_arr(&parsed.rmeas, &mut d.rmeas, &mut d.nrmeas);
            ptr::null()
        }
        // SAFETY: active PG memory context.
        Err(msg) => unsafe { host_alloc_cstr(&msg) },
    }
}

/// Validates that `cut[0..2]` are legal bucket cuts for leaf `d`.
///
/// # Safety
/// `d`, `name`, and `cut` (2 `f64`s) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_bucket_check(
    d: *const SiftColDef,
    name: *const c_char,
    cut: *const f64,
) -> *const c_char {
    // SAFETY: `d`, `name`, and `cut[0..2]` are valid per caller contract.
    let (col, nm, cuts) = unsafe { (c_col_to_safe(&*d), cstr_str(name), [*cut, *cut.add(1)]) };
    match bucket_check(&col, nm, cuts) {
        Ok(()) => ptr::null(),
        // SAFETY: active PG memory context.
        Err(e) => unsafe { host_alloc_cstr(&e.to_string()) },
    }
}

/// Parses a `buckets` reloption string into `decl->bleaf` / `decl->bcut`.
///
/// # Safety
/// `opt` null or NUL-terminated; `schema` null or valid; `decl` valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_buckets_parse(
    opt: *const c_char,
    schema: *const SiftColSchema,
    strict: bool,
    decl: *mut SiftPreaggDecl,
) -> *const c_char {
    // SAFETY: `decl` is writable; `opt` and `schema` are valid per caller contract.
    let (decl_ref, bytes, safe_schema, max_rl) = unsafe {
        let d = &mut *decl;
        d.nbuckets = 0;
        if opt.is_null() {
            return ptr::null();
        }
        (
            d,
            cstr_bytes(opt),
            c_schema_to_safe(schema),
            sift_f2c_limit_preagg_rleaves().max(0) as usize,
        )
    };
    match parse_buckets(bytes, safe_schema.as_ref(), strict, max_rl) {
        Ok((bleaf, bcut)) => {
            let n = bleaf.len().min(SIFT_PREAGG_MAX_RLEAVES);
            decl_ref.bleaf[..n].copy_from_slice(&bleaf[..n]);
            decl_ref.bcut[..n].copy_from_slice(&bcut[..n]);
            decl_ref.nbuckets = n as c_int;
            ptr::null()
        }
        // SAFETY: active PG memory context.
        Err(msg) => unsafe { host_alloc_cstr(&msg) },
    }
}

/// Returns true iff `decl` declares any dimension, distinct column, rollup dim, or bucket.
///
/// # Safety
/// `decl` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_decl_any(decl: *const SiftPreaggDecl) -> bool {
    // SAFETY: `decl` is valid per caller contract.
    let d = unsafe { &*decl };
    d.ndims > 0 || d.ndist > 0 || d.nrdims > 0 || d.nbuckets > 0
}

/// Returns true iff `leaf` is declared as a distinct column in `decl`.
///
/// # Safety
/// `decl` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_decl_distinct(
    decl: *const SiftPreaggDecl,
    leaf: c_int,
) -> bool {
    // SAFETY: `decl` is null or valid.
    let Some(d) = (unsafe { decl.as_ref() }) else {
        return false;
    };
    let n = (d.ndist.max(0) as usize).min(d.dist.len());
    d.dist[..n].contains(&leaf)
}

/// Returns true iff `leaf` is declared as a dimension (row or rollup) in `decl`.
///
/// # Safety
/// `decl` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_decl_dim(decl: *const SiftPreaggDecl, leaf: c_int) -> bool {
    // SAFETY: `decl` is null or valid.
    let Some(d) = (unsafe { decl.as_ref() }) else {
        return false;
    };
    let nd = (d.ndims.max(0) as usize).min(d.dim.len());
    let nr = (d.nrdims.max(0) as usize).min(d.rdim.len());
    d.dim[..nd].contains(&leaf) || d.rdim[..nr].contains(&leaf)
}

/// Returns true iff cube `cd` was explicitly declared by `decl`.
///
/// # Safety
/// `decl` must be null or valid; `cd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cube_declared(
    decl: *const SiftPreaggDecl,
    cd: *const SiftPreaggCubeDesc,
) -> bool {
    // SAFETY: `decl` is null or valid; `cd` is valid per caller contract.
    let (Some(d), c) = (unsafe { decl.as_ref() }, unsafe { &*cd }) else {
        return false;
    };
    let nr = (d.nrdims.max(0) as usize).min(d.rdim.len());
    let nd = usize::from(c.ndims).min(c.dim_leaf.len());
    is_cube_declared(
        d.ndims,
        d.ndist,
        &d.rdim[..nr],
        d.nbuckets,
        c.flags,
        c.bin_meas,
        &c.dim_leaf[..nd],
    )
}
