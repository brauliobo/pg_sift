use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::init_srf;
use crate::col::pg_prim::sift_cpg_srf_put;
use crate::core::xstamp::SiftXStampC;
use crate::leaf::pg;
use crate::maint::fold_hooks::fold_dead_cb_rs;
use crate::maint::inspect_orch::ExtRowC;
use crate::maint::maintenance_hooks::{
    DirMutArg, NetStepC, SpaceC, WorkerStepArg, col_net_write_rs, maint_adopt_switch_rs, maint_refill_switch_rs,
    maint_set_roots_rs, maint_stamp_settled_rs, run_worker_body_rs,
};
use crate::maint::merge::hooks::{maint_buffer_request_rs, mrg_mostly_dead_rs};
use crate::seg::core::with_segment;
use crate::store::eng::{SIFT_SEG_XPENDING, SIFT_SEG_XSTAMP};
use crate::store::ops::Directory;
use crate::track::orphan_queue::still_orphan_rs;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::CallArgs;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
pub(crate) const fn pg_sqlstate(code: &[u8; 5]) -> i64 {
    crate::store::host::make_sqlstate(*code) as i64
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_b2_cb_void(
    id: u32,
    a: Option<PgRef<'_, c_void>>,
    b: Option<PgRef<'_, c_void>>,
    c: Option<PgRef<'_, c_void>>,
    u0: u64,
    u1: u64,
) {
    let (a, b, c) = (
        a.map_or(ptr::null_mut(), PgRef::as_ptr),
        b.map_or(ptr::null_mut(), PgRef::as_ptr),
        c.map_or(ptr::null_mut(), PgRef::as_ptr),
    );
    unsafe {
        match id {
            0 => {
                let arg = &*c.cast::<DirMutArg<'_>>();
                pg_global::result(|| {
                    let dir = PgRef::from_raw(b).ok_or_else(|| sift_host::SiftError::invariant("missing dir"))?;
                    match arg {
                        DirMutArg::Adopt(payload) => maint_adopt_switch_rs(dir, payload),
                        DirMutArg::Stamp(payload) => {
                            maint_stamp_settled_rs(dir, payload);
                            Ok(())
                        }
                        DirMutArg::Refill(payload) => {
                            let meta =
                                PgRef::from_raw(a).ok_or_else(|| sift_host::SiftError::invariant("missing meta"))?;
                            maint_refill_switch_rs(meta, dir, payload)
                        }
                        DirMutArg::Roots(payload) => {
                            maint_set_roots_rs(dir, payload);
                            Ok(())
                        }
                    }
                });
            }
            1 => {
                sift_pg_base::pg::frame::pg_result(a.cast(), || {
                    let st = &mut *c.cast::<NetStepC<'_>>();
                    let cur = crate::col::pg_prim::sift_cpg_mcxt_current();
                    let mut ne: c_int = 0;
                    let wt = PgRef::from_raw(b)
                        .ok_or_else(|| sift_host::SiftError::invariant("missing write transaction"))?;
                    st.written = with_segment(&*a.cast(), st.entry, &*cur, |seg| {
                        col_net_write_rs(wt, seg, st.entry, st.net, &mut ne)
                    })?;
                    if st.written == 0 {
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
                    Ok(())
                });
            }
            _ => {
                pg_global::result(|| {
                    let name_slot =
                        PgRef::from_raw(c).ok_or_else(|| sift_host::SiftError::invariant("missing name slot"))?;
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
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_b2_cb_u64(
    id: u32,
    a: Option<PgRef<'_, c_void>>,
    b: Option<PgRef<'_, c_void>>,
    i0: i64,
    u0: u64,
    _c: Option<PgRef<'_, c_void>>,
) -> u64 {
    unsafe {
        match id {
            0 => {
                let (Some(a), Some(b)) = (a, b) else { return 0 };
                u64::from(pg_result_out(a.as_ptr().cast(), false, |o| {
                    *o = mrg_mostly_dead_rs(&*a.as_ptr().cast(), &*b.as_ptr().cast())?;
                    Ok(())
                }))
            }
            1 => {
                let Some(a) = a else { return 0 };
                let mut o = false;
                sift_pg_base::pg::frame::pg_result(a.as_ptr().cast(), || {
                    crate::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx(&*a.as_ptr().cast()).map(|due| o = due)
                });
                u64::from(o)
            }
            2 => {
                let Some(a) = a else { return 0 };
                let mut o = false;
                sift_pg_base::pg::frame::pg_result(a.as_ptr().cast(), || {
                    crate::maint::fold::sift_rs_col_fold_due(&*a.as_ptr().cast()).map(|due| o = due)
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_b2_ext_cb(a: *mut c_void, w: *const c_char, g: u64, s: u32, nb: u64, p: bool) {
    unsafe {
        (*a.cast::<Vec<ExtRowC>>()).push(ExtRowC {
            what: sift_pg_base::cstr::cstr_bytes(w).to_vec(),
            seg_gen: g,
            start: s,
            nblocks: nb,
            pending: p,
        });
    }
}
#[unsafe(no_mangle)]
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
            t.tail_what = (!w.is_null()).then(|| core::ffi::CStr::from_ptr(w).to_owned());
            t.tail_gen = g;
        }
    }
}
#[unsafe(no_mangle)]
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
            let scx = cxc.cast::<sift_abi::HostMemCtx>();
            let s = crate::guard::run_ffi(eb, || {
                with_segment(&*index, &*e, &*scx, |seg| {
                    crate::seg::maint_exports::bulkdelete(
                        seg,
                        |key| crate::leaf::pg::key_to_tid(key, (cb as *mut u8).cast(), st).map(|v| v != 0),
                        &mut *res.cast(),
                    )?;
                    Ok(())
                })
            });
            pg_mcxt_delete(scx);
            s
        });
    }
}
pub extern "C" fn sift_rs_b2_mops_promote_next(index: Option<&HostRel>, _prop: bool, _busy: Option<&mut u64>) -> c_int {
    let Some(index) = index else { return 0 };
    unsafe {
        pg_result_out(index.as_ptr(), 0, |o| {
            *o = crate::maint::ops::sift_rs_maint_promote_next(index)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_b2_mops_merge_next(
    index: Option<&HostRel>,
    force: bool,
    goal: c_int,
    _prop: bool,
    _busy: Option<&mut u64>,
) -> c_int {
    let Some(index) = index else { return 0 };
    unsafe {
        pg_result_out(index.as_ptr(), 0, |o| {
            *o = crate::maint::merge::step::sift_rs_maint_merge_next(index, force, goal)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_b2_mops_net(index: Option<&HostRel>) {
    let Some(index) = index else { return };
    unsafe {
        pg_result(index.as_ptr(), || crate::maint::ops::sift_rs_maint_net_refresh(index));
    }
}
pub extern "C" fn sift_rs_b2_mops_roots(index: Option<&HostRel>, heap: Option<&HostRel>) {
    let (Some(index), Some(heap)) = (index, heap) else { return };
    unsafe {
        sift_pg_base::pg::frame::pg_result(index.as_ptr(), || crate::maint::sql_worker::roots_verify_impl(index, heap));
    }
}
pub extern "C" fn sift_rs_b2_mops_reap(index: Option<&HostRel>, heap: Option<&HostRel>) {
    let (Some(index), Some(heap)) = (index, heap) else { return };
    unsafe {
        pg_result(index.as_ptr(), || crate::maint::ops::sift_rs_maint_reap_overflow(index, heap));
    }
}
pub extern "C" fn sift_rs_b2_mops_switching(index: Option<&HostRel>, old: Option<PgRef<'_, u64>>, nold: c_int) {
    let Some(index) = index else { return };
    unsafe {
        let old = old.map_or(ptr::null_mut(), PgRef::as_ptr);
        pg_result(index.as_ptr(), || {
            crate::maint::ops::sift_rs_col_dv_rekey(index, sift_pg_base::guard::opt_slice(old, nold.max(0) as usize))
        });
    }
}
pub extern "C" fn sift_rs_b2_mops_relocated(index: Option<&HostRel>, g1: u64, g2: u64, recut: u64) {
    let Some(index) = index else { return };
    unsafe {
        pg_result(index.as_ptr(), || crate::maint::ops::sift_rs_maint_relocated(index, g1, g2, recut));
    }
}
pub extern "C" fn sift_rs_b2_mops_rewrite_due(index: Option<&HostRel>) -> *const c_char {
    let Some(index) = index else { return ptr::null() };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), ptr::null(), |o| {
            *o = crate::maint::merge::driver::sift_rs_maint_rewrite_due_idx(index)?
                .map_or(ptr::null(), core::ffi::CStr::as_ptr);
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_b2_mops_rewrite_all(why: Option<PgRef<'_, c_char>>) -> bool {
    unsafe {
        crate::maint::sift_rs_maint_rewrite_all(why.and_then(|w| {
            core::ffi::CStr::from_bytes_with_nul(sift_pg_base::cstr::cstr_bytes_with_nul(w.as_ptr().cast_const())).ok()
        }))
    }
}
pub extern "C" fn sift_rs_b2_mops_vac_done(index: Option<&HostRel>) {
    let Some(index) = index else { return };
    unsafe { sift_pg_base::pg::frame::pg_result(index.as_ptr(), || maint_buffer_request_rs(index)) };
}
pub(crate) fn seg_xstamp_get(e: &SiftSegEntry) -> Option<u32> {
    if (e.flags & SIFT_SEG_XSTAMP) != 0 { Some(e.reserved) } else { None }
}
pub(crate) fn seg_xstamp_of_entry(e: &SiftSegEntry) -> SiftXStampC {
    crate::store::eng::seg_xstamp_from_fields(e.flags, e.reserved, e.pad, e.sum_dl)
}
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
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_stamps_sql(fcinfo: &sift_abi::HostCallInfo, err: &mut SiftErrBuf) -> SiftStatus {
    let rsi = match init_srf(fcinfo) {
        Ok(rows) => rows.as_ptr(),
        Err(e) => return unsafe { sift_pg_base::guard::write_error(err, &e) },
    };
    let relid = fcinfo.args().value::<u32>(0);
    let (st, index) = unsafe { pg::raw::inspect_expect(u64::from(relid), core::ptr::null_mut(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let dir = match unsafe { Directory::read(&*index.cast()) } {
        Ok(d) => d,
        Err(e) => {
            unsafe { index_close(index.cast(), 0) };
            return unsafe { crate::guard::write_error(err, &e) };
        }
    };
    let mut out_st = SiftStatus::Ok;
    for e in dir.columns() {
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
        drop(dir);
        index_close(index.cast(), 0);
    }
    out_st
}
