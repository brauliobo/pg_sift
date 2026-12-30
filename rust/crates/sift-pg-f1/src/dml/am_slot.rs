use crate::abi::consts::TABLE_INSERT_FROZEN;
use crate::dml::c_prims::{
    ptr_at, rd_at, rel_off, scan_off, sift_key_from_tid, sift_key_to_tid, wr_at,
};
use crate::dml::core::append_rs;
#[cfg(feature = "testing")]
use crate::dml::core::close_wbuf_rs;
use crate::dml::core::{ensure_init_rs, fetch_lazy_rs, free_row_rs, refresh_rs};
use crate::dml::core_orch::{
    SIFT_TBL_ACT_INSERT, sift_tbl_rel_invalidate, tbl_rel_impl, zero_row_ver,
};
use crate::dml::gscan_exec::{
    GscanState, group_locate_rs, gscan_fill_rs, gscan_ref_rs, gscan_unref_rs,
};
use crate::dml::leaf::{
    BLCKSZ, Q_F1_GUC_VAL, Q_F1_XID_OP, SIFT_TBL_OPT_BULK_GROUPS, key_tid, tid_key,
};
use crate::dml::load_exec::{load_finish_rs, load_row_rs, load_wanted_rs};
#[cfg(feature = "testing")]
use crate::dml::seg_layout::bulk_refusal_rs;
use crate::dml::seg_layout::{layout_check_rs, layout_ready_rs};
use crate::pg::externs::heap_free_minimal_tuple;
use crate::table::am::leaf::{detoast_slot_tuple_rs, slot_values_free_rs, slot_values_rs};
use crate::table::am::opts::f1_opt_bool_rs;
use crate::table::am::wal::{sift_tbl_check_publication, sift_tbl_log_change};
use crate::table::common::{
    TABLE_ERR_FEATURE_NOT_SUPPORTED, TABLE_ERR_SERIALIZATION_FAILURE, cstr_str, pg_alloc_in,
    raise_pg_err, tbl_pg_ptr, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_NAME, Q_REL_OID, pfree, tbl_q, tbl_q_cstr};
use crate::tomb::entry::{sift_tomb_find, sift_tomb_sync};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::FROZEN_XID;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
    rel: *mut sift_abi::HostRel,
    g: *mut GscanState,
    token: u32,
    pos: u32,
}
#[inline]
unsafe fn slot_tail<'a>(sl: *mut sift_abi::HostSlot) -> &'a mut SiftTblSlotTail {
    unsafe { &mut *sl.byte_add(scan_off::slot_tail()).cast::<SiftTblSlotTail>() }
}
#[inline]
pub(crate) fn slot_is_lazy_rs(sl: *const sift_abi::HostSlot) -> bool {
    unsafe {
        if sl.is_null() {
            return false;
        }
        let ops: *const c_void = rd_at(sl, scan_off::SLOT_OPS);
        ops == sift_tbl_slot_ops()
    }
}
fn slot_own_rs(sl: *mut sift_abi::HostSlot, p: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let ss = slot_tail(sl);
        if ss.nowned == ss.capowned {
            let new_cap = (ss.capowned * 2).max(8);
            let mcxt: *mut sift_abi::HostMemCtx = rd_at(sl, scan_off::slot_mcxt());
            let new_arr = pg_alloc_in(mcxt, (new_cap as usize) * size_of::<*mut c_void>(), false)?
                .cast::<*mut c_void>();
            if !ss.owned.is_null() && ss.nowned > 0 {
                sift_pg_base::guard::copy_opt(ss.owned, new_arr, ss.nowned.max(0) as usize);
            }
            if !ss.owned.is_null() {
                pfree(ss.owned.cast());
            }
            ss.owned = new_arr;
            ss.capowned = new_cap;
        }
        *ss.owned.add(ss.nowned as usize) = p;
        ss.nowned += 1;
        Ok(())
    }
}
fn slot_lazy_drop(sl: *mut sift_abi::HostSlot) {
    let ss = unsafe { slot_tail(sl) };
    if !ss.g.is_null() {
        gscan_unref_rs(ss.g);
        ss.g = ptr::null_mut();
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_release(sl: *mut sift_abi::HostSlot) {
    unsafe {
        slot_lazy_drop(sl);
        let ss = slot_tail(sl);
        if !ss.owned.is_null() {
            pfree(ss.owned.cast());
            ss.owned = ptr::null_mut();
            ss.nowned = 0;
            ss.capowned = 0;
        }
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_clear(sl: *mut sift_abi::HostSlot) {
    unsafe {
        slot_lazy_drop(sl);
        let ss = slot_tail(sl);
        while ss.nowned > 0 {
            ss.nowned -= 1;
            pfree((*ss.owned.add(ss.nowned as usize)).cast());
        }
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::virtual_clear(sl.cast()).map(|_| ())
        });
    }
}
fn slot_getsomeattrs_impl(sl: *mut sift_abi::HostSlot, natts_req: c_int) -> Result<(), SiftError> {
    unsafe {
        let ss = slot_tail(sl);
        let mcxt: *mut sift_abi::HostMemCtx = rd_at(sl, scan_off::slot_mcxt());
        let _old_mcxt_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let desc: *mut c_void = rd_at(sl, scan_off::SLOT_DESC);
        let desc_natts: c_int = rd_at(desc, 0);
        let nvalid = c_int::from(rd_at::<i16>(sl, scan_off::SLOT_NVALID));
        let natts = natts_req.min(desc_natts);
        let vals: *mut usize = rd_at(sl, scan_off::SLOT_VALUES);
        let isn: *mut bool = rd_at(sl, scan_off::SLOT_ISNULL);
        let tid_p = ptr_at(sl.cast(), scan_off::slot_tid()).cast::<CItemPointerData>();
        let tid = key_tid(sift_key_from_tid(tid_p));
        let res: Result<(), SiftError> = (|| {
            if !gscan_fill_rs(ss.g, ss.token, ss.pos, nvalid, natts, vals.cast(), isn)? {
                let st = tbl_rel_impl(ss.rel)?;
                let Some((ng, ntok, npos)) = group_locate_rs(ss.rel, st.cast(), tid)? else {
                    let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, ss.rel.cast(), ptr::null(), 0));
                    return Err(raise_pg_err(
                        TABLE_ERR_SERIALIZATION_FAILURE,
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
                gscan_ref_rs(&mut *ng);
                slot_lazy_drop(sl);
                ss.g = ng;
                ss.token = ntok;
                ss.pos = npos;
                if !gscan_fill_rs(ng, ntok, npos, nvalid, natts, vals.cast(), isn)? {
                    return Err(raise_pg_err(
                        TABLE_ERR_SERIALIZATION_FAILURE,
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
                if !(*isn.add(k as usize)) {
                    let byval =
                        crate::table::f2::leaf_fast::tuple_attr(i64::from(k + 1), desc.cast())?
                            .byval
                            != 0;
                    if !byval {
                        slot_own_rs(
                            sl,
                            core::ptr::with_exposed_provenance_mut(*vals.add(k as usize)),
                        )?;
                    }
                }
            }
            wr_at::<i16>(sl, scan_off::SLOT_NVALID, natts as i16);
            Ok(())
        })();
        drop(_old_mcxt_mcxt);
        res
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_getsomeattrs(sl: *mut sift_abi::HostSlot, natts: c_int) {
    unsafe { tbl_pg_void(ptr::null_mut(), || slot_getsomeattrs_impl(sl, natts)) };
}
fn slot_getsysattr_impl(
    sl: *mut sift_abi::HostSlot,
    attnum: c_int,
    isnull: *mut bool,
) -> Result<usize, SiftError> {
    if attnum > MIN_XID_ATTNUM || attnum < MAX_CID_ATTNUM {
        return Ok(crate::table::f2::pg::virtual_sysattr(
            sl.cast(),
            isnull.cast(),
            attnum,
        )?);
    }
    unsafe { *isnull = false };
    let tid_p = unsafe { ptr_at(sl.cast(), scan_off::slot_tid()).cast::<CItemPointerData>() };
    let ip = unsafe { *tid_p };
    if ip.ip_posid == 0 {
        return Ok(0);
    }
    let table_oid: u32 = unsafe { rd_at(sl, scan_off::slot_table_oid()) };
    let rel = crate::table::f2::pg::relation_get(table_oid)?;
    let res: Result<usize, SiftError> = (|| {
        let st = tbl_rel_impl(rel.cast())?;
        refresh_rs(rel.cast(), st.cast())?;
        let mut rv = zero_row_ver();
        if !fetch_lazy_rs(rel.cast(), st.cast(), ip, &mut rv)? {
            let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
            return Err(raise_pg_err(
                TABLE_ERR_SERIALIZATION_FAILURE,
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
        let tomb_ptr = unsafe { ptr_at(st.cast(), rel_off::TOMB) };
        unsafe { sift_tomb_sync(rel.cast(), tomb_ptr.cast()) };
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
    let _ = crate::table::f2::pg::relation_release(rel.cast());
    res
}
pub unsafe extern "C" fn sift_rs_f1_slot_getsysattr(
    sl: *mut sift_abi::HostSlot,
    attnum: c_int,
    isnull: *mut bool,
) -> usize {
    unsafe { tbl_pg_val(ptr::null_mut(), || slot_getsysattr_impl(sl, attnum, isnull)) }
}
pub unsafe extern "C" fn sift_rs_f1_slot_is_curr(sl: *mut sift_abi::HostSlot) -> bool {
    let mut isnull = false;
    let xmin = unsafe { sift_rs_f1_slot_getsysattr(sl, MIN_XID_ATTNUM, &mut isnull) } as u32;
    tbl_q(
        Q_F1_XID_OP,
        ptr::null(),
        ptr::null(),
        (i64::from(xmin) << 4) | 6,
    ) != 0
}
fn slot_realize_impl(sl: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe {
        let ss = slot_tail(sl);
        if ss.g.is_null() {
            return Ok(());
        }
        let desc: *mut c_void = rd_at(sl, scan_off::SLOT_DESC);
        let natts: c_int = rd_at(desc, 0);
        slot_getsomeattrs_impl(sl, natts)?;
        slot_lazy_drop(sl);
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_mat(sl: *mut sift_abi::HostSlot) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            slot_realize_impl(sl)?;
            crate::table::f2::pg::virtual_materialize(sl.cast())?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_cpy(
    dst: *mut sift_abi::HostSlot,
    src: *mut sift_abi::HostSlot,
) {
    unsafe {
        sift_rs_f1_slot_clear(dst.cast());
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::virtual_copy(dst, src)?;
            let tid: CItemPointerData = rd_at(src, scan_off::slot_tid());
            let oid: u32 = rd_at(src, scan_off::slot_table_oid());
            wr_at(dst, scan_off::slot_tid(), tid);
            wr_at(dst, scan_off::slot_table_oid(), oid);
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_htup(
    sl: *mut sift_abi::HostSlot,
) -> *mut sift_abi::handles::HeapTupleData {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            slot_realize_impl(sl)?;
            let t = crate::table::f2::pg::virtual_heap(sl.cast())?;
            let tid: CItemPointerData = rd_at(sl, scan_off::slot_tid());
            let oid: u32 = rd_at(sl, scan_off::slot_table_oid());
            wr_at(t, scan_off::HTUP_SELF, tid);
            wr_at(t, scan_off::HTUP_TABLE_OID, oid);
            Ok(t)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_mtup(
    sl: *mut sift_abi::HostSlot,
    extra: u32,
) -> *mut sift_abi::handles::MinimalTupleData {
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            slot_realize_impl(sl)?;
            Ok(crate::table::f2::pg::virtual_minimal(sl.cast(), extra)?)
        })
        .cast()
    }
}
pub(crate) fn slot_store_group_rs(
    sl: *mut sift_abi::HostSlot,
    rel: *mut sift_abi::HostRel,
    tid: CItemPointerData,
    g: *mut GscanState,
    token: u32,
    pos: u32,
) -> Result<(), SiftError> {
    unsafe {
        crate::table::f2::pg::clear_slot(sl.cast())?;
        let ss = slot_tail(sl);
        ss.g = g;
        ss.rel = rel;
        ss.token = token;
        ss.pos = pos;
        let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
        {
            let mut ip = CItemPointerData::default();
            sift_key_to_tid(tid_key(tid), &mut ip);
            wr_at(sl, scan_off::slot_tid(), ip);
            wr_at(sl, scan_off::slot_table_oid(), relid);
            let fl: u16 = rd_at(sl, scan_off::SLOT_FLAGS);
            wr_at(sl, scan_off::SLOT_FLAGS, fl & !TTS_FLAG_EMPTY);
            wr_at::<i16>(sl, scan_off::SLOT_NVALID, 0);
        }
        gscan_ref_rs(&mut *g);
        Ok(())
    }
}
pub(crate) fn slot_store_tuple_rs(
    sl: *mut sift_abi::HostSlot,
    tup: *mut c_void,
) -> Result<(), SiftError> {
    crate::table::f2::pg::clear_slot(sl.cast())?;
    let mcxt: *mut sift_abi::HostMemCtx = unsafe { rd_at(sl, scan_off::slot_mcxt()) };
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(mcxt) };
    let copy_res = crate::table::f2::pg::copy_tuple(tup.cast());
    drop(_old_mcxt);
    let copy = copy_res?;
    let desc: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_DESC) };
    let vals: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_VALUES) };
    let isn: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_ISNULL) };
    crate::table::f2::tuple::deform_heap(copy.cast(), desc.cast(), vals, isn)?;
    slot_own_rs(sl, copy.cast())?;
    crate::table::f2::pg::store_virtual(sl.cast())?;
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
    rel: *mut sift_abi::HostRel,
    sl: *mut c_void,
    cid: u32,
    opt: c_int,
    tok: u32,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    ensure_init_rs(rel)?;
    layout_ready_rs(rel, st.cast())?;
    let logical = unsafe { sift_tbl_check_publication(rel) };
    crate::table::f2::pg::check_conflict(rel, ptr::null_mut(), u32::MAX)?;
    let (mt, free_mt) = detoast_slot_tuple_rs(rel, sl.cast())?;
    let xmin = if (opt & TABLE_INSERT_FROZEN) != 0 {
        FROZEN_XID
    } else {
        crate::table::f2::pg::current_xid()?
    };
    let mut tid = CItemPointerData::default();
    let app_res = append_rs(
        rel,
        st.cast(),
        mt,
        xmin,
        cid,
        tok,
        &mut tid,
        ptr::null_mut(),
    );
    if app_res.is_err() {
        if free_mt {
            unsafe { heap_free_minimal_tuple(mt.cast()) };
        }
        return app_res;
    }
    let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
    unsafe {
        wr_at(sl, scan_off::slot_tid(), tid);
        wr_at(sl, scan_off::slot_table_oid(), relid);
    }
    if logical && tok == 0 {
        unsafe { sift_tbl_log_change(rel, SIFT_TBL_ACT_INSERT as i32, mt.cast(), ptr::null_mut()) };
    }
    if free_mt {
        unsafe { heap_free_minimal_tuple(mt.cast()) };
    }
    crate::table::f2::pg::count_insert(rel, 1)?;
    Ok(())
}
fn insert_bulk_rs(
    rel: *mut sift_abi::HostRel,
    sl: *mut c_void,
    cid: u32,
    opt: c_int,
    bi: *mut c_void,
) -> Result<bool, SiftError> {
    if bi.is_null() {
        return Ok(false);
    }
    let st = tbl_rel_impl(rel)?;
    let opts: *const crate::table::am::opts::SiftTblOptsRs = unsafe { rd_at(st, rel_off::OPTS) };
    if !f1_opt_bool_rs(opts, SIFT_TBL_OPT_BULK_GROUPS) {
        return Ok(false);
    }
    ensure_init_rs(rel)?;
    layout_ready_rs(rel, st.cast())?;
    if !load_wanted_rs(rel, st.cast(), (opt & TABLE_INSERT_FROZEN) != 0)? {
        return Ok(false);
    }
    crate::table::f2::pg::check_conflict(rel, ptr::null_mut(), u32::MAX)?;
    let desc = crate::table::f2::leaf_fast::relation_desc(rel.cast());
    let vals = slot_values_rs(desc.cast(), sl.cast())?;
    let isn: *mut c_void = unsafe { rd_at(sl, scan_off::SLOT_ISNULL) };
    let mut tid = CItemPointerData::default();
    let res = load_row_rs(rel, st.cast(), vals, isn, cid, &mut tid);
    slot_values_free_rs(desc, sl.cast(), vals);
    res?;
    let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
    unsafe {
        wr_at(sl, scan_off::slot_tid(), tid);
        wr_at(sl, scan_off::slot_table_oid(), relid);
    }
    crate::table::f2::pg::count_insert(rel, 1)?;
    Ok(true)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_ins(
    rel: *mut sift_abi::HostRel,
    sl: *mut sift_abi::HostSlot,
    cid: u32,
    opt: c_int,
    bi: *mut sift_abi::handles::BulkInsertStateData,
) {
    unsafe {
        tbl_pg_void(rel, || {
            if !insert_bulk_rs(rel, sl.cast(), cid, opt, bi.cast())? {
                insert_one_rs(rel, sl.cast(), cid, opt, 0)?;
            }
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_ins_spec(
    rel: *mut sift_abi::HostRel,
    sl: *mut sift_abi::HostSlot,
    cid: u32,
    opt: c_int,
    _bi: *mut sift_abi::handles::BulkInsertStateData,
    tok: u32,
) {
    unsafe { tbl_pg_void(rel, || insert_one_rs(rel, sl.cast(), cid, opt, tok)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_multi_ins(
    rel: *mut sift_abi::HostRel,
    slots: *mut *mut sift_abi::HostSlot,
    n: c_int,
    cid: u32,
    opt: c_int,
    bi: *mut sift_abi::handles::BulkInsertStateData,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let _ = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 100 | (1 << 8));
            let res: Result<(), SiftError> = (|| {
                for &sl in opt_slice(slots, n.max(0) as usize) {
                    if !insert_bulk_rs(rel, sl.cast(), cid, opt, bi.cast())? {
                        insert_one_rs(rel, sl.cast(), cid, opt, 0)?;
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
pub unsafe extern "C" fn sift_rs_f1_tbl_finish_bulk(rel: *mut sift_abi::HostRel, _opt: c_int) {
    unsafe { tbl_pg_void(rel, || load_finish_rs(rel)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_new_loc(
    rel: *mut sift_abi::HostRel,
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
                    TABLE_ERR_FEATURE_NOT_SUPPORTED,
                    "sift_table needs BLCKSZ 8192",
                    Some(&format!("This server has BLCKSZ {bsz}.")),
                    Some("Use a PostgreSQL build with the default 8 kB block size."),
                ));
            }
            layout_check_rs(rel)?;
            let a = crate::table::f2::pg::create_storage(
                nl.cast::<sift_abi::ffi::CRelFileLocator>().cast_mut(),
                (pers as u8) as i8,
            )?;
            *fx = a.xmin;
            *mm = a.oldest;
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_trunc(rel: *mut sift_abi::HostRel) {
    unsafe {
        tbl_pg_void(rel, || crate::table::f2::pg::truncate(rel).map(|_| ()));
        sift_tbl_rel_invalidate(rel);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_copy_data(rel: *mut sift_abi::HostRel, nl: *const c_void) {
    unsafe {
        tbl_pg_void(rel, || {
            crate::table::f2::pg::copy_storage(
                rel,
                nl.cast::<sift_abi::ffi::CRelFileLocator>().cast_mut(),
            )
            .map(|_| ())
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_est_size(
    rel: *mut sift_abi::HostRel,
    aw: *mut i32,
    p: *mut u32,
    t: *mut f64,
    av: *mut f64,
) {
    unsafe {
        tbl_pg_void(rel, || {
            let _ =
                crate::table::f2::pg::estimate_size(rel, aw.cast(), p.cast(), t.cast(), av.cast())?;
            *av = 0.0;
            Ok(())
        });
    }
}
/* ---- SIFT_TESTING SQL helpers ---- */
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_test_tbl_sql_dispatch(
    which: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    oid: u32,
    iarg0: c_int,
    iarg1: c_int,
    out_i64: *mut i64,
    out_ptr: *mut *mut c_void,
) {
    use crate::dml::c_prims::{col_off, dir_off, mcxt_delete, mcxt_reset};
    use crate::dml::leaf::{SIFT_PT_WBUFDATA, SIFT_SEG_IMMUTABLE};
    use crate::dml::maint_orch::sift_tbl_promote;
    use crate::dml::seg_layout::seg_is_unfrozen;
    use crate::pagg::read::sift_cpagg_decode;
    use crate::store::types::CSiftSegEntry;
    use sift_table_f1::relcache::overflow_piece;
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            match which {
                0 => {
                    let id = u64::from(crate::table::f2::pg::require_relation(oid)?);
                    let rel = crate::table::f2::pg::open_table(id as u32, 1)?;
                    let r = (|| -> Result<*const c_char, SiftError> {
                        crate::table::f2::pg::require_table(rel)?;
                        bulk_refusal_rs(rel)
                    })();
                    let _ = crate::table::f2::pg::close_table(rel, 1);
                    if !out_ptr.is_null() {
                        *out_ptr = r?.cast::<core::ffi::c_void>().cast_mut();
                    }
                }
                1 => {
                    let id = u64::from(crate::table::f2::pg::require_relation(oid)?);
                    let rel = crate::table::f2::pg::open_table(id as u32, 1)?;
                    let r = (|| -> Result<(), SiftError> {
                        crate::table::f2::pg::require_table(rel)?;
                        crate::table::f2::pg::maint_lock(rel, true)?;
                        Ok(())
                    })();
                    let _ = crate::table::f2::pg::close_table(rel, 0);
                    r?;
                }
                2 => {
                    let id = u64::from(crate::table::f2::pg::require_relation(oid)?);
                    let rel = crate::table::f2::pg::open_table(id as u32, 1)?;
                    let r = (|| -> Result<(), SiftError> {
                        let st = tbl_rel_impl(rel)?;
                        close_wbuf_rs(rel, st.cast(), 1)?;
                        let oldest = crate::table::f2::pg::oldest_xid(rel)?;
                        let _ = sift_tbl_promote(rel, st.cast(), oldest, true);
                        Ok(())
                    })();
                    let _ = crate::table::f2::pg::close_table(rel, 1);
                    r?;
                }
                3..=6 => {
                    let id = u64::from(crate::table::f2::pg::require_relation(oid)?);
                    let rel = crate::table::f2::pg::open_table(id as u32, 1)?;
                    let r = (|| -> Result<i64, SiftError> {
                        let st = tbl_rel_impl(rel)?;
                        refresh_rs(rel, st.cast())?;
                        let dir: *mut c_void = rd_at(st, rel_off::DIR);
                        let nsegs = rd_at::<c_int>(dir, dir_off::NSEGS).max(0) as usize;
                        let segs = ptr_at(dir.cast(), dir_off::SEGS).cast::<CSiftSegEntry>();
                        unsafe fn walk_imm_segs<F>(
                            rel: *mut sift_abi::HostRel,
                            segs: &[CSiftSegEntry],

                            mut f: F,
                        ) -> Result<(), SiftError>
                        where
                            F: FnMut(
                                *mut sift_pg_col::host::types::SiftColSegmentC,
                            ) -> Result<(), SiftError>,
                        {
                            for e in segs {
                                if e.kind != SIFT_SEG_IMMUTABLE {
                                    continue;
                                }
                                let seg = crate::dml::stor_direct::cseg_open(
                                    rel.cast(),
                                    (e as *const CSiftSegEntry).cast(),
                                    ptr::null_mut(),
                                )?;
                                let step = f(seg);
                                let _ = crate::dml::stor_direct::cseg_close(seg);
                                step?;
                            }

                            Ok(())
                        }
                        if which == 3 || which == 4 {
                            let cx = crate::table::f2::pg::alloc_context(ptr::null_mut(), true)?;
                            let mut grains = [0i64; 4];
                            let mut damage = sift_pg_col::host::types::SiftTestDamageC::default();
                            let wr = walk_imm_segs(rel, opt_slice(segs, nsegs), |seg| {
                                let nsb: u32 = rd_at(seg, col_off::SEG_NSB);
                                let sc: *mut c_void = rd_at(seg, col_off::SEG_SCHEMA);
                                for u in 0..nsb {
                                    if which == 3 {
                                        if damage.blobs >= i64::from(iarg0) {
                                            break;
                                        }
                                        let cb = crate::dml::stor_direct::cube(seg, u64::from(u))?;
                                        if !cb.data.is_null() {
                                            crate::table::f2::pg::cube_damage(
                                                sc.cast(),
                                                cb.data,
                                                cx,
                                                (&raw mut damage).cast(),
                                                cb.length as u32,
                                            )?;
                                        }
                                        continue;
                                    }
                                    let _ = mcxt_reset(cx.cast());
                                    let cb = crate::dml::stor_direct::cube(seg, u64::from(u))?;
                                    let mut h = vec![0u8; 5896];
                                    if cb.data.is_null()
                                        || !sift_cpagg_decode(
                                            sc.cast(),
                                            opt_slice(cb.data.cast(), (cb.length as u32) as usize),
                                            cb.length as u32,
                                            cx.cast(),
                                            h.as_mut_ptr().cast(),
                                        )
                                    {
                                        continue;
                                    }
                                    let ndims: c_int = rd_at(h.as_ptr(), 0);
                                    let mut any = false;
                                    for d in 0..ndims.max(0) as usize {
                                        let leaf: c_int = rd_at(h.as_ptr(), 8 + d * 368);
                                        if leaf >= 128 {
                                            grains[(leaf / 128 - 1).min(2) as usize] += 1;
                                            any = true;
                                        }
                                    }
                                    if !any {
                                        grains[3] += 1;
                                    }
                                }
                                Ok(())
                            });
                            let _ = mcxt_delete(cx.cast());
                            wr?;
                            let vals: &mut [i64] = if which == 3 {
                                &mut [
                                    damage.blobs,
                                    damage.intact,
                                    damage.calendar,
                                    damage.cut,
                                    damage.cut_accepted,
                                    damage.damaged,
                                    damage.accepted,
                                    damage.unsound,
                                ]
                            } else {
                                &mut grains
                            };
                            Ok(crate::table::f2::tuple::integer_row(
                                vals.len() as i64,
                                fcinfo.cast(),
                                vals.as_mut_ptr().cast(),
                            )? as i64)
                        } else if which == 5 {
                            let mut bytes = 0i64;
                            walk_imm_segs(rel, opt_slice(segs, nsegs), |seg| {
                                bytes += crate::dml::stor_direct::cseg_preagg_bytes(seg)? as i64;
                                Ok(())
                            })?;
                            Ok(bytes)
                        } else {
                            let mut n = 0i64;
                            for e in opt_slice(segs, nsegs) {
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
                    let _ = crate::table::f2::pg::close_table(rel, 1);
                    sift_pg_base::guard::write_opt(out_i64, r?);
                }
                7 => {
                    let mut page = vec![0u8; BLCKSZ];
                    crate::table::f2::pg::sift_table_pg_page_init(
                        page.as_mut_ptr().cast(),
                        SIFT_PT_WBUFDATA,
                        7,
                    );
                    wr_at::<u16>(page.as_mut_ptr(), 24 + 6, iarg1 as u16);
                    crate::table::f2::leaf_fast::set_page_used(
                        page.as_mut_ptr().cast(),
                        (600 + iarg0) as u64,
                    )?;
                    let (piece, _) = overflow_piece(&page, 7)?;
                    if !out_i64.is_null() {
                        *out_i64 = piece.len() as i64;
                    }
                }
                _ => {}
            }
            Ok(())
        });
    }
}
