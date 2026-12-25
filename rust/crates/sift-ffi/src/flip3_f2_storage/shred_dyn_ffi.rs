//! C-ABI FFI exports for Format 2.1/2.5 dynamic JSONB shredding
//! (`src/col/shred/{dyn.c,dyn_io.c}`), backed by `sift_shred::dyn_jsonb` +
//! `sift_shred::dyn_wire` + `CAbiHost`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shred::dyn_jsonb::{
    DynBuilder, DynConfig, DynPart, DynStats, DynTypeTag, DynValue, DynZone, SIFT_DYN_Z_HAS_INT,
    SIFT_DYN_Z_HAS_STR, dyn_bloom_i64, dyn_bloom_str,
};
use sift_shred::jsonb::JsonbContainer;

use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::flip3_f2_storage::codec_ffi::export_vec_buf;

/// Exact 80-byte C-ABI mirror of `SiftDynZone` in `src/col/shred/dyn.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDynZone {
    pub imin: i64,
    pub imax: i64,
    pub fmin: f64,
    pub fmax: f64,
    pub bloom: u64,
    pub str_min_len: u32,
    pub str_max_len: u32,
    pub n_present: u32,
    pub n_null: u32,
    pub n_int: u32,
    pub n_float: u32,
    pub n_str: u32,
    pub n_blob: u32,
    pub type_mask: u16,
    pub flags: u16,
    pub pad: u32,
}

impl From<&DynZone> for CSiftDynZone {
    fn from(z: &DynZone) -> Self {
        Self {
            imin: z.imin,
            imax: z.imax,
            fmin: z.fmin,
            fmax: z.fmax,
            bloom: z.bloom,
            str_min_len: z.str_min_len,
            str_max_len: z.str_max_len,
            n_present: z.n_present,
            n_null: z.n_null,
            n_int: z.n_int,
            n_float: z.n_float,
            n_str: z.n_str,
            n_blob: z.n_blob,
            type_mask: z.type_mask,
            flags: z.flags,
            pad: z.pad,
        }
    }
}

/// C-ABI mirror of `SiftDynValue` in `src/col/shred/dyn.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDynValue {
    pub tag: c_int,
    pub b: bool,
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
}

/// C-ABI mirror of `SiftDynConfig` in `src/col/shred/dyn.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDynConfig {
    pub max_subcols: u32,
    pub min_rows_promote: u32,
    pub granule_rows: u32,
    pub blob_threshold: u32,
    pub jsonb_att: i16,
    pub granule_ends: *const u32,
    pub ngranule_ends: u32,
}

/// C-ABI mirror of `SiftDynStats` in `src/col/shred/dyn.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDynStats {
    pub nrows: u32,
    pub ngranules: u32,
    pub n_distinct_keys: u32,
    pub n_subcols: u32,
    pub raw_input_bytes: u64,
    pub subcol_bytes: u64,
    pub residual_bytes: u64,
    pub blob_bytes: u64,
    pub mixed_type_subcols: u32,
    pub blob_values: u32,
}

impl From<DynStats> for CSiftDynStats {
    fn from(s: DynStats) -> Self {
        Self {
            nrows: s.nrows,
            ngranules: s.ngranules,
            n_distinct_keys: s.n_distinct_keys,
            n_subcols: s.n_subcols,
            raw_input_bytes: s.raw_input_bytes,
            subcol_bytes: s.subcol_bytes,
            residual_bytes: s.residual_bytes,
            blob_bytes: s.blob_bytes,
            mixed_type_subcols: s.mixed_type_subcols,
            blob_values: s.blob_values,
        }
    }
}

struct RsDynBuilder {
    inner: Option<DynBuilder>,
}

struct RsDynPart {
    inner: DynPart,
    c_zones: Vec<Vec<CSiftDynZone>>,
}

impl RsDynPart {
    fn from_part(part: DynPart) -> Self {
        let stats = part.stats();
        let nsub = stats.n_subcols as usize;
        let ngran = stats.ngranules;
        let mut c_zones = Vec::with_capacity(nsub);
        for s in 0..nsub {
            let mut gvec = Vec::with_capacity(ngran as usize);
            for g in 0..ngran {
                if let Some(z) = part.subcol_zone(s, g) {
                    gvec.push(CSiftDynZone::from(z));
                }
            }
            c_zones.push(gvec);
        }
        Self {
            inner: part,
            c_zones,
        }
    }
}

/// Creates a new Rust `DynBuilder` handle (`sift_dyn_builder_create`).
///
/// # Safety
/// `cfg` may be null or point to a valid `SiftDynConfig`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_create(cfg: *const CSiftDynConfig) -> *mut c_void {
    let rust_cfg = if cfg.is_null() {
        DynConfig::default()
    } else {
        // SAFETY: caller guarantees `cfg` points to a valid `CSiftDynConfig`.
        let c = unsafe { *cfg };
        let granule_ends = if c.ngranule_ends > 0 && !c.granule_ends.is_null() {
            // SAFETY: caller guarantees `granule_ends` holds `ngranule_ends` u32s.
            unsafe { slice::from_raw_parts(c.granule_ends, c.ngranule_ends as usize) }.to_vec()
        } else {
            Vec::new()
        };
        DynConfig {
            max_subcols: c.max_subcols,
            min_rows_promote: c.min_rows_promote,
            granule_rows: c.granule_rows,
            blob_threshold: c.blob_threshold,
            jsonb_att: c.jsonb_att,
            granule_ends,
        }
    };
    Box::into_raw(Box::new(RsDynBuilder {
        inner: Some(DynBuilder::new(rust_cfg)),
    }))
    .cast::<c_void>()
}

/// Drops a `RsDynBuilder` handle.
///
/// # Safety
/// `b` must be null or a live handle returned by `sift_rs_dyn_builder_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_drop(b: *mut c_void) {
    if !b.is_null() {
        // SAFETY: reconstructs Box allocated in `sift_rs_dyn_builder_create`.
        drop(unsafe { Box::from_raw(b.cast::<RsDynBuilder>()) });
    }
}

#[inline]
unsafe fn builder_mut<'a>(b: *mut c_void) -> Option<&'a mut DynBuilder> {
    if b.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `b` is a live `RsDynBuilder`.
    unsafe { (*b.cast::<RsDynBuilder>()).inner.as_mut() }
}

/// # Safety
/// `b` must be a live `RsDynBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_begin_row(b: *mut c_void) {
    // SAFETY: `b` validated inside helper.
    if let Some(bld) = unsafe { builder_mut(b) } {
        bld.begin_row();
    }
}

/// # Safety
/// `b` must be a live `RsDynBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_end_row(b: *mut c_void) {
    // SAFETY: `b` validated inside helper.
    if let Some(bld) = unsafe { builder_mut(b) } {
        bld.end_row();
    }
}

#[inline]
unsafe fn slice_bytes<'a>(p: *const c_char, len: u32) -> &'a [u8] {
    {
        // SAFETY: caller guarantees `p` holds `len` readable bytes.
        unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) }
    }
}

/// # Safety
/// `b` is a live `RsDynBuilder`; `key` holds `klen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_put_null(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
) {
    // SAFETY: validated pointers.
    if let Some(bld) = unsafe { builder_mut(b) } {
        // SAFETY: `key` holds `klen` bytes.
        bld.put_null(unsafe { slice_bytes(key, klen) });
    }
}

/// # Safety
/// `b` is a live `RsDynBuilder`; `key` holds `klen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_put_bool(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    v: bool,
) {
    // SAFETY: validated pointers.
    if let Some(bld) = unsafe { builder_mut(b) } {
        // SAFETY: `key` holds `klen` bytes.
        bld.put_bool(unsafe { slice_bytes(key, klen) }, v);
    }
}

/// # Safety
/// `b` is a live `RsDynBuilder`; `key` holds `klen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_put_i64(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    v: i64,
) {
    // SAFETY: validated pointers.
    if let Some(bld) = unsafe { builder_mut(b) } {
        // SAFETY: `key` holds `klen` bytes.
        bld.put_i64(unsafe { slice_bytes(key, klen) }, v);
    }
}

/// # Safety
/// `b` is a live `RsDynBuilder`; `key` holds `klen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_put_f64(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    v: f64,
) {
    // SAFETY: validated pointers.
    if let Some(bld) = unsafe { builder_mut(b) } {
        // SAFETY: `key` holds `klen` bytes.
        bld.put_f64(unsafe { slice_bytes(key, klen) }, v);
    }
}

/// # Safety
/// `b` is a live `RsDynBuilder`; `key` holds `klen` bytes; `s` holds `slen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_put_str(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    s: *const c_char,
    slen: u32,
) {
    // SAFETY: validated pointers.
    if let Some(bld) = unsafe { builder_mut(b) } {
        // SAFETY: `key` and `s` hold `klen` and `slen` bytes.
        bld.put_str(unsafe { slice_bytes(key, klen) }, unsafe {
            slice_bytes(s, slen)
        });
    }
}

/// # Safety
/// `b` is a live `RsDynBuilder`; `key` holds `klen` bytes; `raw` holds `rlen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_put_raw_json(
    b: *mut c_void,
    key: *const c_char,
    klen: u32,
    tag: c_int,
    raw: *const c_char,
    rlen: u32,
) {
    let Some(t) = u8::try_from(tag).ok().and_then(DynTypeTag::from_u8) else {
        return;
    };
    // SAFETY: validated pointers.
    if let Some(bld) = unsafe { builder_mut(b) } {
        // SAFETY: `key` and `raw` hold `klen` and `rlen` bytes.
        bld.put_raw_json(unsafe { slice_bytes(key, klen) }, t, unsafe {
            slice_bytes(raw, rlen)
        });
    }
}

/// Ingests a raw PostgreSQL `JsonbContainer` byte slice as one row.
///
/// # Safety
/// `b` is a live `RsDynBuilder`; `jb_bytes` is null or holds `jb_len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_add_jsonb_bytes(
    b: *mut c_void,
    jb_bytes: *const u8,
    jb_len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: validated inside helper.
        let bld = unsafe { builder_mut(b) }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_dyn_builder_add_jsonb: null or finished builder".to_owned(),
        })?;
        if jb_bytes.is_null() || jb_len == 0 {
            bld.add_jsonb(None)?;
        } else {
            // SAFETY: caller guarantees `jb_bytes` holds `jb_len` readable bytes.
            let raw = unsafe { slice::from_raw_parts(jb_bytes, jb_len) };
            let container = JsonbContainer::parse(raw)?;
            bld.add_jsonb(Some(&container))?;
        }
        Ok(())
    })
}

/// Finalizes a `RsDynBuilder` into an opaque `RsDynPart` handle.
///
/// # Safety
/// `b` must be a live `RsDynBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_builder_finish(b: *mut c_void) -> *mut c_void {
    if b.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `b` is a live `RsDynBuilder`.
    let bld_opt = unsafe { &mut (*b.cast::<RsDynBuilder>()).inner };
    let Some(bld) = bld_opt.take() else {
        return ptr::null_mut();
    };
    let part = bld.finish();
    Box::into_raw(Box::new(RsDynPart::from_part(part))).cast::<c_void>()
}

/// Drops a `RsDynPart` handle.
///
/// # Safety
/// `p` must be null or a live `RsDynPart` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_part_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: reconstructs Box allocated in `finish` / `deserialize`.
        drop(unsafe { Box::from_raw(p.cast::<RsDynPart>()) });
    }
}

/// # Safety
/// `p` must be a live `RsDynPart` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_part_stats(p: *const c_void) -> CSiftDynStats {
    if p.is_null() {
        return CSiftDynStats::default();
    }
    // SAFETY: caller passes a valid `RsDynPart`.
    CSiftDynStats::from(unsafe { &*p.cast::<RsDynPart>() }.inner.stats())
}

/// # Safety
/// `p` must be a live `RsDynPart` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_part_attno(p: *const c_void) -> i16 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: caller passes a valid `RsDynPart`.
    unsafe { &*p.cast::<RsDynPart>() }.inner.attno()
}

/// # Safety
/// `p` is a live `RsDynPart`; `key` holds `klen` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_find_subcol(
    p: *const c_void,
    key: *const c_char,
    klen: u32,
) -> c_int {
    if p.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees `p` and `key` are valid.
    let part = unsafe { &*p.cast::<RsDynPart>() };
    // SAFETY: `key` holds `klen` readable bytes.
    let k = unsafe { slice_bytes(key, klen) };
    part.inner.find_subcol(k).map_or(-1, |idx| idx as c_int)
}

/// # Safety
/// `p` is a live `RsDynPart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_subcol_type_mask(p: *const c_void, subcol: c_int) -> u16 {
    if p.is_null() || subcol < 0 {
        return 0;
    }
    // SAFETY: caller passes a valid `RsDynPart`.
    unsafe { &*p.cast::<RsDynPart>() }
        .inner
        .subcol_type_mask(subcol as usize)
}

/// # Safety
/// `p` is a live `RsDynPart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_subcol_zone(
    p: *const c_void,
    subcol: c_int,
    g: u32,
) -> *const CSiftDynZone {
    if p.is_null() || subcol < 0 {
        return ptr::null();
    }
    // SAFETY: caller passes a valid `RsDynPart`.
    let part = unsafe { &*p.cast::<RsDynPart>() };
    part.c_zones
        .get(subcol as usize)
        .and_then(|gv| gv.get(g as usize))
        .map_or(ptr::null(), ptr::from_ref)
}

/// # Safety
/// `z` is null or points to a valid `SiftDynZone`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_zone_may_match_i64(
    z: *const CSiftDynZone,
    lo: i64,
    hi: i64,
) -> bool {
    if z.is_null() {
        return false;
    }
    // SAFETY: `z` validated non-null.
    let zone = unsafe { &*z };
    (zone.flags & SIFT_DYN_Z_HAS_INT) != 0 && zone.imax >= lo && zone.imin <= hi
}

/// # Safety
/// `z` is null or points to a valid `SiftDynZone`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_skip_may_match_i64(z: *const CSiftDynZone, val: i64) -> bool {
    // SAFETY: forwarded to `sift_dyn_zone_may_match_i64`.
    if !unsafe { sift_dyn_zone_may_match_i64(z, val, val) } {
        return false;
    }
    let bits = dyn_bloom_i64(val);
    // SAFETY: `z` validated non-null above.
    (unsafe { (*z).bloom } & bits) == bits
}

/// # Safety
/// `z` is null or points to a valid `SiftDynZone`; `s` holds `slen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dyn_skip_may_match_str(
    z: *const CSiftDynZone,
    s: *const c_char,
    slen: u32,
) -> bool {
    if z.is_null() {
        return false;
    }
    // SAFETY: `z` validated non-null.
    let zone = unsafe { &*z };
    if (zone.flags & SIFT_DYN_Z_HAS_STR) == 0 {
        return false;
    }
    if slen < zone.str_min_len || slen > zone.str_max_len {
        return false;
    }
    // SAFETY: `s` holds `slen` readable bytes.
    let bits = dyn_bloom_str(unsafe { slice_bytes(s, slen) });
    (zone.bloom & bits) == bits
}

/// # Safety
/// `p` is a live `RsDynPart`; `key` holds `klen` bytes; `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_get_value(
    p: *const c_void,
    row: u32,
    key: *const c_char,
    klen: u32,
    out: *mut CSiftDynValue,
) -> bool {
    if p.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `p` and `key` are valid.
    let part = unsafe { &*p.cast::<RsDynPart>() };
    // SAFETY: `key` holds `klen` bytes.
    let k = unsafe { slice_bytes(key, klen) };
    let Some(val) = part.inner.get_value(row, k) else {
        return false;
    };
    let mut cv = CSiftDynValue {
        tag: 0,
        b: false,
        i: 0,
        f: 0.0,
        s: ptr::null(),
        slen: 0,
    };
    match val {
        DynValue::Null => {
            cv.tag = DynTypeTag::Null as c_int;
        }
        DynValue::Bool(b) => {
            cv.tag = DynTypeTag::Bool as c_int;
            cv.b = b;
        }
        DynValue::Int64(i) => {
            cv.tag = DynTypeTag::Int64 as c_int;
            cv.i = i;
        }
        DynValue::Float64(f) => {
            cv.tag = DynTypeTag::Float64 as c_int;
            cv.f = f;
        }
        DynValue::String(s) | DynValue::Array(s) | DynValue::Object(s) | DynValue::Blob(s) => {
            cv.tag = match val {
                DynValue::String(_) => DynTypeTag::String,
                DynValue::Array(_) => DynTypeTag::Array,
                DynValue::Object(_) => DynTypeTag::Object,
                _ => DynTypeTag::Blob,
            } as c_int;
            cv.s = s.as_ptr().cast::<c_char>();
            cv.slen = s.len() as u32;
        }
    }
    // SAFETY: `out` checked non-null.
    unsafe { ptr::write(out, cv) };
    true
}

/// Reconstructs one row into PostgreSQL `JsonbContainer` bytes.
///
/// # Safety
/// `p` is a live `RsDynPart`; `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_reconstruct_jsonb(
    p: *const c_void,
    row: u32,
    found_out: *mut bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !found_out.is_null() {
            // SAFETY: caller guarantees `found_out` is writable.
            unsafe { *found_out = false };
        }
        if p.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees `p` is a live `RsDynPart`.
        let part = unsafe { &*p.cast::<RsDynPart>() };
        if let Some(bytes) = part.inner.reconstruct_jsonb(row)? {
            if !found_out.is_null() {
                // SAFETY: caller guarantees `found_out` is writable.
                unsafe { *found_out = true };
            }
            // SAFETY: caller guarantees `out_*` are writable.
            unsafe { export_vec_buf(bytes, out_ptr, out_len, out_cap) };
        }
        Ok(())
    })
}

/// Serializes a `RsDynPart` (full or zones-only) using `CAbiHost` compression.
///
/// # Safety
/// `p` is a live `RsDynPart`; `out_*` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_serialize(
    p: *const c_void,
    zones_only: bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    if p.is_null() {
        // SAFETY: caller guarantees `out_*` are writable.
        unsafe { export_vec_buf(Vec::new(), out_ptr, out_len, out_cap) };
        return;
    }
    // SAFETY: caller passes a valid `RsDynPart`.
    let part = unsafe { &*p.cast::<RsDynPart>() };
    let wire = if zones_only {
        part.inner.serialize_zones_with_host(&CAbiHost)
    } else {
        part.inner.serialize_with_host(&CAbiHost)
    };
    // SAFETY: caller guarantees `out_*` are writable.
    unsafe { export_vec_buf(wire, out_ptr, out_len, out_cap) };
}

/// Deserializes a `SEC_DYN_JSONB` wire buffer into an opaque `RsDynPart` handle (null on corrupt).
///
/// # Safety
/// `buf` holds `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_dyn_deserialize(buf: *const u8, len: u64) -> *mut c_void {
    if buf.is_null() || len == 0 {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `buf` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(buf, len as usize) };
    match DynPart::deserialize_with_host(raw, &CAbiHost) {
        Ok(part) => Box::into_raw(Box::new(RsDynPart::from_part(part))).cast::<c_void>(),
        Err(_) => ptr::null_mut(),
    }
}
