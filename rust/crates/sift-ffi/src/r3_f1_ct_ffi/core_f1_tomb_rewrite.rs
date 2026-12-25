//! Split companion module for `core_f1_tomb_ops.rs`.

#[allow(unused_imports)]
use super::core_f1_tomb_ext_abi::{
    set_tomb_fmt_cb, sift_tomb_append, sift_tomb_append_many, sift_tomb_edit, sift_tomb_entries,
    sift_tomb_init, sift_tomb_new_segment, sift_tomb_peek_keys, sift_tomb_prepare_update,
    sift_tomb_release_update, sift_tomb_set_chan, sift_tomb_set_format, sift_tomb_set_keys,
    size_of_page_edit, tomb_journal_dir_append, tomb_journal_dir_init_page, tomb_read_page,
    tomb_table_count,
};
#[allow(unused_imports)]
use super::core_f1_tomb_ops::prelude::*;
#[allow(unused_imports)]
use super::core_f1_tomb_ops::{
    CSiftPairJrnlDirPage, CSiftTombAppend, CSiftTombHdr, CSiftTombPage, JournalPageSlot, MinorArg,
    SIFT_F2_FMT_2_4, SIFT_FORMAT_MINOR_PJDIR_CRC, SIFT_PJDIR_MAGIC, SIFT_PJDIR_V2_MAGIC,
    SIFT_PJDIR_V2_VERSION, SIFT_PJDIR_VERSION, SIFT_TBL_SEG_TOMB, SIFT_TOMB_DIR_LANE,
    SIFT_TOMB_HDR_NOKEYS, SIFT_TOMB_HDR_OFF, SIFT_TOMB_HDR_SIZE, SIFT_TOMB_JOURNAL_FIRST,
    SIFT_TOMB_MAGIC, SIFT_TOMB_PAGE_INIT, SiftJournalPages, TombSwap, f1lt_hotm_enter_rs,
    f1lt_hotm_spill_rs, f1lt_jdir_read_page_rs, f1lt_journal_test_note, f1lt_read_tomb_hdr_rs,
    f1lt_read_tomb_page_rs, f1lt_srun_add_rs, f1lt_srun_cur_chunk_rs, f1lt_srun_cur_init_rs,
    f1lt_srun_cur_next_rs, f1lt_srun_cur_peek_rs, f1lt_srun_cur_seek_rs, f1lt_srun_range_rs,
    f1lt_tomb_corrupt_cstr, f1lt_tomb_table_count_rs, jdir_put_summary_rs, jdir_validate_buf_rs,
    jpages_store_rs, pjdir_ents_ptr, pjdir_geom, pjdir_page_ptr, pjdir_query, pjdir_seal,
    stamp_minor_cb, store_meta_minor_rs, store_meta_upgrade_minor_rs, tomb_corrupt_rs,
    tomb_ents_ptr, tomb_hdr_ptr, tomb_jdir_init_page_rs, tomb_page_ptr,
};
#[cfg(feature = "testing")]
#[allow(unused_imports)]
use super::core_f1_tomb_ops::{J_PAGES_READ, J_PAGES_SKIPPED, J_RECORDS_READ};

fn read_jdir_locked(
    rel: *mut c_void,
    blk: u32,
    generation: u64,
    err: *mut SiftErrBuf,
) -> Result<(i32, *mut u8), SiftStatus> {
    let (b, p) = crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
        rel,
        blk,
        PG_BUF_EXCL,
        SIFT_PT_WBUFDATA,
        generation,
        err,
    )?;
    let st = jdir_validate_buf_rs(rel, b, generation, blk, err);
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(b) };
        return Err(st);
    }
    Ok((b, p))
}

fn prepare_pjdir_v2(rel: *mut c_void, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut qa = SiftF1PgArgs::default();
    pg_query(3, &mut qa);
    if qa.n[0] >= u32::from(SIFT_F2_FMT_2_4) {
        let st = store_meta_upgrade_minor_rs(rel, SIFT_FORMAT_MINOR_PJDIR_CRC, err);
        if !st.is_ok() {
            return Err(st);
        }
    }
    let mut minor = 0u16;
    let st = store_meta_minor_rs(rel, &mut minor, err);
    if !st.is_ok() {
        return Err(st);
    }
    Ok(minor >= SIFT_FORMAT_MINOR_PJDIR_CRC)
}

pub(super) fn tomb_jdir_append_rs(
    rel: *mut c_void,
    log: *mut CSiftTombLog,
    generation: u64,
    header_blk: u32,
    sum: &CPairJournalPageSummaryV1,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    visit_phase(5);
    let (mut hb, mut hp) = match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
        rel,
        header_blk,
        PG_BUF_EXCL,
        SIFT_PT_WBUFHEADER,
        generation,
        err,
    ) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let used = buf_page_info(hb).used as usize;
    // SAFETY: `hp` is checked WBUFHEADER.
    let lineage = unsafe { (*tomb_hdr_ptr(hp)).keys.lineage };
    if used < SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE || lineage == 0 {
        unsafe { UnlockReleaseBuffer(hb) };
        return SiftStatus::Ok;
    }
    let dt = unsafe { (*lane_hdr_ptr(hp)).lanes[SIFT_TOMB_DIR_LANE].tail };
    if dt != INVALID_BLOCK_NUMBER {
        let (db, dbp) = match read_jdir_locked(rel, dt, generation, err) {
            Ok(v) => v,
            Err(st) => {
                unsafe { UnlockReleaseBuffer(hb) };
                return st;
            }
        };
        let (v2, _, cap) = pjdir_query(dbp);
        let nrecs = unsafe { (*lane_head_ptr(dbp)).nrecs };
        if nrecs < cap {
            unsafe { UnlockReleaseBuffer(hb) };
            let st = crate::r3_f1_ct_ffi::f1_host::xlog_edit_one(rel, db, 0, err, |dp| {
                jdir_put_summary_rs(dp, v2, nrecs, sum);
            });
            unsafe { UnlockReleaseBuffer(db) };
            if !st.is_ok() {
                return st;
            }
            return jpages_store_rs(log, generation, sum, err);
        }
        unsafe { UnlockReleaseBuffer(db) };
    }
    unsafe { UnlockReleaseBuffer(hb) };

    let v2 = match prepare_pjdir_v2(rel, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut ndb = INVALID_BUFFER;
    let st =
        unsafe { sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA as u16, generation, &mut ndb, err) };
    if !st.is_ok() {
        return st;
    }
    let st = match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
        rel,
        header_blk,
        PG_BUF_EXCL,
        SIFT_PT_WBUFHEADER,
        generation,
        err,
    ) {
        Ok((b, p)) => {
            hb = b;
            hp = p;
            SiftStatus::Ok
        }
        Err(st) => {
            unsafe { UnlockReleaseBuffer(ndb) };
            st
        }
    };
    if !st.is_ok() {
        return st;
    }
    let dt2 = unsafe { (*lane_hdr_ptr(hp)).lanes[SIFT_TOMB_DIR_LANE].tail };
    let mut ob = INVALID_BUFFER;
    if dt2 != INVALID_BLOCK_NUMBER {
        match read_jdir_locked(rel, dt2, generation, err) {
            Ok((b, _)) => ob = b,
            Err(st) => {
                unsafe {
                    UnlockReleaseBuffer(hb);
                    UnlockReleaseBuffer(ndb);
                }
                return st;
            }
        }
    }
    let bufs = [ndb, hb, ob];
    let mut xs = CSiftXlog::default();
    let mut ps = [ptr::null_mut(); 3];
    let mut st = xlog_start(rel, &mut xs, err);
    for (k, &b) in bufs.iter().enumerate() {
        if st.is_ok() && b != INVALID_BUFFER {
            st = xlog_register(&mut xs, b, 0, &mut ps[k], err);
        }
    }
    let [np, hwp, owp] = ps;
    if st.is_ok() {
        let ndb_blk = buf_page_info(ndb).blk;
        tomb_jdir_init_page_rs(np, v2);
        jdir_put_summary_rs(np, v2, 0, sum);
        unsafe {
            if !owp.is_null() {
                (*lane_head_ptr(owp)).next = ndb_blk;
            }
            let hd = &mut *lane_hdr_ptr(hwp);
            if hd.lanes[SIFT_TOMB_DIR_LANE].head == INVALID_BLOCK_NUMBER {
                hd.lanes[SIFT_TOMB_DIR_LANE].head = ndb_blk;
            }
            hd.lanes[SIFT_TOMB_DIR_LANE].tail = ndb_blk;
            hd.lanes[SIFT_TOMB_DIR_LANE].npages += 1;
        }
        st = xlog_finish(&mut xs, err);
    }
    unsafe {
        if ob != INVALID_BUFFER {
            UnlockReleaseBuffer(ob);
        }
        UnlockReleaseBuffer(hb);
        UnlockReleaseBuffer(ndb);
    }
    if !st.is_ok() {
        return st;
    }
    jpages_store_rs(log, generation, sum, err)
}

pub(super) fn tomb_lock_seg_rs(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    seg_out: &mut CSiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::r3_core_ffi::st_try!(lock_page(rel, SIFT_TOMB_LOCK_BLKNO, false, err));
    // SAFETY: `t` is valid.
    let (dir, cxt) = unsafe { ((*t).dir, (*t).cxt) };
    let st = dir_reload_rs(rel, dir, cxt, err);
    if !st.is_ok() {
        unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
        return st;
    }
    // SAFETY: `*dir` is valid after reload.
    let ep = unsafe { sift_tomb_find_seg(*dir) };
    if ep.is_null() {
        unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
        return tomb_corrupt_rs(rel, "There is no tombstone segment.", err);
    }
    // SAFETY: `ep` is non-null.
    *seg_out = unsafe { *ep };
    SiftStatus::Ok
}

pub(super) unsafe fn tomb_prep_rs(
    rel: *mut c_void,
    log: *mut CSiftTombLog,
    e: &CSiftSegEntry,
    mut tail: u32,
    ents: *const CSiftTomb,
    n: c_int,
    ap_out: &mut CSiftTombAppend,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if tail == INVALID_BLOCK_NUMBER {
        let mut h = CSiftWbufHeaderData::default();
        crate::r3_core_ffi::st_try!(lane_read_header_rs(rel, e, &mut h, err));
        tail = h.lanes[0].tail;
    }
    let mut lane = 0i32;
    let mut tail_buf = INVALID_BUFFER;
    let st =
        unsafe { lane_lock_tail_rs(rel, e.generation, &tail, 1, &mut lane, &mut tail_buf, err) };
    if !st.is_ok() {
        return st;
    }
    if tail_buf == INVALID_BUFFER {
        return tomb_corrupt_rs(rel, "The tombstone segment is sealed.", err);
    }
    let tp = buf_page_info(tail_buf).page;
    let used = unsafe { (*tomb_page_ptr(tp)).nent };
    if used as usize > SIFT_TOMB_CAP {
        let blk = buf_page_info(tail_buf).blk;
        unsafe { UnlockReleaseBuffer(tail_buf) };
        let msg = format!("Tombstone page {blk} lists {used} entries, {SIFT_TOMB_CAP} fit.");
        return tomb_corrupt_rs(rel, &msg, err);
    }
    let mut count = unsafe {
        sift_rs_f1_tomb_fit_whole(
            ents,
            n,
            (SIFT_TOMB_CAP as u32 - used) as c_int,
            sift_dv_slots_of,
        )
    };
    if count == 0 {
        let first_kind = unsafe { (*ents).kind };
        let sd = log.is_null()
            || unsafe { (*log).keys.lineage != 0 }
            || first_kind >= SIFT_TOMB_JOURNAL_FIRST;
        let mut sum = CPairJournalPageSummaryV1::default();
        if sd {
            let cur_blk = buf_page_info(tail_buf).blk;
            let cp = buf_page_info(tail_buf).page;
            sum = unsafe {
                tomb_journal_make_summary(
                    cur_blk,
                    INVALID_BLOCK_NUMBER,
                    tomb_ents_ptr(cp),
                    (*tomb_page_ptr(cp)).nent,
                )
            };
        }
        let mut cr = false;
        let mut new_buf = INVALID_BUFFER;
        crate::r3_core_ffi::st_try!(unsafe {
            lane_grow_rs(
                rel,
                e.generation,
                e.header_blk,
                lane,
                tail_buf,
                SIFT_TOMB_PAGE_INIT,
                u32::MAX,
                ptr::null(),
                ptr::null_mut(),
                &mut cr,
                &mut new_buf,
                err,
            )
        });
        tail_buf = new_buf;
        if sd {
            sum.next = buf_page_info(tail_buf).blk;
            let st = tomb_jdir_append_rs(rel, log, e.generation, e.header_blk, &sum, err);
            if !st.is_ok() {
                unsafe { UnlockReleaseBuffer(tail_buf) };
                return st;
            }
        }
        count =
            unsafe { sift_rs_f1_tomb_fit_whole(ents, n, SIFT_TOMB_CAP as c_int, sift_dv_slots_of) };
    }
    let mut head_buf = INVALID_BUFFER;
    let mut _hp = ptr::null_mut();
    let st = lane_read_locked_rs(
        rel,
        e.header_blk,
        PG_BUF_EXCL as i32,
        &mut head_buf,
        &mut _hp,
        err,
    );
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(tail_buf) };
        return st;
    }
    let st = check_page_rs(rel, head_buf, SIFT_PT_WBUFHEADER, e.generation, err);
    if !st.is_ok() {
        unsafe {
            UnlockReleaseBuffer(head_buf);
            UnlockReleaseBuffer(tail_buf);
        }
        return st;
    }
    *ap_out = CSiftTombAppend {
        head: head_buf,
        tail: tail_buf,
        count,
    };
    SiftStatus::Ok
}

pub(super) unsafe fn tomb_append_seg_rs(
    rel: *mut c_void,
    log: *mut CSiftTombLog,
    e: &CSiftSegEntry,
    mut tail: u32,
    mut ents: *const CSiftTomb,
    mut n: c_int,
    tail_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    while n > 0 {
        let mut ap = CSiftTombAppend {
            head: INVALID_BUFFER,
            tail: INVALID_BUFFER,
            count: 0,
        };
        crate::r3_core_ffi::st_try!(unsafe {
            tomb_prep_rs(rel, log, e, tail, ents, n, &mut ap, err)
        });
        let mut a = SiftF1PgArgs::default();
        a.p[0] = rel;
        a.p[1] = ptr::from_mut(&mut ap).cast();
        a.p[2] = ents.cast_mut().cast();
        a.n[0] = 10;
        let st = pg_op(4, &mut a, err);
        tail = buf_page_info(ap.tail).blk;
        unsafe {
            UnlockReleaseBuffer(ap.head);
            UnlockReleaseBuffer(ap.tail);
        }
        if !st.is_ok() {
            return st;
        }
        // SAFETY: `ap.count <= n`.
        ents = unsafe { ents.add(ap.count as usize) };
        n -= ap.count;
    }
    *tail_out = tail;
    SiftStatus::Ok
}

/* ---- Rewrite helpers called by `core_tomb_write.rs` ---- */

pub(crate) unsafe fn f1tw_prepare_dv2_rs(
    rel: *mut c_void,
    has_lineage: bool,
    out_dv2: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_dv2 = false };
    if has_lineage {
        match prepare_pjdir_v2(rel, err) {
            Ok(v) => unsafe { *out_dv2 = v },
            Err(st) => return st,
        }
    }
    #[cfg(feature = "testing")]
    {
        let mut ta = SiftF1PgArgs::default();
        ta.n[0] = 2;
        ta.n[1] = 0;
        crate::r3_core_ffi::st_try!(pg_op(16, &mut ta, err));
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn f1tw_rewrite_alloc_hdr_rs(
    rel: *mut c_void,
    generation: u64,
    s: *mut CRewriteState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls Rust `sift_rs_f1_alloc_page` directly.
    unsafe {
        sift_rs_f1_alloc_page(
            rel,
            SIFT_PT_WBUFHEADER as u16,
            generation,
            &raw mut (*s).hb,
            err,
        )
    }
}

pub(crate) unsafe fn f1tw_rewrite_keep_rs(
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    ent: *mut CSiftTomb,
    nrec: u32,
    arg: *mut c_void,
    out_keep: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF1PgArgs::default();
    a.n[0] = 8;
    a.n[1] = nrec;
    a.p[0] = keep as *mut c_void;
    a.p[1] = keep_dv.map_or(ptr::null_mut(), |f| f as *mut c_void);
    a.p[2] = ent.cast();
    a.p[3] = arg;
    let st = pg_op(12, &mut a, err);
    if st.is_ok() {
        unsafe { *out_keep = a.b[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1tw_rewrite_flush_page_rs(
    rel: *mut c_void,
    generation: u64,
    has_lineage: bool,
    dv2: bool,
    ents: *const CSiftTomb,
    nent: u32,
    s_ptr: *mut CRewriteState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr };
    let mut nb = INVALID_BUFFER;
    let st =
        unsafe { sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA as u16, generation, &mut nb, err) };
    if !st.is_ok() {
        return st;
    }
    let nb_blk = buf_page_info(nb).blk;
    let mut xs = CSiftXlog::default();
    let mut pp = ptr::null_mut();
    let mut npg = ptr::null_mut();
    let mut st = xlog_start(rel, &mut xs, err);
    if st.is_ok() && s.prev != INVALID_BUFFER {
        st = xlog_register(&mut xs, s.prev, 0, &mut pp, err);
    }
    if st.is_ok() {
        st = xlog_register(&mut xs, nb, 0, &mut npg, err);
    }
    if st.is_ok() {
        unsafe {
            sift_lane_init_page(npg, SIFT_TOMB_PAGE_INIT);
            let tp = &mut *tomb_page_ptr(npg);
            if nent > 0 {
                ptr::copy_nonoverlapping(ents, tomb_ents_ptr(npg), nent as usize);
                tp.nent = nent;
            }
            page_set_used(
                npg,
                (SIFT_TOMB_PAGE_INIT + tp.nent as usize * size_of::<CSiftTomb>()) as u32,
            );
            if !pp.is_null() {
                (*tomb_page_ptr(pp)).next = nb_blk;
            }
        }
        st = xlog_finish(&mut xs, err);
    }
    if !st.is_ok() {
        unsafe { UnlockReleaseBuffer(nb) };
        return st;
    }
    if s.prev != INVALID_BUFFER {
        if has_lineage {
            let prev_blk = buf_page_info(s.prev).blk;
            let prevp = buf_page_info(s.prev).page;
            let sum = unsafe {
                tomb_journal_make_summary(
                    prev_blk,
                    nb_blk,
                    tomb_ents_ptr(prevp),
                    (*tomb_page_ptr(prevp)).nent,
                )
            };
            visit_phase(6);
            let fits_cur = if s.dbuf != INVALID_BUFFER {
                let dp = buf_page_info(s.dbuf).page;
                let (_, _, cap) = pjdir_query(dp);
                unsafe { (*lane_head_ptr(dp)).nrecs < cap }
            } else {
                false
            };
            if fits_cur {
                let (v2, _, _) = pjdir_query(buf_page_info(s.dbuf).page);
                let mut x2 = CSiftXlog::default();
                let mut dp = ptr::null_mut();
                let mut st = xlog_start(rel, &mut x2, err);
                if st.is_ok() {
                    st = xlog_register(&mut x2, s.dbuf, 0, &mut dp, err);
                }
                if st.is_ok() {
                    let nr = unsafe { (*lane_head_ptr(dp)).nrecs };
                    jdir_put_summary_rs(dp, v2, nr, &sum);
                    st = xlog_finish(&mut x2, err);
                }
                if !st.is_ok() {
                    unsafe { UnlockReleaseBuffer(nb) };
                    return st;
                }
            } else {
                let mut ndb = INVALID_BUFFER;
                let st = unsafe {
                    sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA as u16, generation, &mut ndb, err)
                };
                if !st.is_ok() {
                    unsafe { UnlockReleaseBuffer(nb) };
                    return st;
                }
                let ndb_blk = buf_page_info(ndb).blk;
                let st = crate::r3_f1_ct_ffi::f1_host::xlog_edit_two(
                    rel,
                    ndb,
                    s.dbuf,
                    err,
                    |p2, op2| {
                        tomb_jdir_init_page_rs(p2, dv2);
                        jdir_put_summary_rs(p2, dv2, 0, &sum);
                        if !op2.is_null() {
                            unsafe { (*lane_head_ptr(op2)).next = ndb_blk };
                        }
                    },
                );
                if !st.is_ok() {
                    unsafe {
                        UnlockReleaseBuffer(ndb);
                        UnlockReleaseBuffer(nb);
                    }
                    return st;
                }
                if s.dbuf != INVALID_BUFFER {
                    unsafe { UnlockReleaseBuffer(s.dbuf) };
                } else {
                    s.dh = ndb_blk;
                }
                s.dt = ndb_blk;
                s.dnp += 1;
                s.dbuf = ndb;
            }
        }
        unsafe { UnlockReleaseBuffer(s.prev) };
    } else {
        s.head = nb_blk;
    }
    s.prev = nb;
    s.np += 1;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1tw_rewrite_finish_hdr_rs(
    rel: *mut c_void,
    t: *const CSiftTombLog,
    old: *const CSiftSegEntry,
    generation: u64,
    kept: u64,
    s_ptr: *mut CRewriteState,
    fresh_out: *mut CSiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr };
    if s.prev == INVALID_BUFFER {
        let mut pbuf = INVALID_BUFFER;
        crate::r3_core_ffi::st_try!(unsafe {
            sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA as u16, generation, &mut pbuf, err)
        });
        s.prev = pbuf;
        s.head = buf_page_info(pbuf).blk;
        let mut xe = CSiftXlog::default();
        let mut pg = ptr::null_mut();
        let mut st = xlog_start(rel, &mut xe, err);
        if st.is_ok() {
            st = xlog_register(&mut xe, s.prev, 0, &mut pg, err);
        }
        if st.is_ok() {
            unsafe { sift_lane_init_page(pg, SIFT_TOMB_PAGE_INIT) };
            st = xlog_finish(&mut xe, err);
        }
        if !st.is_ok() {
            return st;
        }
        s.np = 1;
    }
    let last = buf_page_info(s.prev).blk;
    unsafe { UnlockReleaseBuffer(s.prev) };
    s.prev = INVALID_BUFFER;
    if s.dbuf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(s.dbuf) };
        s.dbuf = INVALID_BUFFER;
    }
    let mut xs = CSiftXlog::default();
    let mut hp = ptr::null_mut();
    let mut st = xlog_start(rel, &mut xs, err);
    if st.is_ok() {
        st = xlog_register(&mut xs, s.hb, 0, &mut hp, err);
    }
    if st.is_ok() {
        unsafe {
            sift_lane_init_header(hp, generation, s.head, 1);
            let lh = &mut *lane_hdr_ptr(hp);
            lh.lanes[0].tail = last;
            lh.lanes[0].npages = s.np;
            lh.lanes[SIFT_TOMB_DIR_LANE] = CSiftLaneData {
                head: s.dh,
                tail: s.dt,
                npages: s.dnp,
            };
            let th = &mut *tomb_hdr_ptr(hp);
            th.magic = SIFT_TOMB_MAGIC;
            th.nentries = kept;
            th.chan = (*t).chan;
            th.keys = (*t).keys;
            page_set_used(hp, (SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE) as u32);
        }
        st = xlog_finish(&mut xs, err);
    }
    let hb_blk = buf_page_info(s.hb).blk;
    unsafe { UnlockReleaseBuffer(s.hb) };
    s.hb = INVALID_BUFFER;
    if !st.is_ok() {
        return st;
    }
    unsafe {
        let o = &*old;
        *fresh_out = CSiftSegEntry {
            generation,
            kind: o.kind,
            format: o.format,
            flags: o.flags,
            header_blk: hb_blk,
            ..CSiftSegEntry::default()
        };
    }
    SiftStatus::Ok
}

pub(super) unsafe extern "C" fn swap_tomb_cb(
    _m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    a: *mut c_void,
) {
    unsafe {
        let s = &*(a.cast::<TombSwap>());
        let nsegs = ptr::read_unaligned(d.cast::<u8>().add(4).cast::<u16>()) as usize;
        let segs = d.cast::<u8>().add(8).cast::<CSiftSegEntry>();
        for i in 0..nsegs {
            if (*segs.add(i)).generation == s.old_gen {
                *segs.add(i) = s.fresh;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1tw_rewrite_drain_and_publish_rs(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    old: *const CSiftSegEntry,
    fresh: *const CSiftSegEntry,
    built: *const CSiftExtent,
    nbuilt: c_int,
    kept_before: u64,
    kept_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *kept_out = kept_before };
    #[cfg(feature = "testing")]
    let hold_start = unsafe { crate::r3_f1_ct_ffi::f1_host::GetCurrentTimestamp() };
    let (old_seg, fresh_seg, known, init_from) = unsafe { (*old, *fresh, (*t).last, (*t).lastcnt) };
    let mut sw = TombSwap {
        old_gen: old_seg.generation,
        fresh: fresh_seg,
    };
    let mut tb = known;
    let mut from = init_from;
    if tb == INVALID_BLOCK_NUMBER {
        let mut hdr2 = CSiftWbufHeaderData::default();
        crate::r3_core_ffi::st_try!(lane_read_header_rs(rel, &old_seg, &mut hdr2, err));
        tb = hdr2.lanes[0].head;
        from = 0;
    }
    let mut ttail = INVALID_BLOCK_NUMBER;
    let mut vis = 0u32;
    let mut ntail = 0u32;
    let mut text = Vec::<CSiftExtent>::with_capacity(64);
    let mut pg_buf = [CSiftTomb::default(); SIFT_TOMB_CAP];
    while tb != INVALID_BLOCK_NUMBER {
        let (b, p) = match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
            rel,
            tb,
            PG_BUF_SHARE,
            SIFT_PT_WBUFDATA,
            old_seg.generation,
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let tp = unsafe { *tomb_page_ptr(p) };
        if tp.nent as usize > SIFT_TOMB_CAP || from > tp.nent {
            unsafe { UnlockReleaseBuffer(b) };
            let msg = format!(
                "Tombstone page {tb} lists {} entries, {SIFT_TOMB_CAP} fit.",
                tp.nent
            );
            return tomb_corrupt_rs(rel, &msg, err);
        }
        vis += 1;
        crate::r3_core_ffi::st_try!(crate::r3_f1_ct_ffi::f1_host::check_page_loop_bound(
            rel,
            vis,
            b,
            "The tombstone pages form a loop.",
            err,
        ));
        if tb != known {
            text.push(CSiftExtent {
                start: tb,
                nblocks: 1,
            });
        }
        let m = (tp.nent - from) as usize;
        if m > 0 {
            unsafe {
                ptr::copy_nonoverlapping(
                    tomb_ents_ptr(p).add(from as usize),
                    pg_buf.as_mut_ptr(),
                    m,
                )
            };
        }
        tb = tp.next;
        unsafe { UnlockReleaseBuffer(b) };
        crate::r3_core_ffi::st_try!(unsafe {
            tomb_append_seg_rs(
                rel,
                ptr::null_mut(),
                &sw.fresh,
                ttail,
                pg_buf.as_ptr(),
                m as c_int,
                &mut ttail,
                err,
            )
        });
        ntail += m as u32;
        from = 0;
    }
    visit_phase(7);
    let mut hdr2 = CSiftWbufHeaderData::default();
    crate::r3_core_ffi::st_try!(lane_read_header_rs(rel, &old_seg, &mut hdr2, err));
    let mut db2 = hdr2.lanes[SIFT_TOMB_DIR_LANE].head;
    if db2 != INVALID_BLOCK_NUMBER {
        let cap2 = text.len() + hdr2.lanes[SIFT_TOMB_DIR_LANE].npages as usize;
        let mut dv = 0u32;
        while db2 != INVALID_BLOCK_NUMBER {
            let (b, p) = match crate::r3_f1_ct_ffi::f1_host::read_checked_buf(
                rel,
                db2,
                PG_BUF_SHARE,
                SIFT_PT_WBUFDATA,
                old_seg.generation,
                err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            dv += 1;
            crate::r3_core_ffi::st_try!(crate::r3_f1_ct_ffi::f1_host::check_page_loop_bound(
                rel,
                dv,
                b,
                "The pair journal directory pages form a loop.",
                err,
            ));
            if text.len() >= cap2 {
                unsafe { UnlockReleaseBuffer(b) };
                return tomb_corrupt_rs(
                    rel,
                    "Pair journal directory page count exceeds its header.",
                    err,
                );
            }
            text.push(CSiftExtent {
                start: db2,
                nblocks: 1,
            });
            db2 = unsafe { (*lane_head_ptr(p)).next };
            unsafe { UnlockReleaseBuffer(b) };
        }
    }
    let final_kept = kept_before + u64::from(ntail);
    unsafe { *kept_out = final_kept };
    let mut relext = Vec::with_capacity(nbuilt.max(0) as usize + text.len());
    if nbuilt > 0 && !built.is_null() {
        relext.extend_from_slice(unsafe { core::slice::from_raw_parts(built, nbuilt as usize) });
    }
    relext.extend_from_slice(&text);
    let chg = CSiftDirChange {
        fn_cb: Some(swap_tomb_cb),
        arg: ptr::from_mut(&mut sw).cast(),
        release: relext.as_ptr(),
        nrelease: relext.len() as c_int,
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    crate::r3_core_ffi::st_try!(dir_update_rs(rel, &chg, err));
    unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, true);
    #[cfg(feature = "testing")]
    {
        let elapsed = unsafe { crate::r3_f1_ct_ffi::f1_host::GetCurrentTimestamp() } - hold_start;
        let mut la = SiftF1PgArgs::default();
        la.n[0] = 3;
        la.i[0] = elapsed;
        la.n[1] = ntail;
        la.u[0] = final_kept;
        let _ = pg_op(16, &mut la, err);
        let mut wa = SiftF1PgArgs::default();
        wa.n[0] = 2;
        wa.n[1] = 1;
        crate::r3_core_ffi::st_try!(pg_op(16, &mut wa, err));
    }
    SiftStatus::Ok
}

/* ---- Direct C-ABI exports (`core/f1/tomb/{tomb,int}.h`) ---- */
