use crate::abi::bm::{PAGG_MAGIC, SIFT_SEC_DICTIDX, SetsHeaderC, SetsLeafC, SuperHeaderC};
use crate::common::align8;
use crate::core::wide::SiftW128C;
use crate::pagg::read::sift_cpagg_elem_cube;
use crate::pagg::types::SiftCAggC;
use crate::seg::core::seg_read_impl;
use crate::seg::pagg_super::{cseg_super_count_impl, cseg_super_rollup_impl};
use crate::seg::zone_prune::zone_arrays_impl;
use crate::seg::{PaggHeaderHeadC, SegPriv, SiftColSegmentC, UnitBlobs, seg_corrupt, seg_sec_ref, sift_r3_seg_read};
use crate::table::col::api::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR, SiftColDef};
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::{self, size_of};
use core::ops::Range;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
#[inline]
pub(crate) fn zone_block_size(def: &SiftColDef, nsb: u32) -> usize {
    let n = nsb as usize;
    align8(n * (3 * size_of::<u64>() + 3 * size_of::<u32>()))
        + if def.store == SIFT_COLS_STR { n * 4 * size_of::<u64>() } else { 0 }
}
#[inline]
pub(crate) fn lagg_block_size(nsb: u32) -> usize {
    align8((nsb as usize) * (4 * size_of::<u64>() + size_of::<u32>()))
}
pub fn seg_within(room: u64, off: u64, a: u64, b: u64) -> bool {
    off <= room && a <= room - off && b <= room - off - a
}
fn zones_end(seg: &SiftColSegmentC) -> usize {
    unsafe {
        let sc = &*seg.schema;
        let ncols = sc.ncols();
        let mut at = align8(2 * size_of::<u32>() + ncols * size_of::<u64>());
        for col in sc.cols() {
            at += zone_block_size(col, seg.nsb);
        }
        at
    }
}
pub(crate) unsafe fn seg_pagg_header_impl(seg: *mut SiftColSegmentC) -> Result<*const PaggHeaderHeadC, SiftError> {
    unsafe {
        let s = &*seg;
        let pv = &mut *s.private();
        if !pv.pagg.is_null() {
            return Ok(pv.pagg);
        }
        let sec = seg_sec_ref(s, SIFT_SEC_DICTIDX);
        let ncols = (&*s.schema).ncols();
        let ver = sift_f1_store::f1_preagg::pagg_version_for_minor(s.entry.format);
        let end = zones_end(s);
        let hsz = sift_f1_store::f1_preagg::pagg_hdr_size(ver, ncols);
        if (end as u64) + (hsz as u64) > sec.len {
            return Err(super::segment_damage(
                s,
                format!("The ZONES section holds {} bytes, no room for the pre-aggregates after {end}.", sec.len),
            ));
        }
        let h: *mut PaggHeaderHeadC = host_alloc(s.mcxt, hsz, 8, false).cast();
        seg_read_impl(seg, sec.off + (end as u64), hsz, h.cast())?;
        let hr = &*h;
        if hr.magic != PAGG_MAGIC || hr.version != ver || hr.ncols != (ncols as u32) || hr.nsb != s.nsb {
            return Err(super::segment_damage(
                s,
                format!(
                    "The pre-aggregates start with 0x{:08x}, version {}, {} leaves, {} units; a segment of column format 1.{} has version {ver}.",
                    hr.magic, hr.version, hr.ncols, hr.nsb, s.entry.format
                ),
            ));
        }
        let room = sec.len - (end as u64);
        let lb_sz = lagg_block_size(s.nsb) as u64;
        let dir_sz = u64::from(s.nsb + 1) * 8;
        for c in 0..ncols {
            let loff = hr.lagg_off(c);
            if !loff.is_multiple_of(8) || (loff != 0 && !seg_within(room, loff, lb_sz, 0)) {
                return Err(super::segment_damage(s, format!("The sums of leaf {c} lie outside the section.")));
            }
        }
        if hr.cubedir_off != 0
            && (!hr.cubedir_off.is_multiple_of(8) || !seg_within(room, hr.cubedir_off, dir_sz, hr.cube_bytes))
        {
            return Err(super::segment_damage(
                s,
                format!("The cubes ({} bytes at {}) lie outside the section.", hr.cube_bytes, hr.cubedir_off),
            ));
        }
        let check_sub = |slot: usize, dir_extra: u64, min_bytes: u64, label: &str| -> Result<(), SiftError> {
            let (off, bytes) = (hr.lagg_off(slot), hr.lagg_off(slot + 1));
            if off != 0 && (!off.is_multiple_of(8) || bytes < min_bytes || !seg_within(room, off, dir_extra, bytes)) {
                return Err(super::segment_damage(
                    s,
                    format!("The {label} ({bytes} bytes at {off}) lie outside the section."),
                ));
            }
            Ok(())
        };
        let sets_min = (size_of::<SetsHeaderC>() + size_of::<SetsLeafC>()) as u64;
        if ver > 1 {
            check_sub(ncols, dir_sz, 0, "element cubes")?;
        }
        if ver > 2 {
            check_sub(ncols + 2, 0, sets_min, "small-set summaries")?;
        }
        if ver > 3 {
            check_sub(ncols + 4, 0, size_of::<SuperHeaderC>() as u64, "superunit block")?;
            let (off, bytes) = (hr.lagg_off(ncols + 4), hr.lagg_off(ncols + 5));
            if off == 0 && bytes != 0 {
                return Err(super::segment_damage(s, format!("The superunit block has {bytes} bytes and no offset.")));
            }
        }
        if ver > 4 {
            check_sub(ncols + 6, 0, sets_min, "sorted runs")?;
        }
        if ver > 5 {
            check_sub(ncols + 8, dir_sz, 0, "exception cubes")?;
            check_sub(ncols + 10, dir_sz, 0, "exception element blobs")?;
        }
        if ver > 6 {
            check_sub(ncols + 12, 0, sets_min, "sketches")?;
        }
        if ver > 7 {
            check_sub(ncols + 14, 0, 8, "key tables")?;
        }
        pv.pagg_end = end;
        pv.pagg = h;
        pv.lagg = host_alloc(s.mcxt, ncols.max(1) * size_of::<*const u64>(), 8, true).cast();
        Ok(h)
    }
}
/// `count` blobs of `bytes` bytes together, `dir_off` behind the header of the pre-aggregates; their offsets come first.
#[derive(Copy, Clone, Debug)]
pub(crate) struct BlobSection {
    pub count: u32,
    pub dir_off: u64,
    pub bytes: u64,
}
/// Reads the bytes `part` of blob `at`, or what follows its start when `part` ends at `u64::MAX`. Empty: there are none.
///
/// # Safety
/// `seg` is an open segment, and `blobs` belongs to the memory context of `seg`.
pub(crate) unsafe fn read_blob<'b>(
    seg: *mut SiftColSegmentC,
    section: BlobSection,
    at: u32,
    part: Range<u64>,
    blobs: &'b mut UnitBlobs<'static>,
) -> Result<&'b [u8], SiftError> {
    if section.dir_off == 0 {
        return Ok(&[]);
    }
    let (memory, start) = unsafe {
        let s = &*seg;
        let pagg_end = (*s.private()).pagg_end as u64;
        (McxtRef::from_raw(s.mcxt), seg_sec_ref(s, SIFT_SEC_DICTIDX).off + pagg_end + section.dir_off)
    };
    let starts = match blobs.starts {
        Some(starts) => starts,
        None => *blobs
            .starts
            .insert(unsafe { read_offsets(seg, memory, start, section.count, section.bytes, "cube directory") }?),
    };
    let (first, end) = (starts[at as usize], starts[at as usize + 1]);
    let len = end - first;
    if part.start > len || (part.end != u64::MAX && part.end > len) {
        let cut = part.start.max(part.end);
        return Err(seg_corrupt(format!("The cube of group {at} is cut at {cut} of {len} bytes.")));
    }
    let need = part.end.min(len).saturating_sub(part.start) as usize;
    if need == 0 {
        return Ok(&[]);
    }
    let room = blobs.room.bytes(memory, need)?;
    let from = start + u64::from(section.count + 1) * 8 + first + part.start;
    unsafe { sift_r3_seg_read(seg, from, need, room.as_mut_ptr().cast()) }?;
    Ok(room)
}
/// Reads a blob into the state of the segment and gives out where it is: until the next read of the same kind.
///
/// # Safety
/// `seg` is an open segment and nothing borrows its private state.
pub(crate) unsafe fn read_kept_blob(
    seg: *mut SiftColSegmentC,
    section: BlobSection,
    at: u32,
    part: Range<u64>,
    kept: impl for<'p> Fn(&'p mut SegPriv<'static>) -> &'p mut UnitBlobs<'static>,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    let mut blobs = unsafe { mem::take(kept(&mut *(*seg).private())) };
    let read = unsafe { read_blob(seg, section, at, part, &mut blobs) }.map(blob_out);
    unsafe { *kept(&mut *(*seg).private()) = blobs };
    let (blob, len) = read?;
    *len_out = len;
    Ok(blob)
}
/// The address and the length of a blob, null when it is empty.
pub(crate) fn blob_out(blob: &[u8]) -> (*const u8, u32) {
    (if blob.is_empty() { ptr::null() } else { blob.as_ptr() }, blob.len() as u32)
}
pub(crate) unsafe fn cseg_cube_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    unsafe {
        let h = &*seg_pagg_header_impl(seg)?;
        let section = BlobSection { count: (*seg).nsb, dir_off: h.cubedir_off, bytes: h.cube_bytes };
        read_kept_blob(seg, section, u, 0..u64::MAX, |pv| &mut pv.cube, len_out)
    }
}
pub(crate) unsafe fn cseg_ecube_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    unsafe {
        let h = &*seg_pagg_header_impl(seg)?;
        if h.version < 2 {
            *len_out = 0;
            return Ok(ptr::null());
        }
        let ncols = h.ncols as usize;
        let section = BlobSection { count: (*seg).nsb, dir_off: h.lagg_off(ncols), bytes: h.lagg_off(ncols + 1) };
        read_kept_blob(seg, section, u, 0..u64::MAX, |pv| &mut pv.ecube, len_out)
    }
}
pub(crate) unsafe fn cseg_rollup_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    len_out: &mut u32,
) -> Result<*const u8, SiftError> {
    unsafe {
        let mut elen = 0u32;
        let e = cseg_ecube_impl(seg, u, &mut elen)?;
        if e.is_null() {
            *len_out = 0;
            return Ok(ptr::null());
        }
        let r = sift_cpagg_elem_cube((&*seg).schema, opt_slice(e, elen as usize), elen, list, len_out);
        if *len_out == u32::MAX {
            return Err(seg_corrupt(format!("The rollups of unit {u} do not decode.")));
        }
        Ok(r)
    }
}
/* ---------- FFI entrypoints ---------- */
pub unsafe fn sift_rs_seg_pagg_header(
    seg: *mut SiftColSegmentC,
    out: &mut *const PaggHeaderHeadC,
) -> Result<(), SiftError> {
    let p = unsafe { seg_pagg_header_impl(seg)? };
    *out = p;
    Ok(())
}
pub unsafe fn sift_rs_cseg_agg(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    a: *mut SiftCAggC,
) -> Result<(), SiftError> {
    unsafe {
        let h = &*seg_pagg_header_impl(seg)?;
        let z = &*zone_arrays_impl(seg, col)?;
        let s = &*seg;
        let sc = &*s.schema;
        let ncols = sc.ncols();
        let c = col as usize;
        let def = &sc.cols()[c];
        let nsb = s.nsb as usize;
        let idx = u as usize;
        let ar = &mut *a;
        *ar = {
            let sv = opt_slice(z.sum, nsb)[idx];
            SiftCAggC {
                nvals: opt_slice(z.nvals, nsb)[idx],
                nnull: opt_slice(z.nnull, nsb)[idx],
                min: opt_slice(z.min, nsb)[idx],
                max: opt_slice(z.max, nsb)[idx],
                sum_f: if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
                    f64::from_bits(sv as u64)
                } else {
                    0.0
                },
                zflags: opt_slice(z.flags, nsb)[idx],
                ..Default::default()
            }
        };
        let loff = h.lagg_off(c);
        if loff != 0 {
            let pv = &mut *s.private();
            let lagg_sl = opt_slice_mut(pv.lagg, ncols);
            let mut b = lagg_sl[c];
            if b.is_null() {
                let sz = lagg_block_size(s.nsb);
                let blk: *mut u64 = host_alloc(s.mcxt, sz, 8, false).cast();
                let off = seg_sec_ref(s, SIFT_SEC_DICTIDX).off + (pv.pagg_end as u64) + loff;
                seg_read_impl(seg, off, sz, blk.cast())?;
                lagg_sl[c] = blk;
                b = blk;
            }
            let b_u64 = opt_slice(b, 4 * nsb);
            let flags_ptr: *const u32 = b.add(4 * nsb).cast();
            ar.sum = SiftW128C { lo: b_u64[idx], hi: b_u64[nsb + idx] as i64 };
            ar.sumsq = SiftW128C { lo: b_u64[2 * nsb + idx], hi: b_u64[3 * nsb + idx] as i64 };
            ar.flags = opt_slice(flags_ptr, nsb)[idx];
            ar.has_sums = true;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_cube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let p = unsafe { cseg_cube_impl(seg, u, &mut *len)? };
        unsafe { *out = p };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub(crate) unsafe fn sift_rs_cseg_ecube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: &mut u32,
    out: &mut *const u8,
) -> Result<(), SiftError> {
    let p = unsafe { cseg_ecube_impl(seg, u, len)? };
    *out = p;
    Ok(())
}
/// Reads the `count + 1` offsets of the blobs of a section, which hold `bytes` bytes together.
///
/// # Safety
/// `seg` is an open segment.
pub(super) unsafe fn read_offsets(
    seg: *mut SiftColSegmentC,
    memory: McxtRef<'static>,
    at: u64,
    count: u32,
    bytes: u64,
    label: &str,
) -> Result<&'static [u64], SiftError> {
    let offsets = memory.alloc_zeroed_slice::<u64>(count as usize + 1)?;
    unsafe { seg_read_impl(seg, at, size_of_val(offsets), offsets.as_mut_ptr().cast()) }?;
    match offsets.windows(2).position(|pair| pair[0] > pair[1] || pair[1] > bytes) {
        Some(unit) => Err(seg_corrupt(format!("The {label} is out of order at unit {unit}."))),
        None => Ok(offsets),
    }
}
unsafe fn read_xcube_blob(
    seg: *mut SiftColSegmentC,
    u: u32,
    is_elem: bool,
    len: &mut u32,
    out: &mut *const u8,
) -> Result<(), SiftError> {
    unsafe {
        let h = &*seg_pagg_header_impl(seg)?;
        if h.version < 6 {
            *len = 0;
            *out = ptr::null();
            return Ok(());
        }
        let ncols = h.ncols as usize;
        let base = if is_elem { ncols + 10 } else { ncols + 8 };
        let section = BlobSection { count: (*seg).nsb, dir_off: h.lagg_off(base), bytes: h.lagg_off(base + 1) };
        *out = if is_elem {
            read_kept_blob(seg, section, u, 0..u64::MAX, |pv| &mut pv.xecube, len)?
        } else {
            read_kept_blob(seg, section, u, 0..u64::MAX, |pv| &mut pv.xcube, len)?
        };
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_xcube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: &mut u32,
    out: &mut *const u8,
) -> Result<(), SiftError> {
    unsafe { read_xcube_blob(seg, u, false, len, out) }
}
pub(crate) unsafe fn sift_rs_cseg_xecube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: &mut u32,
    out: &mut *const u8,
) -> Result<(), SiftError> {
    unsafe { read_xcube_blob(seg, u, true, len, out) }
}
pub(crate) unsafe fn sift_rs_cseg_rollup(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    len: &mut u32,
    out: &mut *const u8,
) -> Result<(), SiftError> {
    let p = unsafe { cseg_rollup_impl(seg, u, list, len)? };
    *out = p;
    Ok(())
}
pub(crate) unsafe fn sift_rs_cseg_rollup_bytes(
    seg: *mut SiftColSegmentC,
    sample: u32,
    out: &mut f64,
) -> Result<(), SiftError> {
    unsafe {
        let nsb = (&*seg).nsb;
        let n = nsb.min(sample);
        let mut bytes = 0.0f64;
        let nsu = cseg_super_count_impl(seg)?;
        for k in 0..nsu {
            let mut len = 0u32;
            if !cseg_super_rollup_impl(seg, k, &mut len)?.is_null() {
                bytes += f64::from(len);
            }
        }
        for i in 0..n {
            let u = (u64::from(i) * u64::from(nsb) / u64::from(n)) as u32;
            let mut len = 0u32;
            if !cseg_rollup_impl(seg, u, -1, &mut len)?.is_null() {
                bytes += f64::from(len) * f64::from(nsb) / f64::from(n);
            }
        }
        *out = bytes;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_dim_cube(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    len: &mut u32,
    out: &mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sc = &*(&*seg).schema;
        let list = sc.cols()[dim as usize].parent;
        let p = if list < 0 { cseg_cube_impl(seg, u, len)? } else { cseg_rollup_impl(seg, u, list.into(), len)? };
        *out = p;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_set_bytes(seg: *mut SiftColSegmentC, out: &mut u64) -> Result<(), SiftError> {
    let h = unsafe { &*seg_pagg_header_impl(seg)? };
    let b = if h.version > 2 { unsafe { h.lagg_off((h.ncols as usize) + 3) } } else { 0 };
    *out = b;
    Ok(())
}
pub unsafe fn sift_rs_cseg_run_bytes(seg: *mut SiftColSegmentC, out: &mut u64) -> Result<(), SiftError> {
    let h = unsafe { &*seg_pagg_header_impl(seg)? };
    let b = if h.version > 4 { unsafe { h.lagg_off((h.ncols as usize) + 7) } } else { 0 };
    *out = b;
    Ok(())
}
pub unsafe fn sift_rs_cseg_hll_bytes(seg: *mut SiftColSegmentC, out: &mut u64) -> Result<(), SiftError> {
    let h = unsafe { &*seg_pagg_header_impl(seg)? };
    let b = if h.version > 6 { unsafe { h.lagg_off((h.ncols as usize) + 13) } } else { 0 };
    *out = b;
    Ok(())
}
pub unsafe fn sift_rs_cseg_preagg_bytes(seg: *mut SiftColSegmentC, out: *mut u64) -> Result<(), SiftError> {
    unsafe {
        let h = &*seg_pagg_header_impl(seg)?;
        let ncols = h.ncols as usize;
        let sb = if h.version > 2 { h.lagg_off(ncols + 3) } else { 0 };
        let rb = if h.version > 4 { h.lagg_off(ncols + 7) } else { 0 };
        let hb = if h.version > 6 { h.lagg_off(ncols + 13) } else { 0 };
        let total = {
            let s = &*seg;
            seg_sec_ref(s, SIFT_SEC_DICTIDX).len - ((&*s.private()).pagg_end as u64) - sb - rb - hb
        };
        *out = total;
        Ok(())
    }
}
