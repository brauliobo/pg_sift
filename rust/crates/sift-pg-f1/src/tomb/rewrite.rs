use crate::common::LockedBuf;
#[cfg(feature = "testing")]
use crate::store::host::StoreGate;
use crate::store::host::{InspectLimits, StoreWal};
use crate::tomb::ops::prelude::*;
use crate::tomb::ops::{
    CSiftTombAppend, CSiftTombHdr, SIFT_F2_FMT_2_4, SIFT_FORMAT_MINOR_PJDIR_CRC, SIFT_TOMB_DIR_LANE, SIFT_TOMB_HDR_OFF,
    SIFT_TOMB_HDR_SIZE, SIFT_TOMB_JOURNAL_FIRST, SIFT_TOMB_MAGIC, SIFT_TOMB_PAGE_INIT, TOMB_COUNT, TOMB_ENTRIES,
    TOMB_HEADER, jdir_checked, jpages_store_rs, read_tomb_head, store_meta_minor_rs, store_meta_upgrade_minor_rs,
    tomb_corrupt_rs, tomb_entries, tomb_header, tomb_page,
};
use crate::tomb::tomb::as_tomb_slice;
use sift_abi::bytes::PageBytes;
use sift_maint::tomb::build_journal_summary;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::UnlockReleaseBuffer;
fn set_next(page: &mut PageBytes, next: u32) {
    let mut head = lane_head(page);
    head.next = next;
    put_lane_head(page, &head);
}
fn read_jdir_locked(rel: &sift_abi::HostRel, blk: u32, generation: u64) -> Result<(LockedBuf, Pjdir), SiftError> {
    let guard = try_read_checked_buf(rel, blk, PG_BUF_EXCL, SIFT_PT_WBUFDATA as u32, generation)?;
    let dir = jdir_checked(rel, &guard, generation, blk)?;
    Ok((guard, dir))
}
fn alloc_page_guard(rel: &sift_abi::HostRel, ptype: u16, generation: u64) -> Result<LockedBuf, SiftError> {
    let b = try_alloc_page(rel, ptype, generation)?;
    Ok(LockedBuf::new(b, ptr::null_mut()))
}
fn prepare_pjdir_v2(rel: &sift_abi::HostRel) -> Result<bool, SiftError> {
    let mut qa = InspectLimits::default();
    unsafe { qa.read() };
    if qa.n0 >= u32::from(SIFT_F2_FMT_2_4) {
        store_meta_upgrade_minor_rs(rel, SIFT_FORMAT_MINOR_PJDIR_CRC)?;
    }
    Ok(store_meta_minor_rs(rel)? >= SIFT_FORMAT_MINOR_PJDIR_CRC)
}
pub(crate) fn tomb_jdir_append_rs(
    rel: &sift_abi::HostRel,
    log: Option<&mut CSiftTombLog>,
    generation: u64,
    header_blk: u32,
    sum: &PairJournalSummary,
) -> Result<(), SiftError> {
    visit_phase(5);
    {
        let hb = read_tomb_head(rel, header_blk, PG_BUF_EXCL, generation)?;
        let used = buf_page_info(hb.buf).used as usize;
        let lineage = tomb_header(&hb).keys.lineage;
        if used < SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE || lineage == 0 {
            return Ok(());
        }
        let dt = lane_hdr(hb.bytes()).lanes[SIFT_TOMB_DIR_LANE].tail;
        if dt != INVALID_BLOCK_NUMBER {
            let (db, mut dir) = read_jdir_locked(rel, dt, generation)?;
            if !dir.is_full() {
                drop(hb);
                try_xlog_edit_one(rel, db.buf, 0, |dp| dir.push(dp, sum))?;
                drop(db);
                return jpages_store_rs(log, generation, sum);
            }
        }
    }
    let v2 = prepare_pjdir_v2(rel)?;
    let ndb = alloc_page_guard(rel, SIFT_PT_WBUFDATA, generation)?;
    let hb = read_tomb_head(rel, header_blk, PG_BUF_EXCL, generation)?;
    let dt2 = lane_hdr(hb.bytes()).lanes[SIFT_TOMB_DIR_LANE].tail;
    let ob = if dt2 != INVALID_BLOCK_NUMBER { read_jdir_locked(rel, dt2, generation)?.0 } else { LockedBuf::invalid() };
    let bufs = [ndb.buf, hb.buf, ob.buf];
    let mut xs = try_xlog_start(rel)?;
    let mut ps = [ptr::null_mut(); 3];
    for (k, &b) in bufs.iter().enumerate() {
        if b != INVALID_BUFFER {
            ps[k] = try_xlog_register(&mut xs, b, 0)?.as_mut_ptr();
        }
    }
    let [np, hwp, owp] = ps;
    let ndb_blk = buf_page_info(ndb.buf).blk;
    unsafe {
        Pjdir::create(&mut *np.cast(), v2, sum);
        if !owp.is_null() {
            set_next(&mut *owp.cast::<sift_abi::bytes::PageBytes>(), ndb_blk);
        }
        let hwp = &mut *hwp.cast::<sift_abi::bytes::PageBytes>();
        let mut hd = lane_hdr(hwp);
        if hd.lanes[SIFT_TOMB_DIR_LANE].head == INVALID_BLOCK_NUMBER {
            hd.lanes[SIFT_TOMB_DIR_LANE].head = ndb_blk;
        }
        hd.lanes[SIFT_TOMB_DIR_LANE].tail = ndb_blk;
        hd.lanes[SIFT_TOMB_DIR_LANE].npages += 1;
        put_lane_hdr(hwp, &hd);
    }
    try_xlog_finish(&mut xs)?;
    drop((ob, hb, ndb));
    jpages_store_rs(log, generation, sum)
}
pub(crate) fn tomb_lock_seg_rs(rel: &sift_abi::HostRel, t: &CSiftTombLog) -> Result<CSiftSegEntry, SiftError> {
    unsafe {
        try_lock_page(rel, SIFT_TOMB_LOCK_BLKNO, false)?;
        let (dir, cxt) = (t.dir, t.cxt);
        if let Err(e) = try_dir_reload(rel, &mut *dir.cast(), &*cxt) {
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            return Err(e);
        }
        tomb_segment((*dir).cast::<CSiftDirSnapshot>().as_ref()).copied().ok_or_else(|| {
            unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, false);
            crate::tomb::runtime::tomb_corrupt(rel, "There is no tombstone segment.")
        })
    }
}
pub(crate) unsafe fn tomb_prep_rs(
    rel: &sift_abi::HostRel,
    log: Option<&mut CSiftTombLog>,
    e: &CSiftSegEntry,
    mut tail: u32,
    entries: &[CSiftTomb],
) -> Result<CSiftTombAppend, SiftError> {
    if tail == INVALID_BLOCK_NUMBER {
        tail = lane_read_header_rs(rel, e)?.lanes[0].tail;
    }
    let locked = lane_lock_tail_rs(rel, e.generation, &[tail])?;
    let (tb_raw, lane) = locked.map_or((INVALID_BUFFER, 0), |(buf, lane)| (buf, lane as i32));
    if tb_raw == INVALID_BUFFER {
        tomb_corrupt_rs(rel, "The tombstone segment is sealed.")?;
    }
    let mut tail_buf = LockedBuf::new(tb_raw, ptr::null_mut());
    let used = tomb_page(&tail_buf).nent;
    if used as usize > SIFT_TOMB_CAP {
        let blk = buf_page_info(tail_buf.buf).blk;
        drop(tail_buf);
        let msg = format!("Tombstone page {blk} lists {used} entries, {SIFT_TOMB_CAP} fit.");
        tomb_corrupt_rs(rel, &msg)?;
        return Err(SiftError::corrupt_index(msg));
    }
    let mut count = sift_f1_store::tomb::tomb_page_prefix(entries, SIFT_TOMB_CAP - used as usize)? as i32;
    if count == 0 {
        let first_kind = entries[0].kind;
        let sd = log.as_ref().is_none_or(|log| log.keys.lineage != 0) || first_kind >= SIFT_TOMB_JOURNAL_FIRST;
        let sum = sd.then(|| journal_summary(&tail_buf, INVALID_BLOCK_NUMBER));
        let at = LaneGrow {
            generation: e.generation,
            hdr_blk: e.header_blk,
            lane,
            cur: tail_buf.into_raw().0,
            hdrsize: SIFT_TOMB_PAGE_INIT,
            limit: u32::MAX,
        };
        let (new_buf, _) = lane_grow_rs(rel, at, LaneFill::NONE)?;
        tail_buf = LockedBuf::new(new_buf, ptr::null_mut());
        if let Some(mut sum) = sum {
            sum.next = buf_page_info(tail_buf.buf).blk;
            tomb_jdir_append_rs(rel, log, e.generation, e.header_blk, &sum)?;
        }
        count = sift_f1_store::tomb::tomb_page_prefix(entries, SIFT_TOMB_CAP)? as i32;
    }
    let head_buf = read_tomb_head(rel, e.header_blk, PG_BUF_EXCL, e.generation)?;
    Ok(CSiftTombAppend { head: head_buf.into_raw().0, tail: tail_buf.into_raw().0, count })
}
pub(crate) unsafe fn tomb_append_seg_rs(
    rel: &sift_abi::HostRel,
    mut log: Option<&mut CSiftTombLog>,
    e: &CSiftSegEntry,
    mut tail: u32,
    mut entries: &[CSiftTomb],
) -> Result<u32, SiftError> {
    while !entries.is_empty() {
        let mut ap = unsafe { tomb_prep_rs(rel, log.as_deref_mut(), e, tail, entries)? };
        let res = unsafe {
            pg_leaf!(StoreWal; p0: rel.as_ptr(), p1: ptr::from_mut(&mut ap), p2: entries.as_ptr().cast_mut(), n0: 10)
                .try_call()
        };
        tail = buf_page_info(ap.tail).blk;
        unsafe {
            UnlockReleaseBuffer(ap.head);
            UnlockReleaseBuffer(ap.tail);
        }
        res?;
        entries = &entries[ap.count as usize..];
    }
    Ok(tail)
}
fn journal_summary(page: &LockedBuf, next: u32) -> PairJournalSummary {
    crate::store::shims::sift_f1lt_visit_journal_summary();
    let info = buf_page_info(page.buf);
    let entries = tomb_entries(page, tomb_page(page).nent as usize);
    build_journal_summary(info.blk, next, as_tomb_slice(entries))
}
pub(super) struct Rewrite<'a> {
    rel: &'a sift_abi::HostRel,
    generation: u64,
    journal_v2: Option<bool>,
    header: LockedBuf,
    prev: LockedBuf,
    dbuf: LockedBuf,
    data: CSiftLaneData,
    dir: CSiftLaneData,
}
impl<'a> Rewrite<'a> {
    pub(super) fn new(rel: &'a sift_abi::HostRel, generation: u64, lineage: bool) -> Result<Self, SiftError> {
        let journal_v2 = lineage.then(|| prepare_pjdir_v2(rel)).transpose()?;
        #[cfg(feature = "testing")]
        unsafe {
            pg_leaf!(StoreGate; n0: 2, n1: 0).try_call()?
        };
        let empty = CSiftLaneData { head: INVALID_BLOCK_NUMBER, tail: INVALID_BLOCK_NUMBER, npages: 0 };
        Ok(Self {
            rel,
            generation,
            journal_v2,
            header: alloc_page_guard(rel, SIFT_PT_WBUFHEADER, generation)?,
            prev: LockedBuf::invalid(),
            dbuf: LockedBuf::invalid(),
            data: empty,
            dir: empty,
        })
    }
    pub(super) fn flush(&mut self, entries: &[CSiftTomb]) -> Result<(), SiftError> {
        let (rel, generation) = (self.rel, self.generation);
        let nb = alloc_page_guard(rel, SIFT_PT_WBUFDATA, generation)?;
        let nb_blk = buf_page_info(nb.buf).blk;
        try_xlog_edit_two(rel, nb.buf, self.prev.buf, |npg, pp| unsafe {
            init_page(npg, SIFT_TOMB_PAGE_INIT);
            npg[TOMB_COUNT..TOMB_ENTRIES].copy_from_slice(&(entries.len() as u32).to_ne_bytes());
            let len = core::mem::size_of_val(entries);
            let dst = &mut npg[TOMB_ENTRIES..TOMB_ENTRIES + len];
            dst.copy_from_slice(crate::guard::opt_slice(entries.as_ptr().cast::<u8>(), len));
            page_set_used(npg, SIFT_TOMB_PAGE_INIT + len);
            if let Some(pp) = pp {
                pp[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 4].copy_from_slice(&nb_blk.to_ne_bytes());
            }
        })?;
        if self.prev.buf == INVALID_BUFFER {
            self.data.head = nb_blk;
        } else if let Some(dv2) = self.journal_v2 {
            let sum = journal_summary(&self.prev, nb_blk);
            visit_phase(6);
            let open = if self.dbuf.buf != INVALID_BUFFER {
                let info = buf_page_info(self.dbuf.buf);
                let dir = Pjdir::read(self.dbuf.bytes()).map_err(|e| jdir_err(rel, info.blk, e))?;
                (!dir.is_full()).then_some(dir)
            } else {
                None
            };
            if let Some(mut dir) = open {
                try_xlog_edit_one(rel, self.dbuf.buf, 0, |dp| dir.push(dp, &sum))?;
            } else {
                let ndb = alloc_page_guard(rel, SIFT_PT_WBUFDATA, generation)?;
                let ndb_blk = buf_page_info(ndb.buf).blk;
                try_xlog_edit_two(rel, ndb.buf, self.dbuf.buf, |p2, op2| {
                    Pjdir::create(p2, dv2, &sum);
                    if let Some(op2) = op2 {
                        set_next(op2, ndb_blk);
                    }
                })?;
                if self.dbuf.buf == INVALID_BUFFER {
                    self.dir.head = ndb_blk;
                }
                self.dir.tail = ndb_blk;
                self.dir.npages += 1;
                self.dbuf = ndb;
            }
        }
        self.prev = nb;
        self.data.tail = nb_blk;
        self.data.npages += 1;
        Ok(())
    }
    pub(super) fn finish(
        mut self,
        t: &CSiftTombLog,
        old: &CSiftSegEntry,
        kept: u64,
        last: &[CSiftTomb],
    ) -> Result<CSiftSegEntry, SiftError> {
        self.flush(last)?;
        drop((self.prev, self.dbuf));
        let generation = self.generation;
        try_xlog_edit_one(self.rel, self.header.buf, 0, |hp| unsafe {
            sift_lane_init_header(hp, generation, self.data.head, 1);
            let mut lh = lane_hdr(hp);
            lh.lanes[0] = self.data;
            lh.lanes[SIFT_TOMB_DIR_LANE] = self.dir;
            put_lane_hdr(hp, &lh);
            let th = CSiftTombHdr { magic: SIFT_TOMB_MAGIC, _pad: 0, nentries: kept, chan: t.chan, keys: t.keys };
            ptr::write_unaligned(hp[TOMB_HEADER..].as_mut_ptr().cast(), th);
            page_set_used(hp, SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE);
        })?;
        Ok(CSiftSegEntry {
            generation,
            kind: old.kind,
            format: old.format,
            flags: old.flags,
            header_blk: buf_page_info(self.header.buf).blk,
            ..CSiftSegEntry::default()
        })
    }
}
pub(super) fn drain_and_publish(
    rel: &sift_abi::HostRel,
    t: &CSiftTombLog,
    old_seg: &CSiftSegEntry,
    fresh_seg: &CSiftSegEntry,
    built: &[CSiftExtent],
    kept_before: u64,
) -> Result<u64, SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        let hold_start = crate::store::host::GetCurrentTimestamp();
        let mut tb = t.last;
        let mut from = t.lastcnt;
        if tb == INVALID_BLOCK_NUMBER {
            tb = lane_read_header_rs(rel, old_seg)?.lanes[0].head;
            from = 0;
        }
        let mut ttail = INVALID_BLOCK_NUMBER;
        let mut vis = 0u32;
        let mut ntail = 0u32;
        let mut text = Vec::<CSiftExtent>::with_capacity(64);
        let mut pg_buf = [CSiftTomb::default(); SIFT_TOMB_CAP];
        let read_wbuf_page = |blk: u32| {
            try_read_checked_buf(rel, blk, PG_BUF_SHARE, SIFT_PT_WBUFDATA as u32, old_seg.generation)
                .map(LockedBuf::into_raw)
        };
        while tb != INVALID_BLOCK_NUMBER {
            let (b, p) = read_wbuf_page(tb)?;
            vis += 1;
            try_check_page_loop_bound(rel, vis, b, "The tombstone pages form a loop.")?;
            let page = LockedBuf::new(b, p);
            let tp = tomb_page(&page);
            if tp.nent as usize > SIFT_TOMB_CAP || from > tp.nent {
                drop(page);
                let msg = format!("Tombstone page {tb} lists {} entries, {SIFT_TOMB_CAP} fit.", tp.nent);
                return Err(super::runtime::tomb_corrupt(rel, &msg));
            }
            if tb != t.last {
                text.push(CSiftExtent { start: tb, nblocks: 1 });
            }
            let m = (tp.nent - from) as usize;
            pg_buf[..m].copy_from_slice(&tomb_entries(&page, tp.nent as usize)[from as usize..]);
            tb = tp.next;
            drop(page);
            ttail = tomb_append_seg_rs(rel, None, fresh_seg, ttail, &pg_buf[..m])?;
            ntail += m as u32;
            from = 0;
        }
        visit_phase(7);
        let hdr2 = lane_read_header_rs(rel, old_seg)?;
        let mut db2 = hdr2.lanes[SIFT_TOMB_DIR_LANE].head;
        if db2 != INVALID_BLOCK_NUMBER {
            let cap2 = text.len() + hdr2.lanes[SIFT_TOMB_DIR_LANE].npages as usize;
            let mut dv = 0u32;
            while db2 != INVALID_BLOCK_NUMBER {
                let (b, p) = read_wbuf_page(db2)?;
                dv += 1;
                try_check_page_loop_bound(rel, dv, b, "The pair journal directory pages form a loop.")?;
                if text.len() >= cap2 {
                    UnlockReleaseBuffer(b);
                    tomb_corrupt_rs(rel, "Pair journal directory page count exceeds its header.")?;
                }
                text.push(CSiftExtent { start: db2, nblocks: 1 });
                db2 = lane_head(&*p.cast()).next;
                UnlockReleaseBuffer(b);
            }
        }
        let final_kept = kept_before + u64::from(ntail);
        let mut relext = Vec::with_capacity(built.len() + text.len());
        relext.extend_from_slice(built);
        relext.extend_from_slice(&text);
        update_dir_release(rel, 0, &relext, |dir| {
            dir.generation_mut(old_seg.generation).for_each(|s| *s = *fresh_seg);
        })?;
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
