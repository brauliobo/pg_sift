use crate::abi::consts::{BUFFER_LOCK_EXCLUSIVE, SIFT_PAGE_DATA_OFFSET, TBL_PAGE_INIT};
use crate::dml::am_slot::{slot_store_group_rs, slot_store_tuple_rs};
use crate::dml::c_prims::{dir_off, rd_at, rel_off, wr_at};
use crate::dml::common::{OVF_PAYLOAD, active_lock_reload_dir, active_unlock};
use crate::dml::core::{
    extend_wbuf_rs, find_open_wbuf, nvblocks_rs, refresh_full_rs, refresh_rs, st_opts, st_wbufs, wbuf_page_rs,
    wbuf_vcap_rs,
};
use crate::dml::gscan_exec::{group_fetch_rs, group_locate_rs};
use crate::dml::heap_tuple::HeapTuple;
use crate::dml::leaf::{
    CSiftTblRec, CSiftTblSeg, SIFT_COL_FORMAT_WIDE_ROWS, SIFT_TBL_MAX_OFF, SIFT_TBL_OPT_WIDE_ROWS,
    SIFT_TBL_OPT_WRITE_BUFFER_LIMIT, SIFT_TBL_PAGE_OVFDATA, tid_key, wbuf_page_id,
};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::store::dir_edit::update_dir;
use crate::store::pages::{f1_pages, read_page};
use crate::table::am::opts::{f1_opt_bool_rs, f1_opt_int_rs};
use crate::table::common::{
    TABLE_ERR_DATA_CORRUPTED, TABLE_ERR_PROGRAM_LIMIT_EXCEEDED, TABLE_ERR_SERIALIZATION_FAILURE, cstr_str,
    raise_pg_err, tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf::{Q_REL_NAME, Q_REL_OID, heap_freetuple, tbl_q, tbl_q_cstr};
use core::ffi::c_void;
use core::ptr;
use sift_abi::bytes::PageBytes;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::pages::PgPages;
use sift_pg_sys::pg::UnlockReleaseBuffer;
use sift_table_f1::relcache::{F1OverflowPlan, overflow_piece, plan_overflow_write};
use sift_table_f1::wbuf::{PageRec, is_overflow_page, page_rec};
pub(crate) fn write_overflow_rs(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTableState,
    gen_id: u64,
    mtup: *mut c_void,
) -> Result<u32, SiftError> {
    unsafe {
        let t_len = tbl_q(crate::table::f2::leaf::Q_WAL_NEWLEN, mtup, ptr::null(), 0) as u32;
        let F1OverflowPlan { npg, wide } = plan_overflow_write(t_len, OVF_PAYLOAD, wbuf_vcap_rs(st));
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
            let res = if need_fmt {
                update_dir(rel, 0, |dir| {
                    dir.generation_mut(gen_id).for_each(|s| s.format = SIFT_COL_FORMAT_WIDE_ROWS as u8);
                })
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
            let next_blk = if i + 1 < blks.len() { blks[i + 1] } else { INVALID_BLOCK_NUMBER };
            let b = crate::table::f2::pg::read_locked(rel, blks[i], BUFFER_LOCK_EXCLUSIVE)?;
            let res = (|| -> Result<(), SiftError> {
                let mut xs = [0u8; 80];
                crate::table::f2::pg::xlog_start(rel, xs.as_mut_ptr().cast())?;
                let p = core::ptr::with_exposed_provenance_mut::<u8>(crate::table::f2::pg::xlog_register(
                    xs.as_mut_ptr().cast(),
                    0,
                    b,
                )? as usize);
                sift_pg_base::guard::copy_opt(
                    mtup.cast::<u8>().add(off as usize),
                    p.cast::<u8>().add(SIFT_PAGE_DATA_OFFSET + TBL_PAGE_INIT as usize),
                    n as usize,
                );
                wr_at::<u32>(p, SIFT_PAGE_DATA_OFFSET + 12, next_blk);
                crate::table::f2::leaf_fast::set_page_used(p.cast(), u64::from(TBL_PAGE_INIT + n))?;
                crate::table::f2::pg::xlog_finish(xs.as_mut_ptr().cast())?;
                Ok(())
            })();
            UnlockReleaseBuffer(b);
            res?;
        }
        Ok(blks[0])
    }
}
/// The tuple of a stored row, which overflow pages of the same write buffer may hold.
pub(crate) fn rec_tuple(
    pages: &PgPages<'_>,
    rec: &PageRec<'_>,
    generation: u64,
    key: u64,
) -> Result<HeapTuple, SiftError> {
    let mut blk = match rec.tuple() {
        Ok(stored) => return HeapTuple::expand(&mut stored.to_vec()),
        Err(first) => first,
    };
    let len = rec.head.len as usize;
    let mut stored = vec![0u8; len];
    let mut got = 0;
    while blk != INVALID_BLOCK_NUMBER && got < len {
        blk = read_page(pages, blk, wbuf_page_id(generation), |page| {
            let (piece, next) = overflow_piece(page, generation)?;
            let n = piece.len().min(len - got);
            stored[got..got + n].copy_from_slice(&piece[..n]);
            got += n;
            Ok(next)
        })?;
    }
    if got != len {
        return Err(raise_pg_err(
            TABLE_ERR_DATA_CORRUPTED,
            &format!("The overflow pages of row {key} hold {got} of {len} bytes."),
            None,
            None,
        ));
    }
    HeapTuple::expand(&mut stored)
}
/// The version of the stored row `tid`, without its tuple.
pub(crate) fn rec_version(tid: CItemPointerData, rec: &CSiftTblRec) -> CSiftTblRowVer {
    CSiftTblRowVer {
        key: tid_key(tid),
        wbuf: true,
        xmin: rec.xmin,
        cmin: rec.cmin,
        flags: rec.flags,
        token: rec.token,
        ..CSiftTblRowVer::default()
    }
}
/// The version of the stored row `tid` with its tuple.
pub(crate) fn rec_row(
    pages: &PgPages<'_>,
    tid: CItemPointerData,
    rec: &PageRec<'_>,
    generation: u64,
) -> Result<CSiftTblRowVer, SiftError> {
    let rv = rec_version(tid, &rec.head);
    let mut tuple = rec_tuple(pages, rec, generation, rv.key)?;
    tuple.place(tid, tbl_q(Q_REL_OID, pages.rel().as_raw().cast(), ptr::null(), 0) as u32);
    Ok(CSiftTblRowVer { tuple: tuple.into_raw().cast(), ..rv })
}
pub(crate) fn free_row_rs(rv: &mut CSiftTblRowVer) {
    if !rv.tuple.is_null() {
        unsafe { heap_freetuple(rv.tuple.cast()) };
        rv.tuple = ptr::null_mut();
    }
}
pub(crate) fn store_tuple_free_rs(slot: *mut sift_abi::HostSlot, tup: *mut c_void) -> Result<(), SiftError> {
    slot_store_tuple_rs(slot, tup)?;
    unsafe { heap_freetuple(tup.cast()) };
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
        if !(1..=SIFT_TBL_MAX_OFF).contains(&u32::from(tid.ip_posid)) {
            return Ok(false);
        }
        let pages = f1_pages(rel);
        for retry in 0..2 {
            if let Some(seg) = st_wbufs(st).iter_mut().find(|seg| seg.holds(vb)) {
                let blk = wbuf_page_rs(&pages, seg, (vb - seg.vbase) as u32)?;
                if blk == INVALID_BLOCK_NUMBER {
                    return Ok(false);
                }
                let generation = seg.gen_id;
                let found = read_page(&pages, blk, wbuf_page_id(generation), |page| {
                    page_rec(page, generation, tid.ip_posid)?
                        .map(|rec| rec_row(&pages, tid, &rec, generation))
                        .transpose()
                })?;
                *rv = found.unwrap_or(*rv);
                return Ok(found.is_some());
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
        let block = tid.block();
        let pos = tid.ip_posid;
        return Err(raise_pg_err(
            TABLE_ERR_SERIALIZATION_FAILURE,
            &format!("could not read the row ({block},{pos}) of \"{rname}\""),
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
/// Copies the data page `blk`; false when it holds the overflow of a row.
pub(crate) fn read_wbuf_page_copy_rs(
    pages: &PgPages<'_>,
    blk: u32,
    generation: u64,
    copy: &mut PageBytes,
) -> Result<bool, SiftError> {
    read_page(pages, blk, wbuf_page_id(generation), |page| {
        copy.copy_from_slice(page);
        Ok(!is_overflow_page(page))
    })
}
pub unsafe extern "C" fn sift_tbl_refresh(rel: *mut sift_abi::HostRel, st: *mut sift_abi::HostTableState) {
    unsafe { tbl_pg_void(rel, || refresh_rs(rel, st)) };
}
pub unsafe extern "C" fn sift_tbl_refresh_full(rel: *mut sift_abi::HostRel, st: *mut sift_abi::HostTableState) {
    unsafe { tbl_pg_void(rel, || refresh_full_rs(rel, st)) };
}
pub unsafe extern "C" fn sift_tbl_wbuf_page(rel: *mut sift_abi::HostRel, seg: *mut CSiftTblSeg, idx: u32) -> u32 {
    unsafe { tbl_pg_val(rel, || wbuf_page_rs(&f1_pages(rel), &mut *seg, idx)) }
}
pub unsafe extern "C" fn sift_tbl_nvblocks(rel: *mut sift_abi::HostRel) -> u64 {
    unsafe { tbl_pg_val(rel, || nvblocks_rs(rel)) }
}
