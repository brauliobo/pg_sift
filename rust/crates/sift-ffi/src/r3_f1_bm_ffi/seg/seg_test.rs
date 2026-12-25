//! Testing-only byte-span hooks for Format 1 segments (`seg/test.c` cutover).

#[cfg(feature = "testing")]
use crate::am_table_ffi::f1_ktab::sift_ktab_decode;
#[cfg(feature = "testing")]
use crate::am_table_ffi::f1_runs::SiftCRunC;
#[cfg(feature = "testing")]
use crate::am_table_ffi::host_helpers::host_alloc;
#[cfg(feature = "testing")]
use crate::flip2_f1::pagg_types::SiftCHistDimC;
#[cfg(feature = "testing")]
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_FORMAT_ROOT, SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SETS, SIFT_CPOINT_RECLEN,
    SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SetsHeaderC, SetsLeafC, sift_r3_mcxt_create,
    sift_r3_mcxt_current, sift_r3_mcxt_delete,
};
#[cfg(feature = "testing")]
#[cfg(feature = "testing")]
use crate::r3_f1_bm_ffi::seg::{
    SIFT_CRUN_HDR, SIFT_CSET_HDR, SiftColSegmentC, seg_corrupt, seg_sec_ref,
    sift_r3_seg_points_read, sift_r3_seg_read,
};
#[cfg(feature = "testing")]
use core::ffi::c_int;
#[cfg(feature = "testing")]
use core::mem::size_of;
#[cfg(feature = "testing")]
use core::ptr;
#[cfg(feature = "testing")]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "testing")]
use sift_host::SiftError;

/* ---------- test.c (testing feature only) ---------- */

#[cfg(feature = "testing")]
/// FFI entrypoint for `sift_cseg_test_super_span`.
///
/// # Safety
/// `seg`, `off`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_test_super_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: looks up superunit span via shared pagg span helper.
        let Some((base_off, sec_len, _)) = (unsafe { super::sets::pagg_sub_span(seg, 0, 4, 4)? })
        else {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        };
        // SAFETY: `off`, `len`, `out` are valid.
        unsafe {
            *off = base_off;
            *len = sec_len;
            *out = true;
        }
        Ok(())
    })
}

#[cfg(feature = "testing")]
#[derive(Copy, Clone)]
enum TestSpanKind {
    Runs,
    Sets,
}

#[cfg(feature = "testing")]
unsafe fn test_sets_like_span(
    seg: *mut SiftColSegmentC,
    kind: TestSpanKind,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
) -> Result<(), SiftError> {
    let (min_fmt, min_ver, slot_off) = match kind {
        TestSpanKind::Runs => (SIFT_COL_FORMAT_RUNS, 5, 6),
        TestSpanKind::Sets => (SIFT_COL_FORMAT_SETS, 3, 2),
    };
    // SAFETY: reads subblock span from pagg header.
    let Some((base_off, sec_len, ncols)) =
        (unsafe { super::sets::pagg_sub_span(seg, min_fmt, min_ver, slot_off)? })
    else {
        // SAFETY: `out` is valid.
        unsafe { *out = false };
        return Ok(());
    };
    // SAFETY: `seg` and `seg.priv_ptr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `seg` is valid.
    let rel_off = base_off
        - unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX).off + ((*s.priv_ptr).pagg_end as u64) };
    // SAFETY: reads header.
    let sh: SetsHeaderC = unsafe { super::sets::seg_read_struct(seg, base_off)? };
    // SAFETY: allocates map in current context.
    let map: *mut u8 = unsafe { host_alloc(ptr::null_mut(), sec_len as usize, 1, true) }.cast();
    let hdr_len = size_of::<SetsHeaderC>() + (sh.nleaves as usize) * size_of::<SetsLeafC>();
    // SAFETY: `hdr_len <= sec_len`.
    unsafe { ptr::write_bytes(map, 2, hdr_len) };
    let dir_bytes = ((s.nsb as usize) + 1) * size_of::<u64>();
    for c in 0..ncols {
        let ci = c as c_int;
        let meta = match kind {
            // SAFETY: reads sorted-run leaf metadata.
            TestSpanKind::Runs => unsafe { super::sets::seg_run_leaf_impl(seg, ci)? },
            // SAFETY: reads small-set leaf metadata.
            TestSpanKind::Sets => unsafe { super::sets::seg_set_leaf_impl(seg, ci)? },
        };
        let Some(meta) = meta else {
            continue;
        };
        let dir = (meta.dir_off - rel_off) as usize;
        // SAFETY: within `map[..sec_len]`.
        unsafe {
            ptr::write_bytes(map.add(dir), 2, dir_bytes);
            ptr::write_bytes(map.add(dir + dir_bytes), 1, meta.bytes as usize);
        }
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
                    // SAFETY: reads run header offset for unit `u`.
                    if unsafe { super::sets::cseg_run_impl(seg, ci, u, &mut r, &mut at)? } {
                        // SAFETY: within `map[..sec_len]`.
                        unsafe {
                            ptr::write_bytes(map.add((at - base_off) as usize), 2, SIFT_CRUN_HDR)
                        };
                    }
                }
                TestSpanKind::Sets => {
                    let mut blen = 0u32;
                    // SAFETY: reads set blob for unit `u`.
                    let blob = unsafe { super::sets::cseg_set_impl(seg, ci, u, &mut blen)? };
                    if !blob.is_null() {
                        // SAFETY: reads unit blob offset.
                        let o: u64 = unsafe {
                            super::sets::seg_read_struct(
                                seg,
                                base_off + (dir as u64) + u64::from(u) * 8,
                            )?
                        };
                        // SAFETY: within `map[..sec_len]`.
                        unsafe {
                            ptr::write_bytes(
                                map.add(dir + dir_bytes + (o as usize)),
                                2,
                                SIFT_CSET_HDR as usize,
                            );
                        }
                    }
                }
            }
        }
    }
    // SAFETY: writes outputs.
    unsafe {
        *off = base_off;
        *len = sec_len;
        *used = map;
        *out = true;
    }
    Ok(())
}

#[cfg(feature = "testing")]
/// FFI entrypoint for `sift_cseg_test_run_span`.
///
/// # Safety
/// `seg`, `off`, `len`, `used`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_test_run_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: marks run spans in `used`.
        unsafe { test_sets_like_span(seg, TestSpanKind::Runs, off, len, used, out) }
    })
}

#[cfg(feature = "testing")]
/// FFI entrypoint for `sift_cseg_test_set_span`.
///
/// # Safety
/// `seg`, `off`, `len`, `used`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_test_set_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: marks set spans in `used`.
        unsafe { test_sets_like_span(seg, TestSpanKind::Sets, off, len, used, out) }
    })
}

#[cfg(feature = "testing")]
/// FFI entrypoint for `sift_cseg_test_ktab_span`.
///
/// # Safety
/// `seg`, `off`, `len`, `used`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_test_ktab_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut base_off = 0u64;
        let mut sec_len = 0u64;
        // SAFETY: calls Rust `seg_ktab_span_impl`.
        if !unsafe {
            crate::r3_f1_bm_ffi::seg::sets::seg_ktab_span_impl(seg, &mut base_off, &mut sec_len)?
        } {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: allocates map in current context.
        let map: *mut u8 =
            unsafe { host_alloc(ptr::null_mut(), sec_len as usize, 1, false) }.cast();
        // SAFETY: fills map with 1.
        unsafe { ptr::write_bytes(map, 1, sec_len as usize) };
        let mut cx = ptr::null_mut();
        // SAFETY: creates scratch context.
        let cur = unsafe { sift_r3_mcxt_current() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_create`.
            unsafe { sift_r3_mcxt_create(cur, c"key table damage map".as_ptr(), true, &mut cx, eb) }
        })?;
        let res = (|| -> Result<(), SiftError> {
            let mut buf = vec![0u8; sec_len as usize];
            crate::guard::host_try(|eb| {
                // SAFETY: reads key table section.
                unsafe {
                    sift_r3_seg_read(seg, base_off, sec_len as usize, buf.as_mut_ptr().cast(), eb)
                }
            })?;
            let mut at = 0usize;
            while at < (sec_len as usize) {
                // SAFETY: zero-initialized `SiftCHistDimC` for `sift_ktab_decode`.
                let mut d: SiftCHistDimC = unsafe { core::mem::zeroed() };
                // SAFETY: decodes one key table.
                let n = unsafe {
                    sift_ktab_decode(
                        (*seg).schema,
                        buf.as_ptr().add(at),
                        ((sec_len as usize) - at) as u32,
                        cx,
                        (&mut d as *mut SiftCHistDimC).cast(),
                    )
                };
                if n == 0 {
                    return Err(seg_corrupt(format!(
                        "The key table at {at} of the section is malformed."
                    )));
                }
                // SAFETY: marks 16-byte ktab header.
                unsafe { ptr::write_bytes(map.add(at), 2, 16) };
                at += n as usize;
            }
            Ok(())
        })();
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: deletes scratch context.
        let _ = unsafe { sift_r3_mcxt_delete(cx, &mut eb2) };
        res?;
        // SAFETY: writes outputs.
        unsafe {
            *off = base_off;
            *len = sec_len;
            *used = map;
            *out = true;
        }
        Ok(())
    })
}

#[cfg(feature = "testing")]
/// FFI entrypoint for `sift_cseg_test_point_span`.
///
/// # Safety
/// `seg`, `off`, `len`, `used`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_test_point_span(
    seg: *mut SiftColSegmentC,
    off: *mut u64,
    len: *mut u64,
    used: *mut *mut u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut pl = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: calls `seg_points_read`.
            unsafe { sift_r3_seg_points_read(seg, &mut pl, eb) }
        })?;
        if pl.is_null() {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `seg` and `seg.priv_ptr` are valid.
        let s = unsafe { &*seg };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
        let sec = unsafe { seg_sec_ref(s, SIFT_SEC_DICT) };
        // SAFETY: `s.priv_ptr` is valid and non-null per caller contract.
        let dict_end = unsafe { (*s.priv_ptr).dict_end };
        let base_off = sec.off + dict_end;
        let sec_len = sec.len - dict_end;
        let hat = if s.entry.format >= SIFT_COL_FORMAT_ROOT {
            sec_len - 2 * 16
        } else {
            0
        };
        let mut hdr = [0u32; 4];
        crate::guard::host_try(|eb| {
            // SAFETY: reads 16-byte point directory header.
            unsafe { sift_r3_seg_read(seg, base_off + hat, 16, hdr.as_mut_ptr().cast(), eb) }
        })?;
        // SAFETY: allocates map in current context.
        let map: *mut u8 = unsafe { host_alloc(ptr::null_mut(), sec_len as usize, 1, true) }.cast();
        let rec_off = if hat > 0 {
            hat - u64::from(hdr[2] + hdr[3]) * SIFT_CPOINT_RECLEN
        } else {
            16
        };
        // SAFETY: marks header, records, footer, and tables.
        unsafe {
            ptr::write_bytes(map.add(hat as usize), 2, 16);
            ptr::write_bytes(
                map.add(rec_off as usize),
                2,
                (hdr[2] as usize) * (SIFT_CPOINT_RECLEN as usize),
            );
            ptr::write_bytes(map.add((sec_len as usize) - 16), 2, 16);
            let ncols = (*s.schema).ncols as usize;
            for c in 0..ncols {
                let p = &*pl.add(c);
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
        }
        Ok(())
    })
}
