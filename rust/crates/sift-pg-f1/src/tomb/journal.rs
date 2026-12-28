use crate::common::host_out;
use crate::common::{invariant_err, pg_alloc_u8 as pg_alloc, pg_free};
use crate::consts::SIFT_LANES;
use crate::guard::opt_slice;
use crate::guard::run_ffi;
use crate::lane::lane::CSiftWbufHeaderData;
use crate::store::shims::{
    sift_f1lt_check_interrupts_try, sift_f1lt_copy_data_page_try, sift_f1lt_jdir_read_page_try,
    sift_f1lt_journal_test_note, sift_f1lt_lane_blocks_try, sift_f1lt_lane_bulkdelete_page_try,
    sift_f1lt_lane_iter_copy_try, sift_f1lt_read_tomb_page_try, sift_f1lt_read_wbuf_hdr_try,
    sift_f1lt_rel_nblocks_try, sift_f1lt_visit_journal_phase,
};
use crate::store::types::CSiftSegEntry;
use crate::tomb::runtime::{CSiftTombLog, CSiftTombPageRead, tomb_corrupt};
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::tomb::as_tomb_slice;
use crate::tomb::write::CPairJournalPageSummaryV1;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_maint::tomb::{
    PjdirError, SIFT_PAGE_PAYLOAD, SIFT_TOMB_CAP, build_journal_summary, chain_step_is_cycle,
    should_skip_journal_page, validate_pjdir_header,
};
use sift_pg_base::host_result;
const JPAGES_SLOTS: usize = 512;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CJournalPageSlot {
    pub generation: u64,
    pub sum: CPairJournalPageSummaryV1,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftJournalPages {
    pub generation: u64,
    pub synced_published: u64,
    pub dir_blk: u32,
    pub dir_pos: u16,
    pub _pad: u16,
    pub page: [CJournalPageSlot; JPAGES_SLOTS],
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftJournalWalk {
    pub rel: *mut HostRel,
    pub pages: *mut CSiftJournalPages,
    pub generation: u64,
    pub remaining: u64,
    pub tag_bits: [u64; 4],
    pub has_tags: bool,
    pub _pad0: [u8; 3],
    pub xmin: u32,
    pub block: u32,
    pub dir_blk: u32,
    pub dir_pos: u16,
    pub _pad1: u16,
    pub ordinal: u32,
    pub pos: u32,
    pub read: CSiftTombPageRead,
}
/// C-ABI `SiftLaneIter` matching `src/core/f1/lane.h` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLaneIter {
    pub index: *mut HostRel,
    pub entry: *const CSiftSegEntry,
    pub head: [u32; SIFT_LANES],
    pub lane: c_int,
    pub nextblk: u32,
    pub blk: u32,
    pub skip: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool>,
    pub skip_arg: *mut c_void,
    pub skipped: bool,
    pub _pad: [u8; 7],
}
const _: () = assert!(size_of::<CSiftLaneIter>() == 88);
const _: () = assert!(size_of::<CItemPointerData>() == 6);
#[derive(Copy, Clone, Debug, Default)]
pub struct CPjdirPageSnapshot {
    pub nrecs: u16,
    pub next: u32,
}
#[inline]
fn jpages_store(pg: &mut CSiftJournalPages, generation: u64, sum: CPairJournalPageSummaryV1) {
    let sl = &mut pg.page[(sum.block as usize) % JPAGES_SLOTS];
    sl.generation = generation;
    sl.sum = sum;
}
#[derive(Debug)]
pub struct SiftRsF1JdirValidateArgs {
    pub rel: *mut HostRel,
    pub blk: u32,
    pub used: u32,
    pub head_flags: u16,
    pub magic: u32,
    pub version: u16,
    pub nrecs: u16,
    pub v2_crc_ok: bool,
}
pub fn sift_rs_f1_jdir_validate(
    SiftRsF1JdirValidateArgs {
        rel,
        blk,
        used,
        head_flags,
        magic,
        version,
        nrecs,
        v2_crc_ok,
    }: SiftRsF1JdirValidateArgs,
) -> Result<(), sift_host::SiftError> {
    match validate_pjdir_header(used, head_flags, magic, version, nrecs, v2_crc_ok) {
        Ok(_) => Ok(()),
        Err(PjdirError::Damaged) => Err(tomb_corrupt(
            rel,
            &format!("Pair journal directory page {blk} is damaged."),
        )),
        Err(PjdirError::BadChecksum) => Err(tomb_corrupt(
            rel,
            &format!("Pair journal directory page {blk} has a bad checksum."),
        )),
    }
}
pub(crate) unsafe fn sift_rs_f1_journal_begin(
    rel: *mut HostRel,
    log: *mut CSiftTombLog,
    xmin: u32,
    tag_bits: *const u64,
    cx: *mut c_void,
    out: *mut *mut CSiftJournalWalk,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f1lt_visit_journal_phase(0);
        let t = log.as_mut().ok_or_else(|| invariant_err("null tomb log"))?;
        let w_ptr = pg_alloc(cx.cast::<HostMemCtx>(), size_of::<CSiftJournalWalk>(), true)?
            .cast::<CSiftJournalWalk>();
        sift_f1lt_visit_journal_phase(1);
        if t.journal_pages.is_null() {
            let jp =
                pg_alloc(t.cxt, size_of::<CSiftJournalPages>(), true)?.cast::<CSiftJournalPages>();
            (*jp).dir_blk = INVALID_BLOCK_NUMBER;
            t.journal_pages = jp.cast();
        }
        let pg = &mut *t.journal_pages.cast::<CSiftJournalPages>();
        sift_f1lt_visit_journal_phase(2);
        if pg.generation != t.generation {
            pg.generation = t.generation;
            pg.dir_blk = t.dir_head;
            pg.dir_pos = 0;
            pg.synced_published = 0;
        } else if pg.dir_blk == INVALID_BLOCK_NUMBER && t.dir_head != INVALID_BLOCK_NUMBER {
            pg.dir_blk = t.dir_head;
            pg.dir_pos = 0;
        }
        if pg.dir_blk != INVALID_BLOCK_NUMBER
            && !(pg.dir_blk == t.dir_tail && pg.synced_published == t.published)
        {
            let (mut blk, mut vis) = (pg.dir_blk, 0u32);
            let mut tmp_ents = [CPairJournalPageSummaryV1::default(); 150];
            while blk != INVALID_BLOCK_NUMBER {
                host_result!(sift_f1lt_check_interrupts_try())?;
                vis = vis.saturating_add(1);
                if vis > 4096 {
                    let nblks = host_out(0u32, |output, err| {
                        sift_f1lt_rel_nblocks_try(rel, output, err)
                    })?;
                    if chain_step_is_cycle(vis, nblks, 4096) {
                        return Err(tomb_corrupt(
                            rel,
                            "The pair journal directory chain forms a loop.",
                        ));
                    }
                }
                let snap = host_out(CPjdirPageSnapshot::default(), |output, err| {
                    sift_f1lt_jdir_read_page_try(crate::tomb::ops::F1ltJdirReadPageRsArgs {
                        rel,
                        generation: t.generation,
                        blk,
                        from_pos: pg.dir_pos,
                        ents_out: tmp_ents.as_mut_ptr(),
                        cap_out: tmp_ents.len() as u16,
                        snap_out: output,
                        err,
                    })
                })?;
                let count = snap.nrecs.saturating_sub(pg.dir_pos) as usize;
                for item in tmp_ents.iter().take(count) {
                    jpages_store(pg, t.generation, *item);
                }
                if snap.next != INVALID_BLOCK_NUMBER {
                    blk = snap.next;
                    pg.dir_blk = snap.next;
                    pg.dir_pos = 0;
                } else {
                    pg.dir_blk = blk;
                    pg.dir_pos = snap.nrecs;
                    break;
                }
            }
            pg.synced_published = t.published;
        }
        let w = &mut *w_ptr;
        w.pages = t.journal_pages.cast();
        w.generation = t.generation;
        w.rel = rel;
        w.remaining = t.published;
        w.block = t.head;
        w.dir_blk = t.dir_head;
        w.xmin = xmin;
        if !tag_bits.is_null() {
            w.has_tags = true;
            let tb = opt_slice(tag_bits, 4);
            w.tag_bits.copy_from_slice(tb);
        }
        if let Some(o) = out.as_mut() {
            *o = w_ptr;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_journal_next(
    walk: *mut CSiftJournalWalk,
    out: *mut *const CSiftTomb,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            sift_f1lt_visit_journal_phase(3);
            let w = walk
                .as_mut()
                .ok_or_else(|| invariant_err("null journal walk"))?;
            let pg = &mut *w.pages;
            let tags_opt = if w.has_tags { Some(&w.tag_bits) } else { None };
            while w.pos == w.read.nent {
                if w.remaining == 0 {
                    if let Some(o) = out.as_mut() {
                        *o = ptr::null();
                    }
                    return Ok(());
                }
                host_result!(sift_f1lt_check_interrupts_try())?;
                w.ordinal = w.ordinal.saturating_add(1);
                let bad_ord = if w.block == INVALID_BLOCK_NUMBER {
                    true
                } else if w.ordinal > 4096 {
                    let nblks = host_out(0u32, |output, err| {
                        sift_f1lt_rel_nblocks_try(w.rel, output, err)
                    })?;
                    chain_step_is_cycle(w.ordinal, nblks, 4096)
                } else {
                    false
                };
                if bad_ord {
                    return Err(tomb_corrupt(
                        w.rel,
                        "The journal chain does not match its header.",
                    ));
                }
                let slot = pg.page[(w.block as usize) % JPAGES_SLOTS];
                let mut have = slot.generation == w.generation && slot.sum.block == w.block;
                let mut sum = slot.sum;
                if !have && w.dir_blk != INVALID_BLOCK_NUMBER {
                    let mut single = CPairJournalPageSummaryV1::default();
                    let snap = host_out(CPjdirPageSnapshot::default(), |output, err| {
                        sift_f1lt_jdir_read_page_try(crate::tomb::ops::F1ltJdirReadPageRsArgs {
                            rel: w.rel,
                            generation: w.generation,
                            blk: w.dir_blk,
                            from_pos: w.dir_pos,
                            ents_out: &mut single,
                            cap_out: 1,
                            snap_out: output,
                            err,
                        })
                    })?;
                    if w.dir_pos >= snap.nrecs {
                        w.dir_blk = snap.next;
                        w.dir_pos = 0;
                        have = false;
                    } else {
                        sum = single;
                        w.dir_pos += 1;
                        jpages_store(pg, w.generation, sum);
                        if w.dir_pos >= snap.nrecs {
                            w.dir_blk = snap.next;
                            w.dir_pos = 0;
                        }
                        have = sum.block == w.block;
                    }
                }
                if have
                    && sum.nent > 0
                    && sum.next != INVALID_BLOCK_NUMBER
                    && u64::from(sum.nent) <= w.remaining
                    && should_skip_journal_page(w.xmin, w.has_tags, tags_opt, &sum.to_rs())
                {
                    w.remaining -= u64::from(sum.nent);
                    w.block = sum.next;
                    sift_f1lt_journal_test_note(0, 0, 1);
                    continue;
                }
                sift_pg_base::guard::call_host(|__err| {
                    sift_f1lt_read_tomb_page_try(crate::tomb::ops::F1ltReadTombPageRsArgs {
                        rel: w.rel,
                        generation: w.generation,
                        blk: w.block,
                        from: 0,
                        published: false,
                        remaining: w.remaining,
                        read_out: &mut w.read,
                        err: __err,
                    })
                })?;
                let read_n = (w.read.nent as usize).min(SIFT_TOMB_CAP);
                let rs_sum = build_journal_summary(
                    w.block,
                    w.read.next,
                    as_tomb_slice(&w.read.entries[..read_n]),
                );
                jpages_store(pg, w.generation, CPairJournalPageSummaryV1::from_rs(rs_sum));
                w.read.nent = w.remaining.min(u64::from(w.read.nent)) as u32;
                w.remaining -= u64::from(w.read.nent);
                w.block = w.read.next;
                w.pos = 0;
                sift_f1lt_journal_test_note(1, u64::from(w.read.nent), 0);
            }
            let idx = w.pos as usize;
            w.pos += 1;
            if let Some(o) = out.as_mut() {
                *o = &w.read.entries[idx];
            }
            Ok(())
        };
        run_ffi(err, _f)
    }
}
/* ---- Lane iterator & bulkdelete ---- */
pub(crate) unsafe fn sift_rs_f1_lane_iter_init(
    it: *mut CSiftLaneIter,
    index: *mut HostRel,
    entry: *const CSiftSegEntry,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let iter = it.as_mut().ok_or_else(|| invariant_err("null lane iter"))?;
        let hdr = host_out(CSiftWbufHeaderData::default(), |output, err| {
            sift_f1lt_read_wbuf_hdr_try(index, entry, &mut *output, err)
        })?;
        *iter = CSiftLaneIter {
            index,
            entry,
            head: [INVALID_BLOCK_NUMBER; SIFT_LANES],
            lane: 0,
            nextblk: INVALID_BLOCK_NUMBER,
            blk: 0,
            skip: None,
            skip_arg: ptr::null_mut(),
            skipped: false,
            _pad: [0; 7],
        };
        for (dst, lane) in iter.head.iter_mut().zip(hdr.lanes.iter()) {
            *dst = lane.head;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_lane_iter_next(
    it: *mut CSiftLaneIter,
    dst: *mut u8,
    hdrsize: usize,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let iter = it.as_mut().ok_or_else(|| invariant_err("null lane iter"))?;
        let mut blk = iter.nextblk;
        while blk == INVALID_BLOCK_NUMBER && (iter.lane as usize) < SIFT_LANES {
            blk = iter.head[iter.lane as usize];
            iter.lane += 1;
        }
        if blk == INVALID_BLOCK_NUMBER {
            if let Some(o) = out.as_mut() {
                *o = false;
            }
            return Ok(());
        }
        let nextblk = host_out(INVALID_BLOCK_NUMBER, |output, eb| {
            sift_f1lt_lane_iter_copy_try(crate::lane::ops::F1ltLaneIterCopyRsArgs {
                index: iter.index,
                e: iter.entry,
                blk,
                hdrsize,
                dst,
                skip: iter.skip,
                skip_arg: iter.skip_arg,
                skipped_out: &mut iter.skipped,
                next_out: output,
                err: eb,
            })
        })?;
        iter.blk = blk;
        iter.nextblk = nextblk;
        if let Some(o) = out.as_mut() {
            *o = true;
        }
        Ok(())
    }
}
pub(crate) struct SiftRsF1LaneBulkdeleteArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) entry: *const CSiftSegEntry,
    pub(crate) hdrsize: usize,
    pub(crate) minrec: usize,
    pub(crate) scratch: *mut u8,
    pub(crate) collect:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut usize, *mut CItemPointerData) -> c_int,
    pub(crate) flag: unsafe extern "C" fn(*mut c_void, usize),
    pub(crate) arg: *mut c_void,
    pub(crate) cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    pub(crate) cbstate: *mut c_void,
    pub(crate) live_out: *mut i64,
    pub(crate) removed_out: *mut i64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f1_lane_bulkdelete(
    SiftRsF1LaneBulkdeleteArgs {
        index,
        entry,
        hdrsize,
        minrec,
        scratch,
        collect,
        flag,
        arg,
        cb,
        cbstate,
        live_out,
        removed_out,
        err,
    }: SiftRsF1LaneBulkdeleteArgs,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let seg = entry
                .as_ref()
                .ok_or_else(|| invariant_err("null seg entry"))?;
            let mut nb: c_int = 0;
            let blks_ptr: *mut u32 = host_out(ptr::null_mut(), |output, err| {
                sift_f1lt_lane_blocks_try(index, entry, &mut nb, output, &mut *err)
            })?;
            let cap = (SIFT_PAGE_PAYLOAD / minrec.max(1)).max(1);
            let mut offs = vec![0usize; cap];
            let mut tids = vec![CItemPointerData::default(); cap];
            let mut total_removed = 0i64;
            let mut total_live = 0i64;
            let blks = opt_slice(blks_ptr, nb.max(0) as usize).to_vec();
            pg_free(blks_ptr);
            for blk in blks {
                sift_pg_base::host_result!(sift_f1lt_copy_data_page_try(
                    index,
                    blk,
                    seg.generation,
                    hdrsize,
                    scratch
                ))?;
                let (mut live_page, mut rem_page) = (0i64, 0i64);
                sift_pg_base::guard::call_host(|__err| {
                    sift_f1lt_lane_bulkdelete_page_try(
                        crate::lane::ops::F1ltLaneBulkdeletePageRsArgs {
                            index,
                            blk,
                            scratch,
                            collect,
                            flag,
                            arg,
                            cb,
                            cbstate,
                            offs: offs.as_mut_ptr(),
                            tids: tids.as_mut_ptr(),
                            live_added: &mut live_page,
                            removed_out: &mut rem_page,
                            err: __err,
                        },
                    )
                })?;
                total_live += live_page;
                total_removed += rem_page;
                host_result!(sift_f1lt_check_interrupts_try())?;
            }
            if let Some(o) = live_out.as_mut() {
                *o = total_live;
            }
            if let Some(o) = removed_out.as_mut() {
                *o = total_removed;
            }
            Ok(())
        };
        run_ffi(err, _f)
    }
}
