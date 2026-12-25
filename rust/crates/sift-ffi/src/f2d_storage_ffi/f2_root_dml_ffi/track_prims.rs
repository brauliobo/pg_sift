//! Rust-owned track state machines and `F2rCall` leaf wrappers for `f2_root_dml_ffi::track`.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2d_storage_ffi::abi::CRelFileLocator;
use crate::f2d_storage_ffi::f2_root_dml_ffi::track::{CTrackReadinessInfo, CTrackWitness};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta_api::{
    set_copy_trigger_inner, set_heard_inner, try_heard_inner,
};
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::{
    meta_copies_trigger_inner, read_meta_inner, read_meta_now_inner,
};
use crate::f2d_storage_ffi::f2_root_rel_ffi::prims::sift_f2s3_meta_read_direct_try;

use sift_abi::pg::{FROZEN_XID, USECS_PER_SEC};

const SIFT_MSTEP_DONE: c_int = 0;
const SIFT_MSTEP_MORE: c_int = 1;
const SIFT_MSTEP_BUSY: c_int = 2;
const SIFT_MSTEP_GONE: c_int = 5;
const SIFT_META_FLAG_DELETES_HEARD: u32 = 1 << 3;
const SIFT_META_FLAG_TRACK_PROBED: u32 = 1 << 5;

#[inline]
const fn xid_is_normal(x: u32) -> bool {
    x >= 3
}

pub(super) unsafe fn sift_f2s3_trk_reg_xact_cbs(
    xact_cb: unsafe extern "C" fn(),
    subxact_cb: unsafe extern "C" fn(u32),
) {
    let mut c = F2rCall::new();
    c.p[0] = xact_cb as *mut c_void;
    c.p[1] = subxact_cb as *mut c_void;
    unsafe { c.r_void(100) };
}

pub(super) unsafe fn sift_f2s3_trk_note_info(
    index: *mut c_void,
    new_tid: *const c_void,
    track_on_out: *mut bool,
    loc_out: *mut CRelFileLocator,
    tid_u64_out: *mut u64,
    subid_out: *mut u32,
    cid_out: *mut u32,
    work_mem_kb_out: *mut usize,
) {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = new_tid.cast_mut();
    c.b[0] = true;
    unsafe {
        c.r_void(101);
        *track_on_out = c.b[0];
        if c.b[0] {
            *loc_out = CRelFileLocator {
                spc_oid: c.u[0] as u32,
                db_oid: c.u[1] as u32,
                rel_number: c.u[2] as u32,
            };
            *tid_u64_out = c.u[3];
            *subid_out = c.u[4] as u32;
            *cid_out = c.u[5] as u32;
            *work_mem_kb_out = c.i[0] as usize;
        }
    }
}

pub(super) unsafe fn sift_f2s3_trk_take_info(
    index: *mut c_void,
    new_tid: *const c_void,
    loc_out: *mut CRelFileLocator,
    tid_u64_out: *mut u64,
    cid_out: *mut u32,
) {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.p[1] = new_tid.cast_mut();
    c.b[0] = false;
    unsafe {
        c.r_void(101);
        *loc_out = CRelFileLocator {
            spc_oid: c.u[0] as u32,
            db_oid: c.u[1] as u32,
            rel_number: c.u[2] as u32,
        };
        *tid_u64_out = c.u[3];
        *cid_out = c.u[4] as u32;
    }
}

pub(super) unsafe fn sift_f2s3_trk_trigger_try(
    fcinfo: *mut c_void,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::track_host::trk_trigger_rust(fcinfo, datum_out, err) }
}

unsafe fn hear_whole_info(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(bool, CTrackWitness, bool, bool), SiftStatus> {
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.p[0] = heap;
    c.p[1] = index;
    let st = unsafe { c.r(104, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((
        c.b[0],
        CTrackWitness {
            id: c.u[0] as u32,
            xmin: c.u[1] as u32,
        },
        c.b[1],
        c.b[2],
    ))
}

pub(crate) unsafe fn sift_f2s3_trk_install_try(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sc = F2rCall::new();
    sc.i[0] = 1;
    sc.p[0] = heap;
    sc.p[1] = index;
    sc.b[3] = true;
    sc.b[2] = concurrent;
    let st = unsafe { sc.r(104, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if concurrent {
        let whole_addr = (sc.u[3] & 3) == 3;
        let ric = sc.b[3];
        let first_trig = sc.u[2] as u32;
        if sc.b[0] && sc.b[1] && whole_addr && (!ric || first_trig != 0) {
            if ric && first_trig != 0 {
                return unsafe {
                    crate::guard::run_ffi(err, || set_copy_trigger_inner(index, first_trig))
                };
            }
            return SiftStatus::Ok;
        }
    }
    let mut c = F2rCall::new();
    c.i[0] = 2;
    c.p[0] = heap;
    c.p[1] = index;
    c.b[0] = concurrent;
    c.b[1] = true;
    let st = unsafe { c.r(104, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if c.b[3] {
        return unsafe {
            crate::guard::run_ffi(err, || {
                let name =
                    crate::f2d_storage_ffi::f2_journal_ffi::prims::rel_or_att_name(index, 0)?;
                Err(sift_host::SiftError::HostSqlState {
                    sqlstate: sift_col_am::am_orch::make_sqlstate(b'5', b'5', b'P', b'0', b'3')
                        as u32,
                    msg: format!(
                        "could not lock a table to make the track_changes triggers of index \"{name}\""
                    ),
                    detail: String::new(),
                    hint: "Run the statement again.".to_owned(),
                })
            })
        };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn sift_f2s3_trk_swap_witness_try(
    heap: *mut c_void,
    index: *mut c_void,
    w0_out: *mut u32,
    w1_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = 1;
    c.p[0] = heap;
    c.p[1] = index;
    let st = unsafe { c.r(104, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !c.b[0] || !c.b[1] {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let w0 = c.u[0] as u32;
    let w1 = c.u[1] as u32;
    let first_trig = c.u[2] as u32;
    let h_ok = c.b[2];
    let ric = c.b[3];
    let ok = if !h_ok {
        false
    } else if !ric {
        true
    } else if first_trig == 0 {
        false
    } else {
        let mut res = false;
        let st2 = unsafe {
            crate::guard::run_ffi(err, || {
                res = meta_copies_trigger_inner(index, first_trig)?;
                Ok(())
            })
        };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        res
    };
    unsafe {
        *w0_out = w0;
        *w1_out = w1;
        *ok_out = ok;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2s3_trk_trigger_whole_try(
    heap: *mut c_void,
    index: *mut c_void,
    check_on_deaf: bool,
    witness_out: *mut CTrackWitness,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { hear_whole_info(heap, index, err) } {
        Ok((whole, w, deaf, track_on)) => {
            unsafe {
                *witness_out = w;
                *ok_out = (!check_on_deaf || (track_on && !deaf)) && whole;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

unsafe fn trk_set_heard(
    index: *mut c_void,
    heard: bool,
    witness: u32,
    xid: u32,
    use_top_xid: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut txid = xid;
    if use_top_xid {
        let mut xc = F2rCall::new();
        xc.b[1] = true;
        let st = unsafe { xc.jt(51, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        txid = xc.u[2] as u32;
    }
    unsafe { crate::guard::run_ffi(err, || set_heard_inner(index, heard, witness, txid)) }
}

pub(super) unsafe fn sift_f2s3_trk_seal_try(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (whole, w, deaf, _) = match unsafe { hear_whole_info(heap, index, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if whole && !deaf {
        return unsafe { trk_set_heard(index, true, w.id, 0, true, err) };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn sift_f2s3_trk_seal_step_try(
    index: *mut c_void,
    allow_rearm: bool,
    allow_probe: bool,
    enqueued_at: i64,
    step_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut env = F2rCall::new();
    env.i[0] = 0;
    env.p[0] = index;
    let st = unsafe { env.r(105, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !env.b[0] {
        unsafe { *step_out = SIFT_MSTEP_DONE };
        return SiftStatus::Ok;
    }
    if env.b[1] {
        unsafe { *step_out = SIFT_MSTEP_BUSY };
        return SiftStatus::Ok;
    }
    if !env.b[2] {
        let busy = env.b[3] || (enqueued_at != 0 && env.i[1] - enqueued_at < 60 * USECS_PER_SEC);
        unsafe {
            *step_out = if busy {
                SIFT_MSTEP_BUSY
            } else {
                SIFT_MSTEP_DONE
            }
        };
        return SiftStatus::Ok;
    }
    let heap = env.p[2];
    if heap.is_null() {
        unsafe { *step_out = SIFT_MSTEP_GONE };
        return SiftStatus::Ok;
    }
    let res = (|| -> Result<c_int, SiftStatus> {
        let (whole, w, deaf, _) = unsafe { hear_whole_info(heap, index, err)? };
        if deaf {
            return Ok(SIFT_MSTEP_DONE);
        }
        if !whole {
            if !allow_rearm {
                return Ok(SIFT_MSTEP_DONE);
            }
            let mut rc = F2rCall::new();
            rc.i[0] = 2;
            rc.p[0] = heap;
            rc.p[1] = index;
            rc.b[1] = false;
            let st = unsafe { rc.r(104, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let step = rc.i[1] as c_int;
            if step == SIFT_MSTEP_MORE {
                let st2 = unsafe {
                    crate::guard::run_ffi(err, || {
                        let bound =
                            crate::f2d_storage_ffi::f2_journal_ffi::identity::peek_bound_att(
                                index,
                            )?;
                        if bound != 0 {
                            let mut tw = CTrackWitness::default();
                            let mut wok = false;
                            crate::guard::host_try(|eb| {
                                sift_f2s3_trk_trigger_whole_try(
                                    heap, index, false, &mut tw, &mut wok, eb,
                                )
                            })?;
                            if wok {
                                let _ =
                                    crate::f2d_storage_ffi::f2_journal_ffi::ops::make_journal_impl(
                                        heap, index, false, 0,
                                    )?;
                            }
                        }
                        let m = read_meta_inner(index)?;
                        if (m.state_flags
                            & (SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED))
                            != 0
                        {
                            set_heard_inner(index, false, 0, 0)?;
                        }
                        Ok(())
                    })
                };
                if st2 != SiftStatus::Ok {
                    return Err(st2);
                }
            }
            return Ok(step);
        }
        let mut m = SiftColMetaPageData::default();
        let st = unsafe { sift_f2s3_meta_read_direct_try(index, &mut m, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let mut xc = F2rCall::new();
        xc.i[0] = 1;
        xc.p[1] = heap;
        let st = unsafe { xc.r(105, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let oldest = xc.u[0] as u32;
        let next_fxid = xc.u[1];
        let next_ep = (next_fxid >> 32) as u32;
        let next_xid = next_fxid as u32;
        let oldest_ep = if oldest > next_xid {
            next_ep.wrapping_sub(1)
        } else {
            next_ep
        };
        let hz_fxid = (u64::from(oldest_ep) << 32) | u64::from(oldest);
        let seal_ep = next_ep.wrapping_sub(u32::from(m.track_xid >= next_xid));
        let seal_fxid = (u64::from(seal_ep) << 32) | u64::from(m.track_xid);
        let w_xmin_prec = (w.xmin.wrapping_sub(oldest) as i32) < 0;
        let seal_prec = seal_fxid < hz_fxid;
        if (m.state_flags & SIFT_META_FLAG_DELETES_HEARD) != 0 && m.track_witness == w.id {
            if xid_is_normal(m.track_xid) && seal_prec {
                let mut ac = F2rCall::new();
                ac.i[0] = 2;
                ac.i[1] = 0;
                ac.p[0] = index;
                ac.u[0] = seal_fxid;
                let st = unsafe { ac.r(105, err) };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                let st = unsafe { trk_set_heard(index, true, w.id, FROZEN_XID, false, err) };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
            }
            return Ok(SIFT_MSTEP_DONE);
        }
        if xid_is_normal(w.xmin) && !w_xmin_prec {
            return Ok(SIFT_MSTEP_BUSY);
        }
        let probed_ok = (m.state_flags & SIFT_META_FLAG_TRACK_PROBED) != 0
            && xid_is_normal(m.track_xid)
            && w.id != 0
            && m.track_witness == w.id;
        if !probed_ok {
            if !allow_probe {
                unsafe {
                    crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
                        index,
                        12, // SIFT_MK_TRACK_PROBE
                        0,
                        core::ptr::null(),
                    );
                }
                return Ok(SIFT_MSTEP_DONE);
            }
            let st = unsafe {
                crate::f2d_storage_ffi::f2_root_dml_ffi::write::track_probe_heap_try(
                    index, heap, err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let st = unsafe { trk_set_heard(index, true, w.id, 0, true, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        } else {
            let st =
                unsafe { trk_set_heard(index, true, w.id, m.track_xid, m.track_xid == 0, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        }
        let mut ic = F2rCall::new();
        ic.i[0] = 2;
        ic.i[1] = 2;
        ic.p[1] = heap;
        let st = unsafe { ic.r(105, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        Ok(SIFT_MSTEP_DONE)
    })();
    let mut cc = F2rCall::new();
    cc.i[0] = 3;
    cc.i[1] = 3;
    cc.p[0] = heap;
    unsafe { cc.r_void(104) };
    match res {
        Ok(step) => {
            unsafe { *step_out = step };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(super) unsafe fn sift_f2s3_trk_catmemo_begin(
    heap: *mut c_void,
    index: *mut c_void,
    heap_oid_out: *mut u32,
    index_oid_out: *mut u32,
) -> u64 {
    let mut c = F2rCall::new();
    c.i[0] = 0;
    c.p[0] = heap;
    c.p[1] = index;
    unsafe {
        c.r_void(102);
        *heap_oid_out = c.u[0] as u32;
        *index_oid_out = c.u[1] as u32;
    }
    c.u[2]
}

pub(super) unsafe fn sift_f2s3_trk_catmemo_valid(r#gen: u64) -> bool {
    let mut c = F2rCall::new();
    c.i[0] = 1;
    c.u[0] = r#gen;
    unsafe { c.r_void(102) };
    c.b[0]
}

pub(super) unsafe fn sift_f2s3_trk_readiness_info_try(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    info_out: *mut CTrackReadinessInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.i[0] = 3;
            c.p[0] = index;
            c.p[1] = heap;
            c.p[2] = snap;
            crate::guard::host_try(|eb| c.r(105, eb))?;
            let serializable = c.b[0];
            let snap_mvcc = c.b[1];
            let inline_seal = c.b[2];
            let mut info = CTrackReadinessInfo {
                serializable,
                snap_mvcc,
                meta_ok: false,
                manifest_version: 0,
                state_flags: 0,
                track_witness: 0,
                track_xid: 0,
                indisvalid: false,
                inline_seal,
                can_inline_try: false,
                index_out: false,
                xid_ended_before: false,
                after_trig_pending: false,
            };
            if !serializable && snap_mvcc {
                let mut m = SiftColMetaPageData::default();
                let ok = if inline_seal {
                    read_meta_now_inner(index, &mut m)?
                } else {
                    m = read_meta_inner(index)?;
                    true
                };
                info.meta_ok = ok;
                if ok {
                    info.manifest_version = m.manifest_version;
                    info.state_flags = m.state_flags;
                    info.track_witness = m.track_witness;
                    info.track_xid = m.track_xid;
                    let mut c2 = F2rCall::new();
                    c2.i[0] = 8;
                    c2.p[0] = index;
                    c2.p[1] = heap;
                    c2.p[2] = snap;
                    c2.u[0] = u64::from(m.state_flags);
                    c2.u[1] = u64::from(m.track_xid);
                    crate::guard::host_try(|eb| c2.r(105, eb))?;
                    info.indisvalid = c2.b[0];
                    info.can_inline_try = c2.b[1];
                    info.index_out = c2.b[2];
                    info.xid_ended_before = c2.b[3];
                    info.after_trig_pending = c2.i[1] != 0;
                }
            }
            *info_out = info;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_trk_inline_seal_try(
    index: *mut c_void,
    heap: *mut c_void,
    witness: CTrackWitness,
    track_xid: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.i[0] = 4;
            c.p[1] = heap;
            c.u[1] = u64::from(witness.xmin);
            crate::guard::host_try(|eb| c.r(105, eb))?;
            *ok_out = c.b[0] && try_heard_inner(index, witness.id, track_xid)?;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_trk_seal_ask_try(
    index: *mut c_void,
    heap: *mut c_void,
    index_oid_out: *mut u32,
    now_out: *mut i64,
    nap_us_out: *mut i64,
    eligible_out: *mut bool,
    do_enqueue: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = 5;
    c.p[0] = index;
    c.p[1] = heap;
    c.b[0] = do_enqueue;
    let st = unsafe { c.r(105, err) };
    if !do_enqueue {
        unsafe {
            *eligible_out = c.b[1];
            if c.b[1] {
                *index_oid_out = c.u[0] as u32;
                *now_out = c.i[1];
                *nap_us_out = c.i[2];
            }
        }
    }
    st
}

pub(super) unsafe fn sift_f2s3_trk_state_try(
    index: *mut c_void,
    heap_out: *mut *mut c_void,
    indisvalid_out: *mut bool,
    state_flags_out: *mut u32,
    track_witness_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let m = read_meta_inner(index)?;
            let mut c = F2rCall::new();
            c.i[0] = 6;
            c.p[0] = index;
            crate::guard::host_try(|eb| c.r(105, eb))?;
            *heap_out = c.p[1];
            *indisvalid_out = c.b[0];
            *state_flags_out = m.state_flags;
            *track_witness_out = m.track_witness;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_trk_close_heap(heap: *mut c_void) {
    let mut c = F2rCall::new();
    c.i[0] = 7;
    c.p[0] = heap;
    unsafe { c.r_void(105) };
}

unsafe fn read_meta_direct(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<SiftColMetaPageData, SiftStatus> {
    let mut m = SiftColMetaPageData::default();
    let st = unsafe { sift_f2s3_meta_read_direct_try(index, &mut m, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(m)
}

unsafe fn clear_heard_if_set(
    index: *mut c_void,
    state_flags: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if (state_flags & (SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED)) != 0 {
        let st = unsafe { trk_set_heard(index, false, 0, 0, false, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    Ok(())
}

pub(super) unsafe fn sift_f2s3_trk_reconcile_try(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rc = F2rCall::new();
    rc.i[0] = 3;
    rc.i[1] = 0;
    rc.p[1] = index;
    let st = unsafe { rc.r(104, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let [init, track_on, has_hear, _] = rc.b;
    if !track_on {
        if init {
            let m = match unsafe { read_meta_direct(index, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            if let Err(st) = unsafe { clear_heard_if_set(index, m.state_flags, err) } {
                return st;
            }
        }
        if has_hear {
            let mut dc = F2rCall::new();
            dc.i[0] = 3;
            dc.i[1] = 1;
            dc.p[1] = index;
            return unsafe { dc.r(104, err) };
        }
        return SiftStatus::Ok;
    }
    if !init {
        return SiftStatus::Ok;
    }
    let mut oc = F2rCall::new();
    oc.i[0] = 3;
    oc.i[1] = 2;
    oc.p[1] = index;
    let st = unsafe { oc.r(104, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heap = oc.p[2];
    let res = (|| -> Result<(), SiftStatus> {
        let st = unsafe { sift_f2s3_trk_install_try(heap, index, false, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let m = unsafe { read_meta_direct(index, err)? };
        let (whole, w, deaf, _) = unsafe { hear_whole_info(heap, index, err)? };
        if !((m.state_flags & SIFT_META_FLAG_DELETES_HEARD) != 0
            && whole
            && w.id == m.track_witness
            && !deaf)
        {
            unsafe { clear_heard_if_set(index, m.state_flags, err)? };
            unsafe {
                crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
                    index,
                    crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::SIFT_MK_TRACK_SEAL,
                    0,
                    core::ptr::null(),
                );
            }
        }
        Ok(())
    })();
    let mut cc = F2rCall::new();
    cc.i[0] = 3;
    cc.i[1] = 3;
    cc.p[0] = heap;
    unsafe { cc.r_void(104) };
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
