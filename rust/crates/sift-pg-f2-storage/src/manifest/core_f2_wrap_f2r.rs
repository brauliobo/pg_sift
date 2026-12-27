#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]

use crate::manifest::core_f2_leaf::{
    Cf2AlignedBlocks, Cf2AllocateBlock, Cf2Blocks, Cf2BulkFinish, Cf2BulkStart, Cf2BulkWrite,
    Cf2ChainPage, Cf2DeltaExtents, Cf2DiskFull, Cf2DvExtents, Cf2EmitBlock, Cf2Extend,
    Cf2FillChain, Cf2FillPages, Cf2Ledger, Cf2LogPages, Cf2Prepare, Cf2Smgr, Cf2StoreContext,
    Cf2StoreExtents, Cf2StoreOpen, Cf2StreamBegin, Cf2StreamNext, Cf2TestPoint, Cf2VacuumDelay,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg_leaf;
use std::collections::HashSet;

use sift_abi::format::SIFT_PART_FLAG_SCOPE;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartDesc};

use super::core_f2_leaf::*;
use super::core_f2_wrap_pg::*;
use super::pg_io::{CSiftXlog, SiftF2BlockEmitFn};
use super::rt_bulk::{SiftBlkAllocFn, SiftChainFillFn, SiftChainPageFn, SiftPagesFillFn};
use super::rt_io_meta::CSiftIoBufMeta;
use super::{CSiftExtent, core_f2_dsm_rt};
use crate::host::sift_mem_maint_kb;
use crate::host::{sift_progress_page, sift_progress_requests};

use crate::f2::manifest::common::SIFT_BLK_SCOPE;
const SIFT_BLK_PROJ_DIR: u32 = 12;
const SIFT_BLK_PROJ: u32 = 13;
use crate::abi::consts::SIFT_PT_L0_SLAB;
use crate::f2::manifest::common::SIFT_L0_SLAB_MAGIC;

use crate::f2::consts::SIFT_BULK_PAGES;
const XLR_NORMAL_MAX_BLOCK_ID: c_int = 4;

/* ---- `f2_rt_walk`, `f2_rt_bulk`, `f2_rt_io_meta` wrappers (`sift_f2r_pg_*`) ---- */

#[inline]
pub(crate) unsafe fn sift_f2r_pg_emit_try(
    emit: SiftF2BlockEmitFn,
    ctx: *mut c_void,
    kind: u32,
    generation: u64,
    start: u32,
    nblocks: u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2EmitBlock {
        p1: ctx,
        p0: (emit as usize) as *mut c_void,
        n2: nblocks,
        n1: start,
        n0: kind,
        u0: generation,
    };
    unsafe { a.try_call() }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_open_part_try(
    rel: *mut HostRel,
    open_cx: *mut HostMemCtx,
    kind: u32,
    d: *const SiftPartDesc,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
    out_is_packed: &mut bool,
    out_packed_blk: &mut u32,
    out_ext: *mut *mut CSiftExtent,
    out_n: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2StoreContext; p2: d.cast_mut().cast(), p1: open_cx.cast(), p0: rel.cast(), n2: part_id, n1: header_blk, n0: kind, u0: part_gen);
    unsafe {
        *out_is_packed = false;
        *out_packed_blk = INVALID_BLOCK_NUMBER;
        *out_ext = ptr::null_mut();
        *out_n = 0;
        let st = a.call(err);
        if st == SiftStatus::Ok {
            *out_is_packed = a.b0;
            *out_packed_blk = a.n3;
            *out_ext = a.p3.cast();
            *out_n = a.i0 as c_int;
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_part_wide_try(
    rel: *mut HostRel,
    open_cx: *mut HostMemCtx,
    d: *const SiftPartDesc,
    part_id: u32,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2StoreOpen; p2: d.cast_mut().cast(), p1: open_cx.cast(), p0: rel.cast(), n0: part_id);
    unsafe {
        let status = a.try_call();
        write_extents(status, out_ext, out_n, a.p3.cast(), a.i0 as c_int)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_delta_try(
    rel: *mut HostRel,
    a_ptr: *const SiftColDeltaAnchor,
    part_id: u32,
    out_ext: *mut *mut CSiftExtent,
    out_n: &mut c_int,
    out_bad: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DeltaExtents; p1: a_ptr.cast_mut().cast(), p0: rel.cast(), n0: part_id);
    unsafe {
        *out_ext = ptr::null_mut();
        *out_n = 0;
        *out_bad = false;
        a.try_call()?;

        *out_bad = a.b0;
        *out_ext = a.p2.cast();
        *out_n = a.i0 as c_int;

        Ok(())
    }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_dv_try(
    rel: *mut HostRel,
    d: *const SiftPartDesc,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2DvExtents; p1: d.cast_mut().cast(), p0: rel.cast());
    unsafe {
        let status = a.try_call();
        write_extents(status, out_ext, out_n, a.p2.cast(), a.i0 as c_int)
    }
}

pub(crate) unsafe fn sift_f2r_pg_walk_slab_try(
    rel: *mut HostRel,
    open_cx: *mut HostMemCtx,
    part_id: u64,
    l0_head: u32,
    emit_ctx: *mut c_void,
    on_slab_page: unsafe extern "C" fn(*mut c_void, u32, u32),
    out_is_dir: *mut bool,
    out_bad: *mut bool,
    out_wide: *mut *mut CSiftExtent,
    out_nwide: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_is_dir = false;
        *out_bad = false;
        *out_wide = ptr::null_mut();
        *out_nwide = 0;
        let mut buf = INVALID_BUFFER;
        let mut page = ptr::null_mut();
        let st = sift_f2_pg_blk_read_try(rel, l0_head, 1, &mut buf, &mut page, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut pg = [0u8; SIFT_RS_BLCKSZ];
        ptr::copy_nonoverlapping(page, pg.as_mut_ptr(), SIFT_RS_BLCKSZ);
        UnlockReleaseBuffer(buf);
        let pd_lower = u16::from_ne_bytes([pg[12], pg[13]]) as usize;
        let pd_upper = u16::from_ne_bytes([pg[14], pg[15]]) as usize;
        let pd_special = u16::from_ne_bytes([pg[16], pg[17]]) as usize;
        let ptype = u16::from_ne_bytes([
            pg[sift_f2_wire::page::SIFT_PAGE_SPECIAL_OFFSET],
            pg[sift_f2_wire::page::SIFT_PAGE_SPECIAL_OFFSET + 1],
        ]);
        let magic = u32::from_ne_bytes([pg[24], pg[25], pg[26], pg[27]]);
        if pd_upper == 0
            || pd_lower < 24
            || pd_lower > pd_upper
            || pd_upper > pd_special
            || pd_special != sift_f2_wire::page::SIFT_PAGE_SPECIAL_OFFSET
            || ptype != SIFT_PT_L0_SLAB
            || magic != SIFT_L0_SLAB_MAGIC
        {
            *out_bad = true;
            return SiftStatus::Ok;
        }
        let is_dir =
            crate::f2::storage::l0::ops::shard_dir::scan::sift_l0_page_is_dir(pg.as_ptr().cast());
        *out_is_dir = is_dir;
        let mut a = pg_leaf!(Cf2StoreExtents; p3: (on_slab_page as usize) as *mut c_void, p2: emit_ctx, p1: open_cx.cast(), p0: rel.cast(), u0: part_id, n0: l0_head, b0: is_dir);
        let st2 = a.call(err);
        if st2 == SiftStatus::Ok {
            *out_wide = a.p4.cast();
            *out_nwide = a.i0 as c_int;
        }
        st2
    }
}

pub(crate) unsafe fn sift_f2r_pg_walk_derived_try(
    rel: *mut HostRel,
    meta: *const SiftColMetaPageData,
    open_cx: *mut HostMemCtx,
    emit_ctx: *mut c_void,
    on_emit: unsafe extern "C" fn(*mut c_void, u32, u64, u32, u32),
    on_packed: unsafe extern "C" fn(*mut c_void, u32),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = pg_leaf!(Cf2Ledger; p1: meta.cast_mut().cast(), p0: rel.cast());
        let st = a.call(err);
        if st != SiftStatus::Ok {
            return st;
        }
        let blocks = a.p2.cast::<u32>();
        let nblocks = a.i0.max(0) as usize;
        let records = a.p3.cast::<SiftPartDesc>();
        let nrec = a.i1.max(0) as usize;
        let part_id = a.n0;
        let link_gen = (*meta).derived_link_gen;
        for i in 0..nblocks {
            on_emit(emit_ctx, SIFT_BLK_PROJ_DIR, link_gen, *blocks.add(i), 1);
        }
        let mut seen = HashSet::with_capacity(nrec.max(1));
        let mut res = SiftStatus::Ok;
        // Verified via GCC probe: sizeof(*ledger.records) == 384, offsetof(..., part) == 32.
        for i in 0..nrec {
            let part = &*records.byte_add(i * 384 + 32).cast::<SiftPartDesc>();
            if part.part_gen != 0 && seen.insert(part.part_gen) {
                let kind = if (u32::from(part.flags) & SIFT_PART_FLAG_SCOPE) != 0 {
                    SIFT_BLK_SCOPE
                } else {
                    SIFT_BLK_PROJ
                };
                let mut is_packed = false;
                let mut packed_blk = INVALID_BLOCK_NUMBER;
                let mut ext: *mut CSiftExtent = ptr::null_mut();
                let mut next = 0;
                res = sift_f2r_pg_walk_open_part_try(
                    rel,
                    open_cx,
                    kind,
                    ptr::null(),
                    part.header_blk,
                    part.part_gen,
                    part_id,
                    &mut is_packed,
                    &mut packed_blk,
                    &mut ext,
                    &mut next,
                    err,
                );
                if res != SiftStatus::Ok {
                    break;
                }
                if is_packed {
                    on_packed(emit_ctx, packed_blk);
                } else if !ext.is_null() {
                    for &e in sift_pg_base::guard::opt_slice(ext, next.max(0) as usize) {
                        on_emit(emit_ctx, kind, part.part_gen, e.start, e.nblocks);
                    }
                    pfree(ext.cast());
                }
            }
        }
        if !blocks.is_null() {
            pfree(blocks.cast());
        }
        if !records.is_null() {
            pfree(records.cast());
        }
        res
    }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_am_is_derived(am_kind: u16) -> bool {
    (5..=7).contains(&am_kind)
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_vacuum_delay_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2VacuumDelay::default();
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_extend_zeroed_release_try(
    rel: *mut HostRel,
    end: u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Extend; p0: rel.cast(), n0: end);
    unsafe { a.try_call() }?;

    unsafe { UnlockReleaseBuffer(a.i0 as i32) };

    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_limit() -> c_int {
    if crate::host::sift_maint_step_active()
        || crate::host::sift_f2_pace_active()
        || sift_mem_maint_kb() <= 8192
    {
        XLR_NORMAL_MAX_BLOCK_ID + 1
    } else {
        SIFT_BULK_PAGES
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_alloc_io_aligned_try(
    n: c_int,
    out_p: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2AlignedBlocks; i0: i64::from(n));
    let st = unsafe { a.try_call() };
    unsafe {
        *out_p = if st.is_ok() {
            a.p0.cast()
        } else {
            ptr::null_mut()
        }
    };
    st
}
pub(crate) unsafe fn sift_f2r_pg_log_pages_try(
    rel: *mut HostRel,
    bufs: *const i32,
    page_base: *mut u8,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    let nu = (n.max(0) as usize).min(SIFT_BULK_PAGES as usize);
    let mut pages = [ptr::null_mut::<u8>(); SIFT_BULK_PAGES as usize];
    for (i, slot) in pages.iter_mut().enumerate().take(nu) {
        *slot = unsafe { page_base.add(i * SIFT_RS_BLCKSZ) };
    }
    let mut a = Cf2LogPages {
        p2: pages.as_mut_ptr().cast(),
        p1: bufs.cast_mut().cast(),
        p0: rel.cast(),
        i0: i64::from(n),
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_note_written(n: c_int) {
    crate::host::sift_maint_written((n as u64) * (SIFT_RS_BLCKSZ as u64));
    crate::host::sift_f2_pace_pages(n.max(0) as u64);
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_abort_holdoff(rel: *mut HostRel, n: c_int, holdoff: u32) {
    unsafe {
        let local = (cf2_rel_flags(rel).n0 & 64) != 0;
        let want = holdoff + if local { 0 } else { n as u32 };
        if InterruptHoldoffCount < want {
            InterruptHoldoffCount = want;
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_rel_flags(
    rel: *mut HostRel,
    out_local: &mut bool,
    out_private: &mut bool,
    out_relid: &mut u32,
) {
    let rf = unsafe { cf2_rel_flags(rel) };
    *out_local = (rf.n0 & 64) != 0;
    *out_private = (rf.n0 & 128) != 0;
    *out_relid = rf.n1;
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_test_disk_full_try(end: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = Cf2DiskFull { n0: end };
    unsafe { a.call(err) }
}
pub(crate) unsafe fn sift_f2r_pg_smgr_extend_gap_and_run_try(
    rel: *mut HostRel,
    start: u32,
    end: u32,
    out_fresh_start: &mut u32,
    out_fresh_n: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_fresh_start = 0;
        *out_fresh_n = 0;
        let mut a = pg_leaf!(Cf2Smgr; p0: rel.cast());
        a.n3 = 0;
        let st = a.call(err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut eof = a.n2;
        let mut res = SiftStatus::Ok;
        if eof < start {
            let mut ea = pg_leaf!(Cf2Smgr; p0: rel.cast(), n1: start - eof, n0: eof);
            ea.n3 = 1;
            res = ea.call(err);
            eof = start;
        }
        if res == SiftStatus::Ok && eof < end {
            let mut ea = pg_leaf!(Cf2Smgr; p0: rel.cast(), n1: end - eof, n0: eof);
            ea.n3 = 1;
            res = ea.call(err);
            if res == SiftStatus::Ok {
                *out_fresh_start = eof;
                *out_fresh_n = end - eof;
            }
        }
        crate::host::sift_extension_release(rel);
        res
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_start_try(
    rel: *mut HostRel,
) -> Result<*mut c_void, sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2BulkStart; p0: rel.cast());
    unsafe { a.try_call() }?;
    Ok(a.p1)
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_get_buf_try(
    state: *mut c_void,
) -> Result<*mut u8, sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2BulkStart; p0: state, n0: 1);
    unsafe { a.try_call() }?;
    Ok(a.p1.cast())
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_write_try(
    state: *mut c_void,
    blk: u32,
    page: *mut u8,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2BulkWrite {
        p1: page.cast(),
        p0: state,
        n0: blk,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_finish_try(
    state: *mut c_void,
    quiet: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Cf2BulkFinish {
        p0: state,
        b0: quiet,
    };
    unsafe { a.call(err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ext_prepare_try(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2Prepare { p0: rel.cast() };
    unsafe { a.try_call() }
}
pub(crate) unsafe fn sift_f2r_pg_ext_lock_zero_try(
    rel: *mut HostRel,
    hw: u32,
    want: u32,
    out_eof: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_eof = 0;
        let mut a = pg_leaf!(Cf2Smgr; p0: rel.cast());
        a.n3 = 0;
        let st = a.call(err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut la = pg_leaf!(Cf2Smgr; p0: rel.cast(), n0: hw);
        la.n3 = 2;
        let st2 = la.call(err);
        if st2 != SiftStatus::Ok {
            return st2;
        }
        let eof = la.n2;
        let st3 = sift_f2r_pg_test_disk_full_try(eof + want, err);
        if st3 != SiftStatus::Ok {
            return st3;
        }
        let mut ea = pg_leaf!(Cf2Smgr; p0: rel.cast(), n1: want, n0: eof);
        ea.n3 = 1;
        let st4 = ea.call(err);
        if st4 == SiftStatus::Ok {
            *out_eof = eof;
        }
        st4
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ext_release(rel: *mut HostRel) {
    unsafe { crate::host::sift_extension_release(rel) };
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_test_bulk_extent_fail_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2TestPoint { n0: 2 };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_test_chain_write_fail_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2TestPoint { n0: 3 };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_pages_fill_cb_try(
    fill: SiftPagesFillFn,
    img: *mut u8,
    p: c_int,
    blks: *const u32,
    n: c_int,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2FillPages {
        p3: arg,
        p2: blks.cast_mut().cast(),
        p1: img.cast(),
        p0: (fill as usize) as *mut c_void,
        i1: i64::from(n),
        i0: i64::from(p),
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_alloc_cb_try(
    alloc: SiftBlkAllocFn,
    rel: *mut HostRel,
    arg: *mut c_void,
    out_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a =
        pg_leaf!(Cf2AllocateBlock; p2: arg, p1: rel.cast(), p0: (alloc as usize) as *mut c_void);
    let st = unsafe { a.try_call() };
    *out_blk = if st.is_ok() {
        a.n0
    } else {
        INVALID_BLOCK_NUMBER
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_chain_fill_cb_try(
    fill: SiftChainFillFn,
    img: *mut u8,
    from: c_int,
    cnt: c_int,
    next: u32,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2FillChain {
        p2: arg,
        p1: img.cast(),
        p0: (fill as usize) as *mut c_void,
        i1: i64::from(cnt),
        i0: i64::from(from),
        n0: next,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_chain_page_cb_try(
    on_page: SiftChainPageFn,
    rel: *mut HostRel,
    blk: u32,
    img: *mut u8,
    arg: *mut c_void,
    out_next: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2ChainPage; p3: arg, p2: img.cast(), p1: rel.cast(), p0: (on_page as usize) as *mut c_void, n0: blk);
    let st = unsafe { a.try_call() };
    *out_next = if st.is_ok() {
        a.n1
    } else {
        INVALID_BLOCK_NUMBER
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_nbuffers() -> i32 {
    unsafe { NBuffers }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_open_stream_try(
    rel: *mut HostRel,
    flag_kind: u8,
    strat_kind: u8,
    ios: *mut c_void,
    out_bas: *mut *mut c_void,
    out_stream: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2StreamBegin; p1: ios, p0: rel.cast(), n1: u32::from(strat_kind), n0: u32::from(flag_kind));
    unsafe {
        let status = a.try_call();
        *out_bas = if status.is_ok() {
            a.p2
        } else {
            ptr::null_mut()
        };
        *out_stream = if status.is_ok() {
            a.p3
        } else {
            ptr::null_mut()
        };
        status
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_next_buf_try(
    stream: *mut c_void,
    rel: *mut HostRel,
    bas: *mut c_void,
    blk: u32,
    out_buf: &mut i32,
    out_meta: *mut CSiftIoBufMeta,
) -> Result<(), sift_host::SiftError> {
    let mut a =
        pg_leaf!(Cf2StreamNext; p3: out_meta.cast(), p2: bas, p1: rel.cast(), p0: stream, n0: blk);
    let st = unsafe { a.try_call() };
    *out_buf = if st.is_ok() {
        a.i0 as i32
    } else {
        INVALID_BUFFER
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_close_stream(stream: *mut c_void, bas: *mut c_void) {
    unsafe {
        if !stream.is_null() {
            read_stream_end(stream);
        }
        if !bas.is_null() && bas != sift_r3_host_maint_ring() {
            FreeAccessStrategy(bas);
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_pace_and_progress(op: c_int, n: u32) {
    if op == 0 {
        sift_progress_requests(u64::from(n));
    } else if op == 1 {
        crate::host::sift_f2_pace_pages(u64::from(n));
    } else {
        sift_progress_page();
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_page_init(page: *mut u8, ptype: u16, generation: u64) {
    unsafe {
        crate::f2::manifest::page_init_part(
            &mut *page.cast::<[u8; SIFT_RS_BLCKSZ]>(),
            ptype,
            generation,
            0,
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_pin_try(
    rel: *mut HostRel,
    blk: u32,
    out_buf: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_progress_requests(1);
    let mut a = Cf2StreamNext::default();
    a.p1 = rel.cast();
    a.n0 = blk;
    a.b1 = true;
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        sift_progress_page();
        *out_buf = a.i0 as i32;
    } else {
        *out_buf = INVALID_BUFFER;
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_lock(buf: i32, mode: c_int) {
    unsafe { LockBuffer(buf, mode) };
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_new_raw_try(
    rel: *mut HostRel,
    blk: u32,
    out_buf: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = INVALID_BUFFER;
        let mut na = pg_leaf!(Cf2Blocks; p0: rel.cast(), b0: true);
        let st_n = na.call(err);
        if st_n != SiftStatus::Ok {
            return st_n;
        }
        if blk < na.n0 {
            let mut a = Cf2StreamNext::default();
            a.p1 = rel.cast();
            a.n0 = blk;
            a.b0 = true;
            a.b1 = true;
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out_buf = a.i0 as i32;
            }
            st
        } else {
            let mut a = pg_leaf!(Cf2Extend; p0: rel.cast(), n0: blk + 1);
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *out_buf = a.i0 as i32;
            }
            st
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_extend_logged_try(
    rel: *mut HostRel,
    nblocks: u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Extend; p0: rel.cast(), n0: nblocks);
    let st = unsafe { a.try_call() };
    if st.is_ok() {
        let last = a.i0 as i32;
        unsafe {
            if (cf2_rel_flags(rel).n0 & 2) != 0 {
                sift_cf2_rt_xlog_crit(0, rel, last, ptr::null(), 0, ptr::null(), 0, 0, 0, 8);
            }
            UnlockReleaseBuffer(last);
        }
    }
    st
}
pub(crate) unsafe fn sift_f2r_pg_meta_version_now_try(
    rel: *mut HostRel,
    held: i32,
    out_ver: &mut u64,
    out_got: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ver = 0;
        *out_got = false;
        if held != INVALID_BUFFER {
            let pg = sift_f2_pg_buf_page(held);
            *out_ver = (*pg
                .add(sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET)
                .cast::<SiftColMetaPageData>())
            .manifest_version;
            *out_got = true;
            return SiftStatus::Ok;
        }
        let mut a = Cf2StreamNext::default();
        a.p1 = rel.cast();
        a.n0 = 0;
        let st = a.call(err);
        if st != SiftStatus::Ok {
            return st;
        }
        let buf = a.i0 as i32;
        let got = sift_blk_share_now(buf);
        if got {
            let pg = sift_f2_pg_buf_page(buf);
            *out_ver = (*pg
                .add(sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET)
                .cast::<SiftColMetaPageData>())
            .manifest_version;
            LockBuffer(buf, 0);
        }
        ReleaseBuffer(buf);
        *out_got = got;
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_recycled_failed_before(
    rel: *mut HostRel,
    blk: u32,
    stamp: u64,
) -> bool {
    unsafe { core_f2_dsm_rt::recycled_failed_before(rel, blk, stamp) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_rel_meta_ident(
    rel: *mut HostRel,
    need_ident: bool,
    out_is_tbl: &mut bool,
    out_ident: *mut *const c_char,
) {
    unsafe {
        let is_tbl = (cf2_rel_flags(rel).n0 & 512) != 0;
        *out_is_tbl = is_tbl;
        *out_ident = if !is_tbl && need_ident {
            sift_index_ident(rel)
        } else {
            c"".as_ptr()
        };
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_xlog_finish_done(x: *mut CSiftXlog, tracked: bool) {
    unsafe {
        if tracked {
            crate::host::sift_maint_written(((*x).n as u64) * (SIFT_RS_BLCKSZ as u64));
        }
        sift_xlog_release(x);
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_xlog_catch_rel(x: *mut CSiftXlog, holdoff: u32, extra: i32) {
    unsafe {
        let mut held = 0u32;
        for i in 0..(*x).n.max(0) as usize {
            held += sift_cf2_rt_blk_holdoff((*x).buf[i]);
        }
        let want = holdoff + held + sift_cf2_rt_blk_holdoff(extra);
        if InterruptHoldoffCount < want {
            InterruptHoldoffCount = want;
        }
        sift_xlog_abort_release(x);
        if extra != INVALID_BUFFER {
            UnlockReleaseBuffer(extra);
        }
    }
}

unsafe fn write_extents(
    status: Result<(), sift_host::SiftError>,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    ext: *mut CSiftExtent,
    n: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        (*out_ext, *out_n) = if status.is_ok() {
            (ext, n)
        } else {
            (ptr::null_mut(), 0)
        };
    }
    status
}
