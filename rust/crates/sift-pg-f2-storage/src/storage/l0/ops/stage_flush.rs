//! Live C-ABI cutover replacing `src/col/f2/l0/stage_flush.c`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::del_route::SIFT_BULK_DEL_MIN;
use sift_f2_l0::l0_stage_algo::{stage_del_run_extent, stage_dels_lower_bound};
use sift_f2_l0::pend_del::{SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;

use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch;
use crate::f2::storage::common::{err_from_buf, raw_slice, raw_slice_mut, scope_alloc, scope_free};
use crate::f2::storage::granule::part::write_abi::xid_is_normal;
use crate::f2::storage::l0::del_ops::route_slab::{
    sift_r3_del_route, sift_r3_del_route_finish, sift_r3_del_route_range,
};
use crate::f2::storage::l0::delvec::sift_r3_dv_alloc_scratch_cx;
use crate::f2::storage::l0::ops::hot::sift_r3_l0_lock_range;
use crate::f2::storage::l0::ops::stage_del::sift_r3_stage_del_index_reset;
use crate::f2::storage::l0::ops::{
    CStageDel, CStagePart, sift_r3_l0_manifest_lock_part_try, sift_r3_l0_manifest_route_try,
    sift_r3_l0_part_lock_release, st_dels, st_dels_disordered_mut, st_ndels_mut, st_routing_mut,
    st_spec,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete;
use crate::f2::storage::l0::uniq::{
    CRelFileLocator, sift_r3_uniq_cur_subxid, sift_r3_uniq_rel_locator, sift_r3_uniq_top_xact_cx,
};

use crate::f2::storage::abi::consts::PART_LOCK_CHANGE;

thread_local! {
    static UNCOMMITTED_LAYOUTS: RefCell<Vec<(CRelFileLocator, u32)>> = const { RefCell::new(Vec::new()) };
}

use super::stage_flush_orch::{
    ScratchTopCx, flush_part_rust, note_orphans, sift_r3_sf_note_stage_flush,
    sift_r3_sf_on_stage_written_try, sift_r3_sf_release_rb_wide, write_stage_rust,
};

pub use crate::f2::storage::l0::ops::pg_stage::{
    sift_r3_sf_conflict_in_page_try, sift_r3_sf_del_flush_aux, sift_r3_sf_is_serializable,
    sift_r3_sf_register_layout_cbs_try,
};

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_sf_layout_uncommitted(rel: *mut c_void) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    UNCOMMITTED_LAYOUTS.with(|c| c.borrow().iter().any(|(l, _)| *l == loc))
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_sf_layout_on_xact_end() {
    UNCOMMITTED_LAYOUTS.with(|c| c.borrow_mut().clear());
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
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

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_note_uncommitted_layout(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_sf_register_layout_cbs_try(&mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let sub = unsafe { sift_r3_uniq_cur_subxid() };
        UNCOMMITTED_LAYOUTS.with(|c| {
            let mut v = c.borrow_mut();
            if !v.iter().any(|&(l, s)| l == loc && s == sub) {
                v.push((loc, sub));
            }
        });
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_del_pages(
    st: *const c_void,
    n_out: *mut c_int,
    out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *n_out = 0;
            *out = ptr::null_mut();
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ndels = unsafe { *st_ndels_mut(st.cast_mut()) } as usize;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if ndels == 0 || !unsafe { sift_r3_sf_is_serializable() } {
            return Ok(());
        }
        let dels = st_dels(st);
        let mut blks: Vec<u32> = (0..ndels)
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            .map(|i| (unsafe { (*dels.add(i)).tid } >> 16) as u32)
            .collect();
        blks.sort_unstable();
        blks.dedup();
        let pages = scope_alloc(blks.len().max(1) * 4, false)?.cast::<u32>();
        if !blks.is_empty() {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(blks.as_ptr(), pages, blks.len()) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *n_out = blks.len() as c_int;
            *out = pages;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_conflict_in(
    rel: *mut c_void,
    pages: *mut u32,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..n as usize {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_sf_conflict_in_page_try(rel, *pages.add(i), &mut eb) };
            if rc != SiftStatus::Ok {
                if !pages.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { scope_free(pages.cast()) };
                }
                return Err(err_from_buf(rc, &eb));
            }
        }
        if !pages.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(pages.cast()) };
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_flush_deletes(
    rel: *mut c_void,
    st: *mut c_void,
    at_end: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: reads `st->ndels`.
        let ndels = unsafe { *st_ndels_mut(st) };
        if ndels <= 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates scratch context under `TopTransactionContext`.
        let sc = unsafe {
            sift_r3_dv_alloc_scratch_cx(
                sift_r3_uniq_top_xact_cx(),
                c"sift stage deletes".as_ptr(),
                &mut eb,
            )
        };
        if sc.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        // SAFETY: switches into `sc`, always restored after closure.
        let caller = unsafe { sift_r3_mcxt_switch(sc) };
        let res = (|| -> Result<(), sift_host::SiftError> {
            let n = ndels as usize;
            let v: *mut CStageDel = if at_end {
                st_dels(st)
            } else {
                let bytes = n * core::mem::size_of::<CStageDel>();
                let copy = scope_alloc(bytes, false)?.cast::<CStageDel>();
                // SAFETY: copies `n` `CStageDel` entries into scratch context.
                unsafe { ptr::copy_nonoverlapping(st_dels(st), copy, n) };
                copy
            };
            // SAFETY: sorts `v[..n]` in place via Rust `sift_rs_stage_sort_dels`.
            let _ = unsafe { sift_rs_stage_sort_dels(v, ndels, ptr::null_mut()) };
            let mut top_xid = 0u32;
            // SAFETY: records phase visit and gets top xid if `at_end`.
            let rc_p = unsafe {
                sift_r3_sf_del_flush_aux(if at_end { 1 } else { 0 }, st, 0, &mut top_xid, &mut eb)
            };
            if rc_p != SiftStatus::Ok {
                return Err(err_from_buf(rc_p, &eb));
            }
            let spec = st_spec(st);
            let mut i: c_int = 0;
            while i < ndels {
                // SAFETY: `v[i]` is within `0..ndels`; `key` sits at byte offset 0 (`_head`).
                let mut key_ptr: *const u8 = unsafe { (*v.add(i as usize))._head.as_ptr() };
                let (mut part_id, mut r_lo, mut r_hi) =
                    (0u64, [0u8; SIFT_BOUND_BYTES], [0u8; SIFT_BOUND_BYTES]);
                crate::guard::host_try(|eb_r| {
                    // SAFETY: routes `key_ptr` via manifest router.
                    unsafe {
                        sift_r3_l0_manifest_route_try(
                            rel,
                            st_routing_mut(st),
                            key_ptr,
                            &mut part_id,
                            r_lo.as_mut_ptr(),
                            r_hi.as_mut_ptr(),
                            eb_r,
                        )
                    }
                })?;
                let (mut from, mut to, mut nupd) = (i, i, 0);
                // SAFETY: finds delete run within `[r_lo, r_hi)`.
                let _ = unsafe {
                    sift_rs_stage_find_del_run(
                        v,
                        ndels,
                        i,
                        r_lo.as_ptr(),
                        r_hi.as_ptr(),
                        &mut from,
                        &mut to,
                        &mut nupd,
                        ptr::null_mut(),
                    )
                };
                let nr = to - from + nupd;
                if nr >= SIFT_BULK_DEL_MIN as c_int {
                    let mut recs: *mut CPendDelRec = ptr::null_mut();
                    let mut nrecs: c_int = 0;
                    // SAFETY: builds `SiftPendDelRec` array in scratch context.
                    let rc_b = unsafe {
                        sift_rs_stage_build_run_recs(
                            v, from, to, nupd, at_end, top_xid, &mut recs, &mut nrecs, &mut eb,
                        )
                    };
                    if rc_b != SiftStatus::Ok {
                        return Err(err_from_buf(rc_b, &eb));
                    }
                    let mut ok = false;
                    // SAFETY: routes bulk deletes via Rust `sift_r3_del_route_range`.
                    let rc_d = unsafe {
                        sift_r3_del_route_range(
                            rel,
                            part_id,
                            r_lo.as_ptr(),
                            r_hi.as_ptr(),
                            recs,
                            nrecs,
                            spec,
                            &mut ok,
                            &mut eb,
                        )
                    };
                    // SAFETY: frees `recs`.
                    unsafe { scope_free(recs.cast()) };
                    if rc_d != SiftStatus::Ok {
                        return Err(err_from_buf(rc_d, &eb));
                    }
                    if ok {
                        // SAFETY: increments `sift_route_stats.deletes`.
                        let _ = unsafe {
                            sift_r3_sf_del_flush_aux(
                                3,
                                st,
                                (to - i) as u64,
                                ptr::null_mut(),
                                &mut eb,
                            )
                        };
                        i = to;
                        continue;
                    }
                    // SAFETY: resets manifest route cache.
                    let _ = unsafe { sift_r3_sf_del_flush_aux(2, st, 0, ptr::null_mut(), &mut eb) };
                    continue;
                }
                let mut e_buf = [0u64; 32];
                let mut locked = false;
                // SAFETY: locks partition range via Rust `sift_r3_l0_lock_range`.
                let rc_l = unsafe {
                    sift_r3_l0_lock_range(
                        rel,
                        part_id,
                        r_lo.as_ptr(),
                        r_hi.as_ptr(),
                        e_buf.as_mut_ptr().cast(),
                        &mut locked,
                        &mut eb,
                    )
                };
                if rc_l != SiftStatus::Ok {
                    return Err(err_from_buf(rc_l, &eb));
                }
                if !locked {
                    // SAFETY: resets manifest route cache before locking part by key.
                    let _ = unsafe { sift_r3_sf_del_flush_aux(2, st, 0, ptr::null_mut(), &mut eb) };
                    let mut id = part_id;
                    // SAFETY: locks partition by `key_ptr`.
                    let rc_lp = unsafe {
                        sift_r3_l0_manifest_lock_part_try(
                            rel,
                            &mut id,
                            &mut key_ptr,
                            e_buf.as_mut_ptr().cast(),
                            &mut eb,
                        )
                    };
                    if rc_lp != SiftStatus::Ok {
                        return Err(err_from_buf(rc_lp, &eb));
                    }
                }
                // SiftPartitionEntry layout: part_id at 0 (u64), key_lo at 8 ([u8;40]), key_hi at 48 ([u8;40]).
                let ep = e_buf.as_ptr().cast::<u8>();
                // SAFETY: reads locked entry's `part_id`, `key_lo`, `key_hi`.
                let (e_pid, e_lo, e_hi) = unsafe { (*ep.cast::<u64>(), ep.add(8), ep.add(48)) };
                let (mut from2, mut to2, mut nupd2) = (i, i, 0);
                // SAFETY: recomputes run within locked entry bounds.
                let _ = unsafe {
                    sift_rs_stage_find_del_run(
                        v,
                        ndels,
                        i,
                        e_lo,
                        e_hi,
                        &mut from2,
                        &mut to2,
                        &mut nupd2,
                        ptr::null_mut(),
                    )
                };
                let mut recs: *mut CPendDelRec = ptr::null_mut();
                let mut nrecs: c_int = 0;
                // SAFETY: builds `SiftPendDelRec` array.
                let rc_b = unsafe {
                    sift_rs_stage_build_run_recs(
                        v, from2, to2, nupd2, at_end, top_xid, &mut recs, &mut nrecs, &mut eb,
                    )
                };
                if rc_b != SiftStatus::Ok {
                    // SAFETY: releases partition lock on error.
                    unsafe { sift_r3_l0_part_lock_release(rel, e_pid, PART_LOCK_CHANGE) };
                    return Err(err_from_buf(rc_b, &eb));
                }
                let mut bslab = 0u32;
                // SAFETY: routes deletes under partition lock via Rust `sift_r3_del_route`.
                let rc_dr = unsafe {
                    sift_r3_del_route(rel, e_pid, e_lo, recs, nrecs, spec, &mut bslab, &mut eb)
                };
                // SAFETY: releases partition lock unconditionally and frees `recs`.
                unsafe {
                    sift_r3_l0_part_lock_release(rel, e_pid, PART_LOCK_CHANGE);
                    scope_free(recs.cast());
                }
                if rc_dr != SiftStatus::Ok {
                    return Err(err_from_buf(rc_dr, &eb));
                }
                // SAFETY: finishes delete routing via Rust `sift_r3_del_route_finish`.
                let rc_f =
                    unsafe { sift_r3_del_route_finish(rel, e_pid, e_lo, spec, bslab, &mut eb) };
                if rc_f != SiftStatus::Ok {
                    return Err(err_from_buf(rc_f, &eb));
                }
                // SAFETY: increments `sift_route_stats.deletes`.
                let _ = unsafe {
                    sift_r3_sf_del_flush_aux(3, st, (to2 - i) as u64, ptr::null_mut(), &mut eb)
                };
                i = to2;
            }
            Ok(())
        })();
        // SAFETY: always restores caller context and deletes scratch context.
        unsafe {
            let _ = sift_r3_mcxt_switch(caller);
            sift_r3_rb_ctx_delete(sc);
        }
        res?;
        // SAFETY: clears staged deletes and resets delete hash index.
        unsafe {
            *st_ndels_mut(st) = 0;
            *st_dels_disordered_mut(st) = false;
            let rc_r = sift_r3_stage_del_index_reset(st, &mut eb);
            if rc_r != SiftStatus::Ok {
                return Err(err_from_buf(rc_r, &eb));
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_bulk_check(
    rel: *mut c_void,
    st: *mut c_void,
    p: *mut CStagePart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_sf_bulk_check_try(rel, st, p, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_flush_rows(
    rel: *mut c_void,
    st: *mut c_void,
    at_end: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_sf_flush_rows_try(rel, st, at_end, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_rs_stage_sort_dels(
    dels: *mut CStageDel,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let nu = n.max(0) as usize;
        let s = unsafe { raw_slice_mut(dels, nu) };
        let ordered = s
            .windows(2)
            .all(|w| (w[0]._head, w[0].tid) < (w[1]._head, w[1].tid));
        if !ordered {
            s.sort_unstable_by(|a, b| a._head.cmp(&b._head).then_with(|| a.tid.cmp(&b.tid)));
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_rs_stage_find_del_run(
    dels: *const CStageDel,
    n: c_int,
    from_hint: c_int,
    key_lo: *const u8,
    key_hi: *const u8,
    from_out: *mut c_int,
    to_out: *mut c_int,
    nupd_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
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
                *p = from as c_int;
            }
            if let Some(p) = to_out.as_mut() {
                *p = to as c_int;
            }
            if let Some(p) = nupd_out.as_mut() {
                *p = nupd as c_int;
            }
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn sift_rs_stage_build_run_recs(
    dels: *const CStageDel,
    from: c_int,
    to: c_int,
    nupdates: c_int,
    at_end: bool,
    top_xid: u32,
    recs_out: *mut *mut CPendDelRec,
    nrecs_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let f = from.max(0) as usize;
        let t = to.max(from).max(0) as usize;
        let cap = (t - f) + (nupdates.max(0) as usize);
        let buf = scope_alloc(cap.max(1) * core::mem::size_of::<CPendDelRec>(), false)?
            .cast::<CPendDelRec>();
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
        unsafe {
            *recs_out = buf;
            *nrecs_out = n as c_int;
        }
        Ok(())
    })
}

pub(crate) unsafe fn sift_r3_sf_bulk_check_try(
    rel: *mut c_void,
    st: *mut c_void,
    p: *mut CStagePart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::storage::l0::ops::stage::{
        st_bulk_budget_mut, st_bulk_rows_mut, st_mem_bytes_mut, st_total_rows_mut,
    };
    use crate::f2::storage::l0::ops::stage_part::sift_r3_stage_renew_part;
    use crate::f2::storage::l0::ops::{
        SIFT_L0_MOVED, rb_mem_bytes, rb_n, st_nparts_mut, st_parts_slot,
    };
    use crate::f2::storage::l0::uniq::shm::sift_uniq_shm_release;
    use crate::f2::storage::root::entry::sift_batch_flush_rows;

    let pr = unsafe { &*p };
    let pn = rb_n(pr.rb);
    let bulk_rows = unsafe { *st_bulk_rows_mut(st) };
    let bulk_budget = unsafe { *st_bulk_budget_mut(st) };
    if pn == bulk_rows as c_int && pn > 0 {
        let per_row = (rb_mem_bytes(pr.rb) as u64) / (pn as u64);
        let next = sift_batch_flush_rows(bulk_budget, per_row);
        unsafe { *st_bulk_rows_mut(st) = bulk_rows.max(next) };
    }
    let bulk_rows = unsafe { *st_bulk_rows_mut(st) };
    let st_mem = unsafe { *st_mem_bytes_mut(st) };
    if pn < bulk_rows as c_int && st_mem < bulk_budget {
        return SiftStatus::Ok;
    }
    let mut victim = p;
    if pn < bulk_rows as c_int {
        let np = unsafe { *st_nparts_mut(st) };
        let parts = unsafe { *st_parts_slot(st) };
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
        let top_cx = unsafe { sift_r3_uniq_top_xact_cx() };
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
        let rc = unsafe { sift_r3_stage_renew_part(st, victim, err) };
        if rc != SiftStatus::Ok {
            return rc;
        }
        let rc = unsafe { sift_r3_sf_on_stage_written_try(rel, err) };
        if rc != SiftStatus::Ok {
            return rc;
        }
    } else {
        let rc = unsafe { sift_r3_sf_flush_rows_try(rel, st, false, err) };
        if rc != SiftStatus::Ok {
            return rc;
        }
    }
    if unsafe { *st_total_rows_mut(st) } == 0 {
        let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
        unsafe { sift_uniq_shm_release(&loc) };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_sf_flush_rows_try(
    rel: *mut c_void,
    st: *mut c_void,
    at_end: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::storage::l0::ops::st_nparts_mut;
    use crate::f2::storage::l0::ops::stage::{
        sift_r3_stg_cdi_changed, sift_r3_stg_host_event_try, st_host_stage,
    };

    use crate::f2::consts::SIFT_STAGE_FLUSH;
    const SIFT_STAGE_FLUSH_AT_END: c_int = 2;

    let any = unsafe { *st_nparts_mut(st) > 0 || *st_ndels_mut(st) > 0 };
    unsafe { sift_r3_sf_note_stage_flush(any) };
    let flush_once = |eb: *mut SiftErrBuf| -> SiftStatus {
        let top_cx = unsafe { sift_r3_uniq_top_xact_cx() };
        let _sc = match unsafe { ScratchTopCx::enter(top_cx, c"sift stage flush".as_ptr(), eb) } {
            Ok(s) => s,
            Err(rc) => return rc,
        };
        if let Err(rc) = unsafe { write_stage_rust(rel, st, at_end, eb) } {
            return rc;
        }
        unsafe { sift_r3_stg_cdi_changed(st) };
        SiftStatus::Ok
    };
    let rc = flush_once(err);
    if rc != SiftStatus::Ok {
        return rc;
    }
    if !st_host_stage(st).is_null() {
        let ev = if at_end {
            SIFT_STAGE_FLUSH_AT_END
        } else {
            SIFT_STAGE_FLUSH as i32
        };
        let rc = unsafe { sift_r3_stg_host_event_try(rel, st, ev, 0, 0, err) };
        if rc != SiftStatus::Ok {
            return rc;
        }
        if unsafe { *st_nparts_mut(st) } > 0 {
            let rc = flush_once(err);
            if rc != SiftStatus::Ok {
                return rc;
            }
        }
    }
    unsafe { sift_r3_sf_on_stage_written_try(rel, err) }
}

pub(super) unsafe fn disarm_wide(rb_raw: *mut c_void, r0: c_int, r1: c_int) {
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
