use core::ffi::{c_int, c_void};
use sift_host::SiftError;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::root::dml::track::{CTrackReadinessInfo, CTrackWitness};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::rel::meta_api::{
    set_copy_trigger_inner, set_heard_inner, try_heard_inner,
};
use crate::f2::storage::root::rel::meta_ops::{
    meta_copies_trigger_inner, read_meta_inner, read_meta_now_inner,
};
use crate::f2::storage::root::rel::prims::sift_f2s3_meta_read_direct_try;

use sift_abi::pg::{FROZEN_XID, USECS_PER_SEC};

use crate::f2::consts::SIFT_MSTEP_DONE;

use crate::f2::consts::SIFT_MSTEP_MORE;

use crate::f2::consts::SIFT_MSTEP_BUSY;

use crate::f2::consts::MAINT_STEP_GONE;
use crate::f2::storage::abi::consts::{SIFT_META_FLAG_DELETES_HEARD, SIFT_META_FLAG_TRACK_PROBED};

#[inline]
const fn xid_is_normal(x: u32) -> bool {
    x >= 3
}

pub(super) unsafe fn sift_f2s3_trk_reg_xact_cbs(
    xact_cb: unsafe extern "C" fn(),
    subxact_cb: unsafe extern "C" fn(u32),
) {
    unsafe {
        let _ = leaf::f2r_register_track(xact_cb, subxact_cb, &mut SiftErrBuf::zeroed());
    }
}

pub(super) unsafe fn sift_f2s3_trk_note_info(
    index: *mut HostRel,
    new_tid: *const c_void,
    track_on_out: &mut bool,
    loc_out: &mut CRelFileLocator,
    tid_u64_out: &mut u64,
    subid_out: &mut u32,
    cid_out: &mut u32,
    work_mem_kb_out: &mut usize,
) {
    let mut c = leaf::RootNoteTid::default();
    unsafe {
        crate::f2::storage::common::pg_rs_call(index, |eb| {
            leaf::f2r_note_tid(index, new_tid, &mut c, eb)
        });
        *track_on_out = c.tracking;
        if c.tracking {
            *loc_out = CRelFileLocator {
                spc_oid: c.spc_oid,
                db_oid: c.db_oid,
                rel_number: c.rel_number,
            };
            *tid_u64_out = c.tid;
            *subid_out = c.subid;
            *cid_out = c.cid;
            *work_mem_kb_out = c.work_mem_kb as usize;
        }
    }
}

pub(super) unsafe fn sift_f2s3_trk_take_info(
    index: *mut HostRel,
    new_tid: *const c_void,
    loc_out: &mut CRelFileLocator,
    tid_u64_out: &mut u64,
    cid_out: &mut u32,
) {
    let mut c = leaf::RootTakeTid::default();
    unsafe {
        leaf::f2r_take_tid(index, new_tid, &mut c);
        *loc_out = CRelFileLocator {
            spc_oid: c.spc_oid,
            db_oid: c.db_oid,
            rel_number: c.rel_number,
        };
        *tid_u64_out = c.tid;
        *cid_out = c.cid;
    }
}

pub(super) unsafe fn sift_f2s3_trk_trigger_try(
    fcinfo: *mut sift_abi::HostCallInfo,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::track_host::trk_trigger_rust(fcinfo, datum_out, err) }
}

unsafe fn hear_whole_info(
    heap: *mut HostRel,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> Result<(bool, CTrackWitness, bool, bool), SiftStatus> {
    let mut c = leaf::RootHearInfo::default();
    let st = unsafe { leaf::f2r_hear_info(heap, index.cast(), &mut c, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((
        c.whole,
        CTrackWitness {
            id: c.witness,
            xmin: c.xmin,
        },
        c.deaf,
        c.tracking,
    ))
}

pub(crate) unsafe fn sift_f2s3_trk_install_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sc = leaf::RootOriginEvidence::default();
    let st =
        unsafe { leaf::f2r_origin_evidence(heap, index.cast(), true, concurrent, &mut sc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if concurrent {
        let whole_addr = sc.whole_address;
        let ric = sc.ric;
        let first_trig = sc.trigger;
        if sc.found && sc.in_service && whole_addr && (!ric || first_trig != 0) {
            if ric && first_trig != 0 {
                return unsafe {
                    crate::guard::run_ffi(err, || set_copy_trigger_inner(index, first_trig))
                };
            }
            return SiftStatus::Ok;
        }
    }
    let mut c = false;
    let st = unsafe { leaf::f2r_install_hear(heap, index.cast(), concurrent, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if c {
        return unsafe {
            crate::guard::run_ffi(err, || {
                let name = crate::f2::storage::root::journal::prims::rel_or_att_name(index, 0)?;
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
    heap: *mut HostRel,
    index: *mut HostRel,
    w0_out: &mut u32,
    w1_out: &mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = leaf::RootOriginEvidence::default();
    let st = unsafe { leaf::f2r_origin_evidence(heap, index.cast(), false, false, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !c.found || !c.in_service {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let w0 = c.first;
    let w1 = c.second;
    let first_trig = c.trigger;
    let h_ok = c.ok;
    let ric = c.ric;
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
    heap: *mut HostRel,
    index: *mut HostRel,
    check_on_deaf: bool,
    witness_out: &mut CTrackWitness,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { hear_whole_info(heap, index, err) } {
        Ok((whole, w, deaf, track_on)) => {
            *witness_out = w;
            *ok_out = (!check_on_deaf || (track_on && !deaf)) && whole;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

unsafe fn trk_set_heard(
    index: *mut HostRel,
    heard: bool,
    witness: u32,
    xid: u32,
    use_top_xid: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut txid = xid;
    if use_top_xid {
        use crate::f2::storage::root::journal::prims::{
            CJrnlXactInfo, sift_f2s3_jrnl_xid_info_try,
        };
        let mut info = CJrnlXactInfo::default();
        let st = unsafe { sift_f2s3_jrnl_xid_info_try(false, true, false, &mut info, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        txid = info.top_xid;
    }
    unsafe { crate::guard::run_ffi(err, || set_heard_inner(index, heard, witness, txid)) }
}

pub(super) unsafe fn sift_f2s3_trk_seal_try(
    heap: *mut HostRel,
    index: *mut HostRel,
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

pub(crate) unsafe fn journal_if_whole(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    let mut witness = CTrackWitness::default();
    let mut whole = false;
    crate::guard::host_try(|eb| unsafe {
        sift_f2s3_trk_trigger_whole_try(heap, index, false, &mut witness, &mut whole, eb)
    })?;
    if whole {
        let _ = unsafe {
            crate::f2::storage::root::journal::ops::make_journal_impl(heap, index, false, 0)?
        };
    }
    Ok(())
}

pub(super) unsafe fn sift_f2s3_trk_seal_step_try(
    index: *mut HostRel,
    allow_rearm: bool,
    allow_probe: bool,
    enqueued_at: i64,
    step_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut env = leaf::RootSealState::default();
    let st = unsafe { leaf::f2r_seal_state(index, &mut env, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !env.ready {
        unsafe { *step_out = SIFT_MSTEP_DONE };
        return SiftStatus::Ok;
    }
    if env.unassignable {
        unsafe { *step_out = SIFT_MSTEP_BUSY };
        return SiftStatus::Ok;
    }
    if !env.valid {
        let busy = env.busy || (enqueued_at != 0 && env.now - enqueued_at < 60 * USECS_PER_SEC);
        unsafe {
            *step_out = if busy {
                SIFT_MSTEP_BUSY
            } else {
                SIFT_MSTEP_DONE
            }
        };
        return SiftStatus::Ok;
    }
    let heap = env.heap;
    if heap.is_null() {
        unsafe { *step_out = MAINT_STEP_GONE };
        return SiftStatus::Ok;
    }
    let res = (|| -> Result<c_int, SiftStatus> {
        let (whole, w, deaf, _) = unsafe { hear_whole_info(heap.cast(), index, err)? };
        if deaf {
            return Ok(SIFT_MSTEP_DONE);
        }
        if !whole {
            if !allow_rearm {
                return Ok(SIFT_MSTEP_DONE);
            }
            let mut rc = 0;
            let st = unsafe { leaf::f2r_hear_step(heap, index.cast(), &mut rc, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let step = rc;
            if step == SIFT_MSTEP_MORE {
                let st2 = unsafe {
                    crate::guard::run_ffi(err, || {
                        let bound =
                            crate::f2::storage::root::journal::identity::peek_bound_att(index)?;
                        if bound != 0 {
                            journal_if_whole(heap.cast(), index)?;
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
        let mut xc = leaf::RootXidBounds::default();
        let st = unsafe { leaf::f2r_xid_bounds(heap, &mut xc, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let oldest = xc.oldest;
        let next_fxid = xc.next;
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
                let st = unsafe { leaf::f2r_snapshot_conflict(index, seal_fxid, err) };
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
                    crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request(
                        index,
                        12, // SIFT_MK_TRACK_PROBE
                        0,
                        core::ptr::null(),
                    );
                }
                return Ok(SIFT_MSTEP_DONE);
            }
            let st = unsafe {
                crate::f2::storage::root::dml::write::track_probe_heap_try(index, heap.cast(), err)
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

        let st = unsafe { leaf::f2r_invalidate(heap, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        Ok(SIFT_MSTEP_DONE)
    })();

    unsafe { leaf::f2r_close_hear(heap) };
    match res {
        Ok(step) => {
            unsafe { *step_out = step };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(super) unsafe fn sift_f2s3_trk_catmemo_begin(
    heap: *mut HostRel,
    index: *mut HostRel,
    heap_oid_out: &mut u32,
    index_oid_out: &mut u32,
) -> u64 {
    let mut c = leaf::RootBeginMemo::default();
    unsafe {
        leaf::f2r_begin_memo(heap, index.cast(), &mut c);
        *heap_oid_out = c.heap_oid;
        *index_oid_out = c.index_oid;
    }
    c.generation
}

pub(super) unsafe fn sift_f2s3_trk_catmemo_valid(r#gen: u64) -> bool {
    unsafe { leaf::f2r_memo_valid(r#gen) }
}

pub(super) unsafe fn sift_f2s3_trk_readiness_info_try(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut c_void,
    info_out: &mut CTrackReadinessInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = leaf::RootSnapshotInfo::default();
            leaf::f2r_snapshot_info(snap, &mut c);
            let serializable = c.serializable;
            let snap_mvcc = c.mvcc;
            let inline_seal = c.inline_seal;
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
                    let mut c2 = leaf::RootReadiness::default();
                    crate::guard::host_try(|eb| {
                        leaf::f2r_readiness(
                            index,
                            heap,
                            snap,
                            m.state_flags,
                            m.track_xid,
                            &mut c2,
                            eb,
                        )
                    })?;
                    info.indisvalid = c2.valid;
                    info.can_inline_try = c2.can_inline;
                    info.index_out = c2.index_out;
                    info.xid_ended_before = c2.ended;
                    info.after_trig_pending = c2.pending;
                }
            }
            *info_out = info;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_trk_inline_seal_try(
    index: *mut HostRel,
    heap: *mut HostRel,
    witness: CTrackWitness,
    track_xid: u32,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = false;
            crate::guard::host_try(|eb| leaf::f2r_removable(heap, witness.xmin, &mut c, eb))?;
            *ok_out = c && try_heard_inner(index, witness.id, track_xid)?;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_trk_seal_ask_try(
    index: *mut HostRel,
    heap: *mut HostRel,
    index_oid_out: &mut u32,
    now_out: &mut i64,
    nap_us_out: &mut i64,
    eligible_out: &mut bool,
    do_enqueue: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if do_enqueue {
        return unsafe { leaf::f2r_enqueue_seal(index, err) };
    }
    let mut c = leaf::RootSealEligibility::default();
    let st = unsafe { leaf::f2r_seal_eligibility(index, heap, &mut c, err) };
    {
        *eligible_out = c.eligible;
        if c.eligible {
            *index_oid_out = c.oid;
            *now_out = c.now;
            *nap_us_out = c.nap_us;
        }
    }
    st
}

pub(super) unsafe fn sift_f2s3_trk_state_try(
    index: *mut HostRel,
    heap_out: *mut *mut HostRel,
    indisvalid_out: &mut bool,
    state_flags_out: &mut u32,
    track_witness_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let m = read_meta_inner(index)?;
            let mut c = leaf::RootOpenHeap::default();
            crate::guard::host_try(|eb| leaf::f2r_open_heap(index, &mut c, eb))?;
            *heap_out = c.heap;
            *indisvalid_out = c.valid;
            *state_flags_out = m.state_flags;
            *track_witness_out = m.track_witness;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_trk_close_heap(heap: *mut sift_abi::HostRel) {
    unsafe { leaf::f2r_close_heap(heap) };
}

unsafe fn read_meta_direct(
    index: *mut HostRel,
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
    index: *mut HostRel,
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
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rc = leaf::RootHearState::default();
    let st = unsafe { leaf::f2r_hear_state(index.cast(), &mut rc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let leaf::RootHearState {
        init,
        track_on,
        has_hear,
    } = rc;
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
            return unsafe { leaf::f2r_remove_hear(index.cast(), err) };
        }
        return SiftStatus::Ok;
    }
    if !init {
        return SiftStatus::Ok;
    }
    let mut oc = core::ptr::null_mut();
    let st = unsafe { leaf::f2r_open_hear(index.cast(), &mut oc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let heap = oc;
    let res = (|| -> Result<(), SiftStatus> {
        let st = unsafe { sift_f2s3_trk_install_try(heap.cast(), index, false, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let m = unsafe { read_meta_direct(index, err)? };
        let (whole, w, deaf, _) = unsafe { hear_whole_info(heap.cast(), index, err)? };
        if !((m.state_flags & SIFT_META_FLAG_DELETES_HEARD) != 0
            && whole
            && w.id == m.track_witness
            && !deaf)
        {
            unsafe { clear_heard_if_set(index, m.state_flags, err)? };
            unsafe {
                crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request(
                    index,
                    crate::f2::storage::compact::exec_core::vac_maint_api::SIFT_MK_TRACK_SEAL,
                    0,
                    core::ptr::null(),
                );
            }
        }
        Ok(())
    })();

    unsafe { leaf::f2r_close_hear(heap.cast()) };
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
