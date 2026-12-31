mod dir;
use crate::c::sift_host_check_interrupts;
use crate::f2::storage::granule::part::write_abi::xid_is_normal;
use crate::f2::storage::l0::ops::hot::{hot_write, lock_range_impl, sift_r3_l0_lock_busy, sift_r3_l0_settle};
use crate::f2::storage::l0::ops::shard_dir::CL0PageIO;
use crate::f2::storage::l0::ops::shard_dir::walk::SlabPage;
use crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at;
use crate::f2::storage::l0::ops::slab_flush_rows;
use crate::f2::storage::l0::ops::{
    CL0Bounds, INVALID_BLOCK_NUMBER, SIFT_L0_HOT, SIFT_L0_NOT_HOT, SIFT_L0_REFUSED, SIFT_L0_SLAB_HEAPREF,
    SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, SIFT_PT_L0_SLAB, SIZEOF_L0_SLAB_HDR,
};
use crate::f2::storage::l0::uniq::{CL0HeapRef, SIFT_L0_HEAPREF_CAP};
use crate::f2::storage::part::base::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_seal, sift_r3_pf_page_set_used,
};
pub use crate::storage::l0::ops::href::dir::{sift_r3_l0_href_append, sift_r3_l0_href_append_deleting};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::xid::fxid_older;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_l0::l0_wire::{L0SlabPageHeader, href_page_takes};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub const SIFT_L0_SLAB_NOCRC_OPEN: u16 = 16;
pub const SIFT_L0_HREF_MIDTXN: u16 = 1;
pub const SIFT_L0_HREF_UPDATE_NEW: u16 = 2;
pub const SIFT_L0_REC_PAGES: usize = 4;
pub const SIFT_L0_HEAPREF_MAX_PAGES: u32 = 16;
pub const SIFT_L0_HEAPREF_HARD_ROWS: u32 = 32768;
pub const SIFT_L0_HEAPREF_HARD_PAGES: u32 = 64;
pub use crate::f2::consts::SIFT_L0_MICRO_MIN;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_FLUSH_ROWS;
pub const SIFT_L0_HOT_MAX_REFS: u32 = 298;
pub const SIFT_L0_GC_MAX_BYTES: usize = 3584;
pub const SIFT_L0_GC_SHARD_HEAPREF: u16 = 0x8000;
pub const SIFT_L0_APPENDED: c_int = 0;
pub const SIFT_L0_NO_ROOM: c_int = 1;
pub const SIFT_L0_MOVED: c_int = 2;
pub use crate::f2::storage::l0::ops::pg::slab::{
    sift_r3_l0h_append_chain_try, sift_r3_l0h_append_deleting_try, sift_r3_l0h_io_alloc_try, sift_r3_l0h_io_rdlock_try,
    sift_r3_l0h_io_rdunlock, sift_r3_l0h_io_rec_begin_try, sift_r3_l0h_io_rec_done_try, sift_r3_l0h_io_rec_page_try,
    sift_r3_l0h_next_fxid, sift_r3_l0h_note_cold_href_flush, sift_r3_l0h_request_flush_try,
    sift_r3_l0h_seal_if_full_try, sift_r3_l0h_spare_abort, sift_r3_l0h_spare_fill_try, sift_r3_l0h_spare_release_try,
    sift_r3_l0h_xid_fxid_at,
};
/// Whether the last page of a chain takes `n` more references.
pub(crate) fn href_chain_takes(rel: &HostRel, part_id: u32, tail: u32, n: u32) -> Result<bool, SiftError> {
    let page = SlabPage::read(rel, part_id, tail)?;
    let limit = slab_flush_rows();
    Ok(!page.header.is_dir() && href_page_takes(page.bytes(), n, false, limit))
}
#[inline]
pub(crate) fn sift_r3_l0h_hot_result(hot: u32, out: &mut c_int) -> bool {
    if let Some(r) = sift_f2_l0::l0_wire::l0_hot_result(hot) {
        *out = r;
        true
    } else {
        false
    }
}
#[inline]
pub fn href_room(pg: *const c_char) -> u32 {
    let sl = unsafe { &*sift_r3_pf_page_data(pg.cast_mut()).cast::<L0SlabPageHeader>() };
    let prows = u32::from(sl.page_rows);
    (SIFT_L0_HEAPREF_CAP as u32).saturating_sub(prows)
}
pub unsafe fn sift_l0_href_fxid(xid: u32) -> u64 {
    unsafe { sift_r3_l0h_xid_fxid_at(sift_r3_l0h_next_fxid(), xid) }
}
pub unsafe fn sift_l0_href_format(pg: *mut c_char, prev: u32, chain_pages: u16, chain_rows: u32) {
    unsafe {
        let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
        sl.write(Default::default());
        let sl = &mut *sl;
        sl.magic = SIFT_L0_SLAB_MAGIC;
        sl.flags = SIFT_L0_SLAB_REV | SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_NOCRC_OPEN;
        sl.link_blk = prev;
        sl.chain_pages = chain_pages;
        sl.chain_rows = chain_rows;
        sl.min_xid = 0;
        sl.max_xid = 0;
        sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR);
    }
}
pub unsafe fn sift_l0_href_add(pg: *mut c_char, refs: *const CL0HeapRef, k: u32) {
    unsafe {
        let sl = sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
        let next = sift_r3_l0h_next_fxid();
        let prows = usize::from((&*sl).page_rows);
        let dst = sl.add(1).cast::<CL0HeapRef>().add(prows);
        sift_pg_base::guard::copy_opt(refs, dst, k as usize);
        let mut lo = 0u64;
        let mut hi = 0u64;
        for entry in opt_slice(refs, k as usize) {
            let xmin = entry.xmin;
            if !xid_is_normal(xmin) {
                continue;
            }
            let f = sift_r3_l0h_xid_fxid_at(next, xmin);
            lo = fxid_older(lo, f);
            if hi == 0 || f > hi {
                hi = f;
            }
        }
        let sl = &mut *sl;
        sl.min_xid = fxid_older(sl.min_xid, lo);
        if hi != 0 && (sl.max_xid == 0 || hi > sl.max_xid) {
            sl.max_xid = hi;
        }
        let new_prows = (prows as u32) + k;
        sl.page_rows = new_prows as u16;
        sl.chain_rows += k;
        sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR + new_prows * 12);
    }
}
pub unsafe fn sift_l0_href_seal(pg: *mut c_char) {
    unsafe {
        let sl = &mut *sift_r3_pf_page_data(pg).cast::<L0SlabPageHeader>();
        sl.flags = (sl.flags | SIFT_L0_SLAB_SEALED) & !SIFT_L0_SLAB_NOCRC_OPEN;
        sift_r3_pf_page_seal(pg);
    }
}
pub unsafe fn sift_r3_l0_href_first(
    io: &CL0PageIO,
    refs: *const CL0HeapRef,
    n: u32,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut blk = INVALID_BLOCK_NUMBER;
        sift_r3_l0h_io_alloc_try(io, &mut blk)?;
        let pg = sift_r3_l0h_io_rec_page_try(io, blk, SIFT_PT_L0_SLAB, true)?;
        sift_l0_href_format(pg, INVALID_BLOCK_NUMBER, 1, 0);
        sift_l0_href_add(pg, refs, n);
        *out = blk;
        Ok(())
    }
}
pub unsafe fn sift_r3_l0_href_chain_append(
    io: &CL0PageIO,
    mut tail: u32,
    mut refs: *const CL0HeapRef,
    mut n: u32,
    stored: &mut usize,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let first = tail;
        while n > 0 {
            let pg_r = sift_r3_l0h_io_rdlock_try(io, tail, SIFT_PT_L0_SLAB)?;
            let sl = &*sift_r3_pf_page_data(pg_r.cast_mut()).cast::<L0SlabPageHeader>();
            let tail_sealed = ((sl.flags) & SIFT_L0_SLAB_SEALED) != 0;
            let mut prev_pages = sl.chain_pages;
            let mut prev_rows = sl.chain_rows;
            let room = if tail_sealed { 0 } else { href_room(pg_r) };
            sift_r3_l0h_io_rdunlock(io, tail);
            let nfresh = if n <= room {
                0usize
            } else {
                ((n - room).div_ceil(SIFT_L0_HEAPREF_CAP as u32) as usize).min(SIFT_L0_REC_PAGES - 1)
            };
            let mut fresh = [INVALID_BLOCK_NUMBER; SIFT_L0_REC_PAGES];
            for slot in &mut fresh[..nfresh] {
                sift_r3_l0h_io_alloc_try(io, slot)?;
            }
            sift_r3_l0h_io_rec_begin_try(io)?;
            let (mut last_blk, mut on_tail) = (tail, 0);
            let mut last = ptr::null_mut();
            if !tail_sealed {
                last = sift_r3_l0h_io_rec_page_try(io, tail, SIFT_PT_L0_SLAB, false)?;
                let take = n.min(href_room(last));
                if take > 0 {
                    sift_l0_href_add(last, refs, take);
                }
                refs = refs.add(take as usize);
                n -= take;
                on_tail = take as usize;
            }
            let mut used = 0usize;
            while n > 0 && used < nfresh {
                let nb = fresh[used];
                used += 1;
                let np = sift_r3_l0h_io_rec_page_try(io, nb, SIFT_PT_L0_SLAB, true)?;
                if !last.is_null() {
                    sift_l0_href_seal(last);
                    let lsl = &*sift_r3_pf_page_data(last).cast::<L0SlabPageHeader>();
                    prev_pages = lsl.chain_pages;
                    prev_rows = lsl.chain_rows;
                }
                sift_l0_href_format(np, last_blk, prev_pages + 1, prev_rows);
                let take = n.min(SIFT_L0_HEAPREF_CAP as u32);
                sift_l0_href_add(np, refs, take);
                refs = refs.add(take as usize);
                n -= take;
                last = np;
                last_blk = nb;
            }
            sift_r3_l0h_io_rec_done_try(io)?;
            if tail == first {
                *stored = on_tail;
            }
            tail = last_blk;
        }
        *out = tail;
        Ok(())
    }
}
