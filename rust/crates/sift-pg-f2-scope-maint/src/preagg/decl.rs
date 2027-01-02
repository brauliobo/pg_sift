use crate::f2::preagg::pdl::preagg::{
    sift_f2c_limit_preagg_dims, sift_f2c_limit_preagg_meas, sift_f2c_limit_preagg_rleaves,
};
use crate::shared::SiftPreaggCubeDesc;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
pub use sift_abi::col::{SIFT_COLK_GROUP, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_f2_preagg::decl::{DeclLimits, decl_disabled, is_cube_declared, parse_buckets, parse_decl};
use sift_f2_preagg::path::{
    ColDef, ColKind, ColSchema, ColStore, ColType, PATH_FLAG_DERIVED, PATH_FLAG_LOSSY, PATH_FLAG_WIDE, bucket_check,
};
use sift_pg_base::pg::mem::alloc_typed;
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
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) host_alloc_cstr(s: &str) -> *const c_char => { let bytes = s.as_bytes(); { let dst = sift_pg_base::pg::error::callback_result(alloc_typed::<u8>(bytes.len() + 1, false)); sift_pg_base::guard::write_cstr(dst, bytes.as_ref()); dst.cast::<c_char>() } };
}
pub(crate) unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() { &[] } else { unsafe { CStr::from_ptr(p).to_bytes() } }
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
        kind: if d.kind == SIFT_COLK_GROUP { ColKind::Group } else { ColKind::Scalar },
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

crate::scope::store::pg::pg_safe_fns! {
    pub(crate) c_col_to_safe(d: &SiftColDef) -> ColDef => { let (name_b, path_b) = { (d.name_bytes(), d.path_bytes()) }; let mut col = c_col_to_safe_meta(d); col.name = bytes_to_string(name_b); col.path = (!path_b.is_empty()).then(|| bytes_to_string(path_b)); col };
}
pub(crate) fn c_schema_to_safe(s: Option<&SiftColSchema>) -> Option<ColSchema> {
    let sr = s?;
    let cols = sr.cols().iter().map(|d| c_col_to_safe(d)).collect();
    Some(ColSchema { cols })
}
fn copy_slice_to_arr(src: &[i32], dst: &mut [c_int], count_out: &mut c_int) {
    let n = src.len().min(dst.len());
    dst[..n].copy_from_slice(&src[..n]);
    *count_out = n as i32;
}
pub extern "C" fn sift_preagg_decl_disabled(opt: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>) -> bool {
    opt.is_some_and(|p| decl_disabled(unsafe { cstr_bytes(p.as_ptr().cast_const()) }))
}
pub extern "C" fn sift_preagg_decl_parse(
    opt: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    schema: Option<&SiftColSchema>,
    strict: bool,
    decl: &mut SiftPreaggDecl,
    off: &mut bool,
) -> *const c_char {
    *decl = sift_pg_base::zero::FromZeros::new_zeroed();
    *off = false;
    let bytes = opt.map_or(&[][..], |p| unsafe { cstr_bytes(p.as_ptr().cast_const()) });
    let safe_schema = c_schema_to_safe(schema);
    let limits = DeclLimits {
        max_dims: sift_f2c_limit_preagg_dims().max(0) as usize,
        max_meas: sift_f2c_limit_preagg_meas().max(0) as usize,
        max_rleaves: sift_f2c_limit_preagg_rleaves().max(0) as usize,
    };
    match parse_decl(bytes, safe_schema.as_ref(), strict, limits) {
        Ok((parsed, is_off)) => {
            *off = is_off;
            copy_slice_to_arr(&parsed.dims, &mut decl.dim, &mut decl.ndims);
            copy_slice_to_arr(&parsed.meas, &mut decl.meas, &mut decl.nmeas);
            copy_slice_to_arr(&parsed.dist, &mut decl.dist, &mut decl.ndist);
            copy_slice_to_arr(&parsed.rdims, &mut decl.rdim, &mut decl.nrdims);
            copy_slice_to_arr(&parsed.rmeas, &mut decl.rmeas, &mut decl.nrmeas);
            ptr::null()
        }
        Err(msg) => host_alloc_cstr(&msg),
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_preagg_bucket_check(d: *const SiftColDef, name: *const c_char, cut: *const f64,) -> *const c_char => { let (col, nm, cuts) = { (c_col_to_safe(&*d), cstr_str(name), [*cut, *cut.add(1)]) }; match bucket_check(&col, nm, cuts) { Ok(()) => ptr::null(), Err(e) => host_alloc_cstr(&e.to_string()), } };
}
pub extern "C" fn sift_preagg_buckets_parse(
    opt: Option<sift_pg_base::pg::borrow::PgRef<'_, c_char>>,
    schema: Option<&SiftColSchema>,
    strict: bool,
    decl: &mut SiftPreaggDecl,
) -> *const c_char {
    decl.nbuckets = 0;
    let Some(opt) = opt else {
        return ptr::null();
    };
    let bytes = unsafe { cstr_bytes(opt.as_ptr().cast_const()) };
    let safe_schema = c_schema_to_safe(schema);
    let max_rl = sift_f2c_limit_preagg_rleaves().max(0) as usize;
    match parse_buckets(bytes, safe_schema.as_ref(), strict, max_rl) {
        Ok((bleaf, bcut)) => {
            let n = bleaf.len().min(SIFT_PREAGG_MAX_RLEAVES);
            decl.bleaf[..n].copy_from_slice(&bleaf[..n]);
            decl.bcut[..n].copy_from_slice(&bcut[..n]);
            decl.nbuckets = n as i32;
            ptr::null()
        }
        Err(msg) => host_alloc_cstr(&msg),
    }
}
pub extern "C" fn sift_preagg_decl_any(decl: &SiftPreaggDecl) -> bool {
    decl.ndims > 0 || decl.ndist > 0 || decl.nrdims > 0 || decl.nbuckets > 0
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_preagg_decl_distinct(decl: Option<&SiftPreaggDecl>, leaf: c_int) -> bool {
    let Some(d) = decl else {
        return false;
    };
    let n = (d.ndist.max(0) as usize).min(d.dist.len());
    d.dist.get(..n).is_some_and(|s| s.contains(&leaf))
}
crate::scope::store::pg::pg_safe_fns! {
    pub sift_preagg_decl_dim(decl: *const SiftPreaggDecl, leaf: c_int) -> bool => { let Some(d) = ({ decl.as_ref() }) else { return false; }; let nd = (d.ndims.max(0) as usize).min(d.dim.len()); let nr = (d.nrdims.max(0) as usize).min(d.rdim.len()); d.dim[..nd].contains(&leaf) || d.rdim[..nr].contains(&leaf) };
}
pub extern "C" fn sift_preagg_cube_declared(decl: Option<&SiftPreaggDecl>, cd: &SiftPreaggCubeDesc) -> bool {
    let Some(d) = decl else {
        return false;
    };
    let nr = (d.nrdims.max(0) as usize).min(d.rdim.len());
    let nd = usize::from(cd.ndims).min(cd.dim_leaf.len());
    is_cube_declared(d.ndims, d.ndist, &d.rdim[..nr], d.nbuckets, cd.flags, cd.bin_meas, &cd.dim_leaf[..nd])
}
