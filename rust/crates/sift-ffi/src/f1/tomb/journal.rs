//! Live C-ABI cutover for pair-journal directory walk, journal validation, and lane
//! iterator / bulkdelete operations (`src/core/f1/lane_tomb_pg*.c`), backed by `sift-maint::tomb_ops`.

use crate::f1::store::shims::{
    sift_f1lt_check_interrupts_try, sift_f1lt_copy_data_page_try, sift_f1lt_jdir_read_page_try,
    sift_f1lt_journal_test_note, sift_f1lt_lane_blocks_try, sift_f1lt_lane_bulkdelete_page_try,
    sift_f1lt_lane_iter_copy_try, sift_f1lt_read_tomb_page_try, sift_f1lt_read_wbuf_hdr_try,
    sift_f1lt_rel_nblocks_try, sift_f1lt_visit_journal_phase,
};
use crate::f1::tomb::tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_maint::tomb_ops::{
    PjdirError, SIFT_PAGE_PAYLOAD, SIFT_TOMB_CAP, build_journal_summary, chain_step_is_cycle,
    should_skip_journal_page, validate_pjdir_header,
};

use crate::f1::common::invariant_err;
use crate::f1::common::pg_alloc_u8 as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::consts::SIFT_LANES;
use crate::f1::lane::lane::CSiftWbufHeaderData;
use crate::f1::store::types::CSiftSegEntry;
use crate::f1::tomb::runtime::{CSiftTombLog, CSiftTombPageRead, tomb_corrupt};
use crate::f1::tomb::tomb::as_tomb_slice;
use crate::f1::tomb::write::CPairJournalPageSummaryV1;
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice};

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
    pub rel: *mut c_void,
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
    pub index: *mut c_void,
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

#[repr(C)]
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

/// Validates a pair-journal directory page header in safe Rust; raises `tomb_corrupt` on failure.
///
/// # Safety
/// `rel` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_f1_jdir_validate(
    rel: *mut c_void,
    blk: u32,
    used: u32,
    head_flags: u16,
    magic: u32,
    version: u16,
    nrecs: u16,
    v2_crc_ok: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
    })
}

/// FFI entrypoint for `sift_journal_begin`.
///
/// # Safety
/// `rel`, `log`, `cx`, `out` must be valid; `tag_bits` may be null.
pub(crate) unsafe fn sift_rs_f1_journal_begin(
    rel: *mut c_void,
    log: *mut CSiftTombLog,
    xmin: u32,
    tag_bits: *const u64,
    cx: *mut c_void,
    out: *mut *mut CSiftJournalWalk,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: updates visit counter.
        unsafe { sift_f1lt_visit_journal_phase(0) };
        // SAFETY: `log` is valid.
        let t = unsafe { log.as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: allocates walk state in `cx`.
        let w_ptr =
            unsafe { pg_alloc(cx.cast::<HostMemCtx>(), size_of::<CSiftJournalWalk>(), true)? }
                .cast::<CSiftJournalWalk>();
        // SAFETY: updates visit counter for `jpages`.
        unsafe { sift_f1lt_visit_journal_phase(1) };
        if t.journal_pages.is_null() {
            // SAFETY: allocates 512-slot page cache in `t.cxt`.
            let jp = unsafe {
                pg_alloc(
                    t.cxt.cast::<HostMemCtx>(),
                    size_of::<CSiftJournalPages>(),
                    true,
                )?
            }
            .cast::<CSiftJournalPages>();
            // SAFETY: `jp` is newly allocated.
            unsafe { (*jp).dir_blk = INVALID_BLOCK_NUMBER };
            t.journal_pages = jp.cast();
        }
        // SAFETY: `t.journal_pages` is valid.
        let pg = unsafe { &mut *t.journal_pages.cast::<CSiftJournalPages>() };
        // SAFETY: updates visit counter for dir sync.
        unsafe { sift_f1lt_visit_journal_phase(2) };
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
            let mut blk = pg.dir_blk;
            let mut vis = 0u32;
            let mut tmp_ents = [CPairJournalPageSummaryV1::default(); 150];
            while blk != INVALID_BLOCK_NUMBER {
                // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
                host_try(|eb| unsafe { sift_f1lt_check_interrupts_try(eb) })?;
                vis = vis.saturating_add(1);
                if vis > 4096 {
                    let mut nblks = 0u32;
                    // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
                    host_try(|eb| unsafe { sift_f1lt_rel_nblocks_try(rel, &mut nblks, eb) })?;
                    if chain_step_is_cycle(vis, nblks, 4096) {
                        return Err(tomb_corrupt(
                            rel,
                            "The pair journal directory chain forms a loop.",
                        ));
                    }
                }
                let mut snap = CPjdirPageSnapshot::default();
                host_try(|eb| {
                    // SAFETY: reads validated pjdir page entries from `pg.dir_pos..nrecs`.
                    unsafe {
                        sift_f1lt_jdir_read_page_try(
                            rel,
                            t.generation,
                            blk,
                            pg.dir_pos,
                            tmp_ents.as_mut_ptr(),
                            tmp_ents.len() as u16,
                            &mut snap,
                            eb,
                        )
                    }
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
        // SAFETY: initializes walk fields.
        let w = unsafe { &mut *w_ptr };
        w.pages = t.journal_pages.cast();
        w.generation = t.generation;
        w.rel = rel;
        w.remaining = t.published;
        w.block = t.head;
        w.dir_blk = t.dir_head;
        w.xmin = xmin;
        if !tag_bits.is_null() {
            w.has_tags = true;
            // SAFETY: `tag_bits` holds 4 u64 words.
            let tb = unsafe { opt_slice(tag_bits, 4) };
            w.tag_bits.copy_from_slice(tb);
        }
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = w_ptr;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_journal_next`.
///
/// # Safety
/// `walk`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_journal_next(
    walk: *mut CSiftJournalWalk,
    out: *mut *const CSiftTomb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: updates visit counter.
        unsafe { sift_f1lt_visit_journal_phase(3) };
        // SAFETY: `walk` and `walk.pages` are valid.
        let w = unsafe { walk.as_mut() }.ok_or_else(|| invariant_err("null journal walk"))?;
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        let pg = unsafe { &mut *w.pages };
        let tags_opt = if w.has_tags { Some(&w.tag_bits) } else { None };
        while w.pos == w.read.nent {
            if w.remaining == 0 {
                // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
                if let Some(o) = unsafe { out.as_mut() } {
                    *o = ptr::null();
                }
                return Ok(());
            }
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            host_try(|eb| unsafe { sift_f1lt_check_interrupts_try(eb) })?;
            w.ordinal = w.ordinal.saturating_add(1);
            let bad_ord = if w.block == INVALID_BLOCK_NUMBER {
                true
            } else if w.ordinal > 4096 {
                let mut nblks = 0u32;
                // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
                host_try(|eb| unsafe { sift_f1lt_rel_nblocks_try(w.rel, &mut nblks, eb) })?;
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
                let mut snap = CPjdirPageSnapshot::default();
                host_try(|eb| {
                    // SAFETY: reads 1 entry at `w.dir_pos` from `w.dir_blk`.
                    unsafe {
                        sift_f1lt_jdir_read_page_try(
                            w.rel,
                            w.generation,
                            w.dir_blk,
                            w.dir_pos,
                            &mut single,
                            1,
                            &mut snap,
                            eb,
                        )
                    }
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
                // SAFETY: updates SIFT_TESTING counters.
                unsafe { sift_f1lt_journal_test_note(0, 0, 1) };
                continue;
            }
            host_try(|eb| {
                // SAFETY: reads tombstone page `w.block`.
                unsafe {
                    sift_f1lt_read_tomb_page_try(
                        w.rel,
                        w.generation,
                        w.block,
                        0,
                        false,
                        w.remaining,
                        &mut w.read,
                        eb,
                    )
                }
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
            // SAFETY: updates SIFT_TESTING counters.
            unsafe { sift_f1lt_journal_test_note(1, u64::from(w.read.nent), 0) };
        }
        let idx = w.pos as usize;
        w.pos += 1;
        // SAFETY: `idx < w.read.nent <= SIFT_TOMB_CAP`.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = &w.read.entries[idx];
        }
        Ok(())
    })
}

/* ---- Lane iterator & bulkdelete ---- */

/// FFI entrypoint for `sift_lane_iter_init`.
///
/// # Safety
/// `it`, `index`, `entry` must be valid.
pub(crate) unsafe fn sift_rs_f1_lane_iter_init(
    it: *mut CSiftLaneIter,
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `it` is valid.
        let iter = unsafe { it.as_mut() }.ok_or_else(|| invariant_err("null lane iter"))?;
        let mut hdr = CSiftWbufHeaderData::default();
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        host_try(|eb| unsafe { sift_f1lt_read_wbuf_hdr_try(index, entry, &mut hdr, eb) })?;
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
    })
}

/// FFI entrypoint for `sift_lane_iter_next`.
///
/// # Safety
/// `it`, `dst` (`BLCKSZ` bytes), `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_lane_iter_next(
    it: *mut CSiftLaneIter,
    dst: *mut u8,
    hdrsize: usize,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `it` is valid.
        let iter = unsafe { it.as_mut() }.ok_or_else(|| invariant_err("null lane iter"))?;
        let mut blk = iter.nextblk;
        while blk == INVALID_BLOCK_NUMBER && (iter.lane as usize) < SIFT_LANES {
            blk = iter.head[iter.lane as usize];
            iter.lane += 1;
        }
        if blk == INVALID_BLOCK_NUMBER {
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = false;
            }
            return Ok(());
        }
        let mut nextblk = INVALID_BLOCK_NUMBER;
        host_try(|eb| {
            // SAFETY: copies page `blk` (or head only if skipped) and reads `next`.
            unsafe {
                sift_f1lt_lane_iter_copy_try(
                    iter.index,
                    iter.entry,
                    blk,
                    hdrsize,
                    dst,
                    iter.skip,
                    iter.skip_arg,
                    &mut iter.skipped,
                    &mut nextblk,
                    eb,
                )
            }
        })?;
        iter.blk = blk;
        iter.nextblk = nextblk;
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_lane_bulkdelete`.
///
/// # Safety
/// All pointers and callbacks must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_lane_bulkdelete(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    hdrsize: usize,
    minrec: usize,
    scratch: *mut u8,
    collect: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut usize,
        *mut CItemPointerData,
    ) -> c_int,
    flag: unsafe extern "C" fn(*mut c_void, usize),
    arg: *mut c_void,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    live_out: *mut i64,
    removed_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `entry` is valid.
        let seg = unsafe { entry.as_ref() }.ok_or_else(|| invariant_err("null seg entry"))?;
        let mut nb: c_int = 0;
        let mut blks_ptr: *mut u32 = ptr::null_mut();
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        host_try(|eb| unsafe {
            sift_f1lt_lane_blocks_try(index, entry, &mut nb, &mut blks_ptr, eb)
        })?;
        let cap = (SIFT_PAGE_PAYLOAD / minrec.max(1)).max(1);
        let mut offs = vec![0usize; cap];
        let mut tids = vec![CItemPointerData::default(); cap];
        let mut total_removed = 0i64;
        let mut total_live = 0i64;
        // SAFETY: `blks_ptr` holds `nb` block numbers.
        let blks = unsafe { opt_slice(blks_ptr, nb.max(0) as usize) }.to_vec();
        // SAFETY: frees `blks_ptr`.
        unsafe { pg_free(blks_ptr.cast()) };
        for blk in blks {
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            host_try(|eb| unsafe {
                sift_f1lt_copy_data_page_try(index, blk, seg.generation, hdrsize, scratch, eb)
            })?;
            let (mut live_page, mut rem_page) = (0i64, 0i64);
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            host_try(|eb| unsafe {
                sift_f1lt_lane_bulkdelete_page_try(
                    index,
                    blk,
                    scratch,
                    collect,
                    flag,
                    arg,
                    cb,
                    cbstate,
                    offs.as_mut_ptr(),
                    tids.as_mut_ptr(),
                    &mut live_page,
                    &mut rem_page,
                    eb,
                )
            })?;
            total_live += live_page;
            total_removed += rem_page;
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            host_try(|eb| unsafe { sift_f1lt_check_interrupts_try(eb) })?;
        }
        // SAFETY: writes outputs.
        unsafe {
            if let Some(o) = live_out.as_mut() {
                *o = total_live;
            }
            if let Some(o) = removed_out.as_mut() {
                *o = total_removed;
            }
        }
        Ok(())
    })
}
