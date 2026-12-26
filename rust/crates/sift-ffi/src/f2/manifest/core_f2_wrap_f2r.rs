//! Unified `pub(crate)` PG leaf wrappers for `f2_rt_{walk,bulk,io_meta,inspect}`
//! and `r3_f2_fm_ffi`, backed by `sift_core_f2_pg_op` / `sift_core_f2_pg_query`.

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::format::SIFT_PART_FLAG_SCOPE;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartDesc};

use super::CSiftExtent;
use super::core_f2_dsm_rt;
use super::core_f2_leaf::*;
use super::core_f2_wrap_pg::*;
use super::pg_io::{CSiftXlog, SiftF2BlockEmitFn};
use super::rt_bulk::{SiftBlkAllocFn, SiftChainFillFn, SiftChainPageFn, SiftPagesFillFn};
use super::rt_io_meta::CSiftIoBufMeta;
use crate::r3_core_ffi::memtrack::sift_mem_maint_kb;
use crate::r3_core_ffi::progress_ops::{sift_progress_page, sift_progress_requests};

use crate::f2::manifest::common::SIFT_BLK_SCOPE;
const SIFT_BLK_PROJ_DIR: u32 = 12;
const SIFT_BLK_PROJ: u32 = 13;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_PT_L0_SLAB;
use crate::f2::manifest::common::SIFT_L0_SLAB_MAGIC;
const SIFT_BULK_PAGES: c_int = 32;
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (emit as usize) as *mut c_void;
    a.p[1] = ctx;
    a.n[0] = kind;
    a.n[1] = start;
    a.n[2] = nblocks;
    a.u[0] = generation;
    unsafe { cf2_op(57, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_open_part_try(
    rel: *mut c_void,
    open_cx: *mut HostMemCtx,
    kind: u32,
    d: *const SiftPartDesc,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
    out_is_packed: *mut bool,
    out_packed_blk: *mut u32,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = open_cx.cast();
    a.p[2] = d.cast_mut().cast();
    a.n[0] = kind;
    a.n[1] = header_blk;
    a.n[2] = part_id;
    a.u[0] = part_gen;
    unsafe {
        *out_is_packed = false;
        *out_packed_blk = INVALID_BLOCK_NUMBER;
        *out_ext = ptr::null_mut();
        *out_n = 0;
        let st = cf2_op(58, &mut a, err);
        if st == SiftStatus::Ok {
            *out_is_packed = a.b[0];
            *out_packed_blk = a.n[3];
            *out_ext = a.p[3].cast();
            *out_n = a.i[0] as c_int;
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_part_wide_try(
    rel: *mut c_void,
    open_cx: *mut HostMemCtx,
    d: *const SiftPartDesc,
    part_id: u32,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = open_cx.cast();
    a.p[2] = d.cast_mut().cast();
    a.n[0] = part_id;
    unsafe { cf2_op_ext_list(59, a, 3, out_ext, out_n, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_delta_try(
    rel: *mut c_void,
    a_ptr: *const SiftColDeltaAnchor,
    part_id: u32,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    out_bad: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = a_ptr.cast_mut().cast();
    a.n[0] = part_id;
    unsafe {
        *out_ext = ptr::null_mut();
        *out_n = 0;
        *out_bad = false;
        let st = cf2_op(60, &mut a, err);
        if st == SiftStatus::Ok {
            *out_bad = a.b[0];
            *out_ext = a.p[2].cast();
            *out_n = a.i[0] as c_int;
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_f2r_pg_walk_dv_try(
    rel: *mut c_void,
    d: *const SiftPartDesc,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = d.cast_mut().cast();
    unsafe { cf2_op_ext_list(61, a, 2, out_ext, out_n, err) }
}

pub(crate) unsafe fn sift_f2r_pg_walk_slab_try(
    rel: *mut c_void,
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
            crate::r3_f2_gp_ffi::l0_ffi::shard_dir::scan::sift_l0_page_is_dir(pg.as_ptr().cast());
        *out_is_dir = is_dir;
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = rel;
        a.p[1] = open_cx.cast();
        a.p[2] = emit_ctx;
        a.p[3] = (on_slab_page as usize) as *mut c_void;
        a.u[0] = part_id;
        a.n[0] = l0_head;
        a.b[0] = is_dir;
        let st2 = cf2_op(62, &mut a, err);
        if st2 == SiftStatus::Ok {
            *out_wide = a.p[4].cast();
            *out_nwide = a.i[0] as c_int;
        }
        st2
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct DerivedLedgerRec {
    part: SiftPartDesc,
    _rest: [u8; 32],
}

pub(crate) unsafe fn sift_f2r_pg_walk_derived_try(
    rel: *mut c_void,
    meta: *const SiftColMetaPageData,
    open_cx: *mut HostMemCtx,
    emit_ctx: *mut c_void,
    on_emit: unsafe extern "C" fn(*mut c_void, u32, u64, u32, u32),
    on_packed: unsafe extern "C" fn(*mut c_void, u32),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = rel;
        a.p[1] = meta.cast_mut().cast();
        let st = cf2_op(63, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let blocks = a.p[2].cast::<u32>();
        let nblocks = a.i[0].max(0) as usize;
        let records = a.p[3].cast::<SiftPartDesc>();
        let nrec = a.i[1].max(0) as usize;
        let part_id = a.n[0];
        let link_gen = (*meta).derived_link_gen;
        for i in 0..nblocks {
            on_emit(emit_ctx, SIFT_BLK_PROJ_DIR, link_gen, *blocks.add(i), 1);
        }
        let mut seen = HashSet::with_capacity(nrec.max(1));
        let mut res = SiftStatus::Ok;
        // Verified via GCC probe: sizeof(*ledger.records) == 384, offsetof(..., part) == 32.
        for i in 0..nrec {
            let part = &*records
                .cast::<u8>()
                .add(i * 384 + 32)
                .cast::<SiftPartDesc>();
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
                    for j in 0..next.max(0) as usize {
                        let e = *ext.add(j);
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
pub(crate) unsafe fn sift_f2r_pg_vacuum_delay_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    unsafe { cf2_op(64, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_extend_zeroed_release_try(
    rel: *mut c_void,
    end: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.n[0] = end;
    let st = unsafe { cf2_op(65, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { UnlockReleaseBuffer(a.i[0] as i32) };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_limit() -> c_int {
    if crate::maint_pg_ffi::runtime_loops::sift_maint_step_active()
        || crate::maint_pg_ffi::pace_crash::sift_f2_pace_active()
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.i[0] = i64::from(n);
    let st = unsafe { cf2_op(66, &mut a, err) };
    unsafe {
        *out_p = if st == SiftStatus::Ok {
            a.p[0].cast()
        } else {
            ptr::null_mut()
        }
    };
    st
}
pub(crate) unsafe fn sift_f2r_pg_log_pages_try(
    rel: *mut c_void,
    bufs: *const i32,
    page_base: *mut u8,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nu = (n.max(0) as usize).min(SIFT_BULK_PAGES as usize);
    let mut pages = [ptr::null_mut::<u8>(); SIFT_BULK_PAGES as usize];
    for (i, slot) in pages.iter_mut().enumerate().take(nu) {
        *slot = unsafe { page_base.add(i * SIFT_RS_BLCKSZ) };
    }
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = bufs.cast_mut().cast();
    a.p[2] = pages.as_mut_ptr().cast();
    a.i[0] = i64::from(n);
    unsafe { cf2_op(67, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_note_written(n: c_int) {
    crate::maint_pg_ffi::runtime_loops::sift_maint_written((n as u64) * (SIFT_RS_BLCKSZ as u64));
    crate::maint_pg_ffi::pace_crash::sift_f2_pace_pages(n.max(0) as u64);
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_abort_holdoff(rel: *mut c_void, n: c_int, holdoff: u32) {
    unsafe {
        let local = (cf2_rel_flags(rel).n[0] & 64) != 0;
        let want = holdoff + if local { 0 } else { n as u32 };
        if InterruptHoldoffCount < want {
            InterruptHoldoffCount = want;
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_bulk_rel_flags(
    rel: *mut c_void,
    out_local: *mut bool,
    out_private: *mut bool,
    out_relid: *mut u32,
) {
    let rf = unsafe { cf2_rel_flags(rel) };
    unsafe {
        *out_local = (rf.n[0] & 64) != 0;
        *out_private = (rf.n[0] & 128) != 0;
        *out_relid = rf.n[1];
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_test_disk_full_try(end: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = end;
    unsafe { cf2_op(68, &mut a, err) }
}
pub(crate) unsafe fn sift_f2r_pg_smgr_extend_gap_and_run_try(
    rel: *mut c_void,
    start: u32,
    end: u32,
    out_fresh_start: *mut u32,
    out_fresh_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_fresh_start = 0;
        *out_fresh_n = 0;
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = rel;
        a.n[3] = 0;
        let st = cf2_op(69, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut eof = a.n[2];
        let mut res = SiftStatus::Ok;
        if eof < start {
            let mut ea = SiftCoreF2PgArgs::default();
            ea.p[0] = rel;
            ea.n[0] = eof;
            ea.n[1] = start - eof;
            ea.n[3] = 1;
            res = cf2_op(69, &mut ea, err);
            eof = start;
        }
        if res == SiftStatus::Ok && eof < end {
            let mut ea = SiftCoreF2PgArgs::default();
            ea.p[0] = rel;
            ea.n[0] = eof;
            ea.n[1] = end - eof;
            ea.n[3] = 1;
            res = cf2_op(69, &mut ea, err);
            if res == SiftStatus::Ok {
                *out_fresh_start = eof;
                *out_fresh_n = end - eof;
            }
        }
        crate::r3_core_ffi::errctx_extlock::sift_extension_release(rel);
        res
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_start_try(
    rel: *mut c_void,
    out_state: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.n[0] = 0;
    let st = unsafe { cf2_op(70, &mut a, err) };
    unsafe {
        *out_state = if st == SiftStatus::Ok {
            a.p[1]
        } else {
            ptr::null_mut()
        }
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_get_buf_try(
    state: *mut c_void,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = state;
    a.n[0] = 1;
    let st = unsafe { cf2_op(70, &mut a, err) };
    unsafe {
        *out_page = if st == SiftStatus::Ok {
            a.p[1].cast()
        } else {
            ptr::null_mut()
        }
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_write_try(
    state: *mut c_void,
    blk: u32,
    page: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = state;
    a.p[1] = page.cast();
    a.n[0] = blk;
    unsafe { cf2_op(71, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_smgr_bulk_finish_try(
    state: *mut c_void,
    quiet: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = state;
    a.b[0] = quiet;
    unsafe { cf2_op(72, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ext_prepare_try(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    unsafe { cf2_op(73, &mut a, err) }
}
pub(crate) unsafe fn sift_f2r_pg_ext_lock_zero_try(
    rel: *mut c_void,
    hw: u32,
    want: u32,
    out_eof: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_eof = 0;
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = rel;
        a.n[3] = 0;
        let st = cf2_op(69, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut la = SiftCoreF2PgArgs::default();
        la.p[0] = rel;
        la.n[0] = hw;
        la.n[3] = 2;
        let st2 = cf2_op(69, &mut la, err);
        if st2 != SiftStatus::Ok {
            return st2;
        }
        let eof = la.n[2];
        let st3 = sift_f2r_pg_test_disk_full_try(eof + want, err);
        if st3 != SiftStatus::Ok {
            return st3;
        }
        let mut ea = SiftCoreF2PgArgs::default();
        ea.p[0] = rel;
        ea.n[0] = eof;
        ea.n[1] = want;
        ea.n[3] = 1;
        let st4 = cf2_op(69, &mut ea, err);
        if st4 == SiftStatus::Ok {
            *out_eof = eof;
        }
        st4
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ext_release(rel: *mut c_void) {
    unsafe { crate::r3_core_ffi::errctx_extlock::sift_extension_release(rel) };
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_test_bulk_extent_fail_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 2;
    unsafe { cf2_op(56, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_test_chain_write_fail_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 3;
    unsafe { cf2_op(56, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_pages_fill_cb_try(
    fill: SiftPagesFillFn,
    img: *mut u8,
    p: c_int,
    blks: *const u32,
    n: c_int,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (fill as usize) as *mut c_void;
    a.p[1] = img.cast();
    a.p[2] = blks.cast_mut().cast();
    a.p[3] = arg;
    a.i[0] = i64::from(p);
    a.i[1] = i64::from(n);
    unsafe { cf2_op(75, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_alloc_cb_try(
    alloc: SiftBlkAllocFn,
    rel: *mut c_void,
    arg: *mut c_void,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (alloc as usize) as *mut c_void;
    a.p[1] = rel;
    a.p[2] = arg;
    let st = unsafe { cf2_op(76, &mut a, err) };
    unsafe {
        *out_blk = if st == SiftStatus::Ok {
            a.n[0]
        } else {
            INVALID_BLOCK_NUMBER
        }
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (fill as usize) as *mut c_void;
    a.p[1] = img.cast();
    a.p[2] = arg;
    a.i[0] = i64::from(from);
    a.i[1] = i64::from(cnt);
    a.n[0] = next;
    unsafe { cf2_op(77, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_chain_page_cb_try(
    on_page: SiftChainPageFn,
    rel: *mut c_void,
    blk: u32,
    img: *mut u8,
    arg: *mut c_void,
    out_next: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (on_page as usize) as *mut c_void;
    a.p[1] = rel;
    a.p[2] = img.cast();
    a.p[3] = arg;
    a.n[0] = blk;
    let st = unsafe { cf2_op(78, &mut a, err) };
    unsafe {
        *out_next = if st == SiftStatus::Ok {
            a.n[1]
        } else {
            INVALID_BLOCK_NUMBER
        }
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_nbuffers() -> i32 {
    unsafe { NBuffers }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_open_stream_try(
    rel: *mut c_void,
    flag_kind: u8,
    strat_kind: u8,
    ios: *mut c_void,
    out_bas: *mut *mut c_void,
    out_stream: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = ios;
    a.n[0] = u32::from(flag_kind);
    a.n[1] = u32::from(strat_kind);
    unsafe { cf2_op_two_ptrs(79, a, out_bas, out_stream, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_ios_next_buf_try(
    stream: *mut c_void,
    rel: *mut c_void,
    bas: *mut c_void,
    blk: u32,
    out_buf: *mut i32,
    out_meta: *mut CSiftIoBufMeta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = stream;
    a.p[1] = rel;
    a.p[2] = bas;
    a.p[3] = out_meta.cast();
    a.n[0] = blk;
    let st = unsafe { cf2_op(80, &mut a, err) };
    unsafe {
        *out_buf = if st == SiftStatus::Ok {
            a.i[0] as i32
        } else {
            INVALID_BUFFER
        }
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
        crate::maint_pg_ffi::pace_crash::sift_f2_pace_pages(u64::from(n));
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
    rel: *mut c_void,
    blk: u32,
    out_buf: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_progress_requests(1);
    let mut a = SiftCoreF2PgArgs::default();
    a.p[1] = rel;
    a.n[0] = blk;
    a.b[1] = true;
    let st = unsafe { cf2_op(80, &mut a, err) };
    if st == SiftStatus::Ok {
        sift_progress_page();
        unsafe { *out_buf = a.i[0] as i32 };
    } else {
        unsafe { *out_buf = INVALID_BUFFER };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_lock(buf: i32, mode: c_int) {
    unsafe { LockBuffer(buf, mode) };
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_new_raw_try(
    rel: *mut c_void,
    blk: u32,
    out_buf: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = INVALID_BUFFER;
        let mut na = SiftCoreF2PgArgs::default();
        na.p[0] = rel;
        na.b[0] = true;
        let st_n = cf2_op(24, &mut na, err);
        if st_n != SiftStatus::Ok {
            return st_n;
        }
        if blk < na.n[0] {
            let mut a = SiftCoreF2PgArgs::default();
            a.p[1] = rel;
            a.n[0] = blk;
            a.b[0] = true;
            a.b[1] = true;
            let st = cf2_op(80, &mut a, err);
            if st == SiftStatus::Ok {
                *out_buf = a.i[0] as i32;
            }
            st
        } else {
            let mut a = SiftCoreF2PgArgs::default();
            a.p[0] = rel;
            a.n[0] = blk + 1;
            let st = cf2_op(65, &mut a, err);
            if st == SiftStatus::Ok {
                *out_buf = a.i[0] as i32;
            }
            st
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_blk_extend_logged_try(
    rel: *mut c_void,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.n[0] = nblocks;
    let st = unsafe { cf2_op(65, &mut a, err) };
    if st == SiftStatus::Ok {
        let last = a.i[0] as i32;
        unsafe {
            if (cf2_rel_flags(rel).n[0] & 2) != 0 {
                sift_cf2_rt_xlog_crit(0, rel, last, ptr::null(), 0, ptr::null(), 0, 0, 0, 8);
            }
            UnlockReleaseBuffer(last);
        }
    }
    st
}
pub(crate) unsafe fn sift_f2r_pg_meta_version_now_try(
    rel: *mut c_void,
    held: i32,
    out_ver: *mut u64,
    out_got: *mut bool,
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
        let mut a = SiftCoreF2PgArgs::default();
        a.p[1] = rel;
        a.n[0] = 0;
        let st = cf2_op(80, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let buf = a.i[0] as i32;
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
    rel: *mut c_void,
    blk: u32,
    stamp: u64,
) -> bool {
    unsafe { core_f2_dsm_rt::recycled_failed_before(rel, blk, stamp) }
}
#[inline]
pub(crate) unsafe fn sift_f2r_pg_rel_meta_ident(
    rel: *mut c_void,
    need_ident: bool,
    out_is_tbl: *mut bool,
    out_ident: *mut *const c_char,
) {
    unsafe {
        let is_tbl = (cf2_rel_flags(rel).n[0] & 512) != 0;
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
            crate::maint_pg_ffi::runtime_loops::sift_maint_written(
                ((*x).n as u64) * (SIFT_RS_BLCKSZ as u64),
            );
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
