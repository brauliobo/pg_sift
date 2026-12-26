//! Live C-ABI cutover replacing `sift_r3_del_slab_flush_try`, `r3_slab_tids`,
//! `r3_settled_deletes`, `sift_r3_del_l0_slab_due_try`, `r3_slab_grace_cb`, and
//! `sift_r3_del_next_forced_blocker_try` in `src/col/f2/del/ops_pg.c`, backed by
//! safe `#![forbid(unsafe_code)]` `sift_f2_l0::del_route`.

use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_abi::{HostBuf, HostRel, SIFT_BUF_LOCK_SHARE, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_l0::del_route::del_slab_hits;
use sift_f2_l0::l0_wire::{L0SlabPageHeader, SIFT_L0_SLAB_HEAPREF};
use sift_f2_l0::pend_del::{PendDelRec, SIFT_PD_TID_MASK, SIFT_PEND_DEL_FOLD_PAGES};
use sift_f2_l0::wire::{INVALID_BLOCK_NO, INVALID_FULL_XID, SIFT_BOUND_BYTES, xid_is_normal};
use sift_host::SiftError;

use crate::c_host::{sift_host_buf_read, sift_host_buf_release};
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::{
    CPendDelIndex, sift_pdel_idx_free, sift_r3_pdel_idx_build, sift_r3_pend_del_stamp,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::route_slab::{sift_l0_grace_due, sift_r3_pend_del_foldable};
use crate::r3_f2_gp_ffi::del_ops_ffi::{
    CPartTailViewBuf, CPartitionEntryBuf, CSlabDue, sift_r3_del_manifest_find_entry_try,
    sift_r3_del_part_tail_read_try,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CXidHorizonCacheBuf, sift_r3_dv_horizon_init_try, sift_r3_dv_horizon_status_try,
};
use crate::r3_f2_gp_ffi::l0_ffi::hot::sift_r3_l0_slab_units;
use crate::r3_f2_gp_ffi::l0_ffi::href::href_chain_read_impl;
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::{
    sift_r3_href_rows, sift_r3_l0_href_refs, sift_r3_l0_slab_is_href, sift_r3_l0h_href_io_init,
};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::CL0PageIO;
use crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_publish;
use crate::r3_f2_gp_ffi::l0_ffi::{
    sift_r3_l0_manifest_lock_part_try, sift_r3_l0_part_lock_acquire_try,
    sift_r3_l0_part_lock_release, sift_r3_l0_rowbuf_free,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_r3_rowbuf_new_named;
use crate::r3_f2_gp_ffi::uniq_ffi::{CChainStamp, CL0HeapRef};
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_free};

#[allow(unused_imports)]
use crate::f2::consts::PART_LOCK_FLUSH;
use crate::f2::storage::abi::consts::PART_LOCK_CHANGE;
use crate::f2::storage::abi::consts::SIFT_DEL_SLAB_BUSY;
use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_OLD;
use crate::f2::storage::abi::consts::SIFT_PD_CHAIN_UNSETTLED;
use crate::f2::storage::abi::consts::SIFT_SLAB_ABSENT;
use crate::f2::storage::abi::consts::SIFT_SLAB_DUE;
use crate::f2::storage::abi::consts::SIFT_SLAB_WAITING;

use crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::{
    sift_r3_del_grace_visit, sift_r3_del_note_flushes_try,
};

struct RowBufGuard(*mut CRowBuf);
impl Drop for RowBufGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: frees `CRowBuf` allocated by `sift_r3_rowbuf_new_named`.
            unsafe { sift_r3_l0_rowbuf_free(self.0.cast()) };
        }
    }
}

struct PdelIdxGuard(*mut CPendDelIndex);
impl Drop for PdelIdxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: frees `CPendDelIndex` built by `sift_r3_pdel_idx_build`.
            unsafe { sift_pdel_idx_free(self.0) };
        }
    }
}

struct FlushLockGuard {
    rel: *mut c_void,
    part_id: u64,
    held: bool,
}
impl Drop for FlushLockGuard {
    fn drop(&mut self) {
        if self.held {
            // SAFETY: releases `SIFT_PART_FLUSH` lock acquired with `nowait = true`.
            unsafe { sift_r3_l0_part_lock_release(self.rel, self.part_id, PART_LOCK_FLUSH) };
        }
    }
}

struct ScopePtrGuard(*mut c_void);
impl Drop for ScopePtrGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: frees PG-allocated pointer.
            unsafe { scope_free(self.0) };
        }
    }
}

fn collect_slab_tids(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    spec: *const c_void,
) -> Result<Vec<u64>, SiftError> {
    let mut is_href = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: checks whether `head` is an href slab.
    let st = unsafe { sift_r3_l0_slab_is_href(rel, part_id, head, &mut is_href, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut tids = if is_href {
        let mut n = 0u32;
        let mut refs_ptr: *mut CL0HeapRef = ptr::null_mut();
        // SAFETY: reads href references via Rust `sift_r3_l0_href_refs`.
        let st2 =
            unsafe { sift_r3_l0_href_refs(rel, part_id, head, &mut n, &mut refs_ptr, &mut eb) };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb));
        }
        let _rg = ScopePtrGuard(refs_ptr.cast());
        // SAFETY: `refs_ptr` holds `n` `CL0HeapRef` items.
        unsafe { opt_slice(refs_ptr, n as usize) }
            .iter()
            .map(|r| r.ctid.to_u64())
            .collect::<Vec<u64>>()
    } else {
        let mut rb_ptr: *mut CRowBuf = ptr::null_mut();
        // SAFETY: creates temporary `SiftRowBuf` via Rust `sift_r3_rowbuf_new_named`.
        let st2 = unsafe {
            sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb_ptr, &mut eb)
        };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb));
        }
        let _rbg = RowBufGuard(rb_ptr);
        crate::r3_f2_gp_ffi::l0_ffi::slab::read_slab_rows_into(
            rel,
            part_id,
            head,
            rb_ptr.cast(),
            spec,
            ptr::null_mut(),
        )?;
        // SAFETY: `rb_ptr` is valid and non-null.
        let rb = unsafe { &*rb_ptr };
        // SAFETY: `rb.tid` holds `rb.n` entries.
        unsafe { opt_slice(rb.tid, rb.n.max(0) as usize) }.to_vec()
    };
    tids.sort_unstable();
    Ok(tids)
}

fn build_settled_deletes(
    recs: &[CPendDelRec],
    hit: &[bool],
    settled: &mut [bool],
) -> Result<(PdelIdxGuard, c_int), SiftError> {
    let mut hc = CXidHorizonCacheBuf([0u8; 528]);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: initializes `SiftXidHorizonCache` under `SIFT_HOST_TRY`.
    let st = unsafe { sift_r3_dv_horizon_init_try(&mut hc, INVALID_FULL_XID, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut tids = Vec::with_capacity(recs.len());
    for i in 0..recs.len() {
        let mut is_settled = false;
        if hit[i] && xid_is_normal(recs[i].xmax) {
            let mut hst: c_int = 0;
            // SAFETY: checks horizon status of `recs[i].xmax`.
            let rc =
                unsafe { sift_r3_dv_horizon_status_try(&mut hc, recs[i].xmax, &mut hst, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            is_settled = hst == SIFT_H_COMMITTED_OLD;
        }
        settled[i] = is_settled;
        if is_settled {
            tids.push(recs[i].tid & SIFT_PD_TID_MASK);
        }
    }
    let nsettled = tids.len() as c_int;
    let px = if nsettled > 0 {
        let mut px_ptr: *mut CPendDelIndex = ptr::null_mut();
        // SAFETY: builds `SiftPendDelIndex` via Rust `sift_r3_pdel_idx_build`.
        let rc = unsafe { sift_r3_pdel_idx_build(tids.as_ptr(), nsettled, &mut px_ptr, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        PdelIdxGuard(px_ptr)
    } else {
        PdelIdxGuard(ptr::null_mut())
    };
    Ok((px, nsettled))
}

/// Full Rust implementation of `sift_r3_del_slab_flush`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn del_slab_flush_impl(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    spec: *const c_void,
    tail: u32,
    recs_ptr: *const CPendDelRec,
    n: c_int,
    done_ptr: *mut bool,
) -> Result<c_int, SiftError> {
    let nu = n.max(0) as usize;
    // SAFETY: caller provides `recs_ptr[..nu]` and `done_ptr[..nu]`.
    let (recs, done) = unsafe { (opt_slice(recs_ptr, nu), opt_slice_mut(done_ptr, nu)) };
    let pd_recs: Vec<PendDelRec> = recs
        .iter()
        .map(|r| PendDelRec {
            tid: r.tid,
            xmax: r.xmax,
            cmax: r.cmax,
        })
        .collect();

    let (is_dir, is_href) =
        crate::r3_f2_gp_ffi::l0_ffi::slab::check_slab_dir_href(rel, part_id, tail)?;
    let mut eb = SiftErrBuf::zeroed();

    if is_dir || !is_href {
        let tids = collect_slab_tids(rel, part_id, tail, spec)?;
        let (nhit, _) = del_slab_hits(&tids, &pd_recs);
        return Ok(if nhit > 0 { SIFT_DEL_SLAB_BUSY } else { -1 });
    }

    let mut hbuf = [0u64; 80];
    // SAFETY: initializes `SiftHrefIo` buffer via Rust `l0_ffi`; `io` sits at offset 552.
    let io_ptr = unsafe {
        sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32);
        hbuf.as_ptr().cast::<u8>().add(552).cast::<CL0PageIO>()
    };
    let (mut nrefs, mut npages, mut bad) = (0u32, 0u32, INVALID_BLOCK_NO);
    let (mut pages_ptr, mut why) = (ptr::null_mut(), ptr::null());
    let refs_ptr = href_chain_read_impl(
        io_ptr,
        tail,
        &mut nrefs,
        &mut pages_ptr,
        &mut npages,
        &mut why,
        &mut bad,
    )?;
    let _pg = ScopePtrGuard(pages_ptr.cast());
    if refs_ptr.is_null() {
        let msg = if why.is_null() {
            "unknown".into()
        } else {
            // SAFETY: `why` is a valid static NUL-terminated error string.
            unsafe { CStr::from_ptr(why) }.to_string_lossy()
        };
        return Err(corrupt_err(format!(
            "Block {bad}: the slab of partition {} is damaged: {msg}.",
            part_id as u32
        )));
    }
    let _rg = ScopePtrGuard(refs_ptr.cast());
    // SAFETY: `refs_ptr` holds `nrefs` `CL0HeapRef` items.
    let mut tids: Vec<u64> = unsafe { opt_slice(refs_ptr, nrefs as usize) }
        .iter()
        .map(|r| r.ctid.to_u64())
        .collect();
    tids.sort_unstable();

    let (nhit, hit) = del_slab_hits(&tids, &pd_recs);
    if nhit == 0 {
        return Ok(-1);
    }

    let mut got_lock = false;
    // SAFETY: tries non-blocking `SIFT_PART_FLUSH` lock acquisition.
    let st_l = unsafe {
        sift_r3_l0_part_lock_acquire_try(
            rel,
            part_id,
            PART_LOCK_FLUSH,
            true,
            &mut got_lock,
            &mut eb,
        )
    };
    if st_l != SiftStatus::Ok {
        return Err(err_from_buf(st_l, &eb));
    }
    if !got_lock {
        return Ok(SIFT_DEL_SLAB_BUSY);
    }
    let lock_guard = FlushLockGuard {
        rel,
        part_id,
        held: true,
    };

    let mut settled = vec![false; nu];
    let (px_guard, nsettled) = build_settled_deletes(recs, &hit, &mut settled)?;
    let mut rb_ptr: *mut CRowBuf = ptr::null_mut();
    // SAFETY: allocates `SiftRowBuf` for the flushed slab.
    let st_rb = unsafe {
        sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb_ptr, &mut eb)
    };
    if st_rb != SiftStatus::Ok {
        return Err(err_from_buf(st_rb, &eb));
    }
    let rb_guard = RowBufGuard(rb_ptr);
    // SAFETY: resolves heap references into `rb_ptr` using settled pending deletes.
    let st_hr = unsafe {
        sift_r3_href_rows(
            rel,
            ptr::null_mut(),
            px_guard.0.cast(),
            refs_ptr,
            nrefs,
            rb_ptr.cast(),
            ptr::null(),
            &mut eb,
        )
    };
    if st_hr != SiftStatus::Ok {
        return Err(err_from_buf(st_hr, &eb));
    }
    let mut pub_ok = false;
    // SAFETY: publishes sorted L0 part and releases slab pages.
    let st_pub = unsafe {
        sift_r3_l0_slab_publish(
            rel,
            part_id,
            key_lo,
            spec,
            rb_ptr.cast(),
            pages_ptr,
            npages as c_int,
            ptr::null(),
            &mut pub_ok,
            &mut eb,
        )
    };
    if st_pub != SiftStatus::Ok {
        return Err(err_from_buf(st_pub, &eb));
    }
    for i in 0..nu {
        done[i] |= settled[i];
    }
    let mut entry = CPartitionEntryBuf([0; 192]);
    let mut have_entry = false;
    // SAFETY: finds updated manifest entry to notify maintenance scheduler.
    let st_fe = unsafe {
        sift_r3_del_manifest_find_entry_try(
            rel,
            part_id,
            key_lo,
            &mut entry,
            &mut have_entry,
            &mut eb,
        )
    };
    if st_fe != SiftStatus::Ok {
        return Err(err_from_buf(st_fe, &eb));
    }
    drop(rb_guard);
    drop(px_guard);
    drop(lock_guard);
    if have_entry {
        // SAFETY: notifies maintenance scheduler of flushed entry.
        let st_nf = unsafe { sift_r3_del_note_flushes_try(rel, &entry, &mut eb) };
        if st_nf != SiftStatus::Ok {
            return Err(err_from_buf(st_nf, &eb));
        }
    }
    Ok(nsettled)
}

struct SlabGraceCtx {
    rel: *mut c_void,
    horizon: u64,
    wait_xid: u64,
    rows: u32,
    pages: u32,
    err: Option<SiftError>,
}

unsafe extern "C" fn slab_grace_cb(arg: *mut c_void, tail: u32) {
    // SAFETY: `arg` is `&mut SlabGraceCtx`.
    let g = unsafe { &mut *arg.cast::<SlabGraceCtx>() };
    if g.err.is_some() {
        return;
    }
    // SAFETY: notes slab grace phase visit.
    unsafe { sift_r3_del_grace_visit() };
    let mut buf = HostBuf::INVALID;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads `tail` page under share lock.
    let st = unsafe {
        sift_host_buf_read(
            g.rel.cast::<HostRel>(),
            tail,
            SIFT_BUF_LOCK_SHARE,
            &mut buf,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        g.err = Some(err_from_buf(st, &eb));
        return;
    }
    // SAFETY: `buf.page` is a valid pinned 8 KiB page.
    let pay = unsafe { opt_slice(buf.page.add(24), SIFT_RS_BLCKSZ - 24) };
    if let Ok(hd) = L0SlabPageHeader::decode(pay) {
        g.rows = g.rows.saturating_add(hd.chain_rows);
        g.pages = g.pages.saturating_add(u32::from(hd.chain_pages));
        if (hd.flags & SIFT_L0_SLAB_HEAPREF) != 0
            && hd.max_xid >= g.horizon
            && hd.max_xid > g.wait_xid
        {
            g.wait_xid = hd.max_xid;
        }
    }
    // SAFETY: releases share-locked buffer.
    unsafe { sift_host_buf_release(&mut buf) };
}

/// Full Rust implementation of `sift_r3_l0_slab_due`.
pub(crate) unsafe fn l0_slab_due_impl(
    rel: *mut c_void,
    entry: *const CPartitionEntryBuf,
    horizon: u64,
) -> Result<CSlabDue, SiftError> {
    let mut tv = CPartTailViewBuf([0; 264]);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads partition tail view to get `l0_head`.
    let st = unsafe { sift_r3_del_part_tail_read_try(rel, entry, &mut tv, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let head = tv.l0_head();
    let mut d = CSlabDue {
        state: SIFT_SLAB_ABSENT,
        head,
        wait_xid: INVALID_FULL_XID,
    };
    if head != INVALID_BLOCK_NO {
        // SAFETY: `entry` is a valid `CPartitionEntryBuf`; `part_id` is at offset 0.
        let part_id = unsafe { *entry.cast::<u64>() };
        let mut g = SlabGraceCtx {
            rel,
            horizon,
            wait_xid: INVALID_FULL_XID,
            rows: 0,
            pages: 0,
            err: None,
        };
        // SAFETY: visits slab unit anchors via Rust `sift_r3_l0_slab_units`.
        let st2 = unsafe {
            sift_r3_l0_slab_units(
                rel,
                part_id,
                head,
                slab_grace_cb,
                (&raw mut g).cast(),
                &mut eb,
            )
        };
        if st2 != SiftStatus::Ok {
            return Err(err_from_buf(st2, &eb));
        }
        if let Some(e) = g.err {
            return Err(e);
        }
        d.wait_xid = g.wait_xid;
        // SAFETY: reads `l0_slab_flush_rows` limit via `sift_host_limit_get`.
        let due = unsafe { sift_l0_grace_due(g.rows, g.pages, g.wait_xid == INVALID_FULL_XID) };
        d.state = if due {
            SIFT_SLAB_DUE
        } else {
            SIFT_SLAB_WAITING
        };
    }
    Ok(d)
}

/// Pure-Rust implementation of `sift_r3_del_next_forced_blocker_try`.
pub(crate) unsafe fn next_forced_blocker_impl(
    rel: *mut c_void,
    part_id: *mut u64,
    key_lo: *mut u8,
    blocked_slab: *mut u32,
    out_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut e = CPartitionEntryBuf([0; 192]);
    let mut tv = CPartTailViewBuf([0; 264]);
    let mut k: *const u8 = key_lo.cast_const();
    // SAFETY: locks partition via `sift_r3_l0_manifest_lock_part_try`.
    let st = unsafe {
        sift_r3_l0_manifest_lock_part_try(rel, part_id, &mut k, (&raw mut e).cast(), err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: reads `part_id`, copies `e.key_lo()`, reads tail under lock, releases lock unconditionally.
    unsafe {
        let pid = *part_id;
        ptr::copy_nonoverlapping(e.key_lo(), key_lo, SIFT_BOUND_BYTES);
        *blocked_slab = INVALID_BLOCK_NO;
        let mut st_op = sift_r3_del_part_tail_read_try(rel, &e, &mut tv, err);
        let mut foldable = false;
        if st_op == SiftStatus::Ok && tv.pd_head() != INVALID_BLOCK_NO {
            let mut stamp = CChainStamp::default();
            st_op = sift_r3_pend_del_stamp(
                rel,
                pid,
                tv.pd_head(),
                SIFT_PD_CHAIN_UNSETTLED,
                (&raw mut stamp).cast(),
                err,
            );
            if st_op == SiftStatus::Ok && stamp.pages >= (4 * SIFT_PEND_DEL_FOLD_PAGES) as u32 {
                st_op = sift_r3_pend_del_foldable(
                    rel,
                    pid,
                    e.key_lo(),
                    0,
                    false,
                    blocked_slab,
                    &mut foldable,
                    err,
                );
            }
        }
        if st_op == SiftStatus::Ok {
            *out_more = *blocked_slab != INVALID_BLOCK_NO || foldable;
        }
        sift_r3_l0_part_lock_release(rel, pid, PART_LOCK_CHANGE);
        st_op
    }
}
