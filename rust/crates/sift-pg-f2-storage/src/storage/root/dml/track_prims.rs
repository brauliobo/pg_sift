use crate::f2::consts::{MAINT_STEP_GONE, SIFT_MSTEP_BUSY, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE};
use crate::f2::storage::abi::consts::{SIFT_META_FLAG_DELETES_HEARD, SIFT_META_FLAG_TRACK_PROBED};
use crate::f2::storage::root::dml::track::{CTrackReadinessInfo, CTrackWitness};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::rel::meta_api::{
    set_copy_trigger_inner, set_heard_inner, try_heard_inner,
};
use crate::f2::storage::root::rel::meta_ops::{
    meta_copies_trigger_inner, read_meta_inner, read_meta_now_inner,
};
use crate::f2::storage::root::rel::prims::sift_f2s3_meta_read_direct_try;
use core::ffi::{c_int, c_void};
use sift_abi::pg::{FROZEN_XID, USECS_PER_SEC};
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, host_out};
use sift_pg_base::host_result;

#[inline]
const fn xid_is_normal(x: u32) -> bool {
    x >= 3
}
pub(super) fn trk_reg_xact_cbs(
    xact_cb: unsafe extern "C" fn(),
    subxact_cb: unsafe extern "C" fn(u32),
) {
    unsafe {
        let _ = leaf::f2r_register_track(xact_cb, subxact_cb, &mut SiftErrBuf::default());
    }
}

pub(super) unsafe fn trk_note_info(
    index: *mut HostRel,
    new_tid: *const c_void,
) -> leaf::RootNoteTid {
    let mut c = leaf::RootNoteTid::default();
    unsafe {
        crate::f2::storage::common::pg_rs_call(index, |eb| {
            leaf::f2r_note_tid(index, new_tid, &mut c, eb)
        });
    }
    c
}
pub(super) unsafe fn trk_take_info(
    index: *mut HostRel,
    new_tid: *const c_void,
) -> leaf::RootTakeTid {
    let mut c = leaf::RootTakeTid::default();
    unsafe { leaf::f2r_take_tid(index, new_tid, &mut c) };
    c
}
pub(super) use super::track_host::trk_trigger_rust as sift_f2s3_trk_trigger_try;
unsafe fn hear_whole_info(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(bool, CTrackWitness, bool, bool), SiftError> {
    let c = host_out(leaf::RootHearInfo::default(), |out, err| unsafe {
        leaf::f2r_hear_info(heap, index.cast(), out, err)
    })?;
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
pub(crate) unsafe fn trk_install(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) -> Result<(), SiftError> {
    unsafe {
        let sc = host_out(leaf::RootOriginEvidence::default(), |out, err| {
            leaf::f2r_origin_evidence(heap, index.cast(), true, concurrent, out, err)
        })?;
        if concurrent
            && sc.found
            && sc.in_service
            && sc.whole_address
            && (!sc.ric || sc.trigger != 0)
        {
            if sc.ric && sc.trigger != 0 {
                return set_copy_trigger_inner(index, sc.trigger);
            }
            return Ok(());
        }
        let locked_out = host_out(false, |out, err| {
            leaf::f2r_install_hear(heap, index.cast(), concurrent, out, err)
        })?;
        if locked_out {
            let name = crate::f2::storage::root::journal::prims::rel_or_att_name(index, 0)?;
            return Err(SiftError::new(sift_host::SiftErrorKind::HostSqlState {
                sqlstate: sift_col_am::am_orch::make_sqlstate(b'5', b'5', b'P', b'0', b'3') as u32,
                msg: format!(
                    "could not lock a table to make the track_changes triggers of index \"{name}\""
                ),
                detail: String::new(),
                hint: "Run the statement again.".to_owned(),
            }));
        }
        Ok(())
    }
}
pub(super) unsafe fn trk_swap_witness(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(bool, u32, u32), SiftError> {
    unsafe {
        let c = host_out(leaf::RootOriginEvidence::default(), |out, err| {
            leaf::f2r_origin_evidence(heap, index.cast(), false, false, out, err)
        })?;
        if !c.found || !c.in_service {
            return Ok((false, 0, 0));
        }
        let ok = if !c.ok {
            false
        } else if !c.ric {
            true
        } else if c.trigger == 0 {
            false
        } else {
            meta_copies_trigger_inner(index, c.trigger)?
        };
        Ok((ok, c.first, c.second))
    }
}
pub(crate) unsafe fn trk_trigger_whole(
    heap: *mut HostRel,
    index: *mut HostRel,
    check_on_deaf: bool,
) -> Result<(bool, CTrackWitness), SiftError> {
    let (whole, w, deaf, track_on) = unsafe { hear_whole_info(heap, index) }?;
    Ok(((!check_on_deaf || (track_on && !deaf)) && whole, w))
}
unsafe fn trk_set_heard(
    index: *mut HostRel,
    heard: bool,
    witness: u32,
    xid: u32,
    use_top_xid: bool,
) -> Result<(), SiftError> {
    unsafe {
        let txid = if use_top_xid {
            use crate::f2::storage::root::journal::prims::{
                CJrnlXactInfo, sift_f2s3_jrnl_xid_info_try,
            };
            host_out(CJrnlXactInfo::default(), |out, err| {
                sift_f2s3_jrnl_xid_info_try(false, true, false, out, err)
            })?
            .top_xid
        } else {
            xid
        };
        set_heard_inner(index, heard, witness, txid)
    }
}
pub(super) unsafe fn trk_seal(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let (whole, w, deaf, _) = hear_whole_info(heap, index)?;
        if whole && !deaf {
            return trk_set_heard(index, true, w.id, 0, true);
        }
        Ok(())
    }
}
pub(crate) unsafe fn journal_if_whole(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        if trk_trigger_whole(heap, index, false)?.0 {
            let _ =
                crate::f2::storage::root::journal::ops::make_journal_impl(heap, index, false, 0)?;
        }
        Ok(())
    }
}
pub(super) unsafe fn trk_seal_step(
    index: *mut HostRel,
    allow_rearm: bool,
    allow_probe: bool,
    enqueued_at: i64,
) -> Result<c_int, SiftError> {
    unsafe {
        let env = host_out(leaf::RootSealState::default(), |out, err| {
            leaf::f2r_seal_state(index, out, err)
        })?;
        if !env.ready {
            return Ok(SIFT_MSTEP_DONE);
        }
        if env.unassignable {
            return Ok(SIFT_MSTEP_BUSY);
        }
        if !env.valid {
            let busy = env.busy || (enqueued_at != 0 && env.now - enqueued_at < 60 * USECS_PER_SEC);
            return Ok(if busy {
                SIFT_MSTEP_BUSY
            } else {
                SIFT_MSTEP_DONE
            });
        }
        let heap = env.heap;
        if heap.is_null() {
            return Ok(MAINT_STEP_GONE);
        }
        let res = (|| -> Result<c_int, SiftError> {
            let (whole, w, deaf, _) = hear_whole_info(heap, index)?;
            if deaf {
                return Ok(SIFT_MSTEP_DONE);
            }
            if !whole {
                if !allow_rearm {
                    return Ok(SIFT_MSTEP_DONE);
                }
                let step = host_out(0, |out, err| {
                    leaf::f2r_hear_step(heap, index.cast(), out, err)
                })?;
                if step == SIFT_MSTEP_MORE {
                    let bound = crate::f2::storage::root::journal::identity::peek_bound_att(index)?;
                    if bound != 0 {
                        journal_if_whole(heap, index)?;
                    }
                    let m = read_meta_inner(index)?;
                    if (m.state_flags
                        & (SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED))
                        != 0
                    {
                        set_heard_inner(index, false, 0, 0)?;
                    }
                }
                return Ok(step);
            }
            let m = read_meta_direct(index)?;
            let xc = host_out(leaf::RootXidBounds::default(), |out, err| {
                leaf::f2r_xid_bounds(heap, out, err)
            })?;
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
                    host_result!(leaf::f2r_snapshot_conflict(index, seal_fxid))?;
                    trk_set_heard(index, true, w.id, FROZEN_XID, false)?;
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
                    crate::f2::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request(
                        index,
                        12, // SIFT_MK_TRACK_PROBE
                        0,
                        core::ptr::null(),
                    );
                    return Ok(SIFT_MSTEP_DONE);
                }
                call_host(|err| {
                    crate::f2::storage::root::dml::write::track_probe_heap_try(index, heap, err)
                })?;
                trk_set_heard(index, true, w.id, 0, true)?;
            } else {
                trk_set_heard(index, true, w.id, m.track_xid, m.track_xid == 0)?;
            }
            host_result!(leaf::f2r_invalidate(heap))?;
            Ok(SIFT_MSTEP_DONE)
        })();
        leaf::f2r_close_hear(heap);
        res
    }
}
pub(super) unsafe fn trk_catmemo_begin(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> leaf::RootBeginMemo {
    let mut c = leaf::RootBeginMemo::default();
    unsafe { leaf::f2r_begin_memo(heap, index.cast(), &mut c) };
    c
}
pub(super) fn trk_catmemo_valid(r#gen: u64) -> bool {
    unsafe { leaf::f2r_memo_valid(r#gen) }
}
pub(super) unsafe fn trk_readiness_info(
    index: *mut HostRel,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<CTrackReadinessInfo, SiftError> {
    unsafe {
        let mut c = leaf::RootSnapshotInfo::default();
        leaf::f2r_snapshot_info(snap, &mut c);
        let mut info = CTrackReadinessInfo {
            serializable: c.serializable,
            snap_mvcc: c.mvcc,
            inline_seal: c.inline_seal,
            ..Default::default()
        };
        if !c.serializable && c.mvcc {
            let mut m = SiftColMetaPageData::default();
            let ok = if c.inline_seal {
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
                let c2 = host_out(leaf::RootReadiness::default(), |output, eb| {
                    leaf::f2r_readiness(index, heap, snap, m.state_flags, m.track_xid, output, eb)
                })?;
                info.indisvalid = c2.valid;
                info.can_inline_try = c2.can_inline;
                info.index_out = c2.index_out;
                info.xid_ended_before = c2.ended;
                info.after_trig_pending = c2.pending;
            }
        }
        Ok(info)
    }
}
pub(super) unsafe fn trk_inline_seal(
    index: *mut HostRel,
    heap: *mut HostRel,
    witness: CTrackWitness,
    track_xid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let removable = host_out(false, |output, eb| {
            leaf::f2r_removable(heap, witness.xmin, output, eb)
        })?;
        Ok(removable && try_heard_inner(index, witness.id, track_xid)?)
    }
}

pub(super) unsafe fn trk_seal_eligibility(
    index: *mut HostRel,
    heap: *mut HostRel,
) -> Result<leaf::RootSealEligibility, SiftError> {
    host_out(leaf::RootSealEligibility::default(), |out, err| unsafe {
        leaf::f2r_seal_eligibility(index, heap, out, err)
    })
}
pub(super) unsafe fn trk_enqueue_seal(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe { host_result!(leaf::f2r_enqueue_seal(index)) }
}
pub(super) unsafe fn trk_state(
    index: *mut HostRel,
) -> Result<(*mut HostRel, bool, u32, u32), SiftError> {
    unsafe {
        let m = read_meta_inner(index)?;
        let c = host_out(leaf::RootOpenHeap::default(), |output, eb| {
            leaf::f2r_open_heap(index, output, eb)
        })?;
        Ok((c.heap, c.valid, m.state_flags, m.track_witness))
    }
}
pub(super) unsafe fn trk_close_heap(heap: *mut HostRel) {
    unsafe { leaf::f2r_close_heap(heap) };
}
unsafe fn read_meta_direct(index: *mut HostRel) -> Result<SiftColMetaPageData, SiftError> {
    let mut m = SiftColMetaPageData::default();
    unsafe { host_result!(sift_f2s3_meta_read_direct_try(index, &mut m)) }?;
    Ok(m)
}
unsafe fn clear_heard_if_set(index: *mut HostRel, state_flags: u32) -> Result<(), SiftError> {
    if (state_flags & (SIFT_META_FLAG_DELETES_HEARD | SIFT_META_FLAG_TRACK_PROBED)) != 0 {
        unsafe { trk_set_heard(index, false, 0, 0, false) }?;
    }
    Ok(())
}
pub(super) unsafe fn trk_reconcile(index: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let leaf::RootHearState {
            init,
            track_on,
            has_hear,
        } = host_out(leaf::RootHearState::default(), |out, err| {
            leaf::f2r_hear_state(index.cast(), out, err)
        })?;
        if !track_on {
            if init {
                let m = read_meta_direct(index)?;
                clear_heard_if_set(index, m.state_flags)?;
            }
            if has_hear {
                host_result!(leaf::f2r_remove_hear(index.cast()))?;
            }
            return Ok(());
        }
        if !init {
            return Ok(());
        }
        let heap = host_out(core::ptr::null_mut(), |out, err| {
            leaf::f2r_open_hear(index.cast(), out, err)
        })?;
        let res = (|| -> Result<(), SiftError> {
            trk_install(heap.cast(), index, false)?;
            let m = read_meta_direct(index)?;
            let (whole, w, deaf, _) = hear_whole_info(heap.cast(), index)?;
            if !((m.state_flags & SIFT_META_FLAG_DELETES_HEARD) != 0
                && whole
                && w.id == m.track_witness
                && !deaf)
            {
                clear_heard_if_set(index, m.state_flags)?;
                crate::f2::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request(
                    index,
                    crate::f2::storage::compact::runner::vac::maint_api::SIFT_MK_TRACK_SEAL,
                    0,
                    core::ptr::null(),
                );
            }
            Ok(())
        })();
        leaf::f2r_close_hear(heap.cast());
        res
    }
}
