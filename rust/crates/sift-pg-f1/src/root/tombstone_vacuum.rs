use crate::abi::bm::{SIFT_SCOPE_JOURNALS, SiftConnStampC};
use crate::abi::pg_req::{RootCache, RootDescriptor, RootOptions, RootPage};
use crate::conn::pg::io::SIFT_TOMB_KEYS_KEY;
use crate::conn::{SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG};
use crate::root::am::stmt_cid_impl;
use crate::root::pg_callbacks::{rel_meta_info, test_flag, xid_op};
use crate::root::rowkey::{row_key_notnull_impl, row_key_unique_impl};
use crate::root::supersede::{SupPrepC, is_speculative_impl, tomb_hold_impl};
use crate::root::tomblog::{SiftTombChanC, drop_keep_entry_impl, fold_stamp_horizon_impl, should_freeze_chan_impl};
use crate::tomb::iter::{TombEach, TombKeyWalk, TombWalk};
use crate::track::{INVALID_OID, SIFT_TOMB_UPDATE, SiftTombC, tid_to_key};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::xid::xid_precedes;
use sift_f1_col::fold_marks::EntrySlices;
use sift_host::SiftError;
use sift_maint::tomb::{SIFT_TOMB_DVEC, SIFT_TOMB_DVEC_BODY};
use sift_pg_base::pg_leaf;
pub(super) struct VacDropCtx {
    pub frozen: u32,
    pub aged: u32,
    pub settle: Option<ptr::NonNull<c_void>>,
    pub changed: u64,
}
pub(super) fn drop_keep_cb_rs(d: &mut VacDropCtx, t: &mut SiftTombC, removed: bool) -> bool {
    drop_keep_entry_impl(t.kind, &mut t.xid, d.frozen, d.aged, removed, &mut d.changed)
}
pub(super) fn drop_dv_cb_rs(d: &mut VacDropCtx, slots: &mut [sift_abi::ffi::CSiftTomb]) -> Result<bool, SiftError> {
    let r = unsafe {
        pg_leaf!(RootCache; i32s_0: 8, i32s_2: 2, p0: d.settle.map_or(ptr::null_mut(),ptr::NonNull::as_ptr), p1: slots.as_mut_ptr().cast::<c_void>(), u32s_0: slots.len() as u32)
            .try_run()?
    };
    if r.b0 {
        d.changed += 1;
    }
    Ok(!r.b0)
}
fn journal_horizon_rs(
    index: &sift_abi::HostRel,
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
            crate::pg::ast::list_free(children.cast());
            return Ok(fb);
        }
        let all_in = sift_pg_base::pg::ast::list_iter_oid(children.cast())
            .all(|c| crate::pg::externs::list_member_oid(users.cast(), c));
        crate::pg::ast::list_free(children.cast());
        if !all_in {
            crate::pg::ast::list_free(users.cast());
            return Ok(fb);
        }
        let mut min_xmin = 0u32;
        let mut found = false;
        let mut ok_all = true;
        for uoid in sift_pg_base::pg::ast::list_iter_oid(users.cast()) {
            let u = match sift_pg_base::pg::OpenRel::<sift_pg_base::pg::IndexRel>::open(
                uoid,
                sift_pg_base::pg::LockMode::ACCESS_SHARE,
            ) {
                Ok(u) => u,
                Err(e) => {
                    crate::pg::ast::list_free(users.cast());
                    return Err(e.into());
                }
            };
            let mut ok = true;
            let u_res = (|| -> Result<(), SiftError> {
                let r_sp = pg_leaf!(RootCache; i32s_0: 6, p0: u.as_ptr(), i32s_2: 0).try_run()?;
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
                        let r_f2 =
                            pg_leaf!(RootCache; i32s_0: 6, p0: u.as_ptr(), p1: st.as_mut_ptr(), i32s_2: s, b1: true)
                                .try_run()?;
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
                    let dir = crate::store::ops::Directory::read(&u)?;
                    let meta_p = dir.header().meta.as_ptr();
                    for s in 0..nscopes {
                        if !ok {
                            break;
                        }
                        let r_fl = pg_leaf!(RootCache; i32s_0: 6, p0: u.as_ptr(), p1: st.as_mut_ptr(), p2: meta_p.cast_mut(), i32s_2: s, b2: true).try_run()?;
                        ok = fold_stamp_horizon_impl(
                            &st[..r_fl.i32s_4.max(0) as usize],
                            lineage,
                            &mut min_xmin,
                            &mut found,
                        );
                    }
                }
                Ok(())
            })();
            drop(u);
            if let Err(e) = u_res {
                crate::pg::ast::list_free(users.cast());
                return Err(e);
            }
            if !ok {
                ok_all = false;
                break;
            }
        }
        crate::pg::ast::list_free(users.cast());
        if !ok_all || !found {
            return Ok(fb);
        }
        Ok(if xid_precedes(frozen, min_xmin) { frozen } else { min_xmin })
    }
}
pub(crate) fn tl_vacuum_exec_rs(
    index: &sift_abi::HostRel,
    log: &sift_abi::HostF1Log,
    cb: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    cb_state: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    stats: Option<&mut sift_abi::handles::SiftAggScanStats>,
) -> Result<(), SiftError> {
    let log_p: *mut c_void = log.as_ptr().cast();
    let cb_p = cb.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    let cb_state_p = cb_state.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr);
    let stats_p = stats.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let frozen = xid_op(4)?;
        let r_l = pg_leaf!(RootCache; i32s_0: 2, p0: log_p).try_run()?;
        let (keys_cover, lineage, trim, dvecs) = (r_l.b0, r_l.u64s_0, r_l.u32s_0, r_l.u32s_2);
        let aged = journal_horizon_rs(index, keys_cover, lineage, frozen)?;
        if keys_cover && lineage != 0 {
            let mut walk =
                TombKeyWalk::new(log_p.cast::<crate::tomb::abi::CSiftTombLog>().as_ref(), SIFT_TOMB_KEYS_KEY)?;
            let mut old = false;
            while !old && let Some(rec) = walk.next_entry()? {
                old = (rec.kind == u16::from(SIFT_TOMB_KEYCHG) || rec.kind == u16::from(SIFT_TOMB_KEYADD))
                    && xid_precedes(rec.xid, aged);
            }
            if old {
                let new_trim = if trim < 3 || xid_precedes(trim, aged) { aged } else { trim };

                pg_leaf!(RootCache; i32s_0: 3, p0: index.as_ptr(), p1: log_p, u32s_0: new_trim, b0: true).try_run()?;
            }
        }
        let _r_df =
            pg_leaf!(RootCache; i32s_0: 8, i32s_2: 0, p0: index.as_ptr(), p1: log_p, p2: stats_p, u32s_0: frozen)
                .try_run()?;
        let settle = if dvecs > 0 {
            let r_sb = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 1, p0: index.as_ptr()).try_run()?;
            r_sb.p3
        } else {
            ptr::null_mut()
        };
        let mut d = VacDropCtx { frozen, aged, settle: ptr::NonNull::new(settle), changed: 0 };
        let body_res = (|| -> Result<(), SiftError> {
            let mut each = TombEach::new(log_p.cast::<crate::tomb::abi::CSiftTombLog>().as_ref())?;
            while d.changed == 0 {
                let arr = each.next_slice()?;
                if arr.is_empty() {
                    break;
                }
                for item in arr {
                    if d.changed != 0 {
                        break;
                    }
                    let mut t = *item;
                    let removed = if !cb_p.is_null()
                        && t.kind != u16::from(SIFT_TOMB_DVEC)
                        && t.kind != u16::from(SIFT_TOMB_DVEC_BODY)
                        && t.kind != u16::from(SIFT_TOMB_KEYCHG)
                        && t.kind != u16::from(SIFT_TOMB_KEYADD)
                    {
                        let r_cb = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 6, p0: cb_p, p1: cb_state_p, u64s_0: t.key)
                            .try_run()?;
                        r_cb.b0
                    } else {
                        false
                    };
                    let _ = drop_keep_entry_impl(t.kind, &mut t.xid, d.frozen, d.aged, removed, &mut d.changed);
                }
            }
            drop(each);
            if d.changed == 0 && dvecs > 0 {
                let mut walk = TombWalk::new(log_p.cast::<crate::tomb::abi::CSiftTombLog>().as_mut())?;
                while d.changed == 0 {
                    let record = walk.next_record()?;
                    if record.is_empty() {
                        break;
                    }
                    if record.len() > 1 {
                        drop_dv_cb_rs(&mut d, record)?;
                    }
                }
            }
            if d.changed != 0 {
                let _r_rw = pg_leaf!(RootCache; i32s_0: 7, b0: true, p0: index.as_ptr(), p1: log_p, p2: cb_p, p3: cb_state_p, p4: (&raw mut d)).try_run()?;
            }
            Ok(())
        })();
        let mut body_res = body_res;
        if !settle.is_null() {
            let mut r_se = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 3, p0: settle);

            body_res = body_res.and(r_se.try_call());
        }
        body_res?;
        let r_l2 = pg_leaf!(RootCache; i32s_0: 2, p0: log_p).try_run()?;
        let chan = SiftTombChanC { flags: r_l2.u32s_4, base_xid: r_l2.u32s_3, witness: [0, 0] };
        if should_freeze_chan_impl(&chan, frozen) {
            let _r_sc = pg_leaf!(RootCache; i32s_0: 3, p0: index.as_ptr(), p1: log_p).try_run()?;
        }
        Ok(())
    }
}
pub(crate) fn sup_prep_rs(
    index: &sift_abi::HostRel,
    heap: &sift_abi::HostRel,
    isnull: &[bool],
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
        let r_cr = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()?;
        let attno = r_cr.i32s_2;
        let imeta = rel_meta_info(index)?;
        let (hatt, is_null) = (imeta.indkey[(attno - 1) as usize], isnull[(attno - 1) as usize]);
        if is_null
            || !row_key_notnull_impl(heap, hatt)?
            || (speculative_stmt && is_speculative_impl(heap, new_blk, new_off)?)
        {
            out.skip = true;
            return Ok(out);
        }
        let hmeta = rel_meta_info(heap)?;
        let r_att = pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: heap.as_ptr()).try_run()?;
        out.is_heap_am = hmeta.is_heap_am;
        out.heap_oid = hmeta.oid;
        out.attno = attno;
        out.hatt = hatt;
        out.key_typid = r_att.u32s_0;
        out.xid = xid_op(1)?;
        out.cid = stmt_cid_impl()?;
        out.uoid = if test_flag(2) { INVALID_OID } else { row_key_unique_impl(heap, hatt)? };
        Ok(out)
    }
}
fn find_replaced_rs(
    fetch: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    blk: u32,
    off: u16,
    slot: &sift_abi::HostSlot,
    new_blk: u32,
    new_off: u16,
    cur_xid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let mut r_ft = pg_leaf!(RootPage; i32s_0: 9, p0: fetch.as_ptr(), p2: slot.as_ptr(), u32s_0: blk, u32s_1: u32::from(off), b2: true);
        loop {
            r_ft.try_call()?;
            if !r_ft.b0 {
                return Ok(false);
            }
            let mut r_hd = pg_leaf!(RootPage; i32s_0: 11, p0: slot.as_ptr());
            r_hd.try_call()?;
            if r_hd.u32s_0 == new_blk && r_hd.u32s_1 == u32::from(new_off) && r_hd.u32s_2 == cur_xid {
                return Ok(true);
            }
            if !r_ft.b1 {
                return Ok(false);
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
fn tomb_replaced_rs(
    index: &sift_abi::HostRel,
    slot: &sift_abi::HostSlot,
    hatt: i16,
    coll: u32,
    eq_finfo: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    key: u64,
    eblk: u32,
    eoff: u16,
    succ: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let r_ga = { pg_leaf!(RootPage; i32s_0: 10, p0: slot.as_ptr(), i32s_2: i32::from(hatt)).try_run()? };
        if r_ga.b0 {
            return Ok(false);
        }
        let r_eq = {
            pg_leaf!(RootPage; i32s_0: 1, p0: eq_finfo.as_ptr(), u32s_0: coll, u64s_0: r_ga.u64s_0, u64s_1: key, b1: true)
            .try_run()?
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
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sup_probe_rs(
    index: &sift_abi::HostRel,
    heap: &sift_abi::HostRel,
    uoid: u32,
    is_heap_am: bool,
    attno: c_int,
    hatt: i16,
    key: u64,
    new_blk: u32,
    new_off: u16,
    succ: u64,
) -> Result<(bool, u32, u16), SiftError> {
    unsafe {
        let r_att = pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: heap.as_ptr()).try_run()?;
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
                let r_sl = pg_leaf!(RootPage; i32s_0: 8, p0: heap.as_ptr(), b1: true).try_run()?;
                let slot = r_sl.p1;
                let (scan, heapfetch) =
                    super::rowkey_checks::begin_unique_scan(heap, &uidx, snap.cast::<sift_abi::HostSnap>().as_ref())?;
                let scan = scan.as_ptr().cast::<c_void>();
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
                            let fetch_ref = heapfetch
                                .and_then(|p| sift_pg_base::pg::borrow::PgRef::from_raw(p.as_ptr().cast()))
                                .ok_or_else(|| SiftError::invariant("missing heap fetch"))?;
                            find_replaced_rs(fetch_ref, eblk, eoff, &*slot.cast(), new_blk, new_off, cur_xid)?
                        } else {
                            let r_fh = pg_leaf!(RootPage; i32s_0: 1, p0: scan, p1: slot, b2: true).try_run()?;
                            r_fh.b0
                        };
                        let eq_ref = sift_pg_base::pg::borrow::PgRef::from_raw(eq_finfo)
                            .ok_or_else(|| SiftError::invariant("missing eq finfo"))?;
                        if hit && tomb_replaced_rs(index, &*slot.cast(), hatt, coll, eq_ref, key, eblk, eoff, succ)? {
                            found = true;
                            old_blk = eblk;
                            old_off = eoff;
                            break;
                        }
                    }
                    Ok(())
                })();
                let mut r_es = pg_leaf!(RootPage; i32s_0: 7, p0: scan);

                let es_r = r_es.try_call();

                let mut r_ds = pg_leaf!(RootPage; i32s_0: 7, p0: slot, b1: true);

                let ds_r = r_ds.try_call();

                drop(uidx);
                scan_res.and(es_r).and(ds_r)?;
            } else {
                let r_bs = pg_leaf!(RootPage; i32s_0: 4, p0: heap.as_ptr(), p1: index.as_ptr(), p2: snap, i32s_2: 1)
                    .try_run()?;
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

                let es_r = r_es.try_call();

                sres.and(es_r)?;
                if !cands.is_empty() {
                    let r_sl = pg_leaf!(RootPage; i32s_0: 8, p0: heap.as_ptr(), b1: true).try_run()?;
                    let slot = r_sl.p1;
                    let r_fb = pg_leaf!(RootPage; i32s_0: 8, p0: heap.as_ptr()).try_run()?;
                    let fetch = r_fb.p1;
                    let fres = (|| -> Result<(), SiftError> {
                        for (eblk, eoff) in cands {
                            if eblk == new_blk && eoff == new_off {
                                continue;
                            }
                            let r_ft = pg_leaf!(RootPage; i32s_0: 9, p0: fetch, p1: snap, p2: slot, u32s_0: eblk, u32s_1: u32::from(eoff)).try_run()?;
                            let eq_ref = sift_pg_base::pg::borrow::PgRef::from_raw(eq_finfo)
                                .ok_or_else(|| SiftError::invariant("missing eq finfo"))?;
                            if r_ft.b0
                                && tomb_replaced_rs(index, &*slot.cast(), hatt, coll, eq_ref, key, eblk, eoff, succ)?
                            {
                                found = true;
                                old_blk = eblk;
                                old_off = eoff;
                            }
                        }
                        Ok(())
                    })();
                    let mut r_fe = pg_leaf!(RootPage; i32s_0: 7, p0: fetch, b0: true);

                    let fe_r = r_fe.try_call();

                    let mut r_ds = pg_leaf!(RootPage; i32s_0: 7, p0: slot, b1: true);

                    let ds_r = r_ds.try_call();

                    fres.and(fe_r).and(ds_r)?;
                }
            }
            Ok(())
        })();
        let mut res = res;
        if reg_snap {
            let mut r_un = pg_leaf!(RootPage; i32s_0: 3, p0: snap, b1: true);

            res = res.and(r_un.try_call());
        }
        res?;
        Ok((found, old_blk, old_off))
    }
}
pub(crate) use super::rowkey_checks::{DeadKeysReq, dead_keys_write_rs, rk_add_point_tid_rs, rk_check_column_rs};
