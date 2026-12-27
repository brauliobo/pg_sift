//! Testing-only byte-span hooks for Format 1 segments (`seg/test.c` cutover).

use crate::abi::bm::{
    SIFT_COL_FORMAT_ROOT, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS, SIFT_CPOINT_RECLEN,
    SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SetsHeaderC, SetsLeafC, sift_r3_mcxt_create,
    sift_r3_mcxt_current, sift_r3_mcxt_delete,
};
use crate::pagg::types::SiftCHistDimC;
use crate::seg::core::seg_read_impl;
use crate::seg::{
    SIFT_CRUN_HDR, SIFT_CSET_HDR, SiftColSegmentC, seg_corrupt, seg_sec_ref,
    sift_r3_seg_points_read,
};
use crate::table::col::ktab::sift_ktab_decode;
use crate::table::col::runs::SiftCRunC;
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_host::SiftError;

/* ---------- test.c (testing feature only) ---------- */

/// # Safety
/// `seg`, `off`, `len`, `out` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_test_super_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some((base_off, sec_len, _)) = crate::seg::sets::pagg_sub_span(seg, 0, 4, 4)? else {
            *out = false;
            return Ok(());
        };

        *off = base_off;
        *len = sec_len;
        *out = true;

        Ok(())
    }
}

#[derive(Copy, Clone)]
enum TestSpanKind {
    Runs,
    Sets,
}

unsafe fn test_sets_like_span(
    seg: *mut SiftColSegmentC,
    kind: TestSpanKind,
    off: &mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (min_fmt, min_ver, slot_off) = match kind {
            TestSpanKind::Runs => (SIFT_COL_FORMAT_RUNS, 5, 6),
            TestSpanKind::Sets => (SIFT_COL_FORMAT_SETS, 3, 2),
        };
        let Some((base_off, sec_len, ncols)) =
            crate::seg::sets::pagg_sub_span(seg, min_fmt, min_ver, slot_off)?
        else {
            *out = false;
            return Ok(());
        };
        let s = &*seg;
        let rel_off =
            base_off - (seg_sec_ref(s, SIFT_SEC_DICTIDX).off + ((*s.priv_ptr).pagg_end as u64));
        let sh: SetsHeaderC = crate::seg::sets::seg_read_struct(seg, base_off)?;
        let map: *mut u8 = host_alloc(ptr::null_mut(), sec_len as usize, 1, true).cast();
        let hdr_len = size_of::<SetsHeaderC>() + (sh.nleaves as usize) * size_of::<SetsLeafC>();
        ptr::write_bytes(map, 2, hdr_len);
        let dir_bytes = ((s.nsb as usize) + 1) * size_of::<u64>();
        for c in 0..ncols {
            let ci = c as c_int;
            let meta = match kind {
                TestSpanKind::Runs => crate::seg::sets::seg_run_leaf_impl(seg, ci)?,
                TestSpanKind::Sets => crate::seg::sets::seg_set_leaf_impl(seg, ci)?,
            };
            let Some(meta) = meta else {
                continue;
            };
            let dir = (meta.dir_off - rel_off) as usize;

            ptr::write_bytes(map.add(dir), 2, dir_bytes);
            ptr::write_bytes(map.add(dir + dir_bytes), 1, meta.bytes as usize);

            for u in 0..s.nsb {
                match kind {
                    TestSpanKind::Runs => {
                        let mut r = SiftCRunC {
                            kind: 0,
                            width: 0,
                            n: 0,
                            nvals: 0,
                            nnull: 0,
                            heads: 0,
                        };
                        let mut at = 0u64;
                        if crate::seg::sets::cseg_run_impl(seg, ci, u, &mut r, &mut at)? {
                            ptr::write_bytes(
                                map.add((at - base_off) as usize),
                                2,
                                SIFT_CRUN_HDR as usize,
                            );
                        }
                    }
                    TestSpanKind::Sets => {
                        let mut blen = 0u32;
                        let blob = crate::seg::sets::cseg_set_impl(seg, ci, u, &mut blen)?;
                        if !blob.is_null() {
                            let o: u64 = crate::seg::sets::seg_read_struct(
                                seg,
                                base_off + (dir as u64) + u64::from(u) * 8,
                            )?;

                            ptr::write_bytes(
                                map.add(dir + dir_bytes + (o as usize)),
                                2,
                                SIFT_CSET_HDR,
                            );
                        }
                    }
                }
            }
        }

        *off = base_off;
        *len = sec_len;
        *used = map;
        *out = true;

        Ok(())
    }
}

/// # Safety
/// `seg`, `off`, `len`, `used`, `out` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_test_run_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: marks run spans in `used`.
    unsafe { test_sets_like_span(seg, TestSpanKind::Runs, &mut *(off), len, used, out) }
}

/// # Safety
/// `seg`, `off`, `len`, `used`, `out` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_test_set_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: marks set spans in `used`.
    unsafe { test_sets_like_span(seg, TestSpanKind::Sets, &mut *(off), len, used, out) }
}

/// # Safety
/// `seg`, `off`, `len`, `used`, `out` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_test_ktab_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut base_off = 0u64;
        let mut sec_len = 0u64;
        if !crate::seg::sets::seg_ktab_span_impl(seg, &mut base_off, &mut sec_len)? {
            *out = false;
            return Ok(());
        }
        let map: *mut u8 = host_alloc(ptr::null_mut(), sec_len as usize, 1, false).cast();
        ptr::write_bytes(map, 1, sec_len as usize);

        let cur = sift_r3_mcxt_current();
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |cx, eb| {
            sift_r3_mcxt_create(cur, c"key table damage map".as_ptr(), true, cx, eb)
        })?;
        let res = (|| -> Result<(), SiftError> {
            let mut buf = vec![0u8; sec_len as usize];
            seg_read_impl(seg, base_off, sec_len as usize, buf.as_mut_ptr())?;
            let mut at = 0usize;
            while at < (sec_len as usize) {
                let mut d: SiftCHistDimC = core::mem::zeroed();
                let n = sift_ktab_decode(
                    (*seg).schema,
                    buf.as_ptr().add(at),
                    ((sec_len as usize) - at) as u32,
                    cx,
                    &mut d as *mut SiftCHistDimC,
                );
                if n == 0 {
                    return Err(seg_corrupt(format!(
                        "The key table at {at} of the section is malformed."
                    )));
                }
                ptr::write_bytes(map.add(at), 2, 16);
                at += n as usize;
            }
            Ok(())
        })();
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = sift_r3_mcxt_delete(cx, &mut eb2);
        res?;

        *off = base_off;
        *len = sec_len;
        *used = map;
        *out = true;

        Ok(())
    }
}

/// # Safety
/// `seg`, `off`, `len`, `used`, `out` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_test_point_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut pl = ptr::null();
        sift_r3_seg_points_read(seg, &mut pl)?;
        if pl.is_null() {
            *out = false;
            return Ok(());
        }
        let s = &*seg;
        let sec = seg_sec_ref(s, SIFT_SEC_DICT);
        let dict_end = (*s.priv_ptr).dict_end;
        let base_off = sec.off + dict_end;
        let sec_len = sec.len - dict_end;
        let hat = if s.entry.format >= SIFT_COL_FORMAT_ROOT {
            sec_len - 2 * 16
        } else {
            0
        };
        let mut hdr = [0u32; 4];
        seg_read_impl(seg, base_off + hat, 16, hdr.as_mut_ptr().cast())?;
        let map: *mut u8 = host_alloc(ptr::null_mut(), sec_len as usize, 1, true).cast();
        let rec_off = if hat > 0 {
            hat - u64::from(hdr[2] + hdr[3]) * SIFT_CPOINT_RECLEN
        } else {
            16
        };

        ptr::write_bytes(map.add(hat as usize), 2, 16);
        ptr::write_bytes(
            map.add(rec_off as usize),
            2,
            (hdr[2] as usize) * (SIFT_CPOINT_RECLEN as usize),
        );
        ptr::write_bytes(map.add((sec_len as usize) - 16), 2, 16);
        let ncols = (*s.schema).ncols as usize;
        for p in sift_pg_base::guard::opt_slice(pl, ncols) {
            if p.nslots > 0 {
                let bytes = if p.packed {
                    (p.words as usize) * 4
                } else {
                    (p.nslots as usize) * 8 + (p.words as usize) * 4
                };
                ptr::write_bytes(map.add((p.at - base_off) as usize), 1, bytes);
            }
        }
        *off = base_off;
        *len = sec_len;
        *used = map;
        *out = true;

        Ok(())
    }
}
