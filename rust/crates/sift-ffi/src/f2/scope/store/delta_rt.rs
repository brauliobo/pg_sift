//! Pure-Rust MVCC delta-copy, tid-hash, delta-serve/range, and added-row helpers
//! (replaces 100% of `src/host_pg/f2_scope_pg_delta.c`).

pub(crate) use super::pg_host::{
    sift_pg_cache_create_cx, sift_pg_call_added_cube, sift_pg_f2_key_set_bounds,
    sift_pg_f2_key_set_in, sift_pg_f2_rel_key_info, sift_pg_mcxt_of,
    sift_pg_over_cached_slab_cells, sift_pg_over_live_cube_lookup, sift_pg_over_live_cube_store,
    sift_pg_over_pairs_get, sift_pg_over_slot_part, sift_pg_probe_env,
    sift_pg_probe_register_syscache, sift_pg_rowbuf_copy_cells, sift_pg_tid_hash_find_batch,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeNeedMaskC};
use crate::f2::cube::cube::{sift_scube_bytes, sift_scube_copy};

use super::caches::{CGonePartsKey, CSiftScopeSpan};
use super::over_core::CSiftMeasMask;
use super::pg_leaf::{sift_pg_mcxt_switch, sift_pg_part_section, sift_pg_rel_locator_hash};
use super::structs::{CScopeDvDeltaEntry, CScopeParts, CScopeSlabCacheEntry, CScopeSlot};

#[allow(unused_imports)]
use crate::abi::consts::SEC_TID_HASH;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_F2S_SRC_CACHED_SLAB;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_F2S_SRC_PART;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_SMETA_EM_DAY_MASKS;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_SMETA_ENTITY_MONTH;

pub(crate) use sift_cache_room as sift_pg_cache_room;

#[allow(unused_imports)]
pub(crate) use crate::pg::externs::sift_host_pg_mcxt_reset;

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_cache_room(sz: usize) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::cache_prog::sift_cache_room(sz) }
}

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
pub(crate) fn span_month_c(month: i32) -> CSiftScopeSpan {
    if month == i32::MIN {
        return CSiftScopeSpan {
            lo: 0,
            hi: 0,
            all: true,
            hi_open: false,
            pad: [0; 6],
        };
    }
    let lo = sift_f2_cube::shape::scope_month_first(month);
    let hi = sift_f2_cube::shape::scope_month_end(month);
    CSiftScopeSpan {
        lo,
        hi,
        all: false,
        hi_open: false,
        pad: [0; 6],
    }
}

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

fn compute_delta_layout(
    v: &CScopeDvDeltaEntry,
    slab: Option<&CScopeSlabCacheEntry>,
) -> DeltaLayout {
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
    let meas_cnt = (l.meas_mask.w[0].count_ones() + l.meas_mask.w[1].count_ones()) as usize;
    let mut per_row = 8 * (1 + l.dim_mask.count_ones() as usize)
        + 9 * (usize::from(l.time_array) + l.ring_mask.count_ones() as usize + meas_cnt);
    if is_slab {
        per_row += 8 + 4 * (1 + usize::from(l.granule_array));
    }
    (l.nselected as usize) * 8 + (l.nrows as usize) * per_row
}

unsafe fn lane_copy<T>(p: &mut *mut u8, bytes: usize, src: *const T) -> *mut T {
    let dst = *p;
    // SAFETY: advances bump pointer within pre-sized allocation.
    *p = unsafe { dst.add(bytes) };
    if bytes > 0 {
        if !src.is_null() {
            // SAFETY: copies `bytes` from `src` to `dst`.
            unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), dst, bytes) };
        } else {
            // SAFETY: zeroes `bytes` at `dst`.
            unsafe { ptr::write_bytes(dst, 0, bytes) };
        }
    }
    dst.cast::<T>()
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

pub(crate) unsafe fn sift_f2b_hook_dv_entry_nselected(val: *const c_void) -> u32 {
    unsafe { (*val.cast::<CScopeDvDeltaEntry>()).nselected }
}

unsafe fn alloc_cache_blob(
    name: *const c_char,
    sz: usize,
    cx_out: *mut *mut HostMemCtx,
    copy_out: *mut *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<Option<(*mut HostMemCtx, *mut c_void)>, SiftStatus> {
    unsafe {
        *ok_out = false;
        *cx_out = ptr::null_mut();
        *copy_out = ptr::null_mut();
    }
    if !unsafe { sift_pg_cache_room(sz) } {
        return Ok(None);
    }
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let st = unsafe { sift_pg_cache_create_cx(name, &mut cx, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let raw = unsafe { crate::f2::scope::store::common::host_alloc_in(cx, sz, true, err) };
    if raw.is_null() {
        return Err(SiftStatus::ErrOom);
    }
    Ok(Some((cx, raw)))
}

pub(crate) unsafe fn sift_f2b_hook_dv_delta_copy_in(
    val_ptr: *const c_void,
    cx_out: *mut *mut HostMemCtx,
    copy_out: *mut *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let val = unsafe { &*val_ptr.cast::<CScopeDvDeltaEntry>() };
    let layout = compute_delta_layout(val, None);
    let hdr_sz = maxalign(size_of::<CScopeDvDeltaEntry>());
    let sz = hdr_sz + delta_payload_bytes(&layout, false);
    let (cx, raw) = match unsafe {
        alloc_cache_blob(
            c"sift cache scope dv delta".as_ptr(),
            sz,
            cx_out,
            copy_out,
            ok_out,
            err,
        )
    } {
        Ok(Some(v)) => v,
        Ok(None) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    let v = unsafe { &mut *raw.cast::<CScopeDvDeltaEntry>() };
    unsafe { copy_delta_payload(&layout, v, None, raw.cast::<u8>().add(hdr_sz), val, None) };
    unsafe {
        *cx_out = cx;
        *copy_out = raw;
        *ok_out = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_slab_entry_copy_in(
    val_ptr: *const c_void,
    cx_out: *mut *mut HostMemCtx,
    copy_out: *mut *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let val = unsafe { &*val_ptr.cast::<CScopeSlabCacheEntry>() };
    let layout = compute_delta_layout(&val.columns, Some(val));
    let hdr_sz = maxalign(size_of::<CScopeSlabCacheEntry>());
    let sz = hdr_sz + delta_payload_bytes(&layout, true);
    // SAFETY: allocates cached slab delta blob in a dedicated child memory context.
    let res = unsafe {
        alloc_cache_blob(
            c"sift cache scope slab delta".as_ptr(),
            sz,
            cx_out,
            copy_out,
            ok_out,
            err,
        )
    };
    let Ok(Some((cx, raw))) = res else {
        return res.err().unwrap_or(SiftStatus::Ok);
    };
    let v = unsafe { &mut *raw.cast::<CScopeSlabCacheEntry>() };
    v.nrings = val.nrings;
    v.is_href = val.is_href;
    v.exact = val.exact;
    v.time_min = val.time_min;
    v.time_max = val.time_max;
    let cols_ptr = &raw mut v.columns;
    unsafe {
        copy_delta_payload(
            &layout,
            &mut *cols_ptr,
            Some(v),
            raw.cast::<u8>().add(hdr_sz),
            &val.columns,
            Some(val),
        )
    };
    unsafe {
        *cx_out = cx;
        *copy_out = raw;
        *ok_out = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_live_cube_copy_in(
    cube: *const c_void,
    cx_out: *mut *mut HostMemCtx,
    copy_out: *mut *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        *cx_out = ptr::null_mut();
        *copy_out = ptr::null_mut();
    }
    let sz = if cube.is_null() {
        size_of::<SiftScopeCubeAccC>()
    } else {
        unsafe { sift_scube_bytes(cube.cast::<SiftScopeCubeAccC>()) }
    };
    if !unsafe { sift_pg_cache_room(sz) } {
        return SiftStatus::Ok;
    }
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let st =
        unsafe { sift_pg_cache_create_cx(c"sift cache scope live cube".as_ptr(), &mut cx, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut c_ptr: *mut c_void = ptr::null_mut();
    if !cube.is_null() {
        c_ptr = match unsafe { copy_cube_in_cx(cx, cube, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
    }
    unsafe {
        *cx_out = cx;
        *copy_out = c_ptr;
        *ok_out = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_scube_copy(
    dst: *mut c_void,
    src: *const c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_scube_copy(dst.cast(), src.cast()) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_scube_bytes(cube: *const c_void) -> usize {
    unsafe { sift_scube_bytes(cube.cast()) }
}

unsafe fn copy_cube_in_cx(
    cx: *mut HostMemCtx,
    cube: *const c_void,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: switches to `cx`, allocates `SiftScopeCubeAccC`, copies `cube`, and restores context.
    let old = unsafe { sift_pg_mcxt_switch(cx.cast()) };
    let copy = unsafe {
        crate::f2::scope::store::common::host_alloc_in(
            cx,
            size_of::<SiftScopeCubeAccC>(),
            false,
            err,
        )
    };
    if !copy.is_null() {
        unsafe { sift_scube_copy(copy.cast(), cube.cast()) };
    }
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if copy.is_null() {
        Err(SiftStatus::ErrOom)
    } else {
        Ok(copy)
    }
}

pub(crate) unsafe fn sift_f2b_hook_scube_copy_in_cx(
    cube: *const c_void,
    cx_out: *mut *mut HostMemCtx,
    copy_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let st = unsafe { sift_pg_cache_create_cx(c"sift cache scope cube".as_ptr(), &mut cx, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let copy = match unsafe { copy_cube_in_cx(cx, cube, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    unsafe {
        *cx_out = cx;
        *copy_out = copy;
    }
    SiftStatus::Ok
}

/* ---- 2. tid_memo & gone_parts_key ---- */

pub(crate) unsafe fn sift_f2b_hook_tid_slot_info(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    loc_out: *mut CRelFileLocator,
    part_gen_out: *mut u64,
    ng_out: *mut u32,
) {
    let (p, s) = unsafe { (&*p_ptr.cast::<CScopeParts>(), &*s_ptr.cast::<CScopeSlot>()) };
    let mut hash = 0u32;
    unsafe {
        sift_pg_rel_locator_hash(p.rel, loc_out, &mut hash);
        *part_gen_out = s.part_gen;
        *ng_out = s.ng;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_tid_resolve(
    p_ptr: *mut c_void,
    s_ptr: *mut c_void,
    miss: *const u64,
    nmiss: u32,
    hits_tid_out: *mut *mut u64,
    hits_gran_out: *mut *mut u32,
    nhits_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        *hits_tid_out = ptr::null_mut();
        *hits_gran_out = ptr::null_mut();
        *nhits_out = 0;
    }
    let mut part: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_over_slot_part(p_ptr, s_ptr, &mut part, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let (p, s) = unsafe { (&*p_ptr.cast::<CScopeParts>(), &*s_ptr.cast::<CScopeSlot>()) };
    if unsafe { sift_pg_part_section(part, SEC_TID_HASH).is_null() }
        || u64::from(nmiss) * 2 >= u64::from(s.ng)
    {
        return SiftStatus::Ok;
    }
    let st = unsafe {
        sift_pg_tid_hash_find_batch(
            p.rel,
            part,
            s.d.nrows,
            miss,
            nmiss,
            hits_tid_out,
            hits_gran_out,
            nhits_out,
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = true };
    }
    st
}

pub(crate) unsafe fn sift_f2b_hook_gone_parts_key(p_ptr: *const c_void, out: *mut CGonePartsKey) {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc };
    let mut loc = CRelFileLocator::default();
    let mut hash = 0u32;
    unsafe {
        sift_pg_rel_locator_hash(p.rel, &mut loc, &mut hash);
        ptr::write_bytes(out, 0, 1);
        let o = &mut *out;
        o.locator = loc;
        o.summary = sc.summary;
        o.version = p.mr_version;
        o.gen_id = p.pair_gen;
        o.ord = sc.ord;
        o.leaf = p.excl_leaf;
        o.path_meas = [p.path_meas.w[0], p.path_meas.w[1]];
        ptr::copy_nonoverlapping(
            (&raw const p.need).cast::<u8>(),
            (&raw mut o.need).cast::<u8>(),
            size_of::<SiftScopeNeedMaskC>(),
        );
        o.snap = p.snap;
    }
}

pub(crate) use super::added_rt::*;
