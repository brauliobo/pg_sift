use crate::c::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write,
};
use crate::f2::cube::abi::{
    SIFT_GRANULE_ROWS, SiftMemberRunC, SiftMembershipC, SiftMembershipsC,
    sift_f2a_mcxt_mem_allocated, sift_f2a_phase_visit_member,
};
use crate::f2::cube::{palloc_in, pfree};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostBufFile, HostMemCtx, SiftStatus};
const MEMBER_PAGE: u64 = (BLCKSZ / size_of::<u64>()) as u64;
const MEMBER_RUN: u32 = SIFT_GRANULE_ROWS as u32;
const MEMBER_RUN_MAX: u32 = sift_f2_cube::pcontrib_order::MEMBER_RUN_MAX;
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
unsafe fn member_file(cx: *mut HostMemCtx) -> Result<*mut HostBufFile, sift_host::SiftError> {
    let mut out = ptr::null_mut();
    crate::call_host_ptr(|err| unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let st = sift_host_buffile_create_temp(false, &mut out, err);
        drop(_mcxt);
        st
    })?;
    Ok(out)
}
unsafe fn member_write(m: &mut SiftMembershipsC) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(0);
        if !m.sorted && m.n > 1 {
            let s = sift_pg_base::guard::opt_slice_mut(m.items, m.n as usize);
            sift_host::sort::sort_unstable_by_key(&mut s[..], |&x| membership_key(x));
        }
        if m.file.is_null() {
            m.file = member_file(m.cx)?;
        }
        let mut buf = Vec::with_capacity(m.n as usize * 8);
        let items_s = sift_pg_base::guard::opt_slice(m.items, m.n as usize);
        for i in 0..(m.n as usize) {
            let val = membership_key(items_s[i]);
            buf.extend_from_slice(&val.to_ne_bytes());
        }
        if !buf.is_empty() {
            crate::call_host_ptr(|err| {
                sift_host_buffile_write(m.file, buf.as_ptr(), buf.len(), err)
            })?;
        }
        m.n = 0;
        m.sorted = true;
        m.last_key = 0;
        Ok(())
    }
}
pub unsafe fn sift_sbld_run_uid(mr: &mut SiftMembershipsC, member: i64) -> u32 {
    unsafe {
        if mr.no_uid || mr.nuniq > 64 {
            return u32::from(u16::MAX);
        }
        if mr.mtab.is_null() {
            mr.mtab = palloc_in(mr.cx, 64 * size_of::<i64>(), false).cast();
        }
        let tab = mr.mtab.cast::<i64>();
        let tab_s = sift_pg_base::guard::opt_slice(tab, mr.nuniq as usize);
        for i in 0..(mr.nuniq as usize) {
            if tab_s[i] == member {
                return i as u32;
            }
        }
        if mr.nuniq == 64 {
            mr.nuniq = 65;
            return u32::from(u16::MAX);
        }
        let uid = mr.nuniq;
        tab.add(uid as usize).write(member);
        mr.nuniq += 1;
        uid
    }
}
pub unsafe fn sift_sbld_run_put(
    mr: &mut SiftMembershipsC,
    start: u32,
    len: u32,
    uid: u32,
    excluded: bool,
) -> u32 {
    let idx = mr.nruns;
    unsafe {
        crate::f2::cube::pg_vec_push_in(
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
pub unsafe fn sift_rs_f2a_sbld_member_put(
    mr: &mut SiftMembershipsC,
    ord: u32,
    run_idx: u32,
    excluded: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(1);
        let tagged = run_idx | if excluded { 0 } else { MEMBER_INCLUDED };
        let key = (u64::from(ord) << 32) | u64::from(tagged);
        if mr.total == 0 {
            mr.items = palloc_in(
                mr.cx,
                (MEMBER_RUN as usize) * size_of::<SiftMembershipC>(),
                false,
            )
            .cast::<SiftMembershipC>();
            mr.cap = MEMBER_RUN;
            mr.sorted = true;
            mr.last_key = 0;
        } else if mr.n == mr.cap {
            let max_cap = if mr.pad0 >= MEMBER_RUN {
                mr.pad0.min(MEMBER_RUN_MAX)
            } else if mr.no_uid {
                MEMBER_RUN
            } else {
                MEMBER_RUN_MAX
            };
            if mr.file.is_null() && mr.cap < max_cap {
                let new_cap = (mr.cap.saturating_mul(2)).min(max_cap);
                let new_items = palloc_in(
                    mr.cx,
                    (new_cap as usize) * size_of::<SiftMembershipC>(),
                    false,
                )
                .cast::<SiftMembershipC>();
                sift_pg_base::guard::copy_opt(mr.items, new_items, mr.n as usize);
                pfree(mr.items);
                mr.items = new_items;
                mr.cap = new_cap;
            } else {
                member_write(mr)?;
            }
        }
        if mr.n > 0 && key < mr.last_key {
            mr.sorted = false;
        }
        mr.last_key = key;
        let idx = mr.n as usize;
        mr.items.add(idx).write(SiftMembershipC {
            hi: (ord >> 16) as u16,
            lo: ord as u16,
            run: (run_idx as u16) | if excluded { 0 } else { 1u16 << 15 },
        });
        mr.n += 1;
        mr.total += 1;
        mr.row_total += if !mr.runs.is_null() {
            u64::from(
                sift_pg_base::guard::opt_slice(mr.runs, mr.nruns as usize)[run_idx as usize].len,
            )
        } else {
            1
        };
        Ok(())
    }
}
struct MemberCursor {
    pos: u64,
    end: u64,
    page: [u64; BLCKSZ / 8],
}
unsafe fn member_head(
    file: *mut HostBufFile,
    c: &mut MemberCursor,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(2);
        if c.pos == c.end {
            return Ok(u64::MAX);
        }
        if c.pos.is_multiple_of(MEMBER_PAGE) {
            sift_pg_base::pg::error::check_interrupts()?;
            let blkno = c.pos / MEMBER_PAGE;
            let byte_off = blkno * (BLCKSZ as u64);
            let fileno = (byte_off >> 30) as i32;
            let foff = (byte_off & ((1u64 << 30) - 1)) as i64;
            if crate::call_host_ptr(|err| sift_host_buffile_seek(file, fileno, foff, 0, err))
                .is_err()
            {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope membership run: seek failed",
                ));
            }
            let cnt = MEMBER_PAGE.min(c.end - c.pos) as usize;
            crate::call_host_ptr(|err| {
                sift_host_buffile_read_exact(file, c.page.as_mut_ptr().cast::<u8>(), cnt * 8, err)
            })?;
        }
        Ok(c.page[(c.pos % MEMBER_PAGE) as usize])
    }
}
unsafe fn member_merge(
    m: &SiftMembershipsC,
    file: *mut HostBufFile,
    first: u64,
    width: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
        let mut a = member_head(m.file, &mut left)?;
        let mut b = member_head(m.file, &mut right)?;
        sift_f2a_phase_visit_member(3);
        let mut out_buf = [0u64; 512];
        let mut out_n = 0usize;
        while a != u64::MAX || b != u64::MAX {
            let take_left = a <= b;
            let val = if take_left { a } else { b };
            out_buf[out_n] = val;
            out_n += 1;
            if out_n == out_buf.len() {
                crate::call_host_ptr(|err| {
                    sift_host_buffile_write(file, out_buf.as_ptr().cast::<u8>(), out_n * 8, err)
                })?;
                out_n = 0;
            }
            if take_left {
                left.pos += 1;
                a = member_head(m.file, &mut left)?;
            } else {
                right.pos += 1;
                b = member_head(m.file, &mut right)?;
            }
        }
        if out_n > 0 {
            crate::call_host_ptr(|err| {
                sift_host_buffile_write(file, out_buf.as_ptr().cast::<u8>(), out_n * 8, err)
            })?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_member_next(
    m: *mut SiftMembershipsC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(5);
        let mr = &mut *m;
        if mr.pos == mr.total {
            mr.head = u64::MAX;
            return Ok(());
        }
        if mr.file.is_null() {
            mr.head = membership_key(
                sift_pg_base::guard::opt_slice(mr.items, mr.total as usize)[mr.pos as usize],
            );
        } else {
            crate::call_host_ptr(|err| {
                sift_host_buffile_read_exact(
                    mr.file,
                    ptr::from_mut(&mut mr.head).cast::<u8>(),
                    size_of::<u64>(),
                    err,
                )
            })?;
        }
        mr.pos += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_member_sort(
    m: &mut SiftMembershipsC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(4);
        let mr = &mut *m;
        if mr.file.is_null() {
            if !mr.sorted && mr.total > 1 {
                let s = sift_pg_base::guard::opt_slice_mut(mr.items, mr.total as usize);
                sift_host::sort::sort_unstable_by_key(&mut s[..], |&x| membership_key(x));
            }
        } else {
            member_write(mr)?;
            mr.peak = sift_f2a_mcxt_mem_allocated(mr.cx, false);
            pfree(mr.items);
            mr.items = ptr::null_mut();
            let start_w = u64::from(mr.cap.max(MEMBER_RUN));
            for width in core::iter::successors((start_w < mr.total).then_some(start_w), |&w| {
                let nw = w * 2;
                (nw < mr.total).then_some(nw)
            }) {
                let out = member_file(mr.cx)?;
                let cur_alloc = sift_f2a_mcxt_mem_allocated(mr.cx, false);
                mr.peak = mr.peak.max(cur_alloc + 2 * BLCKSZ + 48);
                for first in (0..mr.total).step_by((2 * width) as usize) {
                    if let Err(e) = member_merge(mr, out, first, width) {
                        sift_host_buffile_close(out);
                        return Err(e);
                    }
                }
                sift_host_buffile_close(mr.file);
                mr.file = out;
            }
            if crate::call_host_ptr(|err| sift_host_buffile_seek(mr.file, 0, 0, 0, err)).is_err() {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope membership run: rewind failed",
                ));
            }
        }
        sift_rs_f2a_sbld_member_next(m)
    }
}
