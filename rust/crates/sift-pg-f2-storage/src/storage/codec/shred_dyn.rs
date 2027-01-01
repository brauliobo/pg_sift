use crate::c::CAbiHost;
pub use crate::f2::storage::abi::{CSiftDynStats, CSiftDynZone};
use crate::f2::storage::codec::core::export_vec_buf;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
pub use sift_pg_col::host::types::CSiftDynConfig;
use sift_shred::dyn_jsonb::{
    DynBuilder, DynConfig, DynPart, DynTypeTag, DynValue, SIFT_DYN_Z_HAS_INT, SIFT_DYN_Z_HAS_STR, dyn_bloom_i64,
    dyn_bloom_str,
};
use sift_shred::jsonb::JsonbContainer;
/// C-ABI mirror of `SiftDynValue` in `src/col/shred/ffi.h`.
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
pub(crate) struct RsDynBuilder {
    inner: Option<DynBuilder>,
}
pub(crate) struct RsDynPart {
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
        Self { inner: part, c_zones }
    }
}
pub unsafe fn sift_rs_dyn_builder_create(cfg: *const CSiftDynConfig) -> *mut c_void {
    unsafe {
        let rust_cfg = if cfg.is_null() {
            DynConfig::default()
        } else {
            let c = *cfg;
            let granule_ends = if c.ngranule_ends > 0 && !c.granule_ends.is_null() {
                (sift_pg_base::guard::opt_slice(c.granule_ends, c.ngranule_ends as usize)).to_vec()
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
        Box::into_raw(Box::new(RsDynBuilder { inner: Some(DynBuilder::new(rust_cfg)) })).cast()
    }
}
pub unsafe fn sift_rs_dyn_builder_drop(b: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(b.cast::<RsDynBuilder>()) };
}
#[inline]
pub(crate) fn builder_mut(builder: Option<&mut RsDynBuilder>) -> Option<&mut DynBuilder> {
    builder?.inner.as_mut()
}
pub unsafe fn sift_rs_dyn_builder_begin_row(b: *mut c_void) {
    if let Some(bld) = unsafe { builder_mut(b.cast::<RsDynBuilder>().as_mut()) } {
        bld.begin_row();
    }
}
pub unsafe fn sift_rs_dyn_builder_end_row(b: *mut c_void) {
    if let Some(bld) = unsafe { builder_mut(b.cast::<RsDynBuilder>().as_mut()) } {
        bld.end_row();
    }
}
#[inline]
pub(crate) unsafe fn slice_bytes<'a>(p: *const c_char, len: u32) -> &'a [u8] {
    unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) }
}
pub unsafe fn sift_rs_dyn_builder_add_jsonb_bytes(
    b: *mut c_void,
    jb_bytes: *const u8,
    jb_len: usize,
) -> Result<(), SiftError> {
    unsafe {
        let bld = builder_mut(b.cast::<RsDynBuilder>().as_mut())
            .ok_or_else(|| SiftError::invalid("sift_dyn_builder_add_jsonb: null or finished builder"))?;
        if jb_bytes.is_null() || jb_len == 0 {
            bld.add_jsonb(None)?;
        } else {
            let raw = sift_pg_base::guard::opt_slice(jb_bytes, jb_len);
            let container = JsonbContainer::parse(raw)?;
            bld.add_jsonb(Some(&container))?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_dyn_builder_finish(b: *mut c_void) -> *mut c_void {
    if b.is_null() {
        return ptr::null_mut();
    }
    let bld_opt = unsafe { &mut (*b.cast::<RsDynBuilder>()).inner };
    let Some(bld) = bld_opt.take() else {
        return ptr::null_mut();
    };
    let part = bld.finish();
    Box::into_raw(Box::new(RsDynPart::from_part(part))).cast()
}
pub unsafe fn sift_rs_dyn_part_drop(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsDynPart>()) };
}
pub unsafe fn sift_rs_dyn_part_stats(p: *const c_void) -> CSiftDynStats {
    if p.is_null() {
        return CSiftDynStats::default();
    }
    CSiftDynStats::from(unsafe { &*p.cast::<RsDynPart>() }.inner.stats())
}
pub(crate) fn sift_rs_dyn_part_attno(p: Option<&RsDynPart>) -> i16 {
    p.map_or(0, |part| part.inner.attno())
}
pub unsafe fn sift_rs_dyn_find_subcol(p: *const c_void, key: *const c_char, klen: u32) -> c_int {
    unsafe {
        if p.is_null() {
            return -1;
        }
        let part = &*p.cast::<RsDynPart>();
        let k = slice_bytes(key, klen);
        part.inner.find_subcol(k).map_or(-1, |idx| idx as i32)
    }
}
pub(crate) fn sift_rs_dyn_subcol_type_mask(p: Option<&RsDynPart>, subcol: c_int) -> u16 {
    match (p, usize::try_from(subcol)) {
        (Some(part), Ok(index)) => part.inner.subcol_type_mask(index),
        _ => 0,
    }
}
pub unsafe fn sift_rs_dyn_subcol_zone(p: *const c_void, subcol: c_int, g: u32) -> *const CSiftDynZone {
    if p.is_null() || subcol < 0 {
        return ptr::null();
    }
    let part = unsafe { &*p.cast::<RsDynPart>() };
    part.c_zones.get(subcol as usize).and_then(|gv| gv.get(g as usize)).map_or(ptr::null(), ptr::from_ref)
}
pub unsafe extern "C" fn sift_dyn_zone_may_match_i64(z: *const CSiftDynZone, lo: i64, hi: i64) -> bool {
    if z.is_null() {
        return false;
    }
    let zone = unsafe { &*z };
    (zone.flags & SIFT_DYN_Z_HAS_INT) != 0 && zone.imax >= lo && zone.imin <= hi
}
pub unsafe fn sift_dyn_skip_may_match_i64(z: *const CSiftDynZone, val: i64) -> bool {
    unsafe {
        if !sift_dyn_zone_may_match_i64(z, val, val) {
            return false;
        }
        let bits = dyn_bloom_i64(val);
        ((*z).bloom & bits) == bits
    }
}
pub unsafe extern "C" fn sift_dyn_skip_may_match_str(z: *const CSiftDynZone, s: *const c_char, slen: u32) -> bool {
    unsafe {
        if z.is_null() {
            return false;
        }
        let zone = &*z;
        if (zone.flags & SIFT_DYN_Z_HAS_STR) == 0 {
            return false;
        }
        if slen < zone.str_min_len || slen > zone.str_max_len {
            return false;
        }
        let bits = dyn_bloom_str(slice_bytes(s, slen));
        (zone.bloom & bits) == bits
    }
}
pub(crate) fn sift_rs_dyn_get_value(part: &RsDynPart, row: u32, key: &[u8]) -> Option<CSiftDynValue> {
    let val = part.inner.get_value(row, key)?;
    let mut cv = CSiftDynValue { tag: 0, b: false, i: 0, f: 0.0, s: ptr::null(), slen: 0 };
    match val {
        DynValue::Null => {
            cv.tag = DynTypeTag::Null as i32;
        }
        DynValue::Bool(b) => {
            cv.tag = DynTypeTag::Bool as i32;
            cv.b = b;
        }
        DynValue::Int64(i) => {
            cv.tag = DynTypeTag::Int64 as i32;
            cv.i = i;
        }
        DynValue::Float64(f) => {
            cv.tag = DynTypeTag::Float64 as i32;
            cv.f = f;
        }
        DynValue::String(s) | DynValue::Array(s) | DynValue::Object(s) | DynValue::Blob(s) => {
            cv.tag = match val {
                DynValue::String(_) => DynTypeTag::String,
                DynValue::Array(_) => DynTypeTag::Array,
                DynValue::Object(_) => DynTypeTag::Object,
                _ => DynTypeTag::Blob,
            } as i32;
            cv.s = s.as_ptr().cast::<c_char>();
            cv.slen = s.len() as u32;
        }
    }
    Some(cv)
}
pub unsafe fn sift_rs_dyn_reconstruct_jsonb(
    p: *const c_void,
    row: u32,
    found_out: *mut bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(found_out, false);
        if p.is_null() {
            return Ok(());
        }
        let part = &*p.cast::<RsDynPart>();
        if let Some(bytes) = part.inner.reconstruct_jsonb(row)? {
            sift_pg_base::guard::write_opt(found_out, true);
            export_vec_buf(bytes, out_ptr, out_len, out_cap);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_dyn_serialize(
    p: *const c_void,
    zones_only: bool,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    unsafe {
        if p.is_null() {
            export_vec_buf(Vec::new(), out_ptr, out_len, out_cap);
            return;
        }
        let part = &*p.cast::<RsDynPart>();
        let wire = if zones_only {
            part.inner.serialize_zones_with_host(&CAbiHost)
        } else {
            part.inner.serialize_with_host(&CAbiHost)
        };
        export_vec_buf(wire, out_ptr, out_len, out_cap);
    }
}
pub unsafe fn sift_rs_dyn_deserialize(buf: *const u8, len: u64) -> *mut c_void {
    if buf.is_null() || len == 0 {
        return ptr::null_mut();
    }
    let raw = unsafe { sift_pg_base::guard::opt_slice(buf, len as usize) };
    match DynPart::deserialize_with_host(raw, &CAbiHost) {
        Ok(part) => Box::into_raw(Box::new(RsDynPart::from_part(part))).cast(),
        Err(_) => ptr::null_mut(),
    }
}
