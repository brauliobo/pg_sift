#[cfg(feature = "testing")]
use crate::store::host::StoreGate;
use crate::store::host::{InspectLimits, StoreCallback, StoreWal};
use crate::tomb::ops::prelude::*;
use crate::tomb::ops::{
    CSiftTombAppend, SIFT_F2_FMT_2_4, SIFT_FORMAT_MINOR_PJDIR_CRC, SIFT_TOMB_DIR_LANE,
    SIFT_TOMB_HDR_OFF, SIFT_TOMB_HDR_SIZE, SIFT_TOMB_JOURNAL_FIRST, SIFT_TOMB_MAGIC,
    SIFT_TOMB_PAGE_INIT, TombSwap, jdir_put_summary_rs, jdir_validate_buf_rs, jpages_store_rs,
    pjdir_query, read_tomb_head, store_meta_minor_rs, store_meta_upgrade_minor_rs, tomb_corrupt_rs,
    tomb_ents_ptr, tomb_hdr_ptr, tomb_jdir_init_page_rs, tomb_page_ptr,
};
use sift_pg_base::pg_leaf;
fn read_jdir_locked(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    generation: u64,
    err: &mut SiftErrBuf,
) -> Result<(i32, *mut u8), SiftStatus> {
    let (b, p) = crate::store::host::read_checked_buf(
        rel,
        blk,
        PG_BUF_EXCL,
        SIFT_PT_WBUFDATA as u32,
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
fn prepare_pjdir_v2(rel: *mut sift_abi::HostRel, err: &mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut qa = InspectLimits::default();
    unsafe { qa.read() };
    if qa.n0 >= u32::from(SIFT_F2_FMT_2_4) {
        let st = store_meta_upgrade_minor_rs(rel, SIFT_FORMAT_MINOR_PJDIR_CRC, err);
        st.into_result()?;
    }
    let mut minor = 0u16;
    let st = store_meta_minor_rs(rel, &mut minor, err);
    st.into_result()?;
    Ok(minor >= SIFT_FORMAT_MINOR_PJDIR_CRC)
}
pub(crate) fn tomb_jdir_append_rs(
    rel: *mut sift_abi::HostRel,
    log: *mut CSiftTombLog,
    generation: u64,
    header_blk: u32,
    sum: &CPairJournalPageSummaryV1,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    visit_phase(5);
    let (mut hb, mut hp) = sift_pg_base::try_status!(
        value,
        read_tomb_head(rel, header_blk, PG_BUF_EXCL, generation, err)
    );
    let used = buf_page_info(hb).used as usize;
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
            let st = crate::store::host::xlog_edit_one(rel, db, 0, err, |dp| {
                jdir_put_summary_rs(dp, v2, nrecs, sum);
            });
            unsafe { UnlockReleaseBuffer(db) };
            sift_pg_base::try_status!(st);
            return jpages_store_rs(log, generation, sum, err);
        }
        unsafe { UnlockReleaseBuffer(db) };
    }
    unsafe { UnlockReleaseBuffer(hb) };
    let v2 = sift_pg_base::try_status!(value, prepare_pjdir_v2(rel, err));
    let mut ndb = INVALID_BUFFER;
    crate::try_status!(unsafe {
        sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA, generation, &mut ndb, err)
    });
    let st = match read_tomb_head(rel, header_blk, PG_BUF_EXCL, generation, err) {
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
    sift_pg_base::try_status!(st);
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
pub(crate) fn tomb_lock_seg_rs(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    seg_out: &mut CSiftSegEntry,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(lock_page(rel, SIFT_TOMB_LOCK_BLKNO, false, err));
        let (dir, cxt) = ((*t).dir, (*t).cxt);
        let st = dir_reload_rs(rel, dir, cxt, err);
        if !st.is_ok() {
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            return st;
        }
        let ep = sift_tomb_find_seg((*dir).cast());
        if ep.is_null() {
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            return tomb_corrupt_rs(rel, "There is no tombstone segment.", err);
        }
        *seg_out = *ep;
        SiftStatus::Ok
    }
}
pub(crate) struct TombPrepRsArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) log: *mut CSiftTombLog,
    pub(crate) e: &'a0 CSiftSegEntry,
    pub(crate) tail: u32,
    pub(crate) ents: *const CSiftTomb,
    pub(crate) n: c_int,
    pub(crate) ap_out: &'a1 mut CSiftTombAppend,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn tomb_prep_rs(
    TombPrepRsArgs {
        rel,
        log,
        e,
        mut tail,
        ents,
        n,
        ap_out,
        err,
    }: TombPrepRsArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if tail == INVALID_BLOCK_NUMBER {
            let mut h = CSiftWbufHeaderData::default();
            crate::try_status!(lane_read_header_rs(rel, e, &mut h, err));
            tail = h.lanes[0].tail;
        }
        let mut lane = 0i32;
        let mut tail_buf = INVALID_BUFFER;
        let st = lane_lock_tail_rs(rel, e.generation, &tail, 1, &mut lane, &mut tail_buf, err);
        sift_pg_base::try_status!(st);
        if tail_buf == INVALID_BUFFER {
            return tomb_corrupt_rs(rel, "The tombstone segment is sealed.", err);
        }
        let tp = buf_page_info(tail_buf).page;
        let used = (*tomb_page_ptr(tp)).nent;
        if used as usize > SIFT_TOMB_CAP {
            let blk = buf_page_info(tail_buf).blk;
            UnlockReleaseBuffer(tail_buf);
            let msg = format!("Tombstone page {blk} lists {used} entries, {SIFT_TOMB_CAP} fit.");
            return tomb_corrupt_rs(rel, &msg, err);
        }
        let mut count = sift_rs_f1_tomb_fit_whole(
            ents,
            n,
            (SIFT_TOMB_CAP as u32 - used) as i32,
            sift_dv_slots_of,
        );
        if count == 0 {
            let first_kind = (*ents).kind;
            let sd =
                log.is_null() || (*log).keys.lineage != 0 || first_kind >= SIFT_TOMB_JOURNAL_FIRST;
            let mut sum = CPairJournalPageSummaryV1::default();
            if sd {
                let cur_blk = buf_page_info(tail_buf).blk;
                let cp = buf_page_info(tail_buf).page;
                sum = tomb_journal_make_summary(
                    cur_blk,
                    INVALID_BLOCK_NUMBER,
                    tomb_ents_ptr(cp),
                    (*tomb_page_ptr(cp)).nent,
                );
            }
            let mut cr = false;
            let mut new_buf = INVALID_BUFFER;
            crate::try_status!(lane_grow_rs(LaneGrowRsArgs {
                index: rel,
                generation: e.generation,
                hdr_blk: e.header_blk,
                lane,
                cur: tail_buf,
                hdrsize: SIFT_TOMB_PAGE_INIT,
                limit: u32::MAX,
                fill: ptr::null(),
                arg: ptr::null_mut(),
                crossed: &mut cr,
                nb_out: &mut new_buf,
                err
            }));
            tail_buf = new_buf;
            if sd {
                sum.next = buf_page_info(tail_buf).blk;
                let st = tomb_jdir_append_rs(rel, log, e.generation, e.header_blk, &sum, err);
                if !st.is_ok() {
                    UnlockReleaseBuffer(tail_buf);
                    return st;
                }
            }
            count = sift_rs_f1_tomb_fit_whole(ents, n, SIFT_TOMB_CAP as i32, sift_dv_slots_of);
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
            UnlockReleaseBuffer(tail_buf);
            return st;
        }
        let st = check_page_rs(rel, head_buf, SIFT_PT_WBUFHEADER, e.generation, err);
        if !st.is_ok() {
            UnlockReleaseBuffer(head_buf);
            UnlockReleaseBuffer(tail_buf);
            return st;
        }
        *ap_out = CSiftTombAppend {
            head: head_buf,
            tail: tail_buf,
            count,
        };
        SiftStatus::Ok
    }
}
pub(crate) struct TombAppendSegRsArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) log: *mut CSiftTombLog,
    pub(crate) e: &'a0 CSiftSegEntry,
    pub(crate) tail: u32,
    pub(crate) ents: *const CSiftTomb,
    pub(crate) n: c_int,
    pub(crate) tail_out: &'a1 mut u32,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn tomb_append_seg_rs(
    TombAppendSegRsArgs {
        rel,
        log,
        e,
        mut tail,
        mut ents,
        mut n,
        tail_out,
        err,
    }: TombAppendSegRsArgs<'_, '_, '_>,
) -> SiftStatus {
    while n > 0 {
        let mut ap = CSiftTombAppend {
            head: INVALID_BUFFER,
            tail: INVALID_BUFFER,
            count: 0,
        };
        crate::try_status!(unsafe {
            tomb_prep_rs(TombPrepRsArgs {
                rel,
                log,
                e,
                tail,
                ents,
                n,
                ap_out: &mut ap,
                err,
            })
        });
        let mut a =
            pg_leaf!(StoreWal; p0: rel, p1: ptr::from_mut(&mut ap), p2: ents.cast_mut(), n0: 10);
        let st = unsafe { a.call(err) };
        tail = buf_page_info(ap.tail).blk;
        unsafe {
            UnlockReleaseBuffer(ap.head);
            UnlockReleaseBuffer(ap.tail);
        }
        sift_pg_base::try_status!(st);
        ents = unsafe { ents.add(ap.count as usize) };
        n -= ap.count;
    }
    *tail_out = tail;
    SiftStatus::Ok
}
/* ---- Rewrite helpers called by `core_tomb_write.rs` ---- */
pub(crate) unsafe fn f1tw_prepare_dv2_rs(
    rel: *mut sift_abi::HostRel,
    has_lineage: bool,
    out_dv2: *mut bool,
    err: &mut SiftErrBuf,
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
        let mut ta = pg_leaf!(StoreGate; n0: 2, n1: 0);
        crate::try_status!(unsafe { ta.call(err) });
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn f1tw_rewrite_alloc_hdr_rs(
    rel: *mut sift_abi::HostRel,
    generation: u64,
    s: *mut CRewriteState,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFHEADER, generation, &raw mut (*s).hb, err) }
}
pub(crate) unsafe fn f1tw_rewrite_keep_rs(
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    ent: *mut CSiftTomb,
    nrec: u32,
    arg: *mut c_void,
    out_keep: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(StoreCallback; n0: 8, n1: nrec, p0: keep as *mut u8, p1: keep_dv.map_or(ptr::null_mut(), |f| f as *mut u8), p2: ent, p3: arg);
    let st = unsafe { a.call(err) };
    if st.is_ok() {
        *out_keep = a.b0;
    }
    st
}
pub(crate) struct F1twRewriteFlushPageRsArgs<'a0, 'a1> {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) generation: u64,
    pub(crate) has_lineage: bool,
    pub(crate) dv2: bool,
    pub(crate) ents: *const CSiftTomb,
    pub(crate) nent: u32,
    pub(crate) s_ptr: &'a0 mut CRewriteState,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn f1tw_rewrite_flush_page_rs(
    F1twRewriteFlushPageRsArgs {
        rel,
        generation,
        has_lineage,
        dv2,
        ents,
        nent,
        s_ptr,
        err,
    }: F1twRewriteFlushPageRsArgs<'_, '_>,
) -> SiftStatus {
    let s = &mut *s_ptr;
    let mut nb = INVALID_BUFFER;
    crate::try_status!(unsafe {
        sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA, generation, &mut nb, err)
    });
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
        unsafe {
            if has_lineage {
                let prev_blk = buf_page_info(s.prev).blk;
                let prevp = buf_page_info(s.prev).page;
                let sum = tomb_journal_make_summary(
                    prev_blk,
                    nb_blk,
                    tomb_ents_ptr(prevp),
                    (*tomb_page_ptr(prevp)).nent,
                );
                visit_phase(6);
                let fits_cur = if s.dbuf != INVALID_BUFFER {
                    let dp = buf_page_info(s.dbuf).page;
                    let (_, _, cap) = pjdir_query(dp);
                    (*lane_head_ptr(dp)).nrecs < cap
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
                        let nr = (*lane_head_ptr(dp)).nrecs;
                        jdir_put_summary_rs(dp, v2, nr, &sum);
                        st = xlog_finish(&mut x2, err);
                    }
                    if !st.is_ok() {
                        UnlockReleaseBuffer(nb);
                        return st;
                    }
                } else {
                    let mut ndb = INVALID_BUFFER;
                    let st =
                        sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA, generation, &mut ndb, err);
                    if !st.is_ok() {
                        UnlockReleaseBuffer(nb);
                        return st;
                    }
                    let ndb_blk = buf_page_info(ndb).blk;
                    let st = crate::store::host::xlog_edit_two(rel, ndb, s.dbuf, err, |p2, op2| {
                        tomb_jdir_init_page_rs(p2, dv2);
                        jdir_put_summary_rs(p2, dv2, 0, &sum);
                        if !op2.is_null() {
                            (*lane_head_ptr(op2)).next = ndb_blk;
                        }
                    });
                    if !st.is_ok() {
                        UnlockReleaseBuffer(ndb);
                        UnlockReleaseBuffer(nb);
                        return st;
                    }
                    if s.dbuf != INVALID_BUFFER {
                        UnlockReleaseBuffer(s.dbuf);
                    } else {
                        s.dh = ndb_blk;
                    }
                    s.dt = ndb_blk;
                    s.dnp += 1;
                    s.dbuf = ndb;
                }
            }
            UnlockReleaseBuffer(s.prev);
        }
    } else {
        s.head = nb_blk;
    }
    s.prev = nb;
    s.np += 1;
    SiftStatus::Ok
}
pub(crate) struct F1twRewriteFinishHdrRsArgs<'a0> {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) t: *const CSiftTombLog,
    pub(crate) old: *const CSiftSegEntry,
    pub(crate) generation: u64,
    pub(crate) kept: u64,
    pub(crate) s_ptr: *mut CRewriteState,
    pub(crate) fresh_out: *mut CSiftSegEntry,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn f1tw_rewrite_finish_hdr_rs(
    F1twRewriteFinishHdrRsArgs {
        rel,
        t,
        old,
        generation,
        kept,
        s_ptr,
        fresh_out,
        err,
    }: F1twRewriteFinishHdrRsArgs<'_>,
) -> SiftStatus {
    let s = unsafe { &mut *s_ptr };
    if s.prev == INVALID_BUFFER {
        let mut pbuf = INVALID_BUFFER;
        crate::try_status!(unsafe {
            sift_rs_f1_alloc_page(rel, SIFT_PT_WBUFDATA, generation, &mut pbuf, err)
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
        sift_pg_base::try_status!(st);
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
    sift_pg_base::try_status!(st);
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
pub(crate) unsafe extern "C" fn swap_tomb_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    a: *mut c_void,
) {
    unsafe {
        let s = &*(a.cast::<TombSwap>());
        let nsegs = ptr::read_unaligned(d.byte_add(4).cast::<u16>()) as usize;
        let segs = d.byte_add(8).cast::<CSiftSegEntry>();
        for i in 0..nsegs {
            if (*segs.add(i)).generation == s.old_gen {
                *segs.add(i) = s.fresh;
            }
        }
    }
}
pub(crate) struct F1twRewriteDrainAndPublishRsArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) t: *mut CSiftTombLog,
    pub(crate) old: *const CSiftSegEntry,
    pub(crate) fresh: *const CSiftSegEntry,
    pub(crate) built: *const CSiftExtent,
    pub(crate) nbuilt: c_int,
    pub(crate) kept_before: u64,
    pub(crate) kept_out: *mut u64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn f1tw_rewrite_drain_and_publish_rs(
    F1twRewriteDrainAndPublishRsArgs {
        rel,
        t,
        old,
        fresh,
        built,
        nbuilt,
        kept_before,
        kept_out,
        err,
    }: F1twRewriteDrainAndPublishRsArgs,
) -> SiftStatus {
    unsafe {
        *kept_out = kept_before;
        #[cfg(feature = "testing")]
        let hold_start = crate::store::host::GetCurrentTimestamp();
        let (old_seg, fresh_seg, known, init_from) = (*old, *fresh, (*t).last, (*t).lastcnt);
        let mut sw = TombSwap {
            old_gen: old_seg.generation,
            fresh: fresh_seg,
        };
        let mut tb = known;
        let mut from = init_from;
        if tb == INVALID_BLOCK_NUMBER {
            let mut hdr2 = CSiftWbufHeaderData::default();
            crate::try_status!(lane_read_header_rs(rel, &old_seg, &mut hdr2, &mut *err));
            tb = hdr2.lanes[0].head;
            from = 0;
        }
        let mut ttail = INVALID_BLOCK_NUMBER;
        let mut vis = 0u32;
        let mut ntail = 0u32;
        let mut text = Vec::<CSiftExtent>::with_capacity(64);
        let mut pg_buf = [CSiftTomb::default(); SIFT_TOMB_CAP];
        let read_wbuf_page = |blk: u32, err: *mut SiftErrBuf| {
            crate::store::host::read_checked_buf(
                rel,
                blk,
                PG_BUF_SHARE,
                SIFT_PT_WBUFDATA as u32,
                old_seg.generation,
                err,
            )
        };
        while tb != INVALID_BLOCK_NUMBER {
            let (b, p) = sift_pg_base::try_status!(value, read_wbuf_page(tb, err));
            let tp = *tomb_page_ptr(p);
            if tp.nent as usize > SIFT_TOMB_CAP || from > tp.nent {
                UnlockReleaseBuffer(b);
                let msg = format!(
                    "Tombstone page {tb} lists {} entries, {SIFT_TOMB_CAP} fit.",
                    tp.nent
                );
                return tomb_corrupt_rs(rel, &msg, &mut *err);
            }
            vis += 1;
            crate::try_status!(crate::store::host::check_page_loop_bound(
                rel,
                vis,
                b,
                "The tombstone pages form a loop.",
                &mut *err,
            ));
            if tb != known {
                text.push(CSiftExtent {
                    start: tb,
                    nblocks: 1,
                });
            }
            let m = (tp.nent - from) as usize;
            if m > 0 {
                ptr::copy_nonoverlapping(
                    tomb_ents_ptr(p).add(from as usize),
                    pg_buf.as_mut_ptr(),
                    m,
                );
            }
            tb = tp.next;
            UnlockReleaseBuffer(b);
            crate::try_status!(tomb_append_seg_rs(TombAppendSegRsArgs {
                rel,
                log: ptr::null_mut(),
                e: &sw.fresh,
                tail: ttail,
                ents: pg_buf.as_ptr(),
                n: m as i32,
                tail_out: &mut ttail,
                err: &mut *err
            }));
            ntail += m as u32;
            from = 0;
        }
        visit_phase(7);
        let mut hdr2 = CSiftWbufHeaderData::default();
        crate::try_status!(lane_read_header_rs(rel, &old_seg, &mut hdr2, &mut *err));
        let mut db2 = hdr2.lanes[SIFT_TOMB_DIR_LANE].head;
        if db2 != INVALID_BLOCK_NUMBER {
            let cap2 = text.len() + hdr2.lanes[SIFT_TOMB_DIR_LANE].npages as usize;
            let mut dv = 0u32;
            while db2 != INVALID_BLOCK_NUMBER {
                let (b, p) = sift_pg_base::try_status!(value, read_wbuf_page(db2, err));
                dv += 1;
                crate::try_status!(crate::store::host::check_page_loop_bound(
                    rel,
                    dv,
                    b,
                    "The pair journal directory pages form a loop.",
                    &mut *err,
                ));
                if text.len() >= cap2 {
                    UnlockReleaseBuffer(b);
                    return tomb_corrupt_rs(
                        rel,
                        "Pair journal directory page count exceeds its header.",
                        &mut *err,
                    );
                }
                text.push(CSiftExtent {
                    start: db2,
                    nblocks: 1,
                });
                db2 = (*lane_head_ptr(p)).next;
                UnlockReleaseBuffer(b);
            }
        }
        let final_kept = kept_before + u64::from(ntail);
        *kept_out = final_kept;
        let mut relext = Vec::with_capacity(nbuilt.max(0) as usize + text.len());
        if nbuilt > 0 && !built.is_null() {
            relext.extend_from_slice(core::slice::from_raw_parts(built, nbuilt as usize));
        }
        relext.extend_from_slice(&text);
        let chg = CSiftDirChange {
            fn_cb: Some(swap_tomb_cb),
            arg: ptr::from_mut(&mut sw).cast(),
            release: relext.as_ptr(),
            nrelease: relext.len() as i32,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        crate::try_status!(dir_update_rs(rel, &chg, err));
        unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, true);
        #[cfg(feature = "testing")]
        {
            let elapsed = crate::store::host::GetCurrentTimestamp() - hold_start;
            let mut la = pg_leaf!(StoreGate; n0: 3, i0: elapsed, n1: ntail, u0: final_kept);
            let _ = la.call(err);
            let mut wa = pg_leaf!(StoreGate; n0: 2, n1: 1);
            crate::try_status!(wa.call(err));
        }
        SiftStatus::Ok
    }
}
/* ---- Direct C-ABI exports (`core/f1/tomb/{tomb,int}.h`) ---- */
