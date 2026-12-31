use crate::f2::consts::PART_LOCK_FLUSH;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::consts::{
    PART_LOCK_CHANGE, SIFT_DEL_SLAB_BUSY, SIFT_H_COMMITTED_OLD, SIFT_PD_CHAIN_UNSETTLED, SIFT_SLAB_ABSENT,
    SIFT_SLAB_DUE, SIFT_SLAB_WAITING,
};
use crate::f2::storage::l0::del::pend::{
    CPendDelIndex, sift_pdel_idx_free, sift_r3_pdel_idx_build, sift_r3_pend_del_stamp,
};
use crate::f2::storage::l0::del::pg::{sift_r3_del_grace_visit, sift_r3_del_note_flushes_try};
use crate::f2::storage::l0::del::route_slab::{sift_l0_grace_due, sift_r3_pend_del_foldable};
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CSlabDue, del_manifest_find_entry, sift_r3_del_part_tail_read_try,
};
use crate::f2::storage::l0::delvec::{CXidHorizonCacheBuf, sift_r3_dv_horizon_init_try, sift_r3_dv_horizon_status_try};
use crate::f2::storage::l0::ops::href_fetch::sift_r3_href_rows;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabPage, SlabRefs, slab_heads};
use crate::f2::storage::l0::ops::slab::{sift_r3_l0_slab_publish, slab_entry_tids};
use crate::f2::storage::l0::ops::{
    sift_r3_l0_manifest_lock_part_try, sift_r3_l0_part_lock_acquire_try, sift_r3_l0_part_lock_release,
};
use crate::f2::storage::l0::rowbuf::RowBufGuard;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_new_named;
use crate::f2::storage::l0::uniq::CChainStamp;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_l0::del_route::del_slab_hits;
use sift_f2_l0::pend_del::{PendDelRec, SIFT_PD_TID_MASK, SIFT_PEND_DEL_FOLD_PAGES};
use sift_f2_l0::wire::{INVALID_BLOCK_NO, INVALID_FULL_XID, SIFT_BOUND_BYTES, xid_is_normal};
use sift_host::SiftError;
struct PdelIdxGuard(*mut CPendDelIndex);
impl Drop for PdelIdxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sift_pdel_idx_free(self.0) };
        }
    }
}
struct FlushLockGuard {
    rel: *mut HostRel,
    part_id: u64,
    held: bool,
}
impl Drop for FlushLockGuard {
    fn drop(&mut self) {
        if self.held {
            unsafe { sift_r3_l0_part_lock_release(self.rel, self.part_id, PART_LOCK_FLUSH) };
        }
    }
}
fn build_settled_deletes(
    recs: &[CPendDelRec],
    hit: &[bool],
    settled: &mut [bool],
) -> Result<(PdelIdxGuard, c_int), SiftError> {
    unsafe {
        let mut hc = CXidHorizonCacheBuf([0u8; 528]);
        sift_r3_dv_horizon_init_try(&mut hc, INVALID_FULL_XID)?;
        let mut tids = Vec::with_capacity(recs.len());
        for i in 0..recs.len() {
            let mut is_settled = false;
            if hit[i] && xid_is_normal(recs[i].xmax) {
                is_settled = sift_r3_dv_horizon_status_try(&mut hc, recs[i].xmax) == SIFT_H_COMMITTED_OLD;
            }
            settled[i] = is_settled;
            if is_settled {
                tids.push(recs[i].tid & SIFT_PD_TID_MASK);
            }
        }
        let nsettled = tids.len() as i32;
        let px = if nsettled > 0 {
            let mut px_ptr = ptr::null_mut();
            sift_r3_pdel_idx_build(tids.as_ptr(), nsettled, &mut px_ptr)?;
            PdelIdxGuard(px_ptr)
        } else {
            PdelIdxGuard(ptr::null_mut())
        };
        Ok((px, nsettled))
    }
}

pub(crate) unsafe fn del_slab_flush_impl(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    tail: u32,
    recs_ptr: &[CPendDelRec],
    n: c_int,
    done_ptr: &mut [bool],
) -> Result<c_int, SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let (recs, done) = (recs_ptr, done_ptr);
        let pd_recs: Vec<PendDelRec> =
            recs.iter().map(|r| PendDelRec { tid: r.tid, xmax: r.xmax, cmax: r.cmax }).collect();
        let kind = SlabKind::of(&*rel, part_id as u32, tail)?;
        if kind.directory || !kind.refs {
            let mut tids = slab_entry_tids(rel, part_id, tail, &*spec)?;
            tids.sort_unstable();
            let (nhit, _) = del_slab_hits(&tids, &pd_recs);
            return Ok(if nhit > 0 { SIFT_DEL_SLAB_BUSY } else { -1 });
        }
        let mut slab = SlabRefs::read(&*rel, part_id as u32, tail)?;
        let mut tids = slab.tids();
        tids.sort_unstable();
        let (nhit, hit) = del_slab_hits(&tids, &pd_recs);
        if nhit == 0 {
            return Ok(-1);
        }
        let got_lock = sift_r3_l0_part_lock_acquire_try(rel, part_id, PART_LOCK_FLUSH, true)?;
        if !got_lock {
            return Ok(SIFT_DEL_SLAB_BUSY);
        }
        let lock_guard = FlushLockGuard { rel, part_id, held: true };
        let mut settled = vec![false; nu];
        let (px_guard, nsettled) = build_settled_deletes(recs, &hit, &mut settled)?;
        let mut rb_ptr = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb_ptr))?;
        let rb_guard = RowBufGuard(rb_ptr);
        let (refs, count) = (slab.refs.as_mut_ptr(), slab.refs.len() as u32);
        sift_r3_href_rows(rel, ptr::null_mut(), px_guard.0.cast(), refs, count, rb_ptr.cast(), ptr::null())?;
        let mut pub_ok = false;
        sift_r3_l0_slab_publish(
            rel,
            part_id,
            key_lo,
            spec,
            rb_ptr.cast(),
            slab.pages.as_ptr(),
            slab.pages.len() as c_int,
            ptr::null(),
            &mut pub_ok,
        )?;
        for i in 0..nu {
            done[i] |= settled[i];
        }
        let mut entry = CPartitionEntryBuf([0; 192]);
        let have_entry = del_manifest_find_entry(rel, part_id, key_lo, &mut entry)?;
        drop(rb_guard);
        drop(px_guard);
        drop(lock_guard);
        if have_entry {
            sift_r3_del_note_flushes_try(rel, &entry)?;
        }
        Ok(nsettled)
    }
}
pub(crate) unsafe fn l0_slab_due_impl(
    rel: *mut HostRel,
    entry: *const CPartitionEntryBuf,
    horizon: u64,
) -> Result<CSlabDue, SiftError> {
    unsafe {
        let mut tv = CPartTailViewBuf([0; 264]);
        sift_r3_del_part_tail_read_try(rel, entry, &mut tv)?;
        let head = tv.l0_head();
        let mut d = CSlabDue { state: SIFT_SLAB_ABSENT, head, wait_xid: INVALID_FULL_XID };
        if head != INVALID_BLOCK_NO {
            let part_id = entry.cast::<u64>().read_unaligned();
            let (mut rows, mut pages) = (0u32, 0u32);
            for tail in slab_heads(&*rel, part_id as u32, head)? {
                sift_r3_del_grace_visit();
                let header = SlabPage::read(&*rel, part_id as u32, tail)?.header;
                rows = rows.saturating_add(header.chain_rows);
                pages = pages.saturating_add(u32::from(header.chain_pages));
                if header.is_heapref() && header.max_xid >= horizon {
                    d.wait_xid = d.wait_xid.max(header.max_xid);
                }
            }
            let due = sift_l0_grace_due(rows, pages, d.wait_xid == INVALID_FULL_XID);
            d.state = if due { SIFT_SLAB_DUE } else { SIFT_SLAB_WAITING };
        }
        Ok(d)
    }
}
pub(crate) unsafe fn next_forced_blocker_impl(
    rel: *mut HostRel,
    part_id: &mut u64,
    key_lo: *mut u8,
    blocked_slab: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut e = CPartitionEntryBuf([0; 192]);
        let mut tv = CPartTailViewBuf([0; 264]);
        let mut k: *const u8 = key_lo.cast_const();
        sift_r3_l0_manifest_lock_part_try(rel, part_id, &mut k, (&raw mut e).cast())?;
        let pid = *part_id;
        sift_pg_base::guard::copy_opt(e.key_lo(), key_lo, SIFT_BOUND_BYTES);
        *blocked_slab = INVALID_BLOCK_NO;
        let res: Result<bool, sift_host::SiftError> = (|| {
            sift_r3_del_part_tail_read_try(rel, &e, &mut tv)?;
            let mut foldable = false;
            if tv.pd_head() != INVALID_BLOCK_NO {
                let mut stamp = CChainStamp::default();
                sift_r3_pend_del_stamp(rel, pid, tv.pd_head(), SIFT_PD_CHAIN_UNSETTLED, &raw mut stamp)?;
                if stamp.pages >= (4 * SIFT_PEND_DEL_FOLD_PAGES) as u32 {
                    sift_r3_pend_del_foldable(rel, pid, e.key_lo(), 0, false, blocked_slab, &mut foldable)?;
                }
            }
            Ok(*blocked_slab != INVALID_BLOCK_NO || foldable)
        })();
        sift_r3_l0_part_lock_release(rel, pid, PART_LOCK_CHANGE);
        res
    }
}
