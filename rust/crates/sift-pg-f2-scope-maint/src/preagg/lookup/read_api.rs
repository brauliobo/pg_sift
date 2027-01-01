use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::pdl::lookup::{sift_derived_cache_prefetch_fks, sift_host_lookup_seg_corrupt};
use crate::f2::preagg::pdl::preagg::sift_f2c_current_mem_ctx;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::zero::FromZeros;
#[inline]
unsafe fn sift_derived_cache_probe(
    cache: *mut sift_abi::HostLookupCache,
    key: *const CDerivedLookupKey,
    scratch: *mut CDerivedLookupEntry,
) -> *mut CDerivedLookupEntry {
    unsafe {
        (crate::f2::preagg::pdl::lookup_probe::sift_derived_cache_probe(cache.cast(), key.cast(), scratch.cast()))
            .cast()
    }
}
use crate::f2::consts::{SEC_DERIVED_LIST, SEC_LOOKUP_DEPS, SEC_LOOKUP_RAW_CUBE};
use crate::f2::preagg::common::MemoryContextDelete;
use crate::f2::preagg::lookup::cache::sift_derived_cache_entity;
use crate::f2::preagg::lookup::deps::{
    GranuleReads, SiftDerivedListPart, SiftLookupDirtyView, align8, sift_lookup_spec_sig, sift_map_key_hash,
};
use crate::f2::preagg::lookup::orch::{
    sift_derived_list_dirty_view, sift_host_lookup_cache_has_entity_idx, sift_host_lookup_conn_has,
};
use crate::guard::opt_slice;
use crate::host::sift_mem_allocset_create;
use crate::host::{open_embedded, sift_lookup_raw_open, sift_part_section, validate_list_header};
use crate::host::{sift_part_read_section_bytes, sift_part_section_length, sift_part_view_section};
use crate::shared::{
    CDerivedListBuildView, CDerivedListHdr, CLookupRawCubePart, CSecDirEntry, CSiftPart, copy_hdr_and_dicts,
};
pub(crate) use crate::shared::{CDerivedLookupEntry, CDerivedLookupKey, DerivedStrHdr};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_part::lookup::cache::derived_hdr_matches_view;
use sift_f2_part::lookup::decl::{DerivedPrefixErr, decode_derived_list_prefix};
use sift_f2_part::lookup::dict::lookup_ref_outputs_match;
use sift_f2_part::lookup::list_deps::ListDeps;
use sift_f2_wire::lookup_deps::DepRefs;
use sift_pg_f2_storage::host::{SiftPartDictC, check_deps_section, counted_refs, open_deps_section};
#[inline]
fn hash_lookup_key(spec_sig: u32, key: &CDerivedLookupKey) -> i64 {
    unsafe {
        sift_map_key_hash(
            spec_sig,
            key.attribute,
            key.attribute_len,
            key.keys[0],
            key.lengths[0],
            key.keys[1],
            key.lengths[1],
        ) as i64
    }
}
#[inline]
unsafe fn entry_out_slice<'a>(entry: Option<&CDerivedLookupEntry>, idx: usize) -> Option<&'a [u8]> {
    unsafe {
        let s = entry?.out[idx];
        let len = s.as_ref()?.len as usize;
        Some(opt_slice(s.add(1).cast::<u8>(), len))
    }
}
#[inline]
fn span_ok(off: u32, len: u32, limit: u64) -> bool {
    let uo = u64::from(off);
    uo >= (size_of::<CDerivedListHdr>() as u64) && uo <= limit && u64::from(len) <= limit - uo
}
unsafe fn list_corrupt(list: &SiftDerivedListPart, message: &CStr, detail: Option<&CStr>) -> ! {
    unsafe {
        let detail = detail.map_or(ptr::null(), CStr::as_ptr);
        sift_host_lookup_seg_corrupt(list.source, (*list.part).hdr().part_gen, message.as_ptr(), detail)
    }
}
unsafe fn refs_corrupt(list: &SiftDerivedListPart) -> ! {
    unsafe { list_corrupt(list, c"A derived list granule reference is truncated.", None) }
}
unsafe fn read_dl_hdr_checked(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    sec: *const CSecDirEntry,
    check_len: bool,
) -> (CDerivedListHdr, u64) {
    unsafe {
        let len = sift_part_section_length(rel, &*part, (*sec).tag);
        if check_len && len < (size_of::<CDerivedListHdr>() as u64) {
            sift_host_lookup_seg_corrupt(
                rel.as_ptr(),
                (*part).hdr().part_gen,
                c"The derived list header is truncated.".as_ptr(),
                ptr::null(),
            );
        }
        let mut hdr: CDerivedListHdr = FromZeros::new_zeroed();
        sift_part_read_section_bytes(
            rel.as_ptr(),
            part,
            sec,
            0,
            size_of::<CDerivedListHdr>() as u64,
            (&raw mut hdr).cast(),
        );
        if (hdr.preagg_off as usize) < size_of::<CDerivedListHdr>()
            || u64::from(hdr.preagg_off) > len
            || (hdr.preagg_off as usize) > PG_MAX_ALLOC_SIZE
        {
            sift_host_lookup_seg_corrupt(
                rel.as_ptr(),
                (*part).hdr().part_gen,
                c"The derived list prefix lies outside the section.".as_ptr(),
                ptr::null(),
            );
        }
        (hdr, len)
    }
}
/// Puts a list in a memory context of its own and makes that the current one.
unsafe fn new_list(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    hdr: CDerivedListHdr,
    cx_name: &CStr,
) -> (*mut SiftDerivedListPart, sift_pg_base::pg::PgMcxtGuard) {
    unsafe {
        let cx = sift_mem_allocset_create(sift_f2c_current_mem_ctx(), cx_name.as_ptr());
        let mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut list = SiftDerivedListPart::new(cx.cast::<sift_abi::HostMemCtx>().as_ref(), rel, Some(part), hdr);
        list.has_raw_cube = !sift_part_section(part, SEC_LOOKUP_RAW_CUBE).is_null();
        let place = host_alloc_array::<SiftDerivedListPart>(1, false);
        place.write(list);
        (place, mcxt)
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
    unsafe {
        let bytes = opt_slice(section.cast::<u8>(), size as usize);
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

        h.cast::<CDerivedListHdr>().write(copy_hdr_and_dicts::<CDerivedListHdr, _>(
            bytes,
            &dicts,
            usize::from(n_out),
            |d| (d.n, d.off_pos, d.bytes_pos),
            sift_pg_base::guard::opt_slice_mut(dict.cast(), usize::from(n_out)),
        ));

        ptr::null()
    }
}
pub unsafe fn sift_rs_derived_list_decode_api(
    section: *const c_void,
    len: u64,
    ncols: c_int,
    h: *mut CDerivedListHdr,
    dict: *mut SiftPartDictC,
) -> *const c_char {
    unsafe { decode_prefix(section, len, len, ncols, h, dict) }
}
/// Where the dependencies start in a list section: after its last dictionary.
fn list_deps_start(hdr: &CDerivedListHdr) -> u64 {
    let last = usize::from(hdr.n_out) - 1;
    align8(u64::from(hdr.dict_off[last]) + u64::from(hdr.dict_len[last]))
}
/// Reads what the list section itself says. `tail` is the end of its prefix, and lives as long as the list.
unsafe fn read_list_deps(list: &SiftDerivedListPart, tail: &'static [u8]) {
    unsafe {
        let Some(deps) = ListDeps::parse(tail, list.hdr.flags, (*list.part).hdr().ngranules) else {
            list_corrupt(list, c"The derived list has invalid granule dependencies.", None)
        };
        list.set_list_deps(deps);
    }
}
unsafe fn read_deps_section(list: &SiftDerivedListPart, check_all: bool) {
    unsafe {
        let sec = sift_part_section(list.part, SEC_LOOKUP_DEPS);
        if sec.is_null() {
            list.set_section(None);
            return;
        }
        let bytes = sift_part_view_section(&*list.source, &*list.part, SEC_LOOKUP_DEPS);
        let open = if check_all { check_deps_section } else { open_deps_section };
        match open(bytes, (*list.part).hdr().ngranules, list.lookup_spec()) {
            Ok(section) => list.set_section(Some(section)),
            Err(damage) => list_corrupt(list, c"The lookup dependencies section is damaged: %s.", Some(damage)),
        }
    }
}
unsafe fn derived_list_open_impl(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    load_deps: bool,
) -> *mut SiftDerivedListPart {
    unsafe {
        let part_ref = &*part;
        let sec = sift_part_section(part, SEC_DERIVED_LIST);
        if sec.is_null() {
            return ptr::null_mut();
        }
        let (hdr, len) = read_dl_hdr_checked(rel, part, sec, false);
        let (dlp, old) = new_list(rel, part, hdr, c"sift derived list");
        let data = callback_result(alloc_typed::<u8>(hdr.preagg_off as usize, false));
        sift_pg_base::guard::copy_opt((&raw const hdr).cast::<u8>(), data, size_of::<CDerivedListHdr>());
        let rem = u64::from(hdr.preagg_off) - (size_of::<CDerivedListHdr>() as u64);
        sift_part_read_section_bytes(
            rel.as_ptr(),
            part,
            sec,
            size_of::<CDerivedListHdr>() as u64,
            rem,
            data.add(size_of::<CDerivedListHdr>()).cast(),
        );
        let dlp_ref = &mut *dlp;
        let error = decode_prefix(
            data.cast(),
            u64::from(hdr.preagg_off),
            len,
            i32::from(part_ref.hdr().ncols),
            &raw mut dlp_ref.hdr,
            dlp_ref.dict.as_mut_ptr(),
        );
        if !error.is_null() {
            sift_host_lookup_seg_corrupt(
                rel.as_ptr(),
                part_ref.hdr().part_gen,
                c"The derived list section is damaged: %s.".as_ptr(),
                error,
            );
        }
        let dh = &dlp_ref.hdr;
        if dh.where_str_len != 0 {
            let wlen = dh.where_str_len as usize;
            let wbuf = callback_result(alloc_typed::<u8>(wlen + 1, false));
            sift_pg_base::guard::copy_opt(data.add(dh.where_str_off as usize), wbuf, wlen);
            wbuf.add(wlen).write(0);
            dlp_ref.where_str = wbuf.cast();
        }
        let list = &*dlp;
        let dh = &list.hdr;
        let prefix: &'static [u8] = opt_slice(data, dh.preagg_off as usize);
        let Some(tail) = prefix.get(list_deps_start(dh) as usize..) else {
            list_corrupt(list, c"The derived list has invalid granule dependencies.", None)
        };
        read_list_deps(list, tail);
        if load_deps || sift_part_section(part, SEC_LOOKUP_DEPS).is_null() {
            read_deps_section(list, true);
        }
        let pa_off = u64::from(dh.preagg_off);
        let pa_len = u64::from(dh.preagg_len);
        let n_out = c_int::from(dh.n_out);
        (*dlp).preagg = crate::pg_result_val(Some(rel), || {
            open_embedded(rel, &*part, SEC_DERIVED_LIST, pa_off, pa_len, n_out).map(ptr::from_mut)
        })
        .cast();
        drop(old);
        dlp
    }
}
pub unsafe fn sift_derived_list_open(rel: *mut sift_abi::HostRel, part: *const CSiftPart) -> *mut SiftDerivedListPart {
    unsafe { derived_list_open_impl(&*rel, &*part, true) }
}
pub unsafe extern "C" fn sift_derived_list_open_query(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
) -> *mut SiftDerivedListPart {
    unsafe { derived_list_open_impl(&*rel, &*part, false) }
}
pub unsafe fn sift_derived_list_open_plan(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
) -> *mut SiftDerivedListPart {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_LIST_OPEN_PLAN);
    unsafe {
        let part_ref = &*part;
        let sec = sift_part_section(part, SEC_DERIVED_LIST);
        if sec.is_null() {
            return ptr::null_mut();
        }
        let (hdr, len) = read_dl_hdr_checked(&*rel, &*part, sec, true);
        let ncols = i32::from(part_ref.hdr().ncols);
        let rc = validate_list_header(&hdr, len, ncols);
        if rc == 1 || rc == 2 {
            let msg = if rc == 1 {
                c"the derived list header has invalid fields".as_ptr()
            } else {
                c"the embedded pre-aggregate lies outside the derived list".as_ptr()
            };
            sift_host_lookup_seg_corrupt(
                rel,
                part_ref.hdr().part_gen,
                c"The derived list section is damaged: %s.".as_ptr(),
                msg,
            );
        }
        let (dlp, old) = new_list(&*rel, &*part, hdr, c"sift derived list plan");
        if hdr.where_str_len != 0 {
            if !span_ok(hdr.where_str_off, hdr.where_str_len, u64::from(hdr.preagg_off)) {
                sift_host_lookup_seg_corrupt(
                    rel,
                    part_ref.hdr().part_gen,
                    c"The derived list predicate is invalid.".as_ptr(),
                    ptr::null(),
                );
            }
            let wlen = hdr.where_str_len as usize;
            let wbuf = callback_result(alloc_typed::<u8>(wlen + 1, false));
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
                    part_ref.hdr().part_gen,
                    c"The derived list predicate is invalid.".as_ptr(),
                    ptr::null(),
                );
            }
            wbuf.add(wlen).write(0);
            (*dlp).where_str = wbuf.cast();
        }
        drop(old);
        dlp
    }
}
pub unsafe extern "C" fn sift_derived_list_load_deps(dlp: *mut SiftDerivedListPart) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_LIST_LOAD_DEPS);
    unsafe {
        if let Some(list) = dlp.as_ref() {
            load_deps(list);
        }
    }
}
unsafe fn load_deps(list: &SiftDerivedListPart) {
    unsafe {
        if list.deps_loaded() {
            return;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(list.cx.cast());
        if sift_part_section(list.part, SEC_LOOKUP_DEPS).is_null() {
            let (start, end) = (list_deps_start(&list.hdr), u64::from(list.hdr.preagg_off));
            let Some(len) = end.checked_sub(start) else {
                list_corrupt(list, c"The derived list has invalid granule dependencies.", None)
            };
            let tail = callback_result(alloc_typed::<u8>(len as usize, false));
            if len != 0 {
                let sec = sift_part_section(list.part, SEC_DERIVED_LIST);
                sift_part_read_section_bytes(list.source, list.part, sec, start, len, tail.cast());
            }
            read_list_deps(list, opt_slice(tail, len as usize));
        }
        read_deps_section(list, false);
    }
}
pub unsafe fn sift_derived_list_raw_cube(dlp: *const SiftDerivedListPart) -> *mut CLookupRawCubePart {
    unsafe {
        let Some(list) = dlp.as_ref().filter(|list| list.has_raw_cube) else { return ptr::null_mut() };
        *list.raw_cube.get_or_init(|| {
            sift_lookup_raw_open(
                &*list.source,
                &*list.part,
                <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(list.cx.cast()),
            )
            .map_or(ptr::null_mut(), ptr::from_mut)
        })
    }
}
pub unsafe extern "C" fn sift_derived_list_close(dlp: *mut SiftDerivedListPart) {
    unsafe { MemoryContextDelete((*dlp).cx.cast()) };
}
pub unsafe fn sift_derived_list_granule_dependent(list: &SiftDerivedListPart, g: u32) -> bool {
    unsafe { load_deps(list) };
    list.is_dependent(g)
}
pub unsafe extern "C" fn sift_derived_list_matches_view(
    part: *const SiftDerivedListPart,
    view: *const CDerivedListBuildView,
) -> bool {
    unsafe {
        let view = &*view;
        let part = &*part;
        if view.snapshot.is_null() {
            return false;
        }
        let ha = &*(&raw const part.hdr).cast::<[u8; 168]>();
        let hb = &*(&raw const view.header).cast::<[u8; 168]>();
        let wa = if part.where_str.is_null() { None } else { Some(CStr::from_ptr(part.where_str).to_bytes()) };
        let wb = if view.where_str.is_null() { None } else { Some(CStr::from_ptr(view.where_str).to_bytes()) };
        derived_hdr_matches_view(ha, hb, wa, wb)
    }
}
/// The entities of `refs` that a lookup row may have changed. None when a reference is damaged.
fn listed_entities(refs: DepRefs<'_>, only_changed: Option<&SiftLookupDirtyView>, ids: &[i64]) -> Option<Vec<i64>> {
    let mut entities = Vec::new();
    for row in refs {
        let row = row.ok()?;
        let kept = only_changed.is_none_or(|changed| {
            changed.entity_unkeyed_add && row.outs[0].is_none() || ids.binary_search(&row.fk).is_ok()
        });
        if kept {
            entities.push(row.fk);
        }
    }
    Some(entities)
}
/// Looks up the entities of `refs` in one go, when the cache can do that by an index.
unsafe fn prefetch_entities(
    list: &SiftDerivedListPart,
    cache: &sift_abi::HostLookupCache,
    refs: DepRefs<'_>,
    only_changed: Option<&SiftLookupDirtyView>,
) {
    unsafe {
        if !sift_host_lookup_cache_has_entity_idx(cache.as_ptr().cast()) {
            return;
        }
        let ids =
            only_changed.map_or(&[][..], |changed| opt_slice(changed.entity_ids.keys, changed.entity_ids.n as usize));
        let Some(entities) = listed_entities(refs, only_changed, ids) else { refs_corrupt(list) };
        if entities.is_empty() {
            return;
        }
        let fks = host_alloc_array::<i64>(entities.len(), false);
        sift_pg_base::guard::write_slice(fks, &entities);
        let n = entities.len() as c_int;
        drop(entities);
        sift_derived_cache_prefetch_fks(cache.as_ptr().cast(), fks, n, sift_f2c_current_mem_ctx());
        sift_pg_base::c::sift_host_free(fks);
    }
}
/// Whether the lookup rows that the granule was built from are the current ones. `route_changed` says whether one of
/// them now has a map key that the granule does not list.
pub unsafe fn sift_derived_list_refs_match(
    list: &SiftDerivedListPart,
    g: u32,
    cache: *mut sift_abi::HostLookupCache,
    mut route_changed: Option<&mut bool>,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_LIST_REFS_MATCH);
    unsafe {
        if let Some(changed) = route_changed.as_deref_mut() {
            *changed = false;
        }
        if list.is_bypass_only() {
            return true;
        }
        if list.refs_len(g) == 0 {
            return false;
        }
        let dh = &list.hdr;
        let dirty = sift_derived_list_dirty_view(cache, dh).as_ref();
        let Some(granule) = GranuleReads::of(list, g) else { refs_corrupt(list) };
        if granule.is_untouched(dirty) {
            return true;
        }
        let only_fks = dirty.filter(|dirty| dirty.lookup_unchanged && dirty.entity_exact);
        let only_maps = dirty.filter(|dirty| dirty.entity_unchanged && dirty.lookup_exact);
        let spec_sig = sift_lookup_spec_sig(dh.lk_attr_attnum, dh.lk_key_attnum[0], dh.lk_key_attnum[1]);
        prefetch_entities(list, &*cache, granule.refs(dh.n_out), only_fks);
        for row in counted_refs(granule.refs(dh.n_out)) {
            let Ok(row) = row else { refs_corrupt(list) };
            if row.keys[0].is_none() || row.keys[1].is_none() != (dh.lk_key_attnum[1] == 0) {
                refs_corrupt(list);
            }
            if only_fks.is_some_and(|dirty| {
                (!dirty.entity_unkeyed_add || row.outs[0].is_some())
                    && !sift_host_lookup_conn_has(&raw const dirty.entity_ids, row.fk)
            }) {
                continue;
            }
            let mut attr: *const DerivedStrHdr = ptr::null();
            if !sift_derived_cache_entity(cache, row.fk, (&raw mut attr).cast()) {
                return false;
            }
            let mut scratch = CDerivedLookupEntry::default();
            let mut entry: *mut CDerivedLookupEntry = ptr::null_mut();
            let mut map_hash = None;
            if !attr.is_null() {
                let mut key = CDerivedLookupKey {
                    attribute: attr.add(1).cast::<c_char>(),
                    attribute_len: (*attr).len,
                    ..CDerivedLookupKey::default()
                };
                for (i, part) in row.keys.iter().enumerate() {
                    if let Some(part) = part {
                        (key.keys[i], key.lengths[i]) = (part.as_ptr().cast(), part.len() as u32);
                    }
                }
                if route_changed.is_some() || only_maps.is_some() {
                    let hash = hash_lookup_key(spec_sig, &key);
                    if only_maps.is_some_and(|dirty| !sift_host_lookup_conn_has(&raw const dirty.map_hashes, hash)) {
                        continue;
                    }
                    map_hash = Some(hash);
                }
                entry = sift_derived_cache_probe(cache, &key, &raw mut scratch);
                if !entry.is_null() && (*entry).invalid {
                    return false;
                }
            }
            if !lookup_ref_outputs_match(
                dh.n_out,
                row.outs,
                [entry_out_slice(entry.as_ref(), 0), entry_out_slice(entry.as_ref(), 1)],
            ) {
                return false;
            }
            if let (Some(changed), Some(hash)) = (route_changed.as_deref_mut(), map_hash)
                && !granule.lists_map(hash)
            {
                *changed = true;
            }
        }
        true
    }
}
