use crate::leaf::dml::*;
fn dml_store_locked_row(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    loc: &mut CSiftF2Loc,
    slot: *mut sift_abi::HostSlot,
) -> Result<bool, SiftError> {
    let mut stored = false;
    unsafe {
        sift_rs_tbl_f2_store_locked_row(rel, s.cast(), ptr::from_mut(loc).cast(), slot, &mut stored)
    }?;
    Ok(stored)
}
pub unsafe fn dml_insert_spec_try(
    rel: *mut sift_abi::HostRel,
    sl: *mut sift_abi::HostSlot,
    cid: u32,
    tok: u32,
) -> Result<(), sift_host::SiftError> {
    let s = store_open_impl(rel)?;
    let mut k = [0u8; SIFT_BOUND_BYTES];
    crate::leaf::ser_insert_check(rel)?;
    let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
    let t = dml_stage_ver(rel, s, sl, cur_x, cid, &mut k)?;
    let by = stage_by(cur_x, 0)?;
    unsafe {
        crate::leaf::dml::dml_publish_staged_try(rel, &*s, t, ptr::from_ref(&by).cast(), tok)
    }?;
    d_op(
        4,
        &mut CSiftF2PgIo {
            p0: rel.cast(),
            a: 0,
            u0: 1,
            ..Default::default()
        },
    )?;
    Ok(())
}
pub unsafe fn dml_complete_spec_try(
    rel: *mut sift_abi::HostRel,
    sl: *mut sift_abi::HostSlot,
    ok: bool,
) -> Result<(), sift_host::SiftError> {
    let s = store_open_impl(rel)?;
    let t = unsafe { sift_f2_pg_slot_tid(sl) };
    let nf = unsafe { sift_tbl_rowlock_spec_done(rel, t, ok) };
    if !ok {
        let mut ts = ptr::null_mut();
        unsafe { sift_r3_stage_get(rel, ptr::from_ref(&(*s).spec).cast(), &mut ts) }?;
        let (mut rid, mut flags) = (0u32, 0u8);
        unsafe { sift_f2_pg_rel_info(rel, ptr::null_mut(), &mut rid, ptr::null_mut(), &mut flags) };
        if (flags & 1) == 0 && (flags & (1 << 5)) != 0 {
            sift_tbl_vm_orphan_note(rid);
        }
        let mut canceled = false;
        unsafe { sift_r3_stage_cancel_tid(ts, t, &mut canceled) }?;
        if !canceled {
            let mut k = [0u8; SIFT_BOUND_BYTES];
            dml_key_slot(s, sl, t, &mut k)?;
            unsafe { sift_r3_stage_delete_spec_abort(ts, k.as_ptr(), t) }?;
        }
        d_op(
            4,
            &mut CSiftF2PgIo {
                p0: rel.cast(),
                a: 1,
                ..Default::default()
            },
        )?;
    } else {
        if nf {
            unsafe { sift_r3_stage_flush(rel) }?;
            unsafe { sift_tbl_rowlock_staged_flushed(rel, t) };
        }
        if unsafe { sift_tbl_check_publication(rel) } {
            d_op(
                6,
                &mut CSiftF2PgIo {
                    p0: rel.cast(),
                    p1: sl.cast(),
                    a: SIFT_TBL_ACT_INSERT,
                    ..Default::default()
                },
            )?;
        }
    }
    Ok(())
}
pub unsafe fn dml_fetch_row_scoped_try(
    rel: *mut sift_abi::HostRel,
    t: *mut CItemPointerData,
    sn: *mut sift_abi::HostSnap,
    sl: *mut sift_abi::HostSlot,
    o: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _sc = RowScopeGuard::enter(c"sift f2 fetch row")?;
        let ip = *t.cast::<CItemPointerData>();
        let pk = ((u64::from(ip.bi_hi) << 16 | u64::from(ip.bi_lo)) << 16) | u64::from(ip.ip_posid);
        sift_rs_tbl_f2_tuple_fetch_row_version(rel, pk, sn, sl, o)
    }
}
#[derive(Debug)]
pub struct DmlTupleDeleteTryArgs {
    pub rel: *mut sift_abi::HostRel,
    pub tid: *mut CItemPointerData,
    pub cid: u32,
    pub sn: *mut c_void,
    pub cr: *mut sift_abi::HostSnap,
    pub wait: bool,
    pub tf: *mut crate::leaf::lock::CTmFailureData,
    pub mv: bool,
}
pub unsafe fn dml_tuple_delete_try(
    DmlTupleDeleteTryArgs {
        rel,
        tid,
        cid,
        sn,
        cr,
        wait,
        tf,
        mv,
    }: DmlTupleDeleteTryArgs,
) -> Result<c_int, SiftError> {
    unsafe {
        let _sc = RowScopeGuard::enter(c"sift f2 delete row")?;
        let s = store_open_impl(rel)?;
        let ip = *tid.cast::<CItemPointerData>();
        let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
        let pk = (u64::from(blk) << 16) | u64::from(ip.ip_posid);
        let mut loc: CSiftF2Loc = core::mem::zeroed();
        let mut wt = false;
        let mut res = sift_tbl_f2_lock_for_modify(
            rel,
            pk,
            LOCK_TUPLE_EXCLUSIVE,
            wait,
            sn.cast(),
            cid,
            SiftTblF2LockForModifyArgs::new(
                tf,
                ptr::null(),
                &mut wt,
                ptr::from_mut(&mut loc).cast(),
            ),
        );
        if res == TM_OK {
            if !cr.is_null() && dml_cc_fails(rel, tid, cr.cast())? {
                d_op(
                    11,
                    &mut CSiftF2PgIo {
                        p1: tf.cast(),
                        u0: pk,
                        ..Default::default()
                    },
                )?;
                sift_f2_gbuf_unhold(loc.gb.cast());
                res = TM_UPDATED;
            } else {
                let pub_on = sift_tbl_check_publication(rel);
                let mut key = [0u8; SIFT_BOUND_BYTES];
                let mut old = ptr::null_mut();
                let mut ok = true;
                if pub_on || (*s).spec.nsort > 0 {
                    let mut sio = CSiftF2PgIo {
                        p0: rel.cast(),
                        b0: true,
                        ..Default::default()
                    };
                    d_op(7, &mut sio)?;
                    old = sio.p1;
                    let stored = dml_store_locked_row(rel, s.cast(), &mut loc, old.cast())?;
                    if !stored {
                        sift_f2_gbuf_unhold(loc.gb.cast());
                        let _ = c_op(
                            11,
                            &mut CSiftF2PgIo {
                                p1: old,
                                ..Default::default()
                            },
                        );
                        res = TM_DELETED;
                        ok = false;
                    } else {
                        dml_key_slot(s, old.cast(), pk, &mut key)?;
                    }
                } else {
                    sift_r3_row_key(
                        ptr::from_ref(&(*s).spec).cast(),
                        ptr::null(),
                        pk,
                        true,
                        key.as_mut_ptr(),
                    )?;
                }
                if ok {
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    sift_tbl_vm_clear(rel, blk);
                    crate::leaf::serializable_check(rel, ptr::null_mut(), pk, 4)?;
                    let mut ts = ptr::null_mut();
                    sift_r3_stage_get(rel, ptr::from_ref(&(*s).spec).cast(), &mut ts)?;
                    let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
                    let by = stage_by(cur_x, cid)?;
                    if mv {
                        sift_r3_stage_delete_update(
                            ts,
                            key.as_ptr(),
                            pk,
                            SIFT_MOVED_PARTITIONS_TID,
                            by,
                        )?;
                    } else {
                        sift_r3_stage_delete(ts, key.as_ptr(), pk, by)?;
                    }
                    sift_tbl_f2_record_delete(rel, pk, cid, mv);
                    if pub_on {
                        d_op(
                            6,
                            &mut CSiftF2PgIo {
                                p0: rel.cast(),
                                p2: old,
                                a: SIFT_TBL_ACT_DELETE,
                                ..Default::default()
                            },
                        )?;
                    }
                    if !old.is_null() {
                        let _ = c_op(
                            11,
                            &mut CSiftF2PgIo {
                                p1: old,
                                ..Default::default()
                            },
                        );
                    }
                    d_op(
                        4,
                        &mut CSiftF2PgIo {
                            p0: rel.cast(),
                            a: 1,
                            ..Default::default()
                        },
                    )?;
                }
            }
        }
        Ok(res)
    }
}
#[derive(Debug)]
pub struct DmlTupleUpdateTryArgs {
    pub rel: *mut sift_abi::HostRel,
    pub ot: *mut CItemPointerData,
    pub sl: *mut sift_abi::HostSlot,
    pub cid: u32,
    pub sn: *mut c_void,
    pub cr: *mut sift_abi::HostSnap,
    pub wait: bool,
    pub tf: *mut crate::leaf::lock::CTmFailureData,
    pub lm_p: *mut c_int,
    pub ui_p: *mut c_int,
}
pub unsafe fn dml_tuple_update_try(
    DmlTupleUpdateTryArgs {
        rel,
        ot,
        sl,
        cid,
        sn,
        cr,
        wait,
        tf,
        lm_p,
        ui_p,
    }: DmlTupleUpdateTryArgs,
) -> Result<c_int, SiftError> {
    unsafe {
        let _sc = RowScopeGuard::enter(c"sift f2 update row")?;
        let s = store_open_impl(rel)?;
        let ip = *ot.cast::<CItemPointerData>();
        let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
        let op = (u64::from(blk) << 16) | u64::from(ip.ip_posid);
        let mut loc: CSiftF2Loc = core::mem::zeroed();
        let mut sio = CSiftF2PgIo {
            p0: rel.cast(),
            b0: true,
            ..Default::default()
        };
        d_op(7, &mut sio)?;
        let old = sio.p1;
        let run_res = (|| -> Result<c_int, SiftError> {
            let mut res;
            let mut wt = false;
            let key_attrs = (*tbl_extra(&*s)).key_attrs;
            let mut empty_io = CSiftF2PgIo {
                cp0: key_attrs,
                b0: true,
                ..Default::default()
            };
            d_op(8, &mut empty_io)?;
            if !empty_io.b1 {
                let found = crate::leaf::locate_cached_read_res(rel, s, op, &mut loc)?;
                if !found {
                    res = TM_DELETED;
                } else {
                    loc.gb = hold_gbuf_try(loc.gb)?;
                    let stored = dml_store_locked_row(rel, s.cast(), &mut loc, old.cast())?;
                    if !stored {
                        sift_f2_gbuf_unhold(loc.gb.cast());
                        res = TM_DELETED;
                    } else {
                        let igb = loc.gb;
                        let mut intact = true;
                        let mut cur_m = -1i64;
                        loop {
                            let mut mio = CSiftF2PgIo {
                                cp0: key_attrs,
                                i0: cur_m,
                                b0: false,
                                ..Default::default()
                            };
                            d_op(8, &mut mio)?;
                            if mio.i0 < 0 {
                                break;
                            }
                            cur_m = mio.i0;
                            let an = (cur_m as c_int) + FIRST_LOW_INVALID_ATT;
                            if an <= 0 {
                                continue;
                            }
                            let (mut on, mut nn, mut ov, mut nv) = (false, false, 0usize, 0usize);
                            crate::leaf::slot_fetch::sl_getattr_single_try(
                                old, an, &mut on, &mut ov,
                            )?;
                            crate::leaf::slot_fetch::sl_getattr_single_try(
                                sl.cast(),
                                an,
                                &mut nn,
                                &mut nv,
                            )?;
                            let mut eq = CSiftF2PgIo {
                                p0: rel.cast(),
                                a: an as u32,
                                u0: ov as u64,
                                u1: nv as u64,
                                b1: on,
                                b2: nn,
                                ..Default::default()
                            };
                            d_op(9, &mut eq)?;
                            if !eq.b0 {
                                intact = false;
                                break;
                            }
                        }
                        let lm = if intact {
                            LOCK_TUPLE_NO_KEY_EXCLUSIVE
                        } else {
                            LOCK_TUPLE_EXCLUSIVE
                        };
                        *lm_p = lm;
                        let loc_copy = loc;
                        res = sift_tbl_f2_lock_for_modify(
                            rel,
                            op,
                            lm,
                            wait,
                            sn.cast(),
                            cid,
                            SiftTblF2LockForModifyArgs::new(
                                tf,
                                ptr::from_ref(&loc_copy).cast(),
                                &mut wt,
                                ptr::from_mut(&mut loc).cast(),
                            ),
                        );
                        sift_f2_gbuf_unhold(igb.cast());
                    }
                }
            } else {
                *lm_p = LOCK_TUPLE_NO_KEY_EXCLUSIVE;
                res = sift_tbl_f2_lock_for_modify(
                    rel,
                    op,
                    LOCK_TUPLE_NO_KEY_EXCLUSIVE,
                    wait,
                    sn.cast(),
                    cid,
                    SiftTblF2LockForModifyArgs::new(
                        tf,
                        ptr::null(),
                        &mut wt,
                        ptr::from_mut(&mut loc).cast(),
                    ),
                );
            }
            if res == TM_OK && !cr.is_null() && dml_cc_fails(rel, ot, cr.cast())? {
                d_op(
                    11,
                    &mut CSiftF2PgIo {
                        p1: tf.cast(),
                        u0: op,
                        ..Default::default()
                    },
                )?;
                sift_f2_gbuf_unhold(loc.gb.cast());
                res = TM_UPDATED;
            }
            if res == TM_OK {
                let gb = &*loc.gb.cast::<crate::types::CSiftF2GranuleBuf>();
                let ext_fl = (*ptr::from_ref(&(*gb.pin).desc)
                    .cast::<sift_pg_base::abi::sift_types::CSiftPartDesc>())
                .ext_flags;
                if (ext_fl & SIFT_PART_EXT_SLAB) != 0 && loc.entry.l0_count < 6 {
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    sift_l0_slab_flush(
                        rel,
                        loc.entry.part_id,
                        loc.entry.key_lo.as_ptr(),
                        ptr::from_ref(&(*s).spec),
                    );
                    let found = crate::leaf::locate_cached_read_res(rel, s, op, &mut loc)?;
                    if !found {
                        res = TM_DELETED;
                    } else {
                        loc.gb = hold_gbuf_try(loc.gb)?;
                    }
                }
            }
            if res == TM_OK {
                sift_f2_pg_gate(SIFT_F2_GATE_LOCKED_FETCH);
                let stored = dml_store_locked_row(rel, s.cast(), &mut loc, old.cast())?;
                if !stored {
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    res = TM_DELETED;
                } else {
                    let gb = &*loc.gb.cast::<crate::types::CSiftF2GranuleBuf>();
                    let ext_fl = (*ptr::from_ref(&(*gb.pin).desc)
                        .cast::<sift_pg_base::abi::sift_types::CSiftPartDesc>())
                    .ext_flags;
                    let in_slab = (ext_fl & SIFT_PART_EXT_SLAB) != 0;
                    let mut patch: CSiftColDeltaPlan = core::mem::zeroed();
                    if !in_slab {
                        sift_rs_col_delta_plan(
                            rel,
                            s,
                            ptr::from_ref(&loc).cast(),
                            old,
                            sl.cast(),
                            ptr::from_mut(&mut patch).cast(),
                        )?;
                    }
                    let use_col_delta = !in_slab && patch.reason == SIFT_CD_OK;
                    sift_f2_gbuf_unhold(loc.gb.cast());
                    sift_tbl_vm_clear(rel, blk);
                    crate::leaf::serializable_check(rel, ptr::null_mut(), op, 4)?;
                    if use_col_delta {
                        sift_rs_col_delta_stage_plan(rel, ptr::from_ref(&patch).cast(), cid)?;
                        let mut rid = 0u32;
                        sift_tbl_rowlock_mark_col_delta(rel, op, cid);
                        sift_f2_pg_rel_info(
                            rel,
                            ptr::null_mut(),
                            &mut rid,
                            ptr::null_mut(),
                            ptr::null_mut(),
                        );
                        d_op(
                            2,
                            &mut CSiftF2PgIo {
                                p1: sl.cast(),
                                u0: op,
                                a: rid,
                                ..Default::default()
                            },
                        )?;
                        sift_f2_slot_mark_written(sl.cast(), cid);
                        *ui_p = if patch.summarizing {
                            TU_SUMMARIZING
                        } else {
                            TU_NONE
                        };
                    } else {
                        let (mut ok_k, mut nk_k) =
                            ([0u8; SIFT_BOUND_BYTES], [0u8; SIFT_BOUND_BYTES]);
                        dml_key_slot(s, old.cast(), op, &mut ok_k)?;
                        let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
                        let np = dml_stage_ver(rel, s, sl, cur_x, cid, &mut nk_k)?;
                        let mut ts = ptr::null_mut();
                        sift_r3_stage_get(rel, ptr::from_ref(&(*s).spec).cast(), &mut ts)?;
                        let by_u = stage_by(cur_x, cid)?;
                        let by_0 = stage_by(cur_x, 0)?;
                        sift_r3_stage_delete_update(ts, ok_k.as_ptr(), op, np, by_u)?;
                        sift_tbl_f2_record_update(rel, op, np, cur_x, cid);
                        crate::leaf::dml::dml_publish_staged_try(
                            rel,
                            &*s,
                            np,
                            ptr::from_ref(&by_0).cast(),
                            0,
                        )?;
                        let peek = sift_stage_peek(rel);
                        let bulk_rows = if peek.is_null() {
                            0
                        } else {
                            *peek.byte_add(576).cast::<u32>()
                        };
                        if sift_tbl_rowlock_is_escalated(rel) && bulk_rows == 0 {
                            let mut _ts2 = ptr::null_mut();
                            crate::leaf::dml::bi_stage_bulk_try(rel, s, &mut _ts2)?;
                        }
                        *ui_p = TU_ALL;
                    }
                    if sift_tbl_check_publication(rel) {
                        d_op(
                            6,
                            &mut CSiftF2PgIo {
                                p0: rel.cast(),
                                p1: sl.cast(),
                                p2: old,
                                a: SIFT_TBL_ACT_UPDATE,
                                ..Default::default()
                            },
                        )?;
                    }
                    d_op(
                        4,
                        &mut CSiftF2PgIo {
                            p0: rel.cast(),
                            a: 2,
                            b0: use_col_delta,
                            ..Default::default()
                        },
                    )?;
                }
            }
            Ok(res)
        })();
        let _ = c_op(
            11,
            &mut CSiftF2PgIo {
                p1: old,
                ..Default::default()
            },
        );
        run_res
    }
}
pub unsafe fn dml_bulk_add_try(
    b_p: *mut CSiftTblF2Bulk,
    sl: *mut sift_abi::HostSlot,
    xm: u32,
    cm: u32,
    tid_p: *mut CItemPointerData,
    k_p: *mut u8,
) -> Result<(), sift_host::SiftError> {
    let b = unsafe { &mut *b_p.cast::<CSiftTblF2Bulk>() };
    let mut key = [0u8; SIFT_BOUND_BYTES];
    let pk = dml_stage_ver(b.rel, b.store, sl, xm, cm, &mut key)?;
    let blk = (pk >> 16) as u32;
    unsafe {
        ptr::copy_nonoverlapping(key.as_ptr(), k_p, SIFT_BOUND_BYTES);
        *tid_p.cast::<CItemPointerData>() = CItemPointerData {
            bi_hi: (blk >> 16) as u16,
            bi_lo: blk as u16,
            ip_posid: (pk & 0xFFFF) as u16,
        };
    }
    b.nrows += 1;
    crate::leaf::check_interrupts()
}
