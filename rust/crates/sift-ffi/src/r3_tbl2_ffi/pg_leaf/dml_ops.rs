use super::*;

fn dml_store_locked_row(
    rel: *mut c_void,
    s: *mut c_void,
    loc: &mut CSiftF2Loc,
    slot: *mut c_void,
) -> Result<bool, SiftError> {
    let mut stored = false;
    host_try(|eb| unsafe {
        sift_rs_tbl_f2_store_locked_row(rel, s, ptr::from_mut(loc).cast(), slot, &mut stored, eb)
    })?;
    Ok(stored)
}

pub(crate) unsafe fn dml_insert_spec_try(
    rel: *mut c_void,
    sl: *mut c_void,
    cid: u32,
    tok: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = store_open_impl(rel)?;
        let mut k = [0u8; SIFT_BOUND_BYTES];
        crate::r3_tbl2_ffi::pg_leaf::ser_insert_check(rel)?;
        let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
        let t = dml_stage_ver(rel, s.cast(), sl, cur_x, cid, &mut k)?;
        let by = stage_by(cur_x, 0)?;
        host_try(|eb| unsafe {
            sift_rs_tbl_f2_publish_staged(rel, s.cast(), t, ptr::from_ref(&by).cast(), tok, eb)
        })?;
        d_op(
            4,
            &mut CSiftF2PgIo {
                p0: rel,
                a: 0,
                u0: 1,
                ..Default::default()
            },
        )?;
        Ok(())
    })
}

pub(crate) unsafe fn dml_complete_spec_try(
    rel: *mut c_void,
    sl: *mut c_void,
    ok: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = store_open_impl(rel)?;
        let t = unsafe { sift_f2_pg_slot_tid(sl) };
        let nf = unsafe { sift_tbl_rowlock_spec_done(rel, t, ok) };
        if !ok {
            let mut ts = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_r3_stage_get(rel, ptr::from_ref(&(*s).spec).cast(), &mut ts, eb)
            })?;
            let (mut rid, mut flags) = (0u32, 0u8);
            unsafe {
                sift_f2_pg_rel_info(rel, ptr::null_mut(), &mut rid, ptr::null_mut(), &mut flags)
            };
            if (flags & 1) == 0 && (flags & (1 << 5)) != 0 {
                unsafe { sift_tbl_vm_orphan_note(rid) };
            }
            let mut canceled = false;
            host_try(|eb| unsafe { sift_r3_stage_cancel_tid(ts, t, &mut canceled, eb) })?;
            if !canceled {
                let mut k = [0u8; SIFT_BOUND_BYTES];
                dml_key_slot(s.cast(), sl, t, &mut k)?;
                host_try(|eb| unsafe { sift_r3_stage_delete_spec_abort(ts, k.as_ptr(), t, eb) })?;
            }
            d_op(
                4,
                &mut CSiftF2PgIo {
                    p0: rel,
                    a: 1,
                    ..Default::default()
                },
            )?;
        } else {
            if nf {
                host_try(|eb| unsafe { sift_r3_stage_flush(rel, eb) })?;
                unsafe { sift_tbl_rowlock_staged_flushed(rel, t) };
            }
            if unsafe { sift_tbl_check_publication(rel) } {
                d_op(
                    6,
                    &mut CSiftF2PgIo {
                        p0: rel,
                        p1: sl,
                        a: SIFT_TBL_OP_INSERT,
                        ..Default::default()
                    },
                )?;
            }
        }
        Ok(())
    })
}

pub(crate) unsafe fn dml_fetch_row_scoped_try(
    rel: *mut c_void,
    t: *mut c_void,
    sn: *mut c_void,
    sl: *mut c_void,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _sc = RowScopeGuard::enter(c"sift f2 fetch row")?;
        let ip = unsafe { *t.cast::<CItemPointerData>() };
        let pk = ((u64::from(ip.bi_hi) << 16 | u64::from(ip.bi_lo)) << 16) | u64::from(ip.ip_posid);
        host_try(|eb| unsafe { sift_rs_tbl_f2_tuple_fetch_row_version(rel, pk, sn, sl, o, eb) })
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dml_tuple_delete_try(
    rel: *mut c_void,
    tid: *mut c_void,
    cid: u32,
    sn: *mut c_void,
    cr: *mut c_void,
    wait: bool,
    tf: *mut c_void,
    mv: bool,
    o: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _sc = RowScopeGuard::enter(c"sift f2 delete row")?;
        let s = store_open_impl(rel)?;
        let ip = unsafe { *tid.cast::<CItemPointerData>() };
        let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
        let pk = (u64::from(blk) << 16) | u64::from(ip.ip_posid);
        let mut loc: CSiftF2Loc = unsafe { zeroed() };
        let mut wt = false;
        let mut res = unsafe {
            sift_tbl_f2_lock_for_modify(
                rel,
                pk,
                LOCK_TUPLE_EXCLUSIVE,
                wait,
                sn,
                cid,
                tf,
                ptr::null(),
                &mut wt,
                ptr::from_mut(&mut loc).cast(),
            )
        };
        if res == TM_OK {
            if !cr.is_null() && dml_cc_fails(rel, tid, cr)? {
                d_op(
                    11,
                    &mut CSiftF2PgIo {
                        p1: tf,
                        u0: pk,
                        ..Default::default()
                    },
                )?;
                unsafe { sift_f2_gbuf_unhold(loc.gb) };
                res = TM_UPDATED;
            } else {
                let pub_on = unsafe { sift_tbl_check_publication(rel) };
                let mut key = [0u8; SIFT_BOUND_BYTES];
                let mut old = ptr::null_mut();
                let mut ok = true;
                if pub_on || unsafe { (*s).spec.nsort } > 0 {
                    let mut sio = CSiftF2PgIo {
                        p0: rel,
                        b0: true,
                        ..Default::default()
                    };
                    d_op(7, &mut sio)?;
                    old = sio.p1;
                    let stored = dml_store_locked_row(rel, s.cast(), &mut loc, old)?;
                    if !stored {
                        unsafe { sift_f2_gbuf_unhold(loc.gb) };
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
                        dml_key_slot(s.cast(), old, pk, &mut key)?;
                    }
                } else {
                    host_try(|eb| unsafe {
                        sift_r3_row_key(
                            ptr::from_ref(&(*s).spec).cast(),
                            ptr::null(),
                            pk,
                            true,
                            key.as_mut_ptr(),
                            eb,
                        )
                    })?;
                }
                if ok {
                    unsafe {
                        sift_f2_gbuf_unhold(loc.gb);
                        sift_tbl_vm_clear(rel, blk);
                    }
                    host_try(|eb| unsafe {
                        sift_f2_pg_ser_op_try(rel, ptr::null_mut(), pk, 4, ptr::null_mut(), eb)
                    })?;
                    let mut ts = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_r3_stage_get(rel, ptr::from_ref(&(*s).spec).cast(), &mut ts, eb)
                    })?;
                    let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
                    let by = stage_by(cur_x, cid)?;
                    if mv {
                        host_try(|eb| unsafe {
                            sift_r3_stage_delete_update(
                                ts,
                                key.as_ptr(),
                                pk,
                                SIFT_MOVED_PARTITIONS_TID,
                                by,
                                eb,
                            )
                        })?;
                    } else {
                        host_try(|eb| unsafe {
                            sift_r3_stage_delete(ts, key.as_ptr(), pk, by, eb)
                        })?;
                    }
                    unsafe { sift_tbl_f2_record_delete(rel, pk, cid, mv) };
                    if pub_on {
                        d_op(
                            6,
                            &mut CSiftF2PgIo {
                                p0: rel,
                                p2: old,
                                a: SIFT_TBL_OP_DELETE,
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
                            p0: rel,
                            a: 1,
                            ..Default::default()
                        },
                    )?;
                }
            }
        }
        unsafe { *o = res };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn dml_tuple_update_try(
    rel: *mut c_void,
    ot: *mut c_void,
    sl: *mut c_void,
    cid: u32,
    sn: *mut c_void,
    cr: *mut c_void,
    wait: bool,
    tf: *mut c_void,
    lm_p: *mut c_int,
    ui_p: *mut c_int,
    o: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let _sc = RowScopeGuard::enter(c"sift f2 update row")?;
        let s = store_open_impl(rel)?;
        let ip = unsafe { *ot.cast::<CItemPointerData>() };
        let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
        let op = (u64::from(blk) << 16) | u64::from(ip.ip_posid);
        let mut loc: CSiftF2Loc = unsafe { zeroed() };
        let mut sio = CSiftF2PgIo {
            p0: rel,
            b0: true,
            ..Default::default()
        };
        d_op(7, &mut sio)?;
        let old = sio.p1;
        let run_res = (|| -> Result<c_int, SiftError> {
            let mut res = TM_OK;
            let mut wt = false;
            let key_attrs = unsafe { (*tbl_extra(s.cast())).key_attrs };
            let mut empty_io = CSiftF2PgIo {
                cp0: key_attrs,
                b0: true,
                ..Default::default()
            };
            d_op(8, &mut empty_io)?;
            if !empty_io.b1 {
                let found = crate::r3_tbl2_ffi::pg_leaf::locate_cached_read_res(
                    rel,
                    s.cast(),
                    op,
                    &mut loc,
                )?;
                if !found {
                    res = TM_DELETED;
                } else {
                    loc.gb = hold_gbuf_try(loc.gb)?;
                    let stored = dml_store_locked_row(rel, s.cast(), &mut loc, old)?;
                    if !stored {
                        unsafe { sift_f2_gbuf_unhold(loc.gb) };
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
                            host_try(|eb| unsafe {
                                sift_rs_f2_slot_getattr_single(old, an, &mut on, &mut ov, eb)
                            })?;
                            host_try(|eb| unsafe {
                                sift_rs_f2_slot_getattr_single(sl, an, &mut nn, &mut nv, eb)
                            })?;
                            let mut eq = CSiftF2PgIo {
                                p0: rel,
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
                        unsafe { *lm_p = lm };
                        let loc_copy = loc;
                        res = unsafe {
                            sift_tbl_f2_lock_for_modify(
                                rel,
                                op,
                                lm,
                                wait,
                                sn,
                                cid,
                                tf,
                                ptr::from_ref(&loc_copy).cast(),
                                &mut wt,
                                ptr::from_mut(&mut loc).cast(),
                            )
                        };
                        unsafe { sift_f2_gbuf_unhold(igb) };
                    }
                }
            } else {
                unsafe { *lm_p = LOCK_TUPLE_NO_KEY_EXCLUSIVE };
                res = unsafe {
                    sift_tbl_f2_lock_for_modify(
                        rel,
                        op,
                        LOCK_TUPLE_NO_KEY_EXCLUSIVE,
                        wait,
                        sn,
                        cid,
                        tf,
                        ptr::null(),
                        &mut wt,
                        ptr::from_mut(&mut loc).cast(),
                    )
                };
            }
            if res == TM_OK && !cr.is_null() && dml_cc_fails(rel, ot, cr)? {
                d_op(
                    11,
                    &mut CSiftF2PgIo {
                        p1: tf,
                        u0: op,
                        ..Default::default()
                    },
                )?;
                unsafe { sift_f2_gbuf_unhold(loc.gb) };
                res = TM_UPDATED;
            }
            if res == TM_OK {
                let gb = unsafe {
                    &*loc
                        .gb
                        .cast::<crate::f2_storage::store::types_scan::CSiftF2GranuleBuf>()
                };
                let ext_fl = unsafe {
                    (*ptr::from_ref(&(*gb.pin).desc)
                        .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartDesc>())
                    .ext_flags
                };
                if (ext_fl & SIFT_PART_EXT_SLAB) != 0 {
                    unsafe {
                        sift_f2_gbuf_unhold(loc.gb);
                        sift_l0_slab_flush(
                            rel,
                            loc.entry.part_id,
                            loc.entry.key_lo.as_ptr(),
                            ptr::from_ref(&(*s).spec).cast(),
                        );
                    }
                    let found = crate::r3_tbl2_ffi::pg_leaf::locate_cached_read_res(
                        rel,
                        s.cast(),
                        op,
                        &mut loc,
                    )?;
                    if !found {
                        res = TM_DELETED;
                    } else {
                        loc.gb = hold_gbuf_try(loc.gb)?;
                    }
                }
            }
            if res == TM_OK {
                unsafe { sift_f2_pg_gate(SIFT_F2_GATE_LOCKED_FETCH) };
                let stored = dml_store_locked_row(rel, s.cast(), &mut loc, old)?;
                if !stored {
                    unsafe { sift_f2_gbuf_unhold(loc.gb) };
                    res = TM_DELETED;
                } else {
                    let mut patch: CSiftColDeltaPlan = unsafe { zeroed() };
                    host_try(|eb| unsafe {
                        sift_rs_col_delta_plan(
                            rel,
                            s.cast(),
                            ptr::from_ref(&loc).cast(),
                            old,
                            sl,
                            ptr::from_mut(&mut patch).cast(),
                            eb,
                        )
                    })?;
                    unsafe {
                        sift_f2_gbuf_unhold(loc.gb);
                        sift_tbl_vm_clear(rel, blk);
                    }
                    host_try(|eb| unsafe {
                        sift_f2_pg_ser_op_try(rel, ptr::null_mut(), op, 4, ptr::null_mut(), eb)
                    })?;
                    if patch.reason == SIFT_CD_OK {
                        host_try(|eb| unsafe {
                            sift_rs_col_delta_stage_plan(rel, ptr::from_ref(&patch).cast(), cid, eb)
                        })?;
                        let mut rid = 0u32;
                        unsafe {
                            sift_tbl_rowlock_mark_col_delta(rel, op, cid);
                            sift_f2_pg_rel_info(
                                rel,
                                ptr::null_mut(),
                                &mut rid,
                                ptr::null_mut(),
                                ptr::null_mut(),
                            );
                        }
                        d_op(
                            2,
                            &mut CSiftF2PgIo {
                                p1: sl,
                                u0: op,
                                a: rid,
                                ..Default::default()
                            },
                        )?;
                        unsafe {
                            sift_f2_slot_mark_written(sl, cid);
                            *ui_p = if patch.summarizing {
                                TU_SUMMARIZING
                            } else {
                                TU_NONE
                            };
                        }
                    } else {
                        let (mut ok_k, mut nk_k) =
                            ([0u8; SIFT_BOUND_BYTES], [0u8; SIFT_BOUND_BYTES]);
                        dml_key_slot(s.cast(), old, op, &mut ok_k)?;
                        let (cur_x, _, _) = cur_xid_sub(ptr::null_mut())?;
                        let np = dml_stage_ver(rel, s.cast(), sl, cur_x, cid, &mut nk_k)?;
                        let mut ts = ptr::null_mut();
                        host_try(|eb| unsafe {
                            sift_r3_stage_get(rel, ptr::from_ref(&(*s).spec).cast(), &mut ts, eb)
                        })?;
                        let by_u = stage_by(cur_x, cid)?;
                        let by_0 = stage_by(cur_x, 0)?;
                        host_try(|eb| unsafe {
                            sift_r3_stage_delete_update(ts, ok_k.as_ptr(), op, np, by_u, eb)
                        })?;
                        unsafe { sift_tbl_f2_record_update(rel, op, np, cur_x, cid) };
                        host_try(|eb| unsafe {
                            sift_rs_tbl_f2_publish_staged(
                                rel,
                                s.cast(),
                                np,
                                ptr::from_ref(&by_0).cast(),
                                0,
                                eb,
                            )
                        })?;
                        let peek = unsafe { sift_stage_peek(rel) };
                        let bulk_rows = if peek.is_null() {
                            0
                        } else {
                            unsafe { *peek.cast::<u8>().add(576).cast::<u32>() }
                        };
                        if unsafe { sift_tbl_rowlock_is_escalated(rel) } && bulk_rows == 0 {
                            let mut _ts2 = ptr::null_mut();
                            host_try(|eb| unsafe {
                                sift_rs_tbl_f2_stage_bulk(rel, s.cast(), &mut _ts2, eb)
                            })?;
                        }
                        unsafe { *ui_p = TU_ALL };
                    }
                    if unsafe { sift_tbl_check_publication(rel) } {
                        d_op(
                            6,
                            &mut CSiftF2PgIo {
                                p0: rel,
                                p1: sl,
                                p2: old,
                                a: SIFT_TBL_OP_UPDATE,
                                ..Default::default()
                            },
                        )?;
                    }
                    d_op(
                        4,
                        &mut CSiftF2PgIo {
                            p0: rel,
                            a: 2,
                            b0: patch.reason == SIFT_CD_OK,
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
        unsafe { *o = run_res? };
        Ok(())
    })
}

pub(crate) unsafe fn dml_bulk_add_try(
    b_p: *mut c_void,
    sl: *mut c_void,
    xm: u32,
    cm: u32,
    tid_p: *mut c_void,
    k_p: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let b = unsafe { &mut *b_p.cast::<CSiftTblF2Bulk>() };
        let mut key = [0u8; SIFT_BOUND_BYTES];
        let pk = dml_stage_ver(b.rel, b.store.cast(), sl, xm, cm, &mut key)?;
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
        host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })
    })
}
