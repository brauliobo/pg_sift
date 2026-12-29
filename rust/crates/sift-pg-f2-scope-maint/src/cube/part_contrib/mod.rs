use crate::f2::cube::abi::{
    KeyAccC, SIFT_PART_CONTRIB_MAGIC, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_META_VER_V3,
    SIFT_SCOPE_SPILL_BLK, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NATIVE_V3,
    SIFT_SMETA_PART_ALIGNED, ScopeKeyPartEntryC, ScopeKeyPartRouteHdrC, ScopeRootV3C,
    SiftCubeKeyPlanC, SiftF2aMergeJobPcontribInfoArgs, SiftF2aSbldPcontribInfoArgs, SiftKeyExclC,
    SiftPartContribWriterC, SiftPcontribCursorC, SiftScopeCubeAccC, SiftScopeGranRefC,
    SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthTableC,
    SiftScopePartContribEntryC, SiftScopePartContribHdrC, SiftScopePartMapEntryC,
    SiftScopePoolBudgetC, SiftScopePoolC, SiftScopeSectionC, SiftScopeShapeC,
    sift_f2a_allocset_exact_create,
    sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_mcxt_delete, sift_f2a_mcxt_reset,
    sift_f2a_mcxt_switch, sift_f2a_merge_job_pcontrib_info, sift_f2a_pcw_pools_abort,
    sift_f2a_pcw_pools_close, sift_f2a_pcw_pools_create, sift_f2a_pcw_pools_fields,
    sift_f2a_phase_visit_pcontrib, sift_f2a_refresh_job_dirty_parts_info,
    sift_f2a_sbld_ensure_excl, sift_f2a_sbld_pcontrib_info, sift_f2a_sbld_pcontrib_set_ready,
    sift_f2a_scope_node_at, sift_f2a_scope_part_at, sift_f2a_scope_root_at, sift_f2a_scpool_append,
    sift_f2a_scpool_append_section, sift_f2a_scpool_attach_budget, sift_f2a_scpool_close,
    sift_f2a_scpool_init, sift_f2a_scpool_len, sift_f2a_scpool_seal, sift_f2a_scpool_section,
    sift_f2a_scsort_close, sift_f2a_scsort_finish, sift_f2a_scsort_put, sift_f2a_spec_join_info,
    sift_f2a_temp_file_limit,
};
use crate::f2::cube::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2::cube::cube::{
    scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge, sift_scube_free,
    sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2::cube::dayblock::{sift_rs_f2a_sday_merge, sift_sday_free, sift_sday_sort};
use crate::f2::cube::native_v3::{
    sift_rs_f2a_v3_granule_part_id, sift_rs_f2a_v3_part_owner_at, sift_rs_f2a_v3_route_read_hdr,
};
use crate::f2::cube::native_v3_read::{
    SiftRsF2aV3ContribEntryAtArgs, sift_rs_f2a_v3_contrib_entry_at,
};
use crate::f2::cube::object::sift_rs_f2a_scope_node_refs;
use crate::f2::cube::part_contrib_codec::{
    SiftRsF2aPcontribEncodeArgs, SiftRsF2aPcontribFoldBlobArgs, load_cold, sift_pcontrib_free_excl,
    sift_rs_f2a_pcontrib_encode, sift_rs_f2a_pcontrib_encode_l2, sift_rs_f2a_pcontrib_encode_state,
    sift_rs_f2a_pcontrib_fold_blob, sift_rs_f2a_pcontrib_key_range, sift_rs_f2a_pcontrib_read_hdr,
    sift_rs_f2a_pcontrib_single_part_id,
};
use crate::f2::cube::pool::sift_rs_f2a_scpool_borrow;
use crate::f2::cube::{palloc, pfree, set_err};
use crate::host::sift_host_current_mcxt;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_cube::pcontrib_order::{PcontribOrderState, PcontribPushAction};
pub(crate) mod flush;
pub(crate) mod fold;
pub(crate) use flush::{
    SiftRsF2aPcwCopyKeyFilteredArgs, sift_rs_f2a_pcw_copy_key_filtered, sift_rs_f2a_pcw_finish,
    sift_rs_f2a_sbld_pcontrib_flush_key,
};
pub use fold::{
    sift_refresh_all_parts_dirty, sift_rs_f2a_pcontrib_merge_sources, sift_rs_f2a_sbld_part_switch,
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
    let mr = unsafe { &*m };
    (mr.hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0
        && mr.part_owner.len == u64::from(mr.hdr.nparts) * 8
}
#[inline]
pub(crate) const fn shape_needs_pcontrib(shape: SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}
pub unsafe fn sift_rs_f2a_scope_part_owner_at(
    m: *const SiftScopeMetaC,
    i: u32,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = 0;
        if is_native_v3(m) {
            return sift_rs_f2a_v3_part_owner_at(m, i, out, err);
        }
        if !is_part_aligned(m) {
            return SiftStatus::Ok;
        }
        let mr = &*m;
        if i >= mr.hdr.nparts {
            return SiftStatus::Ok;
        }
        let mut pid = 0u64;
        crate::try_status!(sift_f2a_bytes_read(
            ptr::from_ref(&mr.part_owner),
            u64::from(i) * 8,
            8,
            ptr::from_mut(&mut pid).cast(),
            err,
        ));
        *out = pid;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_scope_parts_base_order(
    parts: *const SiftScopePartMapEntryC,
    nparts: u32,
) -> *mut u32 {
    unsafe {
        let n = nparts as usize;
        let order = palloc(n.max(1) * size_of::<u32>(), false).cast::<u32>();
        if n > 0 {
            let s = core::slice::from_raw_parts_mut(order, n);
            for (i, slot) in s.iter_mut().enumerate() {
                *slot = i as u32;
            }
            let ps = core::slice::from_raw_parts(parts, n);
            sift_host::sort::sort_unstable_by_key(&mut s[..], |&idx| {
                ps[idx as usize].base_granule_idx
            });
        }
        order
    }
}
pub unsafe fn sift_scope_part_id_in(
    parts: *const SiftScopePartMapEntryC,
    order: *const u32,
    owners: *const u64,
    nparts: u32,
    gidx: u32,
) -> u64 {
    unsafe {
        if owners.is_null() || nparts == 0 {
            return 0;
        }
        sift_f2a_phase_visit_pcontrib(0);
        let (mut lo, mut span) = (0u32, nparts);
        while span > 0 {
            let half = span >> 1;
            let mid = lo + half;
            let idx = if !order.is_null() {
                *order.add(mid as usize)
            } else {
                mid
            };
            let p = &*parts.add(idx as usize);
            if p.base_granule_idx + p.ngranules <= gidx {
                lo = mid + 1;
                span -= half + 1;
            } else {
                span = half;
            }
        }
        if lo < nparts {
            let idx = if !order.is_null() {
                *order.add(lo as usize)
            } else {
                lo
            };
            *owners.add(idx as usize)
        } else {
            0
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_granule_part_id(
    m: *const SiftScopeMetaC,
    gidx: u32,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_phase_visit_pcontrib(1);
        *out = 0;
        if is_native_v3(m) {
            return sift_rs_f2a_v3_granule_part_id(m, u64::from(gidx), out, err);
        }
        if !is_part_aligned(m) {
            return SiftStatus::Ok;
        }
        let mr = &*m;
        if mr.hdr.nparts == 0 {
            return SiftStatus::Ok;
        }
        let (mut lo, mut span) = (0u32, mr.hdr.nparts);
        while span > 0 {
            let half = span >> 1;
            let (mid, mut pe) = (lo + half, SiftScopePartMapEntryC::default());
            crate::try_status!(sift_f2a_scope_part_at(m, mid, &mut pe, err));
            if pe.base_granule_idx + pe.ngranules <= gidx {
                lo = mid + 1;
                span -= half + 1;
            } else {
                span = half;
            }
        }
        if lo < mr.hdr.nparts {
            return sift_rs_f2a_scope_part_owner_at(m, lo, out, err);
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_scope_node_part_id(
    m: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = 0;
        if !is_part_aligned(m) || nd.is_null() {
            return SiftStatus::Ok;
        }
        let ndr = &*nd;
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
        crate::try_status!(sift_rs_f2a_scope_node_refs(
            m,
            nd,
            refs.as_mut_ptr(),
            &mut nr,
            err
        ));
        sift_rs_f2a_scope_granule_part_id(m, refs[0].global_granule_idx, out, err)
    }
}
pub unsafe fn sift_u64_in_sorted(v: *const u64, n: u32, x: u64) -> bool {
    sift_f2a_phase_visit_pcontrib(2);
    if v.is_null() || n == 0 {
        return false;
    }
    let s = unsafe { core::slice::from_raw_parts(v, n as usize) };
    s.binary_search(&x).is_ok()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_u64_sort_dedup(v: *mut u64, n: u32) -> u32 {
    if n <= 1 {
        return n;
    }
    sift_f2a_phase_visit_pcontrib(3);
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
pub unsafe extern "C" fn sift_f2a_pcontrib_entry_cmp(a: *const c_void, b: *const c_void) -> i32 {
    unsafe {
        crate::f2::cube::cmp_c_ptrs::<SiftScopePartContribEntryC>(a, b, |x, y| {
            x.key_ord
                .cmp(&y.key_ord)
                .then_with(|| x.part_id.cmp(&y.part_id))
                .then_with(|| x.cube_off.cmp(&y.cube_off))
        })
    }
}
pub unsafe fn sift_rs_f2a_pcw_init_budget(
    w: *mut SiftPartContribWriterC,
    cx: *mut HostMemCtx,
    pool_inline: u64,
    mut budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wr = {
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
        crate::try_status!(sift_f2a_pcw_pools_create(
            cx,
            pool_inline,
            budget,
            &mut wr.own_cx,
            &mut wr.p,
            err
        ));
        wr.inited = true;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_f2a_pcw_set_borrow_source(
    w: *mut SiftPartContribWriterC,
    out: *const crate::f2::cube::abi::SiftScopeWriteC,
) {
    unsafe {
        if w.is_null() || out.is_null() {
            return;
        }
        let borrow_source = (*out).borrow_source;
        if borrow_source.is_null() {
            return;
        }
        let wr = &mut *w;
        if !wr.inited || wr.p.is_null() {
            return;
        }
        let (blob_pool, _, _, _) = flush::pcw_pools_fields(wr.p);
        (*blob_pool.cast::<SiftScopePoolC>()).borrow_source = borrow_source;
    }
}
pub unsafe fn sift_rs_f2a_pcw_close(
    w: *mut SiftPartContribWriterC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wr = &mut *w;
        if !wr.inited {
            return SiftStatus::Ok;
        }
        if !wr.p.is_null() {
            let ost = PcontribOrderState::from_pad(wr.pad);
            if ost.dir_inited() {
                let (_, dir_pool, _, _) = flush::pcw_pools_fields(wr.p);
                let _ = sift_f2a_scpool_close(dir_pool.cast(), false, err);
            }
            crate::try_status!(sift_f2a_pcw_pools_close(wr.p, err));
        }
        if !wr.own_cx.is_null() {
            sift_f2a_mcxt_delete(wr.own_cx);
        }
        ptr::write_bytes(w, 0, 1);
        SiftStatus::Ok
    }
}
pub unsafe fn sift_pcw_abort(w: *mut SiftPartContribWriterC) {
    unsafe {
        let wr = &*w;
        if wr.inited && !wr.p.is_null() {
            sift_f2a_pcw_pools_abort(wr.p.cast());
        }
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
    unsafe {
        let e = SiftScopePartContribEntryC {
            key_ord,
            cube_len: len,
            part_id,
            cube_off: off,
        };
        let (mut blob_pool, mut dir_pool, mut entry_sort) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let mut sort_budget = ptr::null_mut();
        sift_f2a_phase_visit_pcontrib(5);
        sift_f2a_pcw_pools_fields(
            wr.p.cast(),
            &mut blob_pool,
            &mut dir_pool,
            &mut entry_sort,
            &mut sort_budget,
        );
        let esz = size_of::<SiftScopePartContribEntryC>() as u64;
        let mut ost = PcontribOrderState::from_pad(wr.pad);
        let prev = if ost.mode == sift_f2_cube::pcontrib_order::PCW_MODE_ORDERED && wr.nentries > 0
        {
            let mut dir_sec = crate::f2::cube::empty_section();
            sift_f2a_scpool_section(dir_pool.cast(), &mut dir_sec);
            let last: SiftScopePartContribEntryC =
                match crate::f2::cube::read_pod(&dir_sec, dir_sec.len - esz, err) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            Some((last.key_ord, last.part_id))
        } else {
            None
        };
        match ost.observe_push(prev, key_ord, part_id) {
            PcontribPushAction::AppendOrdered => {
                if !ost.dir_inited() {
                    crate::try_status!(sift_f2a_scpool_init(
                        dir_pool,
                        wr.own_cx,
                        wr.pool_inline,
                        err
                    ));
                    sift_f2a_scpool_attach_budget(dir_pool.cast(), sort_budget);
                    ost.set_dir_inited(true);
                }
                crate::try_status!(sift_f2a_scpool_append(
                    dir_pool.cast(),
                    ptr::from_ref(&e).cast(),
                    esz,
                    err,
                ));
            }
            PcontribPushAction::SpillToSort => {
                if ost.dir_inited() {
                    crate::try_status!(sift_f2a_scpool_seal(dir_pool.cast(), err));
                    let mut dir_sec = crate::f2::cube::empty_section();
                    sift_f2a_scpool_section(dir_pool.cast(), &mut dir_sec);
                    for i in 0..wr.nentries {
                        let old_e: SiftScopePartContribEntryC =
                            match crate::f2::cube::read_pod(&dir_sec, u64::from(i) * esz, err) {
                                Ok(v) => v,
                                Err(st) => return st,
                            };
                        crate::try_status!(sift_f2a_scsort_put(
                            entry_sort,
                            ptr::from_ref(&old_e).cast(),
                            err,
                        ));
                    }
                    crate::try_status!(sift_f2a_scpool_close(dir_pool.cast(), false, err));
                    ost.set_dir_inited(false);
                }
                crate::try_status!(sift_f2a_scsort_put(
                    entry_sort,
                    ptr::from_ref(&e).cast(),
                    err,
                ));
            }
            PcontribPushAction::PushToSort => {
                crate::try_status!(sift_f2a_scsort_put(
                    entry_sort,
                    ptr::from_ref(&e).cast(),
                    err,
                ));
            }
        }
        wr.pad = ost.to_pad();
        wr.nentries += 1;
        SiftStatus::Ok
    }
}
unsafe fn append_contribution(
    w: *mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    len: u32,
    err: *mut SiftErrBuf,
    append: impl FnOnce(*mut crate::cube::abi::SiftScopePoolC, u64) -> SiftStatus,
) -> SiftStatus {
    if len == 0 || part_id == 0 {
        return SiftStatus::Ok;
    }
    unsafe {
        let wr = &mut *w;
        let (raw, _, _, _) = flush::pcw_pools_fields(wr.p);
        let pool = raw.cast();
        let off = sift_f2a_scpool_len(pool);
        crate::try_status!(append(pool, u64::from(len)));
        pcw_push_entry(wr, key_ord, part_id, off, len, err)
    }
}
pub unsafe fn sift_rs_f2a_pcw_add_bytes(
    w: *mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    bytes: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        append_contribution(w, key_ord, part_id, len, err, |pool, len| {
            sift_f2a_scpool_append(pool, bytes.cast(), len, err)
        })
    }
}
pub unsafe fn sift_rs_f2a_pcw_copy_section(
    w: *mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        append_contribution(w, key_ord, part_id, len, err, |pool, len| {
            let mut borrowed = false;
            crate::try_status!(sift_rs_f2a_scpool_borrow(
                pool,
                sec,
                off,
                len,
                &mut borrowed,
                err,
            ));
            if borrowed {
                SiftStatus::Ok
            } else {
                sift_f2a_scpool_append_section(pool, sec.cast(), off, len, err)
            }
        })
    }
}
unsafe fn pcontrib_cursor_key_at(
    cur: &SiftPcontribCursorC,
    idx: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let sec = cur.dir_sec.cast::<u8>();
        if cur.is_v3 {
            let e: ScopeKeyPartEntryC = crate::f2::cube::read_pod(
                sec.cast(),
                cur.dir_off + u64::from(idx) * (size_of::<ScopeKeyPartEntryC>() as u64),
                err,
            )?;
            Ok(e.key_ord)
        } else {
            let e: SiftScopePartContribEntryC = crate::f2::cube::read_pod(
                sec.cast(),
                cur.dir_off + u64::from(idx) * (size_of::<SiftScopePartContribEntryC>() as u64),
                err,
            )?;
            Ok(e.key_ord)
        }
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_cursor_init(
    cur: *mut SiftPcontribCursorC,
    m: *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cr = {
            ptr::write_bytes(cur, 0, 1);
            &mut *cur
        };
        if m.is_null() {
            return SiftStatus::Ok;
        }
        let mr = &*m;
        cr.is_v3 = is_native_v3(m);
        if cr.is_v3 {
            cr.dir_sec = &mr.key_part_route;
            cr.blob_sec = &mr.part_cubes;
            let (mut rhdr, mut ok) = (ScopeKeyPartRouteHdrC::default(), false);
            crate::try_status!(sift_rs_f2a_v3_route_read_hdr(m, &mut rhdr, &mut ok, err));
            if ok {
                cr.dir_off = rhdr.entries_off;
                cr.nentries = rhdr.nentries;
            }
        } else {
            cr.dir_sec = &mr.part_contrib;
            cr.blob_sec = &mr.part_contrib;
            let (mut hdr, mut ok) = (SiftScopePartContribHdrC::default(), false);
            crate::try_status!(sift_rs_f2a_pcontrib_read_hdr(
                ptr::from_ref(&mr.part_contrib),
                &mut hdr,
                &mut ok,
                err
            ));
            if ok {
                cr.dir_off = hdr.dir_off;
                cr.nentries = hdr.nentries;
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) struct PcontribCursorSpanArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) cur: &'a0 mut SiftPcontribCursorC,
    pub(crate) ord: u32,
    pub(crate) blob_sec: &'a1 mut *const SiftScopeSectionC,
    pub(crate) dir_off: &'a2 mut u64,
    pub(crate) is_v3: &'a3 mut bool,
    pub(crate) lo: &'a4 mut u32,
    pub(crate) hi: &'a5 mut u32,
    pub(crate) err: *mut SiftErrBuf,
}
unsafe fn pcontrib_cursor_span(
    PcontribCursorSpanArgs {
        cur,
        ord,
        blob_sec,
        dir_off,
        is_v3,
        lo,
        hi,
        err,
    }: PcontribCursorSpanArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *blob_sec = cur.blob_sec;
        *dir_off = cur.dir_off;
        *is_v3 = cur.is_v3;
        while cur.pos < cur.nentries {
            if !cur.has_next {
                cur.next_key_ord = match pcontrib_cursor_key_at(cur, cur.pos, err) {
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
            cur.next_key_ord = match pcontrib_cursor_key_at(cur, cur.pos, err) {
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
}
