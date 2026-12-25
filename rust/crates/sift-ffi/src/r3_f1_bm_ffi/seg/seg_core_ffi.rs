//! Format 1 column segment core FFI entrypoints (`src/col/f1/seg/seg.c` FFI).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::host_helpers::host_free;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::unit_read::{
    sift_cunit_parse, sift_rs_cunit_keys, sift_rs_cunit_page_offmask,
};
use crate::flip2_f1::{SIFT_SB_PAGES, SiftCUnitViewC};
use crate::flip7_core_root::col_dictcache_api::sift_cdict_retire;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_PAGE_PAYLOAD, SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEG_IMMUTABLE,
};
use crate::r3_f1_bm_ffi::seg::seg_core::{
    SiftSrRangeC, cseg_close_impl, cseg_live_impl, cseg_open_impl, cseg_unit_fill_impl,
    cseg_unit_head_impl, cseg_unit_impl, cseg_unit_view_impl, seg_is_scope, seg_read_impl,
    seg_read_stream_impl, sift_cseg_unit_head_span, sift_r3_dir_copy, sift_r3_dir_read,
    sift_r3_dir_segs, sift_r3_dir_set_nsegs, sift_r3_live_dirty_scan, sift_r3_live_ndead,
    sift_r3_sr_read_ranges, unit_dirty_impl,
};
use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, seg_corrupt, seg_sec_ref};

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `seg_read_stream`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_read_stream(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_stream_impl`.
        unsafe { seg_read_stream_impl(seg, off, len, dst.cast()) }
    })
}

/// FFI entrypoint for `seg_read`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_seg_read(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_read_impl`.
    crate::ffi_guard!(err, { unsafe { seg_read_impl(seg, off, len, dst.cast()) } })
}

/// FFI entrypoint for `sift_cseg_open`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_open(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: opens segment.
        let p = unsafe { cseg_open_impl(index, entry, mcxt)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_close`.
///
/// # Safety
/// `seg` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_close(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_close_impl`.
    crate::ffi_guard!(err, { unsafe { cseg_close_impl(seg) } })
}

/// FFI entrypoint for `sift_cseg_unit`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_impl`.
        let p = unsafe { cseg_unit_impl(seg, u, len)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_unit_head`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_unit_head(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    avail: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_head_impl`.
        let p = unsafe { cseg_unit_head_impl(seg, u, len, avail)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_unit_fill`.
///
/// # Safety
/// `seg` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_unit_fill(
    seg: *mut SiftColSegmentC,
    u: u32,
    off: u32,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_fill_impl`.
    crate::ffi_guard!(err, { unsafe { cseg_unit_fill_impl(seg, u, off, len) } })
}

/// FFI entrypoint for `sift_cseg_unit_plan`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_unit_plan(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *const SiftCUnitViewC,
    want: *const u8,
    next: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg`, `seg.schema`, `v`, `want` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*s.schema).ncols as usize };
        // SAFETY: `v` is valid and properly aligned per caller contract.
        let vr = unsafe { &*v };
        let base =
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
            unsafe { seg_sec_ref(s, SIFT_SEC_POSTINGS).off + (*s.sbdir.add(u as usize)).off };
        let mut ranges: Vec<SiftSrRangeC> = Vec::with_capacity(ncols + 1);
        for col in 0..ncols {
            // SAFETY: `vr.chunk_len.add` is valid and within bounds per caller contract.
            let clen = unsafe { *vr.chunk_len.add(col) };
            // SAFETY: `want.add` is valid and within bounds per caller contract.
            if unsafe { *want.add(col) } != 0 && clen > 0 {
                // SAFETY: `vr.chunk_off.add` is valid and within bounds per caller contract.
                let coff = unsafe { *vr.chunk_off.add(col) };
                ranges.push(SiftSrRangeC {
                    off: base + u64::from(coff),
                    len: u64::from(clen),
                });
            }
        }
        if next != u32::MAX {
            let mut h = SiftSrRangeC::default();
            // SAFETY: computes head span of `next`.
            unsafe { sift_cseg_unit_head_span(seg, next, &mut h.off, &mut h.len) };
            ranges.push(h);
        }
        ranges.sort_unstable_by_key(|r| r.off);
        let mut reads = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: executes combined prefetch/read plan.
            unsafe {
                sift_r3_sr_read_ranges(seg, ranges.as_ptr(), ranges.len() as c_int, &mut reads, eb)
            }
        })?;
        // SAFETY: `out` is valid.
        unsafe { *out = reads };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_unit_view`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_unit_view(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *mut SiftCUnitViewC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_view_impl`.
        let ok = unsafe { cseg_unit_view_impl(seg, u, v)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = ok };
        Ok(())
    })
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
    for i in 0..n {
        // SAFETY: `i < n`.
        let e = unsafe { &*segs_ptr.add(i) };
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
pub unsafe extern "C" fn sift_col_dir_family(snap: *mut c_void, scope: bool) {
    let mut nsegs: c_int = 0;
    // SAFETY: filters `snap->segs` in place.
    let segs_ptr = unsafe { sift_r3_dir_segs(snap, &mut nsegs) };
    let mut out = 0usize;
    for i in 0..(nsegs.max(0) as usize) {
        // SAFETY: `i < nsegs`.
        let e = unsafe { *segs_ptr.add(i) };
        if seg_is_scope(&e) == scope {
            // SAFETY: `segs_ptr.add` is valid and within bounds per caller contract.
            unsafe { *segs_ptr.add(out) = e };
            out += 1;
        }
    }
    // SAFETY: updates `snap->nsegs`.
    unsafe { sift_r3_dir_set_nsegs(snap, out as c_int) };
}

/// FFI entrypoint for `sift_col_dir_read` / `_segs` / `_range`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dir_read(
    index: *mut c_void,
    kind: c_int,
    scope: bool,
    keys: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut snap: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: reads directory snapshot via PG store hook.
            unsafe { sift_r3_dir_read(index, kind, keys, &mut snap, eb) }
        })?;
        if kind != 2 {
            // SAFETY: retires stale dictionary cache entries for full reads.
            unsafe { sift_cdict_retire(index, snap) };
        }
        // SAFETY: filters family.
        unsafe { sift_col_dir_family(snap, scope) };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = snap };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_dir_read_families`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dir_read_families(
    index: *mut c_void,
    entity: *mut *mut c_void,
    scope: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut ent: *mut c_void = ptr::null_mut();
        let mut scp: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: reads segments snapshot and copies for scope family.
            unsafe { sift_r3_dir_read(index, 1, ptr::null(), &mut ent, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cdict_retire`.
        unsafe { sift_cdict_retire(index, ent) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_dir_copy`.
        crate::guard::host_try(|eb| unsafe { sift_r3_dir_copy(ent, &mut scp, eb) })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_col_dir_family`.
        unsafe {
            sift_col_dir_family(ent, false);
            sift_col_dir_family(scp, true);
            *entity = ent;
            *scope = scp;
        }
        Ok(())
    })
}

/// FFI entrypoint for `unit_dirty` and `sift_cseg_dirty`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_unit_dirty(
    seg: *mut SiftColSegmentC,
    u: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `unit_dirty_impl`.
        let d = unsafe { unit_dirty_impl(seg, u)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = d };
        Ok(())
    })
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
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let s = unsafe { &*seg };
        if u64::from(first) + u64::from(n) > u64::from(s.nsb) {
            return Err(seg_corrupt(format!(
                "Units {first} to {} of {} are not units of this segment.",
                first + n,
                s.nsb
            )));
        }
        // SAFETY: `s.hdr` is valid and non-null per caller contract.
        let sb_lo = unsafe { (*s.hdr).sb_lo };
        for u in first..(first + n) {
            // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
            if unsafe { (*s.sbdir.add(u as usize)).id } < sb_lo {
                return Err(seg_corrupt(format!(
                    "Unit {u} of {} (SB {}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
                    s.nsb,
                    // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
                    unsafe { (*s.sbdir.add(u as usize)).id }
                )));
            }
        }
        let mut any = false;
        crate::guard::host_try(|eb| {
            // SAFETY: scans LIVE pages with one shared buffer handle.
            unsafe { sift_r3_live_dirty_scan(seg, first, n, ptr::null_mut(), &mut any, eb) }
        })?;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = any };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dirty_units`.
///
/// # Safety
/// `seg`, `bits`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cseg_dirty_units(
    seg: *mut SiftColSegmentC,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.hdr` is valid and non-null per caller contract.
        let sb_lo = unsafe { (*s.hdr).sb_lo };
        for u in 0..s.nsb {
            // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
            if unsafe { (*s.sbdir.add(u as usize)).id } < sb_lo {
                return Err(seg_corrupt(format!(
                    "Unit {u} of {} (SB {}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
                    s.nsb,
                    // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
                    unsafe { (*s.sbdir.add(u as usize)).id }
                )));
            }
        }
        let mut any = false;
        // SAFETY: populates `bits` with dirty bitmap across LIVE pages.
        crate::guard::host_try(|eb| unsafe {
            sift_r3_live_dirty_scan(seg, 0, s.nsb, bits, &mut any, eb)
        })
    })
}

/// FFI entrypoint for `sift_cseg_live`.
///
/// # Safety
/// `seg`, `bits`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_live(
    seg: *mut SiftColSegmentC,
    u: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_live_impl`.
    crate::ffi_guard!(err, { unsafe { cseg_live_impl(seg, u, bits) } })
}

/// FFI entrypoint for `sift_cseg_live_rows`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_live_rows(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `seg.hdr` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.hdr` is valid and non-null per caller contract.
        let ndocs = unsafe { (*s.hdr).ndocs };
        let live = if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            ndocs
        } else {
            let mut ndead = 0u64;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_live_ndead`.
            crate::guard::host_try(|eb| unsafe { sift_r3_live_ndead(seg, &mut ndead, eb) })?;
            ndocs - ndead
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = live };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_page_rows`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_page_rows(
    seg: *mut SiftColSegmentC,
    u: u32,
    blk: u32,
    first: *mut u32,
    offmask: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: zero-initialized `SiftCUnitViewC`.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_view_impl`.
        if !unsafe { cseg_unit_view_impl(seg, u, &mut v)? } {
            // SAFETY: `seg` is valid and non-null per caller contract.
            let id = unsafe { (*(*seg).sbdir.add(u as usize)).id };
            return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
        }
        let pg = blk % (SIFT_SB_PAGES as u32);
        let mut found = false;
        for p in 0..v.npages {
            if u32::from(v.page[p as usize]) == pg {
                // SAFETY: `first` and `offmask` are valid.
                unsafe { *first = *v.rowstart.add(p as usize) };
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cunit_page_offmask`.
                    unsafe { sift_rs_cunit_page_offmask(&v, p, offmask, eb) }
                })?;
                found = true;
                break;
            }
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = found };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_unit_keys`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_unit_keys(
    seg: *mut SiftColSegmentC,
    u: u32,
    keys: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut len = 0u32;
        // SAFETY: reads full unit.
        let rec = unsafe { cseg_unit_impl(seg, u, &mut len)? };
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: `seg` is valid and non-null per caller contract.
        let r = unsafe { &*(*seg).sbdir.add(u as usize) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cunit_parse`.
        if !unsafe { sift_cunit_parse(rec, len, (*seg).schema, &mut v) } || v.nrows != r.nrows {
            return Err(seg_corrupt(format!(
                "Unit {u} (SB {}) does not parse.",
                r.id
            )));
        }
        // SAFETY: decodes unit keys.
        crate::guard::host_try(|eb| unsafe { sift_rs_cunit_keys(&v, r.id, keys, eb) })?;
        let _ = (host_free, SIFT_PAGE_PAYLOAD);
        Ok(())
    })
}
