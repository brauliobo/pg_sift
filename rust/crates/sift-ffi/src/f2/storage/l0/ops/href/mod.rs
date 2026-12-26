//! Live C-ABI cutover replacing `src/col/f2/l0/href.c`.

mod dir_ops;
pub(crate) use self::dir_ops::href_chain_read_impl;
pub use self::dir_ops::{
    sift_href_io_spare_fill, sift_href_io_spare_release, sift_r3_l0_href_append,
    sift_r3_l0_href_append_deleting, sift_r3_l0_href_chain_read, sift_r3_l0_href_submit,
};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostBuf, HostRel, SIFT_BUF_LOCK_SHARE, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_buf_read, sift_host_buf_release, sift_host_check_interrupts, sift_host_limit_get,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_expect_try, sift_r3_pf_page_get_used,
    sift_r3_pf_page_layout_ok, sift_r3_pf_page_opaque_type, sift_r3_pf_page_seal,
    sift_r3_pf_page_set_used, sift_r3_pf_page_sum_ok,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::xid_is_normal;
use crate::r3_f2_gp_ffi::l0_ffi::hot::{
    lock_range_impl, sift_r3_l0_hot_refs, sift_r3_l0_lock_busy, sift_r3_l0_settle,
};
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::sift_r3_l0h_href_io_init;
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::{
    CL0PageIO, CL0ScanVisitor, l0_scan_impl, sift_l0_page_is_dir,
};
use crate::r3_f2_gp_ffi::l0_ffi::slab_flush::sift_r3_l0_slab_flush_at;
use crate::r3_f2_gp_ffi::l0_ffi::{
    CL0Bounds, INVALID_BLOCK_NUMBER, SIFT_L0_COLD, SIFT_L0_GC_APPLIED, SIFT_L0_HOT,
    SIFT_L0_NOT_HOT, SIFT_L0_REFUSED, SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_HEAPREF,
    SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, SIFT_L0_SLAB_SHARD_DIR,
    SIFT_PT_L0_SLAB, SIZEOF_L0_SLAB_HDR, sift_r3_l0_hot_is_dir_try, sift_r3_l0_part_lock_release,
};
use crate::r3_f2_gp_ffi::uniq_ffi::{CL0HeapRef, CRelFileLocator, SIFT_L0_HEAPREF_CAP};
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc};

pub const SIFT_L0_SLAB_NOCRC_OPEN: u16 = 16;
pub const SIFT_L0_HREF_MIDTXN: u16 = 1;
pub const SIFT_L0_HREF_UPDATE_NEW: u16 = 2;
pub const SIFT_L0_REC_PAGES: usize = 4;
pub const SIFT_L0_HEAPREF_MAX_PAGES: u32 = 16;
pub const SIFT_L0_HEAPREF_HARD_ROWS: u32 = 32768;
pub const SIFT_L0_HEAPREF_HARD_PAGES: u32 = 64;
pub use crate::f2::storage::abi::consts::SIFT_L0_SLAB_FLUSH_ROWS;
pub const SIFT_L0_MICRO_MIN: u32 = 256;
pub const SIFT_L0_HOT_MAX_REFS: u32 = 298;
pub const SIFT_L0_GC_MAX_BYTES: usize = 3584;
pub const SIFT_L0_GC_SHARD_HEAPREF: u16 = 0x8000;
pub const SIFT_L0_APPENDED: c_int = 0;
pub const SIFT_L0_NO_ROOM: c_int = 1;
pub const SIFT_L0_MOVED: c_int = 2;

pub use crate::r3_f2_gp_ffi::l0_ffi::pg_slab::{
    sift_r3_l0h_append_chain_try, sift_r3_l0h_append_deleting_try, sift_r3_l0h_gc_submit_href_try,
    sift_r3_l0h_io_alloc_try, sift_r3_l0h_io_rdlock_try, sift_r3_l0h_io_rdunlock,
    sift_r3_l0h_io_rec_begin_try, sift_r3_l0h_io_rec_done_try, sift_r3_l0h_io_rec_page_try,
    sift_r3_l0h_next_fxid, sift_r3_l0h_note_cold_href_flush, sift_r3_l0h_request_flush_try,
    sift_r3_l0h_seal_if_full_try, sift_r3_l0h_spare_abort, sift_r3_l0h_spare_fill_try,
    sift_r3_l0h_spare_release_try, sift_r3_l0h_xid_fxid_at,
};

pub(crate) unsafe fn sift_r3_l0h_slab_is_href_try(
    rel: *mut c_void,
    blk: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = HostBuf::INVALID;
    // SAFETY: reads `blk` under `SIFT_HOST_TRY` and releases before returning.
    let st = unsafe {
        sift_host_buf_read(
            rel.cast::<HostRel>(),
            blk,
            SIFT_BUF_LOCK_SHARE,
            &mut buf,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: `buf.page` is a valid pinned 8 KiB page; `out` is writable.
    unsafe {
        *out = sift_f2_l0::l0_wire::slab_page_is_href(&*buf.page.cast::<[u8; SIFT_RS_BLCKSZ]>());
        sift_host_buf_release(&mut buf);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_l0h_chain_takes_try(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    n: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = HostBuf::INVALID;
    // SAFETY: reads `tail` under `SIFT_HOST_TRY` and releases before returning.
    let st = unsafe {
        sift_host_buf_read(
            rel.cast::<HostRel>(),
            tail,
            SIFT_BUF_LOCK_SHARE,
            &mut buf,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: `buf.page` is a valid pinned 8 KiB page.
    let page = unsafe { &*buf.page.cast::<[u8; SIFT_RS_BLCKSZ]>() };
    // SAFETY: `buf.page` is a valid pinned 8 KiB page for `sift_l0_page_is_dir`.
    let is_dir = unsafe { sift_l0_page_is_dir(buf.page.cast()) };
    if is_dir {
        // SAFETY: releases buffer and writes `false`.
        unsafe {
            sift_host_buf_release(&mut buf);
            *out = false;
        }
        return SiftStatus::Ok;
    }
    // SAFETY: validates page header while holding share lock.
    let st_exp = unsafe {
        sift_r3_pf_page_expect_try(
            rel,
            buf.page.cast(),
            tail,
            SIFT_PT_L0_SLAB,
            0,
            part_id as u32,
            err,
        )
    };
    if st_exp != SiftStatus::Ok {
        // SAFETY: releases buffer on error.
        unsafe { sift_host_buf_release(&mut buf) };
        return st_exp;
    }
    // SAFETY: reads limit from host table; releases buffer; writes result.
    let lim = unsafe { sift_host_limit_get(c"l0_slab_flush_rows".as_ptr(), 4096) } as u32;
    let takes = sift_f2_l0::l0_wire::href_page_takes(page, n, false, lim);
    // SAFETY: releases pinned buffer and writes output.
    unsafe {
        sift_host_buf_release(&mut buf);
        *out = takes;
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_r3_l0h_hot_result(hot: u32, out: *mut c_int) -> bool {
    if let Some(r) = sift_f2_l0::l0_wire::l0_hot_result(hot) {
        // SAFETY: caller provides writable `out`.
        unsafe { *out = r };
        true
    } else {
        false
    }
}

#[inline]
pub(crate) fn href_room(pg: *const c_char) -> u32 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let prows = unsafe { *sl.add(16).cast::<u16>() } as u32;
    (SIFT_L0_HEAPREF_CAP as u32).saturating_sub(prows)
}

pub(crate) fn href_verify(pg: *const c_char) -> Option<&'static core::ffi::CStr> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_r3_pf_page_layout_ok(pg) } {
        return Some(c"the page is not laid out as a page of the index");
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let used = unsafe { sift_r3_pf_page_get_used(pg) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let ptype = unsafe { sift_r3_pf_page_opaque_type(pg) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let magic = unsafe { *sl.cast::<u32>() };
    if ptype != SIFT_PT_L0_SLAB || used < SIZEOF_L0_SLAB_HDR || magic != SIFT_L0_SLAB_MAGIC {
        return Some(c"the page is not a slab page");
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let flags = unsafe { *sl.add(4).cast::<u16>() };
    if (flags & (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV | SIFT_L0_SLAB_SHARD_DIR))
        != (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV)
    {
        return Some(c"the page is not a heap-reference page of a reverse chain");
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let prows = unsafe { *sl.add(16).cast::<u16>() } as u32;
    if prows > SIFT_L0_HEAPREF_CAP as u32 || used != SIZEOF_L0_SLAB_HDR + prows * 12 {
        return Some(c"the references of the page do not end where pd_lower says");
    }
    let sealed = (flags & SIFT_L0_SLAB_SEALED) != 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let crc = unsafe { *sl.add(8).cast::<u32>() };
    if sealed {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if (flags & SIFT_L0_SLAB_NOCRC_OPEN) != 0 || !unsafe { sift_r3_pf_page_sum_ok(pg) } {
            return Some(c"the checksum of the sealed page is wrong");
        }
    } else if (flags & SIFT_L0_SLAB_NOCRC_OPEN) == 0 || crc != 0 {
        return Some(c"the open page has a checksum or lacks SIFT_L0_SLAB_NOCRC_OPEN");
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rptr = unsafe { sl.add(SIZEOF_L0_SLAB_HDR as usize).cast::<CL0HeapRef>() };
    for i in 0..prows as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { &*rptr.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rflags = unsafe { *rptr.add(i).cast::<u8>().add(6).cast::<u16>() };
        if r.ctid.ip_posid == 0 || (rflags & !(SIFT_L0_HREF_MIDTXN | SIFT_L0_HREF_UPDATE_NEW)) != 0
        {
            return Some(c"a reference has no address or a reserved flag");
        }
    }
    None
}

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_fxid(xid: u32) -> u64 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0h_xid_fxid_at(sift_r3_l0h_next_fxid(), xid) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_format(
    pg: *mut c_char,
    prev: u32,
    chain_pages: u16,
    chain_rows: u32,
) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::write_bytes(sl, 0, SIZEOF_L0_SLAB_HDR as usize);
        *sl.cast::<u32>() = SIFT_L0_SLAB_MAGIC;
        *sl.add(4).cast::<u16>() =
            SIFT_L0_SLAB_REV | SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_NOCRC_OPEN;
        *sl.add(12).cast::<u32>() = prev;
        *sl.add(18).cast::<u16>() = chain_pages;
        *sl.add(20).cast::<u32>() = chain_rows;
        *sl.add(24).cast::<u64>() = 0;
        *sl.add(32).cast::<u64>() = 0;
        sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_add(pg: *mut c_char, refs: *const CL0HeapRef, k: u32) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg).cast::<u8>() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let next = unsafe { sift_r3_l0h_next_fxid() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let prows = unsafe { *sl.add(16).cast::<u16>() } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dst = unsafe {
        sl.add(SIZEOF_L0_SLAB_HDR as usize)
            .cast::<CL0HeapRef>()
            .add(prows)
    };
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::copy_nonoverlapping(refs, dst, k as usize) };
    let mut lo = 0u64;
    let mut hi = 0u64;
    for i in 0..k as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let xmin = unsafe { (*refs.add(i)).xmin };
        if !xid_is_normal(xmin) {
            continue;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let f = unsafe { sift_r3_l0h_xid_fxid_at(next, xmin) };
        if lo == 0 || f < lo {
            lo = f;
        }
        if hi == 0 || f > hi {
            hi = f;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let min_p = sl.add(24).cast::<u64>();
        let max_p = sl.add(32).cast::<u64>();
        if lo != 0 && (*min_p == 0 || lo < *min_p) {
            *min_p = lo;
        }
        if hi != 0 && (*max_p == 0 || hi > *max_p) {
            *max_p = hi;
        }
        let new_prows = (prows as u32) + k;
        *sl.add(16).cast::<u16>() = new_prows as u16;
        *sl.add(20).cast::<u32>() += k;
        sift_r3_pf_page_set_used(pg, SIZEOF_L0_SLAB_HDR + new_prows * 12);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_href_seal(pg: *mut c_char) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let fp = sl.add(4).cast::<u16>();
        *fp = (*fp | SIFT_L0_SLAB_SEALED) & !SIFT_L0_SLAB_NOCRC_OPEN;
        sift_r3_pf_page_seal(pg);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_io_init(h: *mut c_void, rel: *mut c_void, part_id: u32) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0h_href_io_init(h, rel, part_id) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_io_spare_abort(h: *mut c_void, holdoff: u32) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0h_spare_abort(h, holdoff) };
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_href_first(
    io: *const CL0PageIO,
    refs: *const CL0HeapRef,
    n: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut blk = INVALID_BLOCK_NUMBER;
        let mut pg = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_io_alloc_try(io, &mut blk, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0h_io_rec_page_try(io, blk, SIFT_PT_L0_SLAB, true, &mut pg, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_l0_href_format(pg, INVALID_BLOCK_NUMBER, 1, 0);
            sift_l0_href_add(pg, refs, n);
            *out = blk;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_href_chain_append(
    io: *const CL0PageIO,
    mut tail: u32,
    mut refs: *const CL0HeapRef,
    mut n: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        while n > 0 {
            let mut pg_r = ptr::null();
            let rc =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_l0h_io_rdlock_try(io, tail, SIFT_PT_L0_SLAB, &mut pg_r, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let sl = unsafe { sift_r3_pf_page_data(pg_r.cast_mut()).cast::<u8>() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let tail_sealed = (unsafe { *sl.add(4).cast::<u16>() } & SIFT_L0_SLAB_SEALED) != 0;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut prev_pages = unsafe { *sl.add(18).cast::<u16>() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut prev_rows = unsafe { *sl.add(20).cast::<u32>() };
            let room = if tail_sealed { 0 } else { href_room(pg_r) };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0h_io_rdunlock(io, tail) };

            let nfresh = if n <= room {
                0usize
            } else {
                ((n - room).div_ceil(SIFT_L0_HEAPREF_CAP as u32) as usize)
                    .min(SIFT_L0_REC_PAGES - 1)
            };
            let mut fresh = [INVALID_BLOCK_NUMBER; SIFT_L0_REC_PAGES];
            for slot in &mut fresh[..nfresh] {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_l0h_io_alloc_try(io, slot, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0h_io_rec_begin_try(io, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }

            let mut last_blk = tail;
            let mut last: *mut c_char = ptr::null_mut();
            if !tail_sealed {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0h_io_rec_page_try(
                        io,
                        tail,
                        SIFT_PT_L0_SLAB,
                        false,
                        &mut last,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                let take = n.min(href_room(last));
                if take > 0 {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_l0_href_add(last, refs, take) };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                refs = unsafe { refs.add(take as usize) };
                n -= take;
            }
            let mut used = 0usize;
            while n > 0 && used < nfresh {
                let nb = fresh[used];
                used += 1;
                let mut np = ptr::null_mut();
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0h_io_rec_page_try(io, nb, SIFT_PT_L0_SLAB, true, &mut np, &mut eb)
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if !last.is_null() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_l0_href_seal(last) };
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let lsl = unsafe { sift_r3_pf_page_data(last).cast::<u8>() };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    prev_pages = unsafe { *lsl.add(18).cast::<u16>() };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    prev_rows = unsafe { *lsl.add(20).cast::<u32>() };
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_l0_href_format(np, last_blk, prev_pages + 1, prev_rows) };
                let take = n.min(SIFT_L0_HEAPREF_CAP as u32);
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_l0_href_add(np, refs, take) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                refs = unsafe { refs.add(take as usize) };
                n -= take;
                last = np;
                last_blk = nb;
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0h_io_rec_done_try(io, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            tail = last_blk;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = tail };
        Ok(())
    })
}

struct DirReadCtx {
    why: *const c_char,
    bad: u32,
    refs: Vec<CL0HeapRef>,
    pages: Vec<u32>,
}

unsafe extern "C" fn dir_page_cb(ctx: *mut c_void, blk: u32, pg: *const c_char) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let r = unsafe { &mut *ctx.cast::<DirReadCtx>() };
    r.pages.push(blk);
    if r.why.is_null()
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && unsafe { sift_r3_pf_page_opaque_type(pg) } == SIFT_PT_L0_SLAB
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && !unsafe { sift_l0_page_is_dir(pg) }
        && let Some(w) = href_verify(pg)
    {
        r.why = w.as_ptr();
        r.bad = blk;
    }
}
