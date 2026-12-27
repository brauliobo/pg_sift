use crate::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE};
use crate::abi::consts::{SIFT_PAGE_DATA_OFFSET, TBL_PAGE_INIT};
use crate::dml::am_slot::{slot_store_group_rs, slot_store_tuple_rs};
use crate::dml::c_prims::{
    UnlockReleaseBuffer, dir_off, rd_at, rel_off, scan_off, sift_key_to_tid, wr_at,
};
use crate::dml::common::{OVF_PAYLOAD, active_lock_reload_dir, active_unlock};
use crate::dml::core::{
    extend_wbuf_rs, find_open_wbuf, nvblocks_rs, refresh_full_rs, refresh_rs, set_wide_fmt_cb,
    st_opts, wbuf_page_rs, wbuf_vcap_rs,
};
use crate::dml::core_orch::{sift_tbl_ovf_piece, sift_tbl_page_rec};
use crate::dml::gscan_exec::{group_fetch_rs, group_locate_rs};
use crate::dml::leaf::{
    BLCKSZ, CSiftTblRec, CSiftTblSeg, SIFT_COL_FORMAT_WIDE_ROWS, SIFT_PT_WBUFDATA,
    SIFT_TBL_MAX_OFF, SIFT_TBL_OPT_WIDE_ROWS, SIFT_TBL_OPT_WRITE_BUFFER_LIMIT,
    SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_OVF, tid_key,
};
use crate::dml::load_ring::CDirChange;
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::table::sift_rs_f1_plan_overflow;
use crate::store::entry::sift_store_check_page;
use crate::table::am::opts::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::table::common::{
    TABLE_ERR_DATA_CORRUPTED, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, TABLE_ERR_SERIALIZATION_FAILURE,
    cstr_str, raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_NAME, Q_REL_OID, heap_freetuple, tbl_q, tbl_q_cstr};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
pub(crate) fn write_overflow_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    gen_id: u64,
    mtup: *mut c_void,
) -> Result<u32, SiftError> {
    unsafe {
        let t_len = tbl_q(crate::table::f2::leaf::Q_WAL_NEWLEN, mtup, ptr::null(), 0) as u32;
        let (mut npg, mut wide) = (0u32, false);
        sift_rs_f1_plan_overflow(t_len, OVF_PAYLOAD, wbuf_vcap_rs(st), &mut npg, &mut wide);
        if wide && !f1_opt_bool_rs(st_opts(st), SIFT_TBL_OPT_WIDE_ROWS) {
            let rname = cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0));
            let lkb = f1_opt_int_rs(st_opts(st), SIFT_TBL_OPT_WRITE_BUFFER_LIMIT);
            return Err(raise_pg_err(
                TABLE_ERR_PROGRAM_LIMIT_EXCEEDED,
                &format!("row of sift_table \"{rname}\" is too large: {t_len} bytes"),
                Some(&format!("A row has to fit one write buffer of {lkb} kB.")),
                Some(
                    "Set sift.table_wide_rows = on to accept it (up to 1 GB), raise sift.table_write_buffer_limit (up to 8192 kB), or keep the document outside the row.",
                ),
            ));
        }
        if wide {
            let dir = active_lock_reload_dir(rel, st)?;
            let act = find_open_wbuf(dir);
            let open = act.is_some_and(|x| x.1 == gen_id);
            let need_fmt = open && act.is_some_and(|x| x.3 != SIFT_COL_FORMAT_WIDE_ROWS);
            let mut g = gen_id;
            let res = if need_fmt {
                let ch = CDirChange::new(set_wide_fmt_cb, (&raw mut g).cast(), 0);
                crate::table::f2::pg::dir_update(rel, (&raw const ch).cast_mut().cast()).map(|_| ())
            } else {
                Ok(())
            };
            let _ = active_unlock(rel);
            res?;
            if !open {
                return Ok(INVALID_BLOCK_NUMBER);
            }
        }
        let mut blks = vec![INVALID_BLOCK_NUMBER; npg as usize];
        for slot in &mut blks {
            refresh_rs(rel, st)?;
            let dir: *const c_void = rd_at(st, rel_off::DIR);
            if let Some((_, ag, hdr_blk, _)) = find_open_wbuf(dir) {
                if ag == gen_id {
                    let (b, _) = extend_wbuf_rs(rel, ag, hdr_blk, SIFT_TBL_PAGE_OVFDATA, !wide)?;
                    *slot = b;
                }
            }
            if *slot == INVALID_BLOCK_NUMBER {
                return Ok(INVALID_BLOCK_NUMBER);
            }
        }
        for i in 0..blks.len() {
            let off = (i as u32) * OVF_PAYLOAD;
            let n = OVF_PAYLOAD.min(t_len - off);
            let next_blk = if i + 1 < blks.len() {
                blks[i + 1]
            } else {
                INVALID_BLOCK_NUMBER
            };
            let b = crate::table::f2::pg::read_locked(rel, blks[i], BUFFER_LOCK_EXCLUSIVE)?;
            let res = (|| -> Result<(), SiftError> {
                let mut xs = [0u8; 80];
                crate::table::f2::pg::xlog_start(rel, xs.as_mut_ptr().cast())?;
                let p = crate::table::f2::pg::xlog_register(xs.as_mut_ptr().cast(), 0, b)? as usize
                    as *mut c_void;
                ptr::copy_nonoverlapping(
                    mtup.cast::<u8>().add(off as usize),
                    p.cast::<u8>()
                        .add(SIFT_PAGE_DATA_OFFSET + TBL_PAGE_INIT as usize),
                    n as usize,
                );
                wr_at::<u32>(p, SIFT_PAGE_DATA_OFFSET + 12, next_blk);
                crate::table::f2::leaf_fast::set_page_used(p, u64::from(TBL_PAGE_INIT + n))?;
                crate::table::f2::pg::xlog_finish(xs.as_mut_ptr().cast())?;
                Ok(())
            })();
            UnlockReleaseBuffer(b);
            res?;
        }
        Ok(blks[0])
    }
}
pub(crate) fn rec_tuple_rs(
    rel: *mut sift_abi::HostRel,
    rec: *const CSiftTblRec,
    gen_id: u64,
    key: u64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let r = *rec;
        let mut mt = vec![0u8; r.len as usize];
        let mut got = 0u32;
        if (r.flags & SIFT_TBL_REC_OVF) == 0 {
            ptr::copy_nonoverlapping(rec.add(1).cast::<u8>(), mt.as_mut_ptr(), r.len as usize);
        } else {
            let mut blk = r.aux;
            while blk != INVALID_BLOCK_NUMBER && got < r.len {
                let b = crate::table::f2::pg::read_locked(rel, blk, BUFFER_LOCK_SHARE)?;
                let step = (|| -> Result<u32, SiftError> {
                    sift_store_check_page(rel, b, u32::from(SIFT_PT_WBUFDATA), gen_id);
                    let p = crate::table::f2::pg::buffer_page(b)?.page as *const c_void;
                    let piece = sift_tbl_ovf_piece(p.cast(), gen_id);
                    let n = piece.min(r.len - got);
                    ptr::copy_nonoverlapping(
                        p.cast::<u8>()
                            .add(SIFT_PAGE_DATA_OFFSET + TBL_PAGE_INIT as usize),
                        mt.as_mut_ptr().add(got as usize),
                        n as usize,
                    );
                    got += n;
                    Ok(rd_at::<u32>(p, SIFT_PAGE_DATA_OFFSET + 12))
                })();
                UnlockReleaseBuffer(b);
                blk = step?;
            }
        }
        if (r.flags & SIFT_TBL_REC_OVF) != 0 && got != r.len {
            return Err(raise_pg_err(
                TABLE_ERR_DATA_CORRUPTED,
                &format!(
                    "The overflow pages of row {key} hold {got} of {} bytes.",
                    r.len
                ),
                None,
                None,
            ));
        }
        Ok(crate::table::f2::pg::expand_tuple(mt.as_mut_ptr().cast())?)
    }
}
pub(crate) fn rowver_init(rv: &mut CSiftTblRowVer, tid: CItemPointerData, rec: &CSiftTblRec) {
    *rv = CSiftTblRowVer {
        key: tid_key(tid),
        wbuf: true,
        _pad0: [0; 3],
        xmin: rec.xmin,
        cmin: rec.cmin,
        flags: rec.flags,
        _pad1: [0; 2],
        token: rec.token,
        _pad2: 0,
        tuple: ptr::null_mut(),
    };
}
pub(crate) fn rowver_tuple_rs(
    rel: *mut sift_abi::HostRel,
    rv: &mut CSiftTblRowVer,
    rec: *const CSiftTblRec,
    gen_id: u64,
    tid: CItemPointerData,
) -> Result<(), SiftError> {
    let tup = rec_tuple_rs(rel, rec, gen_id, rv.key)?;
    rv.tuple = tup;
    let relid = tbl_q(Q_REL_OID, rel.cast(), ptr::null(), 0) as u32;
    let mut ip = CItemPointerData::default();
    unsafe {
        sift_key_to_tid(tid_key(tid), &mut ip);
        wr_at(tup, scan_off::HTUP_SELF, ip);
        wr_at(tup, scan_off::HTUP_TABLE_OID, relid);
    }
    Ok(())
}
pub(crate) fn free_row_rs(rv: &mut CSiftTblRowVer) {
    if !rv.tuple.is_null() {
        unsafe { heap_freetuple(rv.tuple) };
        rv.tuple = ptr::null_mut();
    }
}
pub(crate) fn store_tuple_free_rs(
    slot: *mut sift_abi::HostSlot,
    tup: *mut c_void,
) -> Result<(), SiftError> {
    slot_store_tuple_rs(slot, tup)?;
    unsafe { heap_freetuple(tup) };
    Ok(())
}
pub(crate) fn fetch_row_impl(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
    rv: &mut CSiftTblRowVer,
    lazy: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let vb = u64::from(tid.block());
        let off = u32::from(tid.ip_posid);
        if off < 1 || off > SIFT_TBL_MAX_OFF {
            return Ok(false);
        }
        for retry in 0..2 {
            let nwbuf = rd_at::<c_int>(st, rel_off::NWBUF).max(0) as usize;
            let wbuf: *mut CSiftTblSeg = rd_at(st, rel_off::WBUF);
            let segs = if nwbuf > 0 {
                core::slice::from_raw_parts(wbuf, nwbuf)
            } else {
                &[]
            };
            for seg in segs {
                if vb < seg.vbase || vb >= seg.vbase + u64::from(seg.vcap) {
                    continue;
                }
                let blk = wbuf_page_rs(
                    rel,
                    (seg as *const CSiftTblSeg).cast_mut(),
                    (vb - seg.vbase) as u32,
                )?;
                if blk == INVALID_BLOCK_NUMBER {
                    return Ok(false);
                }
                let buf = crate::table::f2::pg::read_locked(rel, blk, BUFFER_LOCK_SHARE)?;
                let got = (|| -> Result<bool, SiftError> {
                    sift_store_check_page(rel, buf, u32::from(SIFT_PT_WBUFDATA), seg.gen_id);
                    let pg = crate::table::f2::pg::buffer_page(buf)?.page as *const c_void;
                    let rec = sift_tbl_page_rec(pg.cast(), seg.gen_id, off).cast::<CSiftTblRec>();
                    if rec.is_null() {
                        return Ok(false);
                    }
                    rowver_init(rv, tid, &*rec);
                    rowver_tuple_rs(rel, rv, rec, seg.gen_id, tid)?;
                    Ok(true)
                })();
                UnlockReleaseBuffer(buf);
                return got;
            }
            let dir: *const c_void = rd_at(st, rel_off::DIR);
            let next_vb: u64 = rd_at(dir, dir_off::META_NEXT_VB);
            let init: bool = rd_at(st, rel_off::INITIALIZED);
            if retry == 0 && (vb >= next_vb || !init) {
                refresh_rs(rel, st)?;
            } else {
                break;
            }
        }
        group_fetch_rs(rel, st, tid, rv, lazy)
    }
}
pub(crate) fn fetch_row_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
    rv: &mut CSiftTblRowVer,
) -> Result<bool, SiftError> {
    fetch_row_impl(rel, st, tid, rv, false)
}
pub(crate) fn fetch_lazy_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
    rv: &mut CSiftTblRowVer,
) -> Result<bool, SiftError> {
    fetch_row_impl(rel, st, tid, rv, true)
}
pub(crate) fn fetch_tuple_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
    rv: &mut CSiftTblRowVer,
) -> Result<(), SiftError> {
    if rv.tuple.is_null() && !fetch_row_impl(rel, st, tid, rv, false)? {
        let rname = unsafe { cstr_str(tbl_q_cstr(Q_REL_NAME, rel.cast(), ptr::null(), 0)) };
        return Err(raise_pg_err(
            TABLE_ERR_SERIALIZATION_FAILURE,
            &format!(
                "could not read the row ({},{}) of \"{rname}\"",
                tid.block(),
                tid.ip_posid
            ),
            None,
            Some("A concurrent merge or defrag replaced the rows it reads: retry the statement."),
        ));
    }
    Ok(())
}
pub(crate) fn slot_locate_rs(
    sl: *mut sift_abi::HostSlot,
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    tid: CItemPointerData,
) -> Result<bool, SiftError> {
    let Some((g, tok, pos)) = group_locate_rs(rel, st, tid)? else {
        return Ok(false);
    };
    slot_store_group_rs(sl, rel, tid, g, tok, pos)?;
    Ok(true)
}
pub(crate) fn read_wbuf_page_copy_rs(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    gen_id: u64,
    dst: *mut u8,
) -> Result<bool, SiftError> {
    unsafe {
        let b = crate::table::f2::pg::read_locked(rel, blk, BUFFER_LOCK_SHARE)?;
        let res = (|| -> Result<bool, SiftError> {
            sift_store_check_page(rel, b, u32::from(SIFT_PT_WBUFDATA), gen_id);
            let pg = crate::table::f2::pg::buffer_page(b)?.page as *const u8;
            ptr::copy_nonoverlapping(pg, dst, BLCKSZ);
            let fl: u16 = rd_at(dst, SIFT_PAGE_DATA_OFFSET + 6);
            Ok((fl & SIFT_TBL_PAGE_OVFDATA) == 0)
        })();
        UnlockReleaseBuffer(b);
        res
    }
}
pub unsafe extern "C" fn sift_tbl_refresh(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) {
    unsafe { tbl_pg_void(rel, || refresh_rs(rel, st)) };
}
pub unsafe extern "C" fn sift_tbl_refresh_full(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
) {
    unsafe { tbl_pg_void(rel, || refresh_full_rs(rel, st)) };
}
pub unsafe extern "C" fn sift_tbl_wbuf_page(
    rel: *mut sift_abi::HostRel,
    seg: *mut CSiftTblSeg,
    idx: u32,
) -> u32 {
    unsafe { tbl_pg_val(rel, || wbuf_page_rs(rel, seg, idx)) }
}
pub unsafe extern "C" fn sift_tbl_nvblocks(rel: *mut sift_abi::HostRel) -> u64 {
    unsafe { tbl_pg_val(rel, || nvblocks_rs(rel)) }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_dml_core_fetch: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    sift_tbl_refresh as *const ::core::ffi::c_void,
    sift_tbl_refresh_full as *const ::core::ffi::c_void,
    sift_tbl_wbuf_page as *const ::core::ffi::c_void,
]);
