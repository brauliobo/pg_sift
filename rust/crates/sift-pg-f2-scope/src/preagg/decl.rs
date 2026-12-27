use crate::f2::preagg::pdl::preagg::{
    sift_f2c_limit_preagg_dims, sift_f2c_limit_preagg_meas, sift_f2c_limit_preagg_rleaves,
};
use crate::guard::opt_slice;
use crate::host::host_alloc_bytes;
use crate::shared::SiftPreaggCubeDesc;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
pub use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_f2_preagg::decl::{
    DeclLimits, decl_disabled, is_cube_declared, parse_buckets, parse_decl,
};
use sift_f2_preagg::path::{
    ColDef, ColKind, ColSchema, ColStore, ColType, PATH_FLAG_DERIVED, PATH_FLAG_LOSSY,
    PATH_FLAG_WIDE, bucket_check,
};
pub use sift_pg_col::host::types::{SIFT_PREAGG_MAX_RLEAVES, SiftPreaggDecl};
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
pub use crate::abi::sift_types::SiftColDef;
/// C-ABI mirror of `SiftColSchema` in `src/col/api/predicate.h`.
pub use crate::shared::SiftColSchema;
pub(crate) fn host_alloc_cstr(s: &str) -> *const c_char {
    let bytes = s.as_bytes();
    unsafe {
        let dst = host_alloc_bytes(bytes.len() + 1, false);
        if dst.is_null() {
            return ptr::null();
        }
        sift_pg_base::guard::write_cstr(dst, bytes.as_ref());
        dst.cast::<c_char>()
    }
}
pub(crate) unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(p).to_bytes() }
    }
}
pub(crate) unsafe fn cstr_str<'a>(p: *const c_char) -> &'a str {
    let b = unsafe { cstr_bytes(p) };
    core::str::from_utf8(b).unwrap_or("")
}
#[inline]
fn bytes_to_string(b: &[u8]) -> String {
    match core::str::from_utf8(b) {
        Ok(s) => s.to_owned(),
        Err(_) => String::from_utf8_lossy(b).into_owned(),
    }
}

#[inline]
pub(crate) fn c_col_to_safe_meta(d: &SiftColDef) -> ColDef {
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
        name: String::new(),
        path: None,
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

pub(crate) fn c_col_to_safe(d: &SiftColDef) -> ColDef {
    let (name_b, path_b) = unsafe { (cstr_bytes(d.name), cstr_bytes(d.path)) };
    let mut col = c_col_to_safe_meta(d);
    col.name = bytes_to_string(name_b);
    col.path = (!path_b.is_empty()).then(|| bytes_to_string(path_b));
    col
}
pub(crate) unsafe fn c_schema_to_safe(s: *const SiftColSchema) -> Option<ColSchema> {
    unsafe {
        let sr = s.as_ref()?;
        let n = sr.ncols.max(0) as usize;
        let cols_c = opt_slice(sr.cols, n);
        let cols = cols_c.iter().map(|d| c_col_to_safe(d)).collect();
        Some(ColSchema { cols })
    }
}
fn copy_slice_to_arr(src: &[i32], dst: &mut [c_int], count_out: &mut c_int) {
    let n = src.len().min(dst.len());
    dst[..n].copy_from_slice(&src[..n]);
    *count_out = n as c_int;
}
pub unsafe extern "C" fn sift_preagg_decl_disabled(opt: *const c_char) -> bool {
    if opt.is_null() {
        return false;
    }
    decl_disabled(unsafe { cstr_bytes(opt) })
}
pub unsafe extern "C" fn sift_preagg_decl_parse(
    opt: *const c_char,
    schema: *const SiftColSchema,
    strict: bool,
    decl: *mut SiftPreaggDecl,
    off: *mut bool,
) -> *const c_char {
    unsafe {
        let (bytes, safe_schema, limits) = {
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
                let (d, o) = (&mut *decl, &mut *off);
                *o = is_off;
                copy_slice_to_arr(&parsed.dims, &mut d.dim, &mut d.ndims);
                copy_slice_to_arr(&parsed.meas, &mut d.meas, &mut d.nmeas);
                copy_slice_to_arr(&parsed.dist, &mut d.dist, &mut d.ndist);
                copy_slice_to_arr(&parsed.rdims, &mut d.rdim, &mut d.nrdims);
                copy_slice_to_arr(&parsed.rmeas, &mut d.rmeas, &mut d.nrmeas);
                ptr::null()
            }
            Err(msg) => host_alloc_cstr(&msg),
        }
    }
}
pub(crate) unsafe fn sift_preagg_bucket_check(
    d: *const SiftColDef,
    name: *const c_char,
    cut: *const f64,
) -> *const c_char {
    let (col, nm, cuts) = unsafe { (c_col_to_safe(&*d), cstr_str(name), [*cut, *cut.add(1)]) };
    match bucket_check(&col, nm, cuts) {
        Ok(()) => ptr::null(),
        Err(e) => host_alloc_cstr(&e.to_string()),
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_buckets_parse(
    opt: *const c_char,
    schema: *const SiftColSchema,
    strict: bool,
    decl: *mut SiftPreaggDecl,
) -> *const c_char {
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
        Err(msg) => host_alloc_cstr(&msg),
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_decl_any(decl: *const SiftPreaggDecl) -> bool {
    let d = unsafe { &*decl };
    d.ndims > 0 || d.ndist > 0 || d.nrdims > 0 || d.nbuckets > 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_decl_distinct(
    decl: *const SiftPreaggDecl,
    leaf: c_int,
) -> bool {
    let Some(d) = (unsafe { decl.as_ref() }) else {
        return false;
    };
    let n = (d.ndist.max(0) as usize).min(d.dist.len());
    d.dist[..n].contains(&leaf)
}
pub unsafe extern "C" fn sift_preagg_decl_dim(decl: *const SiftPreaggDecl, leaf: c_int) -> bool {
    let Some(d) = (unsafe { decl.as_ref() }) else {
        return false;
    };
    let nd = (d.ndims.max(0) as usize).min(d.dim.len());
    let nr = (d.nrdims.max(0) as usize).min(d.rdim.len());
    d.dim[..nd].contains(&leaf) || d.rdim[..nr].contains(&leaf)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cube_declared(
    decl: *const SiftPreaggDecl,
    cd: *const SiftPreaggCubeDesc,
) -> bool {
    unsafe {
        let (Some(d), c) = (decl.as_ref(), &*cd) else {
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
}
