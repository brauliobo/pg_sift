use crate::f2::cube::abi::sift_f2a_mpost_stat_add;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::lookup::orch::{
    sift_derived_list_dirty_view, sift_derived_list_view_cache, sift_host_lookup_cache_reset_scratch,
};
use crate::f2::preagg::lookup::read_api::{
    sift_derived_list_granule_dependent, sift_derived_list_matches_view, sift_derived_list_refs_match,
};
use crate::f2::preagg::pdl::lookup::sift_host_lookup_seg_corrupt;
use crate::f2::preagg::pdl::preagg::sift_derived_list_stamps_current;
use crate::preagg::derived::abi::SiftConnStamp;
use crate::preagg::lookup::deps::{SiftDerivedListPart, SiftLookupDirtyView};
#[cfg(feature = "testing")]
use crate::preagg::sift_preagg_refresh_stats;
use crate::shared::{CDerivedListBuildView, CDerivedListHdr};
use core::ffi::{CStr, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_part::rdep::{
    RdepDamage, RdepDir, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_slice};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ViewPackMeta {
    journals: [u32; 2],
    entity_index: u32,
    _pad0: u32,
    stamps: [SiftConnStamp; 2],
    header: CDerivedListHdr,
    probe_bytes: usize,
    where_bytes: usize,
}
/// Marks the granules that depend on a changed key. Returns the postings read and the granules marked.
fn mark_dependent_granules(
    rdep: &[u8],
    spec64: u64,
    entity_ids: &[i64],
    map_hashes: &[i64],
    ng: u32,
    bm: &mut [u8],
) -> Result<(u32, u32), RdepDamage> {
    let dir = RdepDir::open(rdep)?;
    let mut nset = 0;
    let mut mark = |g: u32| {
        let (byte, bit) = ((g >> 3) as usize, 1u8 << (g & 7));
        if g < ng && bm[byte] & bit == 0 {
            bm[byte] |= bit;
            nset += 1;
        }
    };
    let mut postings = dir.lookup_i64(SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, &mut mark)?;
    for &id in entity_ids {
        postings += dir.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, id, &mut mark)?;
    }
    for &hash in map_hashes {
        postings += dir.lookup(SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, hash as u64, &mut mark)?;
    }
    Ok((postings, nset))
}
/// Sets in `bits`, one for each of `ng` granules, those that a changed key touches, and returns how many it set.
/// None when the part or the changes cannot tell.
pub unsafe fn sift_lookup_rdep_dirty_granules(
    list: &SiftDerivedListPart,
    ng: u32,
    dirty: *const SiftLookupDirtyView,
    bits: &mut [u8],
) -> Option<u32> {
    unsafe {
        let changed = dirty.as_ref()?;
        let rdep = list.section()?.rdep()?;
        let ids_known = changed.entity_unchanged || changed.entity_exact && !changed.entity_unkeyed_add;
        if ng == 0 || !ids_known || !changed.lookup_unchanged && !changed.lookup_exact {
            return None;
        }
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.rdep_payload_evals += 1;
        }
        let marked = mark_dependent_granules(
            rdep,
            list.lookup_spec(),
            if changed.entity_unchanged {
                &[]
            } else {
                opt_slice(changed.entity_ids.keys, changed.entity_ids.n as usize)
            },
            if changed.lookup_unchanged {
                &[]
            } else {
                opt_slice(changed.map_hashes.keys, changed.map_hashes.n as usize)
            },
            ng,
            bits,
        );
        let (postings, nset) = match marked {
            Ok(counts) => counts,
            Err(damage) => sift_host_lookup_seg_corrupt(
                list.source,
                (*list.part).hdr().part_gen,
                c"The lookup dependencies section is damaged: %s.".as_ptr(),
                damage.0.as_ptr(),
            ),
        };
        sift_f2a_mpost_stat_add(u64::from(postings), u64::from(nset));
        Some(nset)
    }
}
/// The condition of a view with its end mark, or nothing.
unsafe fn view_condition(view: &CDerivedListBuildView) -> &[u8] {
    if view.where_str.is_null() {
        return &[];
    }
    // SAFETY: the condition of a view is a string.
    unsafe { CStr::from_ptr(view.where_str) }.to_bytes_with_nul()
}
/// The bytes that a worker gets of a view.
///
/// # Safety
/// `view` is null or a view.
pub(crate) unsafe fn sift_derived_list_view_pack_size(view: Option<&CDerivedListBuildView>) -> usize {
    // SAFETY: the caller upholds the same contract.
    unsafe {
        view.map_or(0, |view| {
            size_of::<ViewPackMeta>().saturating_add(view.probe_bytes).saturating_add(view_condition(view).len())
        })
    }
}
/// # Safety
/// `buf` has the bytes that [`sift_derived_list_view_pack_size`] says.
pub(crate) unsafe fn sift_derived_list_view_pack(view: &CDerivedListBuildView, buf: *mut u8) {
    // SAFETY: the caller upholds the same contract, and a view has as many bytes of the probe as it says.
    unsafe {
        let condition = view_condition(view);
        let meta = ViewPackMeta {
            journals: view.stamps.journal,
            entity_index: view.stamps.entity,
            _pad0: 0,
            stamps: view.stamps.stamp,
            header: view.header,
            probe_bytes: view.probe_bytes,
            where_bytes: condition.len(),
        };
        buf.cast::<ViewPackMeta>().write_unaligned(meta);
        let tail = buf.add(size_of::<ViewPackMeta>());
        write_slice(tail, opt_slice(view.probe.cast::<u8>(), if view.probe.is_null() { 0 } else { view.probe_bytes }));
        write_slice(tail.add(view.probe_bytes), condition);
    }
}
/// The part knows which granules the changes touch, and granule `g` is not one.
fn is_unmarked(changed: Option<&[u8]>, g: u32) -> bool {
    changed.is_some_and(|bits| bits[(g >> 3) as usize] & (1u8 << (g & 7)) == 0)
}
/// `bits`, when the changed granules of the list are known.
unsafe fn find_changed<'a>(
    list: &SiftDerivedListPart,
    cache: Option<&sift_abi::HostLookupCache>,
    ng: u32,
    bits: &'a mut [u8],
) -> Option<&'a [u8]> {
    unsafe {
        let dirty =
            sift_derived_list_dirty_view(cache.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), &raw const list.hdr);
        sift_lookup_rdep_dirty_granules(list, ng, dirty, bits).is_some().then_some(bits)
    }
}
fn count_exact_match() {
    #[cfg(feature = "testing")]
    unsafe {
        sift_preagg_refresh_stats.lookup_exact_matches += 1;
    }
}
pub unsafe extern "C" fn sift_lookup_granule_current_rdep(
    src: *const SiftDerivedListPart,
    g: u32,
    cache: *mut sift_abi::HostLookupCache,
) -> bool {
    unsafe {
        let list = &*src;
        let is_current = || {
            if !sift_derived_list_granule_dependent(list, g) {
                return true;
            }
            let changed = list.changed_granules(|| {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(list.cx.cast());
                let ng = (*list.part).hdr().ngranules;
                let bytes = ng.div_ceil(8) as usize;
                find_changed(
                    list,
                    cache.as_ref(),
                    ng,
                    opt_slice_mut(callback_result(alloc_typed::<u8>(bytes, true)), bytes),
                )
            });
            is_unmarked(changed, g) || sift_derived_list_refs_match(list, g, cache, None)
        };
        let current = is_current();
        if current {
            count_exact_match();
        }
        current
    }
}
unsafe fn rdep_slot_current(
    list: &SiftDerivedListPart,
    g: u32,
    cache: Option<&sift_abi::HostLookupCache>,
    require_same_route: bool,
    changed: Option<&[u8]>,
) -> bool {
    unsafe {
        if is_unmarked(changed, g) {
            count_exact_match();
            return true;
        }
        let mut route_changed = false;
        let current = !sift_derived_list_granule_dependent(list, g)
            || sift_derived_list_refs_match(
                list,
                g,
                cache.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                require_same_route.then_some(&mut route_changed),
            );
        let current = current && !route_changed;
        if current {
            count_exact_match();
        }
        sift_host_lookup_cache_reset_scratch(cache.map_or(::core::ptr::null_mut(), |r| r.as_ptr()));
        current
    }
}
pub(crate) unsafe fn sift_derived_list_refs_current(
    list: &SiftDerivedListPart,
    first_slot: u32,
    nslots: u32,
    cache: &sift_abi::HostLookupCache,
    require_same_route: bool,
) -> bool {
    unsafe {
        let ng = (*list.part).hdr().ngranules;
        if u64::from(first_slot) + u64::from(nslots) > u64::from(ng) {
            return false;
        }
        let mut bits = vec![0; ng.div_ceil(8) as usize];
        let changed = find_changed(list, Some(cache), ng, &mut bits);
        (first_slot..first_slot + nslots).all(|g| rdep_slot_current(list, g, Some(cache), require_same_route, changed))
    }
}
pub(crate) unsafe fn sift_derived_list_stale_slots(
    source: *const c_void,
    ncols: core::ffi::c_int,
    view: Option<&mut crate::shared::CDerivedListBuildView>,
    list: &SiftDerivedListPart,
    verdict: *mut c_void,
) -> *mut u8 {
    unsafe {
        let Some(view) = view else {
            return ptr::null_mut();
        };
        if (*view).snapshot.is_null() || !sift_derived_list_matches_view(list, view) {
            return ptr::null_mut();
        }
        let ng = (*list.part).hdr().ngranules;
        let stale = callback_result(alloc_typed::<u8>((ng as usize) / 8 + 1, true));
        if sift_derived_list_stamps_current(verdict.cast(), list, (*view).snapshot) {
            return stale;
        }
        let cache = sift_derived_list_view_cache(source, ncols, view);
        if cache.is_null() {
            crate::c::sift_host_free(stale);
            return ptr::null_mut();
        }
        let mut bits = vec![0; ng.div_ceil(8) as usize];
        let changed = find_changed(list, cache.as_ref(), ng, &mut bits);
        for g in 0..ng {
            if !rdep_slot_current(list, g, cache.as_ref(), true, changed) {
                *stale.add((g >> 3) as usize) |= 1u8 << (g & 7);
            }
        }
        stale
    }
}
pub(crate) unsafe fn sift_derived_list_view_unpack(
    buf: *const u8,
    len: usize,
    snapshot: &sift_abi::HostSnap,
    cx: &sift_abi::HostMemCtx,
) -> *mut CDerivedListBuildView {
    if len == 0 {
        return ptr::null_mut();
    }
    unsafe {
        let meta = buf.cast::<ViewPackMeta>().read_unaligned();
        let tail = buf.cast::<u8>().add(size_of::<ViewPackMeta>());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        let view = host_alloc_array::<CDerivedListBuildView>(1, true);
        (*view).snapshot = snapshot.as_ptr().cast();
        ((*view).stamps.journal, (*view).stamps.entity) = (meta.journals, meta.entity_index);
        ((*view).stamps.stamp, (*view).header) = (meta.stamps, meta.header);
        if meta.probe_bytes > 0 {
            (*view).probe = tail.cast();
        }
        (*view).probe_bytes = meta.probe_bytes;
        if meta.where_bytes > 0 {
            let src_w = tail.add(meta.probe_bytes);
            let wbuf = callback_result(alloc_typed::<u8>(meta.where_bytes, false));
            sift_pg_base::guard::copy_opt(src_w, wbuf, meta.where_bytes);
            (*view).where_str = wbuf.cast();
        }
        (*view).cx = cx.as_ptr().cast();
        drop(_mcxt);
        view
    }
}
