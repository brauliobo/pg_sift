use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::common::{corrupt_err, scope_alloc, write_opt};
use crate::f2::storage::l0::ops::shard_dir::sift_l0_page_is_dir;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabWalk, slab_stamp};
use crate::f2::storage::l0::ops::slab::read_slab;
use crate::f2::storage::l0::rows::SlabGranules;
use crate::f2::storage::l0::uniq::pg::sift_r3_uniq_rel_spec_snap_try;
use crate::f2::storage::l0::uniq::{CChainStamp, CItemPointerData, CL0HeapRef, CL0ShardDirData};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_l0::l0_wire::{
    L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_SHARD_DIR_SIZE, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF,
    SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, l0_slab_sum_ok, slab_page_lsn,
};
use sift_f2_l0::rows::batch::{Pick, batch_tids};
use sift_f2_wire::page::{PageReader, SiftPageType};
use sift_f2_wire::page::{SiftPageOpaque, page_used};
use sift_pg_base::read_page::ReadPage;
use sift_pg_table::rows::{layout_of, new_rows};
use std::rc::Rc;
pub(crate) unsafe fn sift_r3_uniq_chain_stamp_try(
    index: *mut HostRel,
    part_id: u64,
    tail: u32,
    href: &mut bool,
    rev: *mut bool,
    dir: *mut CL0ShardDirData,
    want_dir: bool,
    dir_sealed: *mut bool,
    out: *mut CChainStamp,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let page = ReadPage::read(&*index, tail)?;
        let page = &*page;
        let pr = PageReader::open(page)?;
        pr.check_header(SiftPageType::L0Slab, 0, part_id as u32)?;
        let pay = pr.payload();
        let hdr = L0SlabPageHeader::of(page);
        if hdr.magic != SIFT_L0_SLAB_MAGIC || !l0_slab_sum_ok(page, want_dir) {
            return Err(corrupt_err(format!("Block {tail}: the slab of partition {} is damaged.", part_id as u32)));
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
            let d = CL0ShardDirData::decode(page, tail)?;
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
    // SAFETY: the caller passes an open index.
    let page = ReadPage::read(unsafe { &*index }, blk)?;
    let page = &*page;
    let pr = PageReader::open(page)?;
    pr.check_header(SiftPageType::L0Slab, 0, part_id as u32)?;
    let hdr = L0SlabPageHeader::of(page);
    let prows = usize::from(hdr.page_rows);
    if hdr.magic != SIFT_L0_SLAB_MAGIC
        || (hdr.flags & SIFT_L0_SLAB_HEAPREF) == 0
        || prows > SIFT_L0_HEAPREF_CAP
        || !l0_slab_sum_ok(page, false)
    {
        return Err(corrupt_err(format!("Block {blk}: the slab of partition {} is damaged.", part_id as u32)));
    }
    let pgen = pr.opaque().generation;
    unsafe {
        write_opt(pgen_out, pgen);
        write_opt(prows_out, prows as u32);
        write_opt(prev_out, hdr.link_blk);
        if prows > 0 {
            sift_pg_base::guard::copy_opt(
                page.as_ptr().add(24 + SIFT_L0_SLAB_HDR_SIZE),
                refs_out.cast::<u8>(),
                prows * core::mem::size_of::<CL0HeapRef>(),
            );
        }
    }
    Ok(())
}

pub(crate) unsafe fn sift_r3_uniq_refresh_batches_try(
    index: *mut HostRel,
    _heap: *mut HostRel,
    part_id: u64,
    tail: u32,
    rev: bool,
    s_stamped: bool,
    s_blk: u32,
    s_pgen: u64,
    s_nrefs: u32,
    s_pused: u32,
    s_stamp: CChainStamp,
    out_blk: &mut u32,
    out_pgen: &mut u64,
    out_nrefs: &mut u32,
    out_pused: &mut u32,
    out_stamp: &mut CChainStamp,
    matched_out: &mut bool,
    skip_out: &mut bool,
    tids_out: &mut *mut CItemPointerData,
    ntids_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        write_opt(tids_out, ptr::null_mut());
        write_opt(ntids_out, 0);
        write_opt(skip_out, false);
        write_opt(matched_out, false);
        let (spec, snap) = sift_r3_uniq_rel_spec_snap_try(index, !rev)?;
        let spec = &*spec.cast::<CSiftPartSpec>();
        let added = if rev {
            let layout = Rc::new(layout_of(spec));
            let (mut granules, mut added) = (SlabGranules::new(&layout), Vec::new());
            let (mut tail_gen, mut tail_batches, mut tail_used) = (0u64, 0u32, 0u32);
            let mut matched = false;
            for page in SlabWalk::new(&*index, part_id as u32, tail) {
                let page = page?;
                page.check()?;
                let (generation, used) =
                    (SiftPageOpaque::decode(page.bytes()).generation, page_used(page.bytes()) as u32);
                let batches = u32::from(page.header.nbatches);
                if page.blk == tail {
                    (tail_gen, tail_batches, tail_used) = (generation, batches, used);
                }
                matched =
                    s_stamped && page.blk == s_blk && generation == s_pgen && batches >= s_nrefs && used >= s_pused;
                for batch in page.batches()?.skip(if matched { s_nrefs as usize } else { 0 }) {
                    added.extend(batch_tids(batch?, &layout, &mut granules)?);
                }
                if matched {
                    break;
                }
            }
            write_opt(matched_out, matched);
            write_opt(out_blk, tail);
            write_opt(out_pgen, tail_gen);
            write_opt(out_nrefs, tail_batches);
            write_opt(out_pused, tail_used);
            added
        } else {
            let fwd_stamp = slab_stamp(&*index, part_id as u32, tail)?;
            if s_stamped
                && s_blk == tail
                && s_stamp.lsn == fwd_stamp.lsn
                && s_stamp.count == fwd_stamp.count
                && s_stamp.pages == fwd_stamp.pages
            {
                write_opt(skip_out, true);
                return Ok(());
            }
            let (no_col, mut rows) = (vec![false; spec.ncols.max(0) as usize], new_rows(spec)?);
            let pick = Pick { tid: None, cols: Some(&no_col) };
            read_slab(&*index, part_id, tail, spec, snap, &pick, Some(&mut rows))?;
            let count = rows.len() as u32;
            let matched = s_stamped && s_blk == tail && count >= s_nrefs;
            write_opt(matched_out, matched);
            write_opt(out_blk, tail);
            write_opt(out_nrefs, count);
            write_opt(out_stamp, fwd_stamp);
            rows.tids()[if matched { s_nrefs as usize } else { 0 }..].to_vec()
        };
        if !added.is_empty() {
            let tids = scope_alloc(size_of_val(&added[..]), false)?.cast::<CItemPointerData>();
            for (at, &tid) in added.iter().enumerate() {
                tids.add(at).write(CItemPointerData::from_u64(tid));
            }
            write_opt(tids_out, tids);
            write_opt(ntids_out, added.len() as u32);
        }
        Ok(())
    }
}
