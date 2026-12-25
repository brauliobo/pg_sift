//! Live Rust replacement for `src/col/f2/cube/build_member.c`.
//!
//! Membership run buffer, external merge sort over `BufFile`, and compact
//! distinct-member `uid` assignment.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write, sift_host_check_interrupts,
};
use crate::f2a_cube_ffi::abi::{
    SIFT_GRANULE_ROWS, SiftMemberRunC, SiftMembershipC, SiftMembershipsC,
    sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_switch, sift_f2a_phase_visit_member,
};
use crate::f2a_cube_ffi::{palloc_in, pfree, set_err};

use sift_abi::pg::BLCKSZ;
const MEMBER_PAGE: u64 = (BLCKSZ / size_of::<u64>()) as u64;
const MEMBER_RUN: u32 = SIFT_GRANULE_ROWS as u32;
const MEMBER_INCLUDED: u32 = 1u32 << 31;

#[inline]
const fn membership_key(item: SiftMembershipC) -> u64 {
    let ord = ((item.hi as u32) << 16) | (item.lo as u32);
    let inc = if (item.run & (1u16 << 15)) != 0 {
        MEMBER_INCLUDED
    } else {
        0
    };
    let run_idx = (item.run as u32) & ((1u32 << 15) - 1);
    ((ord as u64) << 32) | ((inc | run_idx) as u64)
}

unsafe fn member_file(
    cx: *mut HostMemCtx,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `cx` so `BufFileCreateTemp` allocates in `cx`.
    let old = unsafe { sift_f2a_mcxt_switch(cx) };
    // SAFETY: creates temporary BufFile via `SIFT_HOST_TRY`.
    let st = unsafe { sift_host_buffile_create_temp(false, out, err) };
    // SAFETY: restores caller context.
    unsafe { sift_f2a_mcxt_switch(old) };
    st
}

unsafe fn member_write(m: &mut SiftMembershipsC, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_member(0) };
    if !m.sorted && m.n > 1 {
        // SAFETY: `m.items` has `m.n` entries.
        let s = unsafe { core::slice::from_raw_parts_mut(m.items, m.n as usize) };
        s.sort_unstable_by_key(|&x| membership_key(x));
    }
    if m.file.is_null() {
        // SAFETY: creates temp BufFile in `m.cx`.
        crate::try_status!(unsafe { member_file(m.cx, &mut m.file, err) });
    }
    let mut buf = Vec::with_capacity(m.n as usize * 8);
    for i in 0..(m.n as usize) {
        // SAFETY: `i < m.n`.
        let val = membership_key(unsafe { *m.items.add(i) });
        buf.extend_from_slice(&val.to_ne_bytes());
    }
    if !buf.is_empty() {
        // SAFETY: writes sorted run to BufFile.
        crate::try_status!(unsafe {
            sift_host_buffile_write(m.file, buf.as_ptr(), buf.len(), err)
        });
    }
    m.n = 0;
    m.sorted = true;
    m.last_key = 0;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_run_uid`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_sbld_run_uid(m: *mut SiftMembershipsC, member: i64) -> u32 {
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    if mr.no_uid || mr.nuniq > 64 {
        return u32::from(u16::MAX);
    }
    if mr.mtab.is_null() {
        // SAFETY: allocates 64-entry `i64` table in `mr.cx` (freed on context reset).
        mr.mtab = unsafe { palloc_in(mr.cx, 64 * size_of::<i64>(), false) }.cast::<c_void>();
    }
    let tab = mr.mtab.cast::<i64>();
    for i in 0..(mr.nuniq as usize) {
        // SAFETY: `i < mr.nuniq <= 64`.
        if unsafe { *tab.add(i) } == member {
            return i as u32;
        }
    }
    if mr.nuniq == 64 {
        mr.nuniq = 65;
        return u32::from(u16::MAX);
    }
    let uid = mr.nuniq;
    // SAFETY: `uid < 64`.
    unsafe { *tab.add(uid as usize) = member };
    mr.nuniq += 1;
    uid
}

/// C-ABI export for `sift_sbld_run_put`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_sbld_run_put(
    m: *mut SiftMembershipsC,
    start: u32,
    len: u32,
    uid: u32,
    excluded: bool,
) -> u32 {
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    let idx = mr.nruns;
    // SAFETY: appends run entry to `mr.runs` in `mr.cx`.
    unsafe {
        crate::f2a_cube_ffi::pg_vec_push_in(
            mr.cx,
            &mut mr.runs,
            &mut mr.nruns,
            &mut mr.capruns,
            64,
            SiftMemberRunC {
                start: start as u16,
                len: len as u16,
                excl: u16::from(excluded),
                uid: uid as u16,
            },
        );
    }
    idx
}

/// FFI entrypoint for `sift_sbld_member_put`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_member_put(
    m: *mut SiftMembershipsC,
    ord: u32,
    run_idx: u32,
    excluded: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_member(1) };
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    let tagged = run_idx | if excluded { 0 } else { MEMBER_INCLUDED };
    let key = (u64::from(ord) << 32) | u64::from(tagged);

    if mr.total == 0 {
        // SAFETY: allocates run buffer in `mr.cx`.
        mr.items = unsafe {
            palloc_in(
                mr.cx,
                (MEMBER_RUN as usize) * size_of::<SiftMembershipC>(),
                false,
            )
        }
        .cast::<SiftMembershipC>();
        mr.cap = MEMBER_RUN;
        mr.sorted = true;
        mr.last_key = 0;
    } else if mr.n == mr.cap {
        // SAFETY: spills full run to BufFile.
        crate::try_status!(unsafe { member_write(mr, err) });
    }
    if mr.n > 0 && key < mr.last_key {
        mr.sorted = false;
    }
    mr.last_key = key;
    let idx = mr.n as usize;
    // SAFETY: `idx < mr.cap`.
    unsafe {
        *mr.items.add(idx) = SiftMembershipC {
            hi: (ord >> 16) as u16,
            lo: ord as u16,
            run: (run_idx as u16) | if excluded { 0 } else { 1u16 << 15 },
        };
    }
    mr.n += 1;
    mr.total += 1;
    mr.row_total += if !mr.runs.is_null() {
        // SAFETY: `run_idx < mr.nruns`.
        u64::from(unsafe { (*mr.runs.add(run_idx as usize)).len })
    } else {
        1
    };
    SiftStatus::Ok
}

struct MemberCursor {
    pos: u64,
    end: u64,
    page: [u64; BLCKSZ / 8],
}

unsafe fn member_head(
    file: *mut HostBufFile,
    c: &mut MemberCursor,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_member(2) };
    if c.pos == c.end {
        return Ok(u64::MAX);
    }
    if c.pos.is_multiple_of(MEMBER_PAGE) {
        // SAFETY: checks PG interrupts.
        let st = unsafe { sift_host_check_interrupts(err) };
        if !st.is_ok() {
            return Err(st);
        }
        let blkno = c.pos / MEMBER_PAGE;
        // Seek to byte offset `blkno * BLCKSZ` (`fileno = (offset >> 30)` or via BufFileSeekBlock).
        // Use `sift_host_buffile_seek` with `fileno = (byte_off / (1<<30)) as i32`, `offset = (byte_off % (1<<30)) as i64`, `whence = 0` (SEEK_SET)!
        // Wait: PG's `BufFileSeekBlock` uses `MAX_PHYSICAL_FILESIZE = 1 GiB = 1<<30`.
        let byte_off = blkno * (BLCKSZ as u64);
        let fileno = (byte_off >> 30) as i32;
        let foff = (byte_off & ((1u64 << 30) - 1)) as i64;
        // SAFETY: seeks BufFile to block boundary.
        crate::try_status!(unsafe { sift_host_buffile_seek(file, fileno, foff, 0, err) } => Err(set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope membership run: seek failed",
        )));
        let cnt = MEMBER_PAGE.min(c.end - c.pos) as usize;
        // SAFETY: reads `cnt` u64 entries into `c.page`.
        let st = unsafe {
            sift_host_buffile_read_exact(file, c.page.as_mut_ptr().cast::<u8>(), cnt * 8, err)
        };
        if !st.is_ok() {
            return Err(st);
        }
    }
    Ok(c.page[(c.pos % MEMBER_PAGE) as usize])
}

unsafe fn member_merge(
    m: &SiftMembershipsC,
    out: *mut HostBufFile,
    first: u64,
    width: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mid = (first + width).min(m.total);
    let mut left = MemberCursor {
        pos: first,
        end: mid,
        page: [0u64; BLCKSZ / 8],
    };
    let mut right = MemberCursor {
        pos: mid,
        end: (mid + width).min(m.total),
        page: [0u64; BLCKSZ / 8],
    };
    // SAFETY: reads initial elements.
    let mut a = match unsafe { member_head(m.file, &mut left, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: reads initial elements.
    let mut b = match unsafe { member_head(m.file, &mut right, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_member(3) };
    let mut out_buf = [0u64; 512];
    let mut out_n = 0usize;
    while a != u64::MAX || b != u64::MAX {
        let take_left = a <= b;
        let val = if take_left { a } else { b };
        out_buf[out_n] = val;
        out_n += 1;
        if out_n == out_buf.len() {
            // SAFETY: flushes buffered merged keys.
            crate::try_status!(unsafe {
                sift_host_buffile_write(out, out_buf.as_ptr().cast::<u8>(), out_n * 8, err)
            });
            out_n = 0;
        }
        if take_left {
            left.pos += 1;
            // SAFETY: reads next left element.
            a = match unsafe { member_head(m.file, &mut left, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        } else {
            right.pos += 1;
            // SAFETY: reads next right element.
            b = match unsafe { member_head(m.file, &mut right, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        }
    }
    if out_n > 0 {
        // SAFETY: flushes remaining merged keys.
        return unsafe {
            sift_host_buffile_write(out, out_buf.as_ptr().cast::<u8>(), out_n * 8, err)
        };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_member_next`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_member_next(
    m: *mut SiftMembershipsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_member(5) };
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    if mr.pos == mr.total {
        mr.head = u64::MAX;
        return SiftStatus::Ok;
    }
    if mr.file.is_null() {
        // SAFETY: `mr.pos < mr.total`.
        mr.head = membership_key(unsafe { *mr.items.add(mr.pos as usize) });
    } else {
        // SAFETY: reads next 8-byte key from BufFile.
        crate::try_status!(unsafe {
            sift_host_buffile_read_exact(
                mr.file,
                ptr::from_mut(&mut mr.head).cast::<u8>(),
                size_of::<u64>(),
                err,
            )
        });
    }
    mr.pos += 1;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_member_sort`.
///
/// # Safety
/// `m` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_member_sort(
    m: *mut SiftMembershipsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_member(4) };
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    if mr.file.is_null() {
        if !mr.sorted && mr.total > 1 {
            // SAFETY: `mr.items` has `mr.total` entries.
            let s = unsafe { core::slice::from_raw_parts_mut(mr.items, mr.total as usize) };
            s.sort_unstable_by_key(|&x| membership_key(x));
        }
    } else {
        // SAFETY: flushes final in-memory run.
        crate::try_status!(unsafe { member_write(mr, err) });
        // SAFETY: snapshots memory context usage and frees `items`.
        mr.peak = unsafe { sift_f2a_mcxt_mem_allocated(mr.cx, false) };
        // SAFETY: frees `mr.items`.
        unsafe { pfree(mr.items.cast::<c_void>()) };
        mr.items = ptr::null_mut();

        let mut width = u64::from(MEMBER_RUN);
        while width < mr.total {
            let mut out: *mut HostBufFile = ptr::null_mut();
            // SAFETY: creates output merge BufFile in `mr.cx`.
            crate::try_status!(unsafe { member_file(mr.cx, &mut out, err) });
            // SAFETY: updates peak estimate.
            let cur_alloc = unsafe { sift_f2a_mcxt_mem_allocated(mr.cx, false) };
            mr.peak = mr.peak.max(cur_alloc + 2 * BLCKSZ + 48);
            let mut first = 0u64;
            while first < mr.total {
                // SAFETY: merges `[first, first+width)` and `[first+width, first+2*width)`.
                let st = unsafe { member_merge(mr, out, first, width, err) };
                if !st.is_ok() {
                    // SAFETY: closes temporary merge file on error.
                    unsafe { sift_host_buffile_close(out) };
                    return st;
                }
                first += 2 * width;
            }
            // SAFETY: closes previous pass file.
            unsafe { sift_host_buffile_close(mr.file) };
            mr.file = out;
            width *= 2;
        }
        // SAFETY: rewinds sorted BufFile to 0.
        crate::try_status!(unsafe { sift_host_buffile_seek(mr.file, 0, 0, 0, err) } => set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope membership run: rewind failed",
        ));
    }
    // SAFETY: loads first element into `mr.head`.
    unsafe { sift_rs_f2a_sbld_member_next(m, err) }
}
