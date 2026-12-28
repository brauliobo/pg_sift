use crate::abi::bm::{SIFT_SCOPE_JOURNALS, SiftConnStampC};
use crate::abi::pg_req::{RootCache, RootDescriptor, RootOpen, RootOptions, RootPage};
use crate::conn::{SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG};
use crate::root::am::stmt_cid_impl;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, dir_read_snap, list_free, list_len, list_member_oid, list_nth_oid,
    rel_meta_info, test_flag, xid_op,
};
use crate::root::rowkey::{row_key_notnull_impl, row_key_unique_impl};
use crate::root::supersede::{SupPrepC, is_speculative_impl, tomb_hold_impl};
use crate::root::tomblog::{
    SiftTombChanC, drop_keep_entry_impl, fold_stamp_horizon_impl, should_freeze_chan_impl,
    xid_precedes,
};
use crate::track::{INVALID_OID, SIFT_TOMB_UPDATE, SiftTombC, tid_to_key};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_maint::tomb::{SIFT_TOMB_CAP, SIFT_TOMB_DVEC, SIFT_TOMB_DVEC_BODY};
use sift_pg_base::pg_leaf;
pub(super) struct VacDropCtx {
    pub frozen: u32,
    pub aged: u32,
    pub settle: *mut c_void,
    pub changed: u64,
}
pub(super) unsafe fn drop_keep_cb_rs(
    rs_ctx: *mut VacDropCtx,
    t: *mut c_void,
    removed: bool,
) -> bool {
    let d = unsafe { &mut *(rs_ctx.cast::<VacDropCtx>()) };
    unsafe { drop_keep_entry_impl(t.cast(), d.frozen, d.aged, removed, &mut d.changed) }
}
pub(super) unsafe fn drop_dv_cb_rs(
    rs_ctx: *mut VacDropCtx,
    slots: *mut c_void,
    n: u32,
) -> Result<bool, SiftError> {
    let d = unsafe { &mut *(rs_ctx.cast::<VacDropCtx>()) };
    let r = unsafe {
        pg_leaf!(RootCache; i32s_0: 8, i32s_2: 2, p0: d.settle, p1: slots, u32s_0: n).try_run()?
    };
    if r.b0 {
        d.changed += 1;
    }
    Ok(!r.b0)
}
unsafe fn journal_horizon_rs(
    index: *mut sift_abi::HostRel,
    keys_cover: bool,
    lineage: u64,
    frozen: u32,
) -> Result<u32, SiftError> {
    unsafe {
        let next_xid = xid_op(3)?;
        let fb = next_xid.wrapping_sub(1u32 << 30);
        if !keys_cover || lineage == 0 {
            return Ok(fb);
        }
        let meta = rel_meta_info(index)?;
        let r_uc = pg_leaf!(RootCache; i32s_0: 5, u32s_0: meta.oid).try_run()?;
        let users = r_uc.p1;
        let children = r_uc.p2;
        if users.is_null() {
            list_free(children.cast());
            return Ok(fb);
        }
        let nch = list_len(children.cast());
        let mut all_in = true;
        for i in 0..nch {
            let c = list_nth_oid(children.cast(), i);
            if !list_member_oid(users.cast(), c) {
                all_in = false;
                break;
            }
        }
        list_free(children.cast());
        if !all_in {
            list_free(users.cast());
            return Ok(fb);
        }
        let mut min_xmin = 0u32;
        let mut found = false;
        let nu = list_len(users.cast());
        let mut ok_all = true;
        for i in 0..nu {
            let uoid = list_nth_oid(users.cast(), i);
            let mut r_op = pg_leaf!(RootOpen; i32s_0: 3, u32s_0: uoid, i32s_2: ACCESS_SHARE_LOCK);
            if let Err(e) = r_op.try_call() {
                list_free(users.cast());
                return Err(e);
            }
            let u = r_op.p0;
            let mut ok = true;
            let u_res = (|| -> Result<(), SiftError> {
                let r_sp = pg_leaf!(RootCache; i32s_0: 6, p0: u, i32s_2: 0).try_run()?;
                if !r_sp.b0 {
                    ok = false;
                    return Ok(());
                }
                let nscopes = r_sp.i32s_3;
                let kind = r_sp.i32s_5;
                if kind == 0 || kind == 2 {
                    let count = if kind == 0 { 1 } else { nscopes };
                    for s in 0..count {
                        if !ok {
                            break;
                        }
                        let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                        let r_f2 = pg_leaf!(RootCache; i32s_0: 6, p0: u, p1: st.as_mut_ptr(), i32s_2: s, b1: true).try_run()?;
                        ok = r_f2.b2
                            && fold_stamp_horizon_impl(
                                &st[..r_f2.i32s_4.max(0) as usize],
                                lineage,
                                &mut min_xmin,
                                &mut found,
                            );
                    }
                } else if kind == 1 {
                    let mut st = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                    let (dir, _, _, _, _, _, _, _, meta_p) =
                        dir_read_snap(u.cast(), 0, false, false)?;
                    for s in 0..nscopes {
                        if !ok {
                            break;
                        }
                        let r_fl = pg_leaf!(RootCache; i32s_0: 6, p0: u, p1: st.as_mut_ptr(), p2: meta_p.cast_mut(), i32s_2: s, b2: true).try_run()?;
                        ok = fold_stamp_horizon_impl(
                            &st[..r_fl.i32s_4.max(0) as usize],
                            lineage,
                            &mut min_xmin,
                            &mut found,
                        );
                    }
                    crate::execution_kernels::sift_dir_free(dir.cast());
                }
                Ok(())
            })();
            let mut r_cl = pg_leaf!(RootOpen; i32s_0: 6, p0: u, i32s_2: ACCESS_SHARE_LOCK);
            {
                let _ = r_cl.try_call();
            };
            if let Err(e) = u_res {
                list_free(users.cast());
                return Err(e);
            }
            if !ok {
                ok_all = false;
                break;
            }
        }
        list_free(users.cast());
        if !ok_all || !found {
            return Ok(fb);
        }
        Ok(if xid_precedes(frozen, min_xmin) {
            frozen
        } else {
            min_xmin
        })
    }
}
pub(crate) unsafe fn tl_vacuum_exec_rs(
    index: *mut sift_abi::HostRel,
    log: *mut c_void,
    cb: *const c_void,
    cb_state: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<(), SiftError> {
    unsafe {
        let frozen = xid_op(4)?;
        let r_l = pg_leaf!(RootCache; i32s_0: 2, p0: log).try_run()?;
        let (keys_cover, lineage, trim, dvecs) = (r_l.b0, r_l.u64s_0, r_l.u32s_0, r_l.u32s_2);
        let aged = journal_horizon_rs(index, keys_cover, lineage, frozen)?;
        if keys_cover && lineage != 0 {
            let mut wbuf = [0u64; 32];
            let mut r_kb =
                pg_leaf!(RootCache; i32s_0: 7, i32s_2: 0, p0: wbuf.as_mut_ptr(), p1: log);
            r_kb.try_call()?;
            let mut old = false;
            let scan_res = (|| -> Result<(), SiftError> {
                while !old {
                    let r_kn = pg_leaf!(RootCache; i32s_0: 7, i32s_2: 1, p0: wbuf.as_mut_ptr())
                        .try_run()?;
                    if r_kn.p1.is_null() {
                        break;
                    }
                    let rec = &*(r_kn.p1.cast::<SiftTombC>());
                    if (rec.kind == u16::from(SIFT_TOMB_KEYCHG)
                        || rec.kind == u16::from(SIFT_TOMB_KEYADD))
                        && xid_precedes(rec.xid, aged)
                    {
                        old = true;
                    }
                }
                Ok(())
            })();
            let _ = pg_leaf!(RootCache; i32s_0: 7, i32s_2: 2, p0: wbuf.as_mut_ptr()).try_call();
            scan_res?;
            if old {
                let new_trim = if trim < 3 || xid_precedes(trim, aged) {
                    aged
                } else {
                    trim
                };
                let mut r_sk =
                    pg_leaf!(RootCache; i32s_0: 3, p0: index, p1: log, u32s_0: new_trim, b0: true);
                r_sk.try_call()?;
            }
        }
        let _r_df = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 0, p0: index, p1: log, p2: stats, u32s_0: frozen).try_run()?;
        let settle = if dvecs > 0 {
            let r_sb = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 1, p0: index).try_run()?;
            r_sb.p3
        } else {
            ptr::null_mut()
        };
        let mut d = VacDropCtx {
            frozen,
            aged,
            settle,
            changed: 0,
        };
        let body_res = (|| -> Result<(), SiftError> {
            let mut ebuf = [0u64; 32];
            begin_vacuum_scan(log, &mut ebuf, 3)?;
            let each_res = (|| -> Result<(), SiftError> {
                while d.changed == 0 {
                    let r_en = next_vacuum_batch(&mut ebuf)?;
                    if r_en.p1.is_null() {
                        break;
                    }
                    let arr =
                        crate::guard::opt_slice(r_en.p1.cast::<SiftTombC>(), r_en.u32s_0 as usize);
                    for item in arr {
                        if d.changed != 0 {
                            break;
                        }
                        let mut t = *item;
                        let removed = if !cb.is_null()
                            && t.kind != u16::from(SIFT_TOMB_DVEC)
                            && t.kind != u16::from(SIFT_TOMB_DVEC_BODY)
                            && t.kind != u16::from(SIFT_TOMB_KEYCHG)
                            && t.kind != u16::from(SIFT_TOMB_KEYADD)
                        {
                            let r_cb = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 6, p0: cb.cast_mut(), p1: cb_state, u64s_0: t.key).try_run()?;
                            r_cb.b0
                        } else {
                            false
                        };
                        let _ =
                            drop_keep_entry_impl(&mut t, d.frozen, d.aged, removed, &mut d.changed);
                    }
                }
                Ok(())
            })();
            let _ = pg_leaf!(RootCache; i32s_0: 7, i32s_2: 5, p0: ebuf.as_mut_ptr()).try_call();
            each_res?;
            if d.changed == 0 && dvecs > 0 {
                let mut wbuf = [0u64; 32];
                let mut rbuf = [SiftTombC::default(); SIFT_TOMB_CAP];
                begin_vacuum_scan(log, &mut wbuf, 6)?;
                let walk_res = (|| -> Result<(), SiftError> {
                    while d.changed == 0 {
                        let r_wn = pg_leaf!(RootCache; i32s_0: 7, i32s_2: 7, p0: wbuf.as_mut_ptr(), p1: rbuf.as_mut_ptr()).try_run()?;
                        if r_wn.p2.is_null() {
                            break;
                        }
                        if r_wn.u32s_0 > 1 {
                            let _ = drop_dv_cb_rs((&raw mut d).cast(), r_wn.p2, r_wn.u32s_0)?;
                        }
                    }
                    Ok(())
                })();
                let mut r_we = pg_leaf!(RootCache; i32s_0: 7, i32s_2: 8, p0: wbuf.as_mut_ptr());
                {
                    let _ = r_we.try_call();
                };
                walk_res?;
            }
            if d.changed != 0 {
                let _r_rw = pg_leaf!(RootCache; i32s_0: 7, i32s_2: 9, p0: index, p1: log, p2: cb.cast_mut(), p3: cb_state, p4: (&raw mut d)).try_run()?;
            }
            Ok(())
        })();
        if !settle.is_null() {
            let mut r_se = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 3, p0: settle);
            {
                let _ = r_se.try_call();
            };
        }
        body_res?;
        let r_l2 = pg_leaf!(RootCache; i32s_0: 2, p0: log).try_run()?;
        let chan = SiftTombChanC {
            flags: r_l2.u32s_4,
            base_xid: r_l2.u32s_3,
            witness: [0, 0],
        };
        if should_freeze_chan_impl(&chan, frozen) {
            let _r_sc = pg_leaf!(RootCache; i32s_0: 3, p0: index, p1: log).try_run()?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sup_prep_rs(
    index: *mut sift_abi::HostRel,
    heap: *mut sift_abi::HostRel,
    isnull: *const bool,
    new_blk: u32,
    new_off: u16,
    speculative_stmt: bool,
) -> Result<SupPrepC, SiftError> {
    unsafe {
        let mut out = SupPrepC::default();
        if test_flag(1) {
            out.skip = true;
            return Ok(out);
        }
        let r_cr = pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()?;
        let attno = r_cr.i32s_2;
        let imeta = rel_meta_info(index)?;
        let (hatt, is_null) = (
            *imeta.indkey.add((attno - 1) as usize),
            *isnull.add((attno - 1) as usize),
        );
        if is_null
            || !row_key_notnull_impl(heap, hatt)?
            || (speculative_stmt && is_speculative_impl(heap, new_blk, new_off)?)
        {
            out.skip = true;
            return Ok(out);
        }
        let hmeta = rel_meta_info(heap)?;
        let r_att = pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: heap).try_run()?;
        out.is_heap_am = hmeta.is_heap_am;
        out.heap_oid = hmeta.oid;
        out.attno = attno;
        out.hatt = hatt;
        out.key_typid = r_att.u32s_0;
        out.xid = xid_op(1)?;
        out.cid = stmt_cid_impl()?;
        out.uoid = if test_flag(2) {
            INVALID_OID
        } else {
            row_key_unique_impl(heap, hatt)?
        };
        Ok(out)
    }
}
unsafe fn find_replaced_rs(
    fetch: *mut c_void,
    blk: u32,
    off: u16,
    slot: *mut sift_abi::HostSlot,
    new_blk: u32,
    new_off: u16,
    cur_xid: u32,
) -> Result<bool, SiftError> {
    let mut r_ft = pg_leaf!(RootPage; i32s_0: 9, p0: fetch, p2: slot, u32s_0: blk, u32s_1: u32::from(off), b2: true);
    loop {
        unsafe { r_ft.try_call()? };
        if !r_ft.b0 {
            return Ok(false);
        }
        let mut r_hd = pg_leaf!(RootPage; i32s_0: 11, p0: slot);
        unsafe { r_hd.try_call()? };
        if r_hd.u32s_0 == new_blk && r_hd.u32s_1 == u32::from(new_off) && r_hd.u32s_2 == cur_xid {
            return Ok(true);
        }
        if !r_ft.b1 {
            return Ok(false);
        }
    }
}
struct TombReplacedRsArgs {
    index: *mut sift_abi::HostRel,
    slot: *mut sift_abi::HostSlot,
    hatt: i16,
    coll: u32,
    eq_finfo: *mut c_void,
    key: u64,
    eblk: u32,
    eoff: u16,
    succ: u64,
}
unsafe fn tomb_replaced_rs(
    TombReplacedRsArgs {
        index,
        slot,
        hatt,
        coll,
        eq_finfo,
        key,
        eblk,
        eoff,
        succ,
    }: TombReplacedRsArgs,
) -> Result<bool, SiftError> {
    let r_ga =
        unsafe { pg_leaf!(RootPage; i32s_0: 10, p0: slot, i32s_2: i32::from(hatt)).try_run()? };
    if r_ga.b0 {
        return Ok(false);
    }
    let r_eq = unsafe {
        pg_leaf!(RootPage; i32s_0: 1, p0: eq_finfo, u32s_0: coll, u64s_0: r_ga.u64s_0, u64s_1: key, b1: true).try_run()?
    };
    if !r_eq.b0 {
        return Ok(false);
    }
    let ent = SiftTombC {
        key: tid_to_key(eblk, eoff),
        xid: xid_op(1)?,
        cid: stmt_cid_impl()?,
        succ,
        kind: SIFT_TOMB_UPDATE,
        flags: 0,
        seq: 0,
    };
    tomb_hold_impl(index, &ent)?;
    Ok(true)
}
pub(crate) struct SupProbeRsArgs {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) uoid: u32,
    pub(crate) is_heap_am: bool,
    pub(crate) attno: c_int,
    pub(crate) hatt: i16,
    pub(crate) values: *const usize,
    pub(crate) new_blk: u32,
    pub(crate) new_off: u16,
    pub(crate) succ: u64,
}
pub(crate) unsafe fn sup_probe_rs(
    SupProbeRsArgs {
        index,
        heap,
        uoid,
        is_heap_am,
        attno,
        hatt,
        values,
        new_blk,
        new_off,
        succ,
    }: SupProbeRsArgs,
) -> Result<(bool, u32, u16), SiftError> {
    unsafe {
        let key = (*values.add((attno - 1) as usize)) as u64;
        let r_att = pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: heap).try_run()?;
        let typid = r_att.u32s_0;
        let coll = r_att.u32s_1;
        let r_tc = pg_leaf!(RootPage; i32s_0: 2, u32s_0: typid).try_run()?;
        let eq_finfo = r_tc.p0;
        let eq_fn_oid = r_tc.u32s_1;
        let mut snap = ptr::null_mut();
        let mut reg_snap = false;
        if !(uoid != INVALID_OID && is_heap_am) {
            let cid = stmt_cid_impl()?;
            let r_sn = pg_leaf!(RootPage; i32s_0: 3, u32s_0: cid, b0: true).try_run()?;
            snap = r_sn.p1;
            reg_snap = true;
        }
        let mut found = false;
        let mut old_blk = 0u32;
        let mut old_off = 0u16;
        let res = (|| -> Result<(), SiftError> {
            if uoid != INVALID_OID {
                let (uidx, _, coll0, eq) = super::rowkey_checks::open_unique_index(uoid)?;
                let r_sl = pg_leaf!(RootPage; i32s_0: 8, p0: heap, b1: true).try_run()?;
                let slot = r_sl.p1;
                let (scan, heapfetch) =
                    super::rowkey_checks::begin_unique_scan(heap, uidx, snap.cast())?;
                let scan_res = (|| -> Result<(), SiftError> {
                    let _r_rs = pg_leaf!(RootPage; i32s_0: 5, p0: scan, i32s_2: 0, i32s_3: 1, u32s_0: INVALID_OID, u32s_1: coll0, u32s_2: eq, u64s_0: key).try_run()?;
                    let cur_xid = xid_op(1)?;
                    loop {
                        let r_nt = pg_leaf!(RootPage; i32s_0: 6, p0: scan).try_run()?;
                        if !r_nt.b0 {
                            break;
                        }
                        let (eblk, eoff) = (r_nt.u32s_0, r_nt.u32s_1 as u16);
                        if eblk == new_blk && eoff == new_off {
                            continue;
                        }
                        let hit = if snap.is_null() {
                            find_replaced_rs(
                                heapfetch,
                                eblk,
                                eoff,
                                slot.cast(),
                                new_blk,
                                new_off,
                                cur_xid,
                            )?
                        } else {
                            let mut r_fh =
                                pg_leaf!(RootPage; i32s_0: 1, p0: scan, p1: slot, b2: true);
                            r_fh.try_call()?;
                            r_fh.b0
                        };
                        if hit
                            && tomb_replaced_rs(TombReplacedRsArgs {
                                index,
                                slot: slot.cast(),
                                hatt,
                                coll,
                                eq_finfo,
                                key,
                                eblk,
                                eoff,
                                succ,
                            })?
                        {
                            found = true;
                            old_blk = eblk;
                            old_off = eoff;
                            break;
                        }
                    }
                    Ok(())
                })();
                let mut r_es = pg_leaf!(RootPage; i32s_0: 7, p0: scan);
                {
                    let _ = r_es.try_call();
                };
                let mut r_ds = pg_leaf!(RootPage; i32s_0: 7, p0: slot, b1: true);
                {
                    let _ = r_ds.try_call();
                };
                let mut r_cl = pg_leaf!(RootOpen; i32s_0: 6, p0: uidx, i32s_2: NO_LOCK);
                {
                    let _ = r_cl.try_call();
                };
                scan_res?;
            } else {
                let mut r_bs =
                    pg_leaf!(RootPage; i32s_0: 4, p0: heap, p1: index, p2: snap, i32s_2: 1);
                r_bs.try_call()?;
                let scan = r_bs.p3;
                let mut cands: Vec<(u32, u16)> = Vec::new();
                let sres = (|| -> Result<(), SiftError> {
                    let _r_rs = pg_leaf!(RootPage; i32s_0: 5, p0: scan, i32s_2: 0, i32s_3: attno, u32s_0: INVALID_OID, u32s_1: INVALID_OID, u32s_2: eq_fn_oid, u64s_0: key).try_run()?;
                    loop {
                        let r_nt = pg_leaf!(RootPage; i32s_0: 6, p0: scan).try_run()?;
                        if !r_nt.b0 {
                            break;
                        }
                        cands.push((r_nt.u32s_0, r_nt.u32s_1 as u16));
                    }
                    Ok(())
                })();
                let mut r_es = pg_leaf!(RootPage; i32s_0: 7, p0: scan);
                {
                    let _ = r_es.try_call();
                };
                sres?;
                if !cands.is_empty() {
                    let r_sl = pg_leaf!(RootPage; i32s_0: 8, p0: heap, b1: true).try_run()?;
                    let slot = r_sl.p1;
                    let r_fb = pg_leaf!(RootPage; i32s_0: 8, p0: heap).try_run()?;
                    let fetch = r_fb.p1;
                    let fres = (|| -> Result<(), SiftError> {
                        for (eblk, eoff) in cands {
                            if eblk == new_blk && eoff == new_off {
                                continue;
                            }
                            let r_ft = pg_leaf!(RootPage; i32s_0: 9, p0: fetch, p1: snap, p2: slot, u32s_0: eblk, u32s_1: u32::from(eoff)).try_run()?;
                            if r_ft.b0
                                && tomb_replaced_rs(TombReplacedRsArgs {
                                    index,
                                    slot: slot.cast(),
                                    hatt,
                                    coll,
                                    eq_finfo,
                                    key,
                                    eblk,
                                    eoff,
                                    succ,
                                })?
                            {
                                found = true;
                                old_blk = eblk;
                                old_off = eoff;
                            }
                        }
                        Ok(())
                    })();
                    let mut r_fe = pg_leaf!(RootPage; i32s_0: 7, p0: fetch, b0: true);
                    {
                        let _ = r_fe.try_call();
                    };
                    let mut r_ds = pg_leaf!(RootPage; i32s_0: 7, p0: slot, b1: true);
                    {
                        let _ = r_ds.try_call();
                    };
                    fres?;
                }
            }
            Ok(())
        })();
        if reg_snap {
            let mut r_un = pg_leaf!(RootPage; i32s_0: 3, p0: snap, b1: true);
            {
                let _ = r_un.try_call();
            };
        }
        res?;
        Ok((found, old_blk, old_off))
    }
}
pub(crate) use super::rowkey_checks::{
    DeadKeysReq, dead_keys_write_rs, rk_add_point_tid_rs, rk_check_column_rs,
};
unsafe fn begin_vacuum_scan(
    log: *mut c_void,
    ebuf: &mut [u64; 32],
    op: i32,
) -> Result<(), SiftError> {
    let mut r_eb = pg_leaf!(RootCache; i32s_0: 7, i32s_2: op, p0: ebuf.as_mut_ptr(), p1: log);
    unsafe { r_eb.try_call() }
}
fn next_vacuum_batch(buf: &mut [u64; 32]) -> Result<RootCache, SiftError> {
    let batch =
        unsafe { pg_leaf!(RootCache; i32s_0: 7, i32s_2: 4, p0: buf.as_mut_ptr()).try_run()? };
    Ok(batch)
}
