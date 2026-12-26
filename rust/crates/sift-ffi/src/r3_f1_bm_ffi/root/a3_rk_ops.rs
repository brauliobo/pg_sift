//! Rust orchestration for Format 1 rowkey column validation, point_tid option
//! updates, and dead-key scanning (split out of `a3_rk_tl.rs`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;

use crate::r3_f1_bm_ffi::conn::SIFT_TOMB_KEY_WITNESS;
use crate::r3_f1_bm_ffi::pg_req_a::SiftF1APgReq;
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, ERRCODE_INVALID_PARAM, ERRCODE_UNDEFINED_COLUMN, NO_LOCK, call3,
    call3_infallible, cstr_of, list_free, list_len, list_nth_oid, mcxt_create, mcxt_delete,
    mcxt_reset, opt_str, pg_error, pg_notice, rel_meta_info, xid_is_current,
};
use crate::r3_f1_bm_ffi::root::rowkey::{
    dead_share_begin_impl, dead_share_finish_impl, dead_share_get_impl, dead_share_push_impl,
    dead_share_reset_impl, row_key_attno_impl, row_key_notnull_impl, row_key_unique_impl,
};
use crate::r3_f1_bm_ffi::root::supersede::tomb_hold_impl;
use crate::r3_f1_bm_ffi::root::tomblog::{col_log_create_impl, col_log_impl};
use crate::r3_f1_bm_ffi::track::{INVALID_OID, SiftTombC, tid_to_key};

use crate::r3_f1_bm_ffi::f1_engine::BT_EQUAL as BTEQUAL_STRAT;
use crate::r3_f1_ws_ffi::abi::SK_SEARCHARRAY;
pub(super) const DEAD_KEYS_CHUNK: usize = 8192;

pub(crate) unsafe fn rk_check_column_rs(
    heap: *mut c_void,
    index: *mut c_void,
    name: *const c_char,
    build: bool,
    repack: bool,
) -> Result<(), SiftError> {
    let hmeta = unsafe { rel_meta_info(heap)? };
    let imeta = unsafe { rel_meta_info(index)? };
    let mut r_an = SiftF1APgReq::sub(10)
        .u(0, hmeta.oid)
        .p(0, name.cast_mut().cast());
    unsafe { call3(2, &mut r_an)? };
    let att = r_an.i32s[2] as i16;
    let nm_s = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    let hnm_s = unsafe { CStr::from_ptr(hmeta.name) }.to_str().unwrap_or("");
    let inm_s = unsafe { CStr::from_ptr(imeta.name) }.to_str().unwrap_or("");
    if att == 0 {
        return unsafe {
            pg_error(
                ERRCODE_UNDEFINED_COLUMN as u32,
                &format!("track_changes: table \"{hnm_s}\" has no column \"{nm_s}\""),
                None,
                None,
            )
        };
    }
    let mut covered = false;
    for i in 0..(imeta.nkeyatts.max(0) as usize) {
        if unsafe { *imeta.indkey.add(i) } == att {
            covered = true;
            break;
        }
    }
    if !covered {
        return unsafe {
            pg_error(
                ERRCODE_INVALID_PARAM,
                &format!("track_changes: column \"{nm_s}\" is not a plain column of the index"),
                None,
                Some("Name a column the index holds, or add it to the column list of the index."),
            )
        };
    }
    if !repack {
        if !unsafe { row_key_notnull_impl(heap, att)? } {
            return unsafe {
                pg_error(
                    ERRCODE_INVALID_PARAM,
                    &format!("track_changes: column \"{nm_s}\" can be NULL"),
                    None,
                    Some(
                        "A row is found by its key: declare the column NOT NULL, or use its primary key.",
                    ),
                )
            };
        }
        if unsafe { row_key_unique_impl(heap, att)? } == INVALID_OID {
            if build {
                let mut r_ref = SiftF1APgReq::sub(5).p(0, index);
                unsafe { call3(2, &mut r_ref)? };
                let iref = unsafe { CStr::from_ptr(r_ref.p[1].cast()) }
                    .to_str()
                    .unwrap_or("");
                unsafe {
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
                }
            } else {
                return unsafe {
                    pg_error(
                        ERRCODE_INVALID_PARAM,
                        &format!("track_changes: column \"{nm_s}\" has no unique index of its own"),
                        Some(
                            "The index replaces the older entries of a key when the row is updated, which is exact only when no two live rows share the key.",
                        ),
                        Some(
                            "Create a UNIQUE or PRIMARY KEY constraint on the column alone: not deferrable, not partial, not on an expression, not on several columns.",
                        ),
                    )
                };
            }
        }
    }
    Ok(())
}

pub(crate) unsafe fn rk_add_point_tid_rs(
    index: *mut c_void,
    rk: *const c_char,
) -> Result<(), SiftError> {
    let tid = unsafe { opt_str(index, 1) };
    let mut r_has = SiftF1APgReq::sub(2)
        .p(0, tid.cast_mut().cast())
        .p(1, rk.cast_mut().cast());
    unsafe { call3(0, &mut r_has)? };
    if r_has.b[0] {
        return Ok(());
    }
    let tid_s = unsafe { CStr::from_ptr(tid) }.to_str().unwrap_or("");
    let rk_s = unsafe { CStr::from_ptr(rk) }.to_str().unwrap_or("");
    let next = if tid_s.is_empty() || tid_s == "auto" {
        format!("auto: {rk_s}")
    } else if tid_s == "off" {
        rk_s.to_owned()
    } else {
        format!("{tid_s}, {rk_s}")
    };
    let cnext = cstr_of(&next);
    let mut r_set = SiftF1APgReq::sub(16)
        .p(0, index)
        .p(2, c"point_tid_columns".as_ptr().cast_mut().cast())
        .p(3, cnext.as_ptr().cast_mut().cast());
    unsafe { call3(2, &mut r_set) }
}

pub(crate) struct DeadKeysReq {
    pub index: *mut c_void,
    pub heap: *mut c_void,
    pub old_rel: *mut c_void,
    pub old_rows: *mut c_void,
    pub cid: u32,
    pub sub: u32,
    pub tombstone: bool,
}

unsafe fn own_tomb_entry(log: *mut c_void, key: u64) -> bool {
    let mut n: c_int = 0;
    let ptr =
        unsafe { crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_find(log.cast(), key, &mut n) };
    let slice = unsafe { crate::guard::opt_slice(ptr.cast::<SiftTombC>(), n.max(0) as usize) };
    slice.iter().any(|e| unsafe { xid_is_current(e.xid) })
}

unsafe fn other_tracker_rs(
    index: *mut c_void,
    heap: *mut c_void,
    hatt: i16,
) -> Result<bool, SiftError> {
    let imeta = unsafe { rel_meta_info(index)? };
    let hmeta = unsafe { rel_meta_info(heap)? };
    let mut r_il = SiftF1APgReq::sub(7).p(0, heap);
    unsafe { call3(2, &mut r_il)? };
    let oids = r_il.p[1];
    let n = unsafe { list_len(oids) };
    let mut found = false;
    for i in 0..n {
        let oid = unsafe { list_nth_oid(oids, i) };
        if oid == imeta.oid {
            continue;
        }
        let mut r_po = SiftF1APgReq::sub(4).u(0, oid);
        if let Err(e) = unsafe { call3(2, &mut r_po) } {
            unsafe { list_free(oids) };
            return Err(e);
        }
        let other = r_po.p[1];
        let ometa = unsafe { rel_meta_info(other) };
        let same = match ometa {
            Ok(om) if om.is_ready && om.is_col_index && super::rowkey::row_key_on_impl(other) => {
                let rk = unsafe { opt_str(other, 0) };
                let mut r_an = SiftF1APgReq::sub(10)
                    .u(0, hmeta.oid)
                    .p(0, rk.cast_mut().cast());
                unsafe { call3_infallible(2, &mut r_an) };
                r_an.i32s[2] == i32::from(hatt)
            }
            _ => false,
        };
        let mut r_pc = SiftF1APgReq::sub(17).p(0, other);
        unsafe { call3_infallible(2, &mut r_pc) };
        if same {
            found = true;
            break;
        }
    }
    unsafe { list_free(oids) };
    Ok(found)
}

pub(crate) unsafe fn dead_keys_write_rs(arg: *mut c_void) -> Result<(), SiftError> {
    let dk = unsafe { &*(arg.cast::<DeadKeysReq>()) };
    let mut r_cr = SiftF1APgReq::sub(2).p(0, dk.index);
    unsafe { call3(5, &mut r_cr)? };
    let rk_att = r_cr.i32s[2];
    let imeta = unsafe { rel_meta_info(dk.index)? };
    let hatt = unsafe { *imeta.indkey.add((rk_att - 1) as usize) };
    let oatt = unsafe { row_key_attno_impl(dk.index, dk.old_rel)? };
    let mut r_fl = SiftF1APgReq::sub(4).p(0, dk.index);
    unsafe { call3(15, &mut r_fl)? };
    let journal = r_fl.b[2];
    let write = dk.tombstone || journal;
    let uoid = if write {
        unsafe { row_key_unique_impl(dk.heap, hatt)? }
    } else {
        INVALID_OID
    };

    if !unsafe { row_key_notnull_impl(dk.heap, hatt)? } || (write && uoid == INVALID_OID) {
        let log = col_log_impl(dk.index, true)?;
        if !log.is_null() {
            let mut r_l = SiftF1APgReq::sub(2).p(0, log);
            unsafe { call3(17, &mut r_l)? };
            if r_l.u32s[4] != 0 {
                let mut r_sc = SiftF1APgReq::sub(3).p(0, dk.index).p(1, log).b(1, true);
                unsafe { call3(17, &mut r_sc)? };
            }
        }
        return Ok(());
    }
    if !write {
        return Ok(());
    }

    let mut log = ptr::null_mut();
    let mut dead = ptr::null_mut();
    if dk.tombstone {
        log = col_log_impl(dk.index, true)?;
        if log.is_null() {
            col_log_create_impl(dk.index)?;
            log = col_log_impl(dk.index, true)?;
        }
        if journal {
            let mut r_oa = SiftF1APgReq::sub(i32::from(oatt)).p(0, dk.old_rel);
            unsafe { call3(4, &mut r_oa)? };
            let typid = r_oa.u32s[0];
            let mut r_sl = SiftF1APgReq::sub(8).p(0, dk.old_rel).b(0, true);
            unsafe { call3(20, &mut r_sl)? };
            let old_slot = r_sl.p[1];
            let mut recs = Vec::<SiftTombC>::with_capacity(DEAD_KEYS_CHUNK);
            let jres = (|| -> Result<(), SiftError> {
                let mut r_rs = SiftF1APgReq::sub(3).p(0, dk.old_rows).b(1, true);
                unsafe { call3(11, &mut r_rs)? };
                loop {
                    let mut r_gt = SiftF1APgReq::sub(3).p(0, dk.old_rows).p(1, old_slot);
                    unsafe { call3(11, &mut r_gt)? };
                    if !r_gt.b[0] {
                        break;
                    }
                    let mut r_ga = SiftF1APgReq::sub(10).p(0, old_slot).i(2, i32::from(oatt));
                    unsafe { call3(20, &mut r_ga)? };
                    if !r_ga.b[0] {
                        let mut rec = SiftTombC::default();
                        let mut r_cr2 = SiftF1APgReq::sub(1)
                            .p(0, dk.index)
                            .p(1, (&raw mut rec).cast())
                            .u(0, typid)
                            .u(1, 0)
                            .u64v(0, r_ga.u64s[0]);
                        unsafe { call3(20, &mut r_cr2)? };
                        if r_cr2.b[0] {
                            recs.push(rec);
                            if recs.len() == DEAD_KEYS_CHUNK {
                                let mut r_am = SiftF1APgReq::sub(7)
                                    .i(2, 10)
                                    .i(3, recs.len() as i32)
                                    .p(0, dk.index)
                                    .p(1, log)
                                    .p(2, recs.as_ptr().cast_mut().cast());
                                unsafe { call3(17, &mut r_am)? };
                                recs.clear();
                            }
                        }
                    }
                }
                if !recs.is_empty() {
                    let mut r_am = SiftF1APgReq::sub(7)
                        .i(2, 10)
                        .i(3, recs.len() as i32)
                        .p(0, dk.index)
                        .p(1, log)
                        .p(2, recs.as_ptr().cast_mut().cast());
                    unsafe { call3(17, &mut r_am)? };
                }
                Ok(())
            })();
            let mut r_ds = SiftF1APgReq::sub(7).p(0, old_slot).b(1, true);
            unsafe { call3_infallible(20, &mut r_ds) };
            jres?;
        }
        let mut r_db = SiftF1APgReq::sub(8)
            .i(2, 4)
            .p(0, dk.index)
            .p(1, log)
            .p(2, dk.old_rel);
        unsafe { call3(17, &mut r_db)? };
        dead = r_db.p[3];
    }

    let hmeta = unsafe { rel_meta_info(dk.heap)? };
    if !dead.is_null() {
        let mut shared_keys = ptr::null();
        let mut nshared = 0;
        if dead_share_get_impl(
            hmeta.oid,
            uoid,
            dk.old_rows,
            dk.cid,
            dk.sub,
            &mut shared_keys,
            &mut nshared,
        ) {
            let sl = unsafe { crate::guard::opt_slice(shared_keys, nshared.max(0) as usize) };
            for &kk in sl {
                if !unsafe { own_tomb_entry(log, kk) } {
                    let mut r_da = SiftF1APgReq::sub(8)
                        .i(2, 5)
                        .p(0, dead)
                        .u64v(0, kk)
                        .b(0, true);
                    unsafe { call3(17, &mut r_da)? };
                }
            }
            let mut r_de = SiftF1APgReq::sub(8).i(2, 5).p(0, dead);
            unsafe { call3(17, &mut r_de)? };
            return Ok(());
        }
    }

    let mut keep = !dead.is_null() && unsafe { other_tracker_rs(dk.index, dk.heap, hatt)? };
    if keep {
        dead_share_begin_impl()?;
    }

    let mut r_op = SiftF1APgReq::sub(3).u(0, uoid).i(2, ACCESS_SHARE_LOCK);
    unsafe { call3(8, &mut r_op)? };
    let uidx = r_op.p[0];
    let umeta = unsafe { rel_meta_info(uidx)? };
    let intype = umeta.opcintype0;
    let (opf0, coll0) = unsafe { (*umeta.opfamily, *umeta.indcollation) };
    let mut r_opc = SiftF1APgReq::sub(13)
        .u(0, opf0)
        .u(2, intype)
        .i(2, BTEQUAL_STRAT);
    unsafe { call3(2, &mut r_opc)? };
    let eq = r_opc.u32s[1];

    let mut r_drt = SiftF1APgReq::sub(3);
    unsafe { call3(20, &mut r_drt)? };
    let dirty_snap = r_drt.p[1];
    let mut snap = ptr::null_mut();
    if dead.is_null() {
        let mut r_sn = SiftF1APgReq::sub(3).u(0, dk.cid).b(0, true);
        unsafe { call3(20, &mut r_sn)? };
        snap = r_sn.p[1];
    }

    let mut r_bs = SiftF1APgReq::sub(4)
        .p(0, dk.heap)
        .p(1, uidx)
        .p(2, snap)
        .i(2, 1);
    unsafe { call3(20, &mut r_bs)? };
    let scan = r_bs.p[3];
    let fetch = if !dead.is_null() {
        let mut r_fb = SiftF1APgReq::sub(8).p(0, dk.heap);
        unsafe { call3(20, &mut r_fb)? };
        r_fb.p[1]
    } else {
        ptr::null_mut()
    };
    let mut r_so = SiftF1APgReq::sub(8).p(0, dk.old_rel).b(0, true);
    unsafe { call3(20, &mut r_so)? };
    let old_slot = r_so.p[1];
    let mut r_ss = SiftF1APgReq::sub(8).p(0, dk.heap).b(1, true);
    unsafe { call3(20, &mut r_ss)? };
    let seen_slot = r_ss.p[1];
    let chunk_cxt = unsafe { mcxt_create(ptr::null_mut(), c"sift dead keys", false)? };

    let loop_res = (|| -> Result<(), SiftError> {
        let mut r_rs = SiftF1APgReq::sub(3).p(0, dk.old_rows).b(1, true);
        unsafe { call3(11, &mut r_rs)? };
        let mut more = true;
        let seen_typid = if dead.is_null() {
            let mut r_ha = SiftF1APgReq::sub(i32::from(hatt)).p(0, dk.heap);
            unsafe { call3(4, &mut r_ha)? };
            r_ha.u32s[0]
        } else {
            INVALID_OID
        };
        while more {
            let mut arr_st = ptr::null_mut();
            let mut nkeys = 0usize;
            while nkeys < DEAD_KEYS_CHUNK {
                let mut r_gt = SiftF1APgReq::sub(3).p(0, dk.old_rows).p(1, old_slot);
                unsafe { call3(11, &mut r_gt)? };
                more = r_gt.b[0];
                if !more {
                    break;
                }
                if !dead.is_null() {
                    let mut r_nr = SiftF1APgReq::sub(8)
                        .i(2, 5)
                        .i(3, i32::from(oatt))
                        .p(0, dead)
                        .p(1, old_slot)
                        .b(1, true);
                    unsafe { call3(17, &mut r_nr)? };
                }
                let mut r_ga = SiftF1APgReq::sub(10).p(0, old_slot).i(2, i32::from(oatt));
                unsafe { call3(20, &mut r_ga)? };
                if r_ga.b[0] {
                    continue;
                }
                let mut r_ac = SiftF1APgReq::sub(8)
                    .p(0, arr_st)
                    .p(1, chunk_cxt.cast())
                    .u(0, intype)
                    .u64v(0, r_ga.u64s[0])
                    .b(2, true);
                unsafe { call3(20, &mut r_ac)? };
                arr_st = r_ac.p[1];
                nkeys += 1;
            }
            if nkeys > 0 {
                let mut r_ma = SiftF1APgReq::sub(10)
                    .p(0, arr_st)
                    .p(1, chunk_cxt.cast())
                    .b(1, true);
                unsafe { call3(20, &mut r_ma)? };
                let mut r_sc = SiftF1APgReq::sub(5)
                    .p(0, scan)
                    .i(2, SK_SEARCHARRAY)
                    .i(3, 1)
                    .u(0, intype)
                    .u(1, coll0)
                    .u(2, eq)
                    .u64v(0, r_ma.u64s[0]);
                unsafe { call3(20, &mut r_sc)? };
                if dead.is_null() {
                    loop {
                        let mut r_ns = SiftF1APgReq::sub(1).p(0, scan).p(1, seen_slot).b(3, true);
                        unsafe { call3(20, &mut r_ns)? };
                        if !r_ns.b[0] {
                            break;
                        }
                        let mut r_hd = SiftF1APgReq::sub(11).p(0, seen_slot);
                        unsafe { call3(20, &mut r_hd)? };
                        if r_hd.b[0]
                            && r_hd.u32s[3] == dk.cid
                            && unsafe { xid_is_current(r_hd.u32s[2]) }
                        {
                            let mut r_ga =
                                SiftF1APgReq::sub(10).p(0, seen_slot).i(2, i32::from(hatt));
                            unsafe { call3(20, &mut r_ga)? };
                            let mut rec = SiftTombC::default();
                            let mut r_cr2 = SiftF1APgReq::sub(1)
                                .p(0, dk.index)
                                .p(1, (&raw mut rec).cast())
                                .u(0, seen_typid)
                                .u(1, u32::from(SIFT_TOMB_KEY_WITNESS))
                                .u64v(0, r_ga.u64s[0]);
                            unsafe { call3(20, &mut r_cr2)? };
                            if r_cr2.b[0] {
                                tomb_hold_impl(dk.index, &rec)?;
                            }
                        }
                    }
                } else {
                    loop {
                        let mut r_nt = SiftF1APgReq::sub(6).p(0, scan);
                        unsafe { call3(20, &mut r_nt)? };
                        if !r_nt.b[0] {
                            break;
                        }
                        let (tblk, toff) = (r_nt.u32s[0], r_nt.u32s[1] as u16);
                        let mut r_ft = SiftF1APgReq::sub(9)
                            .p(0, fetch)
                            .p(1, dirty_snap)
                            .p(2, seen_slot)
                            .u(0, tblk)
                            .u(1, u32::from(toff));
                        unsafe { call3(20, &mut r_ft)? };
                        if r_ft.b[0] {
                            continue;
                        }
                        let kk = tid_to_key(tblk, toff);
                        if !unsafe { own_tomb_entry(log, kk) } {
                            let mut r_da = SiftF1APgReq::sub(8)
                                .i(2, 5)
                                .p(0, dead)
                                .u64v(0, kk)
                                .b(0, true);
                            unsafe { call3(17, &mut r_da)? };
                        }
                        if keep && !dead_share_push_impl(kk) {
                            keep = false;
                        }
                    }
                }
            }
            unsafe { mcxt_reset(chunk_cxt) };
        }
        Ok(())
    })();

    if loop_res.is_ok() {
        if keep {
            dead_share_finish_impl(true, hmeta.oid, uoid, dk.old_rows, dk.cid, dk.sub);
        } else if !dead.is_null() {
            dead_share_reset_impl();
        }
        if !dead.is_null() {
            let mut r_de = SiftF1APgReq::sub(8).i(2, 5).p(0, dead);
            unsafe { call3_infallible(17, &mut r_de) };
        }
    }
    unsafe { mcxt_delete(chunk_cxt) };
    let mut r_d1 = SiftF1APgReq::sub(7).p(0, seen_slot).b(1, true);
    unsafe { call3_infallible(20, &mut r_d1) };
    let mut r_d2 = SiftF1APgReq::sub(7).p(0, old_slot).b(1, true);
    unsafe { call3_infallible(20, &mut r_d2) };
    if !fetch.is_null() {
        let mut r_fe = SiftF1APgReq::sub(7).p(0, fetch).b(0, true);
        unsafe { call3_infallible(20, &mut r_fe) };
    }
    let mut r_es = SiftF1APgReq::sub(7).p(0, scan);
    unsafe { call3_infallible(20, &mut r_es) };
    if !snap.is_null() {
        let mut r_un = SiftF1APgReq::sub(3).p(0, snap).b(1, true);
        unsafe { call3_infallible(20, &mut r_un) };
    }
    let mut r_cl = SiftF1APgReq::sub(6).p(0, uidx).i(2, NO_LOCK);
    unsafe { call3_infallible(8, &mut r_cl) };
    loop_res
}

pub(crate) unsafe fn ensure_cstr(s: &str) -> CString {
    cstr_of(s)
}
