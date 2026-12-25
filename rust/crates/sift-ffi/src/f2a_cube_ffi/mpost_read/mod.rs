//! Live Rust replacement for `src/col/f2/cube/mpost_read.c`.
//!
//! Validation, lookup (direct + RDEP-accelerated), merge, and refresh-merge for
//! partition-local physical member postings (`SEC_SCOPE_MEMBER_POSTINGS`, 0x0420).

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_MPOST_BLOCK, SIFT_MPOST_HDR_RDEP, SIFT_MPOST_MAGIC, SIFT_MPOST_PART_BITMAP,
    SIFT_MPOST_PART_COARSE, SIFT_MPOST_V2_MAGIC, SIFT_MPOST_V2_VER, SIFT_MPOST_VER,
    SiftMemberPostBlockC, SiftMemberPostHdrC, SiftMemberPostPartC, SiftMpostAccC, SiftMpostLayoutC,
    SiftMpostWriterC, SiftScopeMetaC, SiftScopePartMapEntryC, SiftScopePoolBudgetC,
    SiftScopeSectionC, sift_f2a_bytes_read, sift_f2a_merge_job_mpost_info,
    sift_f2a_mpost_call_hit_cb, sift_f2a_mpost_map_gidx, sift_f2a_mpost_rdep_lookup,
    sift_f2a_mpost_rdep_validate, sift_f2a_mpost_stat_add, sift_f2a_phase_visit_mpost_read,
    sift_f2a_refresh_job_mpost_info, sift_f2a_scpool_close, sift_f2a_scpool_init,
    sift_f2a_scpool_meta, sift_f2a_v3_copy_parts,
};
use crate::f2a_cube_ffi::mpost::{
    collect_pids_vec, mw_push_block_inner, sift_mpost_build_layout, sift_mpost_local_to_global,
    sift_mpost_note_coarse, sift_rs_f2a_mpost_close, sift_rs_f2a_mpost_finish,
    sift_rs_f2a_mpost_finish_source, sift_rs_f2a_mpost_init, sift_rs_f2a_mpost_mw_close,
    sift_rs_f2a_mpost_mw_init, sift_rs_f2a_mpost_mw_serialize, sift_rs_f2a_mpost_note,
};
use crate::f2a_cube_ffi::pfree;
use crate::f2a_cube_ffi::wire::WireCurC;
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod lookup;
pub(crate) mod merge;

pub use lookup::{sift_f2a_mpost_rdep_part_cb, sift_rs_f2a_mpost_lookup_parts};
pub use merge::{sift_rs_f2a_mpost_merge_sources, sift_rs_f2a_mpost_refresh_merge};

const SIFT_SCOPE_POOL_INLINE: u64 = 16 * 1024 * 1024;
const SIFT_RDEP_DIR_HDR_SIZE: u64 = 32;

#[derive(Copy, Clone, Eq, PartialEq)]
enum LookupStatus {
    Absent,
    Found,
    Corrupt,
}

unsafe fn mpost_read_hdr(
    s: &SiftScopeSectionC,
    h: &mut SiftMemberPostHdrC,
    total_blocks: Option<&mut u64>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let hsz = size_of::<SiftMemberPostHdrC>() as u64;
    if s.len < hsz {
        return Ok(false);
    }
    // SAFETY: reads header bytes.
    let st = unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(s).cast::<c_void>(),
            0,
            hsz,
            ptr::from_mut(h).cast::<c_void>(),
            err,
        )
    };
    if !st.is_ok() {
        return Err(st);
    }
    let valid_ver = (h.magic == SIFT_MPOST_MAGIC && h.version == SIFT_MPOST_VER)
        || (h.magic == SIFT_MPOST_V2_MAGIC && h.version == SIFT_MPOST_V2_VER);
    if !valid_ver
        || (h.flags & !SIFT_MPOST_HDR_RDEP) != 0
        || ((h.flags & SIFT_MPOST_HDR_RDEP) == 0 && h.reserved != 0)
        || h.parts_off != hsz
        || h.parts_off > s.len
    {
        return Ok(false);
    }
    if (h.flags & SIFT_MPOST_HDR_RDEP) != 0
        && (u64::from(h.reserved) < SIFT_RDEP_DIR_HDR_SIZE
            || u64::from(h.reserved) > s.len
            || h.data_off > s.len - u64::from(h.reserved))
    {
        return Ok(false);
    }
    let psz = size_of::<SiftMemberPostPartC>() as u64;
    if u64::from(h.nparts) > (s.len - h.parts_off) / psz {
        return Ok(false);
    }
    let parts_end = h.parts_off + u64::from(h.nparts) * psz;
    if h.blocks_off != parts_end || h.blocks_off > h.data_off || h.data_off > s.len {
        return Ok(false);
    }
    let bsz = size_of::<SiftMemberPostBlockC>() as u64;
    if !(h.data_off - h.blocks_off).is_multiple_of(bsz) {
        return Ok(false);
    }
    let nb = (h.data_off - h.blocks_off) / bsz;
    if let Some(tb) = total_blocks {
        *tb = nb;
    }
    Ok(true)
}

fn decode_member_grans(
    cur: &mut WireCurC,
    is_v2: bool,
    ngranules: u32,
    grans: Option<&mut Vec<u32>>,
    ng_out: Option<&mut u32>,
) -> bool {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost_read(0) };
    let tag = cur.get_var();
    if cur.bad {
        return false;
    }
    if is_v2 && (tag & 1) == 0 {
        let g = tag >> 1;
        if g >= u64::from(ngranules) {
            cur.bad = true;
            return false;
        }
        if let Some(gv) = grans {
            gv.clear();
            gv.push(g as u32);
        }
        if let Some(no) = ng_out {
            *no = 1;
        }
        return true;
    }
    let is_bitmap = if is_v2 {
        (tag & 3) == 3
    } else {
        (tag & 1) != 0
    };
    let payload_n = if is_v2 { tag >> 2 } else { tag >> 1 };
    let mut ng = 0u32;
    let mut gv_opt = grans;
    if let Some(gv) = gv_opt.as_mut() {
        gv.clear();
    }
    if is_bitmap {
        let nbits = payload_n;
        if nbits == 0 || nbits > u64::from(ngranules) {
            cur.bad = true;
            return false;
        }
        let nbytes = nbits.div_ceil(8);
        if (cur.rem() as u64) < nbytes {
            cur.bad = true;
            return false;
        }
        // SAFETY: `cur.p` has at least `nbytes` bytes remaining.
        let bm = unsafe { core::slice::from_raw_parts(cur.p.cast::<u8>(), nbytes as usize) };
        if (nbits & 7) != 0 && (bm[bm.len() - 1] & !((1u8 << (nbits & 7)) - 1)) != 0 {
            cur.bad = true;
            return false;
        }
        let mut any_bit = false;
        for (bi, &byte) in bm.iter().enumerate() {
            let mut v = byte;
            if v == 0 {
                continue;
            }
            any_bit = true;
            if let Some(gv) = gv_opt.as_mut() {
                while v != 0 {
                    let bit = v.trailing_zeros();
                    gv.push((bi as u32) * 8 + bit);
                    ng += 1;
                    v &= v - 1;
                }
            }
        }
        if !any_bit {
            cur.bad = true;
            return false;
        }
        cur.p = cur.p.wrapping_add(nbytes as usize);
    } else {
        let nruns = payload_n;
        if nruns == 0 || nruns > u64::from(ngranules) {
            cur.bad = true;
            return false;
        }
        let mut prev_end = 0u64;
        for _ in 0..nruns {
            let delta = cur.get_var();
            let rlen_m1 = cur.get_var();
            if cur.bad || delta >= u64::from(ngranules) || rlen_m1 >= u64::from(ngranules) {
                cur.bad = true;
                return false;
            }
            let rlen = rlen_m1 + 1;
            let start = prev_end + delta;
            if start >= u64::from(ngranules) || rlen > u64::from(ngranules) - start {
                cur.bad = true;
                return false;
            }
            if let Some(gv) = gv_opt.as_mut() {
                for q in 0..(rlen as u32) {
                    gv.push((start as u32) + q);
                }
                ng += rlen as u32;
            }
            prev_end = start + rlen;
        }
    }
    if let Some(no) = ng_out {
        *no = ng;
    }
    !cur.bad
}

fn mpost_step_member(cur: &mut WireCurC, cur_mem: &mut i64, member_hi: i64) -> bool {
    let delta = cur.get_var();
    if cur.bad || delta == 0 || delta > (i64::MAX as u64).wrapping_sub(*cur_mem as u64) {
        cur.bad = true;
        return false;
    }
    *cur_mem = (*cur_mem as u64).wrapping_add(delta) as i64;
    if *cur_mem > member_hi {
        cur.bad = true;
        return false;
    }
    true
}

pub(super) unsafe fn mpost_read_block_desc(
    s: &SiftScopeSectionC,
    h: &SiftMemberPostHdrC,
    idx: u64,
    err: *mut SiftErrBuf,
) -> Result<SiftMemberPostBlockC, SiftStatus> {
    let bsz = size_of::<SiftMemberPostBlockC>() as u64;
    // SAFETY: reads block descriptor `idx`.
    unsafe {
        crate::f2a_cube_ffi::read_pod(
            ptr::from_ref(s).cast::<c_void>(),
            h.blocks_off + idx * bsz,
            err,
        )
    }
}

pub(super) unsafe fn mpost_with_block_view<R>(
    s: &SiftScopeSectionC,
    h: &SiftMemberPostHdrC,
    blk: &SiftMemberPostBlockC,
    err: *mut SiftErrBuf,
    run: impl FnOnce(*const c_char) -> Result<R, SiftStatus>,
) -> Result<R, SiftStatus> {
    // SAFETY: views block bytes.
    let (owned, raw) = unsafe {
        crate::f2a_cube_ffi::bytes_view(
            ptr::from_ref(s).cast::<c_void>(),
            h.data_off + blk.data_off,
            u64::from(blk.data_len),
            err,
        )?
    };
    let res = run(raw);
    // SAFETY: frees view copy if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    res
}

unsafe fn mpost_validate_block(
    s: &SiftScopeSectionC,
    h: &SiftMemberPostHdrC,
    data_cap: u64,
    p: &SiftMemberPostPartC,
    blk: &SiftMemberPostBlockC,
    last_member_out: Option<&mut i64>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if blk.flags != 0
        || blk.nmembers == 0
        || u32::from(blk.nmembers) > SIFT_MPOST_BLOCK
        || blk.data_off > data_cap
        || u64::from(blk.data_len) > data_cap - blk.data_off
        || blk.first_member < p.member_lo
        || blk.first_member > p.member_hi
    {
        return Ok(false);
    }
    // SAFETY: views and validates block payload.
    unsafe {
        mpost_with_block_view(s, h, blk, err, |raw| {
            let mut cur = WireCurC::from_raw(raw, blk.data_len as usize);
            let mut cur_mem = blk.first_member;
            let is_v2 = h.version == SIFT_MPOST_V2_VER;
            let mut ok = true;
            for i in 0..blk.nmembers {
                if i > 0 && !mpost_step_member(&mut cur, &mut cur_mem, p.member_hi) {
                    ok = false;
                    break;
                }
                if !decode_member_grans(&mut cur, is_v2, p.ngranules, None, None) {
                    ok = false;
                    break;
                }
            }
            if ok && (cur.bad || cur.rem() != 0) {
                ok = false;
            }
            if ok && let Some(lm) = last_member_out {
                *lm = cur_mem;
            }
            Ok(ok)
        })
    }
}

unsafe fn mpost_validate_part(
    s: &SiftScopeSectionC,
    h: &SiftMemberPostHdrC,
    nb: u64,
    data_cap: u64,
    p: &SiftMemberPostPartC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if (p.flags & !(SIFT_MPOST_PART_COARSE | SIFT_MPOST_PART_BITMAP)) != 0 || p.pad != 0 {
        return Ok(false);
    }
    if u64::from(p.block_first) + u64::from(p.block_count) > nb {
        return Ok(false);
    }
    if (p.flags & SIFT_MPOST_PART_COARSE) != 0 {
        return Ok(p.block_first == 0
            && p.block_count == 0
            && (p.flags & SIFT_MPOST_PART_BITMAP) == 0
            && p.member_lo <= p.member_hi);
    }
    if p.nmembers == 0 {
        return Ok(p.block_count == 0);
    }
    if p.block_count == 0 || p.ngranules == 0 || p.member_lo > p.member_hi {
        return Ok(false);
    }
    let mut sum_members = 0u64;
    let mut prev_member = 0i64;
    for bi in 0..p.block_count {
        // SAFETY: reads block descriptor.
        let blk = unsafe { mpost_read_block_desc(s, h, u64::from(p.block_first + bi), err)? };
        if if bi == 0 {
            blk.first_member != p.member_lo
        } else {
            blk.first_member <= prev_member
        } {
            return Ok(false);
        }
        let mut last_member = 0i64;
        // SAFETY: validates block payload.
        if !unsafe { mpost_validate_block(s, h, data_cap, p, &blk, Some(&mut last_member), err)? } {
            return Ok(false);
        }
        sum_members += u64::from(blk.nmembers);
        prev_member = last_member;
    }
    Ok(sum_members == u64::from(p.nmembers) && prev_member == p.member_hi)
}

/// FFI entrypoint for `sift_mpost_check`.
///
/// # Safety
/// `s` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_mpost_check(
    s: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, initializes `*ok_out`, borrows `s`.
    let sr = unsafe {
        sift_f2a_phase_visit_mpost_read(1);
        *ok_out = false;
        &*s
    };
    let mut h = SiftMemberPostHdrC::default();
    let mut nb = 0u64;
    // SAFETY: reads header.
    match unsafe { mpost_read_hdr(sr, &mut h, Some(&mut nb), err) } {
        Ok(true) => {}
        Ok(false) => return SiftStatus::Ok,
        Err(st) => return st,
    }
    let data_cap = if (h.flags & SIFT_MPOST_HDR_RDEP) != 0 {
        sr.len - u64::from(h.reserved) - h.data_off
    } else {
        sr.len - h.data_off
    };
    if (h.flags & SIFT_MPOST_HDR_RDEP) != 0 {
        // SAFETY: views section bytes.
        let (owned, raw) = match unsafe {
            crate::f2a_cube_ffi::bytes_view(
                s.cast::<c_void>(),
                sr.len - u64::from(h.reserved),
                u64::from(h.reserved),
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: validates rdep blob.
        let valid = unsafe { sift_f2a_mpost_rdep_validate(raw, u64::from(h.reserved)) };
        // SAFETY: frees view copy.
        unsafe { pfree(owned.cast::<c_void>()) };
        if !valid {
            return SiftStatus::Ok;
        }
    }
    let psz = size_of::<SiftMemberPostPartC>() as u64;
    let mut prev_pid = 0u64;
    for i in 0..h.nparts {
        // SAFETY: reads `SiftMemberPostPartC` from section.
        let p: SiftMemberPostPartC = match unsafe {
            crate::f2a_cube_ffi::read_pod(s.cast::<c_void>(), h.parts_off + u64::from(i) * psz, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if i > 0 && p.part_id <= prev_pid {
            return SiftStatus::Ok;
        }
        // SAFETY: validates part.
        match unsafe { mpost_validate_part(sr, &h, nb, data_cap, &p, err) } {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        prev_pid = p.part_id;
    }
    for i in 0..nb {
        // SAFETY: reads block descriptor.
        let b = match unsafe { mpost_read_block_desc(sr, &h, i, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if b.flags != 0
            || b.nmembers == 0
            || u32::from(b.nmembers) > SIFT_MPOST_BLOCK
            || b.data_off > data_cap
            || u64::from(b.data_len) > data_cap - b.data_off
        {
            return SiftStatus::Ok;
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn mpost_lookup_in_part(
    s: &SiftScopeSectionC,
    h: &SiftMemberPostHdrC,
    data_cap: u64,
    p: &SiftMemberPostPartC,
    member: i64,
    grans: &mut Vec<u32>,
    err: *mut SiftErrBuf,
) -> Result<LookupStatus, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost_read(2) };
    grans.clear();
    if p.block_count == 0 || member < p.member_lo || member > p.member_hi {
        return Ok(LookupStatus::Absent);
    }
    let mut lo = 0u32;
    let mut hi = p.block_count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads block descriptor.
        let blk = unsafe { mpost_read_block_desc(s, h, u64::from(p.block_first + mid), err)? };
        if blk.first_member <= member {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return Ok(LookupStatus::Absent);
    }
    // SAFETY: reads candidate block descriptor.
    let blk = unsafe { mpost_read_block_desc(s, h, u64::from(p.block_first + lo - 1), err)? };
    if blk.flags != 0
        || blk.nmembers == 0
        || u32::from(blk.nmembers) > SIFT_MPOST_BLOCK
        || blk.data_off > data_cap
        || u64::from(blk.data_len) > data_cap - blk.data_off
    {
        return Ok(LookupStatus::Corrupt);
    }
    // SAFETY: views section bytes.
    let (owned, raw) = unsafe {
        crate::f2a_cube_ffi::bytes_view(
            ptr::from_ref(s).cast::<c_void>(),
            h.data_off + blk.data_off,
            u64::from(blk.data_len),
            err,
        )?
    };
    let mut cur = WireCurC::from_raw(raw, blk.data_len as usize);
    let mut cur_mem = blk.first_member;
    let is_v2 = h.version == SIFT_MPOST_V2_VER;
    let mut status = LookupStatus::Absent;
    for i in 0..blk.nmembers {
        if i > 0 && !mpost_step_member(&mut cur, &mut cur_mem, p.member_hi) {
            status = LookupStatus::Corrupt;
            break;
        }
        if cur_mem == member {
            let mut ng = 0u32;
            let ok = decode_member_grans(&mut cur, is_v2, p.ngranules, Some(grans), Some(&mut ng));
            status = if ok && ng > 0 {
                LookupStatus::Found
            } else {
                LookupStatus::Corrupt
            };
            break;
        }
        if cur_mem > member {
            break;
        }
        if !decode_member_grans(&mut cur, is_v2, p.ngranules, None, None) {
            status = LookupStatus::Corrupt;
            break;
        }
    }
    if status == LookupStatus::Absent && cur.bad {
        status = LookupStatus::Corrupt;
    }
    // SAFETY: frees view copy if allocated.
    unsafe { pfree(owned.cast::<c_void>()) };
    Ok(status)
}
