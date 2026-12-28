use crate::f2::storage::common::{corrupt_err, scope_alloc, write_opt};
use crate::f2::storage::l0::batch_codec::sift_rs_l0_decode_batch_cols;
use crate::f2::storage::l0::ops::shard_dir::sift_l0_page_is_dir;
use crate::f2::storage::l0::ops::sift_r3_l0_rowbuf_free;
use crate::f2::storage::l0::ops::slab::{BufGuard, read_slab_rows_into};
use crate::f2::storage::l0::ops::slab::{sift_r3_l0_page_batch_at, sift_r3_l0_slab_stamp};
use crate::f2::storage::l0::rowbuf::CRowBuf;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_new_named;
use crate::f2::storage::l0::uniq::pg::sift_r3_uniq_rel_spec_snap_try;
use crate::f2::storage::l0::uniq::{CChainStamp, CItemPointerData, CL0HeapRef, CL0ShardDirData};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_l0::l0_wire::{
    L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SHARD_DIR_MAGIC,
    SIFT_L0_SHARD_DIR_SIZE, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC,
    SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, inspect_slab_page, l0_slab_sum_ok, slab_page_lsn,
};
use sift_f2_l0::wire::INVALID_BLOCK_NO;
use sift_f2_wire::page::{PageReader, SiftPageType};
use std::collections::HashSet;
struct UniqRowBufGuard(*mut CRowBuf);
impl Drop for UniqRowBufGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sift_r3_l0_rowbuf_free(self.0.cast()) };
        }
    }
}
pub(crate) struct SiftR3UniqChainStampTryArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) tail: u32,
    pub(crate) href: &'a0 mut bool,
    pub(crate) rev: *mut bool,
    pub(crate) dir: *mut CL0ShardDirData,
    pub(crate) want_dir: bool,
    pub(crate) dir_sealed: *mut bool,
    pub(crate) out: *mut CChainStamp,
}
pub(crate) unsafe fn sift_r3_uniq_chain_stamp_try(
    SiftR3UniqChainStampTryArgs {
        index,
        part_id,
        tail,
        href,
        rev,
        dir,
        want_dir,
        dir_sealed,
        out,
    }: SiftR3UniqChainStampTryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let bg = BufGuard::read_share(index, tail)?;
        let page = bg.page();
        let pr = PageReader::open(page)?;
        pr.expect(SiftPageType::L0Slab, 0, part_id as u32)?;
        let pay = pr.payload();
        let hdr = L0SlabPageHeader::decode(pay)?;
        if hdr.magic != SIFT_L0_SLAB_MAGIC || !l0_slab_sum_ok(page, want_dir) {
            return Err(corrupt_err(format!(
                "Block {tail}: the slab of partition {} is damaged.",
                part_id as u32
            )));
        }
        let stamp = CChainStamp {
            lsn: slab_page_lsn(page),
            count: u64::from(hdr.chain_rows),
            pages: u32::from(hdr.chain_pages),
            _pad: 0,
            max_xid: 0,
        };
        *href = (hdr.flags & SIFT_L0_SLAB_HEAPREF) != 0;
        write_opt(rev, (hdr.flags & SIFT_L0_SLAB_REV) != 0);
        if want_dir && sift_l0_page_is_dir(page.as_ptr().cast()) {
            if pay.len() < SIFT_L0_SLAB_HDR_SIZE + SIFT_L0_SHARD_DIR_SIZE {
                return Err(corrupt_err(format!(
                    "Block {tail}: the shard directory of partition {} is cut short.",
                    part_id as u32
                )));
            }
            let d = ptr::read_unaligned(
                page.as_ptr()
                    .add(24 + SIFT_L0_SLAB_HDR_SIZE)
                    .cast::<CL0ShardDirData>(),
            );
            if d.dir_magic != SIFT_L0_SHARD_DIR_MAGIC
                || usize::from(d.nshards) > SIFT_L0_SHARD_ABS_MAX
            {
                return Err(corrupt_err(format!(
                    "Block {tail}: the shard directory of partition {} names {} shards.",
                    part_id as u32, d.nshards
                )));
            }
            write_opt(dir, d);
            write_opt(dir_sealed, (hdr.flags & SIFT_L0_SLAB_SEALED) != 0);
        }
        write_opt(out, stamp);
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_uniq_read_href_page_try(
    index: *mut HostRel,
    part_id: u64,
    blk: u32,
    pgen_out: &mut u64,
    prows_out: &mut u32,
    prev_out: &mut u32,
    refs_out: *mut CL0HeapRef,
) -> Result<(), sift_host::SiftError> {
    let bg = BufGuard::read_share(index, blk)?;
    let page = bg.page();
    let pr = PageReader::open(page)?;
    pr.expect(SiftPageType::L0Slab, 0, part_id as u32)?;
    let hdr = L0SlabPageHeader::decode(pr.payload())?;
    let prows = usize::from(hdr.page_rows);
    if hdr.magic != SIFT_L0_SLAB_MAGIC
        || (hdr.flags & SIFT_L0_SLAB_HEAPREF) == 0
        || prows > SIFT_L0_HEAPREF_CAP
        || !l0_slab_sum_ok(page, false)
    {
        return Err(corrupt_err(format!(
            "Block {blk}: the slab of partition {} is damaged.",
            part_id as u32
        )));
    }
    let pgen = pr.opaque().generation;
    unsafe {
        write_opt(pgen_out, pgen);
        write_opt(prows_out, prows as u32);
        write_opt(prev_out, hdr.link_blk);
        if prows > 0 {
            ptr::copy_nonoverlapping(
                page.as_ptr().add(24 + SIFT_L0_SLAB_HDR_SIZE),
                refs_out.cast::<u8>(),
                prows * core::mem::size_of::<CL0HeapRef>(),
            );
        }
    }
    Ok(())
}
pub(crate) struct SiftR3UniqRefreshBatchesTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub(crate) index: *mut HostRel,
    pub(crate) _heap: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) tail: u32,
    pub(crate) rev: bool,
    pub(crate) s_stamped: bool,
    pub(crate) s_blk: u32,
    pub(crate) s_pgen: u64,
    pub(crate) s_nrefs: u32,
    pub(crate) s_pused: u32,
    pub(crate) s_stamp: CChainStamp,
    pub(crate) out_blk: &'a0 mut u32,
    pub(crate) out_pgen: &'a1 mut u64,
    pub(crate) out_nrefs: &'a2 mut u32,
    pub(crate) out_pused: &'a3 mut u32,
    pub(crate) out_stamp: &'a4 mut CChainStamp,
    pub(crate) matched_out: &'a5 mut bool,
    pub(crate) skip_out: &'a6 mut bool,
    pub(crate) tids_out: &'a7 mut *mut CItemPointerData,
    pub(crate) ntids_out: &'a8 mut u32,
}
pub(crate) unsafe fn sift_r3_uniq_refresh_batches_try(
    SiftR3UniqRefreshBatchesTryArgs {
        index,
        _heap,
        part_id,
        tail,
        rev,
        s_stamped,
        s_blk,
        s_pgen,
        s_nrefs,
        s_pused,
        s_stamp,
        out_blk,
        out_pgen,
        out_nrefs,
        out_pused,
        out_stamp,
        matched_out,
        skip_out,
        tids_out,
        ntids_out,
    }: SiftR3UniqRefreshBatchesTryArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        write_opt(tids_out, ptr::null_mut());
        write_opt(ntids_out, 0);
        write_opt(skip_out, false);
        write_opt(matched_out, false);
        let (mut spec, mut snap) = (ptr::null(), ptr::null_mut());
        let mut eb = SiftErrBuf::default();
        let st0 = sift_r3_uniq_rel_spec_snap_try(index, !rev, &mut spec, &mut snap, &mut eb);
        sift_pg_base::pg::error::check_status(st0, &eb)?;
        let mut rb_ptr = ptr::null_mut();
        let st_rb =
            sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb_ptr, &mut eb);
        sift_pg_base::pg::error::check_status(st_rb, &eb)?;
        let _rb_guard = UniqRowBufGuard(rb_ptr);
        let mut from_row = 0u32;
        if rev {
            let (mut tail_gen, mut tail_batches, mut tail_used) = (0u64, 0u32, 0u32);
            let mut matched = false;
            let mut seen = HashSet::new();
            let mut blk = tail;
            while blk != INVALID_BLOCK_NO {
                if !seen.insert(blk) {
                    return Err(corrupt_err(format!(
                        "Block {blk}: cycle in the L0 slab chain of partition {}.",
                        part_id as u32
                    )));
                }
                let bg = BufGuard::read_share(index, blk)?;
                let page = bg.page();
                let pr = PageReader::open(page)?;
                let pgen = pr.opaque().generation;
                let info = inspect_slab_page(page, blk, part_id as u32, true)?;
                let (nb, prev) = (info.hdr.nbatches, info.hdr.link_blk);
                if blk == tail {
                    tail_gen = pgen;
                    tail_batches = u32::from(nb);
                    tail_used = info.used;
                }
                let (mut start_b, mut off) = (0u16, SIFT_L0_SLAB_HDR_SIZE as u32);
                if s_stamped
                    && blk == s_blk
                    && pgen == s_pgen
                    && u32::from(nb) >= s_nrefs
                    && info.used >= s_pused
                {
                    start_b = s_nrefs as u16;
                    off = s_pused;
                    matched = true;
                }
                let pay_ptr = page.as_ptr().add(24).cast();
                for i in start_b..nb {
                    let mut bptr = ptr::null();
                    sift_r3_l0_page_batch_at(
                        index.cast(),
                        blk,
                        c_int::from(i),
                        pay_ptr,
                        info.used,
                        off,
                        &mut bptr,
                    )?;
                    sift_rs_l0_decode_batch_cols(
                        index,
                        rb_ptr.cast(),
                        spec,
                        bptr.cast::<u8>(),
                        0,
                        ptr::null(),
                    )?;
                    let bbytes = *bptr.byte_add(4).cast::<u32>();
                    off = off.saturating_add(bbytes);
                }
                if matched {
                    break;
                }
                blk = prev;
            }
            write_opt(matched_out, matched);
            write_opt(out_blk, tail);
            write_opt(out_pgen, tail_gen);
            write_opt(out_nrefs, tail_batches);
            write_opt(out_pused, tail_used);
        } else {
            let mut fwd_stamp = CChainStamp::default();
            sift_r3_l0_slab_stamp(index, part_id, tail, (&raw mut fwd_stamp))?;
            if s_stamped
                && s_blk == tail
                && s_stamp.lsn == fwd_stamp.lsn
                && s_stamp.count == fwd_stamp.count
                && s_stamp.pages == fwd_stamp.pages
            {
                write_opt(skip_out, true);
                return Ok(());
            }
            let _ = read_slab_rows_into(index, part_id, tail, rb_ptr.cast(), spec, snap)?;
            let rbn = (*rb_ptr).n.max(0) as u32;
            let matched = s_stamped && s_blk == tail && rbn >= s_nrefs;
            from_row = if matched { s_nrefs } else { 0 };
            write_opt(matched_out, matched);
            write_opt(out_blk, tail);
            write_opt(out_nrefs, rbn);
            write_opt(out_stamp, fwd_stamp);
        }
        let rbn = (*rb_ptr).n.max(0) as u32;
        if rbn > from_row {
            let cnt = (rbn - from_row) as usize;
            let tids_p = scope_alloc(cnt * core::mem::size_of::<CItemPointerData>(), false)?
                .cast::<CItemPointerData>();
            let src = opt_slice((*rb_ptr).tid.add(from_row as usize), cnt);
            let dst = opt_slice_mut(tids_p, cnt);
            for (d, &t) in dst.iter_mut().zip(src.iter()) {
                let blk = (t >> 16) as u32;
                let off = (t & 0xFFFF) as u16;
                *d = CItemPointerData::new(blk, off);
            }
            write_opt(tids_out, tids_p);
            write_opt(ntids_out, cnt as u32);
        }
        Ok(())
    }
}
