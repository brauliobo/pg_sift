use crate::abi::consts::TABLE_INSERT_FROZEN;
use crate::dml::c_prims::scan_off;
#[cfg(feature = "testing")]
use crate::dml::core::close_wbuf;
use crate::dml::core::{append, ensure_init_rs, free_row_rs, refresh};
use crate::dml::core_fetch::fetch_row;
use crate::dml::core_orch::tbl_rel;
use crate::dml::gscan_exec::{GscanState, group_locate_rs, gscan_fill_rs, gscan_ref_rs, gscan_unref_rs};
use crate::dml::leaf::{BLCKSZ, Q_F1_GUC_VAL, SIFT_TBL_OPT_BULK_GROUPS, tid_key};
use crate::dml::load_exec::{load_finish_rs, load_row_rs, load_wanted_rs};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::open_table::F1Table;
#[cfg(feature = "testing")]
use crate::dml::seg_layout::bulk_refusal_rs;
use crate::dml::seg_layout::{layout_check_rs, layout_ready_rs};
use crate::dml::table::sift_rs_f1_relcache_mark_invalid;
use crate::pg::externs::heap_free_minimal_tuple;
use crate::table::am::leaf::{detoast_slot_tuple_rs, slot_values_free_rs, slot_values_rs};
use crate::table::am::opts::f1_opt_bool_rs;
use crate::table::am::wal::{check_publication_res, log_change};
use crate::table::common::{
    TABLE_ERR_FEATURE_NOT_SUPPORTED, TABLE_ERR_SERIALIZATION_FAILURE, cstr_str, pg_alloc_in, raise_pg_err, tbl_pg_ptr,
    tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_NAME, Q_REL_OID, pfree, tbl_q, tbl_q_cstr};
use crate::table::leaf::dml::SIFT_TBL_ACT_INSERT;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::FROZEN_XID;
use sift_abi::{HostRel, HostSlot};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_sys::pg::{HeapTupleData, ItemPointerData, ItemPointerSet, TupleTableSlot};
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
    rel: *mut HostRel,
    g: *mut GscanState,
    token: u32,
    pos: u32,
}
#[inline]
const fn pg_tid_to_c(tid: ItemPointerData) -> CItemPointerData {
    CItemPointerData { bi_hi: tid.ip_blkid.bi_hi, bi_lo: tid.ip_blkid.bi_lo, ip_posid: tid.ip_posid }
}
#[inline]
fn set_slot_tid_oid(slot: &mut TupleTableSlot, tid: CItemPointerData, oid: u32) {
    ItemPointerSet(&mut slot.tts_tid, tid.block(), tid.ip_posid);
    slot.tts_tableOid = oid;
}
#[inline]
unsafe fn pg_slot<'a>(sl: *mut HostSlot) -> &'a mut TupleTableSlot {
    // SAFETY: caller passes a live `TupleTableSlot`.
    unsafe { &mut *sl.cast::<TupleTableSlot>() }
}
#[inline]
unsafe fn slot_tail<'a>(sl: *mut HostSlot) -> &'a mut SiftTblSlotTail {
    // SAFETY: caller passes a live `SiftTblSlot` whose tail starts at `scan_off::slot_tail()`.
    unsafe { &mut *sl.byte_add(scan_off::slot_tail()).cast::<SiftTblSlotTail>() }
}
#[inline]
pub(crate) fn slot_is_lazy_rs(sl: Option<&HostSlot>) -> bool {
    let Some(sl) = sl else {
        return false;
    };
    // SAFETY: `sl` is a live `TupleTableSlot`.
    unsafe { (*ptr::from_ref(sl).cast::<TupleTableSlot>()).tts_ops.cast::<c_void>() == sift_tbl_slot_ops() }
}
fn slot_own_rs(sl: &mut HostSlot, p: *mut c_void) -> Result<(), SiftError> {
    let sl_ptr = ptr::from_mut(sl);
    // SAFETY: `sl` is a live `SiftTblSlot`.
    let (slot, ss) = unsafe { (pg_slot(sl_ptr), slot_tail(sl_ptr)) };
    if ss.nowned == ss.capowned {
        let new_cap = (ss.capowned * 2).max(8);
        let new_arr = pg_alloc_in(slot.tts_mcxt.cast(), (new_cap as usize) * size_of::<*mut c_void>(), false)?
            .cast::<*mut c_void>();
        if !ss.owned.is_null() && ss.nowned > 0 {
            // SAFETY: `ss.owned` holds `ss.nowned` pointers and `new_arr` holds `new_cap`.
            unsafe { sift_pg_base::guard::copy_opt(ss.owned, new_arr, ss.nowned.max(0) as usize) };
        }
        if !ss.owned.is_null() {
            // SAFETY: `ss.owned` was palloc'd in `slot.tts_mcxt`.
            unsafe { pfree(ss.owned.cast()) };
        }
        ss.owned = new_arr;
        ss.capowned = new_cap;
    }
    // SAFETY: `ss.nowned < ss.capowned` so `ss.owned` has room at `ss.nowned`.
    let arr = unsafe { opt_slice_mut(ss.owned, ss.capowned as usize) };
    arr[ss.nowned as usize] = p;
    ss.nowned += 1;
    Ok(())
}
fn slot_lazy_drop(sl: &mut HostSlot) {
    // SAFETY: `sl` is a live `SiftTblSlot`.
    let ss = unsafe { slot_tail(ptr::from_mut(sl)) };
    let g = core::mem::replace(&mut ss.g, ptr::null_mut());
    if !g.is_null() {
        // SAFETY: `g` was referenced when stored in `ss.g`.
        unsafe { gscan_unref_rs(g) };
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_release(sl: *mut HostSlot) {
    // SAFETY: PostgreSQL passes a live `SiftTblSlot`.
    unsafe {
        slot_lazy_drop(&mut *sl);
        let ss = slot_tail(sl);
        if !ss.owned.is_null() {
            pfree(ss.owned.cast());
            ss.owned = ptr::null_mut();
            ss.nowned = 0;
            ss.capowned = 0;
        }
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_clear(sl: *mut HostSlot) {
    // SAFETY: PostgreSQL passes a live `SiftTblSlot`.
    unsafe {
        slot_lazy_drop(&mut *sl);
        let ss = slot_tail(sl);
        let n = ss.nowned.max(0) as usize;
        for &p in opt_slice(ss.owned, n).iter().rev() {
            pfree(p.cast());
        }
        ss.nowned = 0;
        tbl_pg_void(ptr::null_mut(), || crate::table::f2::pg::virtual_clear(sl.cast()).map(|_| ()));
    }
}
fn slot_getsomeattrs_impl(sl: &mut HostSlot, natts_req: c_int) -> Result<(), SiftError> {
    let sl_ptr = ptr::from_mut(sl);
    // SAFETY: `sl` is a live `SiftTblSlot` with initialized descriptor, values, and isnull arrays.
    let (slot, ss, desc_natts) = unsafe {
        let slot = pg_slot(sl_ptr);
        let ss = slot_tail(sl_ptr);
        let desc_natts = (*slot.tts_tupleDescriptor).natts;
        (slot, ss, desc_natts)
    };
    // SAFETY: `slot.tts_mcxt` is the owning memory context of `slot`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(slot.tts_mcxt.cast()) };
    let nvalid = c_int::from(slot.tts_nvalid);
    let natts = natts_req.min(desc_natts);
    let tid = pg_tid_to_c(slot.tts_tid);
    // SAFETY: `slot.tts_values` and `slot.tts_isnull` hold `desc_natts` entries.
    let (vals_sl, isn_sl) = unsafe {
        let vp: *mut u64 = slot.tts_values.cast();
        (opt_slice_mut(vp, natts.max(0) as usize), opt_slice_mut(slot.tts_isnull, natts.max(0) as usize))
    };
    let res: Result<(), SiftError> = (|| {
        // SAFETY: `ss.g` is a live `GscanState` referenced by this slot.
        if !gscan_fill_rs(unsafe { &mut *ss.g }, ss.token, ss.pos, nvalid, natts, vals_sl, isn_sl)? {
            // SAFETY: `ss.rel` is an open relation.
            let rel_ref = unsafe { &*ss.rel };
            let st = tbl_rel(rel_ref)?;
            let Some((ng, ntok, npos)) = group_locate_rs(rel_ref, st, tid)? else {
                // SAFETY: `ss.rel` is open.
                let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, ss.rel.cast(), ptr::null(), 0)) };
                return Err(raise_pg_err(
                    TABLE_ERR_SERIALIZATION_FAILURE,
                    &format!("sift_table: the row ({},{}) of \"{rname}\" is gone", tid.block(), tid.ip_posid),
                    None,
                    Some("A concurrent merge or defrag replaced the rows it reads: retry the statement."),
                ));
            };
            // SAFETY: `ng` is a live `GscanState` returned by `group_locate_rs`.
            let ng_ref = unsafe { &mut *ng };
            gscan_ref_rs(ng_ref);
            let old_g = core::mem::replace(&mut ss.g, ng);
            if !old_g.is_null() {
                // SAFETY: `old_g` was referenced when stored in `ss.g`.
                unsafe { gscan_unref_rs(old_g) };
            }
            ss.token = ntok;
            ss.pos = npos;
            if !gscan_fill_rs(ng_ref, ntok, npos, nvalid, natts, vals_sl, isn_sl)? {
                return Err(raise_pg_err(
                    TABLE_ERR_SERIALIZATION_FAILURE,
                    &format!(
                        "sift_table: the unit of row ({},{}) changed while it was read",
                        tid.block(),
                        tid.ip_posid
                    ),
                    None,
                    Some("A concurrent merge or defrag replaced the rows it reads: retry the statement."),
                ));
            }
        }
        for k in nvalid..natts {
            if !isn_sl[k as usize] {
                let byval = crate::table::f2::leaf_fast::tuple_attr(i64::from(k + 1), slot.tts_tupleDescriptor.cast())?
                    .byval
                    != 0;
                if !byval {
                    // SAFETY: `sl_ptr` is the same live slot; `slot` and `ss` are not aliased by `slot_own_rs` below.
                    slot_own_rs(
                        unsafe { &mut *sl_ptr },
                        core::ptr::with_exposed_provenance_mut(vals_sl[k as usize] as usize),
                    )?;
                }
            }
        }
        slot.tts_nvalid = natts as i16;
        Ok(())
    })();
    drop(_old_mcxt);
    res
}
pub unsafe extern "C" fn sift_rs_f1_slot_getsomeattrs(sl: *mut HostSlot, natts: c_int) {
    // SAFETY: PostgreSQL slot callback.
    unsafe { tbl_pg_void(ptr::null_mut(), || slot_getsomeattrs_impl(&mut *sl, natts)) };
}
fn slot_getsysattr_impl(sl: &mut HostSlot, attnum: c_int, isnull: &mut bool) -> Result<usize, SiftError> {
    let sl_ptr = ptr::from_mut(sl);
    if attnum > MIN_XID_ATTNUM || attnum < MAX_CID_ATTNUM {
        return crate::table::f2::pg::virtual_sysattr(sl_ptr.cast(), ptr::from_mut(isnull), attnum);
    }
    *isnull = false;
    // SAFETY: `sl` is a live `TupleTableSlot`.
    let slot = unsafe { pg_slot(sl_ptr) };
    let ip = pg_tid_to_c(slot.tts_tid);
    if ip.ip_posid == 0 {
        return Ok(0);
    }
    let rel = crate::table::f2::pg::relation_get(slot.tts_tableOid)?;
    let res: Result<usize, SiftError> = (|| {
        // SAFETY: `rel` was just opened by `relation_get`.
        let rel_ref = unsafe { &*rel.cast::<HostRel>() };
        let st = tbl_rel(rel_ref)?;
        refresh(rel_ref, st)?;
        let mut rv = CSiftTblRowVer::default();
        if !fetch_row(rel_ref, st, ip, &mut rv, true)? {
            // SAFETY: `rel` is open.
            let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
            return Err(raise_pg_err(
                TABLE_ERR_SERIALIZATION_FAILURE,
                &format!("sift_table: the row ({},{}) of \"{rname}\" is gone", ip.block(), ip.ip_posid),
                None,
                Some("A concurrent merge or defrag replaced the rows it reads: retry the statement."),
            ));
        }
        free_row_rs(&mut rv);
        let mut table = F1Table::with_state(rel_ref, st);
        table.sync_tombs()?;
        let (txid, tcid) = table.log().find(tid_key(ip))?.last().map_or((0, 0), |last| (last.xid, last.cid));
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
pub unsafe extern "C" fn sift_rs_f1_slot_getsysattr(sl: *mut HostSlot, attnum: c_int, isnull: *mut bool) -> usize {
    // SAFETY: PostgreSQL slot callback passing a live slot and `isnull` pointer.
    unsafe { tbl_pg_val(ptr::null_mut(), || slot_getsysattr_impl(&mut *sl, attnum, &mut *isnull)) }
}
pub unsafe extern "C" fn sift_rs_f1_slot_is_curr(sl: *mut HostSlot) -> bool {
    let mut isnull = false;
    // SAFETY: PostgreSQL passes a live slot.
    let xmin = unsafe { sift_rs_f1_slot_getsysattr(sl, MIN_XID_ATTNUM, &mut isnull) } as u32;
    crate::xact::is_own(xmin)
}
fn slot_realize_impl(sl: &mut HostSlot) -> Result<(), SiftError> {
    let sl_ptr = ptr::from_mut(sl);
    // SAFETY: `sl` is a live `SiftTblSlot` with a live descriptor.
    let (has_g, natts) = unsafe { (!slot_tail(sl_ptr).g.is_null(), (*pg_slot(sl_ptr).tts_tupleDescriptor).natts) };
    if !has_g {
        return Ok(());
    }
    slot_getsomeattrs_impl(sl, natts)?;
    slot_lazy_drop(sl);
    Ok(())
}
pub unsafe extern "C" fn sift_rs_f1_slot_mat(sl: *mut HostSlot) {
    // SAFETY: PostgreSQL slot callback.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            slot_realize_impl(&mut *sl)?;
            crate::table::f2::pg::virtual_materialize(sl.cast())?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_cpy(dst: *mut HostSlot, src: *mut HostSlot) {
    // SAFETY: PostgreSQL passes two live `TupleTableSlot` pointers.
    unsafe {
        sift_rs_f1_slot_clear(dst);
        tbl_pg_void(ptr::null_mut(), || {
            crate::table::f2::pg::virtual_copy(dst, src)?;
            let (d, s) = (pg_slot(dst), pg_slot(src));
            d.tts_tid = s.tts_tid;
            d.tts_tableOid = s.tts_tableOid;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_htup(sl: *mut HostSlot) -> *mut sift_pg_base::sys::pg::HeapTupleData {
    // SAFETY: PostgreSQL passes a live `SiftTblSlot`.
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            slot_realize_impl(&mut *sl)?;
            let t = crate::table::f2::pg::virtual_heap(sl.cast())?;
            let (slot, htup) = (pg_slot(sl), &mut *t.cast::<HeapTupleData>());
            htup.t_self = slot.tts_tid;
            htup.t_tableOid = slot.tts_tableOid;
            Ok(t)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_rs_f1_slot_mtup(
    sl: *mut HostSlot,
    extra: u32,
) -> *mut sift_pg_base::sys::pg::MinimalTupleData {
    // SAFETY: PostgreSQL passes a live `SiftTblSlot`.
    unsafe {
        tbl_pg_ptr(ptr::null_mut(), || {
            slot_realize_impl(&mut *sl)?;
            crate::table::f2::pg::virtual_minimal(sl.cast(), extra)
        })
        .cast()
    }
}
pub(crate) fn slot_store_group_rs(
    sl: &mut HostSlot,
    rel: &HostRel,
    tid: CItemPointerData,
    g: &mut GscanState,
    token: u32,
    pos: u32,
) -> Result<(), SiftError> {
    let sl_ptr = ptr::from_mut(sl);
    crate::table::f2::pg::clear_slot(sl_ptr.cast())?;
    let relid = tbl_q(Q_REL_OID, rel.as_ptr().cast(), ptr::null(), 0) as u32;
    // SAFETY: `sl` is a live `SiftTblSlot` and `g` is a live `GscanState`.
    unsafe {
        let (slot, ss) = (pg_slot(sl_ptr), slot_tail(sl_ptr));
        ss.g = ptr::from_mut(g);
        ss.rel = rel.as_ptr();
        ss.token = token;
        ss.pos = pos;
        set_slot_tid_oid(slot, tid, relid);
        slot.tts_flags &= !TTS_FLAG_EMPTY;
        slot.tts_nvalid = 0;
    }
    gscan_ref_rs(g);
    Ok(())
}
pub(crate) fn slot_store_tuple_rs(sl: &mut HostSlot, tup: &HeapTupleData) -> Result<(), SiftError> {
    let sl_ptr = ptr::from_mut(sl);
    crate::table::f2::pg::clear_slot(sl_ptr.cast())?;
    // SAFETY: `sl` is a live `TupleTableSlot` with a live `tts_mcxt`.
    let (mcxt, desc, vals, isnull) = unsafe {
        let slot = pg_slot(sl_ptr);
        (slot.tts_mcxt, slot.tts_tupleDescriptor, slot.tts_values, slot.tts_isnull)
    };
    // SAFETY: `mcxt` is the owning memory context of `sl`.
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(mcxt.cast()) };
    let copy_res = crate::table::f2::pg::copy_tuple(ptr::from_ref(tup).cast_mut().cast());
    drop(_old_mcxt);
    let copy = copy_res?;
    crate::table::f2::tuple::deform_heap(copy.cast(), desc.cast(), vals.cast(), isnull.cast())?;
    slot_own_rs(sl, copy.cast())?;
    crate::table::f2::pg::store_virtual(sl_ptr.cast())?;
    // SAFETY: `sl` is a live `TupleTableSlot`.
    let slot = unsafe { pg_slot(sl_ptr) };
    slot.tts_tid = tup.t_self;
    slot.tts_tableOid = tup.t_tableOid;
    Ok(())
}
/* ---- Format 1 TableAmRoutine DML & Relation entrypoints ---- */
fn insert_one_rs(rel: &HostRel, sl: &mut HostSlot, cid: u32, opt: c_int, tok: u32) -> Result<(), SiftError> {
    let rel_ptr = rel.as_ptr();
    let sl_ptr = ptr::from_mut(sl);
    let st = tbl_rel(rel)?;
    ensure_init_rs(rel)?;
    layout_ready_rs(rel, st)?;
    // SAFETY: `rel` is open.
    let logical = unsafe { check_publication_res(rel_ptr) }?;
    crate::table::f2::pg::check_conflict(rel_ptr, ptr::null_mut(), u32::MAX)?;
    let (mt, free_mt) = detoast_slot_tuple_rs(rel_ptr, sl_ptr)?;
    let xmin = if (opt & TABLE_INSERT_FROZEN) != 0 { FROZEN_XID } else { crate::table::f2::pg::current_xid()? };
    let t_len = tbl_q(crate::table::f2::leaf::Q_WAL_NEWLEN, mt, ptr::null(), 0) as usize;
    // SAFETY: `detoast_slot_tuple_rs` returned a live minimal tuple of `t_len` bytes.
    let mt_bytes = unsafe { opt_slice(mt.cast::<u8>(), t_len) };
    let mut tid = CItemPointerData::default();
    let app_res = append(rel, st, mt_bytes, xmin, cid, tok, &mut tid, None);
    if app_res.is_err() {
        if free_mt {
            // SAFETY: `detoast_slot_tuple_rs` returned a newly allocated minimal tuple.
            unsafe { heap_free_minimal_tuple(mt.cast()) };
        }
        return app_res;
    }
    let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
    // SAFETY: `sl` is a live `TupleTableSlot`.
    set_slot_tid_oid(unsafe { pg_slot(sl_ptr) }, tid, relid);
    if logical && tok == 0 {
        // SAFETY: `rel` is open and `mt` is a valid minimal tuple.
        unsafe { log_change(rel_ptr, SIFT_TBL_ACT_INSERT as i32, mt.cast(), ptr::null_mut()) }?;
    }
    if free_mt {
        // SAFETY: `mt` was allocated by `detoast_slot_tuple_rs`.
        unsafe { heap_free_minimal_tuple(mt.cast()) };
    }
    crate::table::f2::pg::count_insert(rel_ptr, 1)?;
    Ok(())
}
fn insert_bulk_rs(rel: &HostRel, sl: &mut HostSlot, cid: u32, opt: c_int, bi: *mut c_void) -> Result<bool, SiftError> {
    if bi.is_null() {
        return Ok(false);
    }
    let rel_ptr = rel.as_ptr();
    let sl_ptr = ptr::from_mut(sl);
    let st = tbl_rel(rel)?;
    if !f1_opt_bool_rs(st.opts.get(), SIFT_TBL_OPT_BULK_GROUPS) {
        return Ok(false);
    }
    ensure_init_rs(rel)?;
    layout_ready_rs(rel, st)?;
    if !load_wanted_rs(rel, st, (opt & TABLE_INSERT_FROZEN) != 0)? {
        return Ok(false);
    }
    crate::table::f2::pg::check_conflict(rel_ptr, ptr::null_mut(), u32::MAX)?;
    let desc = crate::table::f2::leaf_fast::relation_desc(rel_ptr.cast());
    let natts = crate::table::f2::leaf_fast::natts(desc.cast())? as usize;
    let vals = slot_values_rs(desc.cast(), sl_ptr)?;
    // SAFETY: `sl` is a live `TupleTableSlot` with `natts` values and null flags.
    let (vals_sl, isnull_sl) = unsafe {
        let slot = pg_slot(sl_ptr);
        let vp: *const usize = vals.cast();
        (opt_slice(vp, natts), opt_slice(slot.tts_isnull, natts))
    };
    let mut tid = CItemPointerData::default();
    let res = load_row_rs(rel, st, vals_sl, isnull_sl, cid, &mut tid);
    slot_values_free_rs(desc, sl_ptr, vals);
    res?;
    let relid = tbl_q(Q_REL_OID, rel_ptr.cast(), ptr::null(), 0) as u32;
    // SAFETY: `sl` is still live and `isnull_sl` is no longer used.
    set_slot_tid_oid(unsafe { pg_slot(sl_ptr) }, tid, relid);
    crate::table::f2::pg::count_insert(rel_ptr, 1)?;
    Ok(true)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_ins(
    rel: *mut HostRel,
    sl: *mut HostSlot,
    cid: u32,
    opt: c_int,
    bi: *mut sift_pg_base::sys::pg::BulkInsertStateData,
) {
    // SAFETY: PostgreSQL passes an open relation and live slot.
    unsafe {
        tbl_pg_void(rel, || {
            let (host, slot) = (&*rel, &mut *sl);
            if !insert_bulk_rs(host, slot, cid, opt, bi.cast())? {
                insert_one_rs(host, slot, cid, opt, 0)?;
            }
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_ins_spec(
    rel: *mut HostRel,
    sl: *mut HostSlot,
    cid: u32,
    opt: c_int,
    _bi: *mut sift_pg_base::sys::pg::BulkInsertStateData,
    tok: u32,
) {
    // SAFETY: PostgreSQL passes an open relation and live slot.
    unsafe { tbl_pg_void(rel, || insert_one_rs(&*rel, &mut *sl, cid, opt, tok)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_multi_ins(
    rel: *mut HostRel,
    slots: *mut *mut HostSlot,
    n: c_int,
    cid: u32,
    opt: c_int,
    bi: *mut sift_pg_base::sys::pg::BulkInsertStateData,
) {
    // SAFETY: PostgreSQL passes an open relation and `n` live slots.
    unsafe {
        tbl_pg_void(rel, || {
            let host = &*rel;
            let _ = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 100 | (1 << 8));
            let res: Result<(), SiftError> = (|| {
                for &sl in opt_slice(slots, n.max(0) as usize) {
                    let slot = &mut *sl;
                    if !insert_bulk_rs(host, slot, cid, opt, bi.cast())? {
                        insert_one_rs(host, slot, cid, opt, 0)?;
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
pub unsafe extern "C" fn sift_rs_f1_tbl_finish_bulk(rel: *mut HostRel, _opt: c_int) {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe { tbl_pg_void(rel, || load_finish_rs(&*rel)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_new_loc(
    rel: *mut HostRel,
    nl: *const c_void,
    pers: c_char,
    fx: *mut u32,
    mm: *mut u32,
) {
    // SAFETY: PostgreSQL passes an open relation, locator, and output pointers.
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
            layout_check_rs(&*rel)?;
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
pub unsafe extern "C" fn sift_rs_f1_tbl_trunc(rel: *mut HostRel) {
    // SAFETY: PostgreSQL passes an open relation.
    unsafe {
        tbl_pg_void(rel, || crate::table::f2::pg::truncate(rel).map(|_| ()));
        sift_rs_f1_relcache_mark_invalid(crate::pg::externs::sift_r3_host_rel_oid(rel));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_copy_data(rel: *mut HostRel, nl: *const c_void) {
    // SAFETY: PostgreSQL passes an open relation and locator.
    unsafe {
        tbl_pg_void(rel, || {
            crate::table::f2::pg::copy_storage(rel, nl.cast::<sift_abi::ffi::CRelFileLocator>().cast_mut()).map(|_| ())
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_tbl_est_size(
    rel: *mut HostRel,
    aw: *mut i32,
    p: *mut u32,
    t: *mut f64,
    av: *mut f64,
) {
    // SAFETY: PostgreSQL passes an open relation and output pointers.
    unsafe {
        tbl_pg_void(rel, || {
            let _ = crate::table::f2::pg::estimate_size(rel, aw.cast(), p.cast(), t.cast(), av.cast())?;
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
    use crate::abi::consts::SIFT_PAGE_DATA_OFFSET;
    use crate::dml::c_prims::{mcxt_delete, mcxt_reset};
    use crate::dml::core::SiftTblPageHdr;
    use crate::dml::leaf::{SIFT_PT_WBUFDATA, SIFT_SEG_IMMUTABLE};
    use crate::dml::maint_orch::sift_tbl_promote;
    use crate::dml::seg_layout::seg_is_unfrozen;
    use crate::pagg::read::sift_cpagg_decode;
    use crate::pagg::types::SiftCHistC;
    use crate::store::types::CSiftSegEntry;
    use sift_pg_base::zero::FromZeros;
    use sift_pg_col::host::types::SiftColSegmentC;
    use sift_table_f1::relcache::overflow_piece;
    // SAFETY: test-only SQL helper dispatcher.
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            match which {
                0 => {
                    let id = u64::from(crate::table::f2::pg::require_relation(oid)?);
                    let rel = crate::table::f2::pg::open_table(id as u32, 1)?;
                    let r = (|| -> Result<*const c_char, SiftError> {
                        crate::table::f2::pg::require_table(rel)?;
                        bulk_refusal_rs(&*rel)
                    })();
                    let _ = crate::table::f2::pg::close_table(rel, 1);
                    if !out_ptr.is_null() {
                        *out_ptr = r?.cast::<c_void>().cast_mut();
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
                        let st = tbl_rel(&*rel)?;
                        close_wbuf(&*rel, st, 1)?;
                        let oldest = crate::table::f2::pg::oldest_xid(rel)?;
                        let _ = sift_tbl_promote(rel, st.as_host(), oldest, true);
                        Ok(())
                    })();
                    let _ = crate::table::f2::pg::close_table(rel, 1);
                    r?;
                }
                3..=6 => {
                    let id = u64::from(crate::table::f2::pg::require_relation(oid)?);
                    let rel = crate::table::f2::pg::open_table(id as u32, 1)?;
                    let r = (|| -> Result<i64, SiftError> {
                        let st = tbl_rel(&*rel)?;
                        refresh(&*rel, st)?;
                        let segs = st.dir_segs_copy();
                        fn walk_imm_segs<F>(
                            rel: *mut HostRel,
                            segs: &[CSiftSegEntry],
                            mut f: F,
                        ) -> Result<(), SiftError>
                        where
                            F: FnMut(*mut SiftColSegmentC) -> Result<(), SiftError>,
                        {
                            for e in segs {
                                if e.kind != SIFT_SEG_IMMUTABLE {
                                    continue;
                                }
                                let seg = crate::dml::stor_direct::cseg_open(
                                    rel.cast(),
                                    ptr::from_ref(e).cast(),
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
                            let wr = walk_imm_segs(rel, &segs, |seg| {
                                let (nsb, sc) = ((*seg).nsb, (*seg).schema);
                                for u in 0..nsb {
                                    if which == 3 {
                                        if damage.blobs >= i64::from(iarg0) {
                                            break;
                                        }
                                        let cb = crate::dml::stor_direct::cube(&mut *seg, u64::from(u))?;
                                        if !cb.data.is_null() {
                                            crate::table::f2::pg::cube_damage(
                                                sc.cast_mut().cast(),
                                                cb.data,
                                                cx,
                                                (&raw mut damage).cast(),
                                                cb.length as u32,
                                            )?;
                                        }
                                        continue;
                                    }
                                    let _ = mcxt_reset(cx.cast::<sift_abi::HostMemCtx>().as_ref());
                                    let cb = crate::dml::stor_direct::cube(&mut *seg, u64::from(u))?;
                                    let mut h = SiftCHistC::new_zeroed();
                                    let cb_bytes: *const u8 = cb.data.cast();
                                    if cb.data.is_null()
                                        || !sift_cpagg_decode(
                                            sc.cast(),
                                            opt_slice(cb_bytes, (cb.length as u32) as usize),
                                            cb.length as u32,
                                            cx.cast(),
                                            &mut h,
                                        )
                                    {
                                        continue;
                                    }
                                    let mut any = false;
                                    for dim in &h.dim[..h.ndims.max(0) as usize] {
                                        if dim.leaf >= 128 {
                                            grains[(dim.leaf / 128 - 1).min(2) as usize] += 1;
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
                            walk_imm_segs(rel, &segs, |seg| {
                                bytes += crate::dml::stor_direct::cseg_preagg_bytes(seg)? as i64;
                                Ok(())
                            })?;
                            Ok(bytes)
                        } else {
                            let n = segs
                                .iter()
                                .filter(|e| {
                                    seg_is_unfrozen(
                                        u32::from(e.kind),
                                        u32::from(e.flags),
                                        u32::from(e.format),
                                        e.reserved,
                                    )
                                })
                                .count() as i64;
                            Ok(n)
                        }
                    })();
                    let _ = crate::table::f2::pg::close_table(rel, 1);
                    sift_pg_base::guard::write_opt(out_i64, r?);
                }
                7 => {
                    let mut page = vec![0u8; BLCKSZ];
                    crate::table::f2::pg::sift_table_pg_page_init(page.as_mut_ptr().cast(), SIFT_PT_WBUFDATA, 7);
                    (*page.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET).cast::<SiftTblPageHdr>()).flags = iarg1 as u16;
                    crate::table::f2::leaf_fast::set_page_used(page.as_mut_ptr().cast(), (600 + iarg0) as u64)?;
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
