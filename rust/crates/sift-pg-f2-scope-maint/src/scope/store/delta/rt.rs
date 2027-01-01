use crate::abi::consts::SEC_TID_HASH;
pub(crate) use crate::f2::consts::{
    SIFT_F2S_SRC_CACHED_SLAB, SIFT_F2S_SRC_PART, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH,
};
use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeNeedMaskC};
use crate::f2::cube::cube::{sift_scube_bytes, sift_scube_copy};
use crate::host::maxalign;
pub use crate::host::sift_cache_room;
use crate::scope::store::caches::CGonePartsKey;
use crate::scope::store::over::core::CSiftMeasMask;
pub(crate) use crate::scope::store::pg::{
    sift_pg_cache_create_cx, sift_pg_f2_key_set_bounds, sift_pg_f2_key_set_in, sift_pg_mcxt_of,
    sift_pg_over_cached_slab_cells, sift_pg_over_live_cube_lookup, sift_pg_over_live_cube_store,
    sift_pg_over_pairs_get, sift_pg_over_slot_part, sift_pg_probe_env, sift_pg_probe_register_syscache,
    sift_pg_rowbuf_copy_cells, sift_pg_tid_hash_find_batch,
};
use crate::scope::store::pg_leaf::sift_pg_part_section;
use crate::scope::store::structs::{CScopeDvDeltaEntry, CScopeParts, CScopeSlabCacheEntry, CScopeSlot};
use core::ffi::{CStr, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, SiftStatus};
pub(crate) use sift_cache_room as sift_pg_cache_room;
/* ---- 1. MVCC hot-cache delta layout & copy-in (replaces hot_cache_layout.h C copy) ---- */
struct DeltaLayout {
    nrows: u32,
    nselected: u32,
    nmeas: u16,
    ndims: u16,
    has_time: bool,
    time_array: bool,
    granule_array: bool,
    ring_mask: u8,
    dim_mask: u32,
    meas_mask: CSiftMeasMask,
}
fn compute_delta_layout(v: &CScopeDvDeltaEntry, slab: Option<&CScopeSlabCacheEntry>) -> DeltaLayout {
    let mut l = DeltaLayout {
        nrows: v.nrows,
        nselected: v.nselected,
        nmeas: v.nmeas,
        ndims: v.ndims,
        has_time: v.has_time,
        time_array: v.has_time && !v.time.is_null(),
        granule_array: false,
        ring_mask: 0,
        dim_mask: 0,
        meas_mask: CSiftMeasMask::ZERO,
    };
    for d in 0..usize::from(v.ndims) {
        if !v.dim[d].is_null() {
            l.dim_mask |= 1u32 << d;
        }
    }
    for m in 0..usize::from(v.nmeas) {
        if !v.meas[m].is_null() {
            l.meas_mask.set(m as u32);
        }
    }
    if let Some(sb) = slab {
        l.granule_array = !sb.granule.is_null();
        for q in 0..3 {
            if q + 1 < usize::from(sb.nrings) && !sb.ring[q].is_null() {
                l.ring_mask |= 1u8 << q;
            }
        }
    }
    l
}
fn delta_payload_bytes(l: &DeltaLayout, is_slab: bool) -> usize {
    let meas_cnt = l.meas_mask.popcount() as usize;
    let mut per_row = 8 * (1 + l.dim_mask.count_ones() as usize)
        + 9 * (usize::from(l.time_array) + l.ring_mask.count_ones() as usize + meas_cnt);
    if is_slab {
        per_row += 8 + 4 * (1 + usize::from(l.granule_array));
    }
    (l.nselected as usize) * 8 + (l.nrows as usize) * per_row
}
unsafe fn lane_copy<T>(p: &mut *mut u8, bytes: usize, src: *const T) -> *mut T {
    unsafe {
        let dst = *p;
        *p = dst.add(bytes);
        if bytes > 0 {
            if !src.is_null() {
                sift_pg_base::guard::copy_opt(src.cast::<u8>(), dst, bytes);
            } else {
                sift_pg_base::guard::opt_slice_mut(dst, bytes).fill(0);
            }
        }
        dst.cast::<T>()
    }
}
unsafe fn copy_delta_payload(
    l: &DeltaLayout,
    e: &mut CScopeDvDeltaEntry,
    mut slab: Option<&mut CScopeSlabCacheEntry>,
    mut p: *mut u8,
    src: &CScopeDvDeltaEntry,
    slab_src: Option<&CScopeSlabCacheEntry>,
) {
    let n = l.nrows as usize;
    let n8 = n * 8;
    e.nrows = l.nrows;
    e.nmeas = l.nmeas;
    e.ndims = l.ndims;
    e.has_time = l.has_time;
    e.nselected = l.nselected;
    if l.nselected > 0 {
        e.selected = unsafe { lane_copy(&mut p, (l.nselected as usize) * 8, src.selected) };
    }
    if n == 0 {
        return;
    }
    e.member = unsafe { lane_copy(&mut p, n8, src.member) };
    if let (Some(sb), Some(sbs)) = (slab.as_deref_mut(), slab_src) {
        sb.tid = unsafe { lane_copy(&mut p, n8, sbs.tid) };
    }
    if l.time_array {
        e.time = unsafe { lane_copy(&mut p, n8, src.time) };
    }
    if let (Some(sb), Some(sbs)) = (slab.as_deref_mut(), slab_src) {
        for q in 0..3 {
            if q + 1 < usize::from(sb.nrings) && (l.ring_mask & (1u8 << q)) != 0 {
                sb.ring[q] = unsafe { lane_copy(&mut p, n8, sbs.ring[q]) };
            }
        }
    }
    for d in 0..usize::from(l.ndims) {
        if (l.dim_mask & (1u32 << d)) != 0 {
            e.dim[d] = unsafe { lane_copy(&mut p, n8, src.dim[d]) };
        }
    }
    for m in 0..usize::from(l.nmeas) {
        if l.meas_mask.test(m as u32) {
            e.meas[m] = unsafe { lane_copy(&mut p, n8, src.meas[m]) };
        }
    }
    if let (Some(sb), Some(sbs)) = (slab.as_deref_mut(), slab_src) {
        sb.raw_row = unsafe { lane_copy(&mut p, n * 4, sbs.raw_row) };
        if l.granule_array {
            sb.granule = unsafe { lane_copy(&mut p, n * 4, sbs.granule) };
        }
    }
    if l.time_array {
        e.time_null = unsafe { lane_copy(&mut p, n, src.time_null) };
    }
    if let (Some(sb), Some(sbs)) = (slab.as_deref_mut(), slab_src) {
        for q in 0..3 {
            if q + 1 < usize::from(sb.nrings) && (l.ring_mask & (1u8 << q)) != 0 {
                sb.ring_null[q] = unsafe { lane_copy(&mut p, n, sbs.ring_null[q]) };
            }
        }
    }
    for m in 0..usize::from(l.nmeas) {
        if l.meas_mask.test(m as u32) {
            e.meas_null[m] = unsafe { lane_copy(&mut p, n, src.meas_null[m]) };
        }
    }
}
pub(crate) fn sift_f2b_hook_dv_entry_nselected(val: &CScopeDvDeltaEntry) -> u32 {
    val.nselected
}
/// A value copied into a memory context of its own, for a cache to adopt.
pub(crate) struct CacheCopy {
    cx: NonNull<HostMemCtx>,
    value: Option<NonNull<c_void>>,
}
impl CacheCopy {
    pub(crate) fn context(&self) -> &HostMemCtx {
        // SAFETY: the context lives until the cache drops it or `discard` deletes it.
        unsafe { self.cx.as_ref() }
    }
    /// Null for a value that is known to be empty.
    pub(crate) fn value(&self) -> *mut c_void {
        self.value.map_or(ptr::null_mut(), NonNull::as_ptr)
    }
    pub(crate) fn discard(self) {
        // SAFETY: nothing adopted the context.
        unsafe { (sift_pg_f2_storage::host::bindings().crt.sift_cache_delete_context)(self.cx.as_ptr()) };
    }
}
fn cache_context(name: &CStr, sz: usize) -> Result<Option<NonNull<HostMemCtx>>, sift_host::SiftError> {
    if !unsafe { sift_pg_cache_room(sz) } {
        return Ok(None);
    }
    let mut cx = ptr::null_mut();
    unsafe { sift_pg_cache_create_cx(name.as_ptr(), &mut cx) }?;
    Ok(NonNull::new(cx))
}
fn alloc_cache_blob(name: &CStr, sz: usize) -> Result<Option<CacheCopy>, sift_host::SiftError> {
    let Some(cx) = cache_context(name, sz)? else { return Ok(None) };
    let mut raw = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        raw = crate::f2::scope::store::common::host_alloc_in(cx.as_ptr(), sz, true, err);
        if raw.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
    })?;
    Ok(Some(CacheCopy { cx, value: NonNull::new(raw.cast()) }))
}
pub(crate) fn sift_f2b_hook_dv_delta_copy_in(
    val: &CScopeDvDeltaEntry,
) -> Result<Option<CacheCopy>, sift_host::SiftError> {
    let layout = compute_delta_layout(val, None);
    let hdr_sz = maxalign(size_of::<CScopeDvDeltaEntry>());
    let sz = hdr_sz + delta_payload_bytes(&layout, false);
    let Some(copy) = alloc_cache_blob(c"sift cache scope dv delta", sz)? else { return Ok(None) };
    let raw = copy.value().cast::<u8>();
    // SAFETY: the blob holds the header and the payload of the layout.
    unsafe {
        let v = &mut *raw.cast::<CScopeDvDeltaEntry>();
        copy_delta_payload(&layout, v, None, raw.add(hdr_sz), val, None);
    }
    Ok(Some(copy))
}
pub(crate) fn sift_f2b_hook_slab_entry_copy_in(
    val: &CScopeSlabCacheEntry,
) -> Result<Option<CacheCopy>, sift_host::SiftError> {
    let layout = compute_delta_layout(&val.columns, Some(val));
    let hdr_sz = maxalign(size_of::<CScopeSlabCacheEntry>());
    let sz = hdr_sz + delta_payload_bytes(&layout, true);
    let Some(copy) = alloc_cache_blob(c"sift cache scope slab delta", sz)? else { return Ok(None) };
    let raw = copy.value().cast::<u8>();
    // SAFETY: the blob holds the header and the payload of the layout.
    unsafe {
        let v = &mut *raw.cast::<CScopeSlabCacheEntry>();
        v.nrings = val.nrings;
        v.is_href = val.is_href;
        v.exact = val.exact;
        v.time_min = val.time_min;
        v.time_max = val.time_max;
        let cols_ptr = &raw mut v.columns;
        copy_delta_payload(&layout, &mut *cols_ptr, Some(v), raw.add(hdr_sz), &val.columns, Some(val));
    }
    Ok(Some(copy))
}
/// An absent cube is cached as an empty one.
pub(crate) fn sift_f2b_hook_live_cube_copy_in(
    cube: Option<&SiftScopeCubeAccC>,
) -> Result<Option<CacheCopy>, sift_host::SiftError> {
    let sz = cube.map_or(size_of::<SiftScopeCubeAccC>(), |cube| unsafe { sift_scube_bytes(cube) });
    let Some(cx) = cache_context(c"sift cache scope live cube", sz)? else { return Ok(None) };
    let value = match cube {
        Some(cube) => NonNull::new(copy_cube_in_cx(unsafe { sift_pg_base::pg::context(cx.as_ptr()) }, cube)?),
        None => None,
    };
    Ok(Some(CacheCopy { cx, value }))
}
fn copy_cube_in_cx(cx: &HostMemCtx, cube: &SiftScopeCubeAccC) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        let copy = sift_pg_base::pg::palloc_checked(size_of::<SiftScopeCubeAccC>())?;
        copy.cast::<SiftScopeCubeAccC>().write(sift_scube_copy(cube)?);
        Ok(copy.cast())
    }
}
pub(crate) fn sift_f2b_hook_scube_copy_in_cx(cube: &SiftScopeCubeAccC) -> Result<CacheCopy, sift_host::SiftError> {
    let mut cx = ptr::null_mut();
    unsafe { sift_pg_cache_create_cx(c"sift cache scope cube".as_ptr(), &mut cx) }?;
    let Some(cx) = NonNull::new(cx) else {
        return Err(sift_host::SiftError::invariant("sift_pg_cache_create_cx returned null"));
    };
    let copy = match copy_cube_in_cx(unsafe { sift_pg_base::pg::context(cx.as_ptr()) }, cube) {
        Ok(copy) => copy,
        Err(e) => {
            unsafe { (sift_pg_f2_storage::host::bindings().crt.sift_cache_delete_context)(cx.as_ptr()) };
            return Err(e);
        }
    };
    Ok(CacheCopy { cx, value: NonNull::new(copy) })
}
/* ---- 2. tid_memo & gone_parts_key ---- */
pub(crate) unsafe fn sift_f2b_hook_tid_slot_info(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    loc_out: &mut CRelFileLocator,
    part_gen_out: &mut u64,
    ng_out: &mut u32,
) {
    let p = p_ptr;
    unsafe {
        crate::scope::store::types::sift_pg_rel_locator_copy(p.rel, loc_out);
        *part_gen_out = s.part_gen;
        *ng_out = s.ng;
    }
}
pub(crate) unsafe fn sift_f2b_hook_tid_resolve(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    miss: &[u64],
    hits_tid_out: &mut *mut u64,
    hits_gran_out: &mut *mut u32,
    nhits_out: &mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let nmiss = miss.len() as u32;
    unsafe {
        *ok_out = false;
        *hits_tid_out = ptr::null_mut();
        *hits_gran_out = ptr::null_mut();
        *nhits_out = 0;
        let mut part = ptr::null_mut();
        sift_pg_over_slot_part(p, s, &mut part)?;
        if sift_pg_part_section(&*part, SEC_TID_HASH).is_null() || u64::from(nmiss) * 2 >= u64::from(s.ng) {
            return Ok(());
        }
        let st = sift_pg_tid_hash_find_batch(
            sift_pg_base::pg::held(p.rel),
            part,
            s.d.nrows,
            miss.as_ptr(),
            nmiss,
            hits_tid_out,
            hits_gran_out,
            nhits_out,
        );
        if st.is_ok() {
            *ok_out = true;
        }
        st
    }
}
pub(crate) unsafe fn sift_f2b_hook_gone_parts_key(p_ptr: &CScopeParts, out: &mut CGonePartsKey) {
    let p = p_ptr;
    let sc = p.cfg();
    unsafe {
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        let o = &mut *out;
        o.locator = p.locator;
        o.summary = sc.summary;
        o.version = p.mr.version;
        o.gen_id = p.pair_gen;
        o.ord = sc.ord;
        o.leaf = p.excl_leaf;
        o.path_meas = p.path_meas.w;
        sift_pg_base::guard::copy_opt(
            (&raw const p.need).cast::<u8>(),
            (&raw mut o.need).cast::<u8>(),
            size_of::<SiftScopeNeedMaskC>(),
        );
        o.snap = p.snap;
    }
}
pub(crate) use crate::scope::store::added_rt::*;
