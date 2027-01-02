use super::{
    CDerivedLookupEntry, CLookupCacheMeta, DerivedStrHdr, LookupRefs, SiftDerivedListBuild, sift_derived_cache_probe,
};
use crate::f2::storage::l0::rdep::{sift_rdep_add_composite, sift_rdep_add_i64};
use crate::f2::storage::lookup::codecs::sift_lookup_elem_str;
use crate::f2::storage::lookup::deps_writer::{sift_deps_writer_max_bytes, sift_deps_writer_used_bytes};
use crate::f2::storage::lookup::raw_remap::CDerivedLookupKey;
use crate::guard::opt_slice;
use crate::host::{SiftColIn, SiftDictEnc};
use core::ffi::{c_char, c_int};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;

use core::ptr;
use sift_abi::agg::SIFT_CELL_STR;
use sift_f2_derived::rdep::{SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP};
use sift_f2_part::lookup::cache::{GranuleRefDeduper, derive_granule_tags_ok};
use sift_f2_scope_store::dims_decode::key_row_present;
use sift_pg_base::pg::McxtRef;
pub(in crate::storage::lookup) fn dict_intern(b: &mut SiftDerivedListBuild, i: usize, bytes: &[u8]) -> Option<u32> {
    match unsafe { &mut *b.dict[i] }.intern(bytes) {
        Some(c) => Some(c),
        None => {
            b.skip = true;
            None
        }
    }
}
pub(super) fn refs_init(refs: &mut LookupRefs, cx: McxtRef<'_>) {
    *refs = sift_pg_base::zero::FromZeros::new_zeroed();
    refs.complete = true;
    let (d, _) = unsafe {
        sift_pg_base::pg::error::callback_result(sift_pg_base::pg::mcxt::pg_own_box(
            cx.as_ptr(),
            GranuleRefDeduper::new(),
        ))
    };
    refs.deduper = d;
}
pub(in crate::storage::lookup) fn remember_ref(
    b: &mut SiftDerivedListBuild,
    g: u32,
    refs: &mut LookupRefs,
    fk: i64,
    key: &CDerivedLookupKey,
    entry: Option<&CDerivedLookupEntry>,
) {
    unsafe {
        let used = sift_deps_writer_used_bytes(b.deps_writer.as_ref());
        let max_b = sift_deps_writer_max_bytes(b.deps_writer.as_ref());
        let opt_c =
            |p: *const c_char, l: u32| -> Option<&[u8]> { sift_pg_base::guard::some_slice(p.cast::<u8>(), l as usize) };
        let output = |i: usize| {
            let e = entry.filter(|_| i < usize::from(b.h.n_out))?;
            let hdr = e.out[i].as_ref()?;
            Some(opt_slice(e.out[i].add(1).cast::<u8>(), hdr.len as usize))
        };
        let ded = &mut *refs.deduper;
        let added = ded.record(
            fk,
            opt_c(key.keys[0], key.lengths[0]),
            opt_c(key.keys[1], key.lengths[1]),
            output(0),
            output(1),
            used,
            max_b,
        );
        refs.complete = ded.complete;
        if !added {
            return;
        }
        (crate::host::bindings().preagg.sift_gran_deps_add_fk)(&mut refs.deps, fk);
        sift_rdep_add_i64(Some(&mut b.rdep), SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, b.spec64, fk, g);
        if !key.attribute.is_null() {
            let mh = (crate::host::bindings().preagg.sift_map_key_hash)(
                b.spec_sig,
                key.attribute,
                key.attribute_len,
                key.keys[0],
                key.lengths[0],
                key.keys[1],
                key.lengths[1],
            );
            (crate::host::bindings().preagg.sift_gran_deps_add_map)(&mut refs.deps, mh as i64);
            sift_rdep_add_composite(
                &mut b.rdep,
                SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                b.spec64,
                mh,
                [(key.attribute, key.attribute_len), (key.keys[0], key.lengths[0]), (key.keys[1], key.lengths[1])]
                    .map(|(p, n)| sift_pg_base::guard::some_slice(p.cast(), n as usize)),
                g,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn derive_granule(
    b: &mut SiftDerivedListBuild,
    meta: &CLookupCacheMeta,
    g: u32,
    cols: &[SiftColIn],
    dicts: &[Option<&SiftDictEnc>],
    nrows: c_int,
    selected: Option<&[bool]>,
    out: &mut [SiftColIn],
    dependent: &mut bool,
    refs: &mut LookupRefs,
) -> bool {
    unsafe {
        let nr = nrows.max(0) as usize;
        let c = b.cache;
        let fk = &cols[meta.fk as usize];
        let list = &cols[meta.group as usize];
        let flag = usize::try_from(meta.bypass).ok().and_then(|i| cols.get(i));
        let flag_ptr = flag.map_or(ptr::null(), core::ptr::from_ref);
        let eoff = opt_slice(list.eoff, nr + 1);
        let base = eoff[0];
        let n = eoff[nr] - base;
        let n_out = usize::from(b.h.n_out);
        let mut code_arr = [ptr::null_mut::<u32>(); 2];
        let mut null_arr = [ptr::null_mut::<bool>(); 2];
        for i in 0..n_out {
            let alloc_n = (n as usize).max(1);
            code_arr[i] = callback_result(alloc_typed::<u32>(alloc_n, true));
            null_arr[i] = callback_result(alloc_typed::<bool>(alloc_n, false));
            let mut col = SiftColIn::default();
            col.kind = SIFT_CELL_STR;
            col.group1 = b.h.list_group1 as u16;
            col.dcode = code_arr[i];
            col.isnull = null_arr[i];
            out[i] = col;
        }
        let sel_ptr = selected.map_or(ptr::null(), <[bool]>::as_ptr);
        (crate::host::bindings().preagg.sift_derived_cache_prefetch_entities)(
            c,
            core::ptr::from_ref(fk).cast(),
            flag_ptr.cast(),
            nrows,
            sel_ptr,
            b.granule,
        );
        let sel_s = selected.unwrap_or(&[]);
        let flag_tag = flag.map_or(&[][..], |fl| opt_slice(fl.tag, nr));
        let flag_null = flag.map_or(&[][..], |fl| opt_slice(fl.isnull, nr));
        let fk_null_s = opt_slice(fk.isnull, nr);
        let fk_i_s = opt_slice(fk.i, nr);
        for row in 0..nr {
            if !sel_s.is_empty() && !sel_s[row] {
                continue;
            }
            let tag = flag_tag.get(row).copied().unwrap_or(0);
            let bypass = flag.is_some() && key_row_present(flag_null.get(row).copied().unwrap_or(false), tag);
            let fk_null = fk_null_s.get(row).copied().unwrap_or(false);
            let row_lo = eoff[row];
            let row_hi = eoff[row + 1];
            if !bypass && row_lo != row_hi {
                *dependent = true;
            }
            let mut attr: *const DerivedStrHdr = ptr::null();
            if !bypass
                && !fk_null
                && !(crate::host::bindings().preagg.sift_derived_cache_entity)(c, fk_i_s[row], (&raw mut attr).cast())
            {
                return false;
            }
            for e in (row_lo - base)..(row_hi - base) {
                let mut key = CDerivedLookupKey::default();
                if let Some(ah) = attr.as_ref() {
                    key.attribute = attr.add(1).cast::<c_char>();
                    key.attribute_len = ah.len;
                }
                for i in 0..2 {
                    if meta.raw[i] < 0 {
                        break;
                    }
                    let rl = meta.raw[i] as usize;
                    let rdict = dicts[rl];
                    if let Some(bytes) = sift_lookup_elem_str(&cols[rl], rdict, e) {
                        key.keys[i] = bytes.as_ptr().cast();
                        key.lengths[i] = bytes.len() as u32;
                    }
                }
                let mut scratch = CDerivedLookupEntry::default();
                let scratch_ptr = ptr::from_mut(&mut scratch);
                let mut entry = None;
                if !key.attribute.is_null() && key.has_keys(meta.has_key1) {
                    entry = sift_derived_cache_probe(&*c, &key, &mut scratch);
                }
                if entry.as_deref().is_some_and(|ent| ent.invalid) {
                    return false;
                }
                if refs.complete && !bypass && !fk_null && key.has_keys(meta.has_key1) {
                    remember_ref(b, g, refs, fk_i_s[row], &key, entry.as_deref());
                }
                if !bypass
                    && let Some(ent) = entry.as_deref_mut()
                    && !ptr::eq(ent, scratch_ptr)
                {
                    if ent.dict_gen != b.part_id {
                        for i in 0..n_out {
                            let o = ent.out[i];
                            if let Some(oh) = o.as_ref() {
                                let sl = opt_slice(o.add(1).cast::<u8>(), oh.len as usize);
                                let Some(cval) = dict_intern(b, i, sl) else {
                                    return false;
                                };
                                ent.dict_code[i] = cval;
                            }
                        }
                        ent.dict_gen = b.part_id;
                    }
                    for i in 0..n_out {
                        let o = ent.out[i];
                        crate::f2::storage::common::raw_slice_mut(null_arr[i], n as usize)[e as usize] = o.is_null();
                        if !o.is_null() {
                            crate::f2::storage::common::raw_slice_mut(code_arr[i], n as usize)[e as usize] =
                                ent.dict_code[i];
                        }
                    }
                    continue;
                }
                for i in 0..n_out {
                    let (p, len) = if bypass {
                        (key.keys[i], key.lengths[i])
                    } else if let Some(o) = entry.as_deref().map(|ent| ent.out[i]).filter(|p| !p.is_null()) {
                        (o.add(1).cast::<c_char>(), (*o).len)
                    } else {
                        (ptr::null(), 0)
                    };
                    crate::f2::storage::common::raw_slice_mut(null_arr[i], n as usize)[e as usize] = p.is_null();
                    if p.is_null() {
                        continue;
                    }
                    let Some(cval) = dict_intern(b, i, opt_slice(p.cast::<u8>(), len as usize)) else {
                        return false;
                    };
                    crate::f2::storage::common::raw_slice_mut(code_arr[i], n as usize)[e as usize] = cval;
                }
            }
        }
    }
    true
}
pub(super) fn derive_granule_ok(
    meta: &CLookupCacheMeta,
    cols: &[SiftColIn],
    nrows: c_int,
    selected: Option<&[bool]>,
) -> bool {
    let nr = usize::try_from(nrows).unwrap_or(0);
    unsafe {
        let eoff_ptr = cols[meta.group as usize].eoff;
        let eoff = opt_slice(eoff_ptr, nr + 1);
        let nelems = eoff.get(nr).copied().unwrap_or(0).saturating_sub(eoff.first().copied().unwrap_or(0)) as usize;
        let row_tag = |idx: c_int| -> Option<&[u8]> {
            let tp = usize::try_from(idx).ok().and_then(|i| cols.get(i))?.tag;
            sift_pg_base::guard::some_slice(tp, nr)
        };
        let elem_tag = |idx: c_int| -> Option<&[u8]> {
            let tp = usize::try_from(idx).ok().and_then(|i| cols.get(i))?.tag;
            sift_pg_base::guard::some_slice(tp, nelems)
        };
        let t_arr =
            [row_tag(meta.fk), row_tag(meta.group), row_tag(meta.bypass), elem_tag(meta.raw[0]), elem_tag(meta.raw[1])];
        derive_granule_tags_ok(nr, selected, eoff, t_arr)
    }
}
