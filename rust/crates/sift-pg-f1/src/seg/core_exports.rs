//! Format 1 column segment core FFI entrypoints (`src/col/f1/seg/seg.c` FFI).

use crate::common::host_out;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::abi::bm::{SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEG_IMMUTABLE};
use crate::bm25::SiftSegEntry;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_keys, sift_rs_cunit_page_offmask};
use crate::core::{SIFT_SB_PAGES, SiftCUnitViewC};
use crate::host::sift_cdict_retire;
use crate::seg::core::SiftSrRangeC;
use crate::seg::core::cseg_close_impl;
use crate::seg::core::cseg_live_impl;
use crate::seg::core::cseg_open_impl;
use crate::seg::core::cseg_unit_fill_impl;
use crate::seg::core::cseg_unit_head_impl;
use crate::seg::core::cseg_unit_impl;
use crate::seg::core::cseg_unit_view_impl;
use crate::seg::core::seg_is_scope;
use crate::seg::core::seg_read_impl;
use crate::seg::core::seg_read_stream_impl;
use crate::seg::core::sift_cseg_unit_head_span;
use crate::seg::core::sift_r3_dir_copy;
use crate::seg::core::sift_r3_dir_read;
use crate::seg::core::sift_r3_dir_segs;
use crate::seg::core::sift_r3_dir_set_nsegs;
use crate::seg::core::sift_r3_live_dirty_scan;
use crate::seg::core::sift_r3_live_ndead;
use crate::seg::core::sift_r3_sr_read_ranges;
use crate::seg::core::unit_dirty_impl;
use crate::seg::{SiftColSegmentC, seg_corrupt, seg_sec_ref};

/* ---------- FFI entrypoints ---------- */

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_seg_read_stream(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_stream_impl`.
    unsafe { seg_read_stream_impl(seg, off, len, dst.cast()) }
}

/// FFI entrypoint for `seg_read`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_seg_read(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
    unsafe { seg_read_impl(seg, off, len, dst.cast()) }
}

/// FFI entrypoint for `sift_cseg_open`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: opens segment.
            let p = unsafe { cseg_open_impl(index, entry, mcxt)? };
            // SAFETY: `out` is valid.
            unsafe { *out = p };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// FFI entrypoint for `sift_cseg_close`.
///
/// # Safety
/// `seg` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cseg_close(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
    {
        let _f = || unsafe { cseg_close_impl(seg) };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// FFI entrypoint for `sift_cseg_unit`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_cseg_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_impl`.
            let p = unsafe { cseg_unit_impl(seg, u, len)? };
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = p };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_cseg_unit_head(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    avail: *mut u32,
    out: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_head_impl`.
    let p = unsafe { cseg_unit_head_impl(seg, u, len, avail)? };
    // SAFETY: `out` is valid and within bounds per caller contract.
    unsafe { *out = p };
    Ok(())
}

/// FFI entrypoint for `sift_cseg_unit_fill`.
///
/// # Safety
/// `seg` and `err` must be valid.
pub unsafe fn sift_rs_cseg_unit_fill(
    seg: *mut SiftColSegmentC,
    u: u32,
    off: u32,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_fill_impl`.
    {
        let _f = || unsafe { cseg_unit_fill_impl(seg, u, off, len) };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_cseg_unit_plan(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *const SiftCUnitViewC,
    want: *const u8,
    next: u32,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let (ncols, vr) = ((*s.schema).ncols as usize, &*v);
        let base = seg_sec_ref(s, SIFT_SEC_POSTINGS).off + (*s.sbdir.add(u as usize)).off;
        let mut ranges: Vec<SiftSrRangeC> = Vec::with_capacity(ncols + 1);
        for (col, &clen) in sift_pg_base::guard::opt_slice(vr.chunk_len, ncols)
            .iter()
            .enumerate()
        {
            if *want.add(col) != 0 && clen > 0 {
                let coff = *vr.chunk_off.add(col);
                ranges.push(SiftSrRangeC {
                    off: base + u64::from(coff),
                    len: u64::from(clen),
                });
            }
        }
        if next != u32::MAX {
            let mut h = SiftSrRangeC::default();
            sift_cseg_unit_head_span(seg, next, &mut h.off, &mut h.len);
            ranges.push(h);
        }
        ranges.sort_unstable_by_key(|r| r.off);
        let reads = host_out(0u64, |output, err| {
            sift_r3_sr_read_ranges(seg, ranges.as_ptr(), ranges.len() as c_int, output, err)
        })?;
        *out = reads;
        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_unit_view`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_unit_view(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *mut SiftCUnitViewC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_view_impl`.
            let ok = unsafe { cseg_unit_view_impl(seg, u, v)? };
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = ok };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Pure C-ABI export for `sift_cseg_dir_units`.
///
/// # Safety
/// `dir` must be a valid `SiftDirSnapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_dir_units(dir: *const c_void) -> u64 {
    let mut nsegs: c_int = 0;
    // SAFETY: accesses `dir->segs` and `dir->nsegs`.
    let segs_ptr = unsafe { sift_r3_dir_segs(dir, &mut nsegs) };
    let n = nsegs.max(0) as usize;
    let mut imm: Vec<(u32, u32)> = Vec::with_capacity(n);
    for e in unsafe { sift_pg_base::guard::opt_slice(segs_ptr, n) } {
        if e.kind == SIFT_SEG_IMMUTABLE {
            imm.push((e.sb_lo, e.sb_hi));
        }
    }
    imm.sort_unstable_by_key(|&(lo, _)| lo);
    let mut units = 0u64;
    let mut end = 0u64;
    for (sb_lo, sb_hi) in imm {
        let lo = u64::from(sb_lo).max(end);
        let hi = u64::from(sb_hi) + 1;
        if hi > lo {
            units += hi - lo;
            end = hi;
        }
    }
    units
}

/// Pure C-ABI export for `sift_col_dir_family`.
///
/// # Safety
/// `snap` must be a valid `SiftDirSnapshot`.
pub unsafe fn sift_col_dir_family(snap: *mut c_void, scope: bool) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut nsegs: c_int = 0;
        let segs_ptr = sift_r3_dir_segs(snap, &mut nsegs);
        let mut out = 0usize;
        for i in 0..(nsegs.max(0) as usize) {
            let e = *segs_ptr.add(i);
            if seg_is_scope(&e) == scope {
                *segs_ptr.add(out) = e;
                out += 1;
            }
        }
        sift_r3_dir_set_nsegs(snap, out as c_int);
    }
}

/// FFI entrypoint for `sift_col_dir_read` / `_segs` / `_range`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_dir_read(
    index: *mut HostRel,
    kind: c_int,
    scope: bool,
    keys: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let snap: *mut c_void = host_out(ptr::null_mut(), |output, err| {
                    sift_r3_dir_read(index, kind, keys, output, err)
                })?;
                if kind != 2 {
                    sift_cdict_retire(index.cast(), snap.cast());
                }
                sift_col_dir_family(snap, scope);
                *out = snap;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_dir_read_families(
    index: *mut HostRel,
    entity: *mut *mut c_void,
    scope: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut scp = ptr::null_mut();
        let ent = host_out(ptr::null_mut(), |ent, eb| {
            sift_r3_dir_read(index, 1, ptr::null(), ent, eb)
        })?;
        sift_cdict_retire(index.cast(), ent.cast());
        host_result!(sift_r3_dir_copy(ent, &mut scp))?;

        sift_col_dir_family(ent, false);
        sift_col_dir_family(scp, true);
        *entity = ent;
        *scope = scp;

        Ok(())
    }
}

/// FFI entrypoint for `unit_dirty` and `sift_cseg_dirty`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
pub unsafe fn sift_rs_unit_dirty(
    seg: *mut SiftColSegmentC,
    u: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `unit_dirty_impl`.
    let d = unsafe { unit_dirty_impl(seg, u)? };
    // SAFETY: `out` is valid and within bounds per caller contract.
    unsafe { *out = d };
    Ok(())
}

/// FFI entrypoint for `sift_cseg_dirty_any`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dirty_any(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let s = &*seg;
                if u64::from(first) + u64::from(n) > u64::from(s.nsb) {
                    return Err(seg_corrupt(format!(
                        "Units {first} to {} of {} are not units of this segment.",
                        first + n,
                        s.nsb
                    )));
                }
                let sb_lo = (*s.hdr).sb_lo;
                for u in first..(first + n) {
                    if (*s.sbdir.add(u as usize)).id < sb_lo {
                        return Err(seg_corrupt(format!(
                            "Unit {u} of {} (SB {}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
                            s.nsb,
                            (*s.sbdir.add(u as usize)).id
                        )));
                    }
                }
                let any = host_out(false, |output, err| {
                    sift_r3_live_dirty_scan(seg, first, n, ptr::null_mut(), output, err)
                })?;
                *out = any;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// FFI entrypoint for `sift_cseg_dirty_units`.
///
/// # Safety
/// `seg`, `bits`, and `err` must be valid.
pub unsafe fn sift_rs_cseg_dirty_units(
    seg: *mut SiftColSegmentC,
    bits: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let sb_lo = (*s.hdr).sb_lo;
        for u in 0..s.nsb {
            if (*s.sbdir.add(u as usize)).id < sb_lo {
                return Err(seg_corrupt(format!(
                    "Unit {u} of {} (SB {}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
                    s.nsb,
                    (*s.sbdir.add(u as usize)).id
                )));
            }
        }
        let mut any = false;
        host_result!(sift_r3_live_dirty_scan(seg, 0, s.nsb, bits, &mut any))
    }
}

/// FFI entrypoint for `sift_cseg_live`.
///
/// # Safety
/// `seg`, `bits`, and `err` must be valid.
pub unsafe fn sift_rs_cseg_live(
    seg: *mut SiftColSegmentC,
    u: u32,
    bits: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_live_impl`.
    unsafe { cseg_live_impl(seg, u, bits) }
}

/// # Safety
/// `seg`, `out` must be valid.
pub unsafe fn sift_rs_cseg_live_rows(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the caller supplies a live segment and writable output.
    unsafe { *out = cseg_live_rows(seg)? };
    Ok(())
}

pub(crate) unsafe fn cseg_live_rows(
    seg: *mut SiftColSegmentC,
) -> Result<u64, sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let ndocs = (*s.hdr).ndocs;
        let live = if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            ndocs
        } else {
            let ndead = sift_r3_live_ndead(seg)?;
            ndocs - ndead
        };
        Ok(live)
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_page_rows(
    seg: *mut SiftColSegmentC,
    u: u32,
    blk: u32,
    first: *mut u32,
    offmask: *mut u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut v: SiftCUnitViewC = core::mem::zeroed();
        if !cseg_unit_view_impl(seg, u, &mut v)? {
            let id = (*(*seg).sbdir.add(u as usize)).id;
            return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
        }
        let pg = blk % (SIFT_SB_PAGES as u32);
        let mut found = false;
        for p in 0..v.npages {
            if u32::from(v.page[p as usize]) == pg {
                *first = *v.rowstart.add(p as usize);
                host_result!(sift_rs_cunit_page_offmask(&v, p, offmask))?;
                found = true;
                break;
            }
        }
        *out = found;
        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cseg_unit_keys(
    seg: *mut SiftColSegmentC,
    u: u32,
    keys: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut len = 0u32;
        let rec = cseg_unit_impl(seg, u, &mut len)?;
        let mut v: SiftCUnitViewC = core::mem::zeroed();
        let r = &*(*seg).sbdir.add(u as usize);
        if !sift_cunit_parse(rec, len, (*seg).schema, &mut v) || v.nrows != r.nrows {
            return Err(seg_corrupt(format!(
                "Unit {u} (SB {}) does not parse.",
                r.id
            )));
        }
        host_result!(sift_rs_cunit_keys(&v, r.id, keys))?;
        Ok(())
    }
}
