//! Format 1 segment superunits, key groups, page masks, and superblock spans — FFI entrypoints
//! (`seg/pagg.c` part 2 FFI).

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SIFT_COLS_INT;
use crate::am_table_ffi::col_api::SIFT_COLS_STR;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip2_f1::pagg_types::{
    SIFT_CAGG_SUMSQ_OVF, SIFT_SUPER_LEAF_OK, SiftCAggC, SiftCSuperLeafC,
};
use crate::flip2_f1::wide::SiftW128C;
use crate::flip2_f1::{SIFT_COLZ_CONST, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::r3_f1_bm_ffi::abi::{SIFT_SEC_DICTIDX, SUPER_KMAGIC};
use crate::r3_f1_bm_ffi::align8_u64;
use crate::r3_f1_bm_ffi::seg::pagg_super::{
    SiftCSbSpanC, SuperPart, cseg_super_count_impl, seg_keyed, super_at_impl, super_blob,
    super_dset_mask_impl, super_has_rollup_impl, super_header, super_leaf_ok, super_pm_off,
    super_range_impl, super_sets_part, unit_pagemasks_impl,
};
use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, seg_corrupt, seg_sec_ref, sift_r3_seg_read};

/// FFI entrypoint for `sift_cseg_super_fan`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_fan(
    seg: *mut SiftColSegmentC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads superunit header.
        let h = unsafe { super_header(seg)? };
        // SAFETY: `out` is valid.
        unsafe { *out = if h.is_null() { 0 } else { (*h).fan } };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_keyed`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_keyed(
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads superunit header.
        let h = unsafe { super_header(seg)? };
        // SAFETY: `out` is valid.
        unsafe { *out = !h.is_null() && (*h).magic == SUPER_KMAGIC };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_count`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_count(
    seg: *mut SiftColSegmentC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let n = unsafe { cseg_super_count_impl(seg)? };
        // SAFETY: `out` is valid.
        unsafe { *out = n };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_range`.
///
/// # Safety
/// `seg`, `first`, `n`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_range(
    seg: *mut SiftColSegmentC,
    k: u32,
    first: *mut u32,
    n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg`, `first`, `n` are valid.
        unsafe { super_range_impl(seg, k, first, n) }
    })
}

/// FFI entrypoint for `sift_cseg_super_at`.
///
/// # Safety
/// `seg`, `k`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_at(
    seg: *mut SiftColSegmentC,
    u: u32,
    skip: u32,
    k: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `k` are valid.
        let ok = unsafe { super_at_impl(seg, u, skip, k)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_of`.
///
/// # Safety
/// `seg`, `k`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_of(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    k: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads superunit header.
        let h = unsafe { super_header(seg)? };
        let mut found = false;
        if !h.is_null() {
            let mut skip = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `super_at_impl`.
            while unsafe { super_at_impl(seg, first, skip, k)? } {
                let mut f = 0u32;
                let mut m = 0u32;
                // SAFETY: `k` was populated by `super_at_impl`.
                unsafe { super_range_impl(seg, *k, &mut f, &mut m)? };
                if m == n {
                    found = true;
                    break;
                }
                skip += 1;
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = found };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_unit_pagemasks`.
///
/// # Safety
/// `seg`, `pm`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_unit_pagemasks(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    pm: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `pm` are valid.
        unsafe { unit_pagemasks_impl(seg, first, n, pm) }
    })
}

/// FFI entrypoint for `sift_cseg_unit_pagemask`.
///
/// # Safety
/// `seg`, `pm`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_unit_pagemask(
    seg: *mut SiftColSegmentC,
    u: u32,
    pm: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads superunit header.
        let h = unsafe { super_header(seg)? };
        // SAFETY: `seg` is valid.
        if h.is_null() || u >= unsafe { (*seg).nsb } {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: reads single unit pagemask.
        unsafe { unit_pagemasks_impl(seg, u, 1, pm)? };
        // SAFETY: `out` is valid.
        unsafe { *out = true };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_sb_spans`.
///
/// # Safety
/// `seg`, `spans`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_sb_spans(
    seg: *mut SiftColSegmentC,
    spans: *mut *const SiftCSbSpanC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `seg.priv_ptr` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
        let pv = unsafe { &mut *s.priv_ptr };
        if pv.spans.is_null() {
            let nsb = s.nsb as usize;
            let keyed = seg_keyed(s);
            let mut r = Vec::with_capacity(nsb.max(1));
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `super_header`.
            let has_super = !unsafe { super_header(seg)? }.is_null();
            let sb_pages = SIFT_SB_PAGES as u32;
            for u in 0..nsb {
                if !keyed {
                    // SAFETY: `u < nsb`.
                    let id = unsafe { (*s.sbdir.add(u)).id };
                    r.push(SiftCSbSpanC { lo: id, hi: id });
                } else if has_super {
                    let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
                    // SAFETY: reads single unit pagemask.
                    unsafe { unit_pagemasks_impl(seg, u as u32, 1, pm.as_mut_ptr())? };
                    r.push(SiftCSbSpanC {
                        lo: (pm[0] as u32) / sb_pages,
                        hi: ((pm[0] >> 32) as u32) / sb_pages,
                    });
                } else {
                    r.push(SiftCSbSpanC {
                        lo: 0,
                        hi: u32::MAX,
                    });
                }
            }
            if keyed {
                r.sort_unstable_by_key(|x| x.lo);
            }
            let mut merged: Vec<SiftCSbSpanC> = Vec::with_capacity(r.len());
            for sp in r {
                if let Some(last) = merged.last_mut()
                    && u64::from(sp.lo) <= u64::from(last.hi) + 1
                {
                    if sp.hi > last.hi {
                        last.hi = sp.hi;
                    }
                } else {
                    merged.push(sp);
                }
            }
            let n = merged.len();
            // SAFETY: allocates cached span array in `s.mcxt`.
            let dst: *mut SiftCSbSpanC =
                unsafe { host_alloc(s.mcxt, n.max(1) * size_of::<SiftCSbSpanC>(), 4, false) }
                    .cast();
            if n > 0 {
                // SAFETY: `dst` has `n` writable slots.
                unsafe { ptr::copy_nonoverlapping(merged.as_ptr(), dst, n) };
            }
            pv.spans = dst.cast();
            pv.nspans = n as u32;
        }
        // SAFETY: writes outputs.
        unsafe {
            *spans = pv.spans.cast();
            *out = pv.nspans;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_agg`.
///
/// # Safety
/// `seg`, `a`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_super_agg(
    seg: *mut SiftColSegmentC,
    col: c_int,
    k: u32,
    a: *mut SiftCAggC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads superunit header.
        let h = unsafe { super_header(seg)? };
        // SAFETY: `seg`, `seg.schema`, `seg.priv_ptr` are valid.
        let s = unsafe { &*seg };
        let c = col as usize;
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let def = unsafe { &*(*s.schema).cols.add(c) };
        // SAFETY: `h` is valid and non-null per caller contract.
        if h.is_null() || k >= unsafe { (*h).nsu } || !super_leaf_ok(def) {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `h` and `s.priv_ptr` are valid.
        let hr = unsafe { &*h };
        // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
        let pv = unsafe { &mut *s.priv_ptr };
        // SAFETY: `pv.sleaf` covers `ncols`.
        if unsafe { (*pv.sleaf.add(c)).is_null() } {
            let mut slot = 0u64;
            for j in 0..c {
                // SAFETY: `j < ncols`.
                if super_leaf_ok(unsafe { &*(*s.schema).cols.add(j) }) {
                    slot += 1;
                }
            }
            let nsu = hr.nsu as usize;
            let bytes = nsu * size_of::<SiftCSuperLeafC>();
            // SAFETY: allocates super-leaf array in `s.mcxt`.
            let blk: *mut SiftCSuperLeafC =
                unsafe { host_alloc(s.mcxt, bytes.max(1), 8, false) }.cast();
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `lagg_off`.
            let sdir = unsafe { (*pv.pagg).lagg_off(((*pv.pagg).ncols as usize) + 4) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
            let off = unsafe { seg_sec_ref(s, SIFT_SEC_DICTIDX).off }
                + (pv.pagg_end as u64)
                + sdir
                + super_pm_off(hr)
                + u64::from(s.nsb) * (SIFT_PAGEMASK_WORDS as u64) * 8
                + slot * (bytes as u64);
            crate::guard::host_try(|eb| {
                // SAFETY: reads `bytes` into `blk`.
                unsafe { sift_r3_seg_read(seg, off, bytes, blk.cast(), eb) }
            })?;
            for i in 0..nsu {
                // SAFETY: `i < nsu`.
                let l = unsafe { &*blk.add(i) };
                let bad = (l.flags & !(SIFT_CAGG_SUMSQ_OVF | SIFT_SUPER_LEAF_OK)) != 0
                    || (l.zflags & !SIFT_COLZ_CONST) != 0
                    || if (l.flags & SIFT_SUPER_LEAF_OK) != 0 {
                        l.nnull > l.nvals
                            || (l.nnull < l.nvals && l.min > l.max)
                            || ((l.flags & SIFT_CAGG_SUMSQ_OVF) != 0
                                && (l.sumsq_lo != 0 || l.sumsq_hi != 0))
                            || (def.store == SIFT_COLS_STR
                                && (l.sum_lo != 0
                                    || l.sum_hi != 0
                                    || l.sumsq_lo != 0
                                    || l.sumsq_hi != 0
                                    || l.flags != SIFT_SUPER_LEAF_OK))
                    } else {
                        l.flags != 0
                            || l.zflags != 0
                            || l.nvals != 0
                            || l.nnull != 0
                            || l.sum_lo != 0
                            || l.sum_hi != 0
                    };
                if bad {
                    return Err(seg_corrupt(format!(
                        "The summary of leaf {col} in superunit {i} is malformed."
                    )));
                }
            }
            // SAFETY: caches `blk`.
            unsafe { *pv.sleaf.add(c) = blk };
        }
        // SAFETY: `k < nsu`.
        let r = unsafe { &*(*pv.sleaf.add(c)).add(k as usize) };
        if (r.flags & SIFT_SUPER_LEAF_OK) == 0 {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: populates `*a` and `*out`.
        unsafe {
            *a = SiftCAggC {
                nvals: r.nvals,
                nnull: r.nnull,
                min: r.min,
                max: r.max,
                sum_f: 0.0,
                sum: SiftW128C {
                    lo: r.sum_lo,
                    hi: r.sum_hi as i64,
                },
                sumsq: SiftW128C {
                    lo: r.sumsq_lo,
                    hi: r.sumsq_hi as i64,
                },
                zflags: r.zflags,
                flags: r.flags & SIFT_CAGG_SUMSQ_OVF,
                has_sums: def.store == SIFT_COLS_INT,
            };
            *out = true;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_cube`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_super_cube(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { super_blob(seg, k, SuperPart::Merged, len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_extra`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_super_extra(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { super_blob(seg, k, SuperPart::Extra, len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_rollup`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_rollup(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { super_blob(seg, k, SuperPart::Rollup, len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_days`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_days(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: reads cached sets part.
        let b = unsafe { super_sets_part(seg, k, len)? };
        // SAFETY: `len` and `out` are valid.
        unsafe {
            if b.is_null() {
                *len = 0;
                *out = ptr::null();
            } else {
                *len = ptr::read_unaligned(b.cast::<u64>()) as u32;
                *out = b.add(8);
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_sets`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_sets(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: reads cached sets part.
        let b = unsafe { super_sets_part(seg, k, len)? };
        // SAFETY: `len` and `out` are valid.
        unsafe {
            if b.is_null() {
                *out = ptr::null();
            } else {
                let days = align8_u64(ptr::read_unaligned(b.cast::<u64>()));
                let skip = 8 + (days as usize);
                *len -= skip as u32;
                *out = b.add(skip);
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_has_sets`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_has_sets(
    seg: *mut SiftColSegmentC,
    k: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let has = unsafe { super_dset_mask_impl(seg, k)? } != 0;
        // SAFETY: `out` is valid.
        unsafe { *out = has };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_dset_mask`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_dset_mask(
    seg: *mut SiftColSegmentC,
    k: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let mask = unsafe { super_dset_mask_impl(seg, k)? };
        // SAFETY: `out` is valid.
        unsafe { *out = mask };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_has_rollup`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_has_rollup(
    seg: *mut SiftColSegmentC,
    k: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let has = unsafe { super_has_rollup_impl(seg, k)? };
        // SAFETY: `out` is valid.
        unsafe { *out = has };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_sets_count`.
///
/// # Safety
/// `seg`, `groups`, `units`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_sets_count(
    seg: *mut SiftColSegmentC,
    groups: *mut u32,
    units: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut g = 0u32;
        let mut u = 0u32;
        // SAFETY: counts groups with sets.
        let nsu = unsafe { cseg_super_count_impl(seg)? };
        for k in 0..nsu {
            // SAFETY: checks group `k`.
            if unsafe { super_dset_mask_impl(seg, k)? } != 0 {
                g += 1;
                // SAFETY: `pv.sgn` has `nsu` entries for keyed superunits.
                u += unsafe { *(*(*seg).priv_ptr).sgn.add(k as usize) };
            }
        }
        // SAFETY: writes outputs.
        unsafe {
            *groups = g;
            *units = u;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_super_rollups`.
///
/// # Safety
/// `seg`, `groups`, `units`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_super_rollups(
    seg: *mut SiftColSegmentC,
    groups: *mut u32,
    units: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut g = 0u32;
        let mut u = 0u32;
        // SAFETY: counts groups with rollups.
        let nsu = unsafe { cseg_super_count_impl(seg)? };
        for k in 0..nsu {
            // SAFETY: checks group `k`.
            if unsafe { super_has_rollup_impl(seg, k)? } {
                g += 1;
                // SAFETY: `pv.sgn` has `nsu` entries for keyed superunits.
                u += unsafe { *(*(*seg).priv_ptr).sgn.add(k as usize) };
            }
        }
        // SAFETY: writes outputs.
        unsafe {
            *groups = g;
            *units = u;
        }
        Ok(())
    })
}
