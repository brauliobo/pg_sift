//! INCLUDE attribute directory/block loading, zone pruning, and page masks.

use crate::guard::opt_slice;
use crate::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::seg_abi::{
    CDocMap, CSiftAttrBlock, CSiftAttrColHdr, CSiftAttrDirEntry, CSiftAttrRef, CSiftAttrTest,
    CSiftDocChunk, CSiftDocSBRef, CSiftSegment, SIFT_AT_EQ, SIFT_AT_GE, SIFT_AT_GT, SIFT_AT_IN,
    SIFT_AT_ISNULL, SIFT_AT_LE, SIFT_AT_LT, SIFT_AT_NE, SIFT_AT_NOT_IN, SIFT_AT_NOTNULL,
    SIFT_ATTR_MAXWIDTH, SIFT_ATTR_NOROWS, SIFT_ATTR_NOUNK, SIFT_ATTR_RAW, SIFT_AV_NULL,
    SIFT_AV_UNKNOWN, SIFT_BLK_PAGES, SIFT_KERN_PAD, SIFT_SB_PAGES, SIFT_SEGCACHE_ATTRDIR,
    SIFT_SEGFMT_ATTR, attr_row_bytes, r3_seg_segcache_get, r3_seg_segcache_has,
    r3_seg_segcache_ready,
};

use super::docmap::{docmap_rs, docref_rs};
use super::rows::{indexed_rs, sb_search_rs};
use super::{ATTR_POINT_MIN, ATTR_POINT_READS, seg_corrupt, seg_read_rs, window_grow};

unsafe fn attr_dir_ref(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    i: i64,
    col: usize,
    err: *mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    let stride = if dm.azones {
        size_of::<CSiftAttrDirEntry>()
    } else {
        size_of::<CSiftAttrRef>()
    };
    let bytes = (dm.nsb as usize) * (dm.ncols as usize) * stride;
    let pos = ((i as usize) * (dm.ncols as usize) + col) * stride;
    let off = dm.dir_off + u64::from(dm.nsb) * (size_of::<CSiftDocSBRef>() as u64);
    // SAFETY: `dm.adir` or `dm.atmp` is valid.
    unsafe {
        if !dm.adir.is_null() {
            return Ok(dm.adir.add(pos));
        }
        if seg.uncached
            || (bytes > ATTR_POINT_MIN
                && dm.areads < ATTR_POINT_READS
                && !r3_seg_segcache_has(&raw const seg.sr, SIFT_SEGCACHE_ATTRDIR, off, bytes))
        {
            dm.areads += 1;
            seg_read_rs(
                seg,
                off + pos as u64,
                stride,
                (&raw mut dm.atmp).cast(),
                err,
            )?;
            return Ok((&raw const dm.atmp).cast());
        }
        let mut dir: *mut c_void = ptr::null_mut();
        let mut handle: *mut c_void = ptr::null_mut();
        let mut hit = false;
        status_ok(r3_seg_segcache_get(
            seg,
            SIFT_SEGCACHE_ATTRDIR,
            off,
            bytes,
            &raw mut dir,
            &raw mut handle,
            &raw mut hit,
            err,
        ))?;
        if !hit {
            seg_read_rs(seg, off, bytes, dir, err)?;
            if !handle.is_null() {
                r3_seg_segcache_ready(handle);
            }
        }
        dm.adir = dir.cast();
        Ok(dm.adir.add(pos))
    }
}

unsafe fn attr_ref(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    i: i64,
    col: usize,
    err: *mut SiftErrBuf,
) -> Result<CSiftAttrRef, SiftStatus> {
    // SAFETY: `attr_dir_ref` returns at least `sizeof(CSiftAttrRef)` bytes.
    unsafe {
        let p = attr_dir_ref(seg, dm, i, col, err)?;
        let a = ptr::read_unaligned(p.cast::<CSiftAttrRef>());
        if a.off < dm.recs_end
            || (a.len as usize) < size_of::<CSiftAttrColHdr>()
            || (a.off & 3) != 0
            || a.off.saturating_add(u64::from(a.len)) > dm.dir_off
        {
            return Err(seg_corrupt(seg, c"INCLUDE record is outside records.", err));
        }
        Ok(a)
    }
}

unsafe fn attr_load(
    seg: &mut CSiftSegment,
    dm: &mut CDocMap,
    col: usize,
    err: *mut SiftErrBuf,
) -> Result<CSiftAttrColHdr, SiftStatus> {
    let i = dm.cur;
    if dm.acur[col] == i {
        return Ok(dm.ahdr[col]);
    }
    dm.acur[col] = -1;
    // SAFETY: `dm.ix` is valid.
    unsafe {
        let a = attr_ref(seg, dm, i, col, err)?;
        if (a.len as usize) > dm.arecap[col] {
            let cap = (a.len as usize).max(4096);
            window_grow(
                seg.mcxt,
                &mut dm.arec[col],
                &mut dm.arecap[col],
                cap,
                1,
                SIFT_KERN_PAD,
                err,
            )?;
        }
        seg_read_rs(seg, a.off, a.len as usize, dm.arec[col].cast(), err)?;
        ptr::write_bytes(dm.arec[col].add(a.len as usize), 0, SIFT_KERN_PAD);
        let h = ptr::read_unaligned(dm.arec[col].cast::<CSiftAttrColHdr>());
        dm.ahdr[col] = h;
        if (h.flags & SIFT_ATTR_NOROWS) == 0 {
            if h.width == 0 || (h.width > SIFT_ATTR_MAXWIDTH && h.width != SIFT_ATTR_RAW) {
                return Err(seg_corrupt(seg, c"INCLUDE record has invalid width.", err));
            }
            if dm.arow[col].is_null() {
                dm.arow[col] = crate::host::host_alloc_typed::<u32>(
                    seg.mcxt,
                    SIFT_SB_PAGES,
                    false,
                    false,
                    err,
                )?;
            }
            let ix = &*dm.ix;
            let mut off = size_of::<CSiftAttrColHdr>() as u64;
            for p in 0..SIFT_SB_PAGES {
                *dm.arow[col].add(p) = 0;
                if ix.rows[p].is_null() {
                    continue;
                }
                *dm.arow[col].add(p) = off as u32;
                off += attr_row_bytes(ix.rowlen[p] as usize, h.width);
            }
            if off > u64::from(a.len) {
                return Err(seg_corrupt(
                    seg,
                    c"INCLUDE record rows exceed record length.",
                    err,
                ));
            }
        }
        dm.acur[col] = i;
        Ok(h)
    }
}

fn set_meets_i64(set: &[i64], lo: i64, hi: i64) -> bool {
    if set.is_empty() || lo > hi {
        return false;
    }
    let idx = set.partition_point(|&x| x < lo);
    idx < set.len() && set[idx] <= hi
}

fn attr_test_pass(t: &CSiftAttrTest, state: u8, v: i64) -> bool {
    if state == SIFT_AV_UNKNOWN {
        return true;
    }
    if t.op == SIFT_AT_ISNULL {
        return state == SIFT_AV_NULL;
    }
    if state == SIFT_AV_NULL {
        return false;
    }
    // SAFETY: `t.set` holds `t.nset` sorted i64s when op is IN/NOT_IN.
    let set: &[i64] = unsafe { opt_slice(t.set, t.nset.max(0) as usize) };
    match t.op {
        SIFT_AT_EQ => v == t.v,
        SIFT_AT_NE => v != t.v,
        SIFT_AT_LT => v < t.v,
        SIFT_AT_LE => v <= t.v,
        SIFT_AT_GT => v > t.v,
        SIFT_AT_GE => v >= t.v,
        SIFT_AT_IN => set_meets_i64(set, v, v),
        SIFT_AT_NOT_IN => !set.is_empty() && !set_meets_i64(set, v, v),
        _ => true,
    }
}

fn zone_fails(t: &CSiftAttrTest, lo: i64, hi: i64) -> bool {
    let empty = hi < lo;
    // SAFETY: `t.set` holds `t.nset` sorted i64s when op is IN/NOT_IN.
    let set: &[i64] = unsafe { opt_slice(t.set, t.nset.max(0) as usize) };
    match t.op {
        SIFT_AT_EQ => empty || t.v < lo || t.v > hi,
        SIFT_AT_NE => empty || (lo == hi && t.v == lo),
        SIFT_AT_LT => empty || lo >= t.v,
        SIFT_AT_LE => empty || lo > t.v,
        SIFT_AT_GT => empty || hi <= t.v,
        SIFT_AT_GE => empty || hi < t.v,
        SIFT_AT_IN => empty || !set_meets_i64(set, lo, hi),
        SIFT_AT_NOT_IN => empty || set.is_empty() || (lo == hi && set_meets_i64(set, lo, lo)),
        SIFT_AT_NOTNULL => empty,
        _ => false,
    }
}

/// Decodes a single INCLUDE attribute value `(state, value)` from `CSiftAttrBlock`.
///
/// # Safety
/// `a.row[pg]` must be valid for `a.nslots[pg]` entries.
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub(crate) unsafe fn attr_block_get(a: &CSiftAttrBlock, pg: usize, slot: c_int) -> (u8, i64) {
    let row = a.row[pg];
    let nslots = a.nslots[pg];
    if row.is_null() || slot < 0 || slot >= nslots || a.norows {
        return (SIFT_AV_UNKNOWN, 0);
    }
    // SAFETY: caller guarantees `row` has valid encoded data for `nslots` entries.
    unsafe {
        if a.width == c_int::from(SIFT_ATTR_RAW) {
            let s = slot as usize;
            let v = ptr::read_unaligned(row.add(s * 8).cast::<i64>());
            (*row.add((nslots as usize) * 8 + s), v)
        } else {
            let bit_pos = (slot as u64) * (a.width as u64);
            let raw = ptr::read_unaligned(row.add((bit_pos >> 3) as usize).cast::<u64>());
            let code = (raw >> (bit_pos & 7)) & ((1u64 << (a.width as u32)) - 1);
            if code == 0 {
                (SIFT_AV_NULL, 0)
            } else if code == a.unk {
                (SIFT_AV_UNKNOWN, 0)
            } else {
                (0, (a.base as u64).wrapping_add(code).wrapping_sub(1) as i64)
            }
        }
    }
}

/* ---- Direct infallible exports ---- */

/// Exported directly as `sift_seg_attr_page_mask`.
///
/// # Safety
/// Caller guarantees valid `ab`, `test`, `mask[SIFT_OFFMASK_WORDS]`, and optional `unknown`.
pub unsafe extern "C" fn sift_seg_attr_page_mask(
    ab: *const CSiftAttrBlock,
    pg: c_int,
    test: *const CSiftAttrTest,
    mask: *mut u64,
    unknown: *mut u64,
) {
    // SAFETY: caller guarantees valid pointers.
    unsafe {
        if ab.is_null() || (*ab).row[pg as usize].is_null() {
            if !unknown.is_null() {
                for k in 0..SIFT_OFFMASK_WORDS {
                    *unknown.add(k) |= *mask.add(k);
                }
            }
            return;
        }
        let a = &*ab;
        let t = &*test;
        let row = a.row[pg as usize];
        let nslots = a.nslots[pg as usize];
        for k in 0..SIFT_OFFMASK_WORDS {
            let mut m = *mask.add(k);
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                let slot = (k * 64 + bit) as c_int;
                let mut v = 0i64;
                let st = if slot >= nslots || a.norows {
                    SIFT_AV_UNKNOWN
                } else if a.width == c_int::from(SIFT_ATTR_RAW) {
                    let s = slot as usize;
                    v = ptr::read_unaligned(row.add(s * 8).cast::<i64>());
                    *row.add((nslots as usize) * 8 + s)
                } else {
                    let bit_pos = (slot as u64) * (a.width as u64);
                    let raw = ptr::read_unaligned(row.add((bit_pos >> 3) as usize).cast::<u64>());
                    let code = (raw >> (bit_pos & 7)) & ((1u64 << (a.width as u32)) - 1);
                    if code == 0 {
                        SIFT_AV_NULL
                    } else if code == a.unk {
                        SIFT_AV_UNKNOWN
                    } else {
                        v = (a.base as u64).wrapping_add(code).wrapping_sub(1) as i64;
                        0
                    }
                };
                if !unknown.is_null() && st == SIFT_AV_UNKNOWN {
                    *unknown.add(k) |= 1u64 << bit;
                }
                if !attr_test_pass(t, st, v) {
                    *mask.add(k) &= !(1u64 << bit);
                }
                m &= m - 1;
            }
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_attr_ncols(
    seg: *mut CSiftSegment,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `seg` is valid.
    unsafe {
        let s = &mut *seg;
        if s.fmt < SIFT_SEGFMT_ATTR {
            *out = 0;
            return SiftStatus::Ok;
        }
        match docmap_rs(s, err) {
            Ok(dm) => {
                *out = (*dm).ncols as c_int;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_attr_excludes(
    seg: *mut CSiftSegment,
    sb: u32,
    tests: *const CSiftAttrTest,
    n: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        if s.fmt < SIFT_SEGFMT_ATTR {
            *out = false;
            return SiftStatus::Ok;
        }
        let dm = match docmap_rs(s, err) {
            Ok(d) => &mut *d,
            Err(st) => return st,
        };
        let i = match sb_search_rs(s, dm, sb, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if i == i64::from(dm.nsb) {
            *out = false;
            return SiftStatus::Ok;
        }
        match docref_rs(s, dm, i as u32, err) {
            Ok(r) if r.sb == sb => {}
            Ok(_) => {
                *out = false;
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
        for k in 0..(n.max(0) as usize) {
            let t = &*tests.add(k);
            if t.col < 0 || (t.col as u32) >= dm.ncols {
                continue;
            }
            let h = if dm.azones {
                let p = match attr_dir_ref(s, dm, i, t.col as usize, err) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                ptr::read_unaligned(p.add(size_of::<CSiftAttrRef>()).cast::<CSiftAttrColHdr>())
            } else {
                let a = match attr_ref(s, dm, i, t.col as usize, err) {
                    Ok(a) => a,
                    Err(st) => return st,
                };
                let mut hdr = CSiftAttrColHdr::default();
                if let Err(st) = seg_read_rs(
                    s,
                    a.off,
                    size_of::<CSiftAttrColHdr>(),
                    (&raw mut hdr).cast(),
                    err,
                ) {
                    return st;
                }
                hdr
            };
            if (h.flags & (SIFT_ATTR_NOROWS | SIFT_ATTR_NOUNK)) == SIFT_ATTR_NOUNK {
                let hi = if h.width == SIFT_ATTR_RAW {
                    h.unk as i64
                } else if h.unk < 2 {
                    -1
                } else {
                    (h.base as u64).wrapping_add(h.unk).wrapping_sub(2) as i64
                };
                if zone_fails(t, h.base, hi) {
                    *out = true;
                    return SiftStatus::Ok;
                }
            }
        }
        *out = false;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_block_attr(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    block: c_int,
    want: u32,
    col: c_int,
    out: *mut CSiftAttrBlock,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    unsafe {
        let s = &mut *seg;
        let dm = match indexed_rs(s, &*dc, err) {
            Ok(d) => &mut *d,
            Err(st) => return st,
        };
        let h = match attr_load(s, dm, col as usize, err) {
            Ok(h) => h,
            Err(st) => return st,
        };
        let ab = &mut *out;
        ab.base = h.base;
        ab.unk = h.unk;
        ab.width = c_int::from(h.width);
        ab.norows = (h.flags & SIFT_ATTR_NOROWS) != 0;
        let ix = &*dm.ix;
        for pg in 0..SIFT_BLK_PAGES {
            let page = (block as usize) * SIFT_BLK_PAGES + pg;
            ab.row[pg] = if !ab.norows && ((want >> pg) & 1) != 0 && !ix.rows[page].is_null() {
                dm.arec[col as usize].add(*dm.arow[col as usize].add(page) as usize)
            } else {
                ptr::null()
            };
            ab.nslots[pg] = c_int::from(ix.rowlen[page]);
        }
    }
    SiftStatus::Ok
}
