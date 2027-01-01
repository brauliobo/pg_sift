pub(super) use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::abi::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE};
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::edit::{PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_alloc_meta, sift_uncommitted_guard_abort_quiet,
    sift_uncommitted_guard_disarm, sift_uncommitted_guard_init,
};
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::{new_gen_inner, part_tail_commit_heads_inner};
use crate::f2::manifest::mf::rt_read::lock_part_inner;
use crate::f2::manifest::page::Page;
use crate::f2::storage::abi::base::CPendDelRec;
pub(super) use crate::f2::storage::abi::consts::{MAX_GENERIC_XLOG_PAGES, WALK_MAX};
use crate::f2::storage::build::bl::page_mut;
use crate::f2::storage::build::du::{WriteDeletes, buf_page_and_blk, mf_part_tail_read_res, unlock_release_buf};
use crate::f2::storage::l0::del::pend::{CMetaNew, pd_held, sift_r3_pend_del_stamp};
use crate::f2::storage::l0::del::pend_xlog::{pd_append, sift_pd_encode, sift_pd_range_meta};
use crate::f2::storage::l0::del::route_slab::sift_r3_pend_del_chain_ready_at;
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelPageData, CXlPdAppend, SIFT_PD_CHAIN_ALL, SIFT_PEND_DEL_CAP,
    SIFT_PEND_DEL_FOLD_PAGES, SIFT_PEND_DEL_PAGES_MASK, SIFT_PEND_DEL_PAGES_SHIFT, SIFT_PEND_DEL_REV,
    SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_MASK,
};
use crate::f2::storage::l0::delvec::CChainStamp;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
#[inline]
fn pd_set_chain_pages(flags: u16, pages: c_int) -> u16 {
    let clamped = pages.clamp(0, 255) as u16;
    (flags & !SIFT_PEND_DEL_PAGES_MASK) | (clamped << SIFT_PEND_DEL_PAGES_SHIFT)
}
#[inline]
fn pd_chain_pages(flags: u16) -> c_int {
    i32::from((flags & SIFT_PEND_DEL_PAGES_MASK) >> SIFT_PEND_DEL_PAGES_SHIFT)
}
#[inline]
pub(super) unsafe fn pd_hdr(page: *const u8) -> CPendDelPageData {
    unsafe { *page.add(24).cast::<CPendDelPageData>() }
}
#[inline]
unsafe fn pd_put(page: *const u8, recs: &[CPendDelRec], rec: &mut CXlPdAppend, enc: &mut [CPendDelRec]) -> usize {
    let room = SIFT_PEND_DEL_CAP.saturating_sub(pd_held(unsafe { opt_slice(page, sift_abi::pg::BLCKSZ) }));
    let count = usize::from(unsafe { pd_hdr(page) }.nrecs);
    let (take, held) = sift_pd_encode(recs, room, count, Some(enc));
    rec.take = take as u16;
    rec.held = held as u16;
    sift_pd_range_meta(recs, rec);
    take
}
unsafe fn pd_room(page: *const u8, recs: &[CPendDelRec], waiting: u16) -> usize {
    let hdr = unsafe { pd_hdr(page) };
    if (hdr.flags & SIFT_PEND_DEL_SETTLED) != 0 || (hdr.flags & SIFT_PEND_DEL_WAIT_MASK) != waiting {
        return 0;
    }
    let room = SIFT_PEND_DEL_CAP.saturating_sub(pd_held(unsafe { opt_slice(page, sift_abi::pg::BLCKSZ) }));
    sift_pd_encode(recs, room, usize::from(hdr.nrecs), None).0
}
pub(crate) unsafe fn meta_new_inner(rel: *mut sift_abi::HostRel, guard: *mut c_void) -> Result<CMetaNew, SiftError> {
    let rel_ref = unsafe { &*rel };
    let blk = sift_rs_uncommitted_guard_alloc_meta(unsafe { guard.cast::<CSiftUncommittedGuard>().as_mut() }, rel_ref)?;
    let gen_id = new_gen_inner(rel_ref, 1)?;
    Ok(CMetaNew { blk, _pad: 0, gen_id })
}
fn lock_pd_page_buf(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    part_id: u32,
    mode: c_int,
) -> Result<(c_int, *mut u8), SiftError> {
    let mut r = WriteDeletes { oid: blk, block: part_id, ..WriteDeletes::new(2, mode, rel) };
    unsafe { r.pending_result()? };
    Ok((r.result_code, r.snapshot.cast()))
}
unsafe fn pd_tail_of(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    head: u32,
    pages: &mut c_int,
) -> Result<u32, SiftError> {
    let mut blk = head;
    *pages = 0;
    let mut steps: u32 = 0;
    loop {
        steps += 1;
        if steps > WALK_MAX {
            return Err(crate::f2::storage::common::corrupt_err("the pending deletes chain exceeds walk limit"));
        }
        let (buf, pg) = lock_pd_page_buf(rel, blk, part_id, BUFFER_LOCK_SHARE)?;
        let next = unsafe { pd_hdr(pg).next_or_prev_blk };

        unlock_release_buf(buf);
        *pages += 1;
        if next == INVALID_BLOCK_NUMBER {
            return Ok(blk);
        }
        blk = next;
    }
}
unsafe fn pd_append_target(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    head: u32,
    pages: &mut c_int,
) -> Result<(c_int, *mut u8), SiftError> {
    unsafe {
        let (buf, pg) = lock_pd_page_buf(rel, head, part_id, BUFFER_LOCK_EXCLUSIVE)?;
        let flags = pd_hdr(pg).flags;
        if (flags & SIFT_PEND_DEL_REV) != 0 {
            *pages = pd_chain_pages(flags);
            return Ok((buf, pg));
        }

        unlock_release_buf(buf);
        let tail = pd_tail_of(rel, part_id, head, pages)?;
        lock_pd_page_buf(rel, tail, part_id, BUFFER_LOCK_EXCLUSIVE)
    }
}
fn is_fold_due(
    rel: &HostRel,
    entry: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    head: Option<&PgBuf>,
) -> Result<bool, SiftError> {
    let (entry, tail) = (ptr::from_ref(entry).cast(), ptr::from_ref(tail).cast());
    let head = head.map_or(ptr::null(), |head| head.page().as_ptr());
    let (pages, mut due) = (SIFT_PEND_DEL_FOLD_PAGES, false);
    // SAFETY: the relation is open, and the entry, its tail and the page are live.
    unsafe {
        let blocked = ptr::null_mut();
        sift_r3_pend_del_chain_ready_at(rel.as_ptr(), entry, tail, head, pages, 0, false, false, blocked, &mut due)
    }?;
    Ok(due)
}
fn has_room_for(page: &PgBuf, recs: &[CPendDelRec]) -> bool {
    // SAFETY: `page` holds pending deletes and is locked.
    unsafe { pd_room(page.page().as_ptr(), recs, 0) == recs.len() }
}
/// The page that takes the next deletes of the partition, locked.
fn dels_page(rel: &HostRel, part_id: u64, head: u32) -> Result<PgBuf, SiftError> {
    // SAFETY: the relation is open, and the buffer comes back locked.
    unsafe { Ok(PgBuf::from_raw(pd_append_target(rel.as_ptr(), part_id as u32, head, &mut 0)?.0)) }
}
/// Whether [`add_dels`] or [`start_dels`] can take `recs` without a new page, and the deletes are not to be folded first.
pub(crate) fn dels_fit(
    rel: &HostRel,
    entry: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    recs: &[CPendDelRec],
) -> Result<bool, SiftError> {
    if tail.pd_head == INVALID_BLOCK_NUMBER {
        return Ok(sift_pd_encode(recs, SIFT_PEND_DEL_CAP, 0, None).0 == recs.len());
    }
    let page = dels_page(rel, entry.part_id, tail.pd_head)?;
    if !has_room_for(&page, recs) {
        return Ok(false);
    }
    let head = Some(page).filter(|page| page.block() == tail.pd_head);
    Ok(!is_fold_due(rel, entry, tail, head.as_ref())?)
}
/// The page of the pending deletes of a partition that takes more.
#[derive(Debug)]
pub(crate) enum DelsPage {
    Locked(PgBuf),
    /// The deletes are to be folded first, or need a new page.
    Full,
    /// A chain of the old form, where it is the last page and not the first.
    Forward,
}
/// Locks the first page of the pending deletes of a partition for [`add_dels`].
pub(crate) fn lock_dels(
    rel: &HostRel,
    entry: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    recs: &[CPendDelRec],
) -> Result<DelsPage, SiftError> {
    let part_id = entry.part_id as u32;
    // SAFETY: the relation is open, and the buffer comes back locked.
    let page =
        unsafe { PgBuf::from_raw(lock_pd_page_buf(rel.as_ptr(), tail.pd_head, part_id, BUFFER_LOCK_EXCLUSIVE)?.0) };
    // SAFETY: the page holds pending deletes and is locked.
    if unsafe { pd_hdr(page.page().as_ptr()) }.flags & SIFT_PEND_DEL_REV == 0 {
        return Ok(DelsPage::Forward);
    }
    let takes = has_room_for(&page, recs) && !is_fold_due(rel, entry, tail, Some(&page))?;
    Ok(if takes { DelsPage::Locked(page) } else { DelsPage::Full })
}
fn put_dels(page: &mut Page, rec: &CXlPdAppend, enc: &[CPendDelRec]) -> Result<(), SiftError> {
    // SAFETY: `enc` holds the records, which are plain values.
    let encoded = unsafe { opt_slice(enc.as_ptr().cast::<u8>(), usize::from(rec.held) * size_of::<CPendDelRec>()) };
    pd_append(rec, encoded).ready(page)?.apply();
    Ok(())
}
fn pd_build_new_rec(
    page: CMetaNew,
    part_id: u64,
    add_flags: u16,
    recs: &[CPendDelRec],
    enc: &mut [CPendDelRec; SIFT_PEND_DEL_CAP],
) -> (CXlPdAppend, usize) {
    let mut rec = CXlPdAppend {
        gen_id: page.gen_id,
        part_id: part_id as u32,
        prev_blk: INVALID_BLOCK_NUMBER,
        add_flags,
        is_new: 1,
        ..CXlPdAppend::default()
    };
    let (took, held) = sift_pd_encode(recs, SIFT_PEND_DEL_CAP, 0, Some(enc));
    rec.take = took as u16;
    rec.held = held as u16;
    sift_pd_range_meta(recs, &mut rec);
    (rec, took)
}
/// Starts the pending deletes of a partition with `recs`, on a new page.
pub(crate) fn start_dels(
    log: &mut PgXlog<'_>,
    rel: &HostRel,
    page: CMetaNew,
    part_id: u64,
    recs: &[CPendDelRec],
) -> Result<(), SiftError> {
    let flags = pd_set_chain_pages(SIFT_PEND_DEL_REV, 1);
    let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
    let (rec, took) = pd_build_new_rec(page, part_id, flags, recs, &mut enc);
    if took != recs.len() {
        return Err(SiftError::invariant("the first page of pending deletes holds all of its records"));
    }
    let slot = log.register_new(PgBuf::new_blk(rel, page.blk)?)?;
    put_dels(log.page_mut(slot), &rec, &enc)
}
/// Adds `recs` to the pending deletes of a partition, for which [`dels_fit`] or [`lock_dels`] found room.
pub(crate) fn add_dels(
    log: &mut PgXlog<'_>,
    rel: &HostRel,
    part_id: u64,
    head: u32,
    locked: Option<PgBuf>,
    recs: &[CPendDelRec],
) -> Result<PageSlot, SiftError> {
    let page = locked.map_or_else(|| dels_page(rel, part_id, head), Ok)?;
    let (mut rec, mut enc) = (CXlPdAppend::default(), [CPendDelRec::default(); SIFT_PEND_DEL_CAP]);
    // SAFETY: the page holds pending deletes and is locked, and `enc` has room for a page of records.
    if unsafe { pd_put(page.page().as_ptr(), recs, &mut rec, &mut enc) } != recs.len() {
        return Err(SiftError::invariant("pending deletes fit after the check under the lock of the partition"));
    }
    let slot = log.register(page)?;
    put_dels(log.page_mut(slot), &rec, &enc)?;
    Ok(slot)
}

pub(super) unsafe fn write_new_pages_inner(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    head: &mut u32,
    pages: *mut c_int,
    count_pages: bool,
    flags: u16,
    recs: &[CPendDelRec],
    guard: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut pool = vec![CPendDelRec::default(); MAX_GENERIC_XLOG_PAGES * SIFT_PEND_DEL_CAP];
        let mut done = 0;
        while recs.len() > done {
            let mut batch = [CXlPdAppend::default(); MAX_GENERIC_XLOG_PAGES];
            let mut meta = [CMetaNew::default(); MAX_GENERIC_XLOG_PAGES];
            let mut enc_ptrs: [*const CPendDelRec; MAX_GENERIC_XLOG_PAGES] = [ptr::null(); MAX_GENERIC_XLOG_PAGES];
            let mut nb: usize = 0;
            for out in pool.chunks_exact_mut(SIFT_PEND_DEL_CAP) {
                if done == recs.len() {
                    break;
                }
                let cur_recs = &recs[done..];
                let (take, held) = sift_pd_encode(cur_recs, SIFT_PEND_DEL_CAP, 0, Some(out));
                let count = if count_pages {
                    *pages += 1;
                    *pages
                } else {
                    1
                };
                meta[nb] = meta_new_inner(rel, guard)?;
                batch[nb] = CXlPdAppend {
                    gen_id: meta[nb].gen_id,
                    part_id,
                    prev_blk: *head,
                    take: take as u16,
                    held: held as u16,
                    add_flags: pd_set_chain_pages(SIFT_PEND_DEL_REV | flags, count),
                    is_new: 1,
                    min_xid: 0,
                    max_xid: 0,
                };

                sift_pd_range_meta(cur_recs, &mut batch[nb]);
                enc_ptrs[nb] = out.as_ptr();
                *head = meta[nb].blk;
                done += take;
                nb += 1;
            }
            let mut r = WriteDeletes {
                snapshot: crate::host::input_ptr(meta.as_ptr()),
                page: batch.as_mut_ptr().cast(),
                records: crate::host::input_ptr(enc_ptrs.as_ptr()),
                ..WriteDeletes::new(0, nb as i32, rel)
            };
            r.pending_result()?;
        }
        Ok(())
    }
}

pub(super) unsafe fn write_chain_pages_inner(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    entry: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    key_lo: *const u8,
    head: u32,
    pages: *mut c_int,
    count_pages: bool,
    flags: u16,
    recs: &[CPendDelRec],
    commit: bool,
) -> Result<u32, SiftError> {
    unsafe {
        let mut guard: CSiftUncommittedGuard = sift_pg_base::zero::FromZeros::new_zeroed();

        sift_uncommitted_guard_init(&mut guard, rel);
        let mut committed = false;
        let mut cur = head;
        let res = (|| -> Result<(), SiftError> {
            write_new_pages_inner(
                rel,
                part_id as u32,
                &mut cur,
                pages,
                count_pages,
                flags,
                recs,
                (&raw mut guard).cast(),
            )?;

            if commit {
                let mut st = CChainStamp::default();
                if cur != INVALID_BLOCK_NUMBER {
                    { sift_r3_pend_del_stamp(&*rel, part_id, cur, SIFT_PD_CHAIN_ALL, &mut st) }?;
                }
                let edit = CSiftManifestEdit {
                    part_id,
                    key_lo,
                    set_pend_del: true,
                    new_pend_del_blk: cur,
                    new_pend_del_pages: st.pages,
                    new_pend_del_recs: st.count,
                    committed: &mut committed,
                    ..CSiftManifestEdit::default()
                };

                part_tail_commit_heads_inner(&*rel, entry.cast(), tv.cast(), &edit)?;
            }
            Ok(())
        })();
        if res.is_ok() || { ptr::read_volatile(&committed) } {
            sift_uncommitted_guard_disarm(&mut guard);
        } else {
            sift_uncommitted_guard_abort_quiet(&mut guard);
        }
        res?;
        Ok(cur)
    }
}

unsafe fn extend_chain_inner(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    entry: &CPartitionEntryBuf,
    tv: &CPartTailViewBuf,
    key_lo: *const u8,
    head: &mut u32,
    buf: c_int,
    pages: &mut c_int,
    recs: &[CPendDelRec],
    waiting: u16,
) -> Result<usize, SiftError> {
    unsafe {
        let (pg, old) = buf_page_and_blk(buf);
        let rev = ({ pd_hdr(pg).flags } & SIFT_PEND_DEL_REV) != 0;

        unlock_release_buf(buf);
        if rev {
            *head = write_chain_pages_inner(rel, part_id, entry, tv, key_lo, *head, pages, true, waiting, recs, true)?;
            return Ok(recs.len());
        }
        let page = meta_new_inner(rel, ptr::null_mut())?;
        let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
        let (rec, take) = pd_build_new_rec(page, part_id, waiting, recs, &mut enc);
        let mut wr = WriteDeletes {
            oid: page.blk,
            snapshot: crate::host::input_ptr(&raw const rec),
            page: crate::host::input_ptr(enc.as_ptr()),
            ..WriteDeletes::new(5, 0, rel)
        };
        wr.pending_result()?;
        let mut lr =
            WriteDeletes { oid: part_id as u32, block: old, part_id: page.blk, ..WriteDeletes::new(6, 0, rel) };
        lr.pending_result()?;
        *pages += 1;
        Ok(take)
    }
}
pub(super) unsafe fn pend_del_append_inner(
    rel: *mut sift_abi::HostRel,
    mut part_id: u64,
    key_lo: *const u8,
    mut recs: &[CPendDelRec],
    waiting: u16,
) -> Result<c_int, SiftError> {
    unsafe {
        let key = &*key_lo.cast::<[u8; 40]>();
        let (entry_wire, _lock) = lock_part_inner(&*rel, &mut part_id, key)?;
        let entry_buf: CPartitionEntryBuf = ptr::read((&raw const entry_wire).cast());
        let mut tv_buf = CPartTailViewBuf([0u8; 264]);
        mf_part_tail_read_res(&*rel, entry_buf.0.as_ptr(), tv_buf.0.as_mut_ptr())?;
        let mut head = tv_buf.pd_head();
        let mut pages: c_int = 0;
        while !recs.is_empty() {
            let take = if head == INVALID_BLOCK_NUMBER {
                head = write_chain_pages_inner(
                    rel, part_id, &entry_buf, &tv_buf, key_lo, head, &mut pages, true, waiting, recs, true,
                )?;
                recs.len()
            } else {
                let (buf, pg) = pd_append_target(rel, part_id as u32, head, &mut pages)?;
                if { pd_room(pg, recs, waiting) } > 0 {
                    let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
                    let mut rec = CXlPdAppend {
                        part_id: part_id as u32,
                        add_flags: waiting,
                        prev_blk: INVALID_BLOCK_NUMBER,
                        ..CXlPdAppend::default()
                    };
                    let t = pd_put(pg, recs, &mut rec, &mut enc);
                    let encoded =
                        opt_slice(enc.as_ptr().cast::<u8>(), usize::from(rec.held) * size_of::<CPendDelRec>());
                    pd_append(&rec, encoded).ready(page_mut(pg.cast()))?;
                    let mut ar = WriteDeletes {
                        snapshot: crate::host::input_ptr(&raw const rec),
                        page: crate::host::input_ptr(enc.as_ptr()),
                        ..WriteDeletes::new(4, buf, rel)
                    };
                    ar.pending_result()?;
                    t
                } else {
                    extend_chain_inner(
                        rel, part_id, &entry_buf, &tv_buf, key_lo, &mut head, buf, &mut pages, recs, waiting,
                    )?
                }
            };
            tv_buf.0[48..52].copy_from_slice(&head.to_ne_bytes());
            recs = &recs[take..];
        }
        Ok(pages)
    }
}
pub use crate::storage::l0::del::pg_hooks::*;
