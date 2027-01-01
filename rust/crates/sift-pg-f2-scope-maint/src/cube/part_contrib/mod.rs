use crate::cube::abi::Section;
use crate::cube::object::part_at;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    KeyAccC, SIFT_PART_CONTRIB_MAGIC, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_SPILL_BLK, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_L1_MEAS_ONLY, SiftCubeKeyPlanC, SiftKeyExclC, SiftPartContribWriterC, SiftScopeCubeAccC,
    SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthTableC,
    SiftScopePartContribEntryC, SiftScopePartContribHdrC, SiftScopePartMapEntryC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeSectionC, SiftScopeShapeC, sift_f2a_allocset_exact_create, sift_f2a_mcxt_delete, sift_f2a_mcxt_reset,
    sift_f2a_merge_job_pcontrib_info, sift_f2a_pcw_pools_abort, sift_f2a_pcw_pools_close, sift_f2a_pcw_pools_create,
    sift_f2a_pcw_pools_fields, sift_f2a_phase_visit_pcontrib, sift_f2a_refresh_job_dirty_parts_info,
    sift_f2a_sbld_ensure_excl, sift_f2a_sbld_pcontrib_set_ready, sift_f2a_scpool_append_section,
    sift_f2a_scpool_attach_budget, sift_f2a_scpool_init, sift_f2a_scpool_section, sift_f2a_scsort_close,
    sift_f2a_scsort_finish, sift_f2a_scsort_put, sift_f2a_spec_join_info, sift_f2a_temp_file_limit,
};
use crate::f2::cube::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2::cube::cube::{
    scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge, sift_scube_free, sift_smonth_free, sift_smonth_init,
    sift_smonth_sort,
};
use crate::f2::cube::dayblock::{sift_rs_f2a_sday_merge, sift_sday_free, sift_sday_sort};
use crate::f2::cube::native_v3::{sift_rs_f2a_v3_granule_part_id, sift_rs_f2a_v3_part_owner_at};
use crate::f2::cube::native_v3_read::{ContribCube, ContribCursor, ContribDir};
use crate::f2::cube::object::sift_rs_f2a_scope_node_refs;
use crate::f2::cube::part_contrib_codec::{
    load_cold, pcontrib_hdr, sift_pcontrib_free_excl, sift_rs_f2a_pcontrib_encode, sift_rs_f2a_pcontrib_encode_l2,
    sift_rs_f2a_pcontrib_encode_state, sift_rs_f2a_pcontrib_fold_blob, sift_rs_f2a_pcontrib_single_part_id,
};
use crate::f2::cube::pool::pool_take;
use crate::f2::cube::pool::sift_scpool_close;
use crate::f2::cube::{palloc, pfree};
use crate::host::sift_host_current_mcxt;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_f2_cube::pcontrib_order::{PcontribOrderState, PcontribPushAction};
use sift_pg_f2_storage::host::record_bytes;
pub(crate) mod flush;
pub(crate) mod fold;
pub(crate) use flush::{
    sift_rs_f2a_pcw_copy_key_filtered, sift_rs_f2a_pcw_finish, sift_rs_f2a_sbld_pcontrib_flush_key,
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
pub(crate) const fn shape_needs_pcontrib(shape: SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}
pub unsafe fn sift_rs_f2a_scope_part_owner_at(
    m: &SiftScopeMetaC,
    i: u32,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = 0;
        if m.is_native_v3() {
            return sift_rs_f2a_v3_part_owner_at(m, i, out);
        }
        if !m.is_part_aligned() {
            return Ok(());
        }
        let mr = m;
        if i >= mr.hdr.nparts {
            return Ok(());
        }
        *out = mr.part_owner.get().read(u64::from(i) * 8)?;
        Ok(())
    }
}
pub unsafe fn sift_scope_parts_base_order(parts: *const SiftScopePartMapEntryC, nparts: u32) -> *mut u32 {
    unsafe {
        let n = nparts as usize;
        let order = palloc(n.max(1) * size_of::<u32>(), false).cast::<u32>();
        if n > 0 {
            let s = sift_pg_base::guard::opt_slice_mut(order, n);
            for (i, slot) in s.iter_mut().enumerate() {
                *slot = i as u32;
            }
            let ps = sift_pg_base::guard::opt_slice(parts, n);
            sift_host::sort::sort_unstable_by_key(&mut s[..], |&idx| ps[idx as usize].base_granule_idx);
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
                sift_pg_base::guard::opt_slice(order, nparts as usize)[mid as usize]
            } else {
                mid
            };
            let p = &sift_pg_base::guard::opt_slice(parts, nparts as usize)[idx as usize];
            if p.base_granule_idx + p.ngranules <= gidx {
                lo = mid + 1;
                span -= half + 1;
            } else {
                span = half;
            }
        }
        if lo < nparts {
            let idx =
                if !order.is_null() { sift_pg_base::guard::opt_slice(order, nparts as usize)[lo as usize] } else { lo };
            sift_pg_base::guard::opt_slice(owners, nparts as usize)[idx as usize]
        } else {
            0
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_granule_part_id(
    m: &SiftScopeMetaC,
    gidx: u32,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_pcontrib(1);
        *out = 0;
        if m.is_native_v3() {
            return sift_rs_f2a_v3_granule_part_id(m, u64::from(gidx), out);
        }
        if !m.is_part_aligned() {
            return Ok(());
        }
        let lo = crate::cube::common::lower_bound_u32(m.hdr.nparts, |mid| {
            let part = part_at(m, mid)?;
            Ok(part.base_granule_idx + part.ngranules <= gidx)
        })?;
        if lo < m.hdr.nparts {
            return sift_rs_f2a_scope_part_owner_at(m, lo, out);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_scope_node_part_id(
    m: &SiftScopeMetaC,
    nd: Option<&SiftScopeL1NodeC>,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = 0;
        let Some(nd) = nd else {
            return Ok(());
        };
        if !m.is_part_aligned() {
            return Ok(());
        }
        let ndr = &*nd;
        if ndr.nrefs == 0 {
            return Ok(());
        }
        if (ndr.nrefs as usize) > SIFT_SCOPE_L1_CAP {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope part owner: node exceeds SIFT_SCOPE_L1_CAP refs",
            ));
        }
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut nr = 0u32;
        sift_rs_f2a_scope_node_refs(m, &*nd, refs.as_mut_ptr(), &mut nr)?;
        sift_rs_f2a_scope_granule_part_id(m, refs[0].global_granule_idx, out)
    }
}
pub fn sift_u64_in_sorted(v: &[u64], n: u32, x: u64) -> bool {
    sift_f2a_phase_visit_pcontrib(2);
    if v.is_empty() || n == 0 {
        return false;
    }
    let s = v;
    s.binary_search(&x).is_ok()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_u64_sort_dedup(v: *mut u64, n: u32) -> u32 {
    if v.is_null() {
        return 0;
    }
    if n <= 1 {
        return n;
    }
    sift_f2a_phase_visit_pcontrib(3);
    let s = unsafe { sift_pg_base::guard::opt_slice_mut(v, n as usize) };
    s.sort_unstable();
    let mut u = 0usize;
    for i in 0..s.len() {
        let Some(&val) = s.get(i) else {
            break;
        };
        let prev_eq = u > 0 && s.get(u - 1).copied() == Some(val);
        if !prev_eq {
            if let Some(dst) = s.get_mut(u) {
                *dst = val;
                u += 1;
            }
        }
    }
    u as u32
}
pub unsafe extern "C" fn sift_f2a_pcontrib_entry_cmp(a: *const c_void, b: *const c_void) -> i32 {
    unsafe {
        crate::f2::cube::cmp_c_ptrs::<SiftScopePartContribEntryC>(a, b, |x, y| {
            x.key_ord.cmp(&y.key_ord).then_with(|| x.part_id.cmp(&y.part_id)).then_with(|| x.cube_off.cmp(&y.cube_off))
        })
    }
}
pub unsafe fn sift_rs_f2a_pcw_init_budget(
    w: *mut SiftPartContribWriterC,
    cx: &HostMemCtx,
    pool_inline: u64,
    mut budget: *mut SiftScopePoolBudgetC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let wr = {
            sift_f2a_phase_visit_pcontrib(4);
            *w = sift_pg_base::zero::FromZeros::new_zeroed();
            &mut *w
        };
        wr.cx = cx.as_ptr();
        wr.pool_inline = pool_inline;
        if budget.is_null() {
            wr.local_budget =
                SiftScopePoolBudgetC { used: 0, peak: 0, limit: pool_inline.max(8192), live_cx: ptr::null_mut() };
            budget = &mut wr.local_budget;
        }
        sift_f2a_pcw_pools_create(cx, pool_inline, budget, &mut wr.own_cx, &mut wr.p)?;
        wr.inited = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_pcw_set_borrow_source(
    w: Option<&mut SiftPartContribWriterC>,
    borrow_source: *const c_void,
) {
    unsafe {
        let Some(w) = w else {
            return;
        };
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
pub unsafe fn sift_rs_f2a_pcw_close(w: *mut SiftPartContribWriterC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let wr = &mut *w;
        if !wr.inited {
            return Ok(());
        }
        if !wr.p.is_null() {
            let ost = PcontribOrderState::from_pad(wr.pad);
            if ost.dir_inited() {
                let (_, dir_pool, _, _) = flush::pcw_pools_fields(wr.p);
                sift_scpool_close(dir_pool.cast());
            }
            sift_f2a_pcw_pools_close(wr.p)?;
        }
        if !wr.own_cx.is_null() {
            sift_f2a_mcxt_delete(wr.own_cx);
        }
        *w = sift_pg_base::zero::FromZeros::new_zeroed();
        Ok(())
    }
}
pub unsafe fn sift_pcw_abort(w: &mut SiftPartContribWriterC) {
    unsafe {
        let wr = &*w;
        if wr.inited && !wr.p.is_null() {
            sift_f2a_pcw_pools_abort(&mut *wr.p.cast());
        }
    }
}
unsafe fn pcw_push_entry(
    wr: &mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    off: u64,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let e = SiftScopePartContribEntryC { key_ord, cube_len: len, part_id, cube_off: off };
        let (mut blob_pool, mut dir_pool, mut entry_sort) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let mut sort_budget = ptr::null_mut();
        sift_f2a_phase_visit_pcontrib(5);
        sift_f2a_pcw_pools_fields(&mut *wr.p.cast(), &mut blob_pool, &mut dir_pool, &mut entry_sort, &mut sort_budget);
        let esz = size_of::<SiftScopePartContribEntryC>() as u64;
        let mut ost = PcontribOrderState::from_pad(wr.pad);
        let pools_ptr = &mut *wr.p.cast::<crate::cube::abi::pg::RustPcwPools>();
        let prev = if ost.mode == sift_f2_cube::pcontrib_order::PCW_MODE_ORDERED && wr.nentries > 0 {
            Some((pools_ptr.last_key_ord, pools_ptr.last_part_id))
        } else {
            None
        };
        match ost.observe_push(prev, key_ord, part_id) {
            PcontribPushAction::AppendOrdered => {
                if !ost.dir_inited() {
                    sift_f2a_scpool_init(dir_pool, sift_pg_base::pg::context(wr.own_cx), wr.pool_inline)?;
                    sift_f2a_scpool_attach_budget(&mut *dir_pool.cast(), sort_budget);
                    ost.set_dir_inited(true);
                }
                (*dir_pool.cast::<crate::cube::abi::SiftScopePoolC>())
                    .append(record_bytes(core::slice::from_ref(&e)))?;
            }
            PcontribPushAction::SpillToSort => {
                if ost.dir_inited() {
                    (*dir_pool.cast::<crate::cube::abi::SiftScopePoolC>()).seal()?;
                    let dir_sec = sift_f2a_scpool_section(dir_pool.cast());
                    for i in 0..wr.nentries {
                        let old_e: SiftScopePartContribEntryC = dir_sec.read(u64::from(i) * esz)?;
                        sift_f2a_scsort_put(entry_sort, ptr::from_ref(&old_e).cast())?;
                    }
                    sift_scpool_close(dir_pool.cast());
                    ost.set_dir_inited(false);
                }
                sift_f2a_scsort_put(entry_sort, ptr::from_ref(&e).cast())?;
            }
            PcontribPushAction::PushToSort => {
                sift_f2a_scsort_put(entry_sort, ptr::from_ref(&e).cast())?;
            }
        }
        pools_ptr.last_key_ord = key_ord;
        pools_ptr.last_part_id = part_id;
        wr.pad = ost.to_pad();
        wr.nentries += 1;
        Ok(())
    }
}
unsafe fn append_contribution(
    w: &mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    len: u32,
    append: impl FnOnce(&mut dyn ScopeOut, u64) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    if len == 0 || part_id == 0 {
        return Ok(());
    }
    unsafe {
        let wr = &mut *w;
        let (raw, _, _, _) = flush::pcw_pools_fields(wr.p);
        let pool = &mut *raw.cast::<crate::cube::abi::SiftScopePoolC>();
        let off = pool.len;
        append(pool, u64::from(len))?;
        pcw_push_entry(wr, key_ord, part_id, off, len)
    }
}
pub unsafe fn sift_rs_f2a_pcw_add_bytes(
    w: &mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    bytes: *const c_char,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        append_contribution(w, key_ord, part_id, len, |pool, len| {
            pool.append(sift_pg_base::guard::opt_slice(bytes.cast(), len as usize))
        })
    }
}
pub unsafe fn sift_rs_f2a_pcw_copy_section(
    w: &mut SiftPartContribWriterC,
    key_ord: u32,
    part_id: u64,
    sec: Section<'_>,
    off: u64,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { append_contribution(w, key_ord, part_id, len, |pool, len| pool_take(pool, sec, off, len)) }
}
