use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::init_srf;
use crate::col::pg_prim::{sift_cpg_dir_free, sift_cpg_srf_put};
use crate::core::xstamp::SiftXStampC;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use crate::maint::fold_hooks::fold_dead_cb_rs;
use crate::maint::inspect_orch::ExtRowC;
use crate::maint::maintenance_hooks::{
    DirMutArg, ExtRowsC, NetStepC, SpaceC, WorkerStepArg, col_net_write_rs, maint_adopt_switch_rs,
    maint_refill_switch_rs, maint_set_roots_rs, maint_stamp_settled_rs, run_worker_body_rs,
};
use crate::maint::merge::hooks::{maint_buffer_request_rs, mrg_mostly_dead_rs};
use crate::seg::core_exports::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::store::eng::{SIFT_SEG_XPENDING, SIFT_SEG_XSTAMP};
use crate::track::orphan_queue::still_orphan_rs;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::CallArgs;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
#[inline]
pub(crate) const fn pg_sqlstate(code: &[u8; 5]) -> i64 {
    crate::store::host::make_sqlstate(*code) as i64
}
pub unsafe extern "C" fn sift_rs_b2_cb_void(id: u32, a: *mut c_void, b: *mut c_void, c: *mut c_void, u0: u64, u1: u64) {
    unsafe {
        match id {
            0 => {
                let arg = &*c.cast::<DirMutArg>();
                pg_global::result(|| {
                    let dir = sift_pg_base::pg::borrow::PgRef::from_raw(b)
                        .ok_or_else(|| sift_host::SiftError::invariant("missing dir"))?;
                    match arg.kind {
                        0 => maint_adopt_switch_rs(dir, &*arg.data.cast()),
                        1 => {
                            maint_stamp_settled_rs(dir, &*arg.data.cast());
                            Ok(())
                        }
                        2 => {
                            let meta = sift_pg_base::pg::borrow::PgRef::from_raw(a)
                                .ok_or_else(|| sift_host::SiftError::invariant("missing meta"))?;
                            maint_refill_switch_rs(meta, dir, &*arg.data.cast())
                        }
                        _ => {
                            maint_set_roots_rs(dir, &*arg.data.cast());
                            Ok(())
                        }
                    }
                });
            }
            1 => {
                sift_pg_base::pg::frame::pg_result(a.cast(), || {
                    let st = &mut *c.cast::<NetStepC>();
                    let cur = crate::col::pg_prim::sift_cpg_mcxt_current();
                    let seg = crate::common::host_out(ptr::null_mut(), |out, eb| {
                        sift_rs_cseg_open(&*a.cast(), st.entry, &*cur, out, eb)
                    })?;
                    let mut ne: c_int = 0;
                    let wt = sift_pg_base::pg::borrow::PgRef::from_raw(b)
                        .ok_or_else(|| sift_host::SiftError::invariant("missing write transaction"))?;
                    let res = col_net_write_rs(
                        wt,
                        crate::seg::segment::Segment::from_ref(&*seg),
                        &*st.entry,
                        &mut *st.net,
                        &mut ne,
                    );
                    let written = match res {
                        Ok(w) => w,
                        Err(e) => {
                            let _ = sift_pg_base::host_result!(sift_rs_cseg_close(seg));
                            return Err(e);
                        }
                    };
                    st.written = written;
                    if written == 0 {
                        let _ = sift_pg_base::host_result!(sift_rs_cseg_close(seg));
                        let msg = std::ffi::CString::new(format!(
                            "the net pre-aggregates need {ne} extents, the header holds 500"
                        ))
                        .unwrap_or_default();
                        return pg::run(|eb| {
                            pg::raw::report(
                                21,
                                pg_sqlstate(b"54000"),
                                msg.as_ptr().cast(),
                                core::ptr::null_mut(),
                                c"Merge the segments first (sift.col_merge) so that the segment is written in fewer extents."
                                    .as_ptr()
                                    .cast(),
                                eb,
                            )
                        });
                    }
                    sift_pg_base::host_result!(sift_rs_cseg_close(seg))
                });
            }
            _ => {
                pg_global::result(|| {
                    let name_slot = sift_pg_base::pg::borrow::PgRef::from_raw(c)
                        .ok_or_else(|| sift_host::SiftError::invariant("missing name slot"))?;
                    run_worker_body_rs(
                        a.cast::<WorkerStepArg>().as_mut(),
                        &*b.cast(),
                        name_slot,
                        u0 as u32,
                        u1 as c_int,
                    )
                });
            }
        }
    }
}
pub unsafe extern "C" fn sift_rs_b2_cb_u64(
    id: u32,
    a: *mut c_void,
    b: *const c_void,
    i0: i64,
    u0: u64,
    _c: *mut c_void,
) -> u64 {
    unsafe {
        match id {
            0 => u64::from(pg_result_out(a.cast(), false, |o| {
                *o = mrg_mostly_dead_rs(&*a.cast(), &*b.cast())?;
                Ok(())
            })),
            1 => {
                let mut o = false;
                sift_pg_base::pg::frame::pg_result(a.cast(), || {
                    crate::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx(&*a.cast()).map(|due| o = due)
                });
                u64::from(o)
            }
            2 => {
                let mut o = false;
                sift_pg_base::pg::frame::pg_result(a.cast(), || {
                    crate::maint::fold::sift_rs_col_fold_due(&*a.cast()).map(|due| o = due)
                });
                u64::from(o)
            }
            _ => u64::from(pg_global::result_out(false, |o| {
                *o = still_orphan_rs(i0 as u32, u0 as u32)?;
                Ok(())
            })),
        }
    }
}
pub unsafe extern "C" fn sift_rs_b2_ext_cb(a: *mut c_void, w: *const c_char, g: u64, s: u32, nb: u64, p: bool) {
    unsafe {
        let r = &mut *a.cast::<ExtRowsC>();
        if r.n == r.max {
            r.max = (r.max * 2).max(256);
            let bytes = (r.max as usize) * core::mem::size_of::<ExtRowC>();
            pg_global::result(|| {
                let mut eb = SiftErrBuf::default();
                let nr = sift_pg_agg_exec::sift_host_realloc_huge(r.row.cast(), bytes, &mut eb);
                if nr.is_null() {
                    return Err(sift_pg_base::guard::err_from_buf(sift_abi::SiftStatus::ErrOom, &eb));
                }
                r.row = nr.cast();
                Ok(())
            });
        }
        *r.row.add(r.n as usize) =
            ExtRowC { what: w, seg_gen: g, start: s, _pad0: 0, nblocks: nb, pending: p, _pad1: [0; 7] };
        r.n += 1;
    }
}
pub unsafe extern "C" fn sift_rs_b2_tally_cb(a: *mut c_void, w: *const c_char, g: u64, s: u32, nb: u64, p: bool) {
    unsafe {
        let t = &mut *a.cast::<SpaceC>();
        let is_free = !w.is_null() && core::ffi::CStr::from_ptr(w).to_bytes() == b"free extent";
        if is_free {
            if p {
                t.pending += nb as i64;
            } else {
                t.reusable += nb as i64;
            }
            t.extents += 1;
            t.largest = t.largest.max(nb as i64);
            return;
        }
        t.used += nb as i64;
        if u64::from(s) + nb > t.tail_end {
            t.tail_end = u64::from(s) + nb;
            t.tail_what = w;
            t.tail_gen = g;
        }
    }
}
pub unsafe extern "C" fn sift_rs_b2_fold_dead_cb(tid: *mut sift_abi::ffi::CItemPointerData, arg: *mut c_void) -> bool {
    unsafe { fold_dead_cb_rs(&*tid, &*arg.cast()) }
}
pub unsafe extern "C" fn sift_rs_b2_mops_bd_wbuf(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    cb: unsafe extern "C" fn(*mut sift_abi::ffi::CItemPointerData, *mut c_void) -> bool,
    st: *mut c_void,
    res: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            if pg::test_mutant() {
                return SiftStatus::Ok;
            }
            crate::guard::run_ffi(eb, || {
                crate::wbuf::lookup::sift_rs_cwbuf_bulkdelete(
                    &*index,
                    &*e.cast(),
                    crate::bm25::bm25::DeadRows(cb, st),
                    res.cast::<sift_abi::handles::SiftAggScanStats>().as_ref(),
                )
                .map(|_| ())
            })
        });
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_bd_imm(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    cb: unsafe extern "C" fn(*mut sift_abi::ffi::CItemPointerData, *mut c_void) -> bool,
    st: *mut c_void,
    res: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            if pg::test_mutant() {
                return SiftStatus::Ok;
            }
            let (status, cxc) = pg::raw::maint_segment_cx(eb);
            if status != SiftStatus::Ok {
                return status;
            }
            let (scx, mut seg) = (cxc as *mut sift_abi::HostMemCtx, ptr::null_mut());
            let s = sift_rs_cseg_open(&*index, e, &*scx, &mut seg, eb);
            if s != SiftStatus::Ok {
                pg_mcxt_delete(scx);
                return s;
            }
            let s = crate::guard::run_ffi(eb, || {
                let _ = crate::seg::maint_exports::bulkdelete(
                    crate::seg::segment::Segment::from_ref(&*seg),
                    |key| crate::leaf::pg::key_to_tid(key, (cb as *mut u8).cast(), st).map(|v| v != 0),
                    &mut *res.cast(),
                )?;
                Ok(())
            });
            let mut eb2 = SiftErrBuf::default();
            let _ = sift_rs_cseg_close(seg, &mut eb2);
            pg_mcxt_delete(scx);
            s
        });
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_promote_next(index: *mut HostRel, _prop: bool, _busy: *mut u64) -> c_int {
    unsafe {
        pg_result_out(index, 0, |o| {
            *o = crate::maint::ops::sift_rs_maint_promote_next(&*index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_merge_next(
    index: *mut HostRel,
    force: bool,
    goal: c_int,
    _prop: bool,
    _busy: *mut u64,
) -> c_int {
    unsafe {
        pg_result_out(index, 0, |o| {
            *o = crate::maint::merge::step::sift_rs_maint_merge_next(&*index, force, goal)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_net(index: *mut HostRel) {
    unsafe {
        pg_result(index, || crate::maint::ops::sift_rs_maint_net_refresh(&*index));
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_roots(index: *mut HostRel, heap: *mut HostRel) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || crate::maint::sql_worker::roots_verify_impl(&*index, &*heap));
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_reap(index: *mut HostRel, heap: *mut HostRel) {
    unsafe {
        pg_result(index, || crate::maint::ops::sift_rs_maint_reap_overflow(&*index, &*heap));
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_switching(index: *mut HostRel, old: *const u64, nold: c_int) {
    unsafe {
        pg_result(index, || {
            crate::maint::ops::sift_rs_col_dv_rekey(&*index, sift_pg_base::guard::opt_slice(old, nold.max(0) as usize))
        });
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_relocated(index: *mut HostRel, g1: u64, g2: u64, recut: u64) {
    unsafe {
        pg_result(index, || crate::maint::ops::sift_rs_maint_relocated(&*index, g1, g2, recut));
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_rewrite_due(index: *mut HostRel) -> *const c_char {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null(), |o| {
            *o = crate::maint::merge::driver::sift_rs_maint_rewrite_due_idx(&*index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_b2_mops_rewrite_all(why: *const c_char) -> bool {
    unsafe { crate::maint::sift_rs_maint_rewrite_all((!why.is_null()).then(|| core::ffi::CStr::from_ptr(why))) }
}
pub unsafe extern "C" fn sift_rs_b2_mops_vac_done(index: *mut HostRel) {
    unsafe { sift_pg_base::pg::frame::pg_result(index, || maint_buffer_request_rs(&*index)) };
}
#[inline]
pub(crate) fn seg_xstamp_get(e: &SiftSegEntry) -> Option<u32> {
    if (e.flags & SIFT_SEG_XSTAMP) != 0 { Some(e.reserved) } else { None }
}
#[inline]
pub(crate) fn seg_xstamp_of_entry(e: &SiftSegEntry) -> SiftXStampC {
    crate::store::eng::seg_xstamp_from_fields(e.flags, e.reserved, e.pad, e.sum_dl)
}
#[inline]
pub(crate) fn seg_set_xstamp_entry(e: &mut SiftSegEntry, st: SiftXStampC) {
    e.flags &= !(SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING);
    if st.next == 0 {
        return;
    }
    e.reserved = st.next;
    if st.open != 0 {
        e.flags |= SIFT_SEG_XPENDING;
        e.pad = st.base;
        e.sum_dl = u64::from(st.open);
    } else {
        e.flags |= SIFT_SEG_XSTAMP;
        e.pad = 0;
        e.sum_dl = 0;
    }
}
pub unsafe extern "C" fn sift_rs_col_stamps_sql(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rsi = match unsafe { init_srf(&*fcinfo) } {
        Ok(rows) => rows.as_ptr(),
        Err(e) => return unsafe { sift_pg_base::guard::write_error(err, &e) },
    };
    let relid = unsafe { (*fcinfo).args().value::<u32>(0) };
    let (st, oc) = unsafe { pg::raw::inspect_expect(u64::from(relid), core::ptr::null_mut(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let index = core::ptr::with_exposed_provenance_mut::<c_void>(oc as usize);
    let CpgDirRead { snap, segs, nsegs, .. } = match unsafe { cpg_dir_read(&*index.cast()) } {
        Ok(d) => d,
        Err(e) => {
            unsafe { index_close(index.cast(), 0) };
            return unsafe { crate::guard::write_error(err, &e) };
        }
    };
    let mut out_st = SiftStatus::Ok;
    for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
        if e.kind != SIFT_SEG_IMMUTABLE {
            continue;
        }
        let x = seg_xstamp_get(e);
        let vals: [usize; 3] = [e.seg_gen as usize, e.ndocs as usize, x.unwrap_or(0) as usize];
        let nulls = [false, false, x.is_none()];
        if let Err(e) = unsafe { sift_cpg_srf_put(&*rsi, &vals, &nulls) } {
            out_st = unsafe { crate::guard::write_error(err, &e) };
            break;
        }
    }
    unsafe {
        sift_cpg_dir_free(snap.cast());
        index_close(index.cast(), 0);
    }
    out_st
}
