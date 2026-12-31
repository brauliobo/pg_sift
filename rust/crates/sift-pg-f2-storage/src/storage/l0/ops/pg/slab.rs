use crate::f2::consts::RELKIND_INDEX;
use crate::f2::manifest::common::CSiftPartTailView;
use crate::f2::manifest::core_f2::sift_vm_rmgr_active;
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::manifest::mf::rt_parts::part_tail_commit_heads_inner;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::{CExtent, CPartDesc, CPendDelRec};
use crate::f2::storage::abi::consts::SIFT_L0_SLAB_ROOM;
use crate::f2::storage::build::bl::{StageRows, bl_blk_open, bl_xlog_cmd, l0_batch_bytes, l0_batch_rows, page_mut};
use crate::f2::storage::build::du::unit_to_status;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::delvec_wire::sift_l0_slab_sum_ok;
use crate::f2::storage::l0::ops::hot::lock_range_impl;
use crate::f2::storage::l0::ops::href::{SIFT_L0_APPENDED, SIFT_L0_MOVED, SIFT_L0_NO_ROOM};
use crate::f2::storage::l0::ops::pg::l0::sift_r3_l0_part_tail_widen_bounds_try;
use crate::f2::storage::l0::ops::slab::chain_to_append;
use crate::f2::storage::l0::ops::slab::slab_limits;
use crate::f2::storage::l0::ops::{
    CL0Bounds, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, SIFT_PT_L0_SLAB, SIZEOF_L0_SLAB_HDR,
};
use crate::f2::storage::l0::rows::slab_batches;
use crate::f2::storage::part::base::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_get_used, sift_r3_pf_page_seal,
};
use crate::f2::storage::root::stor::stor_rel_info;
use crate::host::input_ptr;
pub use crate::storage::l0::ops::pg::href::*;
pub use crate::storage::l0::ops::pg::href_append::*;
pub use crate::storage::l0::ops::pg::href_io::*;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_alloc::BudgetVec;
use sift_f2_l0::batch_wire::BatchHeader;
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::slab_page::{NewSlab, SlabAppend};
use sift_f2_l0::staged::PartRange;
use sift_f2_manifest::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_base::zero::FromZeros;
/* ---- `l0_ffi/slab/{mod,hooks}.rs` hooks ---- */
pub unsafe fn sift_r3_l0c_slab_dropped_refs_conflict_try(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut r = StageRows::new(1, 0, rel);
        unsafe { r.flush(err) }
    })
}

pub unsafe fn sift_r3_l0c_manifest_publish_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    d: *const CPartDesc,
    key_sig: u32,
    release: *const CExtent,
    nrelease: c_int,
    committed_out: &mut bool,
    is_table_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *committed_out = false;
        *is_table_out = stor_rel_info(rel, ptr::null_mut()).result_code != RELKIND_INDEX;

        let mut edit = <CSiftManifestEdit as sift_pg_base::zero::FromZeros>::new_zeroed();
        edit.part_id = part_id;
        edit.key_lo = key_lo;
        edit.set_l0_slab = true;
        edit.new_l0_slab_blk = INVALID_BLOCK_NUMBER;
        edit.add_parts = d.cast();
        edit.nadd = i32::from(!d.is_null());
        edit.key_sig = key_sig;
        edit.committed = committed_out;
        edit.release = release;
        edit.nrelease = nrelease;
        let res = manifest_commit_inner(rel, &edit).map(|_| ());
        unit_to_status(res, err)
    }
}
/// Puts batch `rec` on a page of a chain which then has `pages` pages, and had `nrows` rows.
unsafe fn slab_place_batch(
    pg: *mut c_char,
    new_page: Option<NewSlab>,
    rec: *const c_char,
    pages: u32,
    nrows: u32,
) -> Result<(), SiftError> {
    // SAFETY: the caller holds the page exclusively, and a batch begins with its length.
    let (page, batch) = unsafe { (page_mut(pg), l0_batch_bytes(rec)) };
    let head = BatchHeader::read(batch)?;
    let (max_pages, max_rows) = slab_limits();
    // SAFETY: the transaction counter is a plain value.
    let fxid = unsafe { sift_r3_l0h_xid_fxid_at(sift_r3_l0h_next_fxid(), head.xmin) };
    let chain_rows = nrows + u32::from(head.nrows);
    let append = SlabAppend { new_page, batch, fxid, chain_rows, seal: pages >= max_pages || chain_rows >= max_rows };
    append.ready(page)?.apply();
    Ok(())
}
unsafe fn lock_slab_buf(rel: *mut HostRel, blk: u32, pid: u32, excl: bool) -> Result<(c_int, *mut c_char), SiftError> {
    unsafe {
        let (buf, pg) =
            crate::f2::storage::build::bl::bl_blk_open(rel, blk, if excl { 2 } else { 1 }, true, pid, SIFT_PT_L0_SLAB)?;
        let pg_bytes = sift_pg_base::guard::opt_slice(pg.cast::<u8>(), 28);
        let magic = u32::from_le_bytes([pg_bytes[24], pg_bytes[25], pg_bytes[26], pg_bytes[27]]);
        let used = sift_r3_pf_page_get_used(pg);
        if magic != SIFT_L0_SLAB_MAGIC || !{ sift_l0_slab_sum_ok(pg.cast(), false) } || used < SIZEOF_L0_SLAB_HDR {
            bl_unlock_rel_buf(buf);
            return Err(corrupt_err(format!("Block {blk}: the slab of partition {pid} is damaged.")));
        }
        Ok((buf, pg))
    }
}
/// The pages of a slab, and whether it takes more.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SlabChain {
    pub tail: u32,
    pub pages: c_int,
    pub rows: u32,
    pub sealed: bool,
    pub reverse: bool,
    pub live: bool,
}

impl SlabChain {
    pub const EMPTY: Self =
        Self { tail: INVALID_BLOCK_NUMBER, pages: 0, rows: 0, sealed: false, reverse: false, live: false };
}
unsafe fn slab_add_page(
    x: *mut u8,
    guard: *mut u8,
    rel: *mut HostRel,
    pid: u64,
    c: &mut SlabChain,
    rec: *const c_char,
    stored: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        let m = crate::f2::storage::l0::del::pg::meta_new_inner(rel, guard.cast())?;
        let blk = m.blk;
        let pgen = m.gen_id;
        let b_nrows = u32::from(l0_batch_rows(rec));
        let nr = c.rows + b_nrows;
        let (mp, fr) = slab_limits();
        let seal = ((c.pages + 1) as u32) >= mp || nr >= fr;
        if c.reverse && { sift_vm_rmgr_active() } {
            let (buf, _) = crate::f2::storage::build::bl::bl_blk_open(rel, blk, 0, false, 0, 0)?;
            let xr = crate::f2::storage::l0::ops::xlog::sift_r3_l0_xlog_append(
                rel,
                buf,
                pgen,
                pid as u32,
                c.tail,
                (c.pages + 1) as u16,
                nr,
                SIFT_L0_SLAB_REV,
                true,
                seal,
                rec,
            );

            bl_unlock_rel_buf(buf);
            xr?;
            c.tail = blk;
            c.pages += 1;
            return Ok(());
        }

        crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 0, 0, false)?;
        let (new_buf, _) = crate::f2::storage::build::bl::bl_blk_open(rel, blk, 0, false, 0, 0)?;
        let pg = crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, new_buf, true)?;

        let (prev_blk, chain_pages, flags) =
            if c.reverse { (c.tail, (c.pages + 1) as u16, SIFT_L0_SLAB_REV) } else { (INVALID_BLOCK_NUMBER, 0, 0) };
        let new_page = NewSlab { generation: pgen, part_id: pid as u32, prev_blk, chain_pages, flags };
        slab_place_batch(pg, Some(new_page), rec, c.pages as u32 + 1, c.rows)?;
        if !c.reverse {
            let (pb, _) = lock_slab_buf(rel, c.tail, pid as u32, true)?;
            let prev = crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, pb, false)?;
            {
                let sl = &mut *sift_r3_pf_page_data(prev).cast::<L0SlabPageHeader>();
                sl.link_blk = blk;
                sl.flags |= SIFT_L0_SLAB_SEALED;
                sift_r3_pf_page_seal(prev);
            }
        }

        crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 3, 0, false)?;
        if !c.reverse {
            crate::f2::storage::build::bl::bl_guard_cmd(guard, ptr::null_mut(), 1, false);
            crate::f2::storage::build::bl::bl_guard_cmd(guard, rel, 0, false);
            *stored += b_nrows as usize;
        }

        crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 4, 0, false)?;
        c.tail = blk;
        c.pages += 1;
        Ok(())
    }
}

unsafe fn slab_place_or_add(
    x: *mut u8,
    guard: *mut u8,
    rel: *mut HostRel,
    pid: u64,
    c: &mut SlabChain,
    rec: *const c_char,
    anchor: u32,
    stored: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        let b_nrows = u32::from(l0_batch_rows(rec));
        let rh = sift_pg_base::guard::opt_slice(rec.cast::<u8>(), 8);
        let b_bytes = u32::from_le_bytes([rh[4], rh[5], rh[6], rh[7]]);
        let mut buf: c_int = 0;
        let mut pg_ptr: *mut c_char = ptr::null_mut();
        if c.tail != INVALID_BLOCK_NUMBER {
            crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 0, 0, false)?;
            let (b, p) = lock_slab_buf(rel, c.tail, pid as u32, true)?;
            buf = b;
            pg_ptr = p;
        }
        if buf != 0 && ({ sift_r3_pf_page_get_used(pg_ptr) } as usize) + (b_bytes as usize) <= SIFT_PAGE_PAYLOAD {
            let (mp, fr) = slab_limits();
            let nr = c.rows + b_nrows;
            let seal = (c.pages as u32) >= mp || nr >= fr;
            if sift_vm_rmgr_active() {
                crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 5, 0, false)?;
                let xr = crate::f2::storage::l0::ops::xlog::sift_r3_l0_xlog_append(
                    rel,
                    buf,
                    0,
                    pid as u32,
                    INVALID_BLOCK_NUMBER,
                    c.pages as u16,
                    nr,
                    0,
                    false,
                    seal,
                    rec,
                );

                bl_unlock_rel_buf(buf);
                xr?;
            } else {
                let pg = crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 1, buf, false)?;

                slab_place_batch(pg, None, rec, c.pages as u32, c.rows)?;
                crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 2, 0, false)?;
            }
            if !c.reverse || c.tail == anchor {
                *stored += b_nrows as usize;
            }
        } else {
            if buf != 0 {
                bl_unlock_rel_buf(buf);
            }
            {
                crate::f2::storage::build::bl::bl_xlog_cmd(rel, x, 5, 0, false)?;
                slab_add_page(x, guard, rel, pid, c, rec, stored)?;
            }
        }
        c.rows += b_nrows;
        Ok(())
    }
}

pub(crate) fn batch_rows(batch: &[u8]) -> usize {
    // SAFETY: a batch begins with its header.
    unsafe { l0_batch_rows(batch.as_ptr().cast()) as usize }
}

/// Writes batches at the end of `chain`, in new pages where they are needed, and adds the rows that are readable to
/// `stored`, also when an error follows. The caller holds the partition.
pub(crate) unsafe fn slab_commit_batches(
    rel: *mut HostRel,
    key_lo: *const u8,
    entry: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    batches: &[BudgetVec<u8>],
    bounds: &CL0Bounds,
    chain: &mut SlabChain,
    stored: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        let (part_id, anchor) = (entry.part_id, chain.tail);
        let is_first = anchor == INVALID_BLOCK_NUMBER;
        if !is_first {
            sift_r3_l0_part_tail_widen_bounds_try(
                rel,
                ptr::from_ref(entry).cast(),
                ptr::from_ref(tail).cast(),
                bounds,
            )?;
        }
        let (guard, x, holdoff) = slab_guard_setup(rel)?;
        let (mut published, mut placed) = (false, 0);
        let run = (|| {
            for batch in batches {
                slab_place_or_add(x, guard, rel, part_id, chain, batch.as_ptr().cast(), anchor, &mut placed)?;
            }
            let bytes = batches.iter().map(|batch| batch.len() as u64).sum();
            StageRows { value: bytes, ..StageRows::new(1, 4, rel) }.flush_result()?;
            if chain.reverse && chain.tail != anchor {
                let mut edit = init_slab_edit(part_id, key_lo, &mut published);
                edit.set_l0_slab = true;
                edit.new_l0_slab_blk = chain.tail;
                edit.new_l0_pages = chain.pages as u32;
                edit.new_l0_rows = u64::from(chain.rows);
                edit_set_l0_bounds(&mut edit, !is_first, Some(tail), bounds);
                part_tail_commit_heads_inner(rel, entry, tail, &edit)?;
            }
            Ok(())
        })();
        slab_guard_teardown(guard, x, holdoff, published, run.is_err());
        *stored += if published { batches.iter().map(|batch| batch_rows(batch)).sum() } else { placed };
        run
    }
}

/// Adds rows to the slab of a partition together with deletes, in one record, and says whether they were, or why not.
/// `stored` counts the rows that are there, also when an error follows.
pub(crate) unsafe fn slab_append_deleting(
    rel: *mut HostRel,
    range: &PartRange,
    rows: &Rows,
    bounds: &CL0Bounds,
    dels: &[CPendDelRec],
    stored: &mut usize,
) -> Result<c_int, SiftError> {
    unsafe {
        let (part_id, key_lo) = (range.part_id, range.key_lo.as_ptr());
        let batches = slab_batches(rows)?.unwrap_or_default();
        let [batch] = &batches[..] else {
            return Ok(SIFT_L0_NO_ROOM);
        };
        if batch.len() > SIFT_L0_SLAB_ROOM {
            return Ok(SIFT_L0_NO_ROOM);
        }
        let mut entry = SiftPartitionEntry::default();
        if !lock_range_impl(rel, part_id, key_lo, range.key_hi.as_ptr(), (&raw mut entry).cast())? {
            return Ok(SIFT_L0_MOVED);
        }
        let lock = PartLock::Change.of(&*rel, part_id).adopt(LockMode::EXCLUSIVE);
        let mut tail = CSiftPartTailView::new_zeroed();
        part_tail_read_inner(rel, &entry, &mut tail)?;
        let chain = chain_to_append(&*rel, part_id as u32, tail.l0_head)?;
        let (max_pages, _) = slab_limits();
        let has_room = !chain.live && !chain.sealed && (chain.pages + 1) as u32 <= max_pages;
        let (recs, count) = (dels.as_ptr().cast(), dels.len() as c_int);
        if !slab_pdel_can_place(rel, &entry, &tail, recs, count)? || !has_room {
            return Ok(SIFT_L0_NO_ROOM);
        }
        slab_widen_bounds_if_head(rel, &entry, &tail, bounds)?;
        let (guard, x, holdoff) = slab_guard_setup(rel)?;
        let (mut published, mut fused) = (false, false);
        let mut edit = init_slab_edit(part_id, key_lo, &mut published);
        let run = (|| {
            let (slab_page, dels_page) = slab_alloc_and_begin(rel, guard, &tail, c"l0_slab_append", x)?;
            if tail.pd_head != INVALID_BLOCK_NUMBER {
                slab_pdel_place(rel, &entry, &tail, recs, count, 0, x)?;
            }
            let batch_at = batch.as_ptr().cast();
            if tail.l0_head == INVALID_BLOCK_NUMBER {
                let (buf, _) = bl_blk_open(rel, slab_page.blk, 0, false, 0, 0)?;
                let page = bl_xlog_cmd(rel, x, 1, buf, true)?;
                let new_page = NewSlab {
                    generation: slab_page.gen_id,
                    part_id: part_id as u32,
                    prev_blk: INVALID_BLOCK_NUMBER,
                    chain_pages: 1,
                    flags: SIFT_L0_SLAB_REV,
                };
                slab_place_batch(page, Some(new_page), batch_at, 1, 0)?;
                edit.set_l0_slab = true;
                edit.new_l0_slab_blk = slab_page.blk;
                edit.new_l0_pages = 1;
                edit.new_l0_rows = rows.len() as u64;
                edit_set_l0_bounds(&mut edit, false, None, bounds);
                fused = true;
            } else {
                let (buf, page) = lock_slab_buf(rel, chain.tail, part_id as u32, true)?;
                if sift_r3_pf_page_get_used(page) as usize + batch.len() > SIFT_PAGE_PAYLOAD {
                    bl_unlock_rel_buf(buf);
                    return Ok(());
                }
                let page = bl_xlog_cmd(rel, x, 1, buf, false)?;
                slab_place_batch(page, None, batch_at, chain.pages as u32, chain.rows)?;
                fused = true;
            }
            if tail.pd_head == INVALID_BLOCK_NUMBER {
                edit.set_pend_del = true;
                edit.new_pend_del_blk = slab_pdel_first(rel, x, dels_page, part_id, recs, count)?;
                edit.new_pend_del_pages = 1;
                edit.new_pend_del_recs = dels.len() as u64;
            }
            bl_xlog_cmd(rel, x, 2, 0, false)?;
            if !edit.set_l0_slab {
                *stored = rows.len();
            }
            if edit.set_l0_slab || edit.set_pend_del {
                part_tail_commit_heads_inner(rel, &entry, &tail, &edit)?;
            }
            Ok::<_, SiftError>(())
        })();
        slab_guard_teardown(guard, x, holdoff, published, run.is_err());
        if published && edit.set_l0_slab {
            *stored = rows.len();
        }
        run?;
        if !fused {
            return Ok(SIFT_L0_NO_ROOM);
        }
        if !dels.is_empty() {
            StageRows { rows: input_ptr(key_lo), value: part_id, ..StageRows::new(1, 10, rel) }.flush_result()?;
        }
        drop(lock);
        if edit.set_l0_slab {
            sift_r3_l0h_request_flush_try(rel, part_id, key_lo, false)?;
        }
        Ok(SIFT_L0_APPENDED)
    }
}
