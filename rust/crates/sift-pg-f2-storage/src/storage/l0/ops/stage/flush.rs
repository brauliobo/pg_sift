use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::consts::PART_LOCK_CHANGE;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch;
use crate::f2::storage::common::{err_from_buf, raw_slice, raw_slice_mut, scope_alloc, scope_free};
use crate::f2::storage::granule::part::write_abi::xid_is_normal;
use crate::f2::storage::l0::del::route_slab::{
    SiftR3DelRouteRangeArgs, sift_r3_del_route, sift_r3_del_route_finish, sift_r3_del_route_range,
};
use crate::f2::storage::l0::delvec::sift_r3_dv_alloc_scratch_cx;
use crate::f2::storage::l0::ops::hot::sift_r3_l0_lock_range;
use crate::f2::storage::l0::ops::stage::del::sift_r3_stage_del_index_reset;
use crate::f2::storage::l0::ops::{
    CStageDel, CStagePart, sift_r3_l0_manifest_lock_part_try, sift_r3_l0_manifest_route_try,
    sift_r3_l0_part_lock_release, st_dels, st_dels_disordered_mut, st_ndels_mut, st_routing_mut,
    st_spec,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete;
use crate::f2::storage::l0::uniq::{
    CRelFileLocator, sift_r3_uniq_cur_subxid, sift_r3_uniq_rel_locator, sift_r3_uniq_top_xact_cx,
};
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::del_route::SIFT_BULK_DEL_MIN;
use sift_f2_l0::l0_stage_algo::{stage_del_run_extent, stage_dels_lower_bound};
use sift_f2_l0::pend_del::{SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
use sift_pg_base::host_result;
sift_pg_base::pg_backend_local! {
    static UNCOMMITTED_LAYOUTS: RefCell<Vec<(CRelFileLocator, u32)>> = const { RefCell::new(Vec::new()) };
}
pub use crate::f2::storage::l0::ops::pg::stage::{
    sift_r3_sf_conflict_in_page_try, sift_r3_sf_del_flush_aux, sift_r3_sf_is_serializable,
    sift_r3_sf_register_layout_cbs_try,
};
use crate::storage::l0::ops::stage::flush_orch::{
    ScratchTopCx, flush_part_rust, note_orphans, sift_r3_sf_note_stage_flush,
    sift_r3_sf_on_stage_written_try, sift_r3_sf_release_rb_wide, write_stage_rust,
};
pub unsafe fn sift_r3_sf_layout_uncommitted(rel: *mut HostRel) -> bool {
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    UNCOMMITTED_LAYOUTS.with(|c| c.borrow().iter().any(|(l, _)| *l == loc))
}
pub unsafe extern "C" fn sift_r3_sf_layout_on_xact_end() {
    UNCOMMITTED_LAYOUTS.with(|c| c.borrow_mut().clear());
}
pub unsafe extern "C" fn sift_r3_sf_layout_on_subxact(
    is_commit: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    UNCOMMITTED_LAYOUTS.with(|c| {
        let mut v = c.borrow_mut();
        if !is_commit {
            v.retain(|&(_, sub)| sub < my_subid);
        } else {
            for (_, sub) in v.iter_mut() {
                if *sub == my_subid {
                    *sub = parent_subid;
                }
            }
        }
    });
}
pub unsafe fn sift_r3_stage_note_uncommitted_layout(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_sf_register_layout_cbs_try()?;
        let loc = sift_r3_uniq_rel_locator(rel);
        let sub = sift_r3_uniq_cur_subxid();
        UNCOMMITTED_LAYOUTS.with(|c| {
            let mut v = c.borrow_mut();
            if !v.iter().any(|&(l, s)| l == loc && s == sub) {
                v.push((loc, sub));
            }
        });
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_del_pages(
    st: *const sift_abi::HostTransactionStage,
    n_out: &mut c_int,
    out: &mut *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *n_out = 0;
        *out = ptr::null_mut();
        let ndels = (*st_ndels_mut(st.cast_mut())) as usize;
        if ndels == 0 || !sift_r3_sf_is_serializable() {
            return Ok(());
        }
        let dels = st_dels(st);
        let mut blks: Vec<u32> = (0..ndels)
            .map(|i| ((*dels.add(i)).tid >> 16) as u32)
            .collect();
        blks.sort_unstable();
        blks.dedup();
        let pages = scope_alloc(blks.len().max(1) * 4, false)?.cast::<u32>();
        sift_pg_base::guard::write_slice(pages, blks.as_ref());
        *n_out = blks.len() as i32;
        *out = pages;
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_conflict_in(
    rel: *mut HostRel,
    pages: *mut u32,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        for i in 0..n as usize {
            let rc = sift_r3_sf_conflict_in_page_try(rel, *pages.add(i), &mut eb);
            if rc != SiftStatus::Ok {
                if !pages.is_null() {
                    scope_free(pages);
                }
                return Err(err_from_buf(rc, &eb));
            }
        }
        if !pages.is_null() {
            scope_free(pages);
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_flush_deletes(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTransactionStage,
    at_end: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ndels = *st_ndels_mut(st);
        if ndels <= 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let sc = sift_r3_dv_alloc_scratch_cx(
            sift_r3_uniq_top_xact_cx(),
            c"sift stage deletes".as_ptr(),
            &mut eb,
        );
        if sc.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let caller = sift_r3_mcxt_switch(sc.cast());
        let res = (|| -> Result<(), sift_host::SiftError> {
            let n = ndels as usize;
            let v: *mut CStageDel = if at_end {
                st_dels(st)
            } else {
                let bytes = n * core::mem::size_of::<CStageDel>();
                let copy = scope_alloc(bytes, false)?.cast::<CStageDel>();
                ptr::copy_nonoverlapping(st_dels(st), copy, n);
                copy
            };
            let _ = crate::guard::run_ffi(ptr::null_mut(), || sift_rs_stage_sort_dels(v, ndels));
            let mut top_xid = 0u32;
            let rc_p =
                sift_r3_sf_del_flush_aux(if at_end { 1 } else { 0 }, st, 0, &mut top_xid, &mut eb);
            sift_pg_base::pg::error::check_status(rc_p, &eb)?;
            let spec = st_spec(st);
            let mut i: c_int = 0;
            while i < ndels {
                let mut key_ptr: *const u8 = (*v.add(i as usize))._head.as_ptr();
                let (mut part_id, mut r_lo, mut r_hi) =
                    (0u64, [0u8; SIFT_BOUND_BYTES], [0u8; SIFT_BOUND_BYTES]);
                host_result!(sift_r3_l0_manifest_route_try(
                    rel,
                    st_routing_mut(st),
                    key_ptr,
                    &mut part_id,
                    r_lo.as_mut_ptr(),
                    r_hi.as_mut_ptr()
                ))?;
                let (mut from, mut to, mut nupd) = (i, i, 0);
                let _ = crate::guard::run_ffi(ptr::null_mut(), || {
                    sift_rs_stage_find_del_run(SiftRsStageFindDelRunArgs {
                        dels: v,
                        n: ndels,
                        from_hint: i,
                        key_lo: r_lo.as_ptr(),
                        key_hi: r_hi.as_ptr(),
                        from_out: &mut from,
                        to_out: &mut to,
                        nupd_out: &mut nupd,
                    })
                });
                let nr = to - from + nupd;
                if nr >= SIFT_BULK_DEL_MIN as i32 {
                    let mut recs = ptr::null_mut();
                    let mut nrecs: c_int = 0;
                    sift_rs_stage_build_run_recs(SiftRsStageBuildRunRecsArgs {
                        dels: v,
                        from,
                        to,
                        nupdates: nupd,
                        at_end,
                        top_xid,
                        recs_out: &mut recs,
                        nrecs_out: &mut nrecs,
                    })?;
                    let mut ok = false;
                    let rc_d = sift_r3_del_route_range(SiftR3DelRouteRangeArgs {
                        rel,
                        part_id,
                        key_lo: r_lo.as_ptr(),
                        key_hi: r_hi.as_ptr(),
                        recs,
                        n: nrecs,
                        spec,
                        out_ok: &mut ok,
                        err: &mut eb,
                    });
                    scope_free(recs);
                    sift_pg_base::pg::error::check_status(rc_d, &eb)?;
                    if ok {
                        let _ = sift_r3_sf_del_flush_aux(
                            3,
                            st,
                            (to - i) as u64,
                            ptr::null_mut(),
                            &mut eb,
                        );
                        i = to;
                        continue;
                    }
                    let _ = sift_r3_sf_del_flush_aux(2, st, 0, ptr::null_mut(), &mut eb);
                    continue;
                }
                let mut e_buf = [0u64; 32];
                let mut locked = false;
                sift_r3_l0_lock_range(
                    rel,
                    part_id,
                    r_lo.as_ptr(),
                    r_hi.as_ptr(),
                    e_buf.as_mut_ptr().cast(),
                    &mut locked,
                )?;
                if !locked {
                    let _ = sift_r3_sf_del_flush_aux(2, st, 0, ptr::null_mut(), &mut eb);
                    let mut id = part_id;
                    let rc_lp = sift_r3_l0_manifest_lock_part_try(
                        rel,
                        &mut id,
                        &mut key_ptr,
                        e_buf.as_mut_ptr().cast(),
                        &mut eb,
                    );
                    sift_pg_base::pg::error::check_status(rc_lp, &eb)?;
                }
                let ep = e_buf.as_ptr().cast::<u8>();
                let (e_pid, e_lo, e_hi) = (*ep.cast::<u64>(), ep.add(8), ep.add(48));
                let (mut from2, mut to2, mut nupd2) = (i, i, 0);
                let _ = crate::guard::run_ffi(ptr::null_mut(), || {
                    sift_rs_stage_find_del_run(SiftRsStageFindDelRunArgs {
                        dels: v,
                        n: ndels,
                        from_hint: i,
                        key_lo: e_lo,
                        key_hi: e_hi,
                        from_out: &mut from2,
                        to_out: &mut to2,
                        nupd_out: &mut nupd2,
                    })
                });
                let mut recs = ptr::null_mut();
                let mut nrecs: c_int = 0;
                let rc_b = crate::guard::run_ffi(&mut eb, || {
                    sift_rs_stage_build_run_recs(SiftRsStageBuildRunRecsArgs {
                        dels: v,
                        from: from2,
                        to: to2,
                        nupdates: nupd2,
                        at_end,
                        top_xid,
                        recs_out: &mut recs,
                        nrecs_out: &mut nrecs,
                    })
                });
                if rc_b != SiftStatus::Ok {
                    sift_r3_l0_part_lock_release(rel, e_pid, PART_LOCK_CHANGE);
                    return Err(err_from_buf(rc_b, &eb));
                }
                let mut bslab = 0u32;
                let rc_dr = crate::guard::run_ffi(&mut eb, || {
                    sift_r3_del_route(rel, e_pid, e_lo, recs, nrecs, spec, &mut bslab)
                });
                sift_r3_l0_part_lock_release(rel, e_pid, PART_LOCK_CHANGE);
                scope_free(recs);
                sift_pg_base::pg::error::check_status(rc_dr, &eb)?;
                sift_r3_del_route_finish(rel, e_pid, e_lo, spec, bslab)?;
                let _ = sift_r3_sf_del_flush_aux(3, st, (to2 - i) as u64, ptr::null_mut(), &mut eb);
                i = to2;
            }
            Ok(())
        })();
        {
            let _ = sift_r3_mcxt_switch(caller);
            sift_r3_rb_ctx_delete(sc.cast());
        }
        res?;
        *st_ndels_mut(st) = 0;
        *st_dels_disordered_mut(st) = false;
        sift_r3_stage_del_index_reset(st)?;
        Ok(())
    }
}
pub unsafe fn sift_r3_stage_bulk_check(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTransactionStage,
    p: *mut CStagePart,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_sf_bulk_check_try(rel, st, p, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub unsafe fn sift_r3_stage_flush_rows(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTransactionStage,
    at_end: bool,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let rc = unsafe { sift_r3_sf_flush_rows_try(rel, st, at_end, &mut eb) };
    sift_pg_base::pg::error::check_status(rc, &eb)?;
    Ok(())
}
pub(crate) unsafe fn sift_rs_stage_sort_dels(
    dels: *mut CStageDel,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    let nu = n.max(0) as usize;
    let s = unsafe { raw_slice_mut(dels, nu) };
    let ordered = s
        .windows(2)
        .all(|w| (w[0]._head, w[0].tid) < (w[1]._head, w[1].tid));
    if !ordered {
        sift_host::sort::sort_unstable_by(&mut s[..], &mut |a, b| {
            a._head.cmp(&b._head).then_with(|| a.tid.cmp(&b.tid))
        });
    }
    Ok(())
}
pub(crate) struct SiftRsStageFindDelRunArgs {
    pub(crate) dels: *const CStageDel,
    pub(crate) n: c_int,
    pub(crate) from_hint: c_int,
    pub(crate) key_lo: *const u8,
    pub(crate) key_hi: *const u8,
    pub(crate) from_out: *mut c_int,
    pub(crate) to_out: *mut c_int,
    pub(crate) nupd_out: *mut c_int,
}
pub(crate) unsafe fn sift_rs_stage_find_del_run(
    SiftRsStageFindDelRunArgs {
        dels,
        n,
        from_hint,
        key_lo,
        key_hi,
        from_out,
        to_out,
        nupd_out,
    }: SiftRsStageFindDelRunArgs,
) -> Result<(), sift_host::SiftError> {
    let nu = n.max(0) as usize;
    let (ds, klo_s, khi_s) = unsafe {
        (
            raw_slice(dels, nu),
            raw_slice(key_lo, SIFT_BOUND_BYTES),
            raw_slice(key_hi, SIFT_BOUND_BYTES),
        )
    };
    let mut klo = [0u8; SIFT_BOUND_BYTES];
    let mut khi = [0u8; SIFT_BOUND_BYTES];
    klo.copy_from_slice(klo_s);
    khi.copy_from_slice(khi_s);
    let from = if from_hint < 0 {
        stage_dels_lower_bound(ds.len(), &klo, |i| ds[i]._head)
    } else {
        (from_hint as usize).min(ds.len())
    };
    let (to, nupd) = stage_del_run_extent(ds.len(), from, &klo, &khi, |i| {
        (ds[i]._head, ds[i].is_update)
    });
    unsafe {
        if let Some(p) = from_out.as_mut() {
            *p = from as i32;
        }
        if let Some(p) = to_out.as_mut() {
            *p = to as i32;
        }
        if let Some(p) = nupd_out.as_mut() {
            *p = nupd as i32;
        }
    }
    Ok(())
}
pub(crate) struct SiftRsStageBuildRunRecsArgs<'a0, 'a1> {
    pub(crate) dels: *const CStageDel,
    pub(crate) from: c_int,
    pub(crate) to: c_int,
    pub(crate) nupdates: c_int,
    pub(crate) at_end: bool,
    pub(crate) top_xid: u32,
    pub(crate) recs_out: &'a0 mut *mut CPendDelRec,
    pub(crate) nrecs_out: &'a1 mut c_int,
}
pub(crate) unsafe fn sift_rs_stage_build_run_recs(
    SiftRsStageBuildRunRecsArgs {
        dels,
        from,
        to,
        nupdates,
        at_end,
        top_xid,
        recs_out,
        nrecs_out,
    }: SiftRsStageBuildRunRecsArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    let f = from.max(0) as usize;
    let t = to.max(from).max(0) as usize;
    let cap = (t - f) + (nupdates.max(0) as usize);
    let buf =
        scope_alloc(cap.max(1) * core::mem::size_of::<CPendDelRec>(), false)?.cast::<CPendDelRec>();
    let (ds, dst) = unsafe { (raw_slice(dels, t), raw_slice_mut(buf, cap)) };
    let mut n = 0usize;
    for d in &ds[f..t] {
        dst[n] = CPendDelRec {
            tid: d.tid | if d.is_update { SIFT_PD_TID_UPDATED } else { 0 },
            xmax: if at_end && xid_is_normal(d.xmax) {
                top_xid
            } else {
                d.xmax
            },
            cmax: d.cmax,
        };
        n += 1;
        if d.is_update {
            dst[n] = CPendDelRec {
                tid: d.succ_tid | SIFT_PD_TID_SUCC,
                xmax: 0,
                cmax: 0,
            };
            n += 1;
        }
    }
    *recs_out = buf;
    *nrecs_out = n as i32;
    Ok(())
}
pub(crate) unsafe fn sift_r3_sf_bulk_check_try(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTransactionStage,
    p: *mut CStagePart,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::storage::l0::ops::stage::part::sift_r3_stage_renew_part;
    use crate::f2::storage::l0::ops::stage::{
        st_bulk_budget_mut, st_bulk_rows_mut, st_mem_bytes_mut, st_total_rows_mut,
    };
    use crate::f2::storage::l0::ops::{
        SIFT_L0_MOVED, rb_mem_bytes, rb_n, st_nparts_mut, st_parts_slot,
    };
    use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
    use crate::f2::storage::root::entry::sift_batch_flush_rows;
    let pr = unsafe { &*p };
    let pn = rb_n(pr.rb);
    let (bulk_rows, bulk_budget) = unsafe { (*st_bulk_rows_mut(st), *st_bulk_budget_mut(st)) };
    if pn == bulk_rows as i32 && pn > 0 {
        let per_row = (rb_mem_bytes(pr.rb) as u64) / (pn as u64);
        let next = sift_batch_flush_rows(bulk_budget, per_row);
        unsafe { *st_bulk_rows_mut(st) = bulk_rows.max(next) };
    }
    let (bulk_rows, st_mem) = unsafe { (*st_bulk_rows_mut(st), *st_mem_bytes_mut(st)) };
    if pn < bulk_rows as i32 && st_mem < bulk_budget {
        return SiftStatus::Ok;
    }
    let mut victim = p;
    if pn < bulk_rows as i32 {
        let (np, parts) = unsafe { (*st_nparts_mut(st), *st_parts_slot(st)) };
        let mut best_mem = rb_mem_bytes(unsafe { (*victim).rb });
        for i in 0..np.max(0) as usize {
            let cand = unsafe { parts.add(i) };
            let cm = rb_mem_bytes(unsafe { (*cand).rb });
            if cm > best_mem {
                victim = cand;
                best_mem = cm;
            }
        }
    }
    let written = {
        let top_cx = sift_r3_uniq_top_xact_cx();
        let _sc =
            match unsafe { ScratchTopCx::enter(top_cx, c"sift stage bulk flush".as_ptr(), err) } {
                Ok(s) => s,
                Err(rc) => return rc,
            };
        match unsafe { flush_part_rust(rel, st, victim, None, err) } {
            Ok(done) => done != SIFT_L0_MOVED,
            Err(rc) => {
                unsafe { sift_r3_sf_release_rb_wide(rel, (*victim).rb) };
                note_orphans(rel);
                return rc;
            }
        }
    };
    if written {
        let rc = unsafe { crate::guard::run_ffi(err, || sift_r3_stage_renew_part(st, victim)) };
        sift_pg_base::try_status!(rc);
        let rc = unsafe { sift_r3_sf_on_stage_written_try(rel, err) };
        sift_pg_base::try_status!(rc);
    } else {
        sift_pg_base::try_status!(unsafe { sift_r3_sf_flush_rows_try(rel, st, false, err) });
    }
    if unsafe { *st_total_rows_mut(st) } == 0 {
        let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
        unsafe { sift_uniq_shm_release(&loc) };
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_r3_sf_flush_rows_try(
    rel: *mut HostRel,
    st: *mut sift_abi::HostTransactionStage,
    at_end: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        use crate::f2::consts::SIFT_STAGE_FLUSH;
        use crate::f2::storage::l0::ops::st_nparts_mut;
        use crate::f2::storage::l0::ops::stage::{
            sift_r3_stg_cdi_changed, sift_r3_stg_host_event_try, st_host_stage,
        };
        const SIFT_STAGE_FLUSH_AT_END: c_int = 2;
        let any = *st_nparts_mut(st) > 0 || *st_ndels_mut(st) > 0;
        sift_r3_sf_note_stage_flush(any);
        let flush_once = |eb: *mut SiftErrBuf| -> SiftStatus {
            let top_cx = sift_r3_uniq_top_xact_cx();
            let _sc = match ScratchTopCx::enter(top_cx, c"sift stage flush".as_ptr(), eb) {
                Ok(s) => s,
                Err(rc) => return rc,
            };
            if let Err(rc) = write_stage_rust(rel, st, at_end, eb) {
                return rc;
            }
            sift_r3_stg_cdi_changed(st);
            SiftStatus::Ok
        };
        sift_pg_base::try_status!(flush_once(err));
        if !st_host_stage(st).is_null() {
            let ev = if at_end {
                SIFT_STAGE_FLUSH_AT_END
            } else {
                SIFT_STAGE_FLUSH as i32
            };
            let rc = sift_r3_stg_host_event_try(rel, st, ev, 0, 0, &mut *err);
            sift_pg_base::try_status!(rc);
            if *st_nparts_mut(st) > 0 {
                sift_pg_base::try_status!(flush_once(err));
            }
        }
        sift_r3_sf_on_stage_written_try(rel, &mut *err)
    }
}
pub(crate) unsafe fn disarm_wide(
    rb_raw: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    r0: c_int,
    r1: c_int,
) {
    use crate::f2::storage::abi::structs::CSiftRowBuf;
    use sift_abi::col::{SIFT_COLTAG_NONE, SIFT_COLTAG_WIDE_BLOB};
    if rb_raw.is_null() {
        return;
    }
    let rb = unsafe { &*rb_raw.cast::<CSiftRowBuf>() };
    if rb.tag.is_null() {
        return;
    }
    let ncols = rb.ncols.max(0) as usize;
    let lo = r0.max(0) as usize;
    let hi = r1.min(rb.n).max(0) as usize;
    for c in 0..ncols {
        if !rb.parent.is_null() && unsafe { *rb.parent.add(c) } >= 0 {
            continue;
        }
        let tc = unsafe { *rb.tag.add(c) };
        if tc.is_null() {
            continue;
        }
        let xpc = if !rb.xpay.is_null() {
            unsafe { *rb.xpay.add(c) }
        } else {
            core::ptr::null_mut()
        };
        let xlc = if !rb.xplen.is_null() {
            unsafe { *rb.xplen.add(c) }
        } else {
            core::ptr::null_mut()
        };
        for r in lo..hi {
            if unsafe { *tc.add(r) } == SIFT_COLTAG_WIDE_BLOB {
                unsafe {
                    *tc.add(r) = SIFT_COLTAG_NONE;
                    if !xpc.is_null() {
                        *xpc.add(r) = core::ptr::null_mut();
                    }
                    if !xlc.is_null() {
                        *xlc.add(r) = 0;
                    }
                }
            }
        }
    }
}
