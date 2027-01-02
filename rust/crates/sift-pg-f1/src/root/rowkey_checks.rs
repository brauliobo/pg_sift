use crate::abi::pg_req::{RootArgument, RootCache, RootDescriptor, RootFormat, RootOptions, RootPage, RootWriteBuffer};
use crate::abi::ws::SK_SEARCHARRAY;
use crate::conn::SIFT_TOMB_KEY_WITNESS;
use crate::consts::BT_EQUAL as BTEQUAL_STRAT;
use crate::root::pg_callbacks::{
    ERRCODE_INVALID_PARAM, ERRCODE_UNDEFINED_COLUMN, cstr_of, mcxt_create, opt_cstr, pg_error, pg_notice,
    rel_meta_info, xid_is_current,
};
use crate::root::rowkey::{
    dead_share_begin_impl, dead_share_finish_impl, dead_share_get_impl, dead_share_push_impl, dead_share_reset_impl,
    row_key_attno_impl, row_key_notnull_impl, row_key_unique_impl,
};
use crate::root::supersede::tomb_hold_impl;
use crate::root::tomblog::{col_log_create_impl, col_log_impl};
use crate::track::{INVALID_OID, SiftTombC, tid_to_key};
use core::ffi::{CStr, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg_leaf;
pub(super) const DEAD_KEYS_CHUNK: usize = 8192;
pub(crate) fn rk_check_column_rs(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    name: &CStr,
    build: bool,
    repack: bool,
) -> Result<(), SiftError> {
    unsafe {
        let hmeta = rel_meta_info(heap)?;
        let imeta = rel_meta_info(index)?;
        let r_an = pg_leaf!(RootFormat; i32s_0: 10, u32s_0: hmeta.oid, p0: name.as_ptr().cast_mut()).try_run()?;
        let att = r_an.i32s_2 as i16;
        let nm_s = name.to_str().unwrap_or("");
        let hnm_s = hmeta.name.to_str().unwrap_or("");
        let inm_s = imeta.name.to_str().unwrap_or("");
        if att == 0 {
            return pg_error(
                ERRCODE_UNDEFINED_COLUMN as u32,
                &format!("track_changes: table \"{hnm_s}\" has no column \"{nm_s}\""),
                None,
                None,
            );
        }
        let covered = imeta.indkey[..imeta.nkeyatts.max(0) as usize].contains(&att);
        if !covered {
            return pg_error(
                ERRCODE_INVALID_PARAM,
                &format!("track_changes: column \"{nm_s}\" is not a plain column of the index"),
                None,
                Some("Name a column the index holds, or add it to the column list of the index."),
            );
        }
        if !repack {
            if !row_key_notnull_impl(heap, att)? {
                return pg_error(
                    ERRCODE_INVALID_PARAM,
                    &format!("track_changes: column \"{nm_s}\" can be NULL"),
                    None,
                    Some("A row is found by its key: declare the column NOT NULL, or use its primary key."),
                );
            }
            if row_key_unique_impl(heap, att)? == INVALID_OID {
                if build {
                    let r_ref = pg_leaf!(RootFormat; i32s_0: 5, p0: index.as_ptr()).try_run()?;
                    let iref = sift_pg_base::guard::cstr_or_empty(r_ref.p1.cast());
                    pg_notice(
                        &format!(
                            "sift_col index \"{inm_s}\": track_changes column \"{nm_s}\" has no unique index of its own yet"
                        ),
                        Some(
                            "Reads check the heap until the table has a UNIQUE or PRIMARY KEY constraint on the column alone, and a row written before that is not in the log, so the log stays incomplete after it.",
                        ),
                        Some(&format!("REINDEX INDEX {iref} gives it a baseline once the constraint exists.")),
                    )?;
                } else {
                    return pg_error(
                        ERRCODE_INVALID_PARAM,
                        &format!("track_changes: column \"{nm_s}\" has no unique index of its own"),
                        Some(
                            "The index replaces the older entries of a key when the row is updated, which is exact only when no two live rows share the key.",
                        ),
                        Some(
                            "Create a UNIQUE or PRIMARY KEY constraint on the column alone: not deferrable, not partial, not on an expression, not on several columns.",
                        ),
                    );
                }
            }
        }
        Ok(())
    }
}
pub(crate) fn rk_add_point_tid_rs(index: &sift_abi::HostRel, rk: &CStr) -> Result<(), SiftError> {
    unsafe {
        let tid = opt_cstr(index, 1).map_or(core::ptr::null(), core::ffi::CStr::as_ptr);
        let tid_s = sift_pg_base::guard::cstr_or_empty(tid);
        let rk_s = sift_pg_base::guard::cstr_or_empty(rk.as_ptr());
        if !tid.is_null() && crate::keycols::list_has_str(tid_s, rk_s) {
            return Ok(());
        }
        let next = if tid_s.is_empty() || tid_s == "auto" {
            format!("auto: {rk_s}")
        } else if tid_s == "off" {
            rk_s.to_owned()
        } else {
            format!("{tid_s}, {rk_s}")
        };
        let cnext = cstr_of(&next);
        let mut r_set = pg_leaf!(RootFormat; i32s_0: 16, p0: index.as_ptr(), p2: c"point_tid_columns".as_ptr().cast_mut(), p3: cnext.as_ptr().cast_mut());
        r_set.try_call()
    }
}
pub(crate) struct DeadKeysReq<'a> {
    pub index: &'a sift_abi::HostRel,
    pub heap: &'a sift_abi::HostRel,
    pub old_rel: &'a sift_abi::HostRel,
    pub old_rows: Option<PgRef<'a, c_void>>,
    pub cid: u32,
    pub sub: u32,
    pub tombstone: bool,
}
fn own_tomb_entry(log: &mut crate::tomb::abi::CSiftTombLog, key: u64) -> Result<bool, SiftError> {
    Ok(log.find(key)?.iter().any(|e| xid_is_current(e.xid)))
}
fn other_tracker_rs(index: &sift_abi::HostRel, heap: &sift_abi::HostRel, hatt: i16) -> Result<bool, SiftError> {
    unsafe {
        let imeta = rel_meta_info(index)?;
        let hmeta = rel_meta_info(heap)?;
        let r_il = pg_leaf!(RootFormat; i32s_0: 7, p0: heap.as_ptr()).try_run()?;
        let oids = r_il.p1;
        let mut found = false;
        for oid in sift_pg_base::pg::ast::list_iter_oid(oids.cast()) {
            if oid == imeta.oid {
                continue;
            }
            let mut r_po = pg_leaf!(RootFormat; i32s_0: 4, u32s_0: oid);
            if let Err(e) = r_po.try_call() {
                crate::pg::ast::list_free(oids.cast());
                return Err(e);
            }
            let other = r_po.p1;
            let ometa = rel_meta_info(&*other.cast());
            let same = match ometa {
                Ok(om)
                    if om.is_ready
                        && om.is_col_index
                        && super::rowkey::row_key_on_impl(&*other.cast::<sift_abi::HostRel>()) =>
                {
                    let rk = opt_cstr(&*other.cast(), 0).map_or(core::ptr::null(), core::ffi::CStr::as_ptr);
                    let mut r_an = pg_leaf!(RootFormat; i32s_0: 10, u32s_0: hmeta.oid, p0: rk.cast_mut());
                    r_an.try_call().map(|()| r_an.i32s_2 == i32::from(hatt))
                }
                _ => Ok(false),
            };
            let mut r_pc = pg_leaf!(RootFormat; i32s_0: 17, p0: other);
            let close_res = r_pc.try_call();
            let same = same?;
            close_res?;

            if same {
                found = true;
                break;
            }
        }
        crate::pg::ast::list_free(oids.cast());
        Ok(found)
    }
}
pub(crate) fn dead_keys_write_rs(dk: &DeadKeysReq<'_>) -> Result<(), SiftError> {
    unsafe {
        let r_cr = pg_leaf!(RootOptions; i32s_0: 2, p0: dk.index.as_ptr()).try_run()?;
        let rk_att = r_cr.i32s_2;
        let imeta = rel_meta_info(dk.index)?;
        let hatt = imeta.indkey[(rk_att - 1) as usize];
        let oatt = row_key_attno_impl(dk.index, dk.old_rel)?;
        let r_fl = pg_leaf!(RootWriteBuffer; i32s_0: 4, p0: dk.index.as_ptr()).try_run()?;
        let journal = r_fl.b2;
        let write = dk.tombstone || journal;
        let uoid = if write { row_key_unique_impl(dk.heap, hatt)? } else { INVALID_OID };
        if !(row_key_notnull_impl(dk.heap, hatt)?) || (write && uoid == INVALID_OID) {
            let log = col_log_impl(dk.index, true)?;
            if let Some(log) = log {
                let log = log.as_ptr();
                let r_l = pg_leaf!(RootCache; i32s_0: 2, p0: log).try_run()?;
                if r_l.u32s_4 != 0 {
                    let _r_sc = pg_leaf!(RootCache; i32s_0: 3, p0: dk.index.as_ptr(), p1: log, b1: true).try_run()?;
                }
            }
            return Ok(());
        }
        if !write {
            return Ok(());
        }
        let mut tombs = if dk.tombstone {
            let mut log = col_log_impl(dk.index, true)?;
            if log.is_none() {
                col_log_create_impl(dk.index)?;
                log = col_log_impl(dk.index, true)?;
            }
            let handle = log
                .map(|p| core::ptr::NonNull::from(p).cast::<crate::tomb::abi::CSiftTombLog>())
                .ok_or_else(|| SiftError::invariant("missing tombstone log after creation"))?;
            if journal {
                let r_oa = pg_leaf!(RootDescriptor; i32s_0: i32::from(oatt), p0: dk.old_rel.as_ptr()).try_run()?;
                let typid = r_oa.u32s_0;
                let r_sl = pg_leaf!(RootPage; i32s_0: 8, p0: dk.old_rel.as_ptr(), b0: true).try_run()?;
                let old_slot = r_sl.p1;
                let mut recs = Vec::<SiftTombC>::with_capacity(DEAD_KEYS_CHUNK);
                let jres = (|| -> Result<(), SiftError> {
                    let _r_rs = pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows.as_ptr(), b1: true).try_run()?;
                    loop {
                        let r_gt =
                            pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows.as_ptr(), p1: old_slot).try_run()?;
                        if !r_gt.b0 {
                            break;
                        }
                        let mut r_ga = pg_leaf!(RootPage; i32s_0: 10, p0: old_slot, i32s_2: i32::from(oatt));
                        r_ga.try_call()?;
                        if !r_ga.b0 {
                            let mut rec = SiftTombC::default();
                            let r_cr2 =
                            pg_leaf!(RootPage; i32s_0: 1, p0: dk.index.as_ptr(), p1: (&raw mut rec), u32s_0: typid, u32s_1: 0, u64s_0: r_ga.u64s_0).try_run()?
                        ;
                            if r_cr2.b0 {
                                recs.push(rec);
                                if recs.len() == DEAD_KEYS_CHUNK {
                                    let mut r_am = pg_leaf!(RootCache; i32s_0: 7, i32s_3: recs.len() as i32, p0: dk.index.as_ptr(), p1: handle.as_ptr(), p2: recs.as_ptr().cast_mut());
                                    r_am.try_call()?;
                                    recs.clear();
                                }
                            }
                        }
                    }
                    if !recs.is_empty() {
                        let _r_am =
                        pg_leaf!(RootCache; i32s_0: 7, i32s_3: recs.len() as i32, p0: dk.index.as_ptr(), p1: handle.as_ptr(), p2: recs.as_ptr().cast_mut()).try_run()?
                    ;
                    }
                    Ok(())
                })();
                let mut r_ds = pg_leaf!(RootPage; i32s_0: 7, p0: old_slot, b1: true);

                let drop_r = r_ds.try_call();

                jres.and(drop_r)?;
            }
            let r_db =
                pg_leaf!(RootCache; i32s_0: 8, i32s_2: 4, p0: dk.index.as_ptr(), p1: handle.as_ptr(), p2: dk.old_rel.as_ptr())
                    .try_run()?;
            PgRef::from_raw(r_db.p3).map(|dead| (handle, dead))
        } else {
            None
        };
        let dead = tombs.map_or(ptr::null_mut(), |(_, dead)| dead.as_ptr());
        let hmeta = rel_meta_info(dk.heap)?;
        if !dead.is_null() {
            if let Some(sl) = dead_share_get_impl(hmeta.oid, uoid, dk.old_rows, dk.cid, dk.sub) {
                for &kk in sl {
                    if let Some((log, dead_ref)) = &mut tombs {
                        add_dead_key(log.as_mut(), *dead_ref, kk)?;
                    }
                }
                let _r_de = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 5, p0: dead).try_run()?;
                return Ok(());
            }
        }
        let mut keep = !dead.is_null() && (other_tracker_rs(dk.index, dk.heap, hatt)?);
        if keep {
            dead_share_begin_impl()?;
        }
        let (uidx, intype, coll0, eq) = open_unique_index(uoid)?;
        let r_drt = pg_leaf!(RootPage; i32s_0: 3).try_run()?;
        let dirty_snap = r_drt.p1;
        let mut snap = ptr::null_mut();
        if dead.is_null() {
            let r_sn = pg_leaf!(RootPage; i32s_0: 3, u32s_0: dk.cid, b0: true).try_run()?;
            snap = r_sn.p1;
        }
        let (scan, _) = begin_unique_scan(dk.heap, &uidx, snap.cast::<sift_abi::HostSnap>().as_ref())?;
        let scan = scan.as_ptr().cast::<c_void>();
        let fetch = if !dead.is_null() {
            let r_fb = pg_leaf!(RootPage; i32s_0: 8, p0: dk.heap.as_ptr()).try_run()?;
            r_fb.p1
        } else {
            ptr::null_mut()
        };
        let r_so = pg_leaf!(RootPage; i32s_0: 8, p0: dk.old_rel.as_ptr(), b0: true).try_run()?;
        let old_slot = r_so.p1;
        let r_ss = pg_leaf!(RootPage; i32s_0: 8, p0: dk.heap.as_ptr(), b1: true).try_run()?;
        let seen_slot = r_ss.p1;
        let chunk_cxt = mcxt_create(None, c"sift dead keys", false)?.into_raw();
        let loop_res = (|| -> Result<(), SiftError> {
            let _r_rs = pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows.as_ptr(), b1: true).try_run()?;
            let mut more = true;
            let seen_typid = if dead.is_null() {
                let r_ha = pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: dk.heap.as_ptr()).try_run()?;
                r_ha.u32s_0
            } else {
                INVALID_OID
            };
            while more {
                let mut arr_st = ptr::null_mut::<u8>();
                let mut nkeys = 0usize;
                loop {
                    if nkeys >= DEAD_KEYS_CHUNK {
                        break;
                    }
                    let r_gt = pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows.as_ptr(), p1: old_slot).try_run()?;
                    more = r_gt.b0;
                    if !more {
                        break;
                    }
                    if !dead.is_null() {
                        let _r_nr =
                        pg_leaf!(RootCache; i32s_0: 8, i32s_2: 5, i32s_3: i32::from(oatt), p0: dead, p1: old_slot, b1: true).try_run()?
                    ;
                    }
                    let mut r_ga = pg_leaf!(RootPage; i32s_0: 10, p0: old_slot, i32s_2: i32::from(oatt));
                    r_ga.try_call()?;
                    if r_ga.b0 {
                        continue;
                    }
                    let r_ac =
                    pg_leaf!(RootPage; i32s_0: 8, p0: arr_st, p1: chunk_cxt, u32s_0: intype, u64s_0: r_ga.u64s_0, b2: true).try_run()?
                ;
                    arr_st = r_ac.p1.cast();
                    nkeys += 1;
                }
                if nkeys > 0 {
                    let r_ma = pg_leaf!(RootPage; i32s_0: 10, p0: arr_st, p1: chunk_cxt, b1: true).try_run()?;
                    let _r_sc =
                    pg_leaf!(RootPage; i32s_0: 5, p0: scan, i32s_2: SK_SEARCHARRAY as i32, i32s_3: 1, u32s_0: intype, u32s_1: coll0, u32s_2: eq, u64s_0: r_ma.u64s_0).try_run()?
                ;
                    if dead.is_null() {
                        loop {
                            let r_ns = pg_leaf!(RootPage; i32s_0: 1, p0: scan, p1: seen_slot, b3: true).try_run()?;
                            if !r_ns.b0 {
                                break;
                            }
                            let mut r_hd = pg_leaf!(RootPage; i32s_0: 11, p0: seen_slot);
                            r_hd.try_call()?;
                            if r_hd.b0 && r_hd.u32s_3 == dk.cid && xid_is_current(r_hd.u32s_2) {
                                let r_ga =
                                    pg_leaf!(RootPage; i32s_0: 10, p0: seen_slot, i32s_2: i32::from(hatt)).try_run()?;
                                let mut rec = SiftTombC::default();
                                let r_cr2 =
                                pg_leaf!(RootPage; i32s_0: 1, p0: dk.index.as_ptr(), p1: (&raw mut rec), u32s_0: seen_typid, u32s_1: u32::from(SIFT_TOMB_KEY_WITNESS), u64s_0: r_ga.u64s_0).try_run()?
                            ;
                                if r_cr2.b0 {
                                    tomb_hold_impl(dk.index, &rec)?;
                                }
                            }
                        }
                    } else {
                        loop {
                            let r_nt = pg_leaf!(RootPage; i32s_0: 6, p0: scan).try_run()?;
                            if !r_nt.b0 {
                                break;
                            }
                            let (tblk, toff) = (r_nt.u32s_0, r_nt.u32s_1 as u16);
                            let r_ft =
                            pg_leaf!(RootPage; i32s_0: 9, p0: fetch, p1: dirty_snap, p2: seen_slot, u32s_0: tblk, u32s_1: u32::from(toff)).try_run()?
                        ;
                            if r_ft.b0 {
                                continue;
                            }
                            let kk = tid_to_key(tblk, toff);
                            if let Some((log, dead_ref)) = &mut tombs {
                                add_dead_key(log.as_mut(), *dead_ref, kk)?;
                            }
                            if keep && !dead_share_push_impl(kk) {
                                keep = false;
                            }
                        }
                    }
                }
                crate::pg::mcxt::host_mcxt_reset(chunk_cxt)?;
            }
            if keep {
                dead_share_finish_impl(true, hmeta.oid, uoid, dk.old_rows, dk.cid, dk.sub);
            } else if !dead.is_null() {
                dead_share_reset_impl();
            }
            if !dead.is_null() {
                let _r_de = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 5, p0: dead).try_run()?;
            }
            Ok(())
        })();
        let mut loop_res = loop_res;
        loop_res = loop_res.and(crate::pg::mcxt::host_mcxt_delete(chunk_cxt));
        let mut release = |mut page: RootPage| {
            let r = page.try_call();
            if loop_res.is_ok() {
                loop_res = r;
            }
        };
        for slot in [seen_slot, old_slot] {
            release(pg_leaf!(RootPage; i32s_0: 7, p0: slot, b1: true));
        }
        if !fetch.is_null() {
            release(pg_leaf!(RootPage; i32s_0: 7, p0: fetch, b0: true));
        }
        release(pg_leaf!(RootPage; i32s_0: 7, p0: scan));
        if !snap.is_null() {
            release(pg_leaf!(RootPage; i32s_0: 3, p0: snap, b1: true));
        }
        drop(uidx);
        loop_res
    }
}
fn add_dead_key(
    log: &mut crate::tomb::abi::CSiftTombLog,
    dead: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    kk: u64,
) -> Result<(), SiftError> {
    unsafe {
        if !own_tomb_entry(log, kk)? {
            let _r_da = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 5, p0: dead.as_ptr(), u64s_0: kk, b0: true).try_run()?;
        }
        Ok(())
    }
}
pub(super) fn open_unique_index(
    uoid: u32,
) -> Result<(sift_pg_base::pg::OpenRel<sift_pg_base::pg::IndexRel>, u32, u32, u32), SiftError> {
    let uidx =
        sift_pg_base::pg::OpenRel::<sift_pg_base::pg::IndexRel>::open(uoid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?
            .locked_to_commit();
    let umeta = rel_meta_info(&uidx)?;
    let intype = umeta.opcintype0;
    let (opf0, coll0) = (umeta.opfamily[0], umeta.indcollation[0]);
    let r_opc =
        unsafe { pg_leaf!(RootFormat; i32s_0: 13, u32s_0: opf0, u32s_2: intype, i32s_2: BTEQUAL_STRAT).try_run()? };
    let eq = r_opc.u32s_1;
    Ok((uidx, intype, coll0, eq))
}
pub(super) fn begin_unique_scan<'a>(
    heap: &'a sift_abi::HostRel,
    uidx: &'a sift_abi::HostRel,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<
    (&'a sift_abi::HostIndexScan, Option<sift_pg_base::pg::borrow::PgRef<'a, sift_pg_sys::pg::IndexFetchTableData>>),
    SiftError,
> {
    unsafe {
        let r_bs = {
            pg_leaf!(RootPage; i32s_0: 4, p0: heap.as_ptr(), p1: uidx.as_ptr(), p2: snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), i32s_2: 1).try_run()?
        };
        Ok((
            r_bs.p3.as_ref().ok_or_else(|| SiftError::invariant("missing unique index scan"))?,
            sift_pg_base::pg::borrow::PgRef::from_raw(r_bs.p4),
        ))
    }
}
