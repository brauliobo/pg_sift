use crate::common::LockedBuf;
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
) -> Result<LockedBuf, SiftError> {
    let (b, p) = try_read_checked_buf(rel, blk, PG_BUF_EXCL, SIFT_PT_WBUFDATA as u32, generation)?;
    let guard = LockedBuf::new(b, p);
    jdir_validate_buf_rs(rel, guard.buf, generation, blk)?;
    Ok(guard)
}
fn read_tomb_head_guard(
    rel: *mut sift_abi::HostRel,
    header_blk: u32,
    lock: u32,
    generation: u64,
) -> Result<LockedBuf, SiftError> {
    let (b, p) = read_tomb_head(rel, header_blk, lock, generation)?;
    Ok(LockedBuf::new(b, p))
}
fn alloc_page_guard(
    rel: *mut sift_abi::HostRel,
    ptype: u16,
    generation: u64,
) -> Result<LockedBuf, SiftError> {
    let b = unsafe { try_alloc_page(rel, ptype, generation)? };
    Ok(LockedBuf::new(b, ptr::null_mut()))
}
fn prepare_pjdir_v2(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    let mut qa = InspectLimits::default();
    unsafe { qa.read() };
    if qa.n0 >= u32::from(SIFT_F2_FMT_2_4) {
        store_meta_upgrade_minor_rs(rel, SIFT_FORMAT_MINOR_PJDIR_CRC)?;
    }
    Ok(store_meta_minor_rs(rel)? >= SIFT_FORMAT_MINOR_PJDIR_CRC)
}
pub(crate) fn tomb_jdir_append_rs(
    rel: *mut sift_abi::HostRel,
    log: *mut CSiftTombLog,
    generation: u64,
    header_blk: u32,
    sum: &CPairJournalPageSummaryV1,
) -> Result<(), SiftError> {
    visit_phase(5);
    {
        let hb = read_tomb_head_guard(rel, header_blk, PG_BUF_EXCL, generation)?;
        let used = buf_page_info(hb.buf).used as usize;
        let lineage = unsafe { (*tomb_hdr_ptr(hb.page)).keys.lineage };
        if used < SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE || lineage == 0 {
            return Ok(());
        }
        let dt = unsafe { (*lane_hdr_ptr(hb.page)).lanes[SIFT_TOMB_DIR_LANE].tail };
        if dt != INVALID_BLOCK_NUMBER {
            let db = read_jdir_locked(rel, dt, generation)?;
            let (v2, _, cap) = pjdir_query(db.page);
            let nrecs = unsafe { (*lane_head_ptr(db.page)).nrecs };
            if nrecs < cap {
                drop(hb);
                try_xlog_edit_one(rel, db.buf, 0, |dp| {
                    jdir_put_summary_rs(dp, v2, nrecs, sum);
                })?;
                drop(db);
                return jpages_store_rs(log, generation, sum);
            }
        }
    }
    let v2 = prepare_pjdir_v2(rel)?;
    let ndb = alloc_page_guard(rel, SIFT_PT_WBUFDATA, generation)?;
    let hb = read_tomb_head_guard(rel, header_blk, PG_BUF_EXCL, generation)?;
    let dt2 = unsafe { (*lane_hdr_ptr(hb.page)).lanes[SIFT_TOMB_DIR_LANE].tail };
    let ob = if dt2 != INVALID_BLOCK_NUMBER {
        read_jdir_locked(rel, dt2, generation)?
    } else {
        LockedBuf::invalid()
    };
    let bufs = [ndb.buf, hb.buf, ob.buf];
    let mut xs = try_xlog_start(rel)?;
    let mut ps = [ptr::null_mut(); 3];
    for (k, &b) in bufs.iter().enumerate() {
        if b != INVALID_BUFFER {
            ps[k] = try_xlog_register(&mut xs, b, 0)?;
        }
    }
    let [np, hwp, owp] = ps;
    let ndb_blk = buf_page_info(ndb.buf).blk;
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
    try_xlog_finish(&mut xs)?;
    drop((ob, hb, ndb));
    jpages_store_rs(log, generation, sum)
}
pub(crate) fn tomb_lock_seg_rs(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
) -> Result<CSiftSegEntry, SiftError> {
    unsafe {
        try_lock_page(rel, SIFT_TOMB_LOCK_BLKNO, false)?;
        let (dir, cxt) = ((*t).dir, (*t).cxt);
        if let Err(e) = try_dir_reload(rel, dir, cxt) {
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            return Err(e);
        }
        let ep = sift_tomb_find_seg((*dir).cast());
        if ep.is_null() {
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            tomb_corrupt_rs(rel, "There is no tombstone segment.")?;
        }
        Ok(*ep)
    }
}
pub(crate) unsafe fn tomb_prep_rs(
    rel: *mut sift_abi::HostRel,
    log: *mut CSiftTombLog,
    e: &CSiftSegEntry,
    mut tail: u32,
    ents: *const CSiftTomb,
    n: c_int,
) -> Result<CSiftTombAppend, SiftError> {
    unsafe {
        if tail == INVALID_BLOCK_NUMBER {
            tail = lane_read_header_rs(rel, e)?.lanes[0].tail;
        }
        let mut lane = 0i32;
        let tb_raw = lane_lock_tail_rs(rel, e.generation, &tail, 1, &mut lane)?;
        if tb_raw == INVALID_BUFFER {
            tomb_corrupt_rs(rel, "The tombstone segment is sealed.")?;
        }
        let mut tail_buf = LockedBuf::new(tb_raw, ptr::null_mut());
        let tp = buf_page_info(tail_buf.buf).page;
        let used = (*tomb_page_ptr(tp)).nent;
        if used as usize > SIFT_TOMB_CAP {
            let blk = buf_page_info(tail_buf.buf).blk;
            drop(tail_buf);
            let msg = format!("Tombstone page {blk} lists {used} entries, {SIFT_TOMB_CAP} fit.");
            tomb_corrupt_rs(rel, &msg)?;
            return Err(SiftError::corrupt_index(msg));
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
                let cur_blk = buf_page_info(tail_buf.buf).blk;
                let cp = buf_page_info(tail_buf.buf).page;
                sum = tomb_journal_make_summary(
                    cur_blk,
                    INVALID_BLOCK_NUMBER,
                    tomb_ents_ptr(cp),
                    (*tomb_page_ptr(cp)).nent,
                );
            }
            let mut cr = false;
            let old_tb = tail_buf.into_raw().0;
            let new_buf = lane_grow_rs(
                rel,
                e.generation,
                e.header_blk,
                lane,
                old_tb,
                SIFT_TOMB_PAGE_INIT,
                u32::MAX,
                ptr::null(),
                ptr::null_mut(),
                &mut cr,
            )?;
            tail_buf = LockedBuf::new(new_buf, ptr::null_mut());
            if sd {
                sum.next = buf_page_info(tail_buf.buf).blk;
                tomb_jdir_append_rs(rel, log, e.generation, e.header_blk, &sum)?;
            }
            count = sift_rs_f1_tomb_fit_whole(ents, n, SIFT_TOMB_CAP as i32, sift_dv_slots_of);
        }
        let head_buf = read_tomb_head_guard(rel, e.header_blk, PG_BUF_EXCL, e.generation)?;
        Ok(CSiftTombAppend {
            head: head_buf.into_raw().0,
            tail: tail_buf.into_raw().0,
            count,
        })
    }
}
pub(crate) unsafe fn tomb_append_seg_rs(
    rel: *mut sift_abi::HostRel,
    log: *mut CSiftTombLog,
    e: &CSiftSegEntry,
    mut tail: u32,
    mut ents: *const CSiftTomb,
    mut n: c_int,
) -> Result<u32, SiftError> {
    while n > 0 {
        let mut ap = unsafe { tomb_prep_rs(rel, log, e, tail, ents, n)? };
        let res = unsafe {
            pg_leaf!(StoreWal; p0: rel, p1: ptr::from_mut(&mut ap), p2: ents.cast_mut(), n0: 10)
                .try_call()
        };
        tail = buf_page_info(ap.tail).blk;
        unsafe {
            UnlockReleaseBuffer(ap.head);
            UnlockReleaseBuffer(ap.tail);
        }
        res?;
        ents = unsafe { ents.add(ap.count as usize) };
        n -= ap.count;
    }
    Ok(tail)
}
/* ---- Rewrite helpers called by `core_tomb_write.rs` ---- */
pub(crate) unsafe fn f1tw_prepare_dv2_rs(
    rel: *mut sift_abi::HostRel,
    has_lineage: bool,
) -> Result<bool, SiftError> {
    let dv2 = if has_lineage {
        prepare_pjdir_v2(rel)?
    } else {
        false
    };
    #[cfg(feature = "testing")]
    unsafe {
        pg_leaf!(StoreGate; n0: 2, n1: 0).try_call()?
    };
    Ok(dv2)
}
pub(crate) unsafe fn f1tw_rewrite_alloc_hdr_rs(
    rel: *mut sift_abi::HostRel,
    generation: u64,
    s: *mut CRewriteState,
) -> Result<(), SiftError> {
    unsafe {
        (*s).hb = try_alloc_page(rel, SIFT_PT_WBUFHEADER, generation)?;
    }
    Ok(())
}
pub(crate) unsafe fn f1tw_rewrite_keep_rs(
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    ent: *mut CSiftTomb,
    nrec: u32,
    arg: *mut c_void,
) -> Result<bool, SiftError> {
    Ok(unsafe {
        pg_leaf!(StoreCallback; n0: 8, n1: nrec, p0: keep as *mut u8, p1: keep_dv.map_or(ptr::null_mut(), |f| f as *mut u8), p2: ent, p3: arg)
            .try_run()?
    }
    .b0)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1tw_rewrite_flush_page_rs(
    rel: *mut sift_abi::HostRel,
    generation: u64,
    has_lineage: bool,
    dv2: bool,
    ents: *const CSiftTomb,
    nent: u32,
    s: &mut CRewriteState,
) -> Result<(), SiftError> {
    let nb = alloc_page_guard(rel, SIFT_PT_WBUFDATA, generation)?;
    let nb_blk = buf_page_info(nb.buf).blk;
    try_xlog_edit_two(rel, nb.buf, s.prev, |npg, pp| unsafe {
        sift_lane_init_page(npg, SIFT_TOMB_PAGE_INIT);
        let tp = &mut *tomb_page_ptr(npg);
        if nent > 0 {
            sift_pg_base::guard::copy_opt(ents, tomb_ents_ptr(npg), nent as usize);
            tp.nent = nent;
        }
        page_set_used(
            npg,
            (SIFT_TOMB_PAGE_INIT + tp.nent as usize * size_of::<CSiftTomb>()) as u32,
        );
        if !pp.is_null() {
            (*tomb_page_ptr(pp)).next = nb_blk;
        }
    })?;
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
                    try_xlog_edit_one(rel, s.dbuf, 0, |dp| {
                        let nr = (*lane_head_ptr(dp)).nrecs;
                        jdir_put_summary_rs(dp, v2, nr, &sum);
                    })?;
                } else {
                    let ndb = alloc_page_guard(rel, SIFT_PT_WBUFDATA, generation)?;
                    let ndb_blk = buf_page_info(ndb.buf).blk;
                    try_xlog_edit_two(rel, ndb.buf, s.dbuf, |p2, op2| {
                        tomb_jdir_init_page_rs(p2, dv2);
                        jdir_put_summary_rs(p2, dv2, 0, &sum);
                        if !op2.is_null() {
                            (*lane_head_ptr(op2)).next = ndb_blk;
                        }
                    })?;
                    if s.dbuf != INVALID_BUFFER {
                        UnlockReleaseBuffer(s.dbuf);
                    } else {
                        s.dh = ndb_blk;
                    }
                    s.dt = ndb_blk;
                    s.dnp += 1;
                    s.dbuf = ndb.into_raw().0;
                }
            }
            UnlockReleaseBuffer(s.prev);
        }
    } else {
        s.head = nb_blk;
    }
    s.prev = nb.into_raw().0;
    s.np += 1;
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1tw_rewrite_finish_hdr_rs(
    rel: *mut sift_abi::HostRel,
    t: *const CSiftTombLog,
    old: *const CSiftSegEntry,
    generation: u64,
    kept: u64,
    s_ptr: *mut CRewriteState,
) -> Result<CSiftSegEntry, SiftError> {
    let s = unsafe { &mut *s_ptr };
    if s.prev == INVALID_BUFFER {
        let pbuf = unsafe { try_alloc_page(rel, SIFT_PT_WBUFDATA, generation)? };
        s.prev = pbuf;
        s.head = buf_page_info(pbuf).blk;
        try_xlog_edit_one(rel, s.prev, 0, |pg| unsafe {
            sift_lane_init_page(pg, SIFT_TOMB_PAGE_INIT)
        })?;
        s.np = 1;
    }
    let last = buf_page_info(s.prev).blk;
    unsafe { UnlockReleaseBuffer(s.prev) };
    s.prev = INVALID_BUFFER;
    if s.dbuf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(s.dbuf) };
        s.dbuf = INVALID_BUFFER;
    }
    let res = try_xlog_edit_one(rel, s.hb, 0, |hp| unsafe {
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
    });
    let hb_blk = buf_page_info(s.hb).blk;
    unsafe { UnlockReleaseBuffer(s.hb) };
    s.hb = INVALID_BUFFER;
    res?;
    let o = unsafe { &*old };
    Ok(CSiftSegEntry {
        generation,
        kind: o.kind,
        format: o.format,
        flags: o.flags,
        header_blk: hb_blk,
        ..CSiftSegEntry::default()
    })
}
pub(crate) unsafe extern "C" fn swap_tomb_cb(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    a: *mut c_void,
) {
    unsafe {
        let s = &*(a.cast::<TombSwap>());
        let dir = d.cast::<crate::store::types::CSiftF1DirHeader>();
        let nsegs = crate::store::types::CSiftF1DirHeader::nsegs(dir) as usize;
        let segs = crate::store::types::CSiftF1DirHeader::segs_mut_ptr::<CSiftSegEntry>(dir);
        for i in 0..nsegs {
            if (*segs.add(i)).generation == s.old_gen {
                *segs.add(i) = s.fresh;
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn f1tw_rewrite_drain_and_publish_rs(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    old: *const CSiftSegEntry,
    fresh: *const CSiftSegEntry,
    built: *const CSiftExtent,
    nbuilt: c_int,
    kept_before: u64,
) -> Result<u64, SiftError> {
    unsafe {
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
            tb = lane_read_header_rs(rel, &old_seg)?.lanes[0].head;
            from = 0;
        }
        let mut ttail = INVALID_BLOCK_NUMBER;
        let mut vis = 0u32;
        let mut ntail = 0u32;
        let mut text = Vec::<CSiftExtent>::with_capacity(64);
        let mut pg_buf = [CSiftTomb::default(); SIFT_TOMB_CAP];
        let read_wbuf_page = |blk: u32| {
            try_read_checked_buf(
                rel,
                blk,
                PG_BUF_SHARE,
                SIFT_PT_WBUFDATA as u32,
                old_seg.generation,
            )
        };
        while tb != INVALID_BLOCK_NUMBER {
            let (b, p) = read_wbuf_page(tb)?;
            let tp = *tomb_page_ptr(p);
            if tp.nent as usize > SIFT_TOMB_CAP || from > tp.nent {
                UnlockReleaseBuffer(b);
                let msg = format!(
                    "Tombstone page {tb} lists {} entries, {SIFT_TOMB_CAP} fit.",
                    tp.nent
                );
                tomb_corrupt_rs(rel, &msg)?;
            }
            vis += 1;
            try_check_page_loop_bound(rel, vis, b, "The tombstone pages form a loop.")?;
            if tb != known {
                text.push(CSiftExtent {
                    start: tb,
                    nblocks: 1,
                });
            }
            let m = (tp.nent - from) as usize;
            if m > 0 {
                sift_pg_base::guard::copy_opt(
                    tomb_ents_ptr(p).add(from as usize),
                    pg_buf.as_mut_ptr(),
                    m,
                );
            }
            tb = tp.next;
            UnlockReleaseBuffer(b);
            ttail = tomb_append_seg_rs(
                rel,
                ptr::null_mut(),
                &sw.fresh,
                ttail,
                pg_buf.as_ptr(),
                m as i32,
            )?;
            ntail += m as u32;
            from = 0;
        }
        visit_phase(7);
        let hdr2 = lane_read_header_rs(rel, &old_seg)?;
        let mut db2 = hdr2.lanes[SIFT_TOMB_DIR_LANE].head;
        if db2 != INVALID_BLOCK_NUMBER {
            let cap2 = text.len() + hdr2.lanes[SIFT_TOMB_DIR_LANE].npages as usize;
            let mut dv = 0u32;
            while db2 != INVALID_BLOCK_NUMBER {
                let (b, p) = read_wbuf_page(db2)?;
                dv += 1;
                try_check_page_loop_bound(
                    rel,
                    dv,
                    b,
                    "The pair journal directory pages form a loop.",
                )?;
                if text.len() >= cap2 {
                    UnlockReleaseBuffer(b);
                    tomb_corrupt_rs(rel, "Pair journal directory page count exceeds its header.")?;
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
        let mut relext = Vec::with_capacity(nbuilt.max(0) as usize + text.len());
        relext.extend_from_slice(sift_pg_base::guard::opt_slice(
            built,
            nbuilt.max(0) as usize,
        ));
        relext.extend_from_slice(&text);
        let chg = CSiftDirChange {
            fn_cb: Some(swap_tomb_cb),
            arg: ptr::from_mut(&mut sw).cast(),
            release: relext.as_ptr(),
            nrelease: relext.len() as i32,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        try_dir_update(rel, &chg)?;
        unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, true);
        #[cfg(feature = "testing")]
        {
            let elapsed = crate::store::host::GetCurrentTimestamp() - hold_start;
            let _ = pg_leaf!(StoreGate; n0: 3, i0: elapsed, n1: ntail, u0: final_kept).try_call();
            pg_leaf!(StoreGate; n0: 2, n1: 1).try_call()?;
        }
        Ok(final_kept)
    }
}
/* ---- Direct C-ABI exports (`core/f1/tomb/{tomb,int}.h`) ---- */
