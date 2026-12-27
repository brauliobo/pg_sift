//! FFI entrypoints for Format 1 global order head, string, group, and seekable readers.

use crate::seg::core::seg_read_impl;
use crate::seg::gorder::core::cseg_gorder_group_at_impl;
use core::ffi::{c_char, c_int};
use core::ptr;

use crate::common::align8;
use crate::seg::gorder::sub::cseg_gorder_has_impl;
use crate::seg::gorder::sub::cseg_gorder_str_impl;
use crate::seg::gorder::sub::gorder_group_view;
use crate::seg::gorder::sub::plain_get;
use crate::seg::gorder::sub::plain_leaf;
use crate::seg::gorder::sub::pos_resolve;
use crate::seg::gorder::sub::seek_fence;
use crate::seg::gorder::sub::seek_load;
use crate::seg::gorder::sub::seek_window;
use crate::seg::gorder::sub::seg_gord_dirent_impl;
use crate::seg::gorder::sub::seg_gord_leaf_impl;
use crate::seg::gorder::sub::seg_gord_strs_impl;
use crate::seg::gorder::sub::window_set;
use crate::seg::{
    GOrdLeafC, SIFT_CGORD_CAP, SIFT_CGORD_POS, SIFT_CGORD_POS_FIRST, SIFT_CGORD_SEEK,
    SIFT_CGORD_SUB, SIFT_COL_PAD, SiftCGOrdBufC, SiftColSegmentC, cgord_chunk_rows, seg_corrupt,
    sift_r3_cseg_gorder_ngroups, sift_r3_cseg_gorder_range, sift_r3_seg_gord_addrs,
    sift_r3_seg_gord_seek,
};
use crate::table::col::gorder::dec::sift_cgord_decode_addrs;
use crate::table::col::gorder::meta::sift_cgord_str_order;
use crate::table::col::gorder::read::{
    SiftCGOrdSeekC, sift_cgord_pos_decode, sift_cgord_seek_fence,
};
use crate::table::col::gorder::seek::SiftCGOrdDirC;
use crate::table::host_helpers::host_alloc;

/* ---------- FFI entrypoints ---------- */

/// FFI entrypoint for `sift_cseg_gorder_collation`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_collation(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` is valid.
    let cid = unsafe { seg_gord_leaf_impl(seg, col)? }.map_or(0, |g| unsafe { (*g).hdr.collid });
    // SAFETY: `out` is valid.
    unsafe { *out = cid };
    Ok(())
}

/// FFI entrypoint for `sift_cseg_gorder_str`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_str(
    seg: *mut SiftColSegmentC,
    col: c_int,
    r: u32,
    len: *mut u32,
    out: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` and `len` are valid.
    let p = unsafe { cseg_gorder_str_impl(seg, col, r, &mut *len)? };
    // SAFETY: `out` is valid.
    unsafe { *out = p };
    Ok(())
}

/// # Safety
/// `seg`, `s`, `out` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_strrank(
    seg: *mut SiftColSegmentC,
    col: c_int,
    s: *const c_char,
    slen: u32,
    after: bool,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some(g) = seg_gord_leaf_impl(seg, col)? else {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has no strings."
            )));
        };
        if (*g).hdr.strbytes == 0 {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has no strings."
            )));
        }
        let _ = seg_gord_strs_impl(seg, g, col)?;
        let (collid, mut hi) = ((*g).hdr.collid, (*g).nstr);
        let mut lo = 0u32;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut rlen = 0u32;
            let rstr = cseg_gorder_str_impl(seg, col, mid, &mut rlen)?;
            let cmp = sift_cgord_str_order(rstr, rlen, s, slen, collid);
            let go_right = if after { cmp <= 0 } else { cmp < 0 };
            if go_right {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        *out = lo;
        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_gorder_has`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_has(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` is valid.
    let ok = unsafe { cseg_gorder_has_impl(seg, col)? };
    // SAFETY: `out` is valid.
    unsafe { *out = ok };
    Ok(())
}

/// FFI entrypoint for `sift_cseg_gorder_grouped_by`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_grouped_by(
    seg: *mut SiftColSegmentC,
    col: c_int,
    gcol: c_int,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` is valid.
    let ok = unsafe { gorder_group_view(seg, col, gcol)? } >= 0;
    // SAFETY: `out` is valid.
    unsafe { *out = ok };
    Ok(())
}

/// FFI entrypoint for `sift_cseg_gorder_tids_group`.
///
/// # Safety
/// `seg`, `tids`, `ntids`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_tids_group(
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
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let slot = gorder_group_view(seg, col, gcol)?;
        if slot < 0 {
            *out = false;
            return Ok(());
        }
        let mut memo = Box::new(core::mem::zeroed::<SiftCGOrdBufC>());
        memo.at = u32::MAX;
        let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
        sift_r3_cseg_gorder_range(seg, slot, group, &mut vs, &mut ve, &mut ns, &mut ne)?;
        let (mut a, mut b) = (0u32, 0u32);
        if lo <= hi && vs < ve {
            sift_r3_seg_gord_seek(seg, slot, vs, ve, lo, false, &mut *memo, &mut a)?;
            sift_r3_seg_gord_seek(seg, slot, a, ve, hi, true, &mut *memo, &mut b)?;
        }
        if b - a > limit {
            *out = false;
            return Ok(());
        }

        emit_sorted_tids((b - a) as usize, tids, ntids, out, |t, n| {
            sift_r3_seg_gord_addrs(seg, slot, a, b, &mut *memo, t, n)
        })
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let t: *mut u64 = host_alloc(ptr::null_mut(), cap.max(1) * 8, 8, false).cast();
        let mut n = 0u32;
        fill(t, &mut n)?;
        if n > 1 {
            core::slice::from_raw_parts_mut(t, n as usize).sort_unstable();
        }

        *tids = t;
        *ntids = n;
        *out = true;

        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_gorder_tids_groups`.
///
/// # Safety
/// `seg`, `set`, `tids`, `ntids`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_tids_groups(
    seg: *mut SiftColSegmentC,
    gcol: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let slot = find_group_slot(seg, gcol)?;
        if slot < 0 {
            *out = false;
            return Ok(());
        }
        let mut total = 0u32;
        for k in 0..(nset as usize) {
            let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
            let gv = *set.add(k);
            sift_r3_cseg_gorder_range(seg, slot, gv, &mut vs, &mut ve, &mut ns, &mut ne)?;
            total += (ve - vs) + (ne - ns);
            if total > limit {
                *out = false;
                return Ok(());
            }
        }
        let mut memo = Box::new(core::mem::zeroed::<SiftCGOrdBufC>());
        memo.at = u32::MAX;

        emit_sorted_tids(total as usize, tids, ntids, out, |t, n| {
            for k in 0..(nset as usize) {
                let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
                let gv = *set.add(k);
                { sift_r3_cseg_gorder_range(seg, slot, gv, &mut vs, &mut ve, &mut ns, &mut ne) }?;
                sift_r3_seg_gord_addrs(seg, slot, vs, ve, &mut *memo, t, n)?;
                sift_r3_seg_gord_addrs(seg, slot, ns, ne, &mut *memo, t, n)?;
            }
            Ok(())
        })
    }
}

/// FFI entrypoint for `sift_cseg_gorder_tids_group_range`.
///
/// # Safety
/// `seg`, `tids`, `ntids`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_tids_group_range(
    seg: *mut SiftColSegmentC,
    gcol: c_int,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    ntids: *mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let slot = find_group_slot(seg, gcol)?;
        if slot < 0 {
            *out = false;
            return Ok(());
        }
        let end = sift_pg_base::guard::result_out(0u32, |output| {
            sift_r3_cseg_gorder_ngroups(seg, slot, output)
        })?;
        let mut a = 0u32;
        let mut b = end;
        while a < b {
            let mid = a + (b - a) / 2;
            let (mut gv, mut x1, mut x2, mut x3, mut x4) = (0i64, 0u32, 0u32, 0u32, 0u32);

            cseg_gorder_group_at_impl(seg, slot, mid, &mut gv, &mut x1, &mut x2, &mut x3, &mut x4)?;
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

            cseg_gorder_group_at_impl(seg, slot, mid, &mut gv, &mut x1, &mut x2, &mut x3, &mut x4)?;
            if gv <= hi {
                b = mid + 1;
            } else {
                hi_b = mid;
            }
        }
        let (mut vs, mut ve, mut ns, mut ne) = (0u32, 0u32, 0u32, 0u32);
        if a < b {
            let (mut g, mut x, mut y) = (0i64, 0u32, 0u32);

            cseg_gorder_group_at_impl(seg, slot, a, &mut g, &mut vs, &mut x, &mut ns, &mut y)?;

            cseg_gorder_group_at_impl(seg, slot, b - 1, &mut g, &mut x, &mut ve, &mut y, &mut ne)?;
        }
        let total = (ve - vs) + (ne - ns);
        if total > limit {
            *out = false;
            return Ok(());
        }
        let mut memo = Box::new(core::mem::zeroed::<SiftCGOrdBufC>());
        memo.at = u32::MAX;

        emit_sorted_tids(total as usize, tids, ntids, out, |t, n| {
            sift_r3_seg_gord_addrs(seg, slot, vs, ve, &mut *memo, t, n)?;
            sift_r3_seg_gord_addrs(seg, slot, ns, ne, &mut *memo, t, n)
        })
    }
}

/// # Safety
/// `seg`, `g`, `d`, `buf`, and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_gord_seek_fill(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    dr: &SiftCGOrdDirC,
    p: u32,
    w: u32,
    buf: *mut SiftCGOrdBufC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (gr, br) = (&*g, &mut *buf);
        let pe = p - c * gr.hdr.crows;
        if br.at == c * gr.hdr.crows
            && !br.compact
            && pe.wrapping_sub(br.afrom) < br.an
            && (w != u32::MAX || br.an == br.rows)
        {
            return Ok(());
        }
        let mut s: SiftCGOrdSeekC = core::mem::zeroed();
        let _raw = seek_load(seg, gr, col, c, dr, &mut s, false)?;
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

            pos_resolve(
                seg,
                col,
                &s,
                e0,
                e1,
                br.key.as_mut_ptr(),
                br.addr.as_mut_ptr(),
            )?;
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
        seek_window(gr, col, c, &s, b0, b1, br)
    }
}

/// # Safety
/// `seg`, `g`, `d`, `memo`, `out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_seg_gord_seek_seek(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    dr: &SiftCGOrdDirC,
    from: u32,
    to: u32,
    key: i64,
    after: bool,
    memo: *mut SiftCGOrdBufC,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (gr, mr) = (&*g, &mut *memo);
        let base = c * gr.hdr.crows;
        let mut s: SiftCGOrdSeekC = core::mem::zeroed();
        let _raw = seek_load(seg, gr, col, c, dr, &mut s, true)?;
        let b = seek_fence(
            seg,
            col,
            &s,
            (from - base) / SIFT_CGORD_SUB as u32 + 1,
            (to - 1 - base) / SIFT_CGORD_SUB as u32 + 1,
            key,
            after,
        )? - 1;
        let end = to.min(base + (b + 1) * SIFT_CGORD_SUB as u32);
        if s.ab.is_null() {
            let mut lo = from.max(base + b * SIFT_CGORD_SUB as u32) - base;
            let mut hi = end - base;
            let mut pos = [0i64; SIFT_CGORD_CAP];
            let pg = plain_leaf(seg, col)?;
            let pcol = col - (*(*seg).schema).ncols;
            sift_cgord_pos_decode(&s, b, pos.as_mut_ptr());
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let (k, _) = plain_get(seg, pg, pcol, pos[mid as usize] as u64)?;
                if if after { k <= key } else { k < key } {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            *out = base + lo;
            return Ok(());
        }
        seek_window(gr, col, c, &s, b, b + 1, mr)?;
        let start = from.max(base + b * SIFT_CGORD_SUB as u32);
        let mut ans = end;
        for i in start..end {
            let kv = mr.key[(i - base) as usize];
            if if after { kv > key } else { kv >= key } {
                ans = i;
                break;
            }
        }
        *out = ans;
        Ok(())
    }
}

/// # Safety
/// `seg`, `g`, `memo`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_gord_seek_before(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    mv: u32,
    v: i64,
    desc: bool,
    memo: *mut SiftCGOrdBufC,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d = seg_gord_dirent_impl(seg, g, col, c)?;
        let (gr, mr) = (&*g, &mut *memo);
        let mut s: SiftCGOrdSeekC = core::mem::zeroed();
        let _raw = seek_load(seg, gr, col, c, &d, &mut s, true)?;
        let b = sift_cgord_seek_fence(&s, 1, mv.div_ceil(SIFT_CGORD_SUB as u32), v, desc) - 1;
        let end = mv.min((b + 1) * SIFT_CGORD_SUB as u32);
        seek_window(gr, col, c, &s, b, b + 1, mr)?;
        let mut i = b * SIFT_CGORD_SUB as u32;
        while i < end {
            let kv = mr.key[i as usize];
            if if desc { kv > v } else { kv >= v } {
                break;
            }
            i += 1;
        }
        *out = i;
        Ok(())
    }
}

/// # Safety
/// `seg`, `g`, `d`, `key`, `addr`, `out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_seg_gord_pos_head(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    d: &SiftCGOrdDirC,
    w: u32,
    key: *mut i64,
    addr: *mut u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut s: SiftCGOrdSeekC = core::mem::zeroed();
        let _raw = seek_load(seg, &*g, col, c, &*d, &mut s, false)?;
        let take = w.min(s.m);
        pos_resolve(seg, col, &s, 0, take, key, addr)?;
        *out = take;
        Ok(())
    }
}

/// # Safety
/// `seg`, `g`, `d`, `buf`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_seg_gord_plain_addrs(
    seg: *mut SiftColSegmentC,
    g: *mut GOrdLeafC,
    col: c_int,
    c: u32,
    dr: &SiftCGOrdDirC,
    buf: *mut SiftCGOrdBufC,
    from: u32,
    to: u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (gr, br) = (&*g, &mut *buf);
        let m = cgord_chunk_rows(&gr.hdr, c);
        if (dr.pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0
            || br.at != c * gr.hdr.crows
            || br.compact
            || br.rows != m
            || br.kfrom != 0
            || br.kn < m
        {
            *out = false;
            return Ok(());
        }
        let klen8 = align8(dr.klen as usize);
        let alen8 = align8(dr.alen as usize);
        let mut raw = vec![0u8; alen8 + SIFT_COL_PAD];

        seg_read_impl(
            seg,
            gr.at + u64::from(dr.off) + (klen8 as u64),
            alen8,
            raw.as_mut_ptr(),
        )?;
        let mut a0 = from;
        if !sift_cgord_decode_addrs(
            (*seg).mcxt,
            raw.as_ptr(),
            dr.alen,
            dr.pad,
            m,
            br.key.as_ptr(),
            &mut a0,
            to,
            br.addr.as_mut_ptr(),
        ) {
            return Err(seg_corrupt(format!(
                "The global order of leaf {col} has a malformed chunk {c}."
            )));
        }
        br.afrom = from;
        br.an = to - from;
        *out = true;
        Ok(())
    }
}
