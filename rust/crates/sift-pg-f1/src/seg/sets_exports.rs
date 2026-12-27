//! FFI entrypoints for Format 1 segment sets, HLL, key tables, and sorted runs (`seg/sets.c`).

use crate::seg::seg_core::seg_read_impl;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use crate::core::ctest::SiftCTestC;
use crate::pagg::types::SiftCHistDimC;
use crate::seg::sets::{
    crun_bytes, cseg_prune_sets_impl, cseg_run_impl, cseg_set_impl, hll_leaf_impl,
    seg_ktab_span_impl, seg_set_leaf_impl,
};
use crate::seg::{
    SIFT_CRUN_HDR, SIFT_CSET_PLIST_K, SIFT_CSET_PRES_K, SIFT_CSET_RUNS_K, SiftCHeadEntC,
    SiftCPresenceC, SiftColSegmentC, seg_corrupt,
};
use crate::table::col::ktab::sift_ktab_decode;
use crate::table::col::runs::{SiftCRunC, sift_crun_head_counts, sift_crun_total};
use crate::table::col::setsum::SiftCSetC;
use crate::table::col::setsum_query::{sift_cset_members, sift_cset_open};
use crate::table::host_helpers::host_alloc;
use sift_pg_core::sys::hll::sift_hll_check;

/* ---------- FFI entrypoints for seg/sets.c ---------- */

/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_set(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    len: &mut u32,
    out: &mut *const u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` and `len` are valid.
    let b = unsafe { cseg_set_impl(seg, col, u, &mut *len)? };
    *out = b;
    Ok(())
}

/// FFI entrypoint for `sift_cseg_presence`.
///
/// # Safety
/// `seg`, `p`, `out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_presence(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    p: *mut SiftCPresenceC,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut blen = 0u32;
        let blob = cseg_set_impl(seg, col, u, &mut blen)?;
        if blob.is_null() {
            *out = false;
            return Ok(());
        }
        let mut cs: SiftCSetC = core::mem::zeroed();
        if !sift_cset_open(blob, blen, &mut cs) {
            return Err(seg_corrupt(format!(
                "The small-set summary of leaf {col} in unit {u} is malformed."
            )));
        }
        let pr = &mut *p;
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
            pr.keys = host_alloc(ptr::null_mut(), (cs.n as usize).max(1) * 8, 8, false).cast();
            sift_cset_members(&cs, pr.keys);
            *out = true;
            return Ok(());
        }
        if cs.kind != SIFT_CSET_PRES_K {
            *out = false;
            return Ok(());
        }
        pr.wbase = cs.base / 64;
        pr.nwords = cs.nbits / 64;
        pr.words = cs.data;
        *out = true;
        Ok(())
    }
}

/// # Safety
/// `seg`, `len`, `out` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_hll(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    len: *mut u32,
    out: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *len = 0;
        let Some(sl) = hll_leaf_impl(seg, col)? else {
            *out = ptr::null();
            return Ok(());
        };
        let pv = &mut *(*seg).priv_ptr;
        let blob = super::sets::read_sets_unit_blob(
            seg,
            col,
            u,
            sl,
            pv.hlldir.add(col as usize),
            &mut pv.hllbuf,
            &mut pv.hllcap,
            len,
            "sketches",
        )?;
        if !blob.is_null() && !sift_hll_check(blob, *len) {
            return Err(seg_corrupt(format!(
                "The sketch of leaf {col} in unit {u} is malformed."
            )));
        }
        *out = blob;
        Ok(())
    }
}

/// # Safety
/// `seg`, `out` must be valid pointers.
pub unsafe fn sift_rs_cseg_ktab(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut *const SiftCHistDimC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut off = 0u64;
        let mut len = 0u64;
        if !seg_ktab_span_impl(seg, &mut off, &mut len)? {
            *out = ptr::null();
            return Ok(());
        }
        let s = &*seg;
        let pv = &mut *s.priv_ptr;
        if pv.ktdim.is_null() {
            let mut buf = vec![0u8; len as usize];
            seg_read_impl(seg, off, len as usize, buf.as_mut_ptr())?;
            let ncols = (*s.schema).ncols as usize;
            let dim: *mut *mut SiftCHistDimC = host_alloc(
                s.mcxt,
                ncols.max(1) * size_of::<*mut SiftCHistDimC>(),
                8,
                true,
            )
            .cast();
            let mut at = 0usize;
            while at < (len as usize) {
                let d: *mut SiftCHistDimC =
                    host_alloc(s.mcxt, size_of::<SiftCHistDimC>(), 8, false).cast();
                let n = sift_ktab_decode(
                    s.schema,
                    buf.as_ptr().add(at),
                    ((len as usize) - at) as u32,
                    s.mcxt,
                    d,
                );
                if n == 0 || !(*dim.add((*d).leaf as usize)).is_null() {
                    return Err(seg_corrupt(format!(
                        "The key table at {at} of the section is malformed."
                    )));
                }
                *dim.add((*d).leaf as usize) = d;
                at += n as usize;
            }
            pv.ktdim = dim;
        }
        *out = *pv.ktdim.add(col as usize);
        Ok(())
    }
}

/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_hll_kinds(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` is valid.
    let fl = unsafe { hll_leaf_impl(seg, col)? }.map_or(0, |r| r.flags);
    *out = fl;
    Ok(())
}

/// # Safety
/// `seg`, `r`, `at`, `out` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_run(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    r: *mut SiftCRunC,
    at: *mut u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg`, `r`, `at` are valid.
    let ok = unsafe { cseg_run_impl(seg, col, u, r, at)? };
    // SAFETY: `out` is valid.
    unsafe { *out = ok };
    Ok(())
}

/// # Safety
/// `seg`, `out` must be valid pointers.
pub unsafe fn sift_rs_cseg_set_kinds(
    seg: *mut SiftColSegmentC,
    col: c_int,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` is valid.
    let fl = unsafe { seg_set_leaf_impl(seg, col)? }.map_or(0, |r| r.flags);
    // SAFETY: `out` is valid.
    unsafe { *out = fl };
    Ok(())
}

/// # Safety
/// `seg`, `r`, `dst`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_run_blob(
    seg: *mut SiftColSegmentC,
    at: u64,
    r: &SiftCRunC,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `sift_crun_total` is a Rust FFI helper.
    let len = unsafe { sift_crun_total(r) } as usize;
    // SAFETY: reads `len` bytes into `dst`.
    unsafe { seg_read_impl(seg, at, len, dst) }
}

/// FFI entrypoint for `sift_cseg_run_heads`.
///
/// # Safety
/// `seg`, `r`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_run_heads(
    seg: *mut SiftColSegmentC,
    at: u64,
    r: *const SiftCRunC,
    out: *mut SiftCHeadEntC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let rr = &*r;
        let mut nlo = 0u32;
        let mut nhi = 0u32;
        sift_crun_head_counts(rr.heads, rr.n, &mut nlo, &mut nhi);
        let off = at + crun_bytes(rr.kind, rr.n);
        let len = ((nlo + nhi) as usize) * size_of::<SiftCHeadEntC>();
        seg_read_impl(seg, off, len, out.cast())
    }
}

/// # Safety
/// `seg`, `r`, `dst`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_run_bytes_read(
    seg: *mut SiftColSegmentC,
    at: u64,
    r: *const SiftCRunC,
    pos: u32,
    cnt: u32,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `r` is valid.
    let w = u64::from(unsafe { (*r).width });
    let off = at + (SIFT_CRUN_HDR as u64) + u64::from(pos) * w;
    let len = (u64::from(cnt) * w) as usize;
    // SAFETY: reads `len` bytes into `dst`.
    unsafe { seg_read_impl(seg, off, len, dst) }
}

/// FFI entrypoint for `sift_cseg_prune_sets`.
///
/// # Safety
/// `seg`, `t`, `keep`, optional `setcut`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_prune_sets(
    seg: *mut SiftColSegmentC,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `seg` and `t` are valid.
    unsafe { cseg_prune_sets_impl(seg, col, &*t, keep, ulo, uhi, setcut) }
}
