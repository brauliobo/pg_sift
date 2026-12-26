//! Direct C-ABI entrypoints for `src/col/f2/check_aux.h`
//! (replaces `src/col/f2/check_aux.c`).

#[inline]
unsafe fn sift_derived_list_decode(
    section: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut [u8; 168],
    dict: *mut CPartDict,
) -> *const c_char {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_derived_list_decode(
            section,
            len,
            ncols,
            h.cast(),
            dict.cast(),
        )
    }
}
#[inline]
unsafe fn sift_lookup_raw_decode(
    sec: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut CSiftLookupRawHdr,
    dict: *mut CPartDict,
) -> *const c_char {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_lookup_raw_decode(
            sec,
            len,
            ncols,
            h.cast(),
            dict.cast(),
        )
    }
}
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_f2_agg::f2_root::check_aux::{
    SEC_DICTS, SEC_POINT, SEC_PREAGG, SEC_RANGE_ZONES, SEC_TID_INDEX, SEC_TID_OFFSETS,
    SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES,
};
use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;
use sift_f2_preagg::wire::cube::compact_gran_unpack_into;

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2_part_l0_ffi::vers_codec::sift_vers_v2_validate;
use crate::f2_storage::daymask::sift_daymask_verify;
use crate::f2_storage::key_marks::sift_key_marks_verify;
use crate::f2_storage::mstats::{SiftMStatsC, sift_mstats_open};
use crate::f2_storage::stats::{SiftColStatsC, sift_col_stats_open};
use crate::f2c_preagg_derived_ffi::preagg_meta::sift_preagg_cell_counts_validate;
use crate::f2d_storage_ffi::abi::CPartDict;
use crate::f2d_storage_ffi::f2_defaults_ffi::{
    CSchemaDefaults, sift_defaults_decode, sift_defaults_free, sift_defaults_status_text,
};
use crate::f2d_storage_ffi::part_agg_totals_ffi::sift_agg_totals_check;
use crate::guard::opt_slice;
use crate::kll_wire::sift_kll_check;
use crate::sys::hll::sift_hll_check;

use crate::f2::agg::compat::f2e_f2agg_ffi::check_aux_ffi::{
    F2RsAuxHooksC, F2RsAuxPartC, F2RsAuxSchemaOutC, sift_f2rs_aux_check_absent,
    sift_f2rs_aux_check_builtin, sift_f2rs_aux_checked, sift_f2rs_aux_schema,
};
use crate::f2c_preagg_derived_ffi::lookup_deps_sec::sift_deps_sec_validate;
use crate::f2c_preagg_derived_ffi::lookup_route::sift_lookup_route_validate;
use crate::f2c_preagg_derived_ffi::preagg_distinct::sift_preagg_distinct_unpack;

#[allow(unused_imports)]
use crate::f2::consts::SEC_KEY_MARKS;
use crate::f2::storage::abi::consts::SEC_AGG_TOTALS;
use crate::f2::storage::abi::consts::SEC_COL_STATS;
use crate::f2::storage::abi::consts::SEC_DERIVED_LIST;
use crate::f2::storage::abi::consts::SEC_GRANULE_TSTRIDE;
use crate::f2::storage::abi::consts::SEC_LOOKUP_DEPS;
use crate::f2::storage::abi::consts::SEC_LOOKUP_RAW_CUBE;
use crate::f2::storage::abi::consts::SEC_LOOKUP_ROUTE;
use crate::f2::storage::abi::consts::SEC_MERGEABLE_STATS;
use crate::f2::storage::abi::consts::SEC_PREAGG_CELL_COUNTS;
use crate::f2::storage::abi::consts::SEC_SCHEMA_DEFAULTS;
use crate::f2::storage::abi::consts::SEC_TIME_DAYMASK;

const SIFT_PREAGG_V2_VERSION: u16 = 2;
const SIFT_PREAGG_V2_SKETCH_VERSION: u16 = 3;
const SIFT_PREAGG_V2_PACKED_VERSION: u16 = 4;
const SIFT_PREAGG_SKETCH_VERSION: u16 = 6;
use crate::f2::storage::abi::consts::SIFT_DEFAULTS_OK;
use crate::f2::storage::abi::consts::SIFT_KLL_K_MAX;
use crate::f2::storage::abi::consts::SIFT_KLL_K_MIN;
use crate::f2::storage::abi::consts::SIFT_PSK_HLL32;
use crate::f2::storage::abi::consts::SIFT_PSK_KLL;
use crate::f2::storage::abi::consts::SIFT_PSK_KLL_TIMESTAMP;

/// C-ABI mirror of `SiftAuxPart` in `src/col/f2/check_aux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAuxPart {
    pub ngranules: u32,
    pub ncols: u16,
    pub dir: *const c_void,
    pub km_spec: *const c_void,
    pub dict_n: *const u32,
    pub nderived: u16,
    pub derived_n: [u32; 2],
    pub compact_vers: bool,
}

/// C-ABI mirror of `SiftAuxSchema` in `src/col/f2/check_aux.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAuxSchema {
    pub ncols: c_int,
    pub nsort: c_int,
    pub sort_cols: [u16; 8],
    pub sort_flags: [u8; 8],
    pub ids: *const c_void,
}

/// C-ABI mirror of `SiftLookupRawHdr` in `src/col/f2/lookup/raw_cube.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftLookupRawHdr {
    magic: u32,
    version: u16,
    flags: u16,
    ngranules: u32,
    ncubes: u16,
    n_raw: u16,
    dict_off: [u32; 2],
    dict_len: [u32; 2],
    preagg_off: u32,
    preagg_len: u32,
}

const _: () = assert!(size_of::<CSiftLookupRawHdr>() == 40);

#[inline]
fn aux_part_c(p: &CSiftAuxPart) -> F2RsAuxPartC {
    F2RsAuxPartC {
        ngranules: p.ngranules,
        ncols: p.ncols,
        nderived: p.nderived,
        derived_n: p.derived_n,
        dir_raw: p.dir.cast::<u8>(),
        dict_n: p.dict_n,
        compact_vers: p.compact_vers,
    }
}

unsafe extern "C" fn hook_vers_v2(sec: *const u8, len: u64, rows: u64) -> *const c_char {
    // SAFETY: `sec[..len]` is readable per caller contract.
    unsafe { sift_vers_v2_validate(sec.cast::<c_void>(), len, rows) }
}

unsafe extern "C" fn hook_dist_packed(ref_bytes: *const u8, set: *const u8, _len: u32) -> bool {
    // SAFETY: `ref_bytes` is an 8-byte `SiftPreaggDistRef`, `set` is readable.
    unsafe {
        sift_preagg_distinct_unpack(ref_bytes.cast(), set, ptr::null_mut(), ptr::null_mut(), 0)
            != u32::MAX
    }
}

unsafe extern "C" fn hook_sketch_spec(spec_bytes: *const u8, ncols: u16) -> bool {
    // SAFETY: `spec_bytes` holds 8 bytes (`SiftPreaggSketchSpec`: leaf, kind, k, pad).
    let b = unsafe { core::slice::from_raw_parts(spec_bytes, 8) };
    let leaf = u16::from_ne_bytes([b[0], b[1]]);
    let kind = u16::from_ne_bytes([b[2], b[3]]);
    let k = u16::from_ne_bytes([b[4], b[5]]);
    let pad = u16::from_ne_bytes([b[6], b[7]]);
    if leaf >= ncols || pad != 0 || !(SIFT_PSK_HLL32..=SIFT_PSK_KLL_TIMESTAMP).contains(&kind) {
        return false;
    }
    if kind < SIFT_PSK_KLL {
        k == 0
    } else {
        (SIFT_KLL_K_MIN..=SIFT_KLL_K_MAX).contains(&k)
    }
}

unsafe extern "C" fn hook_preagg_compat(
    version: u16,
    ngranules: u32,
    cd_raw: *const u8,
    sketches_off_out: *mut u64,
) -> bool {
    if !cd_raw.is_null() && !sketches_off_out.is_null() {
        // SAFETY: `cd_raw` holds a 152-byte `SiftPreaggCubeDesc`.
        let cd = unsafe { ptr::read_unaligned(cd_raw.cast::<SiftPreaggCubeDesc>()) };
        let dir_bytes = (u64::from(ngranules) + 1) * 4;
        let aligned = (dir_bytes + 7) & !7;
        // SAFETY: `sketches_off_out` is writable.
        unsafe { *sketches_off_out = u64::from(cd.gran_dir_off) + aligned };
    }
    (SIFT_PREAGG_V2_SKETCH_VERSION..=SIFT_PREAGG_V2_PACKED_VERSION).contains(&version)
        || version >= SIFT_PREAGG_SKETCH_VERSION
}

unsafe extern "C" fn hook_unpack_group_hdr(
    version: u16,
    raw: *const u8,
    null_mask_out: *mut u16,
    keys_out: *mut i64,
) {
    let is_legacy = (SIFT_PREAGG_V2_VERSION..=SIFT_PREAGG_V2_PACKED_VERSION).contains(&version);
    if !is_legacy {
        // SAFETY: `raw` holds a 144-byte `SiftPreaggGroupHdr` (`dim_null_mask` at 8, `keys[16]` at 16).
        unsafe {
            let b = core::slice::from_raw_parts(raw, 144);
            *null_mask_out = u16::from_ne_bytes([b[8], b[9]]);
            ptr::copy_nonoverlapping(raw.add(16), keys_out.cast::<u8>(), 16 * 8);
        }
    } else {
        // SAFETY: `raw` holds a 48-byte `SiftPreaggGroupHdrV2` (`dim_null_mask` u8 at 8, `keys[4]` at 16).
        unsafe {
            let b = core::slice::from_raw_parts(raw, 48);
            *null_mask_out = u16::from(b[8]);
            ptr::write_bytes(keys_out, 0, 16);
            ptr::copy_nonoverlapping(raw.add(16), keys_out.cast::<u8>(), 4 * 8);
        }
    }
}

unsafe extern "C" fn hook_sketch_blob(is_hll: bool, blob: *const u8, len: u32) -> bool {
    // SAFETY: `blob[..len]` is readable per caller contract.
    unsafe {
        if is_hll {
            sift_hll_check(blob, len)
        } else {
            sift_kll_check(blob, len)
        }
    }
}

unsafe extern "C" fn hook_unpack_gran(
    is_soa: bool,
    cd_raw: *const u8,
    raw: *const u8,
    raw_len: u32,
    push_ctx: *mut c_void,
    push_fn: unsafe extern "C" fn(*mut c_void, *const u8, u32),
    gc_out: *mut u32,
) -> bool {
    // SAFETY: `cd_raw` is a 152-byte `SiftPreaggCubeDesc`; `raw[..raw_len]` is readable.
    let (cd, bytes) = unsafe {
        (
            ptr::read_unaligned(cd_raw.cast::<SiftPreaggCubeDesc>()).to_rust(),
            opt_slice(raw, raw_len as usize),
        )
    };
    let mut unpacked: Vec<u8> = Vec::new();
    let res = if is_soa {
        soa_gran_unpack_projected_into(&cd, bytes, None, |need| {
            unpacked.resize(need, 0);
            Some(unpacked.as_mut_slice())
        })
        .ok()
        .map(|r| r.ncells)
    } else {
        compact_gran_unpack_into(&cd, bytes, |need| {
            unpacked.resize(need, 0);
            Some(unpacked.as_mut_slice())
        })
        .ok()
    };
    match res {
        Some(gc) => {
            if !unpacked.is_empty() {
                // SAFETY: `push_fn` consumes `unpacked` bytes into `push_ctx`.
                unsafe { push_fn(push_ctx, unpacked.as_ptr(), unpacked.len() as u32) };
            }
            // SAFETY: `gc_out` is writable.
            unsafe { *gc_out = gc as u32 };
            true
        }
        None => {
            // SAFETY: `gc_out` is writable.
            unsafe { *gc_out = 0 };
            false
        }
    }
}

static AUX_HOOKS: F2RsAuxHooksC = F2RsAuxHooksC {
    check_vers_v2: Some(hook_vers_v2),
    check_dist_packed: Some(hook_dist_packed),
    check_sketch_spec: Some(hook_sketch_spec),
    check_sketch_blob: Some(hook_sketch_blob),
    unpack_byte_dir_gran: Some(hook_unpack_gran),
    preagg_compat: Some(hook_preagg_compat),
    unpack_group_hdr: Some(hook_unpack_group_hdr),
};

fn check_tstride(sec: &[u8], ngranules: u32) -> Option<&'static CStr> {
    if sec.len() < 8 {
        return Some(c"the time strides are shorter than their header");
    }
    let h_ng = u32::from_ne_bytes([sec[0], sec[1], sec[2], sec[3]]);
    let total_strides = u32::from_ne_bytes([sec[4], sec[5], sec[6], sec[7]]);
    let hdr_plus_offs = 8u64 + (u64::from(h_ng) + 1) * 4;
    let aligned = (hdr_plus_offs + 7) & !7;
    let expected = aligned.checked_add(u64::from(total_strides) * 16)?;
    if h_ng != ngranules || (sec.len() as u64) != expected {
        return Some(c"the time strides are not of the granules of the part");
    }
    let mut prev = 0u32;
    for g in 0..=u64::from(h_ng) {
        let pos = 8 + (g as usize) * 4;
        let off = u32::from_ne_bytes([sec[pos], sec[pos + 1], sec[pos + 2], sec[pos + 3]]);
        if off < prev
            || off > total_strides
            || (g == 0 && off != 0)
            || (g == u64::from(h_ng) && off != total_strides)
        {
            return Some(c"the time strides of the granules do not ascend from 0 to their total");
        }
        prev = off;
    }
    None
}

unsafe fn check_derived_preagg(
    p: &CSiftAuxPart,
    sec: *const u8,
    off: u64,
    len: u64,
    n_dicts: usize,
    dict: &[CPartDict; 2],
) -> *const c_char {
    let mut pag = *p;
    pag.nderived = n_dicts as u16;
    for (i, d) in dict.iter().enumerate().take(n_dicts.min(2)) {
        pag.derived_n[i] = d.n;
    }
    let pc = aux_part_c(&pag);
    // SAFETY: `sec.add(off)` holds `len` bytes per validated header.
    unsafe { sift_f2rs_aux_check_builtin(&pc, SEC_PREAGG, sec.add(off as usize), len, &AUX_HOOKS) }
}

/// Validates `SEC_SCHEMA` and populates `s` (`sift_aux_schema`).
///
/// # Safety
/// `p`, `sec[..len]`, and `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_schema(
    p: *const CSiftAuxPart,
    sec: *const u8,
    len: u64,
    s: *mut CSiftAuxSchema,
) -> *const c_char {
    let mut out = F2RsAuxSchemaOutC {
        ncols: 0,
        nsort: 0,
        sort_cols: [0; 8],
        sort_flags: [0; 8],
        has_ids: false,
        ids_off: 0,
    };
    // SAFETY: `p`, `sec[..len]`, and `s` are valid.
    unsafe {
        let err = sift_f2rs_aux_schema((*p).ncols, sec, len, &mut out);
        if !err.is_null() {
            return err;
        }
        (*s).ncols = out.ncols;
        (*s).nsort = out.nsort;
        (*s).sort_cols = out.sort_cols;
        (*s).sort_flags = out.sort_flags;
        (*s).ids = if out.has_ids {
            sec.add(out.ids_off as usize).cast::<c_void>()
        } else {
            ptr::null()
        };
    }
    ptr::null()
}

/// Returns whether `sift_aux_check` validates `tag` (`sift_aux_checked`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_aux_checked(tag: u16) -> bool {
    sift_f2rs_aux_checked(tag)
}

/// Validates absence of section `tag` (`sift_aux_check_absent`).
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_check_absent(p: *const CSiftAuxPart, tag: u16) -> *const c_char {
    // SAFETY: `p` is valid.
    let pc = aux_part_c(unsafe { &*p });
    // SAFETY: `pc` references valid part metadata.
    unsafe { sift_f2rs_aux_check_absent(&pc, tag) }
}

/// Validates section `tag` of a part (`sift_aux_check`).
///
/// # Safety
/// `p` and `sec[..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_aux_check(
    p: *const CSiftAuxPart,
    tag: u16,
    sec: *const c_void,
    len: u64,
) -> *const c_char {
    // SAFETY: `p` is valid.
    let part = unsafe { &*p };
    let bytes = sec.cast::<u8>();
    match tag {
        SEC_DICTS | SEC_VERS | SEC_TID_INDEX | SEC_TID_OFFSETS | SEC_ZONES | SEC_PREAGG
        | SEC_RANGE_ZONES | SEC_VARIANT_EXC | SEC_POINT => {
            let pc = aux_part_c(part);
            // SAFETY: `pc`, `bytes[..len]`, and `AUX_HOOKS` are valid.
            unsafe { sift_f2rs_aux_check_builtin(&pc, tag, bytes, len, &AUX_HOOKS) }
        }
        SEC_PREAGG_CELL_COUNTS => {
            // SAFETY: `sec[..len]` is readable.
            let ok = unsafe { sift_preagg_cell_counts_validate(sec, len, ptr::null_mut(), 0) };
            if ok {
                ptr::null()
            } else {
                c"preagg cell counts section is malformed".as_ptr()
            }
        }
        SEC_DERIVED_LIST => {
            let mut h = [0u8; 168];
            let mut dict = MaybeUninit::<[CPartDict; 2]>::zeroed();
            // SAFETY: `bytes[..len]` is readable; `h` and `dict` are writable.
            unsafe {
                let err = sift_derived_list_decode(
                    sec,
                    len,
                    c_int::from(part.ncols),
                    &mut h,
                    dict.as_mut_ptr().cast::<CPartDict>(),
                );
                if !err.is_null() {
                    return err;
                }
                let dict = dict.assume_init();
                let n_out = u16::from_ne_bytes([h[106], h[107]]);
                let preagg_off = u32::from_ne_bytes([h[156], h[157], h[158], h[159]]);
                let preagg_len = u32::from_ne_bytes([h[160], h[161], h[162], h[163]]);
                check_derived_preagg(
                    part,
                    bytes,
                    u64::from(preagg_off),
                    u64::from(preagg_len),
                    usize::from(n_out),
                    &dict,
                )
            }
        }
        SEC_LOOKUP_DEPS => {
            // SAFETY: `sec[..len]` is readable.
            unsafe { sift_deps_sec_validate(sec, len, part.ngranules) }
        }
        SEC_LOOKUP_RAW_CUBE => {
            let mut h = MaybeUninit::<CSiftLookupRawHdr>::zeroed();
            let mut dict = MaybeUninit::<[CPartDict; 2]>::zeroed();
            // SAFETY: `bytes[..len]` is readable; `h` and `dict` are writable.
            unsafe {
                let err = sift_lookup_raw_decode(
                    sec,
                    len,
                    c_int::from(part.ncols),
                    h.as_mut_ptr(),
                    dict.as_mut_ptr().cast::<CPartDict>(),
                );
                if !err.is_null() {
                    return err;
                }
                let h = h.assume_init();
                let dict = dict.assume_init();
                check_derived_preagg(
                    part,
                    bytes,
                    u64::from(h.preagg_off),
                    u64::from(h.preagg_len),
                    usize::from(h.n_raw),
                    &dict,
                )
            }
        }
        SEC_LOOKUP_ROUTE => {
            // SAFETY: `sec[..len]` is readable.
            unsafe { sift_lookup_route_validate(sec, len) }
        }
        SEC_GRANULE_TSTRIDE => {
            // SAFETY: `bytes[..len]` is readable.
            let slice = unsafe { opt_slice(bytes, len as usize) };
            check_tstride(slice, part.ngranules).map_or(ptr::null(), CStr::as_ptr)
        }
        SEC_KEY_MARKS => {
            if part.km_spec.is_null() {
                return c"the part has key marks and its sort order has no key they can be of"
                    .as_ptr();
            }
            // SAFETY: `sec[..len]` and `km_spec` are valid.
            unsafe { sift_key_marks_verify(sec, len, part.km_spec.cast(), part.ngranules) }
        }
        SEC_TIME_DAYMASK => {
            // SAFETY: `sec[..len]` is readable.
            unsafe { sift_daymask_verify(sec, len, part.ngranules) }
        }
        SEC_COL_STATS => {
            let mut cs = MaybeUninit::<SiftColStatsC>::zeroed();
            // SAFETY: `sec[..len]` is readable and `cs` is writable.
            unsafe { sift_col_stats_open(sec, len, part.ncols, part.ngranules, cs.as_mut_ptr()) }
        }
        SEC_MERGEABLE_STATS => {
            let mut ms = MaybeUninit::<SiftMStatsC>::zeroed();
            // SAFETY: `sec[..len]` is readable and `ms` is writable.
            unsafe { sift_mstats_open(sec, len, part.ncols, part.ngranules, ms.as_mut_ptr()) }
        }
        SEC_AGG_TOTALS => {
            // SAFETY: `sec[..len]` is readable.
            unsafe { sift_agg_totals_check(sec, len, part.ngranules, part.ncols) }
        }
        SEC_SCHEMA_DEFAULTS => {
            let mut d: *mut CSchemaDefaults = ptr::null_mut();
            // SAFETY: `bytes[..len]` is readable.
            unsafe {
                let st = sift_defaults_decode(bytes, len, &mut d);
                if st != SIFT_DEFAULTS_OK {
                    return sift_defaults_status_text(st);
                }
                sift_defaults_free(d);
            }
            ptr::null()
        }
        _ => ptr::null(),
    }
}
