//! Live C-ABI cutover replacing `src/col/f2/gbuf/dv.c`, backed by safe
//! `sift_f2_l0::gbuf_algo`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::gbuf_algo::{
    DvDescSnap, dv_cov_granule_clean, dv_cov_matches, dv_desc_is_older, dv_part_takes_delta,
};
use sift_host::SiftError;

use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::common::{
    err_from_buf, raw_slice, scope_alloc, scope_free, status_from_eb,
};
use crate::f2::storage::l0::delvec::dv_core::dv_read_stream_impl;
use crate::f2::storage::l0::delvec::dv_delta::dv_stamp_impl;
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule;
use crate::f2::storage::l0::delvec::{
    CDv, CDvGran, DESC_DV_BLK_OFF, DESC_DV_GEN_OFF, DESC_DV_NBLOCKS_OFF, DESC_FLAGS_OFF,
    DESC_NDEAD_OFF, INVALID_BLOCK_NUMBER, SIFT_PART_FLAG_DV_SETTLED, desc_u16_mut, desc_u32_mut,
    desc_u64_mut, sift_r3_dv_read_coverage,
};
use crate::f2::storage::l0::gbuf::{
    CPinPtr, sift_cache_adopt_in_raw, sift_cache_commit, sift_cache_delete_cx_raw,
    sift_cache_resync_context, sift_f2_pin_uncache, sift_r3_gb_cache_create_cx_in,
    sift_r3_gb_count_dv_full_load, sift_r3_gb_count_dv_v2_neg_hit,
};

#[inline]
unsafe fn read_desc_snap(d: *const CPartDesc) -> DvDescSnap {
    let dm = d.cast_mut();
    // SAFETY: caller guarantees `d` points to a valid `SiftPartDesc`.
    unsafe {
        DvDescSnap {
            dv_gen: *desc_u64_mut(dm, DESC_DV_GEN_OFF),
            dv_blk: *desc_u32_mut(dm, DESC_DV_BLK_OFF),
            dv_nblocks: *desc_u32_mut(dm, DESC_DV_NBLOCKS_OFF),
            ndead: *desc_u64_mut(dm, DESC_NDEAD_OFF),
            flags: *desc_u16_mut(dm, DESC_FLAGS_OFF),
        }
    }
}

fn pin_retire_dv(pin: CPinPtr) {
    // SAFETY: `pin` is a valid `SiftF2PartPin` pointer.
    unsafe {
        let refcnt = pin.refcnt();
        let dv_cx = *pin.dv_cx();
        if refcnt <= 1 {
            sift_cache_delete_cx_raw(dv_cx);
        } else if (*pin.dv_old()).is_null() {
            *pin.dv_old() = dv_cx;
        } else if !dv_cx.is_null() {
            sift_cache_adopt_in_raw(dv_cx, *pin.dv_old());
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_f2_pin_take_desc(pin_p: *mut c_void, d: *const CPartDesc) {
    let pin = CPinPtr(pin_p.cast());
    // SAFETY: `pin` and `d` are valid `SiftF2PartPin` and `SiftPartDesc` pointers.
    unsafe {
        let d_snap = read_desc_snap(d);
        let cur_snap = read_desc_snap(pin.desc());
        if pin.refcnt() > 1 && dv_desc_is_older(&d_snap, &cur_snap) {
            return;
        }
        ptr::copy_nonoverlapping(d.cast::<u8>(), pin.desc().cast::<u8>(), 312);
        *pin.dv_current() = false;
    }
}

fn pin_load_dv(rel: *mut c_void, pin: CPinPtr, d: *const CPartDesc) -> Result<(), SiftError> {
    // SAFETY: reads DV descriptor snapshot from valid `d`.
    let snap = unsafe { read_desc_snap(d) };
    let mut cx = ptr::null_mut();
    let mut dv = ptr::null_mut();
    let mut len = 0u32;

    if snap.dv_blk != INVALID_BLOCK_NUMBER {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates child memory context for DV allocations.
        cx = unsafe {
            let cur_cx = sift_r3_mcxt_current();
            sift_r3_gb_cache_create_cx_in(cur_cx, c"sift cache f2 part pin dv".as_ptr(), &mut eb)
        };
        if cx.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        // SAFETY: switches into `cx` and reads granule count and `gdir`.
        let (old, ng, gdir) = unsafe {
            (
                sift_r3_mcxt_switch(cx),
                *pin.part().cast::<u8>().add(48).cast::<u32>() as usize,
                pin.gdir(),
            )
        };
        let res = (|| -> Result<*mut CDv, SiftError> {
            let rows = scope_alloc(ng.max(1) * 2, false)?.cast::<u16>();
            // SAFETY: `gdir` holds `ng` 64-byte `GranuleDesc` entries; `rows` holds `ng` `u16`s.
            unsafe {
                let gd_bytes = raw_slice(gdir.cast::<u8>(), ng * 64);
                for g in 0..ng {
                    let off = g * 64 + 12;
                    *rows.add(g) = u16::from_ne_bytes([gd_bytes[off], gd_bytes[off + 1]]);
                }
            }
            let r = dv_read_stream_impl(rel, d, rows, &mut len);
            // SAFETY: `rows` was allocated by `scope_alloc`.
            unsafe { scope_free(rows.cast()) };
            r
        })();
        // SAFETY: restores previous PG MemoryContext.
        unsafe {
            let _ = sift_r3_mcxt_switch(old);
        }
        match res {
            Ok(p) => {
                dv = p;
                // SAFETY: records DV load and adopts `cx` under `pin.cx()`.
                unsafe {
                    sift_r3_gb_count_dv_full_load();
                    sift_cache_adopt_in_raw(cx, pin.cx());
                }
            }
            Err(e) => {
                // SAFETY: cleans up `cx` on error.
                unsafe { sift_cache_delete_cx_raw(cx) };
                return Err(e);
            }
        }
    }
    pin_retire_dv(pin);
    // SAFETY: updates DV fields on `pin` and invalidates stale coverage bitmap.
    unsafe {
        *pin.dv_cx() = cx;
        *pin.dv() = dv;
        *pin.dv_gen() = snap.dv_gen;
        *pin.dv_blk() = snap.dv_blk;
        *pin.dv_len() = len;
        if *pin.dv_cov_valid()
            && !dv_cov_matches(
                true,
                *pin.dv_cov_gen(),
                *pin.dv_cov_blk(),
                *pin.dv_cov_len(),
                snap.dv_gen,
                snap.dv_blk,
                len,
                true,
            )
        {
            if !(*pin.dv_cov_bits()).is_null() {
                scope_free((*pin.dv_cov_bits()).cast());
                *pin.dv_cov_bits() = ptr::null_mut();
            }
            *pin.dv_cov_valid() = false;
        }
    }
    Ok(())
}

fn pin_dv_ensure(
    rel: *mut c_void,
    pin: CPinPtr,
    have_slen: bool,
    cur_slen: u32,
) -> Result<*const CDv, SiftError> {
    // SAFETY: reads DV current state and descriptor snapshot from valid `pin`.
    let (d, is_cur, p_gen, p_blk, p_len, d_snap) = unsafe {
        let d = pin.desc();
        (
            d,
            *pin.dv_current(),
            *pin.dv_gen(),
            *pin.dv_blk(),
            *pin.dv_len(),
            read_desc_snap(d),
        )
    };
    if !is_cur {
        let mut need = d_snap.dv_gen != p_gen || d_snap.dv_blk != p_blk;
        if !need && dv_part_takes_delta(&d_snap, SIFT_PART_FLAG_DV_SETTLED as u16) {
            let slen = if have_slen {
                cur_slen
            } else {
                dv_stamp_impl(rel, d_snap.dv_blk)?.pages
            };
            need = slen != p_len;
        }
        if need {
            pin_load_dv(rel, pin, d)?;
            // SAFETY: updates cache accounting when `pin` is cached.
            unsafe {
                if !pin.uncached() {
                    sift_cache_resync_context(pin.cx());
                    if !sift_cache_commit() {
                        sift_f2_pin_uncache(pin.0.cast());
                    }
                }
            }
        }
        // SAFETY: marks `pin.dv_current = true`.
        unsafe { *pin.dv_current() = true };
    }
    // SAFETY: returns cached DV pointer.
    Ok(unsafe { *pin.dv() })
}

fn pin_dv_cov_clean(
    rel: *mut c_void,
    pin: CPinPtr,
    g: u32,
    have_slen: &mut bool,
    slen_out: &mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: snapshots DV and coverage state from `pin`.
    let (d, d_snap, has_dv, p_gen, p_blk, p_len, cov_valid, cov_gen, cov_blk, cov_len) = unsafe {
        let d = pin.desc();
        (
            d,
            read_desc_snap(d),
            !(*pin.dv()).is_null(),
            *pin.dv_gen(),
            *pin.dv_blk(),
            *pin.dv_len(),
            *pin.dv_cov_valid(),
            *pin.dv_cov_gen(),
            *pin.dv_cov_blk(),
            *pin.dv_cov_len(),
        )
    };
    if d_snap.dv_blk == INVALID_BLOCK_NUMBER {
        return Ok(true);
    }
    let takes = dv_part_takes_delta(&d_snap, SIFT_PART_FLAG_DV_SETTLED as u16);
    if has_dv && p_gen == d_snap.dv_gen && p_blk == d_snap.dv_blk {
        let mut cur_len = p_len;
        if takes {
            cur_len = dv_stamp_impl(rel, d_snap.dv_blk)?.pages;
            *have_slen = true;
            *slen_out = cur_len;
        }
        if cur_len == p_len {
            // SAFETY: marks DV current and reads coverage slice when valid.
            let clean = unsafe {
                *pin.dv_current() = true;
                if dv_cov_matches(
                    cov_valid,
                    cov_gen,
                    cov_blk,
                    cov_len,
                    d_snap.dv_gen,
                    d_snap.dv_blk,
                    cur_len,
                    takes,
                ) {
                    let bits = raw_slice(*pin.dv_cov_bits(), *pin.dv_cov_nwords() as usize);
                    dv_cov_granule_clean(bits, g)
                } else {
                    false
                }
            };
            if clean {
                // SAFETY: increments negative hit counter.
                unsafe { sift_r3_gb_count_dv_v2_neg_hit() };
                return Ok(true);
            }
            return Ok(false);
        }
    }
    let mut need_cov = !dv_cov_matches(
        cov_valid,
        cov_gen,
        cov_blk,
        cov_len,
        d_snap.dv_gen,
        d_snap.dv_blk,
        0,
        false,
    );
    if !need_cov && takes {
        let sl = if *have_slen {
            *slen_out
        } else {
            let v = dv_stamp_impl(rel, d_snap.dv_blk)?.pages;
            *have_slen = true;
            *slen_out = v;
            v
        };
        need_cov = sl != cov_len;
    }
    if need_cov {
        // SAFETY: reads DV coverage bitmap inside `pin.cx()` and stores it on `pin`.
        let (st, eb, ok, slen) = unsafe {
            let old = sift_r3_mcxt_switch(pin.cx());
            let mut bits = ptr::null_mut();
            let mut nwords = 0u32;
            let mut slen = 0u32;
            let mut ok = false;
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_r3_dv_read_coverage(
                rel,
                d,
                &mut bits,
                &mut nwords,
                &mut slen,
                &mut ok,
                &mut eb,
            );
            let _ = sift_r3_mcxt_switch(old);
            if st == SiftStatus::Ok {
                if !(*pin.dv_cov_bits()).is_null() {
                    scope_free((*pin.dv_cov_bits()).cast());
                    *pin.dv_cov_bits() = ptr::null_mut();
                }
                *pin.dv_cov_valid() = ok;
                *pin.dv_cov_bits() = bits;
                *pin.dv_cov_nwords() = nwords;
                *pin.dv_cov_gen() = d_snap.dv_gen;
                *pin.dv_cov_blk() = d_snap.dv_blk;
                *pin.dv_cov_len() = slen;
            }
            (st, eb, ok, slen)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if ok {
            *have_slen = true;
            *slen_out = slen;
        }
    }
    // SAFETY: reads finalized coverage validity and slice.
    let clean = unsafe {
        if *pin.dv_cov_valid() {
            let bits = raw_slice(*pin.dv_cov_bits(), *pin.dv_cov_nwords() as usize);
            dv_cov_granule_clean(bits, g)
        } else {
            false
        }
    };
    if clean {
        // SAFETY: increments negative hit counter.
        unsafe { sift_r3_gb_count_dv_v2_neg_hit() };
        return Ok(true);
    }
    Ok(false)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pin_dv`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_dv(p_0: *mut c_void, p_1: *mut c_void) -> *const CDv {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            sift_r3_pin_dv(p_0, p_1, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pin_dv(
    rel: *mut c_void,
    pin_p: *mut c_void,
    out: *mut *const CDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let dv = pin_dv_ensure(rel, CPinPtr(pin_p.cast()), false, 0)?;
        // SAFETY: `out` is writable.
        unsafe { *out = dv };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_pin_dv_granule`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_dv_granule(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: u32,
) -> *const CDvGran {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            sift_r3_pin_dv_granule(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pin_dv_granule(
    rel: *mut c_void,
    pin_p: *mut c_void,
    g: u32,
    out: *mut *const CDvGran,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let pin = CPinPtr(pin_p.cast());
        let mut have_slen = false;
        let mut cur_slen = 0u32;
        // SAFETY: checks `dv_current`, `dv`, and optional coverage fast path.
        let (is_cur, dv_is_null, fast_clean) = unsafe {
            let cur = *pin.dv_current();
            let nul = (*pin.dv()).is_null();
            let clean = cur
                && !nul
                && *pin.dv_cov_valid()
                && dv_cov_granule_clean(
                    raw_slice(*pin.dv_cov_bits(), *pin.dv_cov_nwords() as usize),
                    g,
                );
            (cur, nul, clean)
        };
        if !is_cur {
            if pin_dv_cov_clean(rel, pin, g, &mut have_slen, &mut cur_slen)? {
                // SAFETY: `out` is writable.
                unsafe { *out = ptr::null() };
                return Ok(());
            }
        } else if dv_is_null {
            // SAFETY: `out` is writable.
            unsafe { *out = ptr::null() };
            return Ok(());
        } else if fast_clean {
            // SAFETY: records negative hit and writes null output.
            unsafe {
                sift_r3_gb_count_dv_v2_neg_hit();
                *out = ptr::null();
            }
            return Ok(());
        }
        let dv = pin_dv_ensure(rel, pin, have_slen, cur_slen)?;
        // SAFETY: queries granule `g` from `dv` when non-null and writes `*out`.
        unsafe {
            *out = if dv.is_null() {
                ptr::null()
            } else {
                sift_dv_granule(dv, g)
            };
        }
        Ok(())
    })
}
