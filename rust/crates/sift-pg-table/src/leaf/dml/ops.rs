use crate::leaf::dml::*;
pub unsafe fn dml_insert_spec_try(
    rel: &sift_abi::HostRel,
    sl: &sift_abi::HostSlot,
    cid: u32,
    tok: u32,
) -> Result<(), sift_host::SiftError> {
    let s = store_open_impl(rel.as_ptr())?;
    let mut k = [0u8; SIFT_BOUND_BYTES];
    crate::leaf::ser_insert_check(rel)?;
    let (cur_x, _, _) = cur_xid_sub_trigs(None)?;
    let t = dml_stage_ver(rel, unsafe { &*s }, sl, cur_x, cid, &mut k)?;
    let by = stage_by(cur_x, 0)?;
    unsafe { crate::leaf::dml::dml_publish_staged_try(rel, &*s, t, ptr::from_ref(&by).cast(), tok) }?;
    pgstat_count_insert(rel, 1)?;
    Ok(())
}
pub unsafe fn dml_complete_spec_try(
    rel: &sift_abi::HostRel,
    sl: &sift_abi::HostSlot,
    ok: bool,
) -> Result<(), sift_host::SiftError> {
    let s = store_open_impl(rel.as_ptr())?;
    let t = sift_f2_pg_slot_tid(sl);
    let nf = sift_tbl_rowlock_spec_done(rel, t, ok)?;
    if !ok {
        let mut ts = ptr::null_mut();
        unsafe { sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&(*s).spec).cast(), &mut ts) }?;
        let (mut rid, mut flags) = (0u32, 0u8);
        unsafe { sift_f2_pg_rel_info(rel.as_ptr(), ptr::null_mut(), &mut rid, ptr::null_mut(), &mut flags) };
        if (flags & 1) == 0 && (flags & (1 << 5)) != 0 {
            sift_tbl_vm_orphan_note(rid);
        }
        let mut canceled = false;
        unsafe { sift_r3_stage_cancel_tid(ts, t, &mut canceled) }?;
        if !canceled {
            let mut k = [0u8; SIFT_BOUND_BYTES];
            dml_key_slot(unsafe { &*s }, sl, t, &mut k)?;
            unsafe { sift_r3_stage_delete_spec_abort(ts, k.as_ptr(), t) }?;
        }
        pgstat_count_delete(rel)?;
    } else {
        if nf {
            unsafe { sift_r3_stage_flush(rel.as_ptr()) }?;
            sift_tbl_rowlock_staged_flushed(rel, t)?;
        }
        if unsafe { sift_tbl_check_publication(rel.as_ptr()) } {
            tbl_log_key(rel, RowChange::Insert(sl))?;
        }
    }
    Ok(())
}
pub unsafe fn dml_fetch_row_scoped_try(
    rel: &sift_abi::HostRel,
    t: *mut CItemPointerData,
    sn: *mut sift_abi::HostSnap,
    sl: &sift_abi::HostSlot,
    o: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _sc = RowScopeGuard::enter(c"sift f2 fetch row")?;
        let ip = *t.cast::<CItemPointerData>();
        let pk = ((u64::from(ip.bi_hi) << 16 | u64::from(ip.bi_lo)) << 16) | u64::from(ip.ip_posid);
        *o = sift_rs_tbl_f2_tuple_fetch_row_version(rel, pk, &*sn, sl)?;
        Ok(())
    }
}
pub unsafe fn dml_tuple_delete_try(
    rel: &sift_abi::HostRel,
    tid: *mut CItemPointerData,
    cid: u32,
    sn: *mut c_void,
    cr: *mut sift_abi::HostSnap,
    flags: (bool, bool),
    tf: *mut crate::leaf::lock::CTmFailureData,
) -> Result<c_int, SiftError> {
    let (wait, mv) = flags;
    unsafe {
        let _sc = RowScopeGuard::enter(c"sift f2 delete row")?;
        let s = store_open_impl(rel.as_ptr())?;
        let store_ref = sift_pg_base::pg::borrow::PgRef::from_raw(s)
            .ok_or_else(|| SiftError::invariant("missing locked row store"))?;
        let ip = *tid.cast::<CItemPointerData>();
        let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
        let pk = (u64::from(blk) << 16) | u64::from(ip.ip_posid);
        let mut loc: CSiftF2Loc = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut wt = false;
        let mut res = sift_tbl_f2_lock_for_modify(
            rel.as_ptr(),
            pk,
            LOCK_TUPLE_EXCLUSIVE,
            wait,
            sn.cast(),
            cid,
            RowLockModifyOut::new(&mut *tf, ptr::null(), &mut wt, ptr::from_mut(&mut loc).cast()),
        );
        if res == TM_OK {
            if !cr.is_null() && dml_cc_fails(rel, &*tid, &*cr)? {
                write_citem(&mut *tf.cast(), pk);
                sift_f2_gbuf_unhold(loc.gb.cast());
                res = TM_UPDATED;
            } else {
                let pub_on = sift_tbl_check_publication(rel.as_ptr());
                let mut key = [0u8; SIFT_BOUND_BYTES];
                let mut old = ptr::null_mut();
                let mut ok = true;
                if pub_on || (*s).spec.nsort > 0 {
                    old = make_single_slot(rel, true)?;
                    let stored = sift_rs_tbl_f2_store_locked_row(rel, store_ref, &mut loc, &*old)?;
                    if !stored {
                        sift_f2_gbuf_unhold(loc.gb.cast());
                        let _ = c_op(11, &mut CSiftF2PgIo { p1: old.cast(), ..Default::default() });
                        res = TM_DELETED;
                        ok = false;
                    } else {
                        dml_key_slot(&*s, &*old, pk, &mut key)?;
                    }
                } else {
                    key = row_key(&(*s).spec, &[], Some(pk))?;
                }
                if ok {
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    sift_tbl_vm_clear(rel.as_ptr(), blk);
                    crate::leaf::ser_op(rel, crate::leaf::Serializable::ConflictIn(pk))?;
                    let mut ts = ptr::null_mut();
                    sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&(*s).spec).cast(), &mut ts)?;
                    let (cur_x, _, _) = cur_xid_sub_trigs(None)?;
                    let by = stage_by(cur_x, cid)?;
                    if mv {
                        sift_r3_stage_delete_update(ts, key.as_ptr(), pk, SIFT_MOVED_PARTITIONS_TID, by)?;
                    } else {
                        sift_r3_stage_delete(ts, key.as_ptr(), pk, by)?;
                    }
                    sift_tbl_f2_record_delete(rel.as_ptr(), pk, cid, mv);
                    if pub_on {
                        tbl_log_key(rel, RowChange::Delete(&*old))?;
                    }
                    if !old.is_null() {
                        let _ = c_op(11, &mut CSiftF2PgIo { p1: old.cast(), ..Default::default() });
                    }
                    pgstat_count_delete(rel)?;
                }
            }
        }
        Ok(res)
    }
}
pub unsafe fn dml_tuple_update_try(
    rel: &sift_abi::HostRel,
    ot: *mut CItemPointerData,
    sl: &sift_abi::HostSlot,
    cid: u32,
    snaps: (*mut c_void, *mut sift_abi::HostSnap),
    wait: bool,
    out: (*mut crate::leaf::lock::CTmFailureData, *mut c_int, *mut c_int),
) -> Result<c_int, SiftError> {
    let (sn, cr) = snaps;
    let (tf, lm_p, ui_p) = out;
    unsafe {
        let _sc = RowScopeGuard::enter(c"sift f2 update row")?;
        let s = store_open_impl(rel.as_ptr())?;
        let store_ref = sift_pg_base::pg::borrow::PgRef::from_raw(s)
            .ok_or_else(|| SiftError::invariant("missing locked row store"))?;
        let ip = *ot.cast::<CItemPointerData>();
        let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
        let op = (u64::from(blk) << 16) | u64::from(ip.ip_posid);
        let mut loc: CSiftF2Loc = sift_pg_base::zero::FromZeros::new_zeroed();
        let old = make_single_slot(rel, true)?;
        let run_res = (|| -> Result<c_int, SiftError> {
            let mut res;
            let mut wt = false;
            let key_attrs = (*tbl_extra(&*s)).key_attrs;
            if !key_attrs.is_null() {
                if let Some(found) = crate::leaf::cache::locate_cached(rel, store_ref, op)? {
                    loc = found;
                    loc.gb = hold_gbuf_try(loc.gb)?;
                    let stored = sift_rs_tbl_f2_store_locked_row(rel, store_ref, &mut loc, &*old)?;
                    if !stored {
                        sift_f2_gbuf_unhold(loc.gb.cast());
                        res = TM_DELETED;
                    } else {
                        let igb = loc.gb;
                        let mut intact = true;
                        for cur_m in sift_pg_base::pg::ast::bms_iter(key_attrs.cast()) {
                            let an = (cur_m as c_int) + FIRST_LOW_INVALID_ATT;
                            if an <= 0 {
                                continue;
                            }
                            let (ov, on) = crate::leaf::slot_fetch::sl_getattr_single_try(&*old, an)?;
                            let (nv, nn) = crate::leaf::slot_fetch::sl_getattr_single_try(sl, an)?;
                            if !att_datum_equal(rel, an as u32, ov, on, nv, nn)? {
                                intact = false;
                                break;
                            }
                        }
                        let lm = if intact { LOCK_TUPLE_NO_KEY_EXCLUSIVE } else { LOCK_TUPLE_EXCLUSIVE };
                        *lm_p = lm;
                        let loc_copy = loc;
                        res = sift_tbl_f2_lock_for_modify(
                            rel.as_ptr(),
                            op,
                            lm,
                            wait,
                            sn.cast(),
                            cid,
                            RowLockModifyOut::new(
                                &mut *tf,
                                ptr::from_ref(&loc_copy).cast(),
                                &mut wt,
                                ptr::from_mut(&mut loc).cast(),
                            ),
                        );
                        sift_f2_gbuf_unhold(igb.cast());
                    }
                } else {
                    res = TM_DELETED;
                }
            } else {
                *lm_p = LOCK_TUPLE_NO_KEY_EXCLUSIVE;
                res = sift_tbl_f2_lock_for_modify(
                    rel.as_ptr(),
                    op,
                    LOCK_TUPLE_NO_KEY_EXCLUSIVE,
                    wait,
                    sn.cast(),
                    cid,
                    RowLockModifyOut::new(&mut *tf, ptr::null(), &mut wt, ptr::from_mut(&mut loc).cast()),
                );
            }
            if res == TM_OK && !cr.is_null() && dml_cc_fails(rel, &*ot, &*cr)? {
                write_citem(&mut *tf.cast(), op);
                sift_f2_gbuf_unhold(loc.gb.cast());
                res = TM_UPDATED;
            }
            if res == TM_OK {
                let gb = &*loc.gb.cast::<crate::types::CSiftF2GranuleBuf>();
                let ext_fl =
                    (*ptr::from_ref(&(*gb.pin).desc).cast::<sift_pg_base::abi::sift_types::CSiftPartDesc>()).ext_flags;
                if (ext_fl & SIFT_PART_EXT_SLAB) != 0 && loc.entry.l0_count < 6 {
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    sift_l0_slab_flush(
                        rel.as_ptr(),
                        loc.entry.part_id,
                        loc.entry.key_lo.as_ptr(),
                        ptr::from_ref(&(*s).spec),
                    );
                    if let Some(found) = crate::leaf::cache::locate_cached(rel, store_ref, op)? {
                        loc = found;
                        loc.gb = hold_gbuf_try(loc.gb)?;
                    } else {
                        res = TM_DELETED;
                    }
                }
            }
            if res == TM_OK {
                sift_f2_pg_gate(SIFT_F2_GATE_LOCKED_FETCH);
                let stored = sift_rs_tbl_f2_store_locked_row(rel, store_ref, &mut loc, &*old)?;
                if !stored {
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    res = TM_DELETED;
                } else {
                    let gb = &*loc.gb.cast::<crate::types::CSiftF2GranuleBuf>();
                    let ext_fl = (*ptr::from_ref(&(*gb.pin).desc)
                        .cast::<sift_pg_base::abi::sift_types::CSiftPartDesc>())
                    .ext_flags;
                    let in_slab = (ext_fl & SIFT_PART_EXT_SLAB) != 0;
                    let mut patch: CSiftColDeltaPlan = sift_pg_base::zero::FromZeros::new_zeroed();
                    if !in_slab {
                        sift_rs_col_delta_plan(
                            rel.as_ptr(),
                            s,
                            ptr::from_ref(&loc).cast(),
                            old.cast(),
                            sl.as_ptr().cast(),
                            ptr::from_mut(&mut patch).cast(),
                        )?;
                    }
                    let use_col_delta = !in_slab && patch.reason == SIFT_CD_OK;
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    sift_tbl_vm_clear(rel.as_ptr(), blk);
                    crate::leaf::ser_op(rel, crate::leaf::Serializable::ConflictIn(op))?;
                    if use_col_delta {
                        sift_rs_col_delta_stage_plan(rel.as_ptr(), ptr::from_ref(&patch).cast(), cid)?;
                        let mut rid = 0u32;
                        sift_tbl_rowlock_mark_col_delta(rel.as_ptr(), op, cid);
                        sift_f2_pg_rel_info(rel.as_ptr(), ptr::null_mut(), &mut rid, ptr::null_mut(), ptr::null_mut());
                        slot_set_tid(sl, op, rid);
                        sift_f2_slot_mark_written(sl, cid);
                        *ui_p = if patch.summarizing { TU_SUMMARIZING } else { TU_NONE };
                    } else {
                        let (mut ok_k, mut nk_k) = ([0u8; SIFT_BOUND_BYTES], [0u8; SIFT_BOUND_BYTES]);
                        dml_key_slot(&*s, &*old, op, &mut ok_k)?;
                        let (cur_x, _, _) = cur_xid_sub_trigs(None)?;
                        let np = dml_stage_ver(rel, &*s, sl, cur_x, cid, &mut nk_k)?;
                        let mut ts = ptr::null_mut();
                        sift_r3_stage_get(rel.as_ptr(), ptr::from_ref(&(*s).spec).cast(), &mut ts)?;
                        let by_u = stage_by(cur_x, cid)?;
                        let by_0 = stage_by(cur_x, 0)?;
                        sift_r3_stage_delete_update(ts, ok_k.as_ptr(), op, np, by_u)?;
                        sift_tbl_f2_record_update(rel.as_ptr(), op, np, cur_x, cid);
                        crate::leaf::dml::dml_publish_staged_try(rel, &*s, np, ptr::from_ref(&by_0).cast(), 0)?;
                        let peek = sift_stage_peek(rel.as_ptr());
                        let bulk_rows = if peek.is_null() { 0 } else { (*peek).bulk_rows };
                        if sift_tbl_rowlock_is_escalated(rel) && bulk_rows == 0 {
                            let mut _ts2 = ptr::null_mut();
                            crate::leaf::dml::bi_stage_bulk_try(rel, s, &mut _ts2)?;
                        }
                        *ui_p = TU_ALL;
                    }
                    if sift_tbl_check_publication(rel.as_ptr()) {
                        tbl_log_key(rel, RowChange::Update { old: &*old, new: sl })?;
                    }
                    pgstat_count_update(rel, use_col_delta)?;
                }
            }
            Ok(res)
        })();
        let _ = c_op(11, &mut CSiftF2PgIo { p1: old.cast(), ..Default::default() });
        run_res
    }
}
pub unsafe fn dml_bulk_add_try(
    b_p: *mut CSiftTblF2Bulk,
    sl: &sift_abi::HostSlot,
    xm: u32,
    cm: u32,
    tid_p: *mut CItemPointerData,
    k_p: *mut u8,
) -> Result<(), sift_host::SiftError> {
    let b = unsafe { &mut *b_p.cast::<CSiftTblF2Bulk>() };
    let mut key = [0u8; SIFT_BOUND_BYTES];
    let pk = dml_stage_ver(unsafe { &*b.rel }, unsafe { &*b.store }, sl, xm, cm, &mut key)?;
    let blk = (pk >> 16) as u32;
    unsafe {
        sift_pg_base::guard::copy_opt(key.as_ptr(), k_p, SIFT_BOUND_BYTES);
        *tid_p.cast::<CItemPointerData>() =
            CItemPointerData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16, ip_posid: (pk & 0xFFFF) as u16 };
    }
    b.nrows += 1;
    crate::leaf::check_interrupts()
}
