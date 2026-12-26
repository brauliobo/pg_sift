//! Live C-ABI cutover replacing `src/col/granule/part/join.c`.

pub(crate) mod exports;
pub(crate) use self::exports::sift_r3_part_write_joined;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::base::{CGranuleDesc, CPartBuf, CPartDesc};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{
    corrupt_err, err_from_buf, scope_alloc, scope_free, status_from_eb,
};
use crate::f2::storage::granule::part::write::{
    part_add_tstride_section_impl, sift_part_add_section,
};
use crate::f2::storage::granule::part::write_abi::*;
use crate::f2::storage::granule::part::{
    CTStrideHeader, CTimeStride, gd_data_len, gd_nrows, part_flags, part_ncols, part_ngranules,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use crate::f2::storage::part::base::read::sift_part_section;

#[repr(C)]
struct JoinFill {
    rel: *mut c_void,
    src: *const *mut c_void,
    first: *const u32,
    dir: *const CGranuleDesc,
    ng: u32,
    at: u32,
    part_idx: c_int,
    rec: *mut c_char,
    held_max: u64,
}

#[inline]
pub(crate) fn inline_sec_bytes(secs: &[CSecInput], nsec: usize) -> u64 {
    let mut b = 0u64;
    for s in &secs[..nsec] {
        if s.tag != SEC_GRANULES && s.tag != SEC_DICTS {
            b += s.len;
        }
    }
    b
}

fn read_sec(
    rel: *mut c_void,
    p: *const c_void,
    tag: u16,
    len: &mut u64,
) -> Result<*mut c_void, SiftError> {
    let mut out = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_gpw_part_read_section_try(rel, p, tag, len, &mut out, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(out)
}

fn join_section(
    rel: *mut c_void,
    p: *const c_void,
    tag: u16,
    need: u64,
) -> Result<*mut c_void, SiftError> {
    let mut len = 0u64;
    let sec = read_sec(rel, p, tag, &mut len)?;
    if sec.is_null() || len < need {
        return Err(corrupt_err(format!(
            "Section 0x{tag:04x} of the part lacks the {need} bytes a join of parts copies."
        )));
    }
    Ok(sec)
}

fn join_tstride(rel: *mut c_void, p: *const c_void) -> Result<*const c_char, SiftError> {
    let mut len = 0u64;
    let pts = read_sec(rel, p, SEC_GRANULE_TSTRIDE, &mut len)?.cast::<c_char>();
    if pts.is_null() {
        return Err(corrupt_err(
            "The part lacks the time stride index a join of parts copies.",
        ));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let wrong = unsafe { sift_r3_gpw_tstride_check(pts, len, part_ngranules(p)) };
    if !wrong.is_null() {
        // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
        let msg = unsafe { CStr::from_ptr(wrong) }.to_string_lossy();
        return Err(corrupt_err(format!(
            "The time stride index of the part does not hold its granules: {msg}."
        )));
    }
    Ok(pts)
}

fn joined_built(sdesc: *const CPartDesc, n: c_int, level: u16) -> u32 {
    if level >= 2 {
        return SIFT_PART_FLAG_BUILT;
    }
    let mut all = level > 0;
    for i in 0..n as usize {
        if !all {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        all = (pdesc_flags(unsafe { sdesc.add(i) }) as u32 & SIFT_PART_FLAG_BUILT) != 0;
    }
    if all { SIFT_PART_FLAG_BUILT } else { 0 }
}

fn joined_time_bounds(
    sdesc: *const CPartDesc,
    n: c_int,
    tmin: &mut [i64; SIFT_MANIFEST_TIME_COLS],
    tmax: &mut [i64; SIFT_MANIFEST_TIME_COLS],
) -> u32 {
    let mut flags =
        (pdesc_flags(sdesc) as u32) & (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD);
    for s in 0..SIFT_MANIFEST_TIME_COLS {
        let has = if s == 0 {
            SIFT_PART_FLAG_HAS_TIME0
        } else {
            SIFT_PART_FLAG_HAS_TIME1
        };
        let mut all = true;
        tmin[s] = i64::MAX;
        tmax[s] = i64::MIN;
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let d = unsafe { sdesc.add(i) };
            all &= (pdesc_flags(d) as u32 & has) != 0;
            tmin[s] = tmin[s].min(pdesc_time_min(d)[s]);
            tmax[s] = tmax[s].max(pdesc_time_max(d)[s]);
        }
        if all {
            flags |= has;
        } else {
            tmin[s] = 0;
            tmax[s] = 0;
        }
    }
    flags
}

fn any_tid_hash(src: *const *mut c_void, n: c_int) -> bool {
    for i in 0..n as usize {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_part_section(*src.add(i), SEC_TID_HASH) }.is_null() {
            return true;
        }
    }
    false
}

fn join_tid_hash(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    first: *const u32,
    dir: *const CGranuleDesc,
    ng: u32,
    nrows: u64,
    len: &mut u64,
) -> Result<*mut c_char, SiftError> {
    let mut b = unsafe { core::mem::zeroed::<CTidHashBuild>() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_gpw_tid_hash_begin_try(&mut b, nrows, ng, len, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { *src.add(i) };
        let mut pdir = ptr::null_mut();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_gpw_part_granule_dir_try(rel, p, &mut pdir, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let png = part_ngranules(p);
        for g in 0..png {
            let mut tids = ptr::null_mut();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_gpw_part_read_tids_try(rel, p, pdir, g, &mut tids, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let nr = gd_nrows(unsafe { dir.add((*first.add(i) + g) as usize) });
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_gpw_tid_hash_add_try(&mut b, tids, nr, &mut eb) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(tids.cast()) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(pdir.cast()) };
    }
    let mut out = ptr::null_mut();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_gpw_tid_hash_end_try(&mut b, dir, ng, &mut out, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(out)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_r3_parts_joinable(
    rel: *mut c_void,
    src: *const *mut c_void,
    n: c_int,
    freeze: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        const SHARED_SECTIONS: [u16; 2] = [SEC_SCHEMA, SEC_DICTS];
        const NEVER: [u16; 9] = [
            SEC_VERS,
            SEC_PREAGG_SUPER,
            SEC_PREAGG_ROLLUP,
            SEC_PREAGG_EXCEPT,
            SEC_SETS,
            SEC_HLL,
            SEC_KTAB,
            SEC_RUNS,
            SEC_ROW_PACK,
        ];
        let mut base = [ptr::null_mut::<c_void>(); 2];
        let mut blen = [0u64; 2];
        let mut ok = true;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s0 = unsafe { *src };
        if n > 1 {
            for t in 0..SHARED_SECTIONS.len() {
                base[t] = read_sec(rel, s0, SHARED_SECTIONS[t], &mut blen[t])?;
            }
        }
        for i in 0..n as usize {
            if !ok {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let si = unsafe { *src.add(i) };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let s0_ts = !unsafe { sift_part_section(s0, SEC_GRANULE_TSTRIDE) }.is_null();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let si_ts = !unsafe { sift_part_section(si, SEC_GRANULE_TSTRIDE) }.is_null();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let s0_pa = !unsafe { sift_part_section(s0, SEC_PREAGG) }.is_null();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let si_pa = !unsafe { sift_part_section(si, SEC_PREAGG) }.is_null();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let s0_kll = !unsafe { sift_part_section(s0, SEC_KLL) }.is_null();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let si_kll = !unsafe { sift_part_section(si, SEC_KLL) }.is_null();
            if part_ncols(si) != part_ncols(s0)
                || (!freeze && (part_flags(si) & SIFT_PART_FLAG_UNFROZEN) != 0)
                || si_ts != s0_ts
                || si_pa != s0_pa
                || si_kll != s0_kll
            {
                ok = false;
            }
            for &tag in &NEVER {
                if !ok {
                    break;
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                ok = unsafe { sift_part_section(si, tag) }.is_null();
            }
            if ok && i > 0 {
                for t in 0..SHARED_SECTIONS.len() {
                    if !ok {
                        break;
                    }
                    let mut b = 0u64;
                    let y = read_sec(rel, si, SHARED_SECTIONS[t], &mut b)?;
                    ok = base[t].is_null() == y.is_null()
                        && blen[t] == b
                        && (y.is_null()
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            || unsafe {
                                core::slice::from_raw_parts(base[t].cast::<u8>(), b as usize)
                                    == core::slice::from_raw_parts(y.cast::<u8>(), b as usize)
                            });
                    if !y.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { scope_free(y) };
                    }
                }
            }
        }
        for p in base {
            if !p.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(p) };
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_join_fill(
    arg: *mut c_void,
    mut off: u64,
    mut n: u64,
    mut out: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let f = unsafe { &mut *arg.cast::<JoinFill>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if off < unsafe { *gd_data_off_mut(f.dir.add(f.at as usize).cast_mut()) } {
            if !f.rec.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(f.rec.cast()) };
            }
            f.rec = ptr::null_mut();
            f.at = 0;
            f.part_idx = 0;
        }
        let mut eb = SiftErrBuf::zeroed();
        while n > 0 {
            while f.at + 1 < f.ng {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let d_at = unsafe { f.dir.add(f.at as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let end_at = unsafe { *gd_data_off_mut(d_at.cast_mut()) }
                    + typealign8(gd_data_len(d_at) as u64);
                if end_at <= off {
                    f.at += 1;
                    if !f.rec.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { scope_free(f.rec.cast()) };
                        f.rec = ptr::null_mut();
                    }
                } else {
                    break;
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let d_at = unsafe { f.dir.add(f.at as usize) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let doff = unsafe { *gd_data_off_mut(d_at.cast_mut()) };
            let dlen = gd_data_len(d_at) as u64;
            let end = doff + typealign8(dlen);
            let take = n.min(end - off);
            if off < doff + dlen {
                let in_rec = off - doff;
                let real = take.min(dlen - in_rec);
                if f.rec.is_null() {
                    let mut gd = CGranuleDesc::default();
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    while unsafe { *f.first.add(f.part_idx as usize + 1) } <= f.at {
                        f.part_idx += 1;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rc = unsafe {
                        sift_r3_gpw_part_read_granule_try(
                            f.rel,
                            *f.src.add(f.part_idx as usize),
                            f.at - *f.first.add(f.part_idx as usize),
                            &mut gd,
                            &mut f.rec,
                            &mut eb,
                        )
                    };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                    f.held_max = f.held_max.max(gd_data_len(&gd) as u64);
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        f.rec.add(in_rec as usize).cast::<u8>(),
                        out.cast::<u8>(),
                        real as usize,
                    );
                    ptr::write_bytes(
                        out.add(real as usize).cast::<u8>(),
                        0,
                        (take - real) as usize,
                    );
                }
            } else {
                // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                unsafe { ptr::write_bytes(out.cast::<u8>(), 0, take as usize) };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            out = unsafe { out.add(take as usize) };
            off += take;
            n -= take;
        }
        Ok(())
    })
}
