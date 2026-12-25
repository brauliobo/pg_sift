//! Format 1 segment point-directory & global-order footer parser
//! (`src/col/f1/seg/seg.c` part 2: `seg_points_read`, `sift_cseg_point_bytes`, `sift_cseg_gorder_bytes`).

use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_gorder_read::SiftCGOrdHdrC;
use crate::am_table_ffi::f1_point::{SiftCPackParC, sift_cpoint_pk_bytes};
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip7_core_root::col_dictcache_api::{sift_cseg_pts_find, sift_cseg_pts_keep};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_CGORD_HDR, SIFT_CGORD_ROWS_FINE, SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_KEYED,
    SIFT_COL_FORMAT_PACKED, SIFT_COL_FORMAT_ROOT, SIFT_CPOINT_EXACT, SIFT_CPOINT_MAGIC,
    SIFT_CPOINT_MODE_ORDER, SIFT_CPOINT_MODE_ROWS, SIFT_CPOINT_MODE_TIDS, SIFT_CPOINT_MODE_ZROWS,
    SIFT_CPOINT_PACKED, SIFT_CPOINT_PK_PAR, SIFT_CPOINT_PK_RBITS, SIFT_CPOINT_RECLEN,
    SIFT_CPOINT_SEG_ROWS, SIFT_CPOINT_TID_MAXOFF, SIFT_CPOINT_VERSION, SIFT_CPOINT_VERSION_ORD,
    SIFT_CPOINT_VERSION_ROWS, SIFT_SEC_DICT, SIFT_SEG_KEYED, sift_r3_mcxt_create,
};
use crate::r3_f1_bm_ffi::align8_u64;
use crate::r3_f1_bm_ffi::seg::seg_core::seg_read_impl;
use crate::r3_f1_bm_ffi::seg::{
    GOrdLeafC, PointLeafC, SIFT_CGORD_DIRENT, SIFT_CGORD_ROWS, SegPtsC, SiftColSegmentC,
    head_cached, seg_corrupt, seg_sec_ref,
};

#[inline]
fn point_version_ok(v: u32) -> bool {
    v == SIFT_CPOINT_VERSION_ROWS || v == SIFT_CPOINT_VERSION || v == SIFT_CPOINT_VERSION_ORD
}

#[inline]
fn seg_keyed(seg: &SiftColSegmentC) -> bool {
    (seg.entry.flags & SIFT_SEG_KEYED) != 0 || seg.entry.format == SIFT_COL_FORMAT_KEYED
}

fn build_point_leaf(
    at: u64,
    rec: &[u32; 6],
    mode: u32,
    zrows: bool,
    exact: bool,
    packed: bool,
    pk: SiftCPackParC,
) -> PointLeafC {
    PointLeafC {
        at,
        nslots: rec[1],
        nkeys: rec[3],
        count: rec[2],
        words: rec[4],
        tids: mode == SIFT_CPOINT_MODE_TIDS,
        zrows,
        exact,
        _pad0: 0,
        ndense: 0,
        packed,
        _pad1: [0; 7],
        pk,
    }
}

pub(crate) unsafe fn seg_points_read_impl(
    seg: *mut SiftColSegmentC,
) -> Result<*const PointLeafC, SiftError> {
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &mut *s.priv_ptr };
    if pv.pt_checked {
        return Ok(pv.pt);
    }
    pv.pt_checked = true;
    // SAFETY: `s.hdr` and `s.schema` are valid.
    let sec = unsafe { *seg_sec_ref(s, SIFT_SEC_DICT) };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    pv.dict_end = sec.len;
    if s.entry.format < SIFT_COL_FORMAT_DICTIDX || sec.len < 32 {
        return Ok(ptr::null());
    }
    if head_cached() {
        // SAFETY: checks backend points cache.
        let cached: *mut SegPtsC = unsafe { sift_cseg_pts_find(seg.cast()) }.cast();
        if !cached.is_null() {
            // SAFETY: `cached` is valid and properly aligned per caller contract.
            let cr = unsafe { &*cached };
            pv.dict_end = cr.dict_end;
            pv.point_bytes = cr.point_bytes;
            pv.gorder_bytes = cr.gorder_bytes;
            // SAFETY: copies cached `PointLeaf` and `GOrdLeaf` arrays into `s.mcxt`.
            unsafe {
                pv.pt = host_alloc(s.mcxt, ncols.max(1) * size_of::<PointLeafC>(), 8, false).cast();
                ptr::copy_nonoverlapping(cr.pt, pv.pt, ncols);
                if !cr.go.is_null() {
                    pv.go = host_alloc(
                        s.mcxt,
                        (2 * ncols).max(1) * size_of::<GOrdLeafC>(),
                        8,
                        false,
                    )
                    .cast();
                    ptr::copy_nonoverlapping(cr.go, pv.go, 2 * ncols);
                }
            }
            return Ok(pv.pt);
        }
    }

    let rooted = s.entry.format >= SIFT_COL_FORMAT_ROOT;
    let mut foot = [0u64; 2];
    // SAFETY: reads 16-byte footer at end of DICT section.
    unsafe { seg_read_impl(seg, sec.off + sec.len - 16, 16, foot.as_mut_ptr().cast())? };
    let tail0 = foot[1] as u32;
    let tail1 = (foot[1] >> 32) as u32;
    if tail0 != SIFT_CPOINT_MAGIC || !point_version_ok(tail1) {
        if rooted || (foot[0].is_multiple_of(8) && foot[0] + 16 <= sec.len - 16) {
            let mut hdr = [0u32; 4];
            let off = if rooted { sec.len - 32 } else { foot[0] };
            // SAFETY: checks for intact header behind damaged footer.
            unsafe { seg_read_impl(seg, sec.off + off, 16, hdr.as_mut_ptr().cast())? };
            if hdr[0] == SIFT_CPOINT_MAGIC && point_version_ok(hdr[1]) {
                return Err(seg_corrupt(format!(
                    "The footer of the point directories of the DICT section has the magic 0x{tail0:08x}, version {tail1}."
                )));
            }
        }
        return Ok(ptr::null());
    }

    let hat = if rooted { sec.len - 32 } else { foot[0] };
    if !foot[0].is_multiple_of(8)
        || if rooted {
            sec.len < 32 || foot[0] > hat
        } else {
            foot[0] + 16 > sec.len - 16
        }
    {
        return Err(seg_corrupt(format!(
            "The point directories of the DICT section start at {}.",
            foot[0]
        )));
    }
    let mut hdr = [0u32; 4];
    // SAFETY: reads 16-byte point directory header.
    unsafe { seg_read_impl(seg, sec.off + hat, 16, hdr.as_mut_ptr().cast())? };
    let max_ord = if hdr[1] == SIFT_CPOINT_VERSION_ORD {
        2 * (ncols as u32)
    } else {
        0
    };
    let nrecs = u64::from(hdr[2]) + u64::from(hdr[3]);
    let reclen = SIFT_CPOINT_RECLEN;
    let recs_bytes = nrecs * reclen;
    if hdr[0] != SIFT_CPOINT_MAGIC
        || hdr[1] != tail1
        || hdr[2] > (ncols as u32)
        || hdr[3] > max_ord
        || if rooted {
            recs_bytes > hat - foot[0]
        } else {
            foot[0] + 16 + recs_bytes > sec.len - 16
        }
    {
        return Err(seg_corrupt(format!(
            "The point directories of the DICT section have the header 0x{:08x}, version {}, {} leaves.",
            hdr[0], hdr[1], hdr[2]
        )));
    }
    let rat = if rooted { hat - recs_bytes } else { hat + 16 };
    // SAFETY: allocates `pt` and optional `go` in `s.mcxt`.
    unsafe {
        pv.pt = host_alloc(s.mcxt, ncols.max(1) * size_of::<PointLeafC>(), 8, true).cast();
        pv.go = if hdr[3] > 0 {
            host_alloc(s.mcxt, (2 * ncols).max(1) * size_of::<GOrdLeafC>(), 8, true).cast()
        } else {
            ptr::null_mut()
        };
    }

    let mut recs = vec![0u8; recs_bytes as usize];
    if !recs.is_empty() {
        // SAFETY: reads records array.
        unsafe { seg_read_impl(seg, sec.off + rat, recs.len(), recs.as_mut_ptr())? };
    }
    let mut npk = 0u64;
    let reclen_usize = SIFT_CPOINT_RECLEN as usize;
    for i in 0..(hdr[2] as usize) {
        let base = i * reclen_usize;
        let w5 = u32::from_ne_bytes([
            recs[base + 20],
            recs[base + 21],
            recs[base + 22],
            recs[base + 23],
        ]);
        if (w5 & SIFT_CPOINT_PACKED) != 0 {
            npk += 1;
        }
    }
    let pk_par_sz = SIFT_CPOINT_PK_PAR;
    let par = if rooted {
        rat.wrapping_sub(npk * pk_par_sz)
    } else {
        rat + recs_bytes
    };
    let first = if rooted {
        foot[0]
    } else {
        par + npk * pk_par_sz
    };
    let end = if rooted { par } else { sec.len - 16 };
    let mut pars: Vec<SiftCPackParC> = Vec::new();
    if npk > 0 {
        if if rooted {
            npk * pk_par_sz > rat - foot[0]
        } else {
            first > end
        } {
            return Err(seg_corrupt(
                "The packed point directories of the DICT section have no room for their parameters.",
            ));
        }
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        pars.resize(npk as usize, unsafe { core::mem::zeroed() });
        // SAFETY: reads `SiftCPackPar` array.
        unsafe {
            seg_read_impl(
                seg,
                sec.off + par,
                (npk as usize) * (SIFT_CPOINT_PK_PAR as usize),
                pars.as_mut_ptr().cast(),
            )?
        };
    }

    let mut next = first;
    let mut prev: i64 = -1;
    let mut ipk = 0usize;
    let crows_std = SIFT_CGORD_ROWS as u32;
    let crows_fine = SIFT_CGORD_ROWS_FINE;
    let seg_rows_lim = SIFT_CPOINT_SEG_ROWS as u32;
    let tid_maxoff = SIFT_CPOINT_TID_MAXOFF as u32;
    for i in 0..(nrecs as usize) {
        let base = i * reclen_usize;
        let mut rec = [0u32; 6];
        for (j, slot) in rec.iter_mut().enumerate() {
            let o = base + j * 4;
            *slot = u32::from_ne_bytes([recs[o], recs[o + 1], recs[o + 2], recs[o + 3]]);
        }
        let at = u64::from_ne_bytes([
            recs[base + 24],
            recs[base + 25],
            recs[base + 26],
            recs[base + 27],
            recs[base + 28],
            recs[base + 29],
            recs[base + 30],
            recs[base + 31],
        ]);
        if i >= (hdr[2] as usize) {
            if i == (hdr[2] as usize) {
                prev = -1;
            }
            let sz = u64::from(rec[4]) * 8;
            let c_std = rec[2].div_ceil(crows_std);
            let c_fine = rec[2].div_ceil(crows_fine);
            if rec[0] >= (2 * ncols as u32)
                || i64::from(rec[0]) <= prev
                || rec[5] != SIFT_CPOINT_MODE_ORDER
                || rec[1] == 0
                || rec[2] == 0
                || rec[2] >= seg_rows_lim
                || rec[3] > rec[2]
                || (rec[1] != c_std && rec[1] != c_fine)
                || sz < (SIFT_CGORD_HDR as u64) + u64::from(rec[1]) * (SIFT_CGORD_DIRENT as u64)
                || at != next
                || sz > end - next
            {
                return Err(seg_corrupt(format!(
                    "The global order {} of the DICT section is malformed.",
                    i - (hdr[2] as usize)
                )));
            }
            // SAFETY: `rec[0] < 2 * ncols`.
            unsafe {
                let mut gl: GOrdLeafC = core::mem::zeroed();
                gl.at = sec.off + at;
                gl.bytes = sz;
                gl.hdr = SiftCGOrdHdrC {
                    entries: rec[2],
                    values: rec[3],
                    chunks: rec[1],
                    crows: if rec[1] == c_std {
                        crows_std
                    } else {
                        crows_fine
                    },
                    ngroups: 0,
                    gcol: -1,
                    collid: 0,
                    strbytes: 0,
                    head: 0,
                    vtotal: 0,
                    quant: 0,
                    strperm: false,
                    gbits: 0,
                    sbits: 0,
                };
                *pv.go.add(rec[0] as usize) = gl;
            }
            prev = i64::from(rec[0]);
            next += sz;
            continue;
        }
        let packed = (rec[5] & SIFT_CPOINT_PACKED) != 0;
        let sz = if packed {
            u64::from(rec[4]) * 4
        } else {
            align8_u64(u64::from(rec[1]) * 8 + u64::from(rec[4]) * 4)
        };
        let mode = rec[5] & !(SIFT_CPOINT_EXACT | SIFT_CPOINT_PACKED);
        let exact = (rec[5] & SIFT_CPOINT_EXACT) != 0;
        if packed {
            let pk = pars[ipk];
            ipk += 1;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cpoint_pk_bytes`.
            let expected_sz = unsafe { sift_cpoint_pk_bytes(&pk, rec[1]) };
            let bad_pk = rec[0] >= (ncols as u32)
                || i64::from(rec[0]) <= prev
                || (mode != SIFT_CPOINT_MODE_ROWS && mode != SIFT_CPOINT_MODE_TIDS)
                || !exact
                || s.entry.format < SIFT_COL_FORMAT_PACKED
                || rec[1] != rec[2]
                || rec[3] == 0
                || rec[3] > rec[2]
                || rec[2] >= seg_rows_lim
                || pk.dense > 1
                || pk.zero0 != 0
                || pk.zero1 != 0
                || pk.nbuckets == 0
                || pk.pbits == 0
                || pk.pbits > 48
                || pk.rbits > (SIFT_CPOINT_PK_RBITS as u8)
                || if pk.dense != 0 {
                    pk.rbits >= (SIFT_CPOINT_PK_RBITS as u8)
                } else {
                    pk.rbits != (SIFT_CPOINT_PK_RBITS as u8)
                        || (pk.nbuckets & (pk.nbuckets - 1)) != 0
                        || pk.kmin != 0
                }
                || if mode == SIFT_CPOINT_MODE_ROWS {
                    pk.pbase != 0 || pk.pmul != 1 || pk.pbits > 31
                } else {
                    pk.pmul == 0 || pk.pmul > tid_maxoff
                }
                || at != next
                || sz != expected_sz
                || sz > end - next;
            if bad_pk {
                return Err(seg_corrupt(format!(
                    "The packed point directory {i} of the DICT section is malformed."
                )));
            }
            if mode == SIFT_CPOINT_MODE_TIDS && (hdr[1] == SIFT_CPOINT_VERSION_ROWS || seg_keyed(s))
            {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {} lists heap addresses, which this segment cannot; REINDEX the index.",
                    rec[0]
                )));
            }
            // SAFETY: `rec[0] < ncols`.
            unsafe {
                *pv.pt.add(rec[0] as usize) =
                    build_point_leaf(sec.off + at, &rec, mode, false, true, true, pk);
            }
            prev = i64::from(rec[0]);
            next += sz;
            continue;
        }
        let max_mode = if hdr[1] == SIFT_CPOINT_VERSION || hdr[1] == SIFT_CPOINT_VERSION_ORD {
            SIFT_CPOINT_MODE_ZROWS
        } else {
            SIFT_CPOINT_MODE_ROWS
        };
        let max_words = if mode == SIFT_CPOINT_MODE_TIDS || mode == SIFT_CPOINT_MODE_ZROWS {
            3 * u64::from(rec[2])
        } else {
            u64::from(rec[2]) + u64::from(rec[3])
        };
        if rec[0] >= (ncols as u32)
            || i64::from(rec[0]) <= prev
            || mode > max_mode
            || rec[1] < 16
            || (!exact && (rec[1] & (rec[1] - 1)) != 0)
            || rec[3] == 0
            || rec[3] > rec[1]
            || rec[2] < rec[3]
            || rec[2] >= seg_rows_lim
            || u64::from(rec[4]) > max_words
            || at != next
            || sz > end - next
        {
            return Err(seg_corrupt(format!(
                "The point directory {i} of the DICT section is malformed."
            )));
        }
        if mode == SIFT_CPOINT_MODE_TIDS && seg_keyed(s) {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} lists heap addresses, which a key-cut segment cannot; REINDEX the index.",
                rec[0]
            )));
        }
        // SAFETY: `rec[0] < ncols`.
        unsafe {
            *pv.pt.add(rec[0] as usize) = build_point_leaf(
                sec.off + at,
                &rec,
                mode,
                mode == SIFT_CPOINT_MODE_ZROWS,
                exact,
                false,
                core::mem::zeroed(),
            );
        }
        prev = i64::from(rec[0]);
        next += sz;
    }
    if next != end {
        return Err(seg_corrupt(format!(
            "The point directories of the DICT section end at {next} of {end}."
        )));
    }
    pv.dict_end = foot[0];
    if !pv.go.is_null() {
        for c in 0..(2 * ncols) {
            // SAFETY: `c < 2 * ncols`.
            pv.gorder_bytes += unsafe { (*pv.go.add(c)).bytes };
        }
    }
    pv.point_bytes = end - first - pv.gorder_bytes;
    if head_cached() {
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: caches parsed `SegPts` in backend cache.
            unsafe {
                sift_r3_mcxt_create(
                    s.mcxt,
                    c"sift cache segment points".as_ptr(),
                    true,
                    &mut cx,
                    eb,
                )
            }
        })?;
        // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
        unsafe {
            let p: *mut SegPtsC = host_alloc(cx, size_of::<SegPtsC>(), 8, false).cast();
            let pt_copy: *mut PointLeafC =
                host_alloc(cx, ncols.max(1) * size_of::<PointLeafC>(), 8, false).cast();
            ptr::copy_nonoverlapping(pv.pt, pt_copy, ncols);
            let go_copy: *mut GOrdLeafC = if pv.go.is_null() {
                ptr::null_mut()
            } else {
                let g: *mut GOrdLeafC =
                    host_alloc(cx, (2 * ncols).max(1) * size_of::<GOrdLeafC>(), 8, false).cast();
                ptr::copy_nonoverlapping(pv.go, g, 2 * ncols);
                g
            };
            *p = SegPtsC {
                dict_end: pv.dict_end,
                point_bytes: pv.point_bytes,
                gorder_bytes: pv.gorder_bytes,
                pt: pt_copy,
                go: go_copy,
            };
            sift_cseg_pts_keep(seg.cast(), cx.cast(), p.cast());
        }
    }
    Ok(pv.pt)
}

/// FFI entrypoint for `seg_points_read`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_seg_points_read(
    seg: *mut SiftColSegmentC,
    out: *mut *const PointLeafC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_points_read_impl`.
        let p = unsafe { seg_points_read_impl(seg)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_point_bytes`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cseg_point_bytes(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_points_read_impl`.
        let _ = unsafe { seg_points_read_impl(seg)? };
        // SAFETY: `seg` is valid and non-null per caller contract.
        unsafe { *out = (*(*seg).priv_ptr).point_bytes };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_gorder_bytes`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_cseg_gorder_bytes(
    seg: *mut SiftColSegmentC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_points_read_impl`.
        let _ = unsafe { seg_points_read_impl(seg)? };
        // SAFETY: `seg` is valid and non-null per caller contract.
        unsafe { *out = (*(*seg).priv_ptr).gorder_bytes };
        Ok(())
    })
}
