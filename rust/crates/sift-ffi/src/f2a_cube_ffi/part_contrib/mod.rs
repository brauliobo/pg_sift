//! Live Rust replacement for `src/col/f2/cube/part_contrib.c`.
//!
//! Partition ownership lookups, per-(key, partition) contribution writer
//! (`SiftPartContribWriter`), cursor streaming, merge-sources, and
//! partition-local drop planning.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    KeyAccC, SIFT_PART_CONTRIB_MAGIC, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_META_VER_V3,
    SIFT_SCOPE_SPILL_BLK, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NATIVE_V3,
    SIFT_SMETA_PART_ALIGNED, ScopeKeyPartEntryC, ScopeKeyPartRouteHdrC, ScopeRootV3C, SiftKeyExclC,
    SiftKeyPlanC, SiftPartContribWriterC, SiftPcontribCursorC, SiftScopeCubeAccC,
    SiftScopeDayTableC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopeMonthTableC, SiftScopePartContribEntryC, SiftScopePartContribHdrC,
    SiftScopePartMapEntryC, SiftScopePoolBudgetC, SiftScopeSectionC, SiftScopeShapeC,
    sift_f2a_allocset_exact_create, sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_mcxt_delete,
    sift_f2a_mcxt_reset, sift_f2a_mcxt_switch, sift_f2a_merge_job_pcontrib_info,
    sift_f2a_pcw_pools_abort, sift_f2a_pcw_pools_close, sift_f2a_pcw_pools_create,
    sift_f2a_pcw_pools_fields, sift_f2a_phase_visit_pcontrib,
    sift_f2a_refresh_job_dirty_parts_info, sift_f2a_sbld_ensure_excl, sift_f2a_sbld_pcontrib_info,
    sift_f2a_sbld_pcontrib_set_ready, sift_f2a_scope_node_at, sift_f2a_scope_part_at,
    sift_f2a_scope_root_at, sift_f2a_scpool_append, sift_f2a_scpool_append_section,
    sift_f2a_scpool_attach_budget, sift_f2a_scpool_close, sift_f2a_scpool_init,
    sift_f2a_scpool_len, sift_f2a_scpool_seal, sift_f2a_scpool_section, sift_f2a_scsort_close,
    sift_f2a_scsort_finish, sift_f2a_scsort_put, sift_f2a_spec_join_info, sift_f2a_temp_file_limit,
};
use crate::f2a_cube_ffi::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2a_cube_ffi::cube::{
    scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge, sift_scube_free,
    sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2a_cube_ffi::dayblock::{sift_rs_f2a_sday_merge, sift_sday_free, sift_sday_sort};
use crate::f2a_cube_ffi::native_v3::{
    sift_rs_f2a_v3_granule_part_id, sift_rs_f2a_v3_part_owner_at, sift_rs_f2a_v3_route_read_hdr,
};
use crate::f2a_cube_ffi::native_v3_read::sift_rs_f2a_v3_contrib_entry_at;
use crate::f2a_cube_ffi::object::sift_rs_f2a_scope_node_refs;
use crate::f2a_cube_ffi::part_contrib_codec::{
    sift_pcontrib_free_excl, sift_rs_f2a_pcontrib_encode, sift_rs_f2a_pcontrib_encode_l2,
    sift_rs_f2a_pcontrib_encode_state, sift_rs_f2a_pcontrib_fold_blob,
    sift_rs_f2a_pcontrib_key_range, sift_rs_f2a_pcontrib_load_cold, sift_rs_f2a_pcontrib_read_hdr,
    sift_rs_f2a_pcontrib_single_part_id,
};
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod flush;
pub(crate) mod fold;

pub use flush::{
    sift_rs_f2a_pcw_copy_key_filtered, sift_rs_f2a_pcw_finish, sift_rs_f2a_sbld_pcontrib_flush_key,
};
pub use fold::{
    sift_refresh_all_parts_dirty, sift_rs_f2a_pcontrib_merge_sources,
    sift_rs_f2a_plan_drops_part_local, sift_rs_f2a_sbld_part_switch,
    sift_rs_f2a_sbld_pcontrib_fold_key, sift_rs_f2a_sbld_pcontrib_prepare,
};

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_scope_fail_cold_contrib: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[inline]
fn is_native_v3(m: *const SiftScopeMetaC) -> bool {
    if m.is_null() {
        return false;
    }
    // SAFETY: `m` is non-null.
    let mr = unsafe { &*m };
    mr.hdr.version == SIFT_SCOPE_META_VER_V3
        && (mr.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0
        && mr.part_dir.len >= size_of::<ScopeRootV3C>() as u64
}

#[inline]
fn is_part_aligned(m: *const SiftScopeMetaC) -> bool {
    if is_native_v3(m) {
        return true;
    }
    if m.is_null() {
        return false;
    }
    // SAFETY: `m` is non-null.
    let mr = unsafe { &*m };
    (mr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0
        && mr.part_owner.len == u64::from(mr.hdr.nparts) * 8
}

#[inline]
const fn shape_needs_pcontrib(shape: SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}

/// FFI entrypoint for `sift_scope_part_owner_at`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_part_owner_at(
    m: *const SiftScopeMetaC,
    i: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is valid.
    unsafe { *out = 0 };
    if is_native_v3(m) {
        // SAFETY: delegates to v3 reader.
        return unsafe { sift_rs_f2a_v3_part_owner_at(m.cast::<c_void>(), i, out, err) };
    }
    if !is_part_aligned(m) {
        return SiftStatus::Ok;
    }
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if i >= mr.hdr.nparts {
        return SiftStatus::Ok;
    }
    let mut pid = 0u64;
    // SAFETY: reads owner uint64.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(&mr.part_owner).cast::<c_void>(),
            u64::from(i) * 8,
            8,
            ptr::from_mut(&mut pid).cast::<c_void>(),
            err,
        )
    });
    // SAFETY: `out` is valid.
    unsafe { *out = pid };
    SiftStatus::Ok
}

/// C-ABI export for `sift_scope_parts_base_order`.
///
/// # Safety
/// `parts` must be valid for `nparts` entries.
pub unsafe extern "C" fn sift_scope_parts_base_order(
    parts: *const SiftScopePartMapEntryC,
    nparts: u32,
) -> *mut u32 {
    let n = nparts as usize;
    // SAFETY: allocates PG-owned order array.
    let order = unsafe { palloc(n.max(1) * size_of::<u32>(), false) }.cast::<u32>();
    if n > 0 {
        // SAFETY: `order` has `n` entries.
        let s = unsafe { core::slice::from_raw_parts_mut(order, n) };
        for (i, slot) in s.iter_mut().enumerate() {
            *slot = i as u32;
        }
        // SAFETY: `parts` has `n` entries.
        let ps = unsafe { core::slice::from_raw_parts(parts, n) };
        s.sort_unstable_by_key(|&idx| ps[idx as usize].base_granule_idx);
    }
    order
}

/// C-ABI export for `sift_scope_part_id_in`.
///
/// # Safety
/// `parts`, `order` (or null), and `owners` (or null) must be valid for `nparts`.
pub unsafe extern "C" fn sift_scope_part_id_in(
    parts: *const SiftScopePartMapEntryC,
    order: *const u32,
    owners: *const u64,
    nparts: u32,
    gidx: u32,
) -> u64 {
    if owners.is_null() || nparts == 0 {
        return 0;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(0) };
    let mut lo = 0u32;
    let mut span = nparts;
    while span > 0 {
        let half = span >> 1;
        let mid = lo + half;
        let idx = if !order.is_null() {
            // SAFETY: `mid < nparts`.
            unsafe { *order.add(mid as usize) }
        } else {
            mid
        };
        // SAFETY: `idx < nparts`.
        let p = unsafe { &*parts.add(idx as usize) };
        if p.base_granule_idx + p.ngranules <= gidx {
            lo = mid + 1;
            span -= half + 1;
        } else {
            span = half;
        }
    }
    if lo < nparts {
        let idx = if !order.is_null() {
            // SAFETY: `lo < nparts`.
            unsafe { *order.add(lo as usize) }
        } else {
            lo
        };
        // SAFETY: `idx < nparts`.
        unsafe { *owners.add(idx as usize) }
    } else {
        0
    }
}

/// FFI entrypoint for `sift_scope_granule_part_id`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_granule_part_id(
    m: *const SiftScopeMetaC,
    gidx: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and initializes `*out`.
    unsafe {
        sift_f2a_phase_visit_pcontrib(1);
        *out = 0;
    }
    if is_native_v3(m) {
        // SAFETY: delegates to v3 reader.
        return unsafe {
            sift_rs_f2a_v3_granule_part_id(m.cast::<c_void>(), u64::from(gidx), out, err)
        };
    }
    if !is_part_aligned(m) {
        return SiftStatus::Ok;
    }
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    if mr.hdr.nparts == 0 {
        return SiftStatus::Ok;
    }
    let mut lo = 0u32;
    let mut span = mr.hdr.nparts;
    while span > 0 {
        let half = span >> 1;
        let mid = lo + half;
        let mut pe = SiftScopePartMapEntryC::default();
        // SAFETY: reads part entry.
        crate::try_status!(unsafe {
            sift_f2a_scope_part_at(m.cast::<c_void>(), mid, &mut pe, err)
        });
        if pe.base_granule_idx + pe.ngranules <= gidx {
            lo = mid + 1;
            span -= half + 1;
        } else {
            span = half;
        }
    }
    if lo < mr.hdr.nparts {
        // SAFETY: reads partition owner.
        return unsafe { sift_rs_f2a_scope_part_owner_at(m, lo, out, err) };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_node_part_id`.
///
/// # Safety
/// `m`, `nd` (or null), and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_node_part_id(
    m: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is valid.
    unsafe { *out = 0 };
    if !is_part_aligned(m) || nd.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `nd` is non-null.
    let ndr = unsafe { &*nd };
    if ndr.nrefs == 0 {
        return SiftStatus::Ok;
    }
    if (ndr.nrefs as usize) > SIFT_SCOPE_L1_CAP {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope part owner: node exceeds SIFT_SCOPE_L1_CAP refs",
        );
    }
    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let mut nr = 0u32;
    // SAFETY: decodes node refs.
    crate::try_status!(unsafe {
        sift_rs_f2a_scope_node_refs(m, nd, refs.as_mut_ptr(), &mut nr, err)
    });
    // SAFETY: maps first granule ref to partition id.
    unsafe { sift_rs_f2a_scope_granule_part_id(m, refs[0].global_granule_idx, out, err) }
}

/// C-ABI export for `sift_u64_in_sorted`.
///
/// # Safety
/// `v` must be valid for `n` sorted elements.
pub unsafe extern "C" fn sift_u64_in_sorted(v: *const u64, n: u32, x: u64) -> bool {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(2) };
    if v.is_null() || n == 0 {
        return false;
    }
    // SAFETY: `v` has `n` sorted entries.
    let s = unsafe { core::slice::from_raw_parts(v, n as usize) };
    s.binary_search(&x).is_ok()
}

/// C-ABI export for `sift_u64_sort_dedup`.
///
/// # Safety
/// `v` must be valid for `n` writable elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_u64_sort_dedup(v: *mut u64, n: u32) -> u32 {
    if n <= 1 {
        return n;
    }
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pcontrib(3) };
    // SAFETY: `v` has `n` elements.
    let s = unsafe { core::slice::from_raw_parts_mut(v, n as usize) };
    s.sort_unstable();
    let mut u = 0usize;
    for i in 0..s.len() {
        if u == 0 || s[u - 1] != s[i] {
            s[u] = s[i];
            u += 1;
        }
    }
    u as u32
}

/// Comparator for `SiftScopePartContribEntryC` used by `SiftScopeSort`.
///
/// # Safety
/// `a` and `b` must point to valid `SiftScopePartContribEntryC`.
pub unsafe extern "C" fn sift_f2a_pcontrib_entry_cmp(a: *const c_void, b: *const c_void) -> i32 {
    // SAFETY: valid pointers.
    unsafe {
        crate::f2a_cube_ffi::cmp_c_ptrs::<SiftScopePartContribEntryC>(a, b, |x, y| {
            x.key_ord
                .cmp(&y.key_ord)
                .then_with(|| x.part_id.cmp(&y.part_id))
                .then_with(|| x.cube_off.cmp(&y.cube_off))
        })
    }
}

/// FFI entrypoint for `sift_pcw_init_budget`.
///
/// # Safety
/// `w` and `cx` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcw_init_budget(
    w: *mut SiftPartContribWriterC,
    cx: *mut HostMemCtx,
    pool_inline: u64,
    mut budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and zeroes `w`.
    let wr = unsafe {
        sift_f2a_phase_visit_pcontrib(4);
        ptr::write_bytes(w, 0, 1);
        &mut *w
    };
    wr.cx = cx;
    wr.pool_inline = pool_inline;
    if budget.is_null() {
        wr.local_budget = SiftScopePoolBudgetC {
            used: 0,
            peak: 0,
            limit: pool_inline.max(8192),
            live_cx: ptr::null_mut(),
        };
        budget = &mut wr.local_budget;
    }
    // SAFETY: creates `own_cx`, `SiftPcwPools`, registers reset callback, and initializes blob_pool + entry_sort.
    crate::try_status!(unsafe {
        sift_f2a_pcw_pools_create(cx, pool_inline, budget, &mut wr.own_cx, &mut wr.p, err)
    });
    wr.inited = true;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pcw_close`.
///
/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcw_close(
    w: *mut SiftPartContribWriterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    if !wr.inited {
        return SiftStatus::Ok;
    }
    if !wr.p.is_null() {
        // SAFETY: closes blob_pool and entry_sort.
        crate::try_status!(unsafe { sift_f2a_pcw_pools_close(wr.p, err) });
    }
    if !wr.own_cx.is_null() {
        // SAFETY: deletes `own_cx`.
        unsafe { sift_f2a_mcxt_delete(wr.own_cx) };
    }
    // SAFETY: zeroes `w`.
    unsafe { ptr::write_bytes(w, 0, 1) };
    SiftStatus::Ok
}

/// C-ABI export for `sift_pcw_abort`.
///
/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_pcw_abort(w: *mut SiftPartContribWriterC) {
    // SAFETY: `w` is valid.
    let wr = unsafe { &*w };
    if wr.inited && !wr.p.is_null() {
        // SAFETY: unwind-closes pool BufFiles.
        unsafe { sift_f2a_pcw_pools_abort(wr.p) };
    }
}

unsafe fn pcw_push_entry(
    wr: &mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    off: u64,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let e = SiftScopePartContribEntryC {
        key_ord,
        cube_len: len,
        part_id,
        cube_off: off,
    };
    let mut blob_pool = ptr::null_mut();
    let mut dir_pool = ptr::null_mut();
    let mut entry_sort = ptr::null_mut();
    let mut sort_budget = ptr::null_mut();
    // SAFETY: records phase visit and gets pool pointers.
    unsafe {
        sift_f2a_phase_visit_pcontrib(5);
        sift_f2a_pcw_pools_fields(
            wr.p,
            &mut blob_pool,
            &mut dir_pool,
            &mut entry_sort,
            &mut sort_budget,
        );
    }
    // SAFETY: inserts entry into sort.
    crate::try_status!(unsafe {
        sift_f2a_scsort_put(entry_sort, ptr::from_ref(&e).cast::<c_void>(), err)
    });
    wr.nentries += 1;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pcw_add_bytes`.
///
/// # Safety
/// `w` and `bytes` (for `len`) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcw_add_bytes(
    w: *mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    bytes: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 || part_id == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    // SAFETY: gets blob pool pointer.
    let (blob_pool, _, _, _) = unsafe { flush::pcw_pools_fields(wr.p) };
    // SAFETY: reads blob pool length and appends bytes.
    let off = unsafe { sift_f2a_scpool_len(blob_pool) };
    // SAFETY: appends bytes to blob pool.
    crate::try_status!(unsafe {
        sift_f2a_scpool_append(blob_pool, bytes.cast::<c_void>(), u64::from(len), err)
    });
    // SAFETY: pushes directory entry.
    unsafe { pcw_push_entry(wr, key_ord, part_id, off, len, err) }
}

/// FFI entrypoint for `sift_pcw_copy_section`.
///
/// # Safety
/// `w` and `sec` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcw_copy_section(
    w: *mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 || part_id == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `w` is valid.
    let wr = unsafe { &mut *w };
    // SAFETY: gets blob pool pointer.
    let (blob_pool, _, _, _) = unsafe { flush::pcw_pools_fields(wr.p) };
    // SAFETY: reads blob pool length.
    let dst_off = unsafe { sift_f2a_scpool_len(blob_pool) };
    // SAFETY: streams section range into blob pool.
    crate::try_status!(unsafe {
        sift_f2a_scpool_append_section(blob_pool, sec.cast::<c_void>(), off, u64::from(len), err)
    });
    // SAFETY: pushes directory entry.
    unsafe { pcw_push_entry(wr, key_ord, part_id, dst_off, len, err) }
}

unsafe fn pcontrib_cursor_key_at(
    cur: &SiftPcontribCursorC,
    idx: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let sec = cur.dir_sec.cast::<c_void>();
    if cur.is_v3 {
        // SAFETY: reads v3 route entry.
        let e: ScopeKeyPartEntryC = unsafe {
            crate::f2a_cube_ffi::read_pod(
                sec,
                cur.dir_off + u64::from(idx) * (size_of::<ScopeKeyPartEntryC>() as u64),
                err,
            )?
        };
        Ok(e.key_ord)
    } else {
        // SAFETY: reads legacy part_contrib entry.
        let e: SiftScopePartContribEntryC = unsafe {
            crate::f2a_cube_ffi::read_pod(
                sec,
                cur.dir_off + u64::from(idx) * (size_of::<SiftScopePartContribEntryC>() as u64),
                err,
            )?
        };
        Ok(e.key_ord)
    }
}

/// FFI entrypoint for `sift_pcontrib_cursor_init`.
///
/// # Safety
/// `cur` and `m` (or null) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pcontrib_cursor_init(
    cur: *mut SiftPcontribCursorC,
    m: *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `cur`.
    let cr = unsafe {
        ptr::write_bytes(cur, 0, 1);
        &mut *cur
    };
    if m.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `m` is non-null.
    let mr = unsafe { &*m };
    cr.is_v3 = is_native_v3(m);
    if cr.is_v3 {
        cr.dir_sec = &mr.key_part_route;
        cr.blob_sec = &mr.part_cubes;
        let mut rhdr = ScopeKeyPartRouteHdrC::default();
        let mut ok = false;
        // SAFETY: reads v3 route header.
        crate::try_status!(unsafe {
            sift_rs_f2a_v3_route_read_hdr(m.cast::<c_void>(), &mut rhdr, &mut ok, err)
        });
        if ok {
            cr.dir_off = rhdr.entries_off;
            cr.nentries = rhdr.nentries;
        }
    } else {
        cr.dir_sec = &mr.part_contrib;
        cr.blob_sec = &mr.part_contrib;
        let mut hdr = SiftScopePartContribHdrC::default();
        let mut ok = false;
        // SAFETY: reads legacy pcontrib header.
        crate::try_status!(unsafe {
            sift_rs_f2a_pcontrib_read_hdr(
                ptr::from_ref(&mr.part_contrib).cast::<c_void>(),
                &mut hdr,
                &mut ok,
                err,
            )
        });
        if ok {
            cr.dir_off = hdr.dir_off;
            cr.nentries = hdr.nentries;
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn pcontrib_cursor_span(
    cur: &mut SiftPcontribCursorC,
    ord: u32,
    blob_sec: &mut *const SiftScopeSectionC,
    dir_off: &mut u64,
    is_v3: &mut bool,
    lo: &mut u32,
    hi: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *blob_sec = cur.blob_sec;
    *dir_off = cur.dir_off;
    *is_v3 = cur.is_v3;
    while cur.pos < cur.nentries {
        if !cur.has_next {
            // SAFETY: reads key ordinal at `cur.pos`.
            cur.next_key_ord = match unsafe { pcontrib_cursor_key_at(cur, cur.pos, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            cur.has_next = true;
        }
        if cur.next_key_ord >= ord {
            break;
        }
        cur.pos += 1;
        cur.has_next = false;
    }
    *lo = cur.pos;
    if cur.pos >= cur.nentries || cur.next_key_ord > ord {
        *hi = cur.pos;
        return SiftStatus::Ok;
    }
    cur.pos += 1;
    cur.has_next = false;
    while cur.pos < cur.nentries {
        // SAFETY: reads next key ordinal.
        cur.next_key_ord = match unsafe { pcontrib_cursor_key_at(cur, cur.pos, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        cur.has_next = true;
        if cur.next_key_ord != ord {
            break;
        }
        cur.pos += 1;
        cur.has_next = false;
    }
    *hi = cur.pos;
    SiftStatus::Ok
}
