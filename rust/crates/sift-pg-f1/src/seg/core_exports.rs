//! Segment core accessors on `Segment` and C-ABI entrypoints.
use crate::abi::bm::{SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEG_IMMUTABLE};
use crate::bm25::SiftSegEntry;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_keys, sift_rs_cunit_page_offmask};
use crate::core::{SIFT_SB_PAGES, SiftCUnitViewC};
use crate::host::sift_cdict_retire;
use crate::seg::core::{
    SiftSrRangeC, cseg_close_impl, cseg_open_impl, cseg_unit, cseg_unit_view, seg_is_scope, sift_r3_dir_copy,
    sift_r3_dir_read, sift_r3_dir_segs, sift_r3_dir_set_nsegs, sift_r3_live_dirty_scan, sift_r3_live_ndead,
    sift_r3_sr_read_ranges, unit_head_span,
};
use crate::seg::segment::Segment;
use crate::seg::{SiftColSegmentC, seg_corrupt};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
/* ---------- FFI entrypoints ---------- */
pub unsafe extern "C" fn sift_rs_cseg_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let p = cseg_open_impl(index, entry, mcxt)?;
            *out = p;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_cseg_close(seg: *mut SiftColSegmentC, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let _f = || cseg_close_impl(seg);
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub(crate) fn cseg_unit_plan(
    seg: Segment<'_>,
    u: u32,
    v: &SiftCUnitViewC,
    want: &[u8],
    next: u32,
) -> Result<u64, SiftError> {
    let ncols = seg.columns().len();
    let base = seg.section(SIFT_SEC_POSTINGS).off + seg.units()[u as usize].off;
    let mut ranges: Vec<SiftSrRangeC> = Vec::with_capacity(ncols + 1);
    // SAFETY: `v.chunk_off` and `v.chunk_len` hold `ncols` entries for a parsed unit view.
    let (coff_sl, clen_sl) = unsafe { (opt_slice(v.chunk_off, ncols), opt_slice(v.chunk_len, ncols)) };
    for (col, &clen) in clen_sl.iter().enumerate() {
        if want[col] != 0 && clen > 0 {
            ranges.push(SiftSrRangeC { off: base + u64::from(coff_sl[col]), len: u64::from(clen) });
        }
    }
    if next != u32::MAX {
        let (off, len) = unit_head_span(seg, next);
        ranges.push(SiftSrRangeC { off, len });
    }
    sift_host::sort::sort_unstable_by_key(&mut ranges[..], |r| r.off);
    // SAFETY: `seg` is an open segment and `ranges` is valid.
    unsafe { sift_r3_sr_read_ranges(seg.as_ptr(), ranges.as_ptr(), ranges.len() as c_int) }
}
pub unsafe extern "C" fn sift_rs_cseg_unit_view(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *mut SiftCUnitViewC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let ok = cseg_unit_view(Segment::from_raw(seg), u, &mut *v)?;
            *out = ok;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_cseg_dir_units(dir: *const SiftDirSnapshot) -> u64 {
    let mut nsegs: c_int = 0;
    let segs_ptr = unsafe { sift_r3_dir_segs(dir.cast(), &mut nsegs) };
    let n = nsegs.max(0) as usize;
    let mut imm: Vec<(u32, u32)> = Vec::with_capacity(n);
    for e in unsafe { sift_pg_base::guard::opt_slice(segs_ptr, n) } {
        if e.kind == SIFT_SEG_IMMUTABLE {
            imm.push((e.sb_lo, e.sb_hi));
        }
    }
    sift_host::sort::sort_unstable_by_key(&mut imm[..], |&(lo, _)| lo);
    let (mut units, mut end) = (0u64, 0u64);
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
pub unsafe fn sift_col_dir_family(snap: *mut sift_abi::HostSnap, scope: bool) {
    unsafe {
        let mut nsegs: c_int = 0;
        let segs_ptr = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let segs_sl = opt_slice_mut(segs_ptr, nsegs.max(0) as usize);
        let out = sift_pg_base::guard::retain_prefix(segs_sl, |e| seg_is_scope(e) == scope);
        sift_r3_dir_set_nsegs(snap.cast(), out as c_int);
    }
}
pub unsafe fn sift_rs_col_dir_read(
    index: *mut HostRel,
    kind: c_int,
    scope: bool,
    keys: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let snap = sift_r3_dir_read(index, kind, keys)?;
            if kind != 2 {
                sift_cdict_retire(index.cast(), snap.cast());
            }
            sift_col_dir_family(snap.cast(), scope);
            *out = snap;
            Ok(())
        };
        sift_pg_base::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_col_dir_read_families(
    index: *mut HostRel,
    entity: *mut *mut c_void,
    scope: *mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let ent = sift_r3_dir_read(index, 1, ptr::null())?;
        sift_cdict_retire(index.cast(), ent.cast());
        let scp = sift_r3_dir_copy(ent.cast())?;
        sift_col_dir_family(ent.cast(), false);
        sift_col_dir_family(scp.cast(), true);
        *entity = ent;
        *scope = scp;
        Ok(())
    }
}
pub(crate) fn cseg_dirty_any(seg: Segment<'_>, first: u32, n: u32) -> Result<bool, SiftError> {
    if u64::from(first) + u64::from(n) > u64::from(seg.nsb) {
        return Err(seg_corrupt(format!(
            "Units {first} to {} of {} are not units of this segment.",
            first + n,
            seg.nsb
        )));
    }
    let sb_lo = seg.header().sb_lo;
    let sbdir = seg.units();
    for u in first..(first + n) {
        let id = sbdir[u as usize].id;
        if id < sb_lo {
            return Err(seg_corrupt(format!(
                "Unit {u} of {} (SB {id}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
                seg.nsb,
            )));
        }
    }
    // SAFETY: `seg` is an open segment and `first..first+n` is in bounds.
    unsafe { sift_r3_live_dirty_scan(seg.as_ptr(), first, n, ptr::null_mut()) }
}
pub(crate) fn cseg_dirty_units(seg: Segment<'_>, bits: &mut [u64]) -> Result<(), SiftError> {
    let sb_lo = seg.header().sb_lo;
    for (u, r) in seg.units().iter().enumerate() {
        if r.id < sb_lo {
            return Err(seg_corrupt(format!(
                "Unit {u} of {} (SB {}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
                seg.nsb, r.id
            )));
        }
    }
    // SAFETY: `seg` is an open segment and `bits` holds at least `seg.nsb` bits.
    let _ = unsafe { sift_r3_live_dirty_scan(seg.as_ptr(), 0, seg.nsb, bits.as_mut_ptr())? };
    Ok(())
}
pub(crate) fn live_rows(seg: Segment<'_>) -> Result<u64, SiftError> {
    let ndocs = seg.header().ndocs;
    if (seg.entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(ndocs);
    }
    // SAFETY: `seg` is an open segment.
    let ndead = sift_r3_live_ndead(seg)?;
    Ok(ndocs - ndead)
}
pub(crate) fn page_rows(
    seg: Segment<'_>,
    u: u32,
    blk: u32,
) -> Result<Option<(u32, [u64; SIFT_OFFMASK_WORDS])>, SiftError> {
    let mut v = SiftCUnitViewC::default();
    if !cseg_unit_view(seg, u, &mut v)? {
        let id = seg.units()[u as usize].id;
        return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
    }
    let pg = blk % (SIFT_SB_PAGES as u32);
    // SAFETY: `v.rowstart` holds `v.npages + 1` entries for a parsed unit view.
    let rs = unsafe { opt_slice(v.rowstart, v.npages as usize + 1) };
    for p in 0..v.npages {
        if u32::from(v.page[p as usize]) == pg {
            let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
            // SAFETY: `v` is a parsed unit view and `offmask` holds `SIFT_OFFMASK_WORDS` words.
            unsafe { host_result!(sift_rs_cunit_page_offmask(&v, p, offmask.as_mut_ptr()))? };
            return Ok(Some((rs[p as usize], offmask)));
        }
    }
    Ok(None)
}
pub(crate) fn unit_keys(seg: Segment<'_>, u: u32, keys: &mut [u64]) -> Result<(), SiftError> {
    let (rec, len) = cseg_unit(seg, u)?;
    let mut v = SiftCUnitViewC::default();
    let r = &seg.units()[u as usize];
    // SAFETY: `rec` holds `len` bytes and `seg.schema` is valid.
    if !unsafe { sift_cunit_parse(rec, len, seg.schema, &mut v) } || v.nrows != r.nrows {
        return Err(seg_corrupt(format!("Unit {u} (SB {}) does not parse.", r.id)));
    }
    // SAFETY: `v` is parsed and `keys` has room for `r.nrows` keys.
    unsafe { host_result!(sift_rs_cunit_keys(&v, r.id, keys.as_mut_ptr()))? };
    Ok(())
}
