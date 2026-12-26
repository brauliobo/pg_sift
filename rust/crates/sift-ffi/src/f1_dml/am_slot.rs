//! Pure Rust Format 1 Table AM, `SiftTblSlot` ops, insert/multi_insert/new_filelocator/
//! truncate/copy_data/estimate_size, and `SIFT_TESTING` SQL helpers — zero legacy `OP_F1_SLOT_OPS`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::FROZEN_XID;
use sift_host::SiftError;

use crate::f1_dml::c_prims::{
    MemoryContextSwitchTo, f1_buf, f1_tup, f1_xact, ptr_at, rd_at, rel_off, scan_off,
    sift_key_from_tid, sift_key_to_tid, wr_at,
};
#[cfg(feature = "testing")]
use crate::f1_dml::c_prims::{f1_stor_a, f1_stor_b};
#[cfg(feature = "testing")]
use crate::f1_dml::core_ops::close_wbuf_rs;
use crate::f1_dml::core_ops::{
    append_rs, ensure_init_rs, fetch_lazy_rs, free_row_rs, rec_flag_rs, refresh_rs,
};
use crate::f1_dml::core_orch::{
    SIFT_TBL_OP_INSERT, sift_tbl_rel_invalidate, tbl_rel_impl, zero_row_ver,
};
use crate::f1_dml::gscan_exec::{group_locate_rs, gscan_fill_rs, gscan_ref_rs, gscan_unref_rs};
use crate::f1_dml::leaf::{
    BLCKSZ, Q_F1_GUC_VAL, Q_F1_XID_OP, SIFT_TBL_OPT_BULK_GROUPS, key_tid, tid_key,
};
use crate::f1_dml::load_exec::{load_finish_rs, load_row_rs, load_wanted_rs};
#[cfg(feature = "testing")]
use crate::f1_dml::seg_layout::bulk_refusal_rs;
use crate::f1_dml::seg_layout::{layout_check_rs, layout_ready_rs};
use crate::pg::externs::heap_free_minimal_tuple;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::{sift_tomb_find, sift_tomb_sync};
use crate::r3_tbl2_ffi::tbl_am_leaf::{detoast_slot_tuple_rs, slot_values_free_rs, slot_values_rs};
#[cfg(feature = "testing")]
use crate::r3_tbl2_ffi::tbl_leaf::{OP_CHECK_REQ, syscat, syscat_ptr, tbl_call};
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_NAME, Q_REL_OID, pfree, tbl_q, tbl_q_cstr};
use crate::r3_tbl2_ffi::tbl_opts_leaf::f1_opt_bool_rs;
use crate::r3_tbl2_ffi::{
    R3_ERR_FEATURE_NOT_SUPPORTED, R3_ERR_SERIALIZATION_FAILURE, cstr_str, pg_alloc_in,
    raise_pg_err, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};
use crate::table_core::am::wal::{sift_tbl_check_publication, sift_tbl_log_change};

use crate::abi::consts::TABLE_INSERT_FROZEN;
const MIN_XID_ATTNUM: c_int = -2;
const MIN_CID_ATTNUM: c_int = -3;
const MAX_XID_ATTNUM: c_int = -4;
const MAX_CID_ATTNUM: c_int = -5;
const TTS_FLAG_EMPTY: u16 = 1 << 1;

unsafe extern "C" {
    fn sift_tbl_slot_ops() -> *const c_void;
}

#[repr(C)]
struct SiftTblSlotTail {
    owned: *mut *mut c_void,
    nowned: c_int,
    capowned: c_int,
    rel: *mut c_void,
    g: *mut c_void,
    token: u32,
    pos: u32,
}

#[inline]
unsafe fn slot_tail<'a>(sl: *mut c_void) -> &'a mut SiftTblSlotTail {
    // SAFETY: `SiftTblSlotTail` starts at `offsetof(SiftTblSlot, owned)` for any PG major.
    unsafe {
        &mut *sl
            .cast::<u8>()
            .add(scan_off::slot_tail())
            .cast::<SiftTblSlotTail>()
    }
}

#[inline]
pub(crate) fn slot_is_lazy_rs(sl: *const c_void) -> bool {
    if sl.is_null() {
        return false;
    }
    let ops: *const c_void = unsafe { rd_at(sl, scan_off::SLOT_OPS) };
    ops == unsafe { sift_tbl_slot_ops() }
}

fn slot_own_rs(sl: *mut c_void, p: *mut c_void) -> Result<(), SiftError> {
    let ss = unsafe { slot_tail(sl) };
    if ss.nowned == ss.capowned {
        let new_cap = (ss.capowned * 2).max(8);
        let mcxt: *mut c_void = unsafe { rd_at(sl, scan_off::slot_mcxt()) };
        let new_arr = pg_alloc_in(
            mcxt.cast(),
            (new_cap as usize) * size_of::<*mut c_void>(),
            false,
        )?
        .cast::<*mut c_void>();
        if !ss.owned.is_null() && ss.nowned > 0 {
            unsafe { ptr::copy_nonoverlapping(ss.owned, new_arr, ss.nowned as usize) };
        }
        if !ss.owned.is_null() {
            unsafe { pfree(ss.owned.cast()) };
        }
        ss.owned = new_arr;
        ss.capowned = new_cap;
    }
    unsafe { *ss.owned.add(ss.nowned as usize) = p };
    ss.nowned += 1;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_rec_flag(
    rel: *mut c_void,
    st: *mut c_void,
    tid: *mut CItemPointerData,
    set: u16,
    clear: u16,
) {
    unsafe { tbl_pg_void(rel, || rec_flag_rs(rel, st, *tid, set, clear)) };
}

fn slot_lazy_drop(sl: *mut c_void) {
    let ss = unsafe { slot_tail(sl) };
    if !ss.g.is_null() {
        gscan_unref_rs(ss.g);
        ss.g = ptr::null_mut();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_release(sl: *mut c_void) {
    slot_lazy_drop(sl);
    let ss = unsafe { slot_tail(sl) };
    if !ss.owned.is_null() {
        unsafe { pfree(ss.owned.cast()) };
        ss.owned = ptr::null_mut();
        ss.nowned = 0;
        ss.capowned = 0;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_clear(sl: *mut c_void) {
    slot_lazy_drop(sl);
    let ss = unsafe { slot_tail(sl) };
    while ss.nowned > 0 {
        ss.nowned -= 1;
        unsafe { pfree(*ss.owned.add(ss.nowned as usize)) };
    }
    unsafe { tbl_pg_void(ptr::null_mut(), || f1_tup(45, &[sl], &[], 5, 0).map(|_| ())) };
}

fn slot_getsomeattrs_impl(sl: *mut c_void, natts_req: c_int) -> Result<(), SiftError> {
    let ss = unsafe { slot_tail(sl) };
    let mcxt: *mut c_void = unsafe { rd_at(sl, scan_off::slot_mcxt()) };
    let old_mcxt = unsafe { MemoryContextSwitchTo(mcxt) };
    let desc: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_DESC) };
    let desc_natts: c_int = unsafe { rd_at(desc, 0) };
    let nvalid = c_int::from(unsafe { rd_at::<i16>(sl, scan_off::SLOT_NVALID) });
    let natts = natts_req.min(desc_natts);
    let vals: *mut usize = unsafe { rd_at(sl, scan_off::SLOT_VALUES) };
    let isn: *mut bool = unsafe { rd_at(sl, scan_off::SLOT_ISNULL) };
    let tid_p = unsafe { ptr_at(sl, scan_off::slot_tid()).cast::<CItemPointerData>() };
    let tid = key_tid(unsafe { sift_key_from_tid(tid_p) });

    let res: Result<(), SiftError> = (|| {
        if !gscan_fill_rs(
            ss.g,
            ss.token,
            ss.pos,
            nvalid,
            natts,
            vals.cast(),
            isn.cast(),
        )? {
            let st = tbl_rel_impl(ss.rel)?;
            let Some((ng, ntok, npos)) = group_locate_rs(ss.rel, st, tid)? else {
                let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, ss.rel, ptr::null(), 0)) };
                return Err(raise_pg_err(
                    R3_ERR_SERIALIZATION_FAILURE,
                    &format!(
                        "sift_table: the row ({},{}) of \"{rname}\" is gone",
                        tid.block(),
                        tid.ip_posid
                    ),
                    None,
                    Some(
                        "A concurrent merge or defrag replaced the rows it reads: retry the statement.",
                    ),
                ));
            };
            gscan_ref_rs(ng);
            slot_lazy_drop(sl);
            ss.g = ng;
            ss.token = ntok;
            ss.pos = npos;
            if !gscan_fill_rs(ng, ntok, npos, nvalid, natts, vals.cast(), isn.cast())? {
                return Err(raise_pg_err(
                    R3_ERR_SERIALIZATION_FAILURE,
                    &format!(
                        "sift_table: the unit of row ({},{}) changed while it was read",
                        tid.block(),
                        tid.ip_posid
                    ),
                    None,
                    Some(
                        "A concurrent merge or defrag replaced the rows it reads: retry the statement.",
                    ),
                ));
            }
        }
        for k in nvalid..natts {
            if !unsafe { *isn.add(k as usize) } {
                let byval = f1_tup(13, &[desc], &[], i64::from(k + 1), 0)?.u[4] != 0;
                if !byval {
                    slot_own_rs(sl, unsafe { *vals.add(k as usize) } as *mut c_void)?;
                }
            }
        }
        unsafe { wr_at::<i16>(sl, scan_off::SLOT_NVALID, natts as i16) };
        Ok(())
    })();
    unsafe { MemoryContextSwitchTo(old_mcxt) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_getsomeattrs(sl: *mut c_void, natts: c_int) {
    unsafe { tbl_pg_void(ptr::null_mut(), || slot_getsomeattrs_impl(sl, natts)) };
}

fn slot_getsysattr_impl(
    sl: *mut c_void,
    attnum: c_int,
    isnull: *mut bool,
) -> Result<usize, SiftError> {
    if attnum > MIN_XID_ATTNUM || attnum < MAX_CID_ATTNUM {
        return Ok(f1_tup(45, &[sl, isnull.cast()], &[], 0, i64::from(attnum))?.u[0] as usize);
    }
    unsafe { *isnull = false };
    let tid_p = unsafe { ptr_at(sl, scan_off::slot_tid()).cast::<CItemPointerData>() };
    let ip = unsafe { *tid_p };
    if ip.ip_posid == 0 {
        return Ok(0);
    }
    let table_oid: u32 = unsafe { rd_at(sl, scan_off::slot_table_oid()) };
    let rel = f1_tup(46, &[], &[u64::from(table_oid)], 0, 0)?.u[0] as usize as *mut c_void;
    let res: Result<usize, SiftError> = (|| {
        let st = tbl_rel_impl(rel)?;
        refresh_rs(rel, st)?;
        let mut rv = zero_row_ver();
        if !fetch_lazy_rs(rel, st, ip, &mut rv)? {
            let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel, ptr::null(), 0)) };
            return Err(raise_pg_err(
                R3_ERR_SERIALIZATION_FAILURE,
                &format!(
                    "sift_table: the row ({},{}) of \"{rname}\" is gone",
                    ip.block(),
                    ip.ip_posid
                ),
                None,
                Some(
                    "A concurrent merge or defrag replaced the rows it reads: retry the statement.",
                ),
            ));
        }
        free_row_rs(&mut rv);
        let tomb_ptr = unsafe { ptr_at(st, rel_off::TOMB) };
        unsafe { sift_tomb_sync(rel, tomb_ptr.cast()) };
        let mut nt: c_int = 0;
        let tb = unsafe { sift_tomb_find(tomb_ptr.cast(), tid_key(ip), &mut nt) };
        let (txid, tcid) = if !tb.is_null() && nt > 0 {
            let last = unsafe { &*tb.add((nt - 1) as usize) };
            (last.xid, last.cid)
        } else {
            (0, 0)
        };
        let v = match attnum {
            MIN_XID_ATTNUM => {
                if rv.xmin != 0 {
                    rv.xmin
                } else {
                    FROZEN_XID
                }
            }
            MIN_CID_ATTNUM => rv.cmin,
            MAX_XID_ATTNUM => txid,
            _ => tcid,
        };
        Ok(v as usize)
    })();
    let _ = f1_tup(46, &[rel], &[], 1, 0);
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_getsysattr(
    sl: *mut c_void,
    attnum: c_int,
    isnull: *mut bool,
) -> usize {
    unsafe { tbl_pg_val(ptr::null_mut(), || slot_getsysattr_impl(sl, attnum, isnull)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_is_curr(sl: *mut c_void) -> bool {
    let mut isnull = false;
    let xmin = unsafe { sift_rs_f1_slot_getsysattr(sl, MIN_XID_ATTNUM, &mut isnull) } as u32;
    tbl_q(
        Q_F1_XID_OP,
        ptr::null(),
        ptr::null(),
        (i64::from(xmin) << 4) | 6,
    ) != 0
}

fn slot_realize_impl(sl: *mut c_void) -> Result<(), SiftError> {
    let ss = unsafe { slot_tail(sl) };
    if ss.g.is_null() {
        return Ok(());
    }
    let desc: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_DESC) };
    let natts: c_int = unsafe { rd_at(desc, 0) };
    slot_getsomeattrs_impl(sl, natts)?;
    slot_lazy_drop(sl);
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_mat(sl: *mut c_void) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            slot_realize_impl(sl)?;
            let _ = f1_tup(45, &[sl], &[], 1, 0)?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_cpy(dst: *mut c_void, src: *mut c_void) {
    unsafe {
        sift_rs_f1_slot_clear(dst);
        tbl_pg_void(ptr::null_mut(), || {
            let _ = f1_tup(45, &[dst, src], &[], 2, 0)?;
            let tid: CItemPointerData = rd_at(src, scan_off::slot_tid());
            let oid: u32 = rd_at(src, scan_off::slot_table_oid());
            wr_at(dst, scan_off::slot_tid(), tid);
            wr_at(dst, scan_off::slot_table_oid(), oid);
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_htup(sl: *mut c_void) -> *mut c_void {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            slot_realize_impl(sl)?;
            let t = f1_tup(45, &[sl], &[], 3, 0)?.u[0] as usize as *mut c_void;
            let tid: CItemPointerData = rd_at(sl, scan_off::slot_tid());
            let oid: u32 = rd_at(sl, scan_off::slot_table_oid());
            wr_at(t, scan_off::HTUP_SELF, tid);
            wr_at(t, scan_off::HTUP_TABLE_OID, oid);
            Ok(t)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_slot_mtup(sl: *mut c_void, extra: u32) -> *mut c_void {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            slot_realize_impl(sl)?;
            Ok(f1_tup(45, &[sl], &[u64::from(extra)], 4, 0)?.u[0] as usize as *mut c_void)
        })
    }
}

pub(crate) fn slot_store_group_rs(
    sl: *mut c_void,
    rel: *mut c_void,
    tid: CItemPointerData,
    g: *mut c_void,
    token: u32,
    pos: u32,
) -> Result<(), SiftError> {
    let _ = f1_tup(0, &[sl], &[], 0, 0)?;
    let ss = unsafe { slot_tail(sl) };
    ss.g = g;
    ss.rel = rel;
    ss.token = token;
    ss.pos = pos;
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    unsafe {
        let mut ip = CItemPointerData::default();
        sift_key_to_tid(tid_key(tid), &mut ip);
        wr_at(sl, scan_off::slot_tid(), ip);
        wr_at(sl, scan_off::slot_table_oid(), relid);
        let fl: u16 = rd_at(sl, scan_off::SLOT_FLAGS);
        wr_at(sl, scan_off::SLOT_FLAGS, fl & !TTS_FLAG_EMPTY);
        wr_at::<i16>(sl, scan_off::SLOT_NVALID, 0);
    }
    gscan_ref_rs(g);
    Ok(())
}

pub(crate) fn slot_store_tuple_rs(sl: *mut c_void, tup: *mut c_void) -> Result<(), SiftError> {
    let _ = f1_tup(0, &[sl], &[], 0, 0)?;
    let mcxt: *mut c_void = unsafe { rd_at(sl, scan_off::slot_mcxt()) };
    let old = unsafe { MemoryContextSwitchTo(mcxt) };
    let copy_res = f1_tup(6, &[tup], &[], 0, 0);
    unsafe { MemoryContextSwitchTo(old) };
    let copy = copy_res?.u[0] as usize as *mut c_void;
    let desc: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_DESC) };
    let vals: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_VALUES) };
    let isn: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_ISNULL) };
    let _ = f1_tup(9, &[copy, desc, vals, isn], &[], 0, 0)?;
    slot_own_rs(sl, copy)?;
    let _ = f1_tup(1, &[sl], &[], 0, 0)?;
    unsafe {
        let t_self: CItemPointerData = rd_at(tup, scan_off::HTUP_SELF);
        let t_oid: u32 = rd_at(tup, scan_off::HTUP_TABLE_OID);
        wr_at(sl, scan_off::slot_tid(), t_self);
        wr_at(sl, scan_off::slot_table_oid(), t_oid);
    }
    Ok(())
}

/* ---- Format 1 TableAmRoutine DML & Relation entrypoints ---- */

fn insert_one_rs(
    rel: *mut c_void,
    sl: *mut c_void,
    cid: u32,
    opt: c_int,
    tok: u32,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    ensure_init_rs(rel)?;
    layout_ready_rs(rel, st)?;
    let logical = unsafe { sift_tbl_check_publication(rel) };
    let _ = f1_xact(8, &[rel, ptr::null_mut()], &[u64::from(u32::MAX)], 0)?;
    let (mt, free_mt) = detoast_slot_tuple_rs(rel, sl)?;
    let xmin = if (opt & TABLE_INSERT_FROZEN) != 0 {
        FROZEN_XID
    } else {
        f1_xact(9, &[], &[], 0)?.u[0] as u32
    };
    let mut tid = CItemPointerData::default();
    let app_res = append_rs(rel, st, mt, xmin, cid, tok, &mut tid, ptr::null_mut());
    if app_res.is_err() {
        if free_mt {
            unsafe { heap_free_minimal_tuple(mt) };
        }
        return app_res;
    }
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    unsafe {
        wr_at(sl, scan_off::slot_tid(), tid);
        wr_at(sl, scan_off::slot_table_oid(), relid);
    }
    if logical && tok == 0 {
        unsafe { sift_tbl_log_change(rel, SIFT_TBL_OP_INSERT, mt, ptr::null_mut()) };
    }
    if free_mt {
        unsafe { heap_free_minimal_tuple(mt) };
    }
    let _ = f1_xact(16, &[rel], &[1], 0)?;
    Ok(())
}

fn insert_bulk_rs(
    rel: *mut c_void,
    sl: *mut c_void,
    cid: u32,
    opt: c_int,
    bi: *mut c_void,
) -> Result<bool, SiftError> {
    if bi.is_null() {
        return Ok(false);
    }
    let st = tbl_rel_impl(rel)?;
    let opts: *const crate::r3_tbl2_ffi::tbl_opts_leaf::SiftTblOptsRs =
        unsafe { rd_at(st, rel_off::OPTS) };
    if !f1_opt_bool_rs(opts, SIFT_TBL_OPT_BULK_GROUPS) {
        return Ok(false);
    }
    ensure_init_rs(rel)?;
    layout_ready_rs(rel, st)?;
    if !load_wanted_rs(rel, st, (opt & TABLE_INSERT_FROZEN) != 0)? {
        return Ok(false);
    }
    let _ = f1_xact(8, &[rel, ptr::null_mut()], &[u64::from(u32::MAX)], 0)?;
    let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let vals = slot_values_rs(desc, sl)?;
    let isn: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_ISNULL) };
    let mut tid = CItemPointerData::default();
    let res = load_row_rs(rel, st, vals, isn, cid, &mut tid);
    slot_values_free_rs(desc, sl, vals);
    res?;
    let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
    unsafe {
        wr_at(sl, scan_off::slot_tid(), tid);
        wr_at(sl, scan_off::slot_table_oid(), relid);
    }
    let _ = f1_xact(16, &[rel], &[1], 0)?;
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_ins(
    rel: *mut c_void,
    sl: *mut c_void,
    cid: u32,
    opt: c_int,
    bi: *mut c_void,
) {
    unsafe {
        tbl_pg_void(rel, || {
            if !insert_bulk_rs(rel, sl, cid, opt, bi)? {
                insert_one_rs(rel, sl, cid, opt, 0)?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_ins_spec(
    rel: *mut c_void,
    sl: *mut c_void,
    cid: u32,
    opt: c_int,
    _bi: *mut c_void,
    tok: u32,
) {
    unsafe { tbl_pg_void(rel, || insert_one_rs(rel, sl, cid, opt, tok)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_multi_ins(
    rel: *mut c_void,
    slots: *mut *mut c_void,
    n: c_int,
    cid: u32,
    opt: c_int,
    bi: *mut c_void,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let _ = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 100 | (1 << 8));
            let res: Result<(), SiftError> = (|| {
                for i in 0..n.max(0) as usize {
                    let sl = *slots.add(i);
                    if !insert_bulk_rs(rel, sl, cid, opt, bi)? {
                        insert_one_rs(rel, sl, cid, opt, 0)?;
                    }
                }
                Ok(())
            })();
            let _ = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 100);
            res
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_finish_bulk(rel: *mut c_void, _opt: c_int) {
    unsafe { tbl_pg_void(rel, || load_finish_rs(rel)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_new_loc(
    rel: *mut c_void,
    nl: *const c_void,
    pers: c_char,
    fx: *mut u32,
    mm: *mut u32,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let bsz = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 0) as usize;
            if bsz != BLCKSZ {
                return Err(raise_pg_err(
                    R3_ERR_FEATURE_NOT_SUPPORTED,
                    "sift_table needs BLCKSZ 8192",
                    Some(&format!("This server has BLCKSZ {bsz}.")),
                    Some("Use a PostgreSQL build with the default 8 kB block size."),
                ));
            }
            layout_check_rs(rel)?;
            let a = f1_buf(18, &[rel, nl.cast_mut()], &[pers as u8 as u64], 0)?;
            *fx = a.u[0] as u32;
            *mm = a.u[1] as u32;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_trunc(rel: *mut c_void) {
    unsafe {
        tbl_pg_void(rel, || f1_buf(19, &[rel], &[], 0).map(|_| ()));
        sift_tbl_rel_invalidate(rel);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_copy_data(rel: *mut c_void, nl: *const c_void) {
    unsafe {
        tbl_pg_void(rel, || {
            f1_buf(20, &[rel, nl.cast_mut()], &[], 0).map(|_| ())
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_est_size(
    rel: *mut c_void,
    aw: *mut i32,
    p: *mut u32,
    t: *mut f64,
    av: *mut f64,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let _ = f1_buf(21, &[rel, aw.cast(), p.cast(), t.cast(), av.cast()], &[], 0)?;
            *av = 0.0;
            Ok(())
        });
    }
}

/* ---- SIFT_TESTING SQL helpers ---- */

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_tbl_sql_dispatch(
    which: c_int,
    fcinfo: *mut c_void,
    oid: u32,
    iarg0: c_int,
    iarg1: c_int,
    out_i64: *mut i64,
    out_ptr: *mut *mut c_void,
) {
    use crate::f1_dml::c_prims::{col_off, dir_off, mcxt_delete, mcxt_reset};
    use crate::f1_dml::core_orch::sift_tbl_ovf_piece;
    use crate::f1_dml::leaf::{SIFT_PT_WBUFDATA, SIFT_SEG_IMMUTABLE};
    use crate::f1_dml::maint_orch::sift_tbl_promote;
    use crate::f1_dml::seg_layout::seg_is_unfrozen;
    use crate::flip2_f1::pagg_read::sift_cpagg_decode;
    use crate::r3_f1_ct_ffi::CSiftSegEntry;
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            match which {
                0 => {
                    let id = syscat(18, &[], &[u64::from(oid)], 0, 0)?;
                    let rel = syscat_ptr(36, &[], &[id], 1)?;
                    let r = (|| -> Result<*const c_char, SiftError> {
                        let _ = tbl_call(OP_CHECK_REQ, &[rel], &[], &[2])?;
                        bulk_refusal_rs(rel)
                    })();
                    let _ = syscat(41, &[rel], &[], 1, 0);
                    if !out_ptr.is_null() {
                        *out_ptr = r?.cast_mut().cast();
                    }
                }
                1 => {
                    let id = syscat(18, &[], &[u64::from(oid)], 0, 0)?;
                    let rel = syscat_ptr(36, &[], &[id], 1)?;
                    let r = (|| -> Result<(), SiftError> {
                        let _ = tbl_call(OP_CHECK_REQ, &[rel], &[], &[2])?;
                        let _ = f1_stor_a(12, &[rel], &[], 1)?;
                        Ok(())
                    })();
                    let _ = syscat(41, &[rel], &[], 0, 0);
                    r?;
                }
                2 => {
                    let id = syscat(18, &[], &[u64::from(oid)], 0, 0)?;
                    let rel = syscat_ptr(36, &[], &[id], 1)?;
                    let r = (|| -> Result<(), SiftError> {
                        let st = tbl_rel_impl(rel)?;
                        close_wbuf_rs(rel, st, 1)?;
                        let oldest = f1_xact(10, &[rel], &[], 0)?.u[0] as u32;
                        let _ = sift_tbl_promote(rel, st, oldest, true);
                        Ok(())
                    })();
                    let _ = syscat(41, &[rel], &[], 1, 0);
                    r?;
                }
                3..=6 => {
                    let id = syscat(18, &[], &[u64::from(oid)], 0, 0)?;
                    let rel = syscat_ptr(36, &[], &[id], 1)?;
                    let r = (|| -> Result<i64, SiftError> {
                        let st = tbl_rel_impl(rel)?;
                        refresh_rs(rel, st)?;
                        let dir: *mut c_void = rd_at(st, rel_off::DIR);
                        let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
                        let segs = ptr_at(dir, dir_off::SEGS).cast::<CSiftSegEntry>();
                        unsafe fn walk_imm_segs<F>(
                            rel: *mut c_void,
                            segs: *const CSiftSegEntry,
                            nsegs: usize,
                            mut f: F,
                        ) -> Result<(), SiftError>
                        where
                            F: FnMut(*mut c_void) -> Result<(), SiftError>,
                        {
                            unsafe {
                                for i in 0..nsegs {
                                    let e = &*segs.add(i);
                                    if e.kind != SIFT_SEG_IMMUTABLE {
                                        continue;
                                    }
                                    let seg = f1_stor_b(
                                        10,
                                        &[
                                            rel,
                                            (e as *const CSiftSegEntry).cast_mut().cast(),
                                            ptr::null_mut(),
                                        ],
                                        &[],
                                        0,
                                    )?
                                    .u[0] as usize
                                        as *mut c_void;
                                    let step = f(seg);
                                    let _ = f1_stor_b(11, &[seg], &[], 0);
                                    step?;
                                }
                            }
                            Ok(())
                        }
                        if which == 3 || which == 4 {
                            let cx = f1_xact(22, &[ptr::null_mut()], &[], 1)?.u[0] as usize
                                as *mut c_void;
                            let mut vals = [0i64; 8];
                            let nout = if which == 3 { 8 } else { 4 };
                            let wr = walk_imm_segs(rel, segs, nsegs, |seg| {
                                let nsb: u32 = rd_at(seg, col_off::SEG_NSB);
                                let sc: *mut c_void = rd_at(seg, col_off::SEG_SCHEMA);
                                for u in 0..nsb {
                                    if which == 3 {
                                        if vals[0] >= i64::from(iarg0) {
                                            break;
                                        }
                                        let cb = f1_stor_b(53, &[seg], &[u64::from(u)], 0)?;
                                        if !cb.p[0].is_null() {
                                            let _ = f1_stor_b(
                                                55,
                                                &[sc, cb.p[0], cx, vals.as_mut_ptr().cast()],
                                                &[cb.u[0]],
                                                0,
                                            )?;
                                        }
                                        continue;
                                    }
                                    let _ = mcxt_reset(cx);
                                    let cb = f1_stor_b(53, &[seg], &[u64::from(u)], 0)?;
                                    let mut h = vec![0u8; 5896];
                                    if cb.p[0].is_null()
                                        || !sift_cpagg_decode(
                                            sc.cast(),
                                            cb.p[0].cast(),
                                            cb.u[0] as u32,
                                            cx.cast(),
                                            h.as_mut_ptr().cast(),
                                        )
                                    {
                                        continue;
                                    }
                                    let ndims: c_int = rd_at(h.as_ptr().cast(), 0);
                                    let mut any = false;
                                    for d in 0..ndims.max(0) as usize {
                                        let leaf: c_int = rd_at(h.as_ptr().cast(), 8 + d * 368);
                                        if leaf >= 128 {
                                            vals[(leaf / 128 - 1).min(2) as usize] += 1;
                                            any = true;
                                        }
                                    }
                                    if !any {
                                        vals[3] += 1;
                                    }
                                }
                                Ok(())
                            });
                            let _ = mcxt_delete(cx);
                            wr?;
                            Ok(
                                f1_tup(32, &[fcinfo, vals.as_mut_ptr().cast()], &[], nout, 0)?.u[0]
                                    as i64,
                            )
                        } else if which == 5 {
                            let mut bytes = 0i64;
                            walk_imm_segs(rel, segs, nsegs, |seg| {
                                bytes += f1_stor_b(54, &[seg], &[], 0)?.u[0] as i64;
                                Ok(())
                            })?;
                            Ok(bytes)
                        } else {
                            let mut n = 0i64;
                            for i in 0..nsegs {
                                let e = &*segs.add(i);
                                if seg_is_unfrozen(
                                    u32::from(e.kind),
                                    u32::from(e.flags),
                                    u32::from(e.format),
                                    e.reserved,
                                ) {
                                    n += 1;
                                }
                            }
                            Ok(n)
                        }
                    })();
                    let _ = syscat(41, &[rel], &[], 1, 0);
                    if !out_i64.is_null() {
                        *out_i64 = r?;
                    }
                }
                7 => {
                    let mut page = vec![0u8; BLCKSZ];
                    let _ = f1_buf(
                        8,
                        &[page.as_mut_ptr().cast()],
                        &[u64::from(SIFT_PT_WBUFDATA), 7],
                        0,
                    )?;
                    wr_at::<u16>(page.as_mut_ptr().cast(), 24 + 6, iarg1 as u16);
                    let _ = f1_buf(7, &[page.as_mut_ptr().cast()], &[(600 + iarg0) as u64], 0)?;
                    let r = sift_tbl_ovf_piece(page.as_ptr().cast(), 7);
                    if !out_i64.is_null() {
                        *out_i64 = i64::from(r);
                    }
                }
                _ => {}
            }
            Ok(())
        });
    }
}
