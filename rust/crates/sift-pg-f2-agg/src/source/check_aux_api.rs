use crate::source::check_sections::{
    F2RsAuxPartC, F2RsAuxSchemaOutC, sift_f2rs_aux_check_absent, sift_f2rs_aux_check_builtin, sift_f2rs_aux_schema,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_agg::f2_root::check_sections::{
    AuxExternalHooks, SEC_DICTS, SEC_POINT, SEC_PREAGG, SEC_RANGE_ZONES, SEC_TID_INDEX, SEC_TID_OFFSETS,
    SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES,
};
use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;
use sift_f2_preagg::wire::cube::compact_gran_unpack_into;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::kll_wire::sift_kll_check;
use sift_pg_core::sys::hll::sift_hll_check;
use sift_pg_f2_scope::preagg::distinct::sift_preagg_distinct_unpack;
use sift_pg_f2_scope::preagg::lookup::deps_sec::sift_deps_sec_validate;
use sift_pg_f2_scope::preagg::lookup::route::sift_lookup_route_validate;
use sift_pg_f2_scope::preagg::meta::sift_preagg_cell_counts_validate;
use sift_pg_f2_storage::consts::SEC_KEY_MARKS;
pub use sift_pg_f2_storage::host::{CSiftAuxPart, CSiftAuxSchema};
use sift_pg_f2_storage::storage::abi::base::CPartDict;
use sift_pg_f2_storage::storage::abi::consts::{
    SEC_AGG_TOTALS, SEC_COL_STATS, SEC_DERIVED_LIST, SEC_GRANULE_TSTRIDE, SEC_LOOKUP_DEPS, SEC_LOOKUP_RAW_CUBE,
    SEC_LOOKUP_ROUTE, SEC_MERGEABLE_STATS, SEC_PREAGG_CELL_COUNTS, SEC_SCHEMA_DEFAULTS, SEC_TIME_DAYMASK,
    SIFT_DEFAULTS_OK, SIFT_KLL_K_MAX, SIFT_KLL_K_MIN, SIFT_PSK_HLL32, SIFT_PSK_KLL, SIFT_PSK_KLL_TIMESTAMP,
};
use sift_pg_f2_storage::storage::compact::hybrid::splice::sift_derived_list_decode;
use sift_pg_f2_storage::storage::l0::vers_codec::sift_vers_v2_validate;
use sift_pg_f2_storage::storage::meta::daymask::sift_daymask_verify;
use sift_pg_f2_storage::storage::meta::defaults::{
    sift_defaults_decode, sift_defaults_free, sift_defaults_status_text,
};
use sift_pg_f2_storage::storage::meta::key_marks::sift_key_marks_verify;
use sift_pg_f2_storage::storage::meta::mstats::{SiftMStatsC, sift_mstats_open};
use sift_pg_f2_storage::storage::meta::stats::sift_col_stats_open;
use sift_pg_f2_storage::storage::part::agg_totals::sift_agg_totals_check;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggCubeDesc;

/// C-ABI mirror of `SiftLookupRawHdr` in `src/col/f2/journal.h` (40 bytes).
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
sift_pg_base::from_zeros!(CSiftLookupRawHdr);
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

struct AuxHooks;

impl AuxExternalHooks for AuxHooks {
    fn check_vers_v2(&mut self, sec: &[u8], rows: u64) -> Option<&'static CStr> {
        let p = unsafe { sift_vers_v2_validate(sec.as_ptr().cast(), sec.len() as u64, rows) };
        if p.is_null() { None } else { Some(unsafe { CStr::from_ptr(p) }) }
    }

    fn check_dist_packed(&mut self, ref_bytes: &[u8; 8], set: &[u8]) -> bool {
        let ptr_set = if set.is_empty() { ptr::null() } else { set.as_ptr() };
        unsafe {
            sift_preagg_distinct_unpack(ref_bytes.as_ptr().cast(), ptr_set, ptr::null_mut(), ptr::null_mut(), 0)
                != u32::MAX
        }
    }

    fn check_sketch_spec(&mut self, b: &[u8; 8], ncols: u16) -> bool {
        let leaf = u16::from_ne_bytes([b[0], b[1]]);
        let kind = u16::from_ne_bytes([b[2], b[3]]);
        let k = u16::from_ne_bytes([b[4], b[5]]);
        let pad = u16::from_ne_bytes([b[6], b[7]]);
        if leaf >= ncols || pad != 0 || !(SIFT_PSK_HLL32..=SIFT_PSK_KLL_TIMESTAMP).contains(&kind) {
            return false;
        }
        if kind < SIFT_PSK_KLL { k == 0 } else { (SIFT_KLL_K_MIN..=SIFT_KLL_K_MAX).contains(&k) }
    }

    fn check_sketch_blob(&mut self, is_hll: bool, blob: &[u8]) -> bool {
        unsafe {
            if is_hll {
                sift_hll_check(blob.as_ptr(), blob.len() as u32)
            } else {
                sift_kll_check(blob.as_ptr(), blob.len() as u32)
            }
        }
    }

    fn unpack_byte_dir_gran(
        &mut self,
        is_soa: bool,
        cd_raw: &[u8],
        raw: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<u32, sift_host::SiftError> {
        if cd_raw.len() < size_of::<SiftPreaggCubeDesc>() {
            return Err(sift_host::SiftError::corrupt_data("truncated preagg cube descriptor"));
        }
        let cd = unsafe { ptr::read_unaligned(cd_raw.as_ptr().cast::<SiftPreaggCubeDesc>()) };
        let mut unpacked: Vec<u8> = Vec::new();
        let gc = if is_soa {
            soa_gran_unpack_projected_into(&cd, raw, None, |need| {
                unpacked.resize(need, 0);
                Some(unpacked.as_mut_slice())
            })?
            .ncells
        } else {
            compact_gran_unpack_into(&cd, raw, |need| {
                unpacked.resize(need, 0);
                Some(unpacked.as_mut_slice())
            })?
        };
        out.extend_from_slice(&unpacked);
        Ok(gc as u32)
    }
}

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
        if off < prev || off > total_strides || (g == 0 && off != 0) || (g == u64::from(h_ng) && off != total_strides) {
            return Some(c"the time strides of the granules do not ascend from 0 to their total");
        }
        prev = off;
    }
    None
}

fn check_derived_preagg(
    p: &CSiftAuxPart,
    section: &[u8],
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
    let sub = section.get(off as usize..(off as usize).saturating_add(len as usize)).unwrap_or(&[]);
    sift_f2rs_aux_check_builtin(&pc, SEC_PREAGG, sub, len, &mut AuxHooks)
}

pub unsafe extern "C" fn sift_aux_schema(
    p: *const CSiftAuxPart,
    sec: *const u8,
    len: u64,
    s: *mut CSiftAuxSchema,
) -> *const c_char {
    let mut out =
        F2RsAuxSchemaOutC { ncols: 0, nsort: 0, sort_cols: [0; 8], sort_flags: [0; 8], has_ids: false, ids_off: 0 };
    unsafe {
        let section = opt_slice(sec, len as usize);
        let err = sift_f2rs_aux_schema((*p).ncols, section, Some(&mut out));
        if !err.is_null() {
            return err;
        }
        (*s).ncols = out.ncols;
        (*s).nsort = out.nsort;
        (*s).sort_cols = out.sort_cols;
        (*s).sort_flags = out.sort_flags;
        (*s).ids = if out.has_ids {
            let off = out.ids_off as usize;
            sift_pg_base::guard::opt_slice(sec, off + 1)[off..].as_ptr().cast()
        } else {
            ptr::null()
        };
    }
    ptr::null()
}

pub extern "C" fn sift_aux_checked(tag: u16) -> bool {
    sift_f2_agg::f2_root::check_sections::aux_checked(tag)
}

pub unsafe extern "C" fn sift_aux_check_absent(p: *const CSiftAuxPart, tag: u16) -> *const c_char {
    let pc = aux_part_c(unsafe { &*p });
    sift_f2rs_aux_check_absent(Some(&pc), tag)
}

pub unsafe extern "C" fn sift_aux_check(
    p: *const CSiftAuxPart,
    tag: u16,
    sec: *const c_void,
    len: u64,
) -> *const c_char {
    unsafe {
        let part = &*p;
        let bytes = sec.cast::<u8>();
        let section = opt_slice(bytes, len as usize);
        match tag {
            SEC_DICTS | SEC_VERS | SEC_TID_INDEX | SEC_TID_OFFSETS | SEC_ZONES | SEC_PREAGG | SEC_RANGE_ZONES
            | SEC_VARIANT_EXC | SEC_POINT => {
                let pc = aux_part_c(part);
                sift_f2rs_aux_check_builtin(&pc, tag, section, len, &mut AuxHooks)
            }
            SEC_PREAGG_CELL_COUNTS => {
                let ok = sift_preagg_cell_counts_validate(sec.cast(), len, ptr::null_mut(), 0);
                if ok { ptr::null() } else { c"preagg cell counts section is malformed".as_ptr() }
            }
            SEC_DERIVED_LIST => {
                let mut h = sift_pg_f2_storage::storage::lookup::raw_map::CDerivedListHdr::default();
                let mut dict: [CPartDict; 2] = FromZeros::new_zeroed();
                if let Err(why) = sift_derived_list_decode(section, c_int::from(part.ncols), &mut h, &mut dict) {
                    return why.as_ptr();
                }
                check_derived_preagg(
                    part,
                    section,
                    u64::from(h.preagg_off),
                    u64::from(h.preagg_len),
                    usize::from(h.n_out),
                    &dict,
                )
            }
            SEC_LOOKUP_DEPS => sift_deps_sec_validate(sec, len, part.ngranules),
            SEC_LOOKUP_RAW_CUBE => {
                let mut h: CSiftLookupRawHdr = FromZeros::new_zeroed();
                let mut dict: [CPartDict; 2] = FromZeros::new_zeroed();
                let err = sift_pg_f2_scope::preagg::pdl::lookup::sift_lookup_raw_decode(
                    sec,
                    len,
                    c_int::from(part.ncols),
                    &mut *ptr::from_mut(&mut h).cast(),
                    &mut *ptr::from_mut(&mut dict[0]).cast(),
                );
                if !err.is_null() {
                    return err;
                }
                check_derived_preagg(
                    part,
                    section,
                    u64::from(h.preagg_off),
                    u64::from(h.preagg_len),
                    usize::from(h.n_raw),
                    &dict,
                )
            }
            SEC_LOOKUP_ROUTE => sift_lookup_route_validate(sec, len),
            SEC_GRANULE_TSTRIDE => check_tstride(section, part.ngranules).map_or(ptr::null(), CStr::as_ptr),
            SEC_KEY_MARKS => {
                if part.km_spec.is_null() {
                    return c"the part has key marks and its sort order has no key they can be of".as_ptr();
                }
                sift_key_marks_verify(section, &*part.km_spec.cast(), part.ngranules)
                    .err()
                    .map_or(ptr::null(), CStr::as_ptr)
            }
            SEC_TIME_DAYMASK => sift_daymask_verify(section, part.ngranules).err().map_or(ptr::null(), CStr::as_ptr),
            SEC_COL_STATS => {
                sift_col_stats_open(section, part.ncols, part.ngranules).err().map_or(ptr::null(), CStr::as_ptr)
            }
            SEC_MERGEABLE_STATS => {
                let mut ms = SiftMStatsC::default();
                sift_mstats_open(sec, len, part.ncols, part.ngranules, &raw mut ms)
            }
            SEC_AGG_TOTALS => {
                sift_agg_totals_check(section, part.ngranules, part.ncols).map_or(ptr::null(), CStr::as_ptr)
            }
            SEC_SCHEMA_DEFAULTS => {
                let mut d = ptr::null_mut();
                let st = sift_defaults_decode(bytes, len, &mut d);
                if st != SIFT_DEFAULTS_OK {
                    return sift_defaults_status_text(st);
                }
                sift_defaults_free(d);
                ptr::null()
            }
            _ => ptr::null(),
        }
    }
}
