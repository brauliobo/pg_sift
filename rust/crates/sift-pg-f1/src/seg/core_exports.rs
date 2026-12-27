use crate::abi::bm::{SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEG_IMMUTABLE};
use crate::bm25::SiftSegEntry;
use crate::common::host_out;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_keys, sift_rs_cunit_page_offmask};
use crate::core::{SIFT_SB_PAGES, SiftCUnitViewC};
use crate::host::sift_cdict_retire;
use crate::seg::core::{
    SiftSrRangeC, cseg_close_impl, cseg_live_impl, cseg_open_impl, cseg_unit_fill_impl,
    cseg_unit_head_impl, cseg_unit_impl, cseg_unit_view_impl, seg_is_scope, seg_read_impl,
    seg_read_stream_impl, sift_cseg_unit_head_span, sift_r3_dir_copy, sift_r3_dir_read,
    sift_r3_dir_segs, sift_r3_dir_set_nsegs, sift_r3_live_dirty_scan, sift_r3_live_ndead,
    sift_r3_sr_read_ranges, unit_dirty_impl,
};
use crate::seg::{SiftColSegmentC, seg_corrupt, seg_sec_ref};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::host_result;
/* ---------- FFI entrypoints ---------- */
pub unsafe fn sift_rs_seg_read_stream(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { seg_read_stream_impl(seg, off, len, dst.cast()) }
}
pub unsafe fn sift_rs_seg_read(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { seg_read_impl(seg, off, len, dst.cast()) }
}
pub unsafe extern "C" fn sift_rs_cseg_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    out: *mut *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let p = cseg_open_impl(index, entry, mcxt)?;
                *out = p;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_rs_cseg_close(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || cseg_close_impl(seg);
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub(crate) unsafe fn sift_rs_cseg_unit(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let p = cseg_unit_impl(seg, u, len)?;
                *out = p;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub(crate) unsafe fn sift_rs_cseg_unit_head(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: &mut u32,
    avail: &mut u32,
    out: &mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = cseg_unit_head_impl(seg, u, len, avail)?;
        *out = p;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_unit_fill(
    seg: *mut SiftColSegmentC,
    u: u32,
    off: u32,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || cseg_unit_fill_impl(seg, u, off, len);
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub(crate) unsafe fn sift_rs_cseg_unit_plan(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: &SiftCUnitViewC,
    want: *const u8,
    next: u32,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &*seg;
        let (ncols, vr) = ((*s.schema).ncols as usize, v);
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
            sift_cseg_unit_head_span(&*seg, next, &mut h.off, &mut h.len);
            ranges.push(h);
        }
        sift_host::sort::sort_unstable_by_key(&mut ranges[..], |r| r.off);
        let reads = host_out(0u64, |output, err| {
            sift_r3_sr_read_ranges(seg, ranges.as_ptr(), ranges.len() as c_int, output, err)
        })?;
        *out = reads;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_cseg_unit_view(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *mut SiftCUnitViewC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let ok = cseg_unit_view_impl(seg, u, v)?;
                *out = ok;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe extern "C" fn sift_cseg_dir_units(dir: *const c_void) -> u64 {
    unsafe {
        let mut nsegs: c_int = 0;
        let segs_ptr = sift_r3_dir_segs(dir, &mut nsegs);
        let n = nsegs.max(0) as usize;
        let mut imm: Vec<(u32, u32)> = Vec::with_capacity(n);
        for e in sift_pg_base::guard::opt_slice(segs_ptr, n) {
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
}
pub unsafe fn sift_col_dir_family(snap: *mut c_void, scope: bool) {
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
pub unsafe fn sift_rs_col_dir_read(
    index: *mut HostRel,
    kind: c_int,
    scope: bool,
    keys: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let snap: *mut c_void = host_out(ptr::null_mut(), |output, err| {
                    sift_r3_dir_read(index, kind, keys, output, &mut *err)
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
pub unsafe fn sift_rs_col_dir_read_families(
    index: *mut HostRel,
    entity: *mut *mut c_void,
    scope: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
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
pub unsafe fn sift_rs_unit_dirty(
    seg: *mut SiftColSegmentC,
    u: u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = unit_dirty_impl(seg, u)?;
        *out = d;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_dirty_any(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
                    sift_r3_live_dirty_scan(seg, first, n, ptr::null_mut(), output, &mut *err)
                })?;
                *out = any;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
pub unsafe fn sift_rs_cseg_dirty_units(
    seg: *mut SiftColSegmentC,
    bits: *mut u64,
) -> Result<(), sift_host::SiftError> {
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
pub unsafe fn sift_rs_cseg_live(
    seg: *mut SiftColSegmentC,
    u: u32,
    bits: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { cseg_live_impl(seg, u, bits) }
}
pub unsafe fn sift_rs_cseg_live_rows(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { *out = cseg_live_rows(seg)? };
    Ok(())
}
pub(crate) unsafe fn cseg_live_rows(
    seg: *mut SiftColSegmentC,
) -> Result<u64, sift_host::SiftError> {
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
pub unsafe fn sift_rs_cseg_page_rows(
    seg: *mut SiftColSegmentC,
    u: u32,
    blk: u32,
    first: *mut u32,
    offmask: *mut u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut v = SiftCUnitViewC::default();
        if !cseg_unit_view_impl(seg, u, &mut v)? {
            let id = (*(*seg).sbdir.add(u as usize)).id;
            return Err(seg_corrupt(format!("Unit {u} (SB {id}) does not parse.")));
        }
        let (pg, mut found) = (blk % (SIFT_SB_PAGES as u32), false);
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
pub unsafe fn sift_rs_cseg_unit_keys(
    seg: *mut SiftColSegmentC,
    u: u32,
    keys: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut len = 0u32;
        let rec = cseg_unit_impl(seg, u, &mut len)?;
        let mut v = SiftCUnitViewC::default();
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
