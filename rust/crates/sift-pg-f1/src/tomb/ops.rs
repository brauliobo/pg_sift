pub(crate) mod prelude {
    pub(crate) use crate::common::LockedBuf;
    pub(crate) use crate::consts::SIFT_PAGE_DATA_OFFSET;
    pub(crate) use crate::lane::lane::{CSiftLaneData, sift_lane_init_header, sift_lane_init_page};
    pub(crate) use crate::lane::ops::{
        lane_grow_rs, lane_hdr_ptr, lane_head_ptr, lane_lock_tail_rs, lane_read_header_rs, try_lane_read_locked,
    };
    pub(crate) use crate::store::dir_edit::{update_dir, update_dir_release};
    pub(crate) use crate::store::freelist_ops::try_alloc_page;
    pub(crate) use crate::store::host::{
        PG_BUF_EXCL, PG_BUF_SHARE, SIFT_METAPAGE_BLKNO, SIFT_PT_WBUFDATA, SIFT_PT_WBUFHEADER, SIFT_TOMB_LOCK_BLKNO,
        buf_page_info, page_set_used, read_next_xid, rel_name_string, try_check_page, try_check_page_loop_bound,
        try_edit_page_bytes, try_lock_page, try_raise_damage_data, try_read_buf, try_read_checked_buf, try_rel_nblocks,
        try_xlog_edit_one, try_xlog_edit_two, try_xlog_finish, try_xlog_register, try_xlog_start, unlock_page,
        visit_phase,
    };
    pub(crate) use crate::store::ops::{CSiftDirSnapshot, try_dir_reload, try_meta_update};
    pub(crate) use crate::store::store::try_store_new_gen;
    pub(crate) use crate::store::types::{CSiftExtent, CSiftSegEntry};
    pub(crate) use crate::tomb::abi::{CSiftTombKeys, CSiftTombLog, CSiftTombPageRead, CTombHdrInfo};
    pub(crate) use crate::tomb::journal::{CSiftJournalPages, jdir_err, jpages_store};
    pub(crate) use crate::tomb::runtime::tomb_segment;
    pub(crate) use crate::tomb::tomb::CSiftTomb;
    pub(crate) use crate::tomb::write::{CSiftTombChan, sift_rs_f1_tomb_chan_same};
    pub(crate) use core::ffi::{c_int, c_void};
    pub(crate) use core::mem::size_of;
    pub(crate) use core::ptr;
    pub(crate) use core::sync::atomic::{AtomicU32, AtomicU64 as A64, Ordering as AOrd};
    #[cfg(feature = "testing")]
    pub(crate) use core::sync::atomic::{AtomicU64, Ordering};
    pub(crate) use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
    pub(crate) use sift_f1_store::dir_substrate::wire::{SIFT_FORMAT_MAJOR, SIFT_MAGIC};
    pub(crate) use sift_host::SiftError;
    pub(crate) use sift_maint::pjdir::Pjdir;
    pub(crate) use sift_maint::sort_runs::HotLink;
    pub(crate) use sift_maint::tomb::{PairJournalSummary, SIFT_TOMB_CAP};
    pub(crate) use sift_pg_base::pg::frame::{pg_result, pg_result_out};
}
use self::prelude::*;
pub(crate) use crate::consts::SIFT_TBL_SEG_TOMB;
use crate::store::host::{InspectRuntime, StoreTomb};
pub(crate) use crate::tomb::page_access::sift_tomb_entries;
pub(crate) use sift_abi::format::SIFT_F2_FMT_2_4;
pub(crate) use sift_f1_store::tomb::SIFT_TOMB_DIR_LANE;
pub use sift_f1_store::tomb_ops_records::CSiftTombAppend;
pub(crate) use sift_f1_store::tomb_ops_records::{
    CSiftTombPage, MinorArg, SIFT_FORMAT_MINOR_PJDIR_CRC, SIFT_TOMB_HDR_NOKEYS, SIFT_TOMB_HDR_OFF, SIFT_TOMB_HDR_SIZE,
    SIFT_TOMB_JOURNAL_FIRST, SIFT_TOMB_MAGIC, SIFT_TOMB_PAGE_INIT,
};
use sift_pg_base::pg_leaf;
#[cfg(feature = "testing")]
pub static J_PAGES_READ: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
pub static J_RECORDS_READ: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
pub static J_PAGES_SKIPPED: AtomicU64 = AtomicU64::new(0);
#[inline]
pub(crate) fn f1lt_journal_test_note(pages_read: u64, records_read: u64, pages_skipped: u64) {
    #[cfg(feature = "testing")]
    {
        J_PAGES_READ.fetch_add(pages_read, Ordering::Relaxed);
        J_RECORDS_READ.fetch_add(records_read, Ordering::Relaxed);
        J_PAGES_SKIPPED.fetch_add(pages_skipped, Ordering::Relaxed);
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (pages_read, records_read, pages_skipped);
    }
}
/// C-ABI `SiftTombHdr` (48 bytes, `src/core/f1/tomb/tomb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CSiftTombHdr {
    pub(crate) magic: u32,
    pub(crate) _pad: u32,
    pub(crate) nentries: u64,
    pub(crate) chan: CSiftTombChan,
    pub(crate) keys: CSiftTombKeys,
}
const _: () = assert!(size_of::<CSiftTombHdr>() == SIFT_TOMB_HDR_SIZE);
const _: () = assert!(size_of::<CSiftTombAppend>() == 12);
pub(super) const TOMB_HEADER: usize = SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_HDR_OFF;
pub(super) const TOMB_TOTAL: usize = TOMB_HEADER + core::mem::offset_of!(CSiftTombHdr, nentries);
pub(super) const TOMB_COUNT: usize = SIFT_PAGE_DATA_OFFSET + core::mem::offset_of!(CSiftTombPage, nent);
pub(super) const TOMB_ENTRIES: usize = SIFT_PAGE_DATA_OFFSET + SIFT_TOMB_PAGE_INIT;
const _: () = assert!(size_of::<CSiftTombPage>() == SIFT_TOMB_PAGE_INIT);
const _: () = assert!(TOMB_ENTRIES + SIFT_TOMB_CAP * size_of::<CSiftTomb>() <= crate::consts::SIFT_BLCKSZ);
pub(super) fn tomb_header(head: &LockedBuf) -> CSiftTombHdr {
    unsafe { ptr::read_unaligned(head.bytes()[TOMB_HEADER..].as_ptr().cast()) }
}
pub(super) fn tomb_page(page: &LockedBuf) -> CSiftTombPage {
    unsafe { ptr::read_unaligned(page.bytes()[SIFT_PAGE_DATA_OFFSET..].as_ptr().cast()) }
}
pub(super) fn tomb_entries(page: &LockedBuf, count: usize) -> &[CSiftTomb] {
    assert!(count <= SIFT_TOMB_CAP);
    unsafe { crate::guard::opt_slice(page.bytes()[TOMB_ENTRIES..].as_ptr().cast(), count) }
}
pub(crate) fn tomb_corrupt_rs(rel: &sift_abi::HostRel, detail: &str) -> Result<(), SiftError> {
    let rname = rel_name_string(rel);
    let msg = format!("relation \"{rname}\" has a corrupted tombstone log");
    try_raise_damage_data(rel, &msg, Some(detail))
}
pub(crate) fn store_meta_minor_rs(idx: &sift_abi::HostRel) -> Result<u16, SiftError> {
    if try_rel_nblocks(idx)? == 0 {
        return Ok(0);
    }
    let (b, p) = try_lane_read_locked(idx, SIFT_METAPAGE_BLKNO, PG_BUF_SHARE as i32)?;
    let _guard = LockedBuf::new(b, p);
    unsafe {
        let d = p.add(SIFT_PAGE_DATA_OFFSET);
        let magic = ptr::read_unaligned(d.cast::<u32>());
        let major = ptr::read_unaligned(d.add(4).cast::<u16>());
        let minor = ptr::read_unaligned(d.add(6).cast::<u16>());
        Ok(if magic == SIFT_MAGIC && major == SIFT_FORMAT_MAJOR { minor } else { 0 })
    }
}
pub(crate) unsafe extern "C" fn stamp_minor_cb(m: *mut c_void, a: *mut c_void) -> bool {
    unsafe {
        let ma = &mut *(a.cast::<MinorArg>());
        let mp = &raw mut (*m.cast::<crate::store::types::CSiftF1MetaPage>()).format_minor;
        let cur = ptr::read_unaligned(mp);
        if cur >= ma.target {
            return false;
        }
        ptr::write_unaligned(mp, ma.target);
        ma.changed = true;
        true
    }
}
pub(crate) fn store_meta_upgrade_minor_rs(idx: &sift_abi::HostRel, target: u16) -> Result<(), SiftError> {
    if try_rel_nblocks(idx)? == 0 {
        return Ok(());
    }
    let mut a = MinorArg { target, changed: false };
    unsafe { try_meta_update(idx, stamp_minor_cb, ptr::from_mut(&mut a).cast()) }
}
/* ---- HTAB, SyncBatch, CLOG/Vis compatibility helpers ---- */
impl CSiftTombLog {
    pub(super) fn enter_hot(&mut self, succ: u64, pred: u64) -> Result<(), SiftError> {
        unsafe { pg_leaf!(StoreTomb; n0: 0, p0: &raw mut self.hotm, p1: self.cxt, u0: succ, u1: pred).try_call() }
    }
    pub(super) fn take_hot_links(&mut self) -> Result<Vec<HotLink>, SiftError> {
        unsafe {
            let a = pg_leaf!(StoreTomb; n0: 1, p0: self.hotm).try_run()?;
            self.hotm = ptr::null_mut();
            let links = a.p1.cast::<HotLink>();
            let mut sorted = sift_pg_base::guard::opt_slice(links, a.n1 as usize).to_vec();
            sift_pg_base::guard::free_opt(links);
            sorted.sort_unstable_by_key(|link| link.succ);
            Ok(sorted)
        }
    }
}
pub(crate) unsafe fn f1lt_tomb_table_count_rs(
    rel: &sift_abi::HostRel,
    seg: &CSiftSegEntry,
    tl: &CSiftTombLog,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        if seg.kind != sift_f1_store::dir_substrate::wire::SiftSegKind::WbufOpen as u8
            || seg.header_blk != tl.hdr
            || tl.last == INVALID_BLOCK_NUMBER
            || crate::store::host::sift_f1c_recovery_in_progress()
        {
            return Ok(None);
        }
        let (b, page) = try_read_buf(rel, seg.header_blk, 0, 0)?;
        let mut ba = pg_leaf!(InspectRuntime; n0: 2);
        ba.read();
        if let Err(err) = try_check_page(rel, b, SIFT_PT_WBUFHEADER, seg.generation) {
            sift_pg_sys::pg::ReleaseBuffer(b);
            return Err(err);
        }
        let val = { A64::from_ptr(page.add(TOMB_TOTAL).cast()).load(AOrd::Acquire) };
        sift_pg_sys::pg::ReleaseBuffer(b);
        Ok(Some(val))
    }
}
pub(crate) fn read_tomb_head(
    rel: &sift_abi::HostRel,
    blk: u32,
    mode: u32,
    generation: u64,
) -> Result<LockedBuf, SiftError> {
    let (b, p) = try_read_checked_buf(rel, blk, mode, u32::from(SIFT_PT_WBUFHEADER), generation)?;
    Ok(LockedBuf::new(b, p))
}
pub(crate) fn f1lt_read_tomb_hdr_rs(rel: &sift_abi::HostRel, seg: &CSiftSegEntry) -> Result<CTombHdrInfo, SiftError> {
    let head = read_tomb_head(rel, seg.header_blk, PG_BUF_SHARE, seg.generation)?;
    let used = buf_page_info(head.buf).used as usize;
    unsafe {
        let th = tomb_header(&head);
        let lh = &*lane_hdr_ptr(head.page);
        let has_chan = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_NOKEYS;
        let keys_cover = used >= SIFT_TOMB_HDR_OFF + SIFT_TOMB_HDR_SIZE;
        Ok(CTombHdrInfo {
            nentries: th.nentries,
            head: lh.lanes[0].head,
            tail: lh.lanes[0].tail,
            dir_head: lh.lanes[SIFT_TOMB_DIR_LANE].head,
            dir_tail: lh.lanes[SIFT_TOMB_DIR_LANE].tail,
            has_chan,
            chan: if has_chan { th.chan } else { CSiftTombChan::default() },
            keys_cover,
            keys: if keys_cover { th.keys } else { CSiftTombKeys::default() },
        })
    }
}
pub(crate) unsafe fn f1lt_read_tomb_page_rs(
    rel: &sift_abi::HostRel,
    generation: u64,
    blk: u32,
    from: u32,
    published: bool,
    remaining: u64,
    r: &mut CSiftTombPageRead,
) -> Result<(), SiftError> {
    unsafe {
        let mode = if published { 0 } else { PG_BUF_SHARE };
        let (buf, p) = try_read_buf(rel, blk, 0, mode)?;
        let release = |b: i32| {
            if !published {
                crate::store::host::LockBuffer(b, sift_pg_base::pg::BufferLock::UNLOCK.as_raw());
            }
            sift_pg_sys::pg::ReleaseBuffer(b);
        };
        if let Err(e) = try_check_page(rel, buf, SIFT_PT_WBUFDATA, generation) {
            release(buf);
            return Err(e);
        }
        let nent = AtomicU32::from_ptr(p.add(TOMB_COUNT).cast()).load(AOrd::Relaxed);
        if nent as usize > SIFT_TOMB_CAP || from > nent {
            release(buf);
            let msg = format!("Tombstone page {blk} lists {nent} entries, {SIFT_TOMB_CAP} fit.");
            return tomb_corrupt_rs(rel, &msg);
        }
        let (final_nent, next) = if published && u64::from(nent - from) >= remaining {
            (from + remaining as u32, INVALID_BLOCK_NUMBER)
        } else {
            let nx = ptr::read_unaligned(p.add(SIFT_PAGE_DATA_OFFSET).cast::<u32>());
            if published && nx == INVALID_BLOCK_NUMBER {
                release(buf);
                return tomb_corrupt_rs(rel, "Tombstone log ends before its published entry count.");
            }
            (nent, nx)
        };
        r.nent = final_nent;
        r.next = next;
        let cnt = (final_nent - from) as usize;
        if cnt > 0 {
            let entries = p.add(TOMB_ENTRIES).cast::<CSiftTomb>().add(from as usize);
            sift_pg_base::guard::copy_opt(entries, r.entries[..cnt].as_mut_ptr(), cnt);
        }
        release(buf);
        Ok(())
    }
}
pub(crate) fn jdir_checked(
    rel: &sift_abi::HostRel,
    page: &LockedBuf,
    generation: u64,
    blk: u32,
) -> Result<Pjdir, SiftError> {
    try_check_page(rel, page.buf, SIFT_PT_WBUFDATA, generation)?;
    Pjdir::read(page.bytes()).map_err(|e| jdir_err(rel, blk, e))
}
/// Reads the entries from `from_pos` on, as many as fit `out`.
pub(crate) fn f1lt_jdir_read_page_rs(
    rel: &sift_abi::HostRel,
    generation: u64,
    blk: u32,
    from_pos: u16,
    out: &mut [PairJournalSummary],
) -> Result<Pjdir, SiftError> {
    let (b, p) = try_lane_read_locked(rel, blk, PG_BUF_SHARE as i32)?;
    let page = LockedBuf::new(b, p);
    let dir = jdir_checked(rel, &page, generation, blk)?;
    let from = dir.entries(page.bytes()).skip(usize::from(from_pos));
    out.iter_mut().zip(from).for_each(|(slot, e)| *slot = e);
    Ok(dir)
}
pub(crate) fn jpages_store_rs(
    log: Option<&mut CSiftTombLog>,
    generation: u64,
    s: &PairJournalSummary,
) -> Result<(), SiftError> {
    let Some(l) = log else { return Ok(()) };
    visit_phase(2);
    l.ensure_journal_pages()?;
    unsafe {
        let jp = &mut *(l.journal_pages.cast::<CSiftJournalPages>());
        jpages_store(jp, generation, *s);
    }
    Ok(())
}
