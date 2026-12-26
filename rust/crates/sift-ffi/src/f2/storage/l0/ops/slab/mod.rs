//! Live C-ABI cutover replacing `src/col/f2/l0/slab.c` backed by safe
//! `#![forbid(unsafe_code)]` `sift_f2_l0::l0_wire`.

pub(crate) mod append;
pub use self::append::*;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::{HostBuf, HostRel, SIFT_BUF_LOCK_SHARE, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::{
    SIFT_L0_SLAB_FLUSH_ROWS as WIRE_FLUSH_ROWS, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF,
    SIFT_L0_SLAB_REV, SIFT_L0_SLAB_ROOM, SIFT_L0_SLAB_SEALED, inspect_href_page_tids,
    inspect_slab_page, slab_chain_has_room, slab_page_lsn, slab_stamp_accumulate,
    slab_watchdog_due,
};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_buf_read, sift_host_buf_release, sift_host_check_interrupts, sift_host_limit_get,
};
use crate::f2_part_l0_ffi::rowbuf_sort::sift_rowbuf_sort;
use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::f2d_storage_ffi::l0_batch_codec_ffi::{
    sift_rs_l0_batch_tid_bounds, sift_rs_l0_decode_batch_cols,
};
use crate::guard::opt_slice_mut;
use crate::r3_f2_gp_ffi::delvec_ffi::CChainStamp;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_manifest_new_gen_try;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_admission_accept;
use crate::r3_f2_gp_ffi::granule_part_ffi::write::sift_r3_part_write_rows;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CPartAdmission;
use crate::r3_f2_gp_ffi::l0_ffi::hot::{
    sift_r3_l0_dir_rows, sift_r3_l0_dir_stamp, sift_r3_l0_hot_batches, sift_r3_l0_lock_busy,
    sift_r3_l0_lock_range, sift_r3_l0_settle, sift_r3_l0_slab_is_dir,
};
use crate::r3_f2_gp_ffi::l0_ffi::href::{
    SIFT_L0_APPENDED, SIFT_L0_GC_MAX_BYTES, SIFT_L0_MOVED, SIFT_L0_NO_ROOM, SIFT_L0_SLAB_FLUSH_ROWS,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::{
    sift_r3_l0_href_chain_rows, sift_r3_l0_href_read, sift_r3_l0_slab_is_href,
    sift_r3_l0_slab_request_flush_ex, sift_r3_l0h_href_io_init,
};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    CL0PageIO, CL0ScanVisitor, l0_scan_impl, sift_l0_page_is_dir,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_r3_l0_slab_flush_at;
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, INVALID_BLOCK_NUMBER, SIFT_L0_COMPACT_HDR, SIFT_L0_GC_APPLIED, SIFT_L0_HOT,
    SIFT_L0_HOT_MOVED, SIFT_L0_NOT_HOT, SIFT_L0_OTHER_KIND, SIFT_L0_REFUSED,
    SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_WATCHDOG_PAGES, SIFT_PT_L0_SLAB,
    sift_r3_l0_part_lock_release, sift_r3_l0_part_tail_read_try,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_rows;
use crate::r3_f2_gp_ffi::rowbuf_ffi::cluster_run::sift_r3_rowbuf_cluster_ex;
use crate::r3_f2_gp_ffi::uniq_ffi::CL0HeapRef;
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_alloc, scope_free, write_opt};

const SIFT_L0_SLAB_MAX_PAGES: u32 = 512;
use crate::f2::storage::abi::consts::PART_LOCK_CHANGE;
use crate::f2::storage::abi::consts::SIFT_L0_BATCH_ROW_COMPACT;
use crate::f2::storage::abi::consts::SIFT_L0_TO_L1_DIRECT_ROWS;
use crate::f2::storage::abi::consts::SIFT_TIER_HOT_L0;
use crate::f2::storage::abi::consts::SIFT_TIER_WARM_L1;

#[inline]
fn page_is_href(page: &[u8; SIFT_RS_BLCKSZ]) -> bool {
    let flags = u16::from_le_bytes([page[28], page[29]]);
    (flags & SIFT_L0_SLAB_HEAPREF) != 0
}

mod hooks;
pub use hooks::{
    sift_r3_l0c_encode_batches_try, sift_r3_l0c_free_batches, sift_r3_l0c_maint_active_workers,
    sift_r3_l0c_maint_available, sift_r3_l0c_note_direct_l1, sift_r3_l0c_slab_publish_try,
};

pub use crate::r3_f2_gp_ffi::l0_ffi::pg_slab::{
    sift_r3_l0c_slab_append_del_try, sift_r3_l0c_slab_commit_batches_try,
    sift_r3_l0c_slab_dropped_refs_conflict_try,
};

pub(crate) struct BufGuard(pub(crate) HostBuf);

impl BufGuard {
    pub(crate) fn read_share(rel: *mut c_void, blk: u32) -> Result<Self, SiftError> {
        let mut buf = HostBuf::INVALID;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_host_buf_read` pins and share-locks `blk` under `SIFT_HOST_TRY`.
            unsafe {
                sift_host_buf_read(
                    rel.cast::<HostRel>(),
                    blk,
                    SIFT_BUF_LOCK_SHARE,
                    &mut buf,
                    eb,
                )
            }
        })?;
        Ok(Self(buf))
    }

    pub(crate) fn page(&self) -> &[u8; SIFT_RS_BLCKSZ] {
        // SAFETY: `self.0.page` is a valid pinned 8 KiB PostgreSQL buffer page.
        unsafe { &*self.0.page.cast::<[u8; SIFT_RS_BLCKSZ]>() }
    }

    pub(crate) fn page_ptr(&self) -> *const c_char {
        self.0.page.cast::<c_char>()
    }
}

pub(crate) fn check_slab_dir_href(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
) -> Result<(bool, bool), SiftError> {
    let mut is_dir = false;
    let mut is_href = false;
    crate::guard::host_try(|eb| {
        // SAFETY: queries directory flag via Rust `sift_r3_l0_slab_is_dir`.
        unsafe { sift_r3_l0_slab_is_dir(rel, part_id, head, &mut is_dir, eb) }
    })?;
    if !is_dir {
        crate::guard::host_try(|eb| {
            // SAFETY: queries heapref flag via Rust `sift_r3_l0_slab_is_href`.
            unsafe { sift_r3_l0_slab_is_href(rel, part_id, head, &mut is_href, eb) }
        })?;
    }
    Ok((is_dir, is_href))
}

pub(crate) fn read_slab_rows_into(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    rb: *mut c_void,
    spec: *const c_void,
    snap: *mut c_void,
) -> Result<bool, SiftError> {
    let mut is_href = false;
    crate::guard::host_try(|eb| {
        // SAFETY: reads slab chain into `rb` via Rust `sift_r3_l0_slab_read_full`.
        unsafe {
            sift_r3_l0_slab_read_full(
                rel,
                part_id,
                head,
                rb,
                spec,
                snap,
                0,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut is_href,
                eb,
            )
        }
    })?;
    Ok(is_href)
}

pub(crate) fn walk_slab_chain_checked(
    rel: *mut c_void,
    part_id: u32,
    head: u32,
    first: BufGuard,
    mut on_page: impl FnMut(u32, &BufGuard) -> Result<u32, SiftError>,
) -> Result<(), SiftError> {
    let mut seen = HashSet::new();
    let mut blk = head;
    let mut first_opt = Some(first);
    while blk != INVALID_BLOCK_NUMBER {
        if !seen.insert(blk) {
            return Err(corrupt_err(format!(
                "Block {blk}: cycle in the L0 slab chain of partition {part_id}."
            )));
        }
        let bg = match first_opt.take() {
            Some(b) => b,
            None => BufGuard::read_share(rel, blk)?,
        };
        blk = on_page(blk, &bg)?;
    }
    Ok(())
}

pub(crate) fn visit_page_batches(
    rel: *mut c_void,
    blk: u32,
    bg: &BufGuard,
    used: u32,
    nbatches: u16,
    mut on_batch: impl FnMut(*const u8) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    // SAFETY: payload begins at byte offset 24 of `bg.page()`.
    let pay_ptr = unsafe { bg.page_ptr().add(24) };
    let mut off = SIFT_L0_SLAB_HDR_SIZE as u32;
    for i in 0..c_int::from(nbatches) {
        let mut bptr: *const c_void = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: validates batch offset/size via Rust `sift_r3_l0_page_batch_at`.
            unsafe { sift_r3_l0_page_batch_at(rel, blk, i, pay_ptr, used, off, &mut bptr, eb) }
        })?;
        if on_batch(bptr.cast::<u8>())? {
            return Ok(true);
        }
        // SAFETY: `bptr` is validated; `bytes` field is at offset 4.
        let bbytes = unsafe { *bptr.cast::<u8>().add(4).cast::<u32>() };
        off = off.saturating_add(bbytes);
    }
    Ok(false)
}

impl Drop for BufGuard {
    fn drop(&mut self) {
        if !self.0.page.is_null() {
            // SAFETY: releases share-locked pinned buffer acquired by `sift_host_buf_read`.
            unsafe { sift_host_buf_release(&mut self.0) };
        }
    }
}

#[derive(Copy, Clone, Debug)]
struct SlabChainInfo {
    tail: u32,
    pages: c_int,
    rows: u32,
    sealed: bool,
    reverse: bool,
    live: bool,
}

fn chain_totals_impl(
    rel: *mut c_void,
    part_id: u32,
    head: u32,
) -> Result<(u32, c_int, u32, bool, bool), SiftError> {
    let mut seen = HashSet::new();
    let mut blk = head;
    let mut tail = INVALID_BLOCK_NUMBER;
    let mut pages: c_int = 0;
    let mut rows = 0u32;
    let mut rev = true;
    let mut sealed = false;
    while blk != INVALID_BLOCK_NUMBER {
        if !seen.insert(blk) {
            return Err(corrupt_err(format!(
                "Block {blk}: cycle in the L0 slab chain of partition {part_id}."
            )));
        }
        let bg = BufGuard::read_share(rel, blk)?;
        let info = inspect_slab_page(bg.page(), blk, part_id, true)?;
        tail = blk;
        rev = (info.hdr.flags & SIFT_L0_SLAB_REV) != 0;
        sealed = (info.hdr.flags & SIFT_L0_SLAB_SEALED) != 0;
        if rev {
            pages = c_int::from(info.hdr.chain_pages);
            rows = info.hdr.chain_rows;
            break;
        }
        pages += 1;
        rows = rows.saturating_add(u32::from(info.hdr.page_rows));
        blk = info.hdr.link_blk;
    }
    Ok((tail, pages, rows, rev, sealed))
}

fn chain_to_append_impl(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
) -> Result<SlabChainInfo, SiftError> {
    if head == INVALID_BLOCK_NUMBER {
        return Ok(SlabChainInfo {
            tail: INVALID_BLOCK_NUMBER,
            pages: 0,
            rows: 0,
            sealed: false,
            reverse: true,
            live: false,
        });
    }
    let (is_dir, is_href) = check_slab_dir_href(rel, part_id, head)?;
    if is_dir || is_href {
        return Ok(SlabChainInfo {
            tail: INVALID_BLOCK_NUMBER,
            pages: 0,
            rows: 0,
            sealed: false,
            reverse: false,
            live: true,
        });
    }
    let (tail, pages, rows, reverse, sealed) = chain_totals_impl(rel, part_id as u32, head)?;
    Ok(SlabChainInfo {
        tail,
        pages,
        rows,
        sealed,
        reverse,
        live: false,
    })
}

fn hot_result_to_append(hot: u32) -> Option<c_int> {
    match hot {
        SIFT_L0_GC_APPLIED => Some(SIFT_L0_APPENDED),
        SIFT_L0_HOT_MOVED => Some(SIFT_L0_MOVED),
        SIFT_L0_OTHER_KIND => Some(SIFT_L0_NO_ROOM),
        _ => None,
    }
}

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_eff_limits(max_pages: *mut u32, flush_rows: *mut u32) {
    // SAFETY: reads `l0_slab_flush_rows` limit via `sift_host_limit_get`.
    let lim = unsafe {
        sift_host_limit_get(
            c"l0_slab_flush_rows".as_ptr(),
            i64::from(SIFT_L0_SLAB_FLUSH_ROWS),
        )
    } as u32;
    if lim < SIFT_L0_SLAB_FLUSH_ROWS {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *max_pages = SIFT_L0_SLAB_MAX_PAGES;
            *flush_rows = lim;
        }
        return;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_r3_l0c_maint_available() } {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let active = unsafe { sift_r3_l0c_maint_active_workers() };
        let scale: u32 = if active >= 2 {
            8
        } else if active >= 1 {
            4
        } else {
            2
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *max_pages = (SIFT_L0_SLAB_MAX_PAGES * scale).min(SIFT_L0_SLAB_ADAPT_MAX_PAGES);
            *flush_rows = SIFT_L0_SLAB_FLUSH_ROWS * scale * 2;
        }
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *max_pages = SIFT_L0_SLAB_WATCHDOG_PAGES;
            *flush_rows = SIFT_L0_SLAB_FLUSH_ROWS * 4;
        }
    }
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_page_batch_at`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_page_batch_at(
    p_0: *mut c_void,
    p_1: u32,
    p_2: c_int,
    p_3: *const c_char,
    p_4: u32,
    p_5: u32,
) -> *const c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            sift_r3_l0_page_batch_at(p_0, p_1, p_2, p_3, p_4, p_5, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_l0_page_batch_at(
    _rel: *mut c_void,
    blk: u32,
    i: c_int,
    data: *const c_char,
    used: u32,
    off: u32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if off.saturating_add(SIFT_L0_COMPACT_HDR as u32) > used {
            return Err(corrupt_err(format!(
                "Block {blk}: batch {i} of the slab is outside the page."
            )));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let b = unsafe { data.cast::<u8>().add(off as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let bytes = unsafe { *b.add(4).cast::<u32>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let flags = unsafe { *b.add(2).cast::<u16>() };
        let hdr = if (flags & SIFT_L0_BATCH_ROW_COMPACT) != 0 {
            SIFT_L0_COMPACT_HDR as u32
        } else {
            96
        };
        if (bytes % 8) != 0 || bytes > used - off || bytes <= hdr {
            return Err(corrupt_err(format!(
                "Block {blk}: batch {i} of the slab is outside the page."
            )));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = b.cast() };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_slab_rows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_rows(p_0: *mut c_void, p_1: u64, p_2: u32) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_l0_slab_rows(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_l0_slab_rows(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let (is_dir, is_href) = check_slab_dir_href(rel, part_id, head)?;
        if is_dir {
            crate::guard::host_try(|eb| {
                // SAFETY: calls Rust `sift_r3_l0_dir_rows`.
                unsafe { sift_r3_l0_dir_rows(rel, part_id, head, out, eb) }
            })?;
            return Ok(());
        }
        if is_href {
            let mut r32 = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: calls Rust `sift_r3_l0_href_chain_rows`.
                unsafe { sift_r3_l0_href_chain_rows(rel, part_id, head, &mut r32, eb) }
            })?;
            // SAFETY: `out` is null-checked before writing.
            unsafe { write_opt(out, u64::from(r32)) };
            return Ok(());
        }
        let (_, _, rows, _, _) = chain_totals_impl(rel, part_id as u32, head)?;
        // SAFETY: `out` is null-checked before writing.
        unsafe { write_opt(out, u64::from(rows)) };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_stamp(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
) -> CChainStamp {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, CChainStamp::default(), |out, eb| {
            sift_r3_l0_slab_stamp(rel, part_id, head, out, eb)
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_stamp(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let first = BufGuard::read_share(rel, head)?;
        // SAFETY: `first.page_ptr()` is a valid pinned 8 KiB page.
        if unsafe { sift_l0_page_is_dir(first.page_ptr()) } {
            drop(first);
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: delegates directory stamp to Rust `sift_r3_l0_dir_stamp`.
            let st = unsafe { sift_r3_l0_dir_stamp(rel, part_id, head, out.cast(), &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            return Ok(());
        }
        let mut cs = CChainStamp::default();
        walk_slab_chain_checked(rel, part_id as u32, head, first, |blk, bg| {
            let info = inspect_slab_page(bg.page(), blk, part_id as u32, false)?;
            slab_stamp_accumulate(
                &mut cs.lsn,
                &mut cs.pages,
                &mut cs.count,
                &mut cs.max_xid,
                info.lsn,
                true,
                info.hdr.page_rows,
                info.hdr.max_xid,
            );
            Ok(info.hdr.link_blk)
        })?;
        // SAFETY: `out` is null-checked before writing.
        unsafe { write_opt(out, cs) };
        Ok(())
    })
}

struct TidBoundsCtx {
    rel: *mut c_void,
    spec: *const c_void,
    stamp: CChainStamp,
    tmin: u64,
    tmax: u64,
    err: Option<SiftError>,
}

unsafe extern "C" fn tb_page_cb(ctx: *mut c_void, _blk: u32, pg: *const c_char) {
    // SAFETY: `ctx` is `&mut TidBoundsCtx` and `pg` is a valid 8 KiB page.
    unsafe {
        let st = &mut *ctx.cast::<TidBoundsCtx>();
        let page = &*pg.cast::<[u8; SIFT_RS_BLCKSZ]>();
        let page_lsn = slab_page_lsn(page);
        let ptype = sift_f2_wire::page::SiftPageOpaque::decode(page).page_type;
        let is_non_dir = ptype == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg);
        let (prows, mxid) = if is_non_dir {
            let pay = &page[24..];
            (
                u16::from_le_bytes([pay[16], pay[17]]),
                u64::from_le_bytes([
                    pay[32], pay[33], pay[34], pay[35], pay[36], pay[37], pay[38], pay[39],
                ]),
            )
        } else {
            (0, 0)
        };
        slab_stamp_accumulate(
            &mut st.stamp.lsn,
            &mut st.stamp.pages,
            &mut st.stamp.count,
            &mut st.stamp.max_xid,
            page_lsn,
            is_non_dir,
            prows,
            mxid,
        );
    }
}

unsafe extern "C" fn tb_batch_cb(ctx: *mut c_void, b: *const c_void) {
    // SAFETY: `ctx` is `&mut TidBoundsCtx` and `b` is a valid `SiftL0BatchHeader`.
    unsafe {
        let st = &mut *ctx.cast::<TidBoundsCtx>();
        if st.err.is_some() {
            return;
        }
        let mut eb = SiftErrBuf::zeroed();
        let rc = sift_rs_l0_batch_tid_bounds(
            st.rel,
            b.cast::<u8>(),
            st.spec,
            &mut st.tmin,
            &mut st.tmax,
            &mut eb,
        );
        if rc != SiftStatus::Ok {
            st.err = Some(err_from_buf(rc, &eb));
        }
    }
}

unsafe extern "C" fn tb_refs_cb(ctx: *mut c_void, refs: *const CL0HeapRef, n: u32) {
    // SAFETY: `ctx` is `&mut TidBoundsCtx` and `refs` holds `n` `CL0HeapRef` items.
    unsafe {
        let st = &mut *ctx.cast::<TidBoundsCtx>();
        let slice = crate::guard::opt_slice(refs, n as usize);
        for hr in slice {
            let t = hr.ctid.to_u64();
            if t < st.tmin {
                st.tmin = t;
            }
            if t > st.tmax {
                st.tmax = t;
            }
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_slab_tid_bounds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_tid_bounds(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *const c_void,
    p_4: *mut CChainStamp,
    p_5: *mut u64,
    p_6: *mut u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_r3_l0_slab_tid_bounds(p_0, p_1, p_2, p_3, p_4, p_5, p_6, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_l0_slab_tid_bounds(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    spec: *const c_void,
    stamp: *mut CChainStamp,
    tid_min: *mut u64,
    tid_max: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let first = BufGuard::read_share(rel, head)?;
        let mut tb = TidBoundsCtx {
            rel,
            spec,
            stamp: CChainStamp::default(),
            tmin: u64::MAX,
            tmax: 0,
            err: None,
        };
        // SAFETY: `first.page_ptr()` is a valid pinned 8 KiB page.
        let is_dir = unsafe { sift_l0_page_is_dir(first.page_ptr()) };
        let is_href = !is_dir && page_is_href(first.page());
        if is_dir {
            drop(first);
            let mut hbuf = [0u64; 80];
            // SAFETY: initializes `SiftHrefIo` buffer via Rust `l0_ffi` helper.
            unsafe { sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32) };
            // SAFETY: `SiftHrefIo.io` sits at offset 552.
            let io_ptr = unsafe { hbuf.as_ptr().cast::<u8>().add(552).cast::<CL0PageIO>() };
            let v = CL0ScanVisitor {
                batch: Some(tb_batch_cb),
                refs: Some(tb_refs_cb),
                dels: None,
                page: Some(tb_page_cb),
                after_page: None,
                slab: None,
                stop: None,
                ctx: (&raw mut tb).cast(),
            };
            l0_scan_impl(io_ptr, head, &v, true)?;
            if let Some(e) = tb.err {
                return Err(e);
            }
        } else if is_href {
            walk_slab_chain_checked(rel, part_id as u32, head, first, |blk, bg| {
                let (lsn, prows, mxid, next_blk, tmin, tmax) =
                    inspect_href_page_tids(bg.page(), blk, part_id as u32)?;
                slab_stamp_accumulate(
                    &mut tb.stamp.lsn,
                    &mut tb.stamp.pages,
                    &mut tb.stamp.count,
                    &mut tb.stamp.max_xid,
                    lsn,
                    true,
                    prows,
                    mxid,
                );
                tb.tmin = tb.tmin.min(tmin);
                tb.tmax = tb.tmax.max(tmax);
                Ok(next_blk)
            })?;
        } else {
            walk_slab_chain_checked(rel, part_id as u32, head, first, |blk, bg| {
                let info = inspect_slab_page(bg.page(), blk, part_id as u32, true)?;
                slab_stamp_accumulate(
                    &mut tb.stamp.lsn,
                    &mut tb.stamp.pages,
                    &mut tb.stamp.count,
                    &mut tb.stamp.max_xid,
                    info.lsn,
                    true,
                    info.hdr.page_rows,
                    info.hdr.max_xid,
                );
                visit_page_batches(rel, blk, bg, info.used, info.hdr.nbatches, |bptr| {
                    crate::guard::host_try(|eb| {
                        // SAFETY: decodes TID bounds via Rust `sift_rs_l0_batch_tid_bounds`.
                        unsafe {
                            sift_rs_l0_batch_tid_bounds(
                                rel,
                                bptr,
                                spec,
                                &mut tb.tmin,
                                &mut tb.tmax,
                                eb,
                            )
                        }
                    })?;
                    Ok(false)
                })?;
                Ok(info.hdr.link_blk)
            })?;
        }
        // SAFETY: output pointers are null-checked before writing.
        unsafe {
            write_opt(stamp, tb.stamp);
            write_opt(tid_min, tb.tmin);
            write_opt(tid_max, tb.tmax);
        }
        Ok(())
    })
}

struct DirDecodeCtx {
    rel: *mut c_void,
    rb: *mut CRowBuf,
    spec: *const c_void,
    want: *const bool,
    tid: u64,
    start_n: c_int,
    pages: Vec<u32>,
    collect_pages: bool,
    err: Option<SiftError>,
}

unsafe extern "C" fn dd_page_cb(ctx: *mut c_void, blk: u32, _pg: *const c_char) {
    // SAFETY: `ctx` is `&mut DirDecodeCtx`.
    let d = unsafe { &mut *ctx.cast::<DirDecodeCtx>() };
    if d.collect_pages {
        d.pages.push(blk);
    }
}

unsafe extern "C" fn dd_stop_cb(ctx: *mut c_void) -> bool {
    // SAFETY: `ctx` is `&DirDecodeCtx` and `d.rb` is a valid `CRowBuf`.
    unsafe {
        let d = &*ctx.cast::<DirDecodeCtx>();
        d.err.is_some() || (d.tid != 0 && (*d.rb).n > d.start_n)
    }
}

unsafe extern "C" fn dd_batch_cb(ctx: *mut c_void, b: *const c_void) {
    // SAFETY: `ctx` is `&mut DirDecodeCtx` and `b` is a valid `SiftL0BatchHeader`.
    unsafe {
        if dd_stop_cb(ctx) {
            return;
        }
        let d = &mut *ctx.cast::<DirDecodeCtx>();
        let mut eb = SiftErrBuf::zeroed();
        let rc = sift_rs_l0_decode_batch_cols(
            d.rel,
            d.rb.cast(),
            d.spec,
            b.cast::<u8>(),
            d.tid,
            d.want,
            &mut eb,
        );
        if rc != SiftStatus::Ok {
            d.err = Some(err_from_buf(rc, &eb));
        }
    }
}
