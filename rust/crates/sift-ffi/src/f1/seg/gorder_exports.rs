//! FFI entrypoints for Format 1 global order head, string, group, and seekable readers.

use core::ffi::{c_char, c_int};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f1::common::align8;
use crate::f1::seg::gorder_sub::{
    cseg_gorder_has_impl, cseg_gorder_str_impl, gorder_group_view, plain_get, plain_leaf,
    pos_resolve, seek_fence, seek_load, seek_window, seg_gord_dirent_impl, seg_gord_leaf_impl,
    seg_gord_strs_impl, window_set,
};
use crate::f1::seg::{
    GOrdLeafC, SIFT_CGORD_CAP, SIFT_CGORD_POS, SIFT_CGORD_POS_FIRST, SIFT_CGORD_SEEK,
    SIFT_CGORD_SUB, SIFT_COL_PAD, SiftCGOrdBufC, SiftColSegmentC, cgord_chunk_rows, seg_corrupt,
    sift_r3_cseg_gorder_group_at, sift_r3_cseg_gorder_ngroups, sift_r3_cseg_gorder_range,
    sift_r3_seg_gord_addrs, sift_r3_seg_gord_seek, sift_r3_seg_read,
};
use crate::table::col::gorder_dec::sift_cgord_decode_addrs;
use crate::table::col::gorder_meta::sift_cgord_str_order;
use crate::table::col::gorder_read::{
    SiftCGOrdSeekC, sift_cgord_pos_decode, sift_cgord_seek_fence,
};
use crate::table::col::gorder_seek::SiftCGOrdDirC;
use crate::table::host_helpers::host_alloc;

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `sift_cseg_gorder_collation`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_collation(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let cid =
            unsafe { seg_gord_leaf_impl(seg, col)? }.map_or(0, |g| unsafe { (*g).hdr.collid });
        // SAFETY: `out` is valid.
        unsafe { *out = cid };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_str`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_str(
    seg: *mut SiftColSegmentC,
    col: c_int,
    r: u32,
    len: *mut u32,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { cseg_gorder_str_impl(seg, col, r, &mut *len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_strrank`.
///
/// # Safety
/// `seg`, `s`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_strrank(
    seg: *mut SiftColSegmentC,
    col: c_int,
    s: *const c_char,
    slen: u32,
    after: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads global order header.
        let Some(g) = (unsafe { seg_gord_leaf_impl(seg, col)? }) else {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has no strings."
            )));
        };
        // SAFETY: `g` is valid.
        if unsafe { (*g).hdr.strbytes } == 0 {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has no strings."
            )));
        }
        // SAFETY: ensures `g.nstr` is loaded.
        let _ = unsafe { seg_gord_strs_impl(seg, g, col)? };
        // SAFETY: `g` is valid.
        let (collid, mut hi) = unsafe { ((*g).hdr.collid, (*g).nstr) };
        let mut lo = 0u32;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut rlen = 0u32;
            // SAFETY: reads string of rank `mid`.
            let rstr = unsafe { cseg_gorder_str_impl(seg, col, mid, &mut rlen)? };
            // SAFETY: `sift_cgord_str_order` is a Rust FFI helper.
            let cmp = unsafe { sift_cgord_str_order(rstr, rlen, s, slen, collid) };
            let go_right = if after { cmp <= 0 } else { cmp < 0 };
            if go_right {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = lo };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_has`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_has(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let ok = unsafe { cseg_gorder_has_impl(seg, col)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_grouped_by`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_grouped_by(
    seg: *mut SiftColSegmentC,
    col: c_int,
    gcol: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let ok = unsafe { gorder_group_view(seg, col, gcol)? } >= 0;
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_tids_group`.
///
/// # Safety
/// `seg`, `tids`, `ntids`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_tids_group(
    seg: *mut SiftColSegmentC,
    col: c_int,
    gcol: c_int,
    group: i64,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: finds grouped slot.
        let slot = unsafe { gorder_group_view(seg, col, gcol)? };
        if slot < 0 {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: allocates `SiftCGOrdBufC` on heap (25 KB) to keep stack frame small.
        let mut memo = Box::new(unsafe { core::mem::zeroed::<SiftCGOrdBufC>() });
        memo.at = u32::MAX;
        let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
        crate::guard::host_try(|eb| {
            // SAFETY: gets group entry range.
            unsafe {
                sift_r3_cseg_gorder_range(seg, slot, group, &mut vs, &mut ve, &mut ns, &mut ne, eb)
            }
        })?;
        let (mut a, mut b) = (0u32, 0u32);
        if lo <= hi && vs < ve {
            crate::guard::host_try(|eb| {
                // SAFETY: seeks lower and upper bounds inside group run.
                unsafe {
                    sift_r3_seg_gord_seek(seg, slot, vs, ve, lo, false, &mut *memo, &mut a, eb)
                }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: seeks upper bound.
                unsafe { sift_r3_seg_gord_seek(seg, slot, a, ve, hi, true, &mut *memo, &mut b, eb) }
            })?;
        }
        if b - a > limit {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: reads addresses into sorted output array.
        unsafe {
            emit_sorted_tids((b - a) as usize, tids, ntids, out, |t, n| {
                crate::guard::host_try(|eb| {
                    sift_r3_seg_gord_addrs(seg, slot, a, b, &mut *memo, t, n, eb)
                })
            })
        }
    })
}

unsafe fn find_group_slot(
    seg: *mut SiftColSegmentC,
    gcol: c_int,
) -> Result<c_int, sift_host::SiftError> {
    // SAFETY: `seg.schema` is valid.
    let ncols = unsafe { (*(*seg).schema).ncols };
    for col in 0..ncols {
        // SAFETY: searches for any leaf grouped by `gcol`.
        let slot = unsafe { gorder_group_view(seg, col, gcol)? };
        if slot >= 0 {
            return Ok(slot);
        }
    }
    Ok(-1)
}

unsafe fn emit_sorted_tids(
    cap: usize,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
    fill: impl FnOnce(*mut u64, &mut u32) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: allocates output TID array in caller's current context.
    let t: *mut u64 = unsafe { host_alloc(ptr::null_mut(), cap.max(1) * 8, 8, false) }.cast();
    let mut n = 0u32;
    fill(t, &mut n)?;
    if n > 1 {
        // SAFETY: `t` has `n` valid u64 entries.
        unsafe { core::slice::from_raw_parts_mut(t, n as usize) }.sort_unstable();
    }
    // SAFETY: writes outputs.
    unsafe {
        *tids = t;
        *ntids = n;
        *out = true;
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_gorder_tids_groups`.
///
/// # Safety
/// `seg`, `set`, `tids`, `ntids`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_tids_groups(
    seg: *mut SiftColSegmentC,
    gcol: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: finds a leaf grouped by `gcol`.
        let slot = unsafe { find_group_slot(seg, gcol)? };
        if slot < 0 {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        let mut total = 0u32;
        for k in 0..(nset as usize) {
            let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
            // SAFETY: `k < nset`.
            let gv = unsafe { *set.add(k) };
            crate::guard::host_try(|eb| {
                // SAFETY: queries group span.
                unsafe {
                    sift_r3_cseg_gorder_range(seg, slot, gv, &mut vs, &mut ve, &mut ns, &mut ne, eb)
                }
            })?;
            total += (ve - vs) + (ne - ns);
            if total > limit {
                // SAFETY: `out` is valid.
                unsafe { *out = false };
                return Ok(());
            }
        }
        // SAFETY: allocates `SiftCGOrdBufC` on heap.
        let mut memo = Box::new(unsafe { core::mem::zeroed::<SiftCGOrdBufC>() });
        memo.at = u32::MAX;
        // SAFETY: reads value and null addresses for all groups in `set`.
        unsafe {
            emit_sorted_tids(total as usize, tids, ntids, out, |t, n| {
                for k in 0..(nset as usize) {
                    let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
                    let gv = *set.add(k);
                    crate::guard::host_try(|eb| {
                        sift_r3_cseg_gorder_range(
                            seg, slot, gv, &mut vs, &mut ve, &mut ns, &mut ne, eb,
                        )
                    })?;
                    crate::guard::host_try(|eb| {
                        sift_r3_seg_gord_addrs(seg, slot, vs, ve, &mut *memo, t, n, eb)
                    })?;
                    crate::guard::host_try(|eb| {
                        sift_r3_seg_gord_addrs(seg, slot, ns, ne, &mut *memo, t, n, eb)
                    })?;
                }
                Ok(())
            })
        }
    })
}

/// FFI entrypoint for `sift_cseg_gorder_tids_group_range`.
///
/// # Safety
/// `seg`, `tids`, `ntids`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_gorder_tids_group_range(
    seg: *mut SiftColSegmentC,
    gcol: c_int,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: finds a leaf grouped by `gcol`.
        let slot = unsafe { find_group_slot(seg, gcol)? };
        if slot < 0 {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        let mut end = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: reads group count.
            unsafe { sift_r3_cseg_gorder_ngroups(seg, slot, &mut end, eb) }
        })?;
        let mut a = 0u32;
        let mut b = end;
        while a < b {
            let mid = a + (b - a) / 2;
            let (mut gv, mut x1, mut x2, mut x3, mut x4) = (0i64, 0u32, 0u32, 0u32, 0u32);
            crate::guard::host_try(|eb| {
                // SAFETY: reads group value at `mid`.
                unsafe {
                    sift_r3_cseg_gorder_group_at(
                        seg, slot, mid, &mut gv, &mut x1, &mut x2, &mut x3, &mut x4, eb,
                    )
                }
            })?;
            if gv < lo {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        let mut hi_b = end;
        b = a;
        while b < hi_b {
            let mid = b + (hi_b - b) / 2;
            let (mut gv, mut x1, mut x2, mut x3, mut x4) = (0i64, 0u32, 0u32, 0u32, 0u32);
            crate::guard::host_try(|eb| {
                // SAFETY: reads group value at `mid`.
                unsafe {
                    sift_r3_cseg_gorder_group_at(
                        seg, slot, mid, &mut gv, &mut x1, &mut x2, &mut x3, &mut x4, eb,
                    )
                }
            })?;
            if gv <= hi {
                b = mid + 1;
            } else {
                hi_b = mid;
            }
        }
        let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
        if a < b {
            let (mut g, mut x, mut y) = (0i64, 0u32, 0u32);
            crate::guard::host_try(|eb| {
                // SAFETY: gets start of range from group `a`.
                unsafe {
                    sift_r3_cseg_gorder_group_at(
                        seg, slot, a, &mut g, &mut vs, &mut x, &mut ns, &mut y, eb,
                    )
                }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: gets end of range from group `b - 1`.
                unsafe {
                    sift_r3_cseg_gorder_group_at(
                        seg,
                        slot,
                        b - 1,
                        &mut g,
                        &mut x,
                        &mut ve,
                        &mut y,
                        &mut ne,
                        eb,
                    )
                }
            })?;
        }
        let total = (ve - vs) + (ne - ns);
        if total > limit {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: allocates `SiftCGOrdBufC` on heap.
        let mut memo = Box::new(unsafe { core::mem::zeroed::<SiftCGOrdBufC>() });
        memo.at = u32::MAX;
        // SAFETY: reads value and null addresses into sorted output array.
        unsafe {
            emit_sorted_tids(total as usize, tids, ntids, out, |t, n| {
                crate::guard::host_try(|eb| {
                    sift_r3_seg_gord_addrs(seg, slot, vs, ve, &mut *memo, t, n, eb)
                })?;
                crate::guard::host_try(|eb| {
                    sift_r3_seg_gord_addrs(seg, slot, ns, ne, &mut *memo, t, n, eb)
                })
            })
        }
    })
}

/// FFI entrypoint for `seg_gord_seek_fill`.
///
/// # Safety
/// `seg`, `g`, `d`, `buf`, and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_gord_seek_fill(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    d: *const SiftCGOrdDirC,
    p: u32,
    w: u32,
    buf: *mut SiftCGOrdBufC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `g`, `d`, and `buf` are valid.
        let gr = unsafe { &*g };
        // SAFETY: `d` is valid and properly aligned per caller contract.
        let dr = unsafe { &*d };
        // SAFETY: `buf` is valid and properly aligned per caller contract.
        let br = unsafe { &mut *buf };
        let pe = p - c * gr.hdr.crows;
        if br.at == c * gr.hdr.crows
            && !br.compact
            && pe.wrapping_sub(br.afrom) < br.an
            && (w != u32::MAX || br.an == br.rows)
        {
            return Ok(());
        }
        // SAFETY: zero-init `SiftCGOrdSeekC` and load chunk.
        let mut s: SiftCGOrdSeekC = unsafe { core::mem::zeroed() };
        // SAFETY: loads chunk bytes.
        let _raw = unsafe { seek_load(seg, gr, col, c, dr, &mut s, false)? };
        if s.ab.is_null() {
            let more = br.at == c * gr.hdr.crows && !br.compact;
            let n = w.min(if more {
                (2 * br.an).min(SIFT_CGORD_SUB as u32)
            } else {
                SIFT_CGORD_POS_FIRST
            });
            let (e0, e1) = if w == u32::MAX {
                (0, s.m)
            } else if br.desc {
                ((pe + 1).saturating_sub(n), pe + 1)
            } else {
                (pe, s.m.min(pe + n.max(1)))
            };
            // SAFETY: resolves positions into `br`.
            unsafe {
                pos_resolve(
                    seg,
                    col,
                    &s,
                    e0,
                    e1,
                    br.key.as_mut_ptr(),
                    br.addr.as_mut_ptr(),
                )?
            };
            window_set(gr, c, s.m, e0, e1, br);
            return Ok(());
        }
        let (b0, b1) = if w == u32::MAX {
            (0, s.nb)
        } else if br.desc {
            (
                (pe + 1).saturating_sub(w) / SIFT_CGORD_SUB as u32,
                pe / SIFT_CGORD_SUB as u32 + 1,
            )
        } else {
            (
                pe / SIFT_CGORD_SUB as u32,
                s.nb.min((pe + w.max(1) - 1) / SIFT_CGORD_SUB as u32 + 1),
            )
        };
        // SAFETY: decodes sub-blocks `[b0, b1)` into `br`.
        unsafe { seek_window(gr, col, c, &s, b0, b1, br) }
    })
}

/// FFI entrypoint for `seg_gord_seek_seek`.
///
/// # Safety
/// `seg`, `g`, `d`, `memo`, `out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_seg_gord_seek_seek(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    d: *const SiftCGOrdDirC,
    from: u32,
    to: u32,
    key: i64,
    after: bool,
    memo: *mut SiftCGOrdBufC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `g`, `d`, and `memo` are valid.
        let gr = unsafe { &*g };
        // SAFETY: `d` is valid and properly aligned per caller contract.
        let dr = unsafe { &*d };
        // SAFETY: `memo` is valid and properly aligned per caller contract.
        let mr = unsafe { &mut *memo };
        let base = c * gr.hdr.crows;
        // SAFETY: zero-init `SiftCGOrdSeekC` and load chunk.
        let mut s: SiftCGOrdSeekC = unsafe { core::mem::zeroed() };
        // SAFETY: loads chunk.
        let _raw = unsafe { seek_load(seg, gr, col, c, dr, &mut s, true)? };
        // SAFETY: finds target sub-block.
        let b = unsafe {
            seek_fence(
                seg,
                col,
                &s,
                (from - base) / SIFT_CGORD_SUB as u32 + 1,
                (to - 1 - base) / SIFT_CGORD_SUB as u32 + 1,
                key,
                after,
            )?
        } - 1;
        let end = to.min(base + (b + 1) * SIFT_CGORD_SUB as u32);
        if s.ab.is_null() {
            let mut lo = from.max(base + b * SIFT_CGORD_SUB as u32) - base;
            let mut hi = end - base;
            let mut pos = [0i64; SIFT_CGORD_CAP];
            // SAFETY: opens backing plain leaf and decodes sub-block `b`.
            let pg = unsafe { plain_leaf(seg, col)? };
            // SAFETY: `seg.schema` is valid.
            let pcol = col - unsafe { (*(*seg).schema).ncols };
            // SAFETY: decodes sub-block `b` positions.
            unsafe { sift_cgord_pos_decode(&s, b, pos.as_mut_ptr()) };
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                // SAFETY: looks up key at `pos[mid]`.
                let (k, _) = unsafe { plain_get(seg, pg, pcol, pos[mid as usize] as u64)? };
                if if after { k <= key } else { k < key } {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            // SAFETY: `out` is valid.
            unsafe { *out = base + lo };
            return Ok(());
        }
        // SAFETY: decodes sub-block `b` into `mr`.
        unsafe { seek_window(gr, col, c, &s, b, b + 1, mr)? };
        let start = from.max(base + b * SIFT_CGORD_SUB as u32);
        let mut ans = end;
        for i in start..end {
            let kv = mr.key[(i - base) as usize];
            if if after { kv > key } else { kv >= key } {
                ans = i;
                break;
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = ans };
        Ok(())
    })
}

/// FFI entrypoint for `seg_gord_seek_before`.
///
/// # Safety
/// `seg`, `g`, `memo`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_seg_gord_seek_before(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    mv: u32,
    v: i64,
    desc: bool,
    memo: *mut SiftCGOrdBufC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: reads directory entry `c`.
        let d = unsafe { seg_gord_dirent_impl(seg, g, col, c)? };
        // SAFETY: `g` and `memo` are valid.
        let gr = unsafe { &*g };
        // SAFETY: `memo` is valid and properly aligned per caller contract.
        let mr = unsafe { &mut *memo };
        // SAFETY: zero-init `SiftCGOrdSeekC` and load chunk.
        let mut s: SiftCGOrdSeekC = unsafe { core::mem::zeroed() };
        // SAFETY: loads chunk.
        let _raw = unsafe { seek_load(seg, gr, col, c, &d, &mut s, true)? };
        // SAFETY: `sift_cgord_seek_fence` is a Rust FFI helper.
        let b =
            unsafe { sift_cgord_seek_fence(&s, 1, mv.div_ceil(SIFT_CGORD_SUB as u32), v, desc) }
                - 1;
        let end = mv.min((b + 1) * SIFT_CGORD_SUB as u32);
        // SAFETY: decodes sub-block `b` into `mr`.
        unsafe { seek_window(gr, col, c, &s, b, b + 1, mr)? };
        let mut i = b * SIFT_CGORD_SUB as u32;
        while i < end {
            let kv = mr.key[i as usize];
            if if desc { kv > v } else { kv >= v } {
                break;
            }
            i += 1;
        }
        // SAFETY: `out` is valid.
        unsafe { *out = i };
        Ok(())
    })
}

/// FFI entrypoint for `seg_gord_pos_head`.
///
/// # Safety
/// `seg`, `g`, `d`, `key`, `addr`, `out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_seg_gord_pos_head(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    d: *const SiftCGOrdDirC,
    w: u32,
    key: *mut i64,
    addr: *mut u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: zero-init `SiftCGOrdSeekC` and load chunk.
        let mut s: SiftCGOrdSeekC = unsafe { core::mem::zeroed() };
        // SAFETY: `g` and `d` are valid.
        let _raw = unsafe { seek_load(seg, &*g, col, c, &*d, &mut s, false)? };
        let take = w.min(s.m);
        // SAFETY: resolves first `take` positions.
        unsafe { pos_resolve(seg, col, &s, 0, take, key, addr)? };
        // SAFETY: `out` is valid.
        unsafe { *out = take };
        Ok(())
    })
}

/// FFI entrypoint for `seg_gord_plain_addrs`.
///
/// # Safety
/// `seg`, `g`, `d`, `buf`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_seg_gord_plain_addrs(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    d: *const SiftCGOrdDirC,
    buf: *mut SiftCGOrdBufC,
    from: u32,
    to: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `g`, `d`, and `buf` are valid.
        let gr = unsafe { &*g };
        // SAFETY: `d` is valid and properly aligned per caller contract.
        let dr = unsafe { &*d };
        // SAFETY: `buf` is valid and properly aligned per caller contract.
        let br = unsafe { &mut *buf };
        let m = cgord_chunk_rows(&gr.hdr, c);
        if (dr.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0
            || br.at != c * gr.hdr.crows
            || br.compact
            || br.rows != m
            || br.kfrom != 0
            || br.kn < m
        {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        let klen8 = align8(dr.klen as usize);
        let alen8 = align8(dr.alen as usize);
        let mut raw = vec![0u8; alen8 + SIFT_COL_PAD];
        crate::guard::host_try(|eb| {
            // SAFETY: reads address payload bytes.
            unsafe {
                sift_r3_seg_read(
                    seg,
                    gr.at + u64::from(dr.off) + (klen8 as u64),
                    alen8,
                    raw.as_mut_ptr().cast(),
                    eb,
                )
            }
        })?;
        let mut a0 = from;
        // SAFETY: decodes addresses for `[from, to)`.
        if !unsafe {
            sift_cgord_decode_addrs(
                (*seg).mcxt,
                raw.as_ptr(),
                dr.alen,
                dr.pad,
                m,
                br.key.as_ptr(),
                &mut a0,
                to,
                br.addr.as_mut_ptr(),
            )
        } {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has a malformed chunk {c}."
            )));
        }
        br.afrom = from;
        br.an = to - from;
        // SAFETY: `out` is valid.
        unsafe { *out = true };
        Ok(())
    })
}
