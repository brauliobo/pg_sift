//! Direct Rust orchestration replacing `src/col/f2/lookup/read.c` (non-PG parts),
//! backed by `#![forbid(unsafe_code)]` `sift-f2-part::{lookup_cache, lookup_decl, lookup_dict}`.

use crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_host_lookup_seg_corrupt;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut sift_abi::HostMemCtx {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast()
    }
}
#[inline]
unsafe fn sift_derived_cache_prefetch_fks(
    cache: *mut c_void,
    fks: *mut i64,
    nfks: c_int,
    scratch_cx: *mut c_void,
) {
    unsafe {
        crate::f2c_preagg_derived_ffi::pdl_pg::lookup_core::sift_derived_cache_prefetch_fks(
            cache.cast(),
            fks,
            nfks,
            scratch_cx,
        )
    }
}
#[inline]
unsafe fn sift_derived_cache_probe(
    cache: *mut c_void,
    key: *const CDerivedLookupKey,
    scratch: *mut CDerivedLookupEntry,
) -> *mut CDerivedLookupEntry {
    unsafe {
        (crate::f2c_preagg_derived_ffi::pdl_pg::lookup_probe::sift_derived_cache_probe(
            cache.cast(),
            key.cast(),
            scratch.cast(),
        ))
        .cast()
    }
}
#[inline]
unsafe fn sift_part_section_length(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
) -> u64 {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_section_length(rel, part.cast(), sec)
    }
}
#[inline]
unsafe fn sift_part_view_section(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
) -> *const c_void {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_view_section(rel, part.cast(), sec) }
}
#[inline]
unsafe fn sift_part_read_section_bytes(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) {
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section_bytes(
            rel,
            part.cast(),
            sec,
            off,
            len,
            dst,
        )
    }
}
use crate::f2c_preagg_derived_ffi::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2c_preagg_derived_ffi::lookup_cache_rs::sift_derived_cache_entity;
use crate::f2c_preagg_derived_ffi::lookup_host_rs::{
    sift_derived_list_dirty_view, sift_host_lookup_cache_has_entity_idx, sift_host_lookup_conn_has,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_derived::lookup::{
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_REFS_POOLED,
    SIFT_LDEP_SLOT_BYPASS, make_lookup_spec,
};
use sift_f2_part::lookup_cache::{collect_ref_prefetch_fks, derived_hdr_matches_view};
use sift_f2_part::lookup_decl::{
    DerivedPrefixErr, decode_derived_list_prefix, validate_legacy_dependencies,
};
use sift_f2_part::lookup_dict::lookup_ref_outputs_match;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::derived::{
    SiftDepsRefIter, SiftDepsRefRec, sift_deps_pool_parse, sift_deps_ref_iter_init,
    sift_deps_ref_iter_next,
};
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2c_preagg_derived_ffi::lookup_deps::{
    SiftDerivedListPart, SiftDerivedListRefSpan, SiftLookupDepsHdr, SiftLookupDepsSlot, align8,
    sift_lookup_deps_has_map, sift_lookup_deps_pruned, sift_lookup_spec_sig, sift_map_key_hash,
};
use crate::f2c_preagg_derived_ffi::lookup_deps_sec::{
    sift_deps_sec_validate_header, sift_deps_sec_validate_spec,
};
use crate::f2c_preagg_derived_ffi::preagg_ops::SiftPartDictC;
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::lookup_codecs_ffi::{
    CLookupRawCubePart, copy_hdr_and_dicts, sift_lookup_raw_open,
};
use crate::r3_f2_pc_ffi::lookup_raw_map::{CDerivedListHdr, sift_rs_derived_list_validate_hdr};
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggPart, sift_rs_preagg_part_open_embedded};

const SEC_DERIVED_LIST: u16 = sift_f2_wire::tags::SiftSectionTag::SecDerivedList as u16;
const SEC_LOOKUP_DEPS: u16 = sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16;
const SEC_LOOKUP_RAW_CUBE: u16 = sift_f2_wire::tags::SiftSectionTag::SecLookupRawCube as u16;
const SIFT_DERIVED_LIST_BYPASS_ONLY: u16 = 1;

#[repr(C)]
pub(crate) struct DerivedStrHdr {
    len: u32,
    hash: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CDerivedLookupKey {
    pub(crate) p: [*const c_char; 3],
    pub(crate) len: [u32; 3],
    pub(crate) _pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CDerivedLookupEntry {
    pub(crate) key: CDerivedLookupKey,
    pub(crate) charge: usize,
    pub(crate) out: [*const DerivedStrHdr; 2],
    pub(crate) dict_code: [u32; 2],
    pub(crate) dict_gen: u32,
    pub(crate) found: bool,
    pub(crate) invalid: bool,
    pub(crate) _pad: [u8; 2],
}

unsafe extern "C" {

    fn sift_mem_allocset_create(parent: *mut c_void, name: *const c_char) -> *mut c_void;
    fn MemoryContextDelete(cx: *mut c_void);

}

#[inline]
unsafe fn hash_lookup_key(spec_sig: u32, key: &CDerivedLookupKey) -> i64 {
    // SAFETY: `key.p[0..3]` cover `key.len[0..3]` bytes.
    unsafe {
        sift_map_key_hash(
            spec_sig, key.p[0], key.len[0], key.p[1], key.len[1], key.p[2], key.len[2],
        ) as i64
    }
}

#[inline]
unsafe fn entry_out_slice<'a>(entry: *const CDerivedLookupEntry, idx: usize) -> Option<&'a [u8]> {
    if entry.is_null() {
        return None;
    }
    // SAFETY: `entry` is non-null and `idx < 2`.
    let s = unsafe { (*entry).out[idx] };
    if s.is_null() {
        None
    } else {
        // SAFETY: `s` points to valid `DerivedStrHdr` + `len` bytes.
        Some(unsafe { opt_slice(s.add(1).cast::<u8>(), (*s).len as usize) })
    }
}

#[inline]
fn span_ok(off: u32, len: u32, limit: u64) -> bool {
    let uo = u64::from(off);
    uo >= (size_of::<CDerivedListHdr>() as u64) && uo <= limit && u64::from(len) <= limit - uo
}

unsafe fn seg_corrupt_ref_trunc(dlp: *const SiftDerivedListPart) -> ! {
    // SAFETY: `dlp` and `dlp.part` are valid.
    unsafe {
        let part = (*dlp).part.cast::<CSiftPart>();
        sift_host_lookup_seg_corrupt(
            (*dlp).source,
            (*part).hdr.part_gen,
            c"A derived list granule reference is truncated.".as_ptr(),
            ptr::null(),
        )
    }
}

unsafe fn read_dl_hdr_checked(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
    check_len: bool,
) -> (CDerivedListHdr, u64) {
    // SAFETY: `rel`, `part`, and `sec` are valid.
    unsafe {
        let len = sift_part_section_length(rel, part, sec);
        if check_len && len < (size_of::<CDerivedListHdr>() as u64) {
            sift_host_lookup_seg_corrupt(
                rel,
                (*part).hdr.part_gen,
                c"The derived list header is truncated.".as_ptr(),
                ptr::null(),
            );
        }
        let mut hdr = MaybeUninit::<CDerivedListHdr>::zeroed();
        sift_part_read_section_bytes(
            rel,
            part,
            sec,
            0,
            size_of::<CDerivedListHdr>() as u64,
            hdr.as_mut_ptr().cast(),
        );
        let hdr = hdr.assume_init();
        if (hdr.preagg_off as usize) < size_of::<CDerivedListHdr>()
            || u64::from(hdr.preagg_off) > len
            || (hdr.preagg_off as usize) > PG_MAX_ALLOC_SIZE
        {
            sift_host_lookup_seg_corrupt(
                rel,
                (*part).hdr.part_gen,
                c"The derived list prefix lies outside the section.".as_ptr(),
                ptr::null(),
            );
        }
        (hdr, len)
    }
}

unsafe fn alloc_dlp_in_cx(
    rel: *mut c_void,
    part: *const CSiftPart,
    cx_name: *const c_char,
) -> (*mut SiftDerivedListPart, *mut c_void) {
    // SAFETY: allocates a child MemoryContext and zeroed `SiftDerivedListPart` inside it.
    unsafe {
        let cx = sift_mem_allocset_create(sift_f2c_current_mem_ctx().cast(), cx_name);
        let old = MemoryContextSwitchTo(cx);
        let dlp =
            host_alloc_bytes(size_of::<SiftDerivedListPart>(), true).cast::<SiftDerivedListPart>();
        (*dlp).cx = cx;
        (*dlp).source = rel;
        (*dlp).part = part.cast();
        (*dlp).has_raw_cube = !sift_part_section(part.cast(), SEC_LOOKUP_RAW_CUBE).is_null();
        (dlp, old)
    }
}

unsafe fn decode_prefix(
    section: *const c_void,
    size: u64,
    len: u64,
    ncols: c_int,
    h: *mut CDerivedListHdr,
    dict: *mut SiftPartDictC,
) -> *const c_char {
    // SAFETY: `section` covers `size` readable bytes.
    let bytes = unsafe { opt_slice(section.cast::<u8>(), size as usize) };
    let (n_out, dicts) = match decode_derived_list_prefix(bytes, len, ncols) {
        Ok(d) => d,
        Err(DerivedPrefixErr::Truncated) => {
            return c"the derived list header is truncated".as_ptr();
        }
        Err(DerivedPrefixErr::InvalidHeader) => {
            return c"the derived list header has invalid fields".as_ptr();
        }
        Err(DerivedPrefixErr::PreaggOutOfBounds) => {
            return c"the embedded pre-aggregate lies outside the derived list".as_ptr();
        }
        Err(DerivedPrefixErr::InvalidPredicate) => {
            return c"the derived list predicate is invalid".as_ptr();
        }
        Err(DerivedPrefixErr::InvalidDict) => {
            return c"a derived list dictionary is invalid".as_ptr();
        }
    };
    // SAFETY: `section` holds at least 168 bytes; `h` and `dict[..n_out]` are writable.
    unsafe {
        copy_hdr_and_dicts(
            section,
            h,
            &dicts,
            usize::from(n_out),
            |d| (d.n, d.off_pos, d.bytes_pos),
            dict,
        );
    }
    ptr::null()
}

/// Validates and decodes a `SEC_DERIVED_LIST` prefix (called via C wrapper `sift_derived_list_decode`).
///
/// # Safety
/// `section[..len]`, `h`, and `dict[..2]` must be valid.
pub unsafe extern "C" fn sift_rs_derived_list_decode_api(
    section: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut CDerivedListHdr,
    dict: *mut SiftPartDictC,
) -> *const c_char {
    // SAFETY: delegates to `decode_prefix`.
    unsafe { decode_prefix(section, len, len, ncols, h, dict) }
}

unsafe fn read_dependencies(
    dlp: *mut SiftDerivedListPart,
    data: *const u8,
    off: u64,
    ng: u32,
) -> bool {
    // SAFETY: `dlp` and `data` are valid.
    unsafe {
        let dh = &*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
        let bytes = opt_slice(data, dh.preagg_off as usize);
        let Some(res) = validate_legacy_dependencies(bytes, dh.flags, dh.preagg_off, off, ng)
        else {
            return false;
        };
        if res.has_dependent {
            (*dlp).dependent = data.add(res.dependent_off);
        }
        if res.has_refs {
            (*dlp).refs = data.add(res.refs_off).cast::<SiftDerivedListRefSpan>();
            (*dlp).ref_data = data.add(res.ref_data_off);
        }
        true
    }
}

unsafe fn load_deps_v2(
    rel: *mut c_void,
    part: *const CSiftPart,
    dlp: *mut SiftDerivedListPart,
    full_validate: bool,
) {
    // SAFETY: zero live `Drop` locals; opens and validates `SEC_LOOKUP_DEPS`.
    unsafe {
        let deps_sec = sift_part_section(part.cast(), SEC_LOOKUP_DEPS);
        if deps_sec.is_null() {
            return;
        }
        let dlen = sift_part_section_length(rel, part, deps_sec);
        let ddata = sift_part_view_section(rel, part, deps_sec);
        let dh = &*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
        let spec64 = make_lookup_spec(dh.lk_attr_attnum, dh.lk_key_attnum[0], dh.lk_key_attnum[1]);
        let ng = (*part).hdr.ngranules;
        let derr = if full_validate {
            sift_deps_sec_validate_spec(ddata, dlen, ng, spec64)
        } else {
            sift_deps_sec_validate_header(ddata, dlen, ng, spec64)
        };
        if !derr.is_null() {
            sift_host_lookup_seg_corrupt(
                rel,
                (*part).hdr.part_gen,
                c"The lookup dependencies section is damaged: %s.".as_ptr(),
                derr,
            );
        }
        let v2_hdr = ddata.cast::<SiftLookupDepsHdr>();
        (*dlp).deps_v2_hdr = v2_hdr;
        (*dlp).deps_v2_slots = if (*v2_hdr).directory_off != 0 {
            ddata
                .cast::<u8>()
                .add((*v2_hdr).directory_off as usize)
                .cast::<SiftLookupDepsSlot>()
        } else {
            ptr::null()
        };
        (*dlp).deps_v2_data = ddata.cast::<u8>();
        (*dlp).deps_v2_len = dlen;
        if ((*v2_hdr).flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 {
            let dir_end = u64::from((*v2_hdr).directory_off)
                + u64::from(ng) * (size_of::<SiftLookupDepsSlot>() as u64);
            let perr = sift_deps_pool_parse(
                ddata,
                dir_end,
                (*v2_hdr).data_bytes,
                false,
                ptr::null_mut(),
                &raw mut (*dlp).deps_pool_nstrings,
                &raw mut (*dlp).deps_pool_offs,
                &raw mut (*dlp).deps_pool_bytes,
            );
            if !perr.is_null() {
                sift_host_lookup_seg_corrupt(
                    rel,
                    (*part).hdr.part_gen,
                    c"The lookup dependencies section is damaged: %s.".as_ptr(),
                    perr,
                );
            }
        }
        if ((*v2_hdr).flags & SIFT_LDEP_HDR_HAS_RDEP) != 0 {
            let rdep_off = align8(
                u64::from((*v2_hdr).directory_off)
                    + u64::from(ng) * (size_of::<SiftLookupDepsSlot>() as u64)
                    + (*v2_hdr).data_bytes,
            );
            if rdep_off < dlen {
                (*dlp).rdep_data = ddata.cast::<c_char>().add(rdep_off as usize);
                (*dlp).rdep_len = dlen - rdep_off;
            }
        }
    }
}

unsafe fn derived_list_open_impl(
    rel: *mut c_void,
    part: *const CSiftPart,
    load_deps: bool,
) -> *mut SiftDerivedListPart {
    // SAFETY: zero live `Drop` locals across PG allocations / section reads.
    unsafe {
        let sec = sift_part_section(part.cast(), SEC_DERIVED_LIST);
        if sec.is_null() {
            return ptr::null_mut();
        }
        let (hdr, len) = read_dl_hdr_checked(rel, part, sec, false);
        let (dlp, old) = alloc_dlp_in_cx(rel, part, c"sift derived list".as_ptr());
        let data = host_alloc_bytes(hdr.preagg_off as usize, false);
        ptr::copy_nonoverlapping(
            (&raw const hdr).cast::<u8>(),
            data,
            size_of::<CDerivedListHdr>(),
        );
        let rem = u64::from(hdr.preagg_off) - (size_of::<CDerivedListHdr>() as u64);
        sift_part_read_section_bytes(
            rel,
            part,
            sec,
            size_of::<CDerivedListHdr>() as u64,
            rem,
            data.add(size_of::<CDerivedListHdr>()).cast(),
        );
        let error = decode_prefix(
            data.cast(),
            u64::from(hdr.preagg_off),
            len,
            (*part).hdr.ncols as c_int,
            (&raw mut (*dlp).hdr).cast::<CDerivedListHdr>(),
            (*dlp).dict.as_mut_ptr(),
        );
        if !error.is_null() {
            sift_host_lookup_seg_corrupt(
                rel,
                (*part).hdr.part_gen,
                c"The derived list section is damaged: %s.".as_ptr(),
                error,
            );
        }
        let dh = &*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
        if dh.where_str_len != 0 {
            let wlen = dh.where_str_len as usize;
            let wbuf = host_alloc_bytes(wlen + 1, false);
            ptr::copy_nonoverlapping(data.add(dh.where_str_off as usize), wbuf, wlen);
            wbuf.add(wlen).write(0);
            (*dlp).where_str = wbuf.cast();
        }
        let last = (dh.n_out as usize) - 1;
        let dep_off = align8(u64::from(dh.dict_off[last]) + u64::from(dh.dict_len[last]));
        if !read_dependencies(dlp, data, dep_off, (*part).hdr.ngranules) {
            sift_host_lookup_seg_corrupt(
                rel,
                (*part).hdr.part_gen,
                c"The derived list has invalid granule dependencies.".as_ptr(),
                ptr::null(),
            );
        }
        if load_deps {
            load_deps_v2(rel, part, dlp, true);
            (*dlp).deps_loaded = true;
        } else if sift_part_section(part.cast(), SEC_LOOKUP_DEPS).is_null() {
            (*dlp).deps_loaded = true;
        }
        let mut pa_out: *mut CPreaggPart = ptr::null_mut();
        let pa_off = u64::from(dh.preagg_off);
        let pa_len = u64::from(dh.preagg_len);
        let n_out = c_int::from(dh.n_out);
        pg_rs_call(rel, |eb| {
            sift_rs_preagg_part_open_embedded(
                rel,
                part.cast(),
                SEC_DERIVED_LIST,
                pa_off,
                pa_len,
                n_out,
                &mut pa_out,
                eb,
            )
        });
        (*dlp).preagg = pa_out.cast();
        MemoryContextSwitchTo(old);
        dlp
    }
}

/// Opens `SEC_DERIVED_LIST` and loads dependencies (`sift_derived_list_open`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_open(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> *mut SiftDerivedListPart {
    // SAFETY: delegates to `derived_list_open_impl`.
    unsafe { derived_list_open_impl(rel, part, true) }
}

/// Opens `SEC_DERIVED_LIST` for query reads without eager deps (`sift_derived_list_open_query`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_open_query(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> *mut SiftDerivedListPart {
    // SAFETY: delegates to `derived_list_open_impl`.
    unsafe { derived_list_open_impl(rel, part, false) }
}

/// Opens `SEC_DERIVED_LIST` header & predicate only for refresh planning (`sift_derived_list_open_plan`).
///
/// # Safety
/// `rel` and `part` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_open_plan(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> *mut SiftDerivedListPart {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_LIST_OPEN_PLAN,
    );
    // SAFETY: zero live `Drop` locals across PG allocations / section reads.
    unsafe {
        let sec = sift_part_section(part.cast(), SEC_DERIVED_LIST);
        if sec.is_null() {
            return ptr::null_mut();
        }
        let (hdr, len) = read_dl_hdr_checked(rel, part, sec, true);
        let mut rc: c_int = 0;
        let ncols = (*part).hdr.ncols as c_int;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_list_validate_hdr(&hdr, len, ncols, &mut rc, eb)
        });
        if rc == 1 || rc == 2 {
            let msg = if rc == 1 {
                c"the derived list header has invalid fields".as_ptr()
            } else {
                c"the embedded pre-aggregate lies outside the derived list".as_ptr()
            };
            sift_host_lookup_seg_corrupt(
                rel,
                (*part).hdr.part_gen,
                c"The derived list section is damaged: %s.".as_ptr(),
                msg,
            );
        }
        let (dlp, old) = alloc_dlp_in_cx(rel, part, c"sift derived list plan".as_ptr());
        ptr::copy_nonoverlapping(
            (&raw const hdr).cast::<u8>(),
            (&raw mut (*dlp).hdr).cast::<u8>(),
            size_of::<CDerivedListHdr>(),
        );
        if hdr.where_str_len != 0 {
            if !span_ok(
                hdr.where_str_off,
                hdr.where_str_len,
                u64::from(hdr.preagg_off),
            ) {
                sift_host_lookup_seg_corrupt(
                    rel,
                    (*part).hdr.part_gen,
                    c"The derived list predicate is invalid.".as_ptr(),
                    ptr::null(),
                );
            }
            let wlen = hdr.where_str_len as usize;
            let wbuf = host_alloc_bytes(wlen + 1, false);
            sift_part_read_section_bytes(
                rel,
                part,
                sec,
                u64::from(hdr.where_str_off),
                u64::from(hdr.where_str_len),
                wbuf.cast(),
            );
            if opt_slice(wbuf, wlen).contains(&0) {
                sift_host_lookup_seg_corrupt(
                    rel,
                    (*part).hdr.part_gen,
                    c"The derived list predicate is invalid.".as_ptr(),
                    ptr::null(),
                );
            }
            wbuf.add(wlen).write(0);
            (*dlp).where_str = wbuf.cast();
        }
        MemoryContextSwitchTo(old);
        dlp
    }
}

/// Lazily loads lookup dependencies for `dlp` (`sift_derived_list_load_deps`).
///
/// # Safety
/// `dlp` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_load_deps(dlp: *mut SiftDerivedListPart) {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_LIST_LOAD_DEPS,
    );
    if dlp.is_null() {
        return;
    }
    // SAFETY: zero live `Drop` locals across PG allocations / section reads.
    unsafe {
        if (*dlp).deps_loaded {
            return;
        }
        (*dlp).deps_loaded = true;
        let old = MemoryContextSwitchTo((*dlp).cx);
        let part = (*dlp).part.cast::<CSiftPart>();
        if !sift_part_section(part.cast(), SEC_LOOKUP_DEPS).is_null() {
            load_deps_v2((*dlp).source, part, dlp, false);
        } else {
            let sec = sift_part_section(part.cast(), SEC_DERIVED_LIST);
            let dh = &*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
            let last = (dh.n_out as usize) - 1;
            let off = align8(u64::from(dh.dict_off[last]) + u64::from(dh.dict_len[last]));
            let data = host_alloc_bytes(dh.preagg_off as usize, false);
            if off > u64::from(dh.preagg_off) {
                sift_host_lookup_seg_corrupt(
                    (*dlp).source,
                    (*part).hdr.part_gen,
                    c"The derived list has invalid granule dependencies.".as_ptr(),
                    ptr::null(),
                );
            }
            if off < u64::from(dh.preagg_off) {
                sift_part_read_section_bytes(
                    (*dlp).source,
                    part,
                    sec,
                    off,
                    u64::from(dh.preagg_off) - off,
                    data.add(off as usize).cast(),
                );
            }
            if !read_dependencies(dlp, data, off, (*part).hdr.ngranules) {
                sift_host_lookup_seg_corrupt(
                    (*dlp).source,
                    (*part).hdr.part_gen,
                    c"The derived list has invalid granule dependencies.".as_ptr(),
                    ptr::null(),
                );
            }
        }
        MemoryContextSwitchTo(old);
    }
}

/// Lazily opens the embedded raw cube of `dlp` (`sift_derived_list_raw_cube`).
///
/// # Safety
/// `dlp` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_raw_cube(
    dlp: *const SiftDerivedListPart,
) -> *mut CLookupRawCubePart {
    if dlp.is_null() {
        return ptr::null_mut();
    }
    let mdlp = dlp.cast_mut();
    // SAFETY: `dlp` is valid.
    unsafe {
        if !(*mdlp).has_raw_cube {
            return ptr::null_mut();
        }
        if !(*mdlp).raw_cube_loaded {
            (*mdlp).raw_cube =
                sift_lookup_raw_open((*mdlp).source, (*mdlp).part.cast(), (*mdlp).cx).cast();
            (*mdlp).raw_cube_loaded = true;
        }
        (*mdlp).raw_cube.cast()
    }
}

/// Closes a `SiftDerivedListPart` (`sift_derived_list_close`).
///
/// # Safety
/// `dlp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_close(dlp: *mut SiftDerivedListPart) {
    // SAFETY: deletes PG context owning `dlp`.
    unsafe { MemoryContextDelete((*dlp).cx) };
}

/// Returns whether granule `g` of `dlp` depends on lookup tables (`sift_derived_list_granule_dependent`).
///
/// # Safety
/// `dlp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_granule_dependent(
    dlp: *const SiftDerivedListPart,
    g: u32,
) -> bool {
    // SAFETY: `dlp` is valid.
    unsafe {
        if !dlp.is_null() && !(*dlp).deps_loaded {
            sift_derived_list_load_deps(dlp.cast_mut());
        }
        if !(*dlp).deps_v2_hdr.is_null()
            && ((*(*dlp).deps_v2_hdr).flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0
        {
            return false;
        }
        if !(*dlp).deps_v2_slots.is_null() {
            return ((*(*dlp).deps_v2_slots.add(g as usize)).flags & SIFT_LDEP_SLOT_BYPASS) == 0;
        }
        ((*dlp).hdr.flags & SIFT_DERIVED_LIST_BYPASS_ONLY) == 0
            && ((*dlp).dependent.is_null()
                || ((*(*dlp).dependent.add((g / 8) as usize) >> (g % 8)) & 1) != 0)
    }
}

/// Checks whether `part` matches the identity and predicate of `view` (`sift_derived_list_matches_view`).
///
/// # Safety
/// `part` and `view` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_matches_view(
    part: *const SiftDerivedListPart,
    view: *const CDerivedListBuildView,
) -> bool {
    // SAFETY: `part` and `view` are valid.
    unsafe {
        if (*view).snapshot.is_null() {
            return false;
        }
        let ha = &*(&raw const (*part).hdr).cast::<[u8; 168]>();
        let hb = &*(&raw const (*view).header).cast::<[u8; 168]>();
        let wa = if (*part).where_str.is_null() {
            None
        } else {
            Some(CStr::from_ptr((*part).where_str).to_bytes())
        };
        let wb = if (*view).where_str.is_null() {
            None
        } else {
            Some(CStr::from_ptr((*view).where_str).to_bytes())
        };
        derived_hdr_matches_view(ha, hb, wa, wb)
    }
}

/// Verifies exact probe refs for granule `g` against `cache` (`sift_derived_list_refs_match`).
///
/// # Safety
/// `dlp` and `cache` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_refs_match(
    dlp: *const SiftDerivedListPart,
    g: u32,
    cache: *mut c_void,
    route_changed: *mut bool,
) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(
        crate::f2c_preagg_derived_ffi::F2C_PV_DER_LIST_REFS_MATCH,
    );
    // SAFETY: zero live `Drop` locals across PG cache probes / corruption calls.
    unsafe {
        if !route_changed.is_null() {
            route_changed.write(false);
        }
        if !(*dlp).deps_v2_hdr.is_null()
            && ((*(*dlp).deps_v2_hdr).flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0
        {
            return true;
        }
        if !(*dlp).deps_v2_slots.is_null() {
            if (*(*dlp).deps_v2_slots.add(g as usize)).refs_len == 0 {
                return false;
            }
        } else if (*dlp).refs.is_null() || (*(*dlp).refs.add(g as usize)).len == 0 {
            return false;
        }
        let dh = &*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
        let dirty = sift_derived_list_dirty_view(cache, dh);
        let mut refs_off = 0u64;
        let mut corrupt = false;
        if sift_lookup_deps_pruned(dlp, g, dirty, &mut refs_off, &mut corrupt) {
            return true;
        }
        if corrupt {
            seg_corrupt_ref_trunc(dlp);
        }
        let skip_unlisted_fk =
            !dirty.is_null() && (*dirty).lookup_unchanged && (*dirty).entity_exact;
        let skip_unlisted_map =
            !dirty.is_null() && (*dirty).entity_unchanged && (*dirty).lookup_exact;
        let spec_sig = if !route_changed.is_null() || skip_unlisted_map {
            sift_lookup_spec_sig(dh.lk_attr_attnum, dh.lk_key_attnum[0], dh.lk_key_attnum[1])
        } else {
            0
        };
        let mut it = MaybeUninit::<SiftDepsRefIter>::zeroed();
        if !(*dlp).deps_v2_slots.is_null() {
            let pooled = !(*dlp).deps_v2_hdr.is_null()
                && ((*(*dlp).deps_v2_hdr).flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
            let sl = &*(*dlp).deps_v2_slots.add(g as usize);
            sift_deps_ref_iter_init(
                it.as_mut_ptr(),
                (*dlp).deps_v2_data.add(sl.refs_off as usize).cast(),
                sl.refs_len,
                pooled,
                dh.n_out,
                (*dlp).deps_pool_nstrings,
                (*dlp).deps_pool_offs,
                (*dlp).deps_pool_bytes,
            );
        } else {
            let sp = *(*dlp).refs.add(g as usize);
            sift_deps_ref_iter_init(
                it.as_mut_ptr(),
                (*dlp)
                    .ref_data
                    .add((sp.off as usize) + (refs_off as usize))
                    .cast(),
                sp.len - (refs_off as u32),
                false,
                dh.n_out,
                0,
                ptr::null(),
                ptr::null(),
            );
        }
        let itr = it.assume_init_mut();
        if sift_host_lookup_cache_has_entity_idx(cache) {
            let (fks_pg, nfks, pref_corrupt) = {
                let rlen = (itr.end as usize).saturating_sub(itr.ptr as usize);
                let rbytes = opt_slice(itr.ptr, rlen);
                let dids = if dirty.is_null() {
                    &[][..]
                } else {
                    opt_slice((*dirty).entity_ids.keys, (*dirty).entity_ids.n as usize)
                };
                match collect_ref_prefetch_fks(
                    rbytes,
                    itr.pooled,
                    dh.n_out,
                    skip_unlisted_fk,
                    !dirty.is_null() && (*dirty).entity_unkeyed_add,
                    dids,
                ) {
                    Some(v) if !v.is_empty() => {
                        let p = host_alloc_bytes(v.len() * size_of::<i64>(), false).cast::<i64>();
                        if !p.is_null() {
                            ptr::copy_nonoverlapping(v.as_ptr(), p, v.len());
                        }
                        (p, v.len() as c_int, false)
                    }
                    Some(_) => (ptr::null_mut(), 0, false),
                    None => (ptr::null_mut(), 0, true),
                }
            };
            if pref_corrupt {
                seg_corrupt_ref_trunc(dlp);
            }
            if nfks > 0 && !fks_pg.is_null() {
                sift_derived_cache_prefetch_fks(
                    cache,
                    fks_pg,
                    nfks,
                    sift_f2c_current_mem_ctx().cast(),
                );
            }
            if !fks_pg.is_null() {
                sift_host_free(fks_pg.cast());
            }
        }
        let mut rec = MaybeUninit::<SiftDepsRefRec>::zeroed();
        while sift_deps_ref_iter_next(itr, rec.as_mut_ptr(), &mut corrupt) {
            let rr = rec.assume_init_ref();
            if rr.key_len[0] == u32::MAX
                || ((rr.key_len[1] == u32::MAX) != (dh.lk_key_attnum[1] == 0))
            {
                seg_corrupt_ref_trunc(dlp);
            }
            let mut key = CDerivedLookupKey {
                p: [ptr::null(); 3],
                len: [0; 3],
                _pad: 0,
            };
            for i in 0..2 {
                if rr.key_len[i] != u32::MAX {
                    key.p[i + 1] = rr.key[i];
                    key.len[i + 1] = rr.key_len[i];
                }
            }
            if skip_unlisted_fk
                && (!(*dirty).entity_unkeyed_add || rr.out_len[0] != u32::MAX)
                && !sift_host_lookup_conn_has(&raw const (*dirty).entity_ids, rr.fk)
            {
                continue;
            }
            let mut attr: *const DerivedStrHdr = ptr::null();
            if !sift_derived_cache_entity(cache, rr.fk, (&raw mut attr).cast()) {
                return false;
            }
            let mut scratch = MaybeUninit::<CDerivedLookupEntry>::zeroed();
            let mut entry: *mut CDerivedLookupEntry = ptr::null_mut();
            if !attr.is_null() {
                key.p[0] = attr.add(1).cast::<c_char>();
                key.len[0] = (*attr).len;
                if skip_unlisted_map {
                    let h_ref = hash_lookup_key(spec_sig, &key);
                    if !sift_host_lookup_conn_has(&raw const (*dirty).map_hashes, h_ref) {
                        continue;
                    }
                }
                entry = sift_derived_cache_probe(cache, &key, scratch.as_mut_ptr());
                if !entry.is_null() && (*entry).invalid {
                    return false;
                }
            }
            let ref_slice = |p: *const c_char, l: u32| -> Option<&[u8]> {
                if l == u32::MAX {
                    None
                } else {
                    Some(opt_slice(p.cast::<u8>(), l as usize))
                }
            };
            if !lookup_ref_outputs_match(
                dh.n_out,
                [
                    ref_slice(rr.out[0], rr.out_len[0]),
                    ref_slice(rr.out[1], rr.out_len[1]),
                ],
                [entry_out_slice(entry, 0), entry_out_slice(entry, 1)],
            ) {
                return false;
            }
            if !route_changed.is_null() && !attr.is_null() {
                let h_fresh = hash_lookup_key(spec_sig, &key);
                if !sift_lookup_deps_has_map(dlp, g, h_fresh) {
                    route_changed.write(true);
                }
            }
        }
        if corrupt {
            seg_corrupt_ref_trunc(dlp);
        }
        true
    }
}
