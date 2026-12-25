use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::agg::SIFT_CELL_STR;
use sift_f2_derived::rdep::{SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP};
use sift_f2_part::lookup_cache::{GranuleRefDeduper, derive_granule_tags_ok};

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2_part_l0_ffi::rdep::{sift_rdep_add_composite, sift_rdep_add_i64};
use crate::f2c_preagg_derived_ffi::lookup_deps::{
    sift_gran_deps_add_fk, sift_gran_deps_add_map, sift_map_key_hash,
};
use crate::f2c_preagg_derived_ffi::preagg_distinct::SiftDictEnc;
use crate::f2c_preagg_derived_ffi::preagg_plan::SiftColIn;
use crate::guard::opt_slice;

use super::super::lookup_codecs_ffi::sift_lookup_elem_str;
use super::super::lookup_deps_writer_ffi::{
    sift_deps_writer_max_bytes, sift_deps_writer_used_bytes,
};
use super::super::lookup_raw_remap::CDerivedLookupKey;
use super::{
    CDerivedLookupEntry, CLookupCacheMeta, DerivedStrHdr, LookupRefs,
    MemoryContextRegisterResetCallback, PgMcxtCallback, SiftDerivedListBuild, key_row_present,
    refs_deduper_reset_cb, sift_derived_cache_entity, sift_derived_cache_prefetch_entities,
    sift_derived_cache_probe,
};

pub(super) unsafe fn dict_intern(
    b: *mut SiftDerivedListBuild,
    i: usize,
    p: *const c_char,
    len: u32,
    code_out: &mut u32,
) -> bool {
    // SAFETY: `b` and `b.dict[i]` are live; `p` covers `len` readable bytes.
    let db = unsafe { &mut *(*b).dict[i] };
    // SAFETY: `p` covers `len` readable bytes.
    let sl = unsafe { opt_slice(p.cast::<u8>(), len as usize) };
    match db.intern(sl) {
        Some(c) => {
            *code_out = c;
            true
        }
        None => {
            // SAFETY: `b` is valid.
            unsafe { (*b).skip = true };
            false
        }
    }
}

pub(super) unsafe fn refs_init(refs: *mut LookupRefs, cx: *mut c_void) {
    // SAFETY: `refs` and `cx` are valid.
    unsafe {
        ptr::write_bytes(refs, 0, 1);
        (*refs).complete = true;
        (*refs).deduper = Box::into_raw(Box::new(GranuleRefDeduper::new()));
        (*refs).cb = PgMcxtCallback {
            func: Some(refs_deduper_reset_cb),
            arg: refs.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(cx, &raw mut (*refs).cb);
    }
}

pub(super) unsafe fn remember_ref(
    b: *mut SiftDerivedListBuild,
    g: u32,
    refs: *mut LookupRefs,
    fk: i64,
    key: &CDerivedLookupKey,
    entry: *const CDerivedLookupEntry,
) {
    // SAFETY: `b`, `refs`, and optional `entry` are valid.
    unsafe {
        let n_out = (*b).h.n_out;
        let o0 = if !entry.is_null() && n_out >= 1 {
            (*entry).out[0]
        } else {
            ptr::null()
        };
        let o1 = if !entry.is_null() && n_out >= 2 {
            (*entry).out[1]
        } else {
            ptr::null()
        };
        let used = sift_deps_writer_used_bytes((*b).deps_writer);
        let max_b = sift_deps_writer_max_bytes((*b).deps_writer);
        let opt_c = |p: *const c_char, l: u32| -> Option<&[u8]> {
            if p.is_null() {
                None
            } else {
                Some(opt_slice(p.cast::<u8>(), l as usize))
            }
        };
        let opt_s = |s: *const DerivedStrHdr| -> Option<&[u8]> {
            if s.is_null() {
                None
            } else {
                Some(opt_slice(s.add(1).cast::<u8>(), (*s).len as usize))
            }
        };
        let ded = &mut *(*refs).deduper;
        let added = ded.record(
            fk,
            opt_c(key.p[1], key.len[1]),
            opt_c(key.p[2], key.len[2]),
            opt_s(o0),
            opt_s(o1),
            used,
            max_b,
        );
        (*refs).complete = ded.complete;
        if !added {
            return;
        }
        sift_gran_deps_add_fk(&raw mut (*refs).deps, fk);
        sift_rdep_add_i64(
            &raw mut (*b).rdep,
            SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
            (*b).spec64,
            fk,
            g,
        );
        if !key.p[0].is_null() {
            let mh = sift_map_key_hash(
                (*b).spec_sig,
                key.p[0],
                key.len[0],
                key.p[1],
                key.len[1],
                key.p[2],
                key.len[2],
            );
            sift_gran_deps_add_map(&raw mut (*refs).deps, mh as i64);
            sift_rdep_add_composite(
                &raw mut (*b).rdep,
                SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                (*b).spec64,
                mh,
                key.p[0],
                key.len[0],
                key.p[1],
                key.len[1],
                key.p[2],
                key.len[2],
                g,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn derive_granule(
    b: *mut SiftDerivedListBuild,
    meta: &CLookupCacheMeta,
    g: u32,
    cols: *const SiftColIn,
    dicts: *const *const SiftDictEnc,
    nrows: c_int,
    selected: *const bool,
    out: *mut SiftColIn,
    dependent: &mut bool,
    refs: *mut LookupRefs,
) -> bool {
    // SAFETY: zero live `Drop` locals; runs entity prefetch and lookup probes.
    unsafe {
        let c = (*b).cache;
        let fk = cols.add(meta.fk as usize);
        let list = cols.add(meta.group as usize);
        let flag = if meta.bypass >= 0 {
            cols.add(meta.bypass as usize)
        } else {
            ptr::null()
        };
        let base = *(*list).eoff;
        let n = *(*list).eoff.add(nrows as usize) - base;
        let n_out = usize::from((*b).h.n_out);
        let mut code_arr = [ptr::null_mut::<u32>(); 2];
        let mut null_arr = [ptr::null_mut::<bool>(); 2];
        for i in 0..n_out {
            let alloc_n = (n as usize).max(1);
            code_arr[i] = host_alloc_bytes(alloc_n * size_of::<u32>(), true).cast::<u32>();
            null_arr[i] = host_alloc_bytes(alloc_n, false).cast::<bool>();
            let mut col = MaybeUninit::<SiftColIn>::zeroed().assume_init();
            col.kind = SIFT_CELL_STR;
            col.group1 = (*b).h.list_group1 as u16;
            col.dcode = code_arr[i];
            col.isnull = null_arr[i];
            out.add(i).write(col);
        }
        sift_derived_cache_prefetch_entities(
            c,
            fk.cast(),
            flag.cast(),
            nrows,
            selected,
            (*b).granule,
        );
        for row in 0..(nrows as usize) {
            if !selected.is_null() && !*selected.add(row) {
                continue;
            }
            let tag = if !flag.is_null() && !(*flag).tag.is_null() {
                *(*flag).tag.add(row)
            } else {
                0
            };
            let bypass = !flag.is_null()
                && key_row_present(!(*flag).isnull.is_null() && *(*flag).isnull.add(row), tag);
            let fk_null = !(*fk).isnull.is_null() && *(*fk).isnull.add(row);
            let row_lo = *(*list).eoff.add(row);
            let row_hi = *(*list).eoff.add(row + 1);
            if !bypass && row_lo != row_hi {
                *dependent = true;
            }
            let mut attr: *const DerivedStrHdr = ptr::null();
            if !bypass
                && !fk_null
                && !sift_derived_cache_entity(c, *(*fk).i.add(row), (&raw mut attr).cast())
            {
                return false;
            }
            for e in (row_lo - base)..(row_hi - base) {
                let mut key = CDerivedLookupKey {
                    p: [ptr::null(); 3],
                    len: [0; 3],
                    _pad: 0,
                };
                if !attr.is_null() {
                    key.p[0] = attr.add(1).cast::<c_char>();
                    key.len[0] = (*attr).len;
                }
                for i in 0..2 {
                    if meta.raw[i] < 0 {
                        break;
                    }
                    let rl = meta.raw[i] as usize;
                    let rdict = if dicts.is_null() {
                        ptr::null()
                    } else {
                        *dicts.add(rl)
                    };
                    let _ = sift_lookup_elem_str(
                        cols.add(rl),
                        rdict,
                        e,
                        &mut key.p[i + 1],
                        &mut key.len[i + 1],
                    );
                }
                let mut scratch = MaybeUninit::<CDerivedLookupEntry>::zeroed();
                let mut entry: *mut CDerivedLookupEntry = ptr::null_mut();
                if !key.p[0].is_null()
                    && !key.p[1].is_null()
                    && (!meta.has_key1 || !key.p[2].is_null())
                {
                    entry = sift_derived_cache_probe(c, &key, scratch.as_mut_ptr());
                }
                if !entry.is_null() && (*entry).invalid {
                    return false;
                }
                if (*refs).complete
                    && !bypass
                    && !fk_null
                    && !key.p[1].is_null()
                    && (!meta.has_key1 || !key.p[2].is_null())
                {
                    remember_ref(b, g, refs, *(*fk).i.add(row), &key, entry);
                }
                if !bypass && !entry.is_null() && entry != scratch.as_mut_ptr() {
                    if (*entry).dict_gen != (*b).part_id {
                        for i in 0..n_out {
                            let o = (*entry).out[i];
                            if !o.is_null() {
                                let mut cval = 0u32;
                                if !dict_intern(b, i, o.add(1).cast(), (*o).len, &mut cval) {
                                    return false;
                                }
                                (*entry).dict_code[i] = cval;
                            }
                        }
                        (*entry).dict_gen = (*b).part_id;
                    }
                    for i in 0..n_out {
                        let o = (*entry).out[i];
                        null_arr[i].add(e as usize).write(o.is_null());
                        if !o.is_null() {
                            code_arr[i].add(e as usize).write((*entry).dict_code[i]);
                        }
                    }
                    continue;
                }
                for i in 0..n_out {
                    let (p, len) = if bypass {
                        (key.p[i + 1], key.len[i + 1])
                    } else if !entry.is_null() && !(*entry).out[i].is_null() {
                        let o = (*entry).out[i];
                        (o.add(1).cast::<c_char>(), (*o).len)
                    } else {
                        (ptr::null(), 0)
                    };
                    null_arr[i].add(e as usize).write(p.is_null());
                    if p.is_null() {
                        continue;
                    }
                    let mut cval = 0u32;
                    if !dict_intern(b, i, p, len, &mut cval) {
                        return false;
                    }
                    code_arr[i].add(e as usize).write(cval);
                }
            }
        }
    }
    true
}

pub(super) unsafe fn derive_granule_ok(
    meta: &CLookupCacheMeta,
    cols: *const SiftColIn,
    nrows: c_int,
    selected: *const bool,
) -> bool {
    let nr = usize::try_from(nrows).unwrap_or(0);
    // SAFETY: `cols` holds valid entries for resolved indices; `selected` covers `nr` when non-null.
    unsafe {
        let sel = if selected.is_null() {
            None
        } else {
            Some(opt_slice(selected, nr))
        };
        let eoff_ptr = (*cols.add(meta.group as usize)).eoff;
        let eoff = opt_slice(eoff_ptr, nr + 1);
        let nelems = eoff
            .get(nr)
            .copied()
            .unwrap_or(0)
            .saturating_sub(eoff.first().copied().unwrap_or(0)) as usize;
        let row_tag = |idx: c_int| -> Option<&[u8]> {
            if idx < 0 {
                return None;
            }
            let tp = (*cols.add(idx as usize)).tag;
            if tp.is_null() {
                None
            } else {
                Some(opt_slice(tp, nr))
            }
        };
        let elem_tag = |idx: c_int| -> Option<&[u8]> {
            if idx < 0 {
                return None;
            }
            let tp = (*cols.add(idx as usize)).tag;
            if tp.is_null() {
                None
            } else {
                Some(opt_slice(tp, nelems))
            }
        };
        let t_arr = [
            row_tag(meta.fk),
            row_tag(meta.group),
            row_tag(meta.bypass),
            elem_tag(meta.raw[0]),
            elem_tag(meta.raw[1]),
        ];
        derive_granule_tags_ok(nr, sel, eoff, t_arr)
    }
}
