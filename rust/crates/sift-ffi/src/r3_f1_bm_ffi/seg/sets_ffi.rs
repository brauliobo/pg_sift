//! FFI entrypoints for Format 1 segment sets, HLL, key tables, and sorted runs (`seg/sets.c`).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::am_table_ffi::f1_ktab::sift_ktab_decode;
use crate::am_table_ffi::f1_runs::{SiftCRunC, sift_crun_head_counts, sift_crun_total};
use crate::am_table_ffi::f1_setsum::SiftCSetC;
use crate::am_table_ffi::f1_setsum_query::{sift_cset_members, sift_cset_open};
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip2_f1::ctest::SiftCTestC;
use crate::flip2_f1::pagg_types::SiftCHistDimC;
use crate::hll_ffi::sift_hll_check;
use crate::r3_f1_bm_ffi::seg::sets::{
    crun_bytes, cseg_prune_sets_impl, cseg_run_impl, cseg_set_impl, hll_leaf_impl,
    seg_ktab_span_impl, seg_set_leaf_impl,
};
use crate::r3_f1_bm_ffi::seg::{
    SIFT_CRUN_HDR, SIFT_CSET_PLIST_K, SIFT_CSET_PRES_K, SIFT_CSET_RUNS_K, SiftCHeadEntC,
    SiftCPresenceC, SiftColSegmentC, seg_corrupt, sift_r3_seg_read,
};

/* ---------- FFI entrypoints for seg/sets.c ---------- */

/// FFI entrypoint for `sift_cseg_set`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_set(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let b = unsafe { cseg_set_impl(seg, col, u, &mut *len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = b };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_presence`.
///
/// # Safety
/// `seg`, `p`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_presence(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    p: *mut SiftCPresenceC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut blen = 0u32;
        // SAFETY: reads small-set blob.
        let blob = unsafe { cseg_set_impl(seg, col, u, &mut blen)? };
        if blob.is_null() {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: zero-init `SiftCSetC` and open blob.
        let mut cs: SiftCSetC = unsafe { core::mem::zeroed() };
        // SAFETY: `sift_cset_open` is a Rust FFI helper.
        if !unsafe { sift_cset_open(blob, blen, &mut cs) } {
            return Err(seg_corrupt(format!(
                "The small-set summary of leaf {col} in unit {u} is malformed."
            )));
        }
        // SAFETY: zeroes `*p`.
        let pr = unsafe { &mut *p };
        *pr = SiftCPresenceC {
            wbase: 0,
            nwords: 0,
            words: ptr::null(),
            nkeys: 0,
            _pad: 0,
            keys: ptr::null_mut(),
        };
        if cs.kind == SIFT_CSET_PLIST_K || cs.kind == SIFT_CSET_RUNS_K {
            pr.nkeys = cs.n;
            // SAFETY: allocates key array in current context and extracts members.
            pr.keys =
                unsafe { host_alloc(ptr::null_mut(), (cs.n as usize).max(1) * 8, 8, false) }.cast();
            // SAFETY: `pr.keys` has `cs.n` slots.
            unsafe { sift_cset_members(&cs, pr.keys) };
            // SAFETY: `out` is valid.
            unsafe { *out = true };
            return Ok(());
        }
        if cs.kind != SIFT_CSET_PRES_K {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        pr.wbase = cs.base / 64;
        pr.nwords = cs.nbits / 64;
        pr.words = cs.data;
        // SAFETY: `out` is valid.
        unsafe { *out = true };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_hll`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_hll(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `len` is valid.
        unsafe { *len = 0 };
        // SAFETY: checks HLL leaf record.
        let Some(sl) = (unsafe { hll_leaf_impl(seg, col)? }) else {
            // SAFETY: `out` is valid.
            unsafe { *out = ptr::null() };
            return Ok(());
        };
        // SAFETY: `seg` and `seg.priv_ptr` are valid.
        let pv = unsafe { &mut *(*seg).priv_ptr };
        // SAFETY: reads HLL unit blob and validates directory end.
        let blob = unsafe {
            super::sets::read_sets_unit_blob(
                seg,
                col,
                u,
                sl,
                pv.hlldir.add(col as usize),
                &mut pv.hllbuf,
                &mut pv.hllcap,
                len,
                "sketches",
            )?
        };
        // SAFETY: validates HLL blob.
        if !blob.is_null() && !unsafe { sift_hll_check(blob, *len) } {
            return Err(seg_corrupt(format!(
                "The sketch of leaf {col} in unit {u} is malformed."
            )));
        }
        // SAFETY: `out` is valid.
        unsafe { *out = blob };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_ktab`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_ktab(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut *const SiftCHistDimC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut off = 0u64;
        let mut len = 0u64;
        // SAFETY: checks ktab span.
        if !unsafe { seg_ktab_span_impl(seg, &mut off, &mut len)? } {
            // SAFETY: `out` is valid.
            unsafe { *out = ptr::null() };
            return Ok(());
        }
        // SAFETY: `seg` and `seg.priv_ptr` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
        let pv = unsafe { &mut *s.priv_ptr };
        if pv.ktdim.is_null() {
            let mut buf = vec![0u8; len as usize];
            crate::guard::host_try(|eb| {
                // SAFETY: reads key table bytes.
                unsafe { sift_r3_seg_read(seg, off, len as usize, buf.as_mut_ptr().cast(), eb) }
            })?;
            // SAFETY: `s.schema` is valid.
            let ncols = unsafe { (*s.schema).ncols as usize };
            // SAFETY: allocates `dim[ncols]` in `s.mcxt`.
            let dim: *mut *mut SiftCHistDimC = unsafe {
                host_alloc(
                    s.mcxt,
                    ncols.max(1) * size_of::<*mut SiftCHistDimC>(),
                    8,
                    true,
                )
            }
            .cast();
            let mut at = 0usize;
            while at < (len as usize) {
                // SAFETY: allocates `SiftCHistDimC` in `s.mcxt` and decodes.
                let d: *mut SiftCHistDimC =
                    unsafe { host_alloc(s.mcxt, size_of::<SiftCHistDimC>(), 8, false) }.cast();
                // SAFETY: decodes key table.
                let n = unsafe {
                    sift_ktab_decode(
                        s.schema,
                        buf.as_ptr().add(at),
                        ((len as usize) - at) as u32,
                        s.mcxt,
                        d.cast(),
                    )
                };
                // SAFETY: checks valid decode and non-duplicate leaf.
                if n == 0 || !unsafe { (*dim.add((*d).leaf as usize)).is_null() } {
                    return Err(seg_corrupt(format!(
                        "The key table at {at} of the section is malformed."
                    )));
                }
                // SAFETY: stores decoded dim.
                unsafe { *dim.add((*d).leaf as usize) = d };
                at += n as usize;
            }
            pv.ktdim = dim;
        }
        // SAFETY: `col < ncols` and `out` is valid.
        unsafe { *out = *pv.ktdim.add(col as usize) };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_hll_kinds`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_hll_kinds(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let fl = unsafe { hll_leaf_impl(seg, col)? }.map_or(0, |r| r.flags);
        // SAFETY: `out` is valid.
        unsafe { *out = fl };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_run`.
///
/// # Safety
/// `seg`, `r`, `at`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_run(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    r: *mut SiftCRunC,
    at: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg`, `r`, `at` are valid.
        let ok = unsafe { cseg_run_impl(seg, col, u, r, at)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_set_kinds`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_set_kinds(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let fl = unsafe { seg_set_leaf_impl(seg, col)? }.map_or(0, |r| r.flags);
        // SAFETY: `out` is valid.
        unsafe { *out = fl };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_run_blob`.
///
/// # Safety
/// `seg`, `r`, `dst`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_run_blob(
    seg: *mut SiftColSegmentC,
    at: u64,
    r: *const SiftCRunC,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `sift_crun_total` is a Rust FFI helper.
        let len = unsafe { sift_crun_total(r) } as usize;
        crate::guard::host_try(|eb| {
            // SAFETY: reads `len` bytes into `dst`.
            unsafe { sift_r3_seg_read(seg, at, len, dst.cast(), eb) }
        })
    })
}

/// FFI entrypoint for `sift_cseg_run_heads`.
///
/// # Safety
/// `seg`, `r`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_run_heads(
    seg: *mut SiftColSegmentC,
    at: u64,
    r: *const SiftCRunC,
    out: *mut SiftCHeadEntC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `r` is valid.
        let rr = unsafe { &*r };
        let mut nlo = 0u32;
        let mut nhi = 0u32;
        // SAFETY: `sift_crun_head_counts` is a Rust FFI helper.
        unsafe { sift_crun_head_counts(rr.heads, rr.n, &mut nlo, &mut nhi) };
        let off = at + crun_bytes(rr.kind, rr.n);
        let len = ((nlo + nhi) as usize) * size_of::<SiftCHeadEntC>();
        crate::guard::host_try(|eb| {
            // SAFETY: reads head entries into `out`.
            unsafe { sift_r3_seg_read(seg, off, len, out.cast(), eb) }
        })
    })
}

/// FFI entrypoint for `sift_cseg_run_bytes_read`.
///
/// # Safety
/// `seg`, `r`, `dst`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_run_bytes_read(
    seg: *mut SiftColSegmentC,
    at: u64,
    r: *const SiftCRunC,
    pos: u32,
    cnt: u32,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `r` is valid.
        let w = u64::from(unsafe { (*r).width });
        let off = at + (SIFT_CRUN_HDR as u64) + u64::from(pos) * w;
        let len = (u64::from(cnt) * w) as usize;
        crate::guard::host_try(|eb| {
            // SAFETY: reads `len` bytes into `dst`.
            unsafe { sift_r3_seg_read(seg, off, len, dst.cast(), eb) }
        })
    })
}

/// FFI entrypoint for `sift_cseg_prune_sets`.
///
/// # Safety
/// `seg`, `t`, `keep`, optional `setcut`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_prune_sets(
    seg: *mut SiftColSegmentC,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `t` are valid.
        unsafe { cseg_prune_sets_impl(seg, col, &*t, keep, ulo, uhi, setcut) }
    })
}
