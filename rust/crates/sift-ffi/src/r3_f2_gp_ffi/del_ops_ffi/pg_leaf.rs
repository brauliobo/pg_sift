//! Pure-Rust host leaf wrappers and pending-delete / bulk-delete orchestration,
//! replacing `src/host_pg/f2_del_pg_bulk.c` and `src/host_pg/f2_del_pg_ops.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::fsm_rt_release::release_unpublished_inner;
use crate::f2_fsm_manifest_ffi::mf_io::{CSiftManifestEdit, CSiftStructRead};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{new_gen_inner, part_tail_commit_heads_inner};
use crate::f2_fsm_manifest_ffi::mf_rt_read::{
    find_key_ver_inner, lock_part_inner, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_chain_at_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::manifest_commit_inner;
use crate::f2_storage::col_delta::srv_scan::remap_load_ops_impl;
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    sift_maint_here_available, sift_maint_step_active,
};
use crate::guard::host_try;
use crate::r3_core_ffi::memtrack::{CMemTracker, sift_mem_end, sift_mem_used, sift_rs_r3_mem_init};
use crate::r3_f2_fm_ffi::col_delta_idx::CSiftCdRemapMap;
use crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_free;
use crate::r3_f2_fm_ffi::fsm_release_guard::{
    CSiftUncommittedGuard, sift_rs_uncommitted_guard_alloc_meta,
    sift_uncommitted_guard_abort_quiet, sift_uncommitted_guard_disarm,
    sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::bulk_orch::ffi::CDelCommitEdit;
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::{CMetaNew, sift_r3_pend_del_stamp};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend_xlog::{sift_pd_encode, sift_pd_range_meta};
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::sift_r3_pend_del_chain_ready_at;
use crate::r3_f2_gp_ffi::del_ops_ffi::{
    CPartTailViewBuf, CPartitionEntryBuf, CPendDelPageData, CXlPdAppend, SIFT_PD_CHAIN_ALL,
    SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_FOLD_PAGES, SIFT_PEND_DEL_PAGES_MASK,
    SIFT_PEND_DEL_PAGES_SHIFT, SIFT_PEND_DEL_REV, SIFT_PEND_DEL_SETTLED, SIFT_PEND_DEL_WAIT_MASK,
    sift_r3_del_page_get_used,
};
use crate::r3_f2_gp_ffi::delvec_ffi::CChainStamp;
use crate::r3_f2_gp_ffi::du_pg::{
    SiftF2DuReq, buf_page_and_blk, du_fast, du_op, du_op_res, mf_find_entry_inner,
    mf_part_tail_read_res, part_change_lock_res, part_change_unlock, res_to_status, unit_to_status,
    unlock_release_buf,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::l0_ffi::sift_r3_l0_lock_range;
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc};

pub(super) const MAX_GENERIC_XLOG_PAGES: usize = 4;
const BUFFER_LOCK_SHARE: c_int = 1;
const BUFFER_LOCK_EXCLUSIVE: c_int = 2;
pub(super) const SIFT_BUDGET_MAINT_MEM: c_int = 2;
pub(super) const WALK_MAX: u32 = 1_048_576;

#[inline]
fn pd_set_chain_pages(flags: u16, pages: c_int) -> u16 {
    let clamped = pages.clamp(0, 255) as u16;
    (flags & !SIFT_PEND_DEL_PAGES_MASK) | (clamped << SIFT_PEND_DEL_PAGES_SHIFT)
}

#[inline]
fn pd_chain_pages(flags: u16) -> c_int {
    ((flags & SIFT_PEND_DEL_PAGES_MASK) >> SIFT_PEND_DEL_PAGES_SHIFT) as c_int
}

#[inline]
pub(super) unsafe fn pd_hdr(page: *const u8) -> &'static CPendDelPageData {
    unsafe { &*page.add(24).cast::<CPendDelPageData>() }
}

#[inline]
unsafe fn pd_held(page: *const u8) -> c_int {
    let used = unsafe { sift_r3_del_page_get_used(page) } as usize;
    (used.saturating_sub(size_of::<CPendDelPageData>()) / size_of::<CPendDelRec>()) as c_int
}

#[inline]
unsafe fn pd_put(
    page: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    rec: &mut CXlPdAppend,
    enc: *mut CPendDelRec,
) -> c_int {
    let have = if rec.is_new != 0 {
        0
    } else {
        unsafe { pd_held(page) }
    };
    let count = if rec.is_new != 0 {
        0
    } else {
        unsafe { pd_hdr(page).nrecs as c_int }
    };
    let mut held: c_int = 0;
    let take = unsafe {
        sift_pd_encode(
            recs,
            n,
            (SIFT_PEND_DEL_CAP as c_int) - have,
            count,
            enc,
            &mut held,
        )
    };
    rec.take = take as u16;
    rec.held = held as u16;
    unsafe { sift_pd_range_meta(recs, rec) };
    take
}

#[inline]
unsafe fn pd_room(page: *const u8, recs: *const CPendDelRec, n: c_int, waiting: u16) -> c_int {
    let hdr = unsafe { pd_hdr(page) };
    if (hdr.flags & SIFT_PEND_DEL_SETTLED) != 0 || (hdr.flags & SIFT_PEND_DEL_WAIT_MASK) != waiting
    {
        return 0;
    }
    let mut held: c_int = 0;
    unsafe {
        sift_pd_encode(
            recs,
            n,
            (SIFT_PEND_DEL_CAP as c_int) - pd_held(page),
            hdr.nrecs as c_int,
            ptr::null_mut(),
            &mut held,
        )
    }
}

/* ---- Core pending-delete page helpers (also called by l0_ffi) ---- */

pub(crate) unsafe fn meta_new_inner(
    rel: *mut c_void,
    guard: *mut c_void,
) -> Result<CMetaNew, SiftError> {
    let mut blk = INVALID_BLOCK_NUMBER;
    if !guard.is_null() {
        host_try(|eb| unsafe {
            sift_rs_uncommitted_guard_alloc_meta(guard.cast(), rel, &mut blk, eb)
        })?;
    } else {
        blk = crate::f2_fsm_manifest_ffi::fsm_rt_release::alloc_meta_page_top_inner(rel)?;
    }
    let gen_id = new_gen_inner(rel, 1)?;
    Ok(CMetaNew {
        blk,
        _pad: 0,
        gen_id,
    })
}

pub(crate) unsafe fn meta_new_release_inner(rel: *mut c_void, blk: u32) -> Result<(), SiftError> {
    let mut n: c_int = 1;
    release_unpublished_inner(rel, true, &blk, ptr::null_mut(), &mut n)
}

unsafe fn lock_pd_page_buf(
    rel: *mut c_void,
    blk: u32,
    part_id: u32,
    mode: c_int,
) -> Result<(c_int, *mut u8), SiftError> {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = mode;
    r.p[0] = rel;
    r.u32s[0] = blk;
    r.u32s[1] = part_id;
    unsafe { du_op_res(2, &mut r)? };
    Ok((r.i32s[2], r.p[1].cast()))
}

unsafe fn pd_tail_of(
    rel: *mut c_void,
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
            return Err(crate::r3_f2_gp_ffi::corrupt_err(
                "the pending deletes chain exceeds walk limit",
            ));
        }
        let (buf, pg) = unsafe { lock_pd_page_buf(rel, blk, part_id, BUFFER_LOCK_SHARE)? };
        let next = unsafe { pd_hdr(pg).next_or_prev_blk };
        unsafe { unlock_release_buf(buf) };
        *pages += 1;
        if next == INVALID_BLOCK_NUMBER {
            return Ok(blk);
        }
        blk = next;
    }
}

unsafe fn pd_append_target(
    rel: *mut c_void,
    part_id: u32,
    head: u32,
    pages: &mut c_int,
) -> Result<(c_int, *mut u8), SiftError> {
    let (buf, pg) = unsafe { lock_pd_page_buf(rel, head, part_id, BUFFER_LOCK_EXCLUSIVE)? };
    let flags = unsafe { pd_hdr(pg).flags };
    if (flags & SIFT_PEND_DEL_REV) != 0 {
        *pages = pd_chain_pages(flags);
        return Ok((buf, pg));
    }
    unsafe { unlock_release_buf(buf) };
    let tail = unsafe { pd_tail_of(rel, part_id, head, pages)? };
    unsafe { lock_pd_page_buf(rel, tail, part_id, BUFFER_LOCK_EXCLUSIVE) }
}

pub(crate) unsafe fn pend_del_can_place_inner(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    recs: *const CPendDelRec,
    n: c_int,
) -> Result<bool, SiftError> {
    let pd_head = unsafe { (*tv).pd_head() };
    if pd_head == INVALID_BLOCK_NUMBER {
        let mut held: c_int = 0;
        return Ok(unsafe {
            sift_pd_encode(
                recs,
                n,
                SIFT_PEND_DEL_CAP as c_int,
                0,
                ptr::null_mut(),
                &mut held,
            )
        } == n);
    }
    let mut pages: c_int = 0;
    let (buf, pg) = unsafe { pd_append_target(rel, (*e).part_id() as u32, pd_head, &mut pages)? };
    if unsafe { pd_room(pg, recs, n, 0) } != n {
        unsafe { unlock_release_buf(buf) };
        return Ok(false);
    }
    let (_, buf_blk) = unsafe { buf_page_and_blk(buf) };
    if buf_blk == pd_head {
        let mut ready = false;
        let res = host_try(|eb| unsafe {
            sift_r3_pend_del_chain_ready_at(
                rel,
                e,
                tv,
                pg,
                SIFT_PEND_DEL_FOLD_PAGES,
                0,
                false,
                false,
                ptr::null_mut(),
                &mut ready,
                eb,
            )
        });
        unsafe { unlock_release_buf(buf) };
        res?;
        return Ok(!ready);
    }
    unsafe { unlock_release_buf(buf) };
    let mut ready = false;
    host_try(|eb| unsafe {
        sift_r3_pend_del_chain_ready_at(
            rel,
            e,
            tv,
            ptr::null(),
            SIFT_PEND_DEL_FOLD_PAGES,
            0,
            false,
            false,
            ptr::null_mut(),
            &mut ready,
            eb,
        )
    })?;
    Ok(!ready)
}

pub(crate) unsafe fn pend_del_try_lock_inner(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    recs: *const CPendDelRec,
    n: c_int,
    legacy_forward: &mut bool,
) -> Result<c_int, SiftError> {
    *legacy_forward = false;
    let pd_head = unsafe { (*tv).pd_head() };
    if pd_head == INVALID_BLOCK_NUMBER {
        return Ok(INVALID_BUFFER);
    }
    let (buf, pg) =
        unsafe { lock_pd_page_buf(rel, pd_head, (*e).part_id() as u32, BUFFER_LOCK_EXCLUSIVE)? };
    if (unsafe { pd_hdr(pg).flags } & SIFT_PEND_DEL_REV) == 0 {
        unsafe { unlock_release_buf(buf) };
        *legacy_forward = true;
        return Ok(INVALID_BUFFER);
    }
    if unsafe { pd_room(pg, recs, n, 0) } != n {
        unsafe { unlock_release_buf(buf) };
        return Ok(INVALID_BUFFER);
    }
    let mut ready = false;
    let res = host_try(|eb| unsafe {
        sift_r3_pend_del_chain_ready_at(
            rel,
            e,
            tv,
            pg,
            SIFT_PEND_DEL_FOLD_PAGES,
            0,
            false,
            false,
            ptr::null_mut(),
            &mut ready,
            eb,
        )
    });
    if res.is_err() || ready {
        unsafe { unlock_release_buf(buf) };
        res?;
        return Ok(INVALID_BUFFER);
    }
    Ok(buf)
}

unsafe fn pd_build_new_rec(
    page: CMetaNew,
    part_id: u64,
    add_flags: u16,
    recs: *const CPendDelRec,
    n: c_int,
    enc: &mut [CPendDelRec; SIFT_PEND_DEL_CAP],
) -> (CXlPdAppend, c_int) {
    let mut rec = CXlPdAppend {
        gen_id: page.gen_id,
        part_id: part_id as u32,
        prev_blk: INVALID_BLOCK_NUMBER,
        add_flags,
        is_new: 1,
        ..CXlPdAppend::default()
    };
    let mut held: c_int = 0;
    let took = unsafe {
        sift_pd_encode(
            recs,
            n,
            SIFT_PEND_DEL_CAP as c_int,
            0,
            enc.as_mut_ptr(),
            &mut held,
        )
    };
    rec.take = took as u16;
    rec.held = held as u16;
    unsafe { sift_pd_range_meta(recs, &mut rec) };
    (rec, took)
}

pub(crate) unsafe fn pend_del_first_inner(
    x: *mut c_void,
    rel: *mut c_void,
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
        return Err(crate::r3_f2_gp_ffi::invalid_err(
            "the first page of pending deletes holds all of its records",
        ));
    }
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 7;
    r.i32s[1] = 0;
    r.u32s[0] = page.blk;
    r.p[0] = rel;
    r.p[1] = x;
    r.p[2] = (&raw const rec).cast_mut().cast();
    r.p[3] = enc.as_ptr().cast_mut().cast();
    unsafe { du_op_res(2, &mut r)? };
    Ok(page.blk)
}

pub(crate) unsafe fn pend_del_place_inner(
    x: *mut c_void,
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    locked_buf: c_int,
    recs: *const CPendDelRec,
    n: c_int,
) -> Result<*mut u8, SiftError> {
    let (buf, pg) = if locked_buf != INVALID_BUFFER {
        let (p, _) = unsafe { buf_page_and_blk(locked_buf) };
        (locked_buf, p)
    } else {
        let mut pages: c_int = 0;
        unsafe { pd_append_target(rel, (*e).part_id() as u32, (*tv).pd_head(), &mut pages)? }
    };
    let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
    let mut rec = CXlPdAppend::default();
    let took = unsafe { pd_put(pg, recs, n, &mut rec, enc.as_mut_ptr()) };
    if took != n {
        return Err(crate::r3_f2_gp_ffi::invalid_err(
            "pending deletes fit after the preflight under the partition lock",
        ));
    }
    let mut r = crate::r3_f2_gp_ffi::du_pg::du_req(7, 1, rel, x);
    r.i32s[2] = buf;
    r.p[2] = (&raw const rec).cast_mut().cast();
    r.p[3] = enc.as_ptr().cast_mut().cast();
    unsafe { du_op_res(2, &mut r)? };
    Ok(r.p[4].cast())
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn write_new_pages_inner(
    rel: *mut c_void,
    part_id: u32,
    head: &mut u32,
    pages: *mut c_int,
    count_pages: bool,
    flags: u16,
    recs: *const CPendDelRec,
    n: c_int,
    guard: *mut c_void,
) -> Result<(), SiftError> {
    let mut pool = vec![CPendDelRec::default(); MAX_GENERIC_XLOG_PAGES * SIFT_PEND_DEL_CAP];
    let mut done: c_int = 0;
    while done < n {
        let mut batch = [CXlPdAppend::default(); MAX_GENERIC_XLOG_PAGES];
        let mut meta = [CMetaNew::default(); MAX_GENERIC_XLOG_PAGES];
        let mut enc_ptrs: [*const CPendDelRec; MAX_GENERIC_XLOG_PAGES] =
            [ptr::null(); MAX_GENERIC_XLOG_PAGES];
        let mut nb: usize = 0;
        while nb < MAX_GENERIC_XLOG_PAGES && done < n {
            let out = unsafe { pool.as_mut_ptr().add(nb * SIFT_PEND_DEL_CAP) };
            let mut held: c_int = 0;
            let cur_recs = unsafe { recs.add(done as usize) };
            let take = unsafe {
                sift_pd_encode(
                    cur_recs,
                    n - done,
                    SIFT_PEND_DEL_CAP as c_int,
                    0,
                    out,
                    &mut held,
                )
            };
            let count = if count_pages {
                unsafe {
                    *pages += 1;
                    *pages
                }
            } else {
                1
            };
            meta[nb] = unsafe { meta_new_inner(rel, guard)? };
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
            unsafe { sift_pd_range_meta(cur_recs, &mut batch[nb]) };
            enc_ptrs[nb] = out;
            *head = meta[nb].blk;
            done += take;
            nb += 1;
        }
        let mut r = SiftF2DuReq::default();
        r.i32s[0] = 0;
        r.i32s[1] = nb as i32;
        r.p[0] = rel;
        r.p[1] = meta.as_ptr().cast_mut().cast();
        r.p[2] = batch.as_mut_ptr().cast();
        r.p[3] = enc_ptrs.as_ptr().cast_mut().cast();
        unsafe { du_op_res(2, &mut r)? };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn write_chain_pages_inner(
    rel: *mut c_void,
    part_id: u64,
    entry: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    key_lo: *const u8,
    head: u32,
    pages: *mut c_int,
    count_pages: bool,
    flags: u16,
    recs: *const CPendDelRec,
    n: c_int,
    commit: bool,
) -> Result<u32, SiftError> {
    let mut guard: CSiftUncommittedGuard = unsafe { core::mem::zeroed() };
    unsafe { sift_uncommitted_guard_init(&mut guard, rel) };
    let mut committed = false;
    let mut cur = head;
    let res = (|| -> Result<(), SiftError> {
        unsafe {
            write_new_pages_inner(
                rel,
                part_id as u32,
                &mut cur,
                pages,
                count_pages,
                flags,
                recs,
                n,
                (&raw mut guard).cast(),
            )?;
        }
        if commit {
            let mut st = CChainStamp::default();
            if cur != INVALID_BLOCK_NUMBER {
                host_try(|eb| unsafe {
                    sift_r3_pend_del_stamp(rel, part_id, cur, SIFT_PD_CHAIN_ALL, &mut st, eb)
                })?;
            }
            let mut edit = CSiftManifestEdit::default();
            edit.part_id = part_id;
            edit.key_lo = key_lo;
            edit.set_pend_del = true;
            edit.new_pend_del_blk = cur;
            edit.new_pend_del_pages = st.pages;
            edit.new_pend_del_recs = st.count;
            edit.committed = &mut committed;
            unsafe { part_tail_commit_heads_inner(rel, entry.cast(), tv.cast(), &edit)? };
        }
        Ok(())
    })();
    if res.is_ok() || unsafe { ptr::read_volatile(&committed) } {
        unsafe { sift_uncommitted_guard_disarm(&mut guard) };
    } else {
        unsafe { sift_uncommitted_guard_abort_quiet(&mut guard) };
    }
    res?;
    Ok(cur)
}

#[allow(clippy::too_many_arguments)]
unsafe fn extend_chain_inner(
    rel: *mut c_void,
    part_id: u64,
    entry: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    key_lo: *const u8,
    head: &mut u32,
    buf: c_int,
    pages: &mut c_int,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
) -> Result<c_int, SiftError> {
    let (pg, old) = unsafe { buf_page_and_blk(buf) };
    let rev = (unsafe { pd_hdr(pg).flags } & SIFT_PEND_DEL_REV) != 0;
    unsafe { unlock_release_buf(buf) };
    if rev {
        *head = unsafe {
            write_chain_pages_inner(
                rel, part_id, entry, tv, key_lo, *head, pages, true, waiting, recs, n, true,
            )?
        };
        return Ok(n);
    }
    let page = unsafe { meta_new_inner(rel, ptr::null_mut())? };
    let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
    let (rec, take) = unsafe { pd_build_new_rec(page, part_id, waiting, recs, n, &mut enc) };
    let mut wr = SiftF2DuReq::default();
    wr.i32s[0] = 5;
    wr.u32s[0] = page.blk;
    wr.p[0] = rel;
    wr.p[1] = (&raw const rec).cast_mut().cast();
    wr.p[2] = enc.as_ptr().cast_mut().cast();
    unsafe { du_op_res(2, &mut wr)? };

    let mut lr = SiftF2DuReq::default();
    lr.i32s[0] = 6;
    lr.p[0] = rel;
    lr.u32s[0] = part_id as u32;
    lr.u32s[1] = old;
    lr.u32s[2] = page.blk;
    unsafe { du_op_res(2, &mut lr)? };
    *pages += 1;
    Ok(take)
}

pub(super) unsafe fn pend_del_append_inner(
    rel: *mut c_void,
    mut part_id: u64,
    key_lo: *const u8,
    mut recs: *const CPendDelRec,
    mut n: c_int,
    waiting: u16,
) -> Result<c_int, SiftError> {
    let key = unsafe { &*key_lo.cast::<[u8; 40]>() };
    let entry_wire = lock_part_inner(rel, &mut part_id, key)?;
    let entry_buf: CPartitionEntryBuf = unsafe { ptr::read((&raw const entry_wire).cast()) };
    struct UnlockGuard(*mut c_void, u64);
    impl Drop for UnlockGuard {
        fn drop(&mut self) {
            unsafe { part_change_unlock(self.0, self.1) };
        }
    }
    let _ul = UnlockGuard(rel, part_id);
    let mut tv_buf = CPartTailViewBuf([0u8; 264]);
    unsafe { mf_part_tail_read_res(rel, entry_buf.0.as_ptr(), tv_buf.0.as_mut_ptr())? };
    let mut head = tv_buf.pd_head();
    let mut pages: c_int = 0;
    while n > 0 {
        let take = if head == INVALID_BLOCK_NUMBER {
            head = unsafe {
                write_chain_pages_inner(
                    rel, part_id, &entry_buf, &tv_buf, key_lo, head, &mut pages, true, waiting,
                    recs, n, true,
                )?
            };
            n
        } else {
            let (buf, pg) = unsafe { pd_append_target(rel, part_id as u32, head, &mut pages)? };
            if unsafe { pd_room(pg, recs, n, waiting) } > 0 {
                let mut enc = [CPendDelRec::default(); SIFT_PEND_DEL_CAP];
                let mut rec = CXlPdAppend {
                    part_id: part_id as u32,
                    add_flags: waiting,
                    prev_blk: INVALID_BLOCK_NUMBER,
                    ..CXlPdAppend::default()
                };
                let t = unsafe { pd_put(pg, recs, n, &mut rec, enc.as_mut_ptr()) };
                let mut ar = SiftF2DuReq::default();
                ar.i32s[0] = 4;
                ar.i32s[1] = buf;
                ar.p[0] = rel;
                ar.p[1] = (&raw const rec).cast_mut().cast();
                ar.p[2] = enc.as_ptr().cast_mut().cast();
                unsafe { du_op_res(2, &mut ar)? };
                t
            } else {
                unsafe {
                    extend_chain_inner(
                        rel, part_id, &entry_buf, &tv_buf, key_lo, &mut head, buf, &mut pages,
                        recs, n, waiting,
                    )?
                }
            }
        };
        tv_buf.0[48..52].copy_from_slice(&head.to_ne_bytes());
        recs = unsafe { recs.add(take as usize) };
        n -= take;
    }
    Ok(pages)
}

pub use super::pg_hooks::*;
