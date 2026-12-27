use crate::abi::pg_req::{
    RootArgument, RootCache, RootDescriptor, RootFormat, RootOpen, RootOptions, RootPage,
    RootPredicate, RootWriteBuffer,
};
use crate::abi::ws::SK_SEARCHARRAY;
use crate::conn::SIFT_TOMB_KEY_WITNESS;
use crate::consts::BT_EQUAL as BTEQUAL_STRAT;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, ERRCODE_INVALID_PARAM, ERRCODE_UNDEFINED_COLUMN, NO_LOCK, cstr_of,
    list_free, list_len, list_nth_oid, mcxt_create, mcxt_delete, mcxt_reset, opt_str, pg_error,
    pg_notice, rel_meta_info, xid_is_current,
};
use crate::root::rowkey::{
    dead_share_begin_impl, dead_share_finish_impl, dead_share_get_impl, dead_share_push_impl,
    dead_share_reset_impl, row_key_attno_impl, row_key_notnull_impl, row_key_unique_impl,
};
use crate::root::supersede::tomb_hold_impl;
use crate::root::tomblog::{col_log_create_impl, col_log_impl};
use crate::track::{INVALID_OID, SiftTombC, tid_to_key};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
pub(super) const DEAD_KEYS_CHUNK: usize = 8192;
pub(crate) unsafe fn rk_check_column_rs(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    name: *const c_char,
    build: bool,
    repack: bool,
) -> Result<(), SiftError> {
    unsafe {
        let hmeta = rel_meta_info(heap)?;
        let imeta = rel_meta_info(index)?;
        let r_an =
            pg_leaf!(RootFormat; i32s_0: 10, u32s_0: hmeta.oid, p0: name.cast_mut()).try_run()?;
        let att = r_an.i32s_2 as i16;
        let nm_s = CStr::from_ptr(name).to_str().unwrap_or("");
        let hnm_s = CStr::from_ptr(hmeta.name).to_str().unwrap_or("");
        let inm_s = CStr::from_ptr(imeta.name).to_str().unwrap_or("");
        if att == 0 {
            return pg_error(
                ERRCODE_UNDEFINED_COLUMN as u32,
                &format!("track_changes: table \"{hnm_s}\" has no column \"{nm_s}\""),
                None,
                None,
            );
        }
        let mut covered = false;
        for i in 0..(imeta.nkeyatts.max(0) as usize) {
            if *imeta.indkey.add(i) == att {
                covered = true;
                break;
            }
        }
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
                    Some(
                        "A row is found by its key: declare the column NOT NULL, or use its primary key.",
                    ),
                );
            }
            if row_key_unique_impl(heap, att)? == INVALID_OID {
                if build {
                    let r_ref = pg_leaf!(RootFormat; i32s_0: 5, p0: index).try_run()?;
                    let iref = CStr::from_ptr(r_ref.p1.cast()).to_str().unwrap_or("");
                    pg_notice(
                        &format!(
                            "sift_col index \"{inm_s}\": track_changes column \"{nm_s}\" has no unique index of its own yet"
                        ),
                        Some(
                            "Reads check the heap until the table has a UNIQUE or PRIMARY KEY constraint on the column alone, and a row written before that is not in the log, so the log stays incomplete after it.",
                        ),
                        Some(&format!(
                            "REINDEX INDEX {iref} gives it a baseline once the constraint exists."
                        )),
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
pub(crate) unsafe fn rk_add_point_tid_rs(
    index: *mut sift_abi::HostRel,
    rk: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let tid = opt_str(index, 1);
        let r_has =
            pg_leaf!(RootPredicate; i32s_0: 2, p0: tid.cast_mut(), p1: rk.cast_mut()).try_run()?;
        if r_has.b0 {
            return Ok(());
        }
        let tid_s = CStr::from_ptr(tid).to_str().unwrap_or("");
        let rk_s = CStr::from_ptr(rk).to_str().unwrap_or("");
        let next = if tid_s.is_empty() || tid_s == "auto" {
            format!("auto: {rk_s}")
        } else if tid_s == "off" {
            rk_s.to_owned()
        } else {
            format!("{tid_s}, {rk_s}")
        };
        let cnext = cstr_of(&next);
        let mut r_set = pg_leaf!(RootFormat; i32s_0: 16, p0: index, p2: c"point_tid_columns".as_ptr().cast_mut(), p3: cnext.as_ptr().cast_mut());
        r_set.try_call()
    }
}
pub(crate) struct DeadKeysReq {
    pub index: *mut sift_abi::HostRel,
    pub heap: *mut sift_abi::HostRel,
    pub old_rel: *mut c_void,
    pub old_rows: *mut c_void,
    pub cid: u32,
    pub sub: u32,
    pub tombstone: bool,
}
unsafe fn own_tomb_entry(log: *mut c_void, key: u64) -> bool {
    unsafe {
        let mut n: c_int = 0;
        let ptr = crate::tomb::entry::sift_tomb_find(log.cast(), key, &mut n);
        let slice = crate::guard::opt_slice(ptr.cast::<SiftTombC>(), n.max(0) as usize);
        slice.iter().any(|e| xid_is_current(e.xid))
    }
}
unsafe fn other_tracker_rs(
    index: *mut sift_abi::HostRel,
    heap: *mut sift_abi::HostRel,
    hatt: i16,
) -> Result<bool, SiftError> {
    unsafe {
        let imeta = rel_meta_info(index)?;
        let hmeta = rel_meta_info(heap)?;
        let r_il = pg_leaf!(RootFormat; i32s_0: 7, p0: heap).try_run()?;
        let oids = r_il.p1;
        let n = list_len(oids.cast());
        let mut found = false;
        for i in 0..n {
            let oid = list_nth_oid(oids.cast(), i);
            if oid == imeta.oid {
                continue;
            }
            let mut r_po = pg_leaf!(RootFormat; i32s_0: 4, u32s_0: oid);
            if let Err(e) = r_po.try_call() {
                list_free(oids.cast());
                return Err(e);
            }
            let other = r_po.p1;
            let ometa = rel_meta_info(other.cast());
            let same = match ometa {
                Ok(om)
                    if om.is_ready
                        && om.is_col_index
                        && super::rowkey::row_key_on_impl(other.cast()) =>
                {
                    let rk = opt_str(other.cast(), 0);
                    let mut r_an =
                        pg_leaf!(RootFormat; i32s_0: 10, u32s_0: hmeta.oid, p0: rk.cast_mut());
                    {
                        let _ = r_an.try_call();
                    };
                    r_an.i32s_2 == i32::from(hatt)
                }
                _ => false,
            };
            let mut r_pc = pg_leaf!(RootFormat; i32s_0: 17, p0: other);
            {
                let _ = r_pc.try_call();
            };
            if same {
                found = true;
                break;
            }
        }
        list_free(oids.cast());
        Ok(found)
    }
}
pub(crate) unsafe fn dead_keys_write_rs(arg: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let dk = &*(arg.cast::<DeadKeysReq>());
        let r_cr = pg_leaf!(RootOptions; i32s_0: 2, p0: dk.index).try_run()?;
        let rk_att = r_cr.i32s_2;
        let imeta = rel_meta_info(dk.index)?;
        let hatt = *imeta.indkey.add((rk_att - 1) as usize);
        let oatt = row_key_attno_impl(dk.index, dk.old_rel.cast())?;
        let r_fl = pg_leaf!(RootWriteBuffer; i32s_0: 4, p0: dk.index).try_run()?;
        let journal = r_fl.b2;
        let write = dk.tombstone || journal;
        let uoid = if write {
            row_key_unique_impl(dk.heap, hatt)?
        } else {
            INVALID_OID
        };
        if !row_key_notnull_impl(dk.heap, hatt)? || (write && uoid == INVALID_OID) {
            let log = col_log_impl(dk.index, true)?;
            if !log.is_null() {
                let r_l = pg_leaf!(RootCache; i32s_0: 2, p0: log).try_run()?;
                if r_l.u32s_4 != 0 {
                    let _r_sc = pg_leaf!(RootCache; i32s_0: 3, p0: dk.index, p1: log, b1: true)
                        .try_run()?;
                }
            }
            return Ok(());
        }
        if !write {
            return Ok(());
        }
        let (mut log, mut dead) = (ptr::null_mut(), ptr::null_mut());
        if dk.tombstone {
            log = col_log_impl(dk.index, true)?;
            if log.is_null() {
                col_log_create_impl(dk.index)?;
                log = col_log_impl(dk.index, true)?;
            }
            if journal {
                let r_oa =
                    pg_leaf!(RootDescriptor; i32s_0: i32::from(oatt), p0: dk.old_rel).try_run()?;
                let typid = r_oa.u32s_0;
                let r_sl = pg_leaf!(RootPage; i32s_0: 8, p0: dk.old_rel, b0: true).try_run()?;
                let old_slot = r_sl.p1;
                let mut recs = Vec::<SiftTombC>::with_capacity(DEAD_KEYS_CHUNK);
                let jres = (|| -> Result<(), SiftError> {
                    let _r_rs =
                        pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows, b1: true).try_run()?;
                    loop {
                        let r_gt = pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows, p1: old_slot)
                            .try_run()?;
                        if !r_gt.b0 {
                            break;
                        }
                        let mut r_ga =
                            pg_leaf!(RootPage; i32s_0: 10, p0: old_slot, i32s_2: i32::from(oatt));
                        r_ga.try_call()?;
                        if !r_ga.b0 {
                            let mut rec = SiftTombC::default();
                            let r_cr2 =
                            pg_leaf!(RootPage; i32s_0: 1, p0: dk.index, p1: (&raw mut rec), u32s_0: typid, u32s_1: 0, u64s_0: r_ga.u64s_0).try_run()?
                        ;
                            if r_cr2.b0 {
                                recs.push(rec);
                                if recs.len() == DEAD_KEYS_CHUNK {
                                    let mut r_am = pg_leaf!(RootCache; i32s_0: 7, i32s_2: 10, i32s_3: recs.len() as i32, p0: dk.index, p1: log, p2: recs.as_ptr().cast_mut());
                                    r_am.try_call()?;
                                    recs.clear();
                                }
                            }
                        }
                    }
                    if !recs.is_empty() {
                        let _r_am =
                        pg_leaf!(RootCache; i32s_0: 7, i32s_2: 10, i32s_3: recs.len() as i32, p0: dk.index, p1: log, p2: recs.as_ptr().cast_mut()).try_run()?
                    ;
                    }
                    Ok(())
                })();
                let mut r_ds = pg_leaf!(RootPage; i32s_0: 7, p0: old_slot, b1: true);
                {
                    let _ = r_ds.try_call();
                };
                jres?;
            }
            let mut r_db =
                pg_leaf!(RootCache; i32s_0: 8, i32s_2: 4, p0: dk.index, p1: log, p2: dk.old_rel);
            r_db.try_call()?;
            dead = r_db.p3;
        }
        let hmeta = rel_meta_info(dk.heap)?;
        if !dead.is_null() {
            let (mut shared_keys, mut nshared) = (ptr::null(), 0);
            if dead_share_get_impl(
                hmeta.oid,
                uoid,
                dk.old_rows,
                dk.cid,
                dk.sub,
                &mut shared_keys,
                &mut nshared,
            ) {
                let sl = crate::guard::opt_slice(shared_keys, nshared.max(0) as usize);
                for &kk in sl {
                    add_dead_key(log, dead, kk)?;
                }
                let _r_de = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 5, p0: dead).try_run()?;
                return Ok(());
            }
        }
        let mut keep = !dead.is_null() && other_tracker_rs(dk.index, dk.heap, hatt)?;
        if keep {
            dead_share_begin_impl()?;
        }
        let (uidx, intype, coll0, eq) = open_unique_index(uoid)?;
        let r_drt = pg_leaf!(RootPage; i32s_0: 3).try_run()?;
        let (dirty_snap, mut snap) = (r_drt.p1, ptr::null_mut());
        if dead.is_null() {
            let r_sn = pg_leaf!(RootPage; i32s_0: 3, u32s_0: dk.cid, b0: true).try_run()?;
            snap = r_sn.p1;
        }
        let (scan, _) = begin_unique_scan(dk.heap, uidx, snap.cast())?;
        let fetch = if !dead.is_null() {
            let r_fb = pg_leaf!(RootPage; i32s_0: 8, p0: dk.heap).try_run()?;
            r_fb.p1
        } else {
            ptr::null_mut()
        };
        let r_so = pg_leaf!(RootPage; i32s_0: 8, p0: dk.old_rel, b0: true).try_run()?;
        let old_slot = r_so.p1;
        let r_ss = pg_leaf!(RootPage; i32s_0: 8, p0: dk.heap, b1: true).try_run()?;
        let seen_slot = r_ss.p1;
        let chunk_cxt = mcxt_create(ptr::null_mut(), c"sift dead keys", false)?;
        let loop_res = (|| -> Result<(), SiftError> {
            let _r_rs = pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows, b1: true).try_run()?;
            let mut more = true;
            let seen_typid = if dead.is_null() {
                let r_ha =
                    pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: dk.heap).try_run()?;
                r_ha.u32s_0
            } else {
                INVALID_OID
            };
            while more {
                let mut arr_st = ptr::null_mut::<core::ffi::c_void>();
                let mut nkeys = 0usize;
                while nkeys < DEAD_KEYS_CHUNK {
                    let r_gt = pg_leaf!(RootArgument; i32s_0: 3, p0: dk.old_rows, p1: old_slot)
                        .try_run()?;
                    more = r_gt.b0;
                    if !more {
                        break;
                    }
                    if !dead.is_null() {
                        let _r_nr =
                        pg_leaf!(RootCache; i32s_0: 8, i32s_2: 5, i32s_3: i32::from(oatt), p0: dead, p1: old_slot, b1: true).try_run()?
                    ;
                    }
                    let mut r_ga =
                        pg_leaf!(RootPage; i32s_0: 10, p0: old_slot, i32s_2: i32::from(oatt));
                    r_ga.try_call()?;
                    if r_ga.b0 {
                        continue;
                    }
                    let r_ac =
                    pg_leaf!(RootPage; i32s_0: 8, p0: arr_st, p1: chunk_cxt, u32s_0: intype, u64s_0: r_ga.u64s_0, b2: true).try_run()?
                ;
                    arr_st = r_ac.p1;
                    nkeys += 1;
                }
                if nkeys > 0 {
                    let r_ma = pg_leaf!(RootPage; i32s_0: 10, p0: arr_st, p1: chunk_cxt, b1: true)
                        .try_run()?;
                    let _r_sc =
                    pg_leaf!(RootPage; i32s_0: 5, p0: scan, i32s_2: SK_SEARCHARRAY as i32, i32s_3: 1, u32s_0: intype, u32s_1: coll0, u32s_2: eq, u64s_0: r_ma.u64s_0).try_run()?
                ;
                    if dead.is_null() {
                        loop {
                            let mut r_ns =
                                pg_leaf!(RootPage; i32s_0: 1, p0: scan, p1: seen_slot, b3: true);
                            r_ns.try_call()?;
                            if !r_ns.b0 {
                                break;
                            }
                            let mut r_hd = pg_leaf!(RootPage; i32s_0: 11, p0: seen_slot);
                            r_hd.try_call()?;
                            if r_hd.b0 && r_hd.u32s_3 == dk.cid && xid_is_current(r_hd.u32s_2) {
                                let r_ga =
                                pg_leaf!(RootPage; i32s_0: 10, p0: seen_slot, i32s_2: i32::from(hatt)).try_run()?
                            ;
                                let mut rec = SiftTombC::default();
                                let r_cr2 =
                                pg_leaf!(RootPage; i32s_0: 1, p0: dk.index, p1: (&raw mut rec), u32s_0: seen_typid, u32s_1: u32::from(SIFT_TOMB_KEY_WITNESS), u64s_0: r_ga.u64s_0).try_run()?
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
                            add_dead_key(log, dead, kk)?;
                            if keep && !dead_share_push_impl(kk) {
                                keep = false;
                            }
                        }
                    }
                }
                mcxt_reset(chunk_cxt);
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
        mcxt_delete(chunk_cxt);
        let release = |mut page: RootPage| {
            let _ = page.try_call();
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
        let mut r_cl = pg_leaf!(RootOpen; i32s_0: 6, p0: uidx, i32s_2: NO_LOCK);
        {
            let _ = r_cl.try_call();
        };
        loop_res
    }
}
unsafe fn add_dead_key(log: *mut c_void, dead: *mut c_void, kk: u64) -> Result<(), SiftError> {
    unsafe {
        if !own_tomb_entry(log, kk) {
            let _r_da = pg_leaf!(RootCache; i32s_0: 8, i32s_2: 5, p0: dead, u64s_0: kk, b0: true)
                .try_run()?;
        }
        Ok(())
    }
}
pub(super) fn open_unique_index(uoid: u32) -> Result<(*mut c_void, u32, u32, u32), SiftError> {
    unsafe {
        let r_op =
            pg_leaf!(RootOpen; i32s_0: 3, u32s_0: uoid, i32s_2: ACCESS_SHARE_LOCK).try_run()?;
        let uidx = r_op.p0;
        let umeta = rel_meta_info(uidx.cast())?;
        let intype = umeta.opcintype0;
        let (opf0, coll0) = (*umeta.opfamily, *umeta.indcollation);
        let mut r_opc =
            pg_leaf!(RootFormat; i32s_0: 13, u32s_0: opf0, u32s_2: intype, i32s_2: BTEQUAL_STRAT);
        r_opc.try_call()?;
        let eq = r_opc.u32s_1;
        Ok((uidx, intype, coll0, eq))
    }
}
pub(super) unsafe fn begin_unique_scan(
    heap: *mut sift_abi::HostRel,
    uidx: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let r_bs = unsafe {
        pg_leaf!(RootPage; i32s_0: 4, p0: heap, p1: uidx, p2: snap, i32s_2: 1).try_run()?
    };
    Ok((r_bs.p3, r_bs.p4))
}
