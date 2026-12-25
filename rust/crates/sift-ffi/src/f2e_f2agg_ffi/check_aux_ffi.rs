//! Thin `extern "C"` FFI bridge for `src/col/f2/check_aux.c` and `src/col/f2/check_chunks.c`.
//! All validation logic lives in `#![forbid(unsafe_code)]` `sift_f2_agg::f2_root::{check_aux, check_chunks}`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use crate::guard::opt_slice;
use sift_f2_agg::f2_root::check_aux::{
    AuxExternalHooks, AuxGranDesc, AuxPartView, SEC_DICTS, SEC_POINT, SEC_PREAGG, SEC_RANGE_ZONES,
    SEC_TID_INDEX, SEC_TID_OFFSETS, SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES, aux_check_absent,
    aux_checked, check_dicts, check_point, check_preagg, check_range_zones, check_schema,
    check_tid_index, check_tid_offsets, check_variant_exc, check_vers, check_zones,
};
use sift_f2_agg::f2_root::check_chunks::{
    check_f8_zone_values, check_fsst_integrity, check_int_zone_values, check_key_present_rows,
    check_list_len_body, check_zone_header_meta, chunk_val_class,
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

type PushBytesFn = unsafe extern "C" fn(*mut c_void, *const u8, u32);

#[repr(C)]
#[derive(Debug)]
pub struct F2RsAuxHooksC {
    pub check_vers_v2: Option<unsafe extern "C" fn(*const u8, u64, u64) -> *const c_char>,
    pub check_dist_packed: Option<unsafe extern "C" fn(*const u8, *const u8, u32) -> bool>,
    pub check_sketch_spec: Option<unsafe extern "C" fn(*const u8, u16) -> bool>,
    pub check_sketch_blob: Option<unsafe extern "C" fn(bool, *const u8, u32) -> bool>,
    pub unpack_byte_dir_gran: Option<
        unsafe extern "C" fn(
            bool,
            *const u8,
            *const u8,
            u32,
            *mut c_void,
            PushBytesFn,
            *mut u32,
        ) -> bool,
    >,
    pub preagg_compat: Option<unsafe extern "C" fn(u16, u32, *const u8, *mut u64) -> bool>,
    pub unpack_group_hdr: Option<unsafe extern "C" fn(u16, *const u8, *mut u16, *mut i64)>,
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

unsafe extern "C" fn push_vec_bytes(ctx: *mut c_void, ptr_in: *const u8, len: u32) {
    if ctx.is_null() || ptr_in.is_null() || len == 0 {
        return;
    }
    // SAFETY: `ctx` is `&mut Vec<u8>` passed by `CHooks::unpack_byte_dir_gran`.
    unsafe {
        let out = &mut *(ctx as *mut Vec<u8>);
        let slice = core::slice::from_raw_parts(ptr_in, len as usize);
        out.extend_from_slice(slice);
    }
}

struct CHooks {
    c: F2RsAuxHooksC,
}

impl AuxExternalHooks for CHooks {
    fn check_vers_v2(&mut self, sec: &[u8], rows: u64) -> Option<&'static CStr> {
        let f = self.c.check_vers_v2?;
        // SAFETY: callback returns NULL or a static NUL-terminated C string literal.
        unsafe {
            let p = f(sec.as_ptr(), sec.len() as u64, rows);
            if p.is_null() {
                None
            } else {
                Some(CStr::from_ptr(p))
            }
        }
    }

    fn check_dist_packed(&mut self, ref_bytes: &[u8; 8], set: &[u8]) -> bool {
        let Some(f) = self.c.check_dist_packed else {
            return false;
        };
        let ptr_set = if set.is_empty() {
            ptr::null()
        } else {
            set.as_ptr()
        };
        // SAFETY: callback inspects `ref_bytes` (8 bytes) and `set[..len]`.
        unsafe { f(ref_bytes.as_ptr(), ptr_set, set.len() as u32) }
    }

    fn check_sketch_spec(&mut self, spec_bytes: &[u8; 8], ncols: u16) -> bool {
        let Some(f) = self.c.check_sketch_spec else {
            return false;
        };
        // SAFETY: callback inspects 8-byte `SiftPreaggSketchSpec`.
        unsafe { f(spec_bytes.as_ptr(), ncols) }
    }

    fn check_sketch_blob(&mut self, is_hll: bool, blob: &[u8]) -> bool {
        let Some(f) = self.c.check_sketch_blob else {
            return false;
        };
        // SAFETY: callback validates `blob[..len]`.
        unsafe { f(is_hll, blob.as_ptr(), blob.len() as u32) }
    }

    fn unpack_byte_dir_gran(
        &mut self,
        is_soa: bool,
        cd_raw: &[u8],
        raw: &[u8],
        out: &mut Vec<u8>,
    ) -> Option<u32> {
        let f = self.c.unpack_byte_dir_gran?;
        let mut gc = 0u32;
        let ctx = (out as *mut Vec<u8>).cast::<c_void>();
        // SAFETY: `cd_raw` is 152-byte `SiftPreaggCubeDesc`; `raw` is valid granule payload.
        let ok = unsafe {
            f(
                is_soa,
                cd_raw.as_ptr(),
                raw.as_ptr(),
                raw.len() as u32,
                ctx,
                push_vec_bytes,
                &mut gc,
            )
        };
        ok.then_some(gc)
    }
}

/// # Safety
/// `p.dir_raw` covers `p.ngranules * 64` bytes when non-null.
unsafe fn load_gran_descs(p: &F2RsAuxPartC) -> Vec<AuxGranDesc> {
    let ng = p.ngranules as usize;
    if p.dir_raw.is_null() || ng == 0 {
        return Vec::new();
    }
    // SAFETY: caller guarantees `dir_raw` covers `ng * 64` bytes.
    let raw = unsafe { core::slice::from_raw_parts(p.dir_raw, ng * GRAN_DESC_BYTES) };
    let mut out = Vec::with_capacity(ng);
    for g in 0..ng {
        let b = &raw[g * GRAN_DESC_BYTES..];
        let data_len = u32::from_ne_bytes([b[8], b[9], b[10], b[11]]);
        let nrows = u16::from_ne_bytes([b[12], b[13]]);
        let flags = u16::from_ne_bytes([b[14], b[15]]);
        out.push(AuxGranDesc {
            data_len,
            nrows,
            flags,
        });
    }
    out
}

pub extern "C" fn sift_f2rs_aux_checked(tag: u16) -> bool {
    aux_checked(tag)
}

/// # Safety
/// `p` must be a valid `F2RsAuxPartC`.
pub unsafe extern "C" fn sift_f2rs_aux_check_absent(
    p: *const F2RsAuxPartC,
    tag: u16,
) -> *const c_char {
    // SAFETY: caller guarantees `p` and `p.dir_raw` are valid when non-null.
    let (p, dir) = unsafe {
        let Some(p) = p.as_ref() else {
            return ptr::null();
        };
        (p, load_gran_descs(p))
    };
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

/// # Safety
/// `p`, `sec`, `hooks` must be valid for their declared lengths.
pub unsafe extern "C" fn sift_f2rs_aux_check_builtin(
    p: *const F2RsAuxPartC,
    tag: u16,
    sec: *const u8,
    len: u64,
    hooks: *const F2RsAuxHooksC,
) -> *const c_char {
    // SAFETY: caller guarantees `p`, `sec`, `hooks`, and embedded slice pointers are valid.
    let (p, h, dir, dict_n, sec_bytes) = unsafe {
        let (Some(p), Some(h)) = (p.as_ref(), hooks.as_ref()) else {
            return ptr::null();
        };
        let dir = load_gran_descs(p);
        let dict_n = if p.dict_n.is_null() {
            None
        } else {
            Some(core::slice::from_raw_parts(p.dict_n, p.ncols as usize))
        };
        (p, h, dir, dict_n, opt_slice(sec, len as usize))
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
    let mut ch = CHooks {
        c: F2RsAuxHooksC {
            check_vers_v2: h.check_vers_v2,
            check_dist_packed: h.check_dist_packed,
            check_sketch_spec: h.check_sketch_spec,
            check_sketch_blob: h.check_sketch_blob,
            unpack_byte_dir_gran: h.unpack_byte_dir_gran,
            preagg_compat: h.preagg_compat,
            unpack_group_hdr: h.unpack_group_hdr,
        },
    };
    let res = match tag {
        SEC_ZONES => check_zones(&view, len),
        SEC_TID_INDEX => check_tid_index(&view, sec_bytes),
        SEC_TID_OFFSETS => check_tid_offsets(&view, sec_bytes),
        SEC_VERS => check_vers(&view, sec_bytes, &mut ch),
        SEC_RANGE_ZONES => check_range_zones(&view, sec_bytes),
        SEC_VARIANT_EXC => check_variant_exc(&view, sec_bytes),
        SEC_DICTS => check_dicts(&view, sec_bytes),
        SEC_POINT => check_point(&view, sec_bytes),
        SEC_PREAGG => check_preagg(&view, sec_bytes, &mut ch),
        _ => None,
    };
    res.map_or(ptr::null(), CStr::as_ptr)
}

/// # Safety
/// `sec` covers `len` bytes and `out` is a valid pointer.
pub unsafe extern "C" fn sift_f2rs_aux_schema(
    ncols: u16,
    sec: *const u8,
    len: u64,
    out: *mut F2RsAuxSchemaOutC,
) -> *const c_char {
    // SAFETY: caller guarantees `sec` covers `len` bytes and `out` is valid when non-null.
    let (o, sec_bytes) = unsafe {
        let Some(o) = out.as_mut() else {
            return ptr::null();
        };
        (o, opt_slice(sec, len as usize))
    };
    match check_schema(ncols, sec_bytes) {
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

// ---- check_chunks.c ----

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_chunk_val_class(enc: u16) -> u8 {
    chunk_val_class(enc)
}

/// # Safety
/// `checkpoints` (optional), `offs`, `lens` must cover their counts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_check_fsst(
    nnonnull: i32,
    checkpoint_rows: i32,
    checkpoints: *const u32,
    offs: *const u32,
    lens: *const u32,
    raw_bytes: u32,
    detail_out: *mut u64,
) -> u8 {
    let nn = nnonnull.max(0) as usize;
    let cpr = checkpoint_rows.max(0) as usize;
    // SAFETY: caller guarantees slice lengths and valid optional `detail_out`.
    unsafe {
        let cp = if checkpoints.is_null() || cpr == 0 {
            None
        } else {
            Some(core::slice::from_raw_parts(
                checkpoints,
                nn.div_ceil(cpr) + 1,
            ))
        };
        match check_fsst_integrity(
            nn,
            cpr,
            cp,
            opt_slice(offs, nn),
            opt_slice(lens, nn),
            raw_bytes,
        ) {
            Ok(()) => 0,
            Err((code, det)) => {
                if let Some(d) = detail_out.as_mut() {
                    *d = det;
                }
                code
            }
        }
    }
}

/// # Safety
/// `body` covers `body_len`, `block_elem_off` covers `(nrows+63)/64 + 1`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_check_list_len(
    nrows: u32,
    body: *const u8,
    body_len: u32,
    layout_nelems: u32,
    max_gran_rows: u32,
    block_elem_off: *const u32,
) -> u8 {
    let nb = (nrows as usize).div_ceil(64) + 1;
    // SAFETY: caller guarantees `body` and `block_elem_off` bounds.
    unsafe {
        check_list_len_body(
            nrows,
            opt_slice(body, body_len as usize),
            layout_nelems,
            max_gran_rows,
            opt_slice(block_elem_off, nb),
        )
    }
}

/// # Safety
/// `bitmap` covers `(nrows+7)/8` bytes when `mode == 3`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_check_key_rows(
    nrows: u32,
    mode: u16,
    count: u16,
    npresent: u32,
    bitmap: *const u8,
    counted_out: *mut u32,
) -> u8 {
    // SAFETY: caller guarantees `bitmap` covers `(nrows+7)/8` bytes and `counted_out` is valid when non-null.
    unsafe {
        let bm = opt_slice(bitmap, (nrows as usize).div_ceil(8));
        match check_key_present_rows(nrows, mode, count, npresent, bm) {
            Ok(()) => 0,
            Err((code, cnt)) => {
                if let Some(c) = counted_out.as_mut() {
                    *c = cnt;
                }
                code
            }
        }
    }
}

/// # Safety
/// `vals` covers `nn` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_check_int_zone(
    z_flags: u32,
    z_min: i64,
    z_max: i64,
    vals: *const i64,
    nn: i32,
) -> bool {
    // SAFETY: caller guarantees `vals` covers `nn` entries.
    let vs = unsafe { opt_slice(vals, nn.max(0) as usize) };
    check_int_zone_values(z_flags, z_min, z_max, vs)
}

/// # Safety
/// `vals` covers `nn` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_check_f8_zone(
    z_flags: u32,
    z_fmin: f64,
    z_fmax: f64,
    vals: *const f64,
    nn: i32,
) -> bool {
    // SAFETY: caller guarantees `vals` covers `nn` entries.
    let vs = unsafe { opt_slice(vals, nn.max(0) as usize) };
    check_f8_zone_values(z_flags, z_fmin, z_fmax, vs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_check_zone_meta(
    z_nnull: u32,
    z_flags: u32,
    enc: u16,
    nrows: u32,
    nnonnull: u32,
) -> u8 {
    check_zone_header_meta(z_nnull, z_flags, enc, nrows, nnonnull)
}
