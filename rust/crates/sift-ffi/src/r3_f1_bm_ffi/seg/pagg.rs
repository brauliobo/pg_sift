//! Format 1 segment pre-aggregates reader (`seg/pagg.c` part 1: header, leaf sums,
//! unit cubes/ecubes/xcubes/rollups, byte sizes).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR, SiftColDef};
use crate::am_table_ffi::host_helpers::{host_alloc, host_realloc};
use crate::flip2_f1::pagg_read::sift_cpagg_elem_cube;
use crate::flip2_f1::pagg_types::SiftCAggC;
use crate::flip2_f1::wide::SiftW128C;
use crate::r3_f1_bm_ffi::abi::{
    PAGG_MAGIC, SIFT_SEC_DICTIDX, SetsHeaderC, SetsLeafC, SuperHeaderC,
};
use crate::r3_f1_bm_ffi::seg::pagg_super::{cseg_super_count_impl, cseg_super_rollup_impl};
use crate::r3_f1_bm_ffi::seg::zone_prune::zone_arrays_impl;
use crate::r3_f1_bm_ffi::seg::{
    PaggHeaderHeadC, SiftColSegmentC, seg_corrupt, seg_sec_ref, sift_r3_seg_read,
};
use crate::r3_f1_bm_ffi::{align8, check_host_st};

#[inline]
pub(crate) fn zone_block_size(def: &SiftColDef, nsb: u32) -> usize {
    let n = nsb as usize;
    align8(n * (3 * size_of::<u64>() + 3 * size_of::<u32>()))
        + if def.store == SIFT_COLS_STR {
            n * 4 * size_of::<u64>()
        } else {
            0
        }
}

#[inline]
pub(crate) fn lagg_block_size(nsb: u32) -> usize {
    align8((nsb as usize) * (4 * size_of::<u64>() + size_of::<u32>()))
}

/// Direct pure C-ABI export for `seg_within`.
pub extern "C" fn seg_within(room: u64, off: u64, a: u64, b: u64) -> bool {
    off <= room && a <= room - off && b <= room - off - a
}

unsafe fn zones_end(seg: &SiftColSegmentC) -> usize {
    // SAFETY: `seg.schema` is valid.
    let ncols = unsafe { (*seg.schema).ncols as usize };
    let mut at = align8(2 * size_of::<u32>() + ncols * size_of::<u64>());
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        at += zone_block_size(unsafe { &*(*seg.schema).cols.add(c) }, seg.nsb);
    }
    at
}

pub(crate) unsafe fn seg_pagg_header_impl(
    seg: *mut SiftColSegmentC,
) -> Result<*const PaggHeaderHeadC, SiftError> {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &mut *s.priv_ptr };
    if !pv.pagg.is_null() {
        return Ok(pv.pagg);
    }
    // SAFETY: `s.hdr` and `s.schema` are valid.
    let sec = unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX) };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    let ver = sift_f1_store::f1_preagg::pagg_version_for_minor(s.entry.format);
    // SAFETY: `s` is valid.
    let end = unsafe { zones_end(s) };
    let hsz = sift_f1_store::f1_preagg::pagg_hdr_size(ver, ncols);
    if (end as u64) + (hsz as u64) > sec.len {
        return Err(seg_corrupt(format!(
            "The ZONES section holds {} bytes, no room for the pre-aggregates after {end}.",
            sec.len
        )));
    }
    // SAFETY: allocates `PaggHeader` in `s.mcxt`.
    let h: *mut PaggHeaderHeadC = unsafe { host_alloc(s.mcxt, hsz, 8, false) }.cast();
    crate::guard::host_try(|eb| {
        // SAFETY: reads `hsz` bytes into `h`.
        unsafe { sift_r3_seg_read(seg, sec.off + (end as u64), hsz, h.cast(), eb) }
    })?;
    // SAFETY: `h` has `hsz` valid bytes.
    let hr = unsafe { &*h };
    if hr.magic != PAGG_MAGIC || hr.version != ver || hr.ncols != (ncols as u32) || hr.nsb != s.nsb
    {
        return Err(seg_corrupt(format!(
            "The pre-aggregates start with 0x{:08x}, version {}, {} leaves, {} units; a segment of column format 1.{} has version {ver}.",
            hr.magic, hr.version, hr.ncols, hr.nsb, s.entry.format
        )));
    }
    let room = sec.len - (end as u64);
    let lb_sz = lagg_block_size(s.nsb) as u64;
    let dir_sz = u64::from(s.nsb + 1) * 8;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let loff = unsafe { hr.lagg_off(c) };
        if !loff.is_multiple_of(8) || (loff != 0 && !seg_within(room, loff, lb_sz, 0)) {
            return Err(seg_corrupt(format!(
                "The sums of leaf {c} lie outside the section."
            )));
        }
    }
    if hr.cubedir_off != 0
        && (!hr.cubedir_off.is_multiple_of(8)
            || !seg_within(room, hr.cubedir_off, dir_sz, hr.cube_bytes))
    {
        return Err(seg_corrupt(format!(
            "The cubes ({} bytes at {}) lie outside the section.",
            hr.cube_bytes, hr.cubedir_off
        )));
    }
    let check_sub =
        |slot: usize, dir_extra: u64, min_bytes: u64, label: &str| -> Result<(), SiftError> {
            // SAFETY: caller verified `ver` supports `slot..=slot+1`.
            let (off, bytes) = unsafe { (hr.lagg_off(slot), hr.lagg_off(slot + 1)) };
            if off != 0
                && (!off.is_multiple_of(8)
                    || bytes < min_bytes
                    || !seg_within(room, off, dir_extra, bytes))
            {
                return Err(seg_corrupt(format!(
                    "The {label} ({bytes} bytes at {off}) lie outside the section."
                )));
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
        check_sub(
            ncols + 4,
            0,
            size_of::<SuperHeaderC>() as u64,
            "superunit block",
        )?;
        // SAFETY: `ver > 3` has slots `ncols+4..=ncols+5`.
        let (off, bytes) = unsafe { (hr.lagg_off(ncols + 4), hr.lagg_off(ncols + 5)) };
        if off == 0 && bytes != 0 {
            return Err(seg_corrupt(format!(
                "The superunit block has {bytes} bytes and no offset."
            )));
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
    // SAFETY: allocates per-leaf `lagg` cache array in `s.mcxt`.
    pv.lagg = unsafe { host_alloc(s.mcxt, ncols.max(1) * size_of::<*const u64>(), 8, true) }.cast();
    Ok(h)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn seg_unit_blob_part(
    seg: *mut SiftColSegmentC,
    n: u32,
    u: u32,
    dir_off: u64,
    bytes: u64,
    dir: *mut *mut u64,
    buf: *mut *mut u8,
    cap: *mut usize,
    from: u64,
    to: u64,
    len_out: *mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: `len_out` is valid.
    unsafe { *len_out = 0 };
    if dir_off == 0 {
        return Ok(ptr::null());
    }
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    let at =
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
        unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX).off + ((*s.priv_ptr).pagg_end as u64) } + dir_off;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: loads directory on first use.
    if unsafe { (*dir).is_null() } {
        // SAFETY: reads and validates monotone directory in `s.mcxt`.
        unsafe { *dir = read_monotone_u64_dir(seg, s.mcxt, at, n, bytes, "cube directory")? };
    }
    // SAFETY: `u + 1 <= n`.
    let (u0, u1) = unsafe {
        let dp = *dir;
        (*dp.add(u as usize), *dp.add(u as usize + 1))
    };
    let ulen = u1 - u0;
    if from > ulen || (to != u64::MAX && to > ulen) {
        return Err(seg_corrupt(format!(
            "The cube of group {u} is cut at {} of {ulen} bytes.",
            from.max(to)
        )));
    }
    let b0 = u0 + from;
    let b1 = u0 + to.min(ulen);
    if b1 <= b0 {
        return Ok(ptr::null());
    }
    let need = (b1 - b0) as usize;
    // SAFETY: grows scratch buffer in `s.mcxt` if needed.
    unsafe {
        if need > *cap {
            *cap = need.max(2 * (*cap));
            *buf = if (*buf).is_null() {
                host_alloc(s.mcxt, *cap, 8, false).cast()
            } else {
                host_realloc((*buf).cast(), *cap).cast()
            };
        }
        check_host_st(
            sift_r3_seg_read(
                seg,
                at + u64::from(n + 1) * 8 + b0,
                need,
                (*buf).cast(),
                &mut eb,
            ),
            &eb,
        )?;
        *len_out = need as u32;
        Ok(*buf)
    }
}

pub(crate) unsafe fn cseg_cube_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    len_out: *mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: loads preagg header.
    let h = unsafe { &*seg_pagg_header_impl(seg)? };
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let (nsb, pv) = unsafe { ((*seg).nsb, &mut *(*seg).priv_ptr) };
    // SAFETY: delegates to `seg_unit_blob_part`.
    unsafe {
        seg_unit_blob_part(
            seg,
            nsb,
            u,
            h.cubedir_off,
            h.cube_bytes,
            &mut pv.cubedir,
            &mut pv.cubebuf,
            &mut pv.cubecap,
            0,
            u64::MAX,
            len_out,
        )
    }
}

pub(crate) unsafe fn cseg_ecube_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    len_out: *mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: loads preagg header.
    let h = unsafe { &*seg_pagg_header_impl(seg)? };
    if h.version < 2 {
        // SAFETY: `len_out` is valid.
        unsafe { *len_out = 0 };
        return Ok(ptr::null());
    }
    let ncols = h.ncols as usize;
    // SAFETY: `version >= 2` has slots `ncols..=ncols+1`.
    let (off, bytes) = unsafe { (h.lagg_off(ncols), h.lagg_off(ncols + 1)) };
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let (nsb, pv) = unsafe { ((*seg).nsb, &mut *(*seg).priv_ptr) };
    // SAFETY: delegates to `seg_unit_blob_part`.
    unsafe {
        seg_unit_blob_part(
            seg,
            nsb,
            u,
            off,
            bytes,
            &mut pv.ecubedir,
            &mut pv.ecubebuf,
            &mut pv.ecubecap,
            0,
            u64::MAX,
            len_out,
        )
    }
}

pub(crate) unsafe fn cseg_rollup_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    len_out: *mut u32,
) -> Result<*const u8, SiftError> {
    let mut elen = 0u32;
    // SAFETY: reads element cube blob.
    let e = unsafe { cseg_ecube_impl(seg, u, &mut elen)? };
    if e.is_null() {
        // SAFETY: `len_out` is valid.
        unsafe { *len_out = 0 };
        return Ok(ptr::null());
    }
    // SAFETY: `sift_cpagg_elem_cube` is a Rust FFI helper.
    let r = unsafe { sift_cpagg_elem_cube((*seg).schema, e, elen, list, len_out) };
    // SAFETY: `len_out` is valid.
    if unsafe { *len_out } == u32::MAX {
        return Err(seg_corrupt(format!(
            "The rollups of unit {u} do not decode."
        )));
    }
    Ok(r)
}

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `seg_pagg_header`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_seg_pagg_header(
    seg: *mut SiftColSegmentC,
    out: *mut *const PaggHeaderHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let p = unsafe { seg_pagg_header_impl(seg)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `seg_unit_blob`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_seg_unit_blob(
    seg: *mut SiftColSegmentC,
    n: u32,
    u: u32,
    dir_off: u64,
    bytes: u64,
    dir: *mut *mut u64,
    buf: *mut *mut u8,
    cap: *mut usize,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: delegates to `seg_unit_blob_part`.
        let p = unsafe {
            seg_unit_blob_part(seg, n, u, dir_off, bytes, dir, buf, cap, 0, u64::MAX, len)?
        };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_agg`.
///
/// # Safety
/// `seg`, `a`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_agg(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    a: *mut SiftCAggC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads preagg header and zone arrays.
        let h = unsafe { &*seg_pagg_header_impl(seg)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `zone_arrays_impl`.
        let z = unsafe { &*zone_arrays_impl(seg, col)? };
        // SAFETY: `seg` and `seg.schema` are valid.
        let s = unsafe { &*seg };
        let c = col as usize;
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let def = unsafe { &*(*s.schema).cols.add(c) };
        let idx = u as usize;
        // SAFETY: `idx < s.nsb` and `a` is valid.
        let ar = unsafe { &mut *a };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `from_bits`.
        *ar = unsafe {
            let sv = *z.sum.add(idx);
            SiftCAggC {
                nvals: *z.nvals.add(idx),
                nnull: *z.nnull.add(idx),
                min: *z.min.add(idx),
                max: *z.max.add(idx),
                sum_f: if def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8 {
                    f64::from_bits(sv as u64)
                } else {
                    0.0
                },
                zflags: *z.flags.add(idx),
                ..Default::default()
            }
        };
        // SAFETY: `c < ncols`.
        let loff = unsafe { h.lagg_off(c) };
        if loff != 0 {
            // SAFETY: `s.priv_ptr` is valid.
            let pv = unsafe { &mut *s.priv_ptr };
            // SAFETY: `pv.lagg.add` is valid and within bounds per caller contract.
            let mut b = unsafe { *pv.lagg.add(c) };
            if b.is_null() {
                let sz = lagg_block_size(s.nsb);
                // SAFETY: allocates lagg block in `s.mcxt`.
                let blk: *mut u64 = unsafe { host_alloc(s.mcxt, sz, 8, false) }.cast();
                let off =
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
                    unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX).off } + (pv.pagg_end as u64) + loff;
                crate::guard::host_try(|eb| {
                    // SAFETY: reads `sz` bytes into `blk`.
                    unsafe { sift_r3_seg_read(seg, off, sz, blk.cast(), eb) }
                })?;
                // SAFETY: caches `blk`.
                unsafe { *pv.lagg.add(c) = blk };
                b = blk;
            }
            let nsb = s.nsb as usize;
            // SAFETY: `b` has `4 * nsb` u64s followed by `nsb` u32s.
            unsafe {
                ar.sum = SiftW128C {
                    lo: *b.add(idx),
                    hi: *b.add(nsb + idx) as i64,
                };
                ar.sumsq = SiftW128C {
                    lo: *b.add(2 * nsb + idx),
                    hi: *b.add(3 * nsb + idx) as i64,
                };
                ar.flags = *b.add(4 * nsb).cast::<u32>().add(idx);
                ar.has_sums = true;
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_cube`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_cube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { cseg_cube_impl(seg, u, len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_ecube`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_ecube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { cseg_ecube_impl(seg, u, len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

pub(super) unsafe fn read_monotone_u64_dir(
    seg: *mut SiftColSegmentC,
    mcxt: *mut sift_abi::HostMemCtx,
    at: u64,
    n: u32,
    bytes: u64,
    label: &str,
) -> Result<*mut u64, SiftError> {
    let dbytes = ((n as usize) + 1) * size_of::<u64>();
    // SAFETY: allocates directory in `mcxt`.
    let dptr: *mut u64 = unsafe { host_alloc(mcxt, dbytes, 8, false) }.cast();
    crate::guard::host_try(|eb| {
        // SAFETY: reads directory from segment.
        unsafe { sift_r3_seg_read(seg, at, dbytes, dptr.cast(), eb) }
    })?;
    for i in 0..n {
        // SAFETY: `i + 1 <= n`.
        let (d0, d1) = unsafe { (*dptr.add(i as usize), *dptr.add(i as usize + 1)) };
        if d0 > d1 || d1 > bytes {
            return Err(seg_corrupt(format!(
                "The {label} is out of order at unit {i}."
            )));
        }
    }
    Ok(dptr)
}

unsafe fn read_xcube_blob(
    seg: *mut SiftColSegmentC,
    u: u32,
    is_elem: bool,
    len: *mut u32,
    out: *mut *const u8,
) -> Result<(), SiftError> {
    // SAFETY: loads preagg header.
    let h = unsafe { &*seg_pagg_header_impl(seg)? };
    if h.version < 6 {
        // SAFETY: `len` and `out` are valid.
        unsafe {
            *len = 0;
            *out = ptr::null();
        }
        return Ok(());
    }
    let ncols = h.ncols as usize;
    let base = if is_elem { ncols + 10 } else { ncols + 8 };
    // SAFETY: `version >= 6` has slots `base..=base+1`.
    let (off, bytes) = unsafe { (h.lagg_off(base), h.lagg_off(base + 1)) };
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let (nsb, pv) = unsafe { ((*seg).nsb, &mut *(*seg).priv_ptr) };
    let (dir, buf, cap) = if is_elem {
        (&mut pv.xecubedir, &mut pv.xecubebuf, &mut pv.xecubecap)
    } else {
        (&mut pv.xcubedir, &mut pv.xcubebuf, &mut pv.xcubecap)
    };
    // SAFETY: reads exception cube blob.
    let p =
        unsafe { seg_unit_blob_part(seg, nsb, u, off, bytes, dir, buf, cap, 0, u64::MAX, len)? };
    // SAFETY: `out` is valid.
    unsafe { *out = p };
    Ok(())
}

/// FFI entrypoint for `sift_cseg_xcube`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_xcube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { read_xcube_blob(seg, u, false, len, out) }
    })
}

/// FFI entrypoint for `sift_cseg_xecube`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_xecube(
    seg: *mut SiftColSegmentC,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { read_xcube_blob(seg, u, true, len, out) }
    })
}

/// FFI entrypoint for `sift_cseg_rollup`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_rollup(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { cseg_rollup_impl(seg, u, list, len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_rollup_bytes`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_rollup_bytes(
    seg: *mut SiftColSegmentC,
    sample: u32,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let nsb = unsafe { (*seg).nsb };
        let n = nsb.min(sample);
        let mut bytes = 0.0f64;
        // SAFETY: counts key-group rollup bytes.
        let nsu = unsafe { cseg_super_count_impl(seg)? };
        for k in 0..nsu {
            let mut len = 0u32;
            // SAFETY: reads group `k` rollup.
            if !unsafe { cseg_super_rollup_impl(seg, k, &mut len)? }.is_null() {
                bytes += f64::from(len);
            }
        }
        for i in 0..n {
            let u = (u64::from(i) * u64::from(nsb) / u64::from(n)) as u32;
            let mut len = 0u32;
            // SAFETY: reads unit `u` row rollup.
            if !unsafe { cseg_rollup_impl(seg, u, -1, &mut len)? }.is_null() {
                bytes += f64::from(len) * f64::from(nsb) / f64::from(n);
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = bytes };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_dim_cube`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_dim_cube(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg.schema` is valid.
        let list = unsafe { (*(*(*seg).schema).cols.add(dim as usize)).parent };
        // SAFETY: routes to cube or element rollup.
        let p = if list < 0 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_cube_impl`.
            unsafe { cseg_cube_impl(seg, u, len)? }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_rollup_impl`.
            unsafe { cseg_rollup_impl(seg, u, list.into(), len)? }
        };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_set_bytes`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_set_bytes(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads preagg header.
        let h = unsafe { &*seg_pagg_header_impl(seg)? };
        let b = if h.version > 2 {
            // SAFETY: `version > 2` has slot `ncols + 3`.
            unsafe { h.lagg_off((h.ncols as usize) + 3) }
        } else {
            0
        };
        // SAFETY: `out` is valid.
        unsafe { *out = b };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_run_bytes`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_run_bytes(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads preagg header.
        let h = unsafe { &*seg_pagg_header_impl(seg)? };
        let b = if h.version > 4 {
            // SAFETY: `version > 4` has slot `ncols + 7`.
            unsafe { h.lagg_off((h.ncols as usize) + 7) }
        } else {
            0
        };
        // SAFETY: `out` is valid.
        unsafe { *out = b };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_hll_bytes`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_hll_bytes(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads preagg header.
        let h = unsafe { &*seg_pagg_header_impl(seg)? };
        let b = if h.version > 6 {
            // SAFETY: `version > 6` has slot `ncols + 13`.
            unsafe { h.lagg_off((h.ncols as usize) + 13) }
        } else {
            0
        };
        // SAFETY: `out` is valid.
        unsafe { *out = b };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_preagg_bytes`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_preagg_bytes(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads preagg header.
        let h = unsafe { &*seg_pagg_header_impl(seg)? };
        let ncols = h.ncols as usize;
        // SAFETY: reads optional section byte sizes.
        let sb = if h.version > 2 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lagg_off`.
            unsafe { h.lagg_off(ncols + 3) }
        } else {
            0
        };
        let rb = if h.version > 4 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lagg_off`.
            unsafe { h.lagg_off(ncols + 7) }
        } else {
            0
        };
        let hb = if h.version > 6 {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lagg_off`.
            unsafe { h.lagg_off(ncols + 13) }
        } else {
            0
        };
        // SAFETY: `seg`, `seg.hdr`, `seg.priv_ptr` are valid.
        let total = unsafe {
            let s = &*seg;
            seg_sec_ref(s, SIFT_SEC_DICTIDX).len - ((*s.priv_ptr).pagg_end as u64) - sb - rb - hb
        };
        // SAFETY: `out` is valid.
        unsafe { *out = total };
        Ok(())
    })
}
