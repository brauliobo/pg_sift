use core::ffi::{CStr, c_char};
use core::ptr;
use sift_f2_agg::f2_root::check_sections::{
    AuxExternalHooks, AuxGranDesc, AuxPartView, SEC_DICTS, SEC_POINT, SEC_PREAGG, SEC_RANGE_ZONES, SEC_TID_INDEX,
    SEC_TID_OFFSETS, SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES, aux_check_absent, check_dicts, check_point, check_preagg,
    check_range_zones, check_schema, check_tid_index, check_tid_offsets, check_variant_exc, check_vers, check_zones,
};
const GRAN_DESC_BYTES: usize = 64;
#[repr(C)]
#[derive(Debug)]
pub struct F2RsAuxPartC {
    pub ngranules: u32,
    pub ncols: u16,
    pub nderived: u16,
    pub derived_n: [u32; 2],
    pub dir_raw: *const u8,
    pub dict_n: *const u32,
    pub compact_vers: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct F2RsAuxSchemaOutC {
    pub ncols: i32,
    pub nsort: i32,
    pub sort_cols: [u16; 8],
    pub sort_flags: [u8; 8],
    pub has_ids: bool,
    pub ids_off: u64,
}
fn load_gran_descs(p: &F2RsAuxPartC) -> Vec<AuxGranDesc> {
    let ng = p.ngranules as usize;
    if p.dir_raw.is_null() || ng == 0 {
        return Vec::new();
    }
    let raw = unsafe { sift_pg_base::guard::opt_slice(p.dir_raw, ng * GRAN_DESC_BYTES) };
    let mut out = Vec::with_capacity(ng);
    for g in 0..ng {
        let b = &raw[g * GRAN_DESC_BYTES..];
        let data_len = u32::from_ne_bytes([b[8], b[9], b[10], b[11]]);
        let nrows = u16::from_ne_bytes([b[12], b[13]]);
        let flags = u16::from_ne_bytes([b[14], b[15]]);
        out.push(AuxGranDesc { data_len, nrows, flags });
    }
    out
}
pub fn sift_f2rs_aux_check_absent(p: Option<&F2RsAuxPartC>, tag: u16) -> *const c_char {
    let Some(p) = p else {
        return ptr::null();
    };
    let dir = load_gran_descs(p);
    let view = AuxPartView {
        ngranules: p.ngranules,
        ncols: p.ncols,
        dir: &dir,
        has_km_spec: false,
        dict_n: None,
        nderived: p.nderived,
        derived_n: p.derived_n,
        compact_vers: p.compact_vers,
    };
    aux_check_absent(&view, tag).map_or(ptr::null(), CStr::as_ptr)
}
pub fn sift_f2rs_aux_check_builtin<H: AuxExternalHooks>(
    p: &F2RsAuxPartC,
    tag: u16,
    sec: &[u8],
    len: u64,
    hooks: &mut H,
) -> *const c_char {
    let dir = load_gran_descs(p);
    let dict_n = if p.dict_n.is_null() {
        None
    } else {
        Some(unsafe { sift_pg_base::guard::opt_slice(p.dict_n, p.ncols as usize) })
    };
    let view = AuxPartView {
        ngranules: p.ngranules,
        ncols: p.ncols,
        dir: &dir,
        has_km_spec: false,
        dict_n,
        nderived: p.nderived,
        derived_n: p.derived_n,
        compact_vers: p.compact_vers,
    };
    let res = match tag {
        SEC_ZONES => check_zones(&view, len),
        SEC_TID_INDEX => check_tid_index(&view, sec),
        SEC_TID_OFFSETS => check_tid_offsets(&view, sec),
        SEC_VERS => check_vers(&view, sec, hooks),
        SEC_RANGE_ZONES => check_range_zones(&view, sec),
        SEC_VARIANT_EXC => check_variant_exc(&view, sec),
        SEC_DICTS => check_dicts(&view, sec),
        SEC_POINT => check_point(&view, sec),
        SEC_PREAGG => check_preagg(&view, sec, hooks),
        _ => None,
    };
    res.map_or(ptr::null(), CStr::as_ptr)
}
pub fn sift_f2rs_aux_schema(ncols: u16, sec: &[u8], out: Option<&mut F2RsAuxSchemaOutC>) -> *const c_char {
    let Some(o) = out else {
        return ptr::null();
    };
    match check_schema(ncols, sec) {
        Ok(s) => {
            o.ncols = s.ncols;
            o.nsort = s.nsort;
            o.sort_cols = s.sort_cols;
            o.sort_flags = s.sort_flags;
            o.has_ids = s.ids_off.is_some();
            o.ids_off = s.ids_off.unwrap_or(0) as u64;
            ptr::null()
        }
        Err(msg) => msg.as_ptr(),
    }
}
