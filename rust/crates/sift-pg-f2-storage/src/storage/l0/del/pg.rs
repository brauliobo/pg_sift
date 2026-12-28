pub(super) use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::abi::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE};
use crate::f2::manifest::fsm::release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_alloc_meta,
    sift_uncommitted_guard_abort_quiet, sift_uncommitted_guard_disarm, sift_uncommitted_guard_init,
};
use crate::f2::manifest::fsm::rt_release::release_unpublished_inner;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::{new_gen_inner, part_tail_commit_heads_inner};
use crate::f2::manifest::mf::rt_read::lock_part_inner;
use crate::f2::storage::abi::base::CPendDelRec;
pub(super) use crate::f2::storage::abi::consts::{MAX_GENERIC_XLOG_PAGES, WALK_MAX};
use crate::f2::storage::build::du::{
    SiftF2DuReq, buf_page_and_blk, du_op_res, mf_part_tail_read_res, part_change_unlock,
    unlock_release_buf,
};
use crate::f2::storage::l0::del::pend::{CMetaNew, sift_r3_pend_del_stamp};
use crate::f2::storage::l0::del::pend_xlog::{sift_pd_encode, sift_pd_range_meta};
use crate::f2::storage::l0::del::route_slab::{
    SiftR3PendDelChainReadyAtArgs, sift_r3_pend_del_chain_ready_at,
};
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelPageData, CXlPdAppend, SIFT_PD_CHAIN_ALL,
    SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_FOLD_PAGES, SIFT_PEND_DEL_PAGES_MASK,
    SIFT_PEND_DEL_PAGES_SHIFT, SIFT_PEND_DEL_REV, SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_MASK,
    sift_r3_del_page_get_used,
};
use crate::f2::storage::l0::delvec::CChainStamp;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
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
pub(super) unsafe fn pd_hdr(page: *const u8) -> &'static CPendDelPageData {
    unsafe { &*page.add(24).cast::<CPendDelPageData>() }
}
#[inline]
unsafe fn pd_held(page: *const u8) -> c_int {
    let used = unsafe { sift_r3_del_page_get_used(page) } as usize;
    (used.saturating_sub(size_of::<CPendDelPageData>()) / size_of::<CPendDelRec>()) as i32
}
#[inline]
unsafe fn pd_put(
    page: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    rec: &mut CXlPdAppend,
    enc: *mut CPendDelRec,
) -> c_int {
    unsafe {
        let have = if rec.is_new != 0 { 0 } else { pd_held(page) };
        let count = if rec.is_new != 0 {
            0
        } else {
            i32::from(pd_hdr(page).nrecs)
        };
        let mut held: c_int = 0;
        let take = sift_pd_encode(
            recs,
            n,
            (SIFT_PEND_DEL_CAP as i32) - have,
            count,
            enc,
            &mut held,
        );
        rec.take = take as u16;
        rec.held = held as u16;
        sift_pd_range_meta(recs, rec);
        take
    }
}
#[inline]
unsafe fn pd_room(page: *const u8, recs: *const CPendDelRec, n: c_int, waiting: u16) -> c_int {
    unsafe {
        let hdr = pd_hdr(page);
        if (hdr.flags & SIFT_PEND_DEL_SETTLED) != 0
            || (hdr.flags & SIFT_PEND_DEL_WAIT_MASK) != waiting
        {
            return 0;
        }
        let mut held: c_int = 0;
        sift_pd_encode(
            recs,
            n,
            (SIFT_PEND_DEL_CAP as i32) - pd_held(page),
            i32::from(hdr.nrecs),
            ptr::null_mut(),
            &mut held,
        )
    }
}
/* ---- Core pending-delete page helpers (also called by l0_ffi) ---- */
pub(crate) unsafe fn meta_new_inner(
    rel: *mut sift_abi::HostRel,
    guard: *mut c_void,
) -> Result<CMetaNew, SiftError> {
    let mut blk = INVALID_BLOCK_NUMBER;
    if !guard.is_null() {
        unsafe { sift_rs_uncommitted_guard_alloc_meta(guard.cast(), rel, &mut blk) }?;
    } else {
        blk = crate::f2::manifest::fsm::rt_release::alloc_meta_page_top_inner(rel)?;
    }
    let gen_id = new_gen_inner(rel, 1)?;
    Ok(CMetaNew {
        blk,
        _pad: 0,
        gen_id,
    })
}
pub(crate) fn meta_new_release_inner(
    rel: *mut sift_abi::HostRel,
    blk: u32,
) -> Result<(), SiftError> {
    let mut n: c_int = 1;
    release_unpublished_inner(rel, true, &blk, ptr::null_mut(), &mut n)
}
fn lock_pd_page_buf(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    part_id: u32,
    mode: c_int,
) -> Result<(c_int, *mut u8), SiftError> {
    let mut r = SiftF2DuReq::default()
        .with_i32s([2, mode])
        .p(0, rel)
        .with_u32s([blk, part_id]);
    du_op_res(2, &mut r)?;
    Ok((r.i32s[2], r.p[1].cast()))
}
unsafe fn pd_tail_of(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    head: u32,
    pages: &mut c_int,
) -> Result<u32, SiftError> {
    unsafe {
        let mut blk = head;
        *pages = 0;
        let mut steps = 0u32;
        loop {
            steps += 1;
            if steps > WALK_MAX {
                return Err(crate::f2::storage::common::corrupt_err(
                    "the pending deletes chain exceeds walk limit",
                ));
            }
            let (buf, pg) = lock_pd_page_buf(rel, blk, part_id, BUFFER_LOCK_SHARE)?;
            let next = pd_hdr(pg).next_or_prev_blk;
            unlock_release_buf(buf);
            *pages += 1;
            if next == INVALID_BLOCK_NUMBER {
                return Ok(blk);
            }
            blk = next;
        }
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
pub(crate) unsafe fn pend_del_can_place_inner(
    rel: *mut sift_abi::HostRel,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    recs: *const CPendDelRec,
    n: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let pd_head = (*tv).pd_head();
        if pd_head == INVALID_BLOCK_NUMBER {
            let mut held: c_int = 0;
            return Ok(sift_pd_encode(
                recs,
                n,
                SIFT_PEND_DEL_CAP as i32,
                0,
                ptr::null_mut(),
                &mut held,
            ) == n);
        }
        let mut pages: c_int = 0;
        let (buf, pg) = pd_append_target(rel, (*e).part_id() as u32, pd_head, &mut pages)?;
        if pd_room(pg, recs, n, 0) != n {
            unlock_release_buf(buf);
            return Ok(false);
        }
        let (_, buf_blk) = buf_page_and_blk(buf);
        if buf_blk == pd_head {
            let mut ready = false;
            let res = sift_r3_pend_del_chain_ready_at(
                rel,
                e,
                tv,
                pg,
                SIFT_PEND_DEL_FOLD_PAGES,
                0,
                SiftR3PendDelChainReadyAtArgs {
                    may_flush_slab: false,
                    urgent: false,
                    blocked_slab: ptr::null_mut(),
                    out: &mut ready,
                },
            );
            unlock_release_buf(buf);
            res?;
            return Ok(!ready);
        }
        unlock_release_buf(buf);
        let mut ready = false;
        sift_r3_pend_del_chain_ready_at(
            rel,
            e,
            tv,
            ptr::null(),
            SIFT_PEND_DEL_FOLD_PAGES,
            0,
            SiftR3PendDelChainReadyAtArgs {
                may_flush_slab: false,
                urgent: false,
                blocked_slab: ptr::null_mut(),
                out: &mut ready,
            },
        )?;
        Ok(!ready)
    }
}
pub(crate) unsafe fn pend_del_try_lock_inner(
    rel: *mut sift_abi::HostRel,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    recs: *const CPendDelRec,
    n: c_int,
    legacy_forward: &mut bool,
) -> Result<c_int, SiftError> {
    unsafe {
        *legacy_forward = false;
        let pd_head = (*tv).pd_head();
        if pd_head == INVALID_BLOCK_NUMBER {
            return Ok(INVALID_BUFFER);
        }
        let (buf, pg) =
            lock_pd_page_buf(rel, pd_head, (*e).part_id() as u32, BUFFER_LOCK_EXCLUSIVE)?;
        if (pd_hdr(pg).flags & SIFT_PEND_DEL_REV) == 0 {
            unlock_release_buf(buf);
            *legacy_forward = true;
            return Ok(INVALID_BUFFER);
        }
        if pd_room(pg, recs, n, 0) != n {
            unlock_release_buf(buf);
            return Ok(INVALID_BUFFER);
        }
        let mut ready = false;
        let res = sift_r3_pend_del_chain_ready_at(
            rel,
            e,
            tv,
            pg,
            SIFT_PEND_DEL_FOLD_PAGES,
            0,
            SiftR3PendDelChainReadyAtArgs {
                may_flush_slab: false,
                urgent: false,
                blocked_slab: ptr::null_mut(),
                out: &mut ready,
            },
        );
        if res.is_err() || ready {
            unlock_release_buf(buf);
            res?;
            return Ok(INVALID_BUFFER);
        }
        Ok(buf)
    }
}
unsafe fn pd_build_new_rec(
    page: CMetaNew,
    part_id: u64,
    add_flags: u16,
    recs: *const CPendDelRec,
    n: c_int,
    enc: &mut [CPendDelRec; SIFT_PEND_DEL_CAP],
) -> (CXlPdAppend, c_int) {
    unsafe {
        let mut rec = CXlPdAppend {
            gen_id: page.gen_id,
            part_id: part_id as u32,
            prev_blk: INVALID_BLOCK_NUMBER,
            add_flags,
            is_new: 1,
            ..CXlPdAppend::default()
        };
        let mut held: c_int = 0;
        let took = sift_pd_encode(
            recs,
            n,
            SIFT_PEND_DEL_CAP as i32,
            0,
            enc.as_mut_ptr(),
            &mut held,
        );
        rec.take = took as u16;
        rec.held = held as u16;
        sift_pd_range_meta(recs, &mut rec);
        (rec, took)
    }
}
pub(crate) unsafe fn pend_del_first_inner(
    x: *mut c_void,
    rel: *mut sift_abi::HostRel,
    page: CMetaNew,
    part_id: u64,
    recs: *const CPendDelRec,
    n: c_int,
) -> Result<u32, SiftError> {
    let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
    let (rec, took) = unsafe {
        pd_build_new_rec(
            page,
            part_id,
            pd_set_chain_pages(SIFT_PEND_DEL_REV, 1),
            recs,
            n,
            &mut enc,
        )
    };
    if took != n {
        return Err(crate::f2::storage::common::invalid_err(
            "the first page of pending deletes holds all of its records",
        ));
    }
    let mut r = SiftF2DuReq::default()
        .with_i32s([7, 0])
        .with_u32s([page.blk])
        .ptrs((rel, x, (&raw const rec).cast_mut(), enc.as_ptr().cast_mut()));
    du_op_res(2, &mut r)?;
    Ok(page.blk)
}
pub(crate) unsafe fn pend_del_place_inner(
    x: *mut c_void,
    rel: *mut sift_abi::HostRel,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    locked_buf: c_int,
    recs: *const CPendDelRec,
    n: c_int,
) -> Result<*mut u8, SiftError> {
    let (buf, pg) = if locked_buf != INVALID_BUFFER {
        let (p, _) = buf_page_and_blk(locked_buf);
        (locked_buf, p)
    } else {
        let mut pages: c_int = 0;
        unsafe { pd_append_target(rel, (*e).part_id() as u32, (*tv).pd_head(), &mut pages)? }
    };
    let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
    let mut rec = CXlPdAppend::default();
    let took = unsafe { pd_put(pg, recs, n, &mut rec, enc.as_mut_ptr()) };
    if took != n {
        return Err(crate::f2::storage::common::invalid_err(
            "pending deletes fit after the preflight under the partition lock",
        ));
    }
    let mut r = crate::f2::storage::build::du::du_req(7, 1, rel.cast(), x);
    r.i32s[2] = buf;
    r.p[2] = (&raw const rec).cast_mut().cast();
    r.p[3] = enc.as_ptr().cast_mut().cast();
    du_op_res(2, &mut r)?;
    Ok(r.p[4].cast())
}
pub(super) struct WriteNewPagesInnerArgs<'a0> {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) part_id: u32,
    pub(super) head: &'a0 mut u32,
    pub(super) pages: *mut c_int,
    pub(super) count_pages: bool,
    pub(super) flags: u16,
    pub(super) recs: *const CPendDelRec,
    pub(super) n: c_int,
    pub(super) guard: *mut c_void,
}
pub(super) unsafe fn write_new_pages_inner(
    WriteNewPagesInnerArgs {
        rel,
        part_id,
        head,
        pages,
        count_pages,
        flags,
        recs,
        n,
        guard,
    }: WriteNewPagesInnerArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut pool = vec![CPendDelRec::default(); MAX_GENERIC_XLOG_PAGES * SIFT_PEND_DEL_CAP];
        let mut done: c_int = 0;
        while done < n {
            let mut batch = [CXlPdAppend::default(); MAX_GENERIC_XLOG_PAGES];
            let mut meta = [CMetaNew::default(); MAX_GENERIC_XLOG_PAGES];
            let mut enc_ptrs: [*const CPendDelRec; MAX_GENERIC_XLOG_PAGES] =
                [ptr::null(); MAX_GENERIC_XLOG_PAGES];
            let mut nb = 0usize;
            while nb < MAX_GENERIC_XLOG_PAGES && done < n {
                let out = pool.as_mut_ptr().add(nb * SIFT_PEND_DEL_CAP);
                let mut held: c_int = 0;
                let cur_recs = recs.add(done as usize);
                let take = sift_pd_encode(
                    cur_recs,
                    n - done,
                    SIFT_PEND_DEL_CAP as i32,
                    0,
                    out,
                    &mut held,
                );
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
                enc_ptrs[nb] = out;
                *head = meta[nb].blk;
                done += take;
                nb += 1;
            }
            let mut r = SiftF2DuReq::default().with_i32s([0, nb as i32]).ptrs((
                rel,
                meta.as_ptr().cast_mut(),
                batch.as_mut_ptr(),
                enc_ptrs.as_ptr().cast_mut(),
            ));
            du_op_res(2, &mut r)?;
        }
        Ok(())
    }
}
pub(super) struct WriteChainPagesInnerArgs {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) part_id: u64,
    pub(super) entry: *const CPartitionEntryBuf,
    pub(super) tv: *const CPartTailViewBuf,
    pub(super) key_lo: *const u8,
    pub(super) head: u32,
    pub(super) pages: *mut c_int,
    pub(super) count_pages: bool,
    pub(super) flags: u16,
    pub(super) recs: *const CPendDelRec,
    pub(super) n: c_int,
    pub(super) commit: bool,
}
pub(super) unsafe fn write_chain_pages_inner(
    WriteChainPagesInnerArgs {
        rel,
        part_id,
        entry,
        tv,
        key_lo,
        head,
        pages,
        count_pages,
        flags,
        recs,
        n,
        commit,
    }: WriteChainPagesInnerArgs,
) -> Result<u32, SiftError> {
    unsafe {
        let mut guard: CSiftUncommittedGuard = FromZeros::new_zeroed();
        sift_uncommitted_guard_init(&mut guard, rel);
        let (mut committed, mut cur) = (false, head);
        let res = (|| -> Result<(), SiftError> {
            write_new_pages_inner(WriteNewPagesInnerArgs {
                rel,
                part_id: part_id as u32,
                head: &mut cur,
                pages,
                count_pages,
                flags,
                recs,
                n,
                guard: (&raw mut guard).cast(),
            })?;
            if commit {
                let mut st = CChainStamp::default();
                if cur != INVALID_BLOCK_NUMBER {
                    (sift_r3_pend_del_stamp(rel, part_id, cur, SIFT_PD_CHAIN_ALL, &mut st))?;
                }
                let mut edit = CSiftManifestEdit::default();
                edit.part_id = part_id;
                edit.key_lo = key_lo;
                edit.set_pend_del = true;
                edit.new_pend_del_blk = cur;
                edit.new_pend_del_pages = st.pages;
                edit.new_pend_del_recs = st.count;
                edit.committed = &mut committed;
                part_tail_commit_heads_inner(rel, entry.cast(), tv.cast(), &edit)?;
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
struct ExtendChainInnerArgs<'a0, 'a1, 'a2, 'a3> {
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    entry: &'a0 CPartitionEntryBuf,
    tv: &'a1 CPartTailViewBuf,
    key_lo: *const u8,
    head: &'a2 mut u32,
    buf: c_int,
    pages: &'a3 mut c_int,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
}
unsafe fn extend_chain_inner(
    ExtendChainInnerArgs {
        rel,
        part_id,
        entry,
        tv,
        key_lo,
        head,
        buf,
        pages,
        recs,
        n,
        waiting,
    }: ExtendChainInnerArgs<'_, '_, '_, '_>,
) -> Result<c_int, SiftError> {
    unsafe {
        let (pg, old) = buf_page_and_blk(buf);
        let rev = (pd_hdr(pg).flags & SIFT_PEND_DEL_REV) != 0;
        unlock_release_buf(buf);
        if rev {
            *head = write_chain_pages_inner(WriteChainPagesInnerArgs {
                rel,
                part_id,
                entry,
                tv,
                key_lo,
                head: *head,
                pages,
                count_pages: true,
                flags: waiting,
                recs,
                n,
                commit: true,
            })?;
            return Ok(n);
        }
        let page = meta_new_inner(rel, ptr::null_mut())?;
        let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
        let (rec, take) = pd_build_new_rec(page, part_id, waiting, recs, n, &mut enc);
        let mut wr = SiftF2DuReq::default()
            .with_i32s([5])
            .with_u32s([page.blk])
            .ptrs((rel, (&raw const rec).cast_mut(), enc.as_ptr().cast_mut()));
        du_op_res(2, &mut wr)?;
        let mut lr = SiftF2DuReq::default().with_i32s([6]).p(0, rel).with_u32s([
            part_id as u32,
            old,
            page.blk,
        ]);
        du_op_res(2, &mut lr)?;
        *pages += 1;
        Ok(take)
    }
}
pub(super) unsafe fn pend_del_append_inner(
    rel: *mut sift_abi::HostRel,
    mut part_id: u64,
    key_lo: *const u8,
    mut recs: *const CPendDelRec,
    mut n: c_int,
    waiting: u16,
) -> Result<c_int, SiftError> {
    unsafe {
        let key = &*key_lo.cast::<[u8; 40]>();
        let entry_wire = lock_part_inner(rel, &mut part_id, key)?;
        let entry_buf: CPartitionEntryBuf = ptr::read((&raw const entry_wire).cast());
        struct UnlockGuard(*mut c_void, u64);
        impl Drop for UnlockGuard {
            fn drop(&mut self) {
                unsafe { part_change_unlock(self.0.cast(), self.1) };
            }
        }
        let _ul = UnlockGuard(rel.cast(), part_id);
        let mut tv_buf = CPartTailViewBuf([0u8; 264]);
        mf_part_tail_read_res(rel, entry_buf.0.as_ptr(), tv_buf.0.as_mut_ptr())?;
        let mut head = tv_buf.pd_head();
        let mut pages: c_int = 0;
        while n > 0 {
            let take = if head == INVALID_BLOCK_NUMBER {
                head = write_chain_pages_inner(WriteChainPagesInnerArgs {
                    rel,
                    part_id,
                    entry: &entry_buf,
                    tv: &tv_buf,
                    key_lo,
                    head,
                    pages: &mut pages,
                    count_pages: true,
                    flags: waiting,
                    recs,
                    n,
                    commit: true,
                })?;
                n
            } else {
                let (buf, pg) = pd_append_target(rel, part_id as u32, head, &mut pages)?;
                if pd_room(pg, recs, n, waiting) > 0 {
                    let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
                    let mut rec = CXlPdAppend {
                        part_id: part_id as u32,
                        add_flags: waiting,
                        prev_blk: INVALID_BLOCK_NUMBER,
                        ..CXlPdAppend::default()
                    };
                    let t = pd_put(pg, recs, n, &mut rec, enc.as_mut_ptr());
                    let mut ar = SiftF2DuReq::default().with_i32s([4, buf]).ptrs((
                        rel,
                        (&raw const rec).cast_mut(),
                        enc.as_ptr().cast_mut(),
                    ));
                    du_op_res(2, &mut ar)?;
                    t
                } else {
                    extend_chain_inner(ExtendChainInnerArgs {
                        rel,
                        part_id,
                        entry: &entry_buf,
                        tv: &tv_buf,
                        key_lo,
                        head: &mut head,
                        buf,
                        pages: &mut pages,
                        recs,
                        n,
                        waiting,
                    })?
                }
            };
            tv_buf.0[48..52].copy_from_slice(&head.to_ne_bytes());
            recs = recs.add(take as usize);
            n -= take;
        }
        Ok(pages)
    }
}
pub use crate::storage::l0::del::pg_hooks::*;
