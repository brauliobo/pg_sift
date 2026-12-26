//! Pure-Rust replacements for `sift_r3_dv_settle_part_try`, `sift_r3_dv_set_meta_try`,
//! `r3_dv_drop`, and `r3_fold_prepare` in `src/col/f2/del/pg.c`, backed by safe
//! `#![forbid(unsafe_code)]` `sift_f2_l0::delvec_algo`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_HAS_TIME0, SIFT_ZONE_NONE};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::delvec_algo::dv_dirty_zone_bounds;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::{
    sift_r3_dv_extents_push, sift_r3_dv_settle, sift_r3_dv_write,
};
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CDv, CDvGranuleEntry, CDvHeaderData, CExtent, INVALID_BLOCK_NUMBER, SIFT_PART_FLAG_DV_SETTLED,
    dv_entries_off, sift_r3_dv_alloc_scratch_cx, sift_r3_dv_delete_release_cx,
};
use crate::r3_f2_gp_ffi::err_from_buf;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_manifest_new_gen_try;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_section;
use crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::{sift_f2_pin_release, sift_r3_pin_open};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CZone;
use crate::r3_f2_gp_ffi::granule_part_ffi::{SEC_ZONES, part_ncols, part_ngranules};

use crate::f2::storage::abi::consts::SIFT_PART_DESC_DV_TAIL_KNOWN;
use crate::f2::storage::abi::consts::SIFT_PART_DESC_HAS_DELTA_TAIL;
const SIFT_PART_DESC_DV_META: u16 = 16;

use crate::r3_f2_gp_ffi::delvec_ffi::pg_leaf::sift_r3_dv_settle_aux_try;

/// Clears all deletion-vector metadata fields on `SiftPartDesc` (`r3_dv_drop`).
pub(crate) unsafe fn dv_drop_desc(d: *mut CPartDesc) {
    // SAFETY: `d` is a valid 312-byte `SiftPartDesc` pointer with verified field offsets.
    unsafe {
        let base = d.cast::<u8>();
        (*d).dv_blk = INVALID_BLOCK_NUMBER;
        (*d).dv_nblocks = 0;
        (*d).dv_gen = 0;
        (*d).dv_max_xid = 0;
        *base.add(64).cast::<u64>() = 0; // ndead
        (*d).flags &= !(SIFT_PART_FLAG_DV_SETTLED as u16);
        let sf = base.add(228).cast::<u16>();
        *sf &= !(SIFT_PART_DESC_HAS_DELTA_TAIL
            | SIFT_PART_DESC_DV_TAIL_KNOWN
            | SIFT_PART_DESC_DV_META);
        *base.add(232).cast::<u64>() = 0; // dv_nrows
        *base.add(240).cast::<i64>() = 0; // dv_time_min
        *base.add(248).cast::<i64>() = 0; // dv_time_max
    }
}

struct PinReleaseGuard(*mut c_void);
impl Drop for PinReleaseGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: releases uncached pin opened by `sift_r3_pin_open`.
            unsafe { sift_f2_pin_release(self.0) };
        }
    }
}

struct ScratchCxGuard {
    old: *mut c_void,
    scx: *mut c_void,
}
impl Drop for ScratchCxGuard {
    fn drop(&mut self) {
        // SAFETY: always restores `old` context and deletes `scx`.
        unsafe {
            let _ = sift_r3_mcxt_switch(self.old);
            if !self.scx.is_null() {
                sift_r3_dv_delete_release_cx(self.scx);
            }
        }
    }
}

/// Pure-Rust replacement for `sift_r3_dv_settle_part_try`.
pub(crate) unsafe fn dv_settle_part_impl(
    rel: *mut c_void,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CExtent,
    nrelease: *mut c_int,
) -> Result<(), SiftError> {
    let mut store: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `op = 0` opens `SiftF2Store *` for `rel`.
    let st0 =
        unsafe { sift_r3_dv_settle_aux_try(0, rel, 0, 0, &mut store, ptr::null_mut(), &mut eb) };
    if st0 != SiftStatus::Ok {
        return Err(err_from_buf(st0, &eb));
    }
    let mut pin: *mut c_void = ptr::null_mut();
    // SAFETY: opens uncached pin via Rust `sift_r3_pin_open`.
    let st1 = unsafe { sift_r3_pin_open(rel, store, d, part_id, true, &mut pin, &mut eb) };
    if st1 != SiftStatus::Ok {
        return Err(err_from_buf(st1, &eb));
    }
    let _pin_guard = PinReleaseGuard(pin);

    // SAFETY: captures caller context and creates small scratch context.
    let old = unsafe { sift_r3_mcxt_current() };
    // SAFETY: creates scratch context under `old`.
    let scx = unsafe { sift_r3_dv_alloc_scratch_cx(old, c"sift dv settle".as_ptr(), &mut eb) };
    if scx.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    let _cx_guard = ScratchCxGuard { old, scx };

    // SAFETY: switches into `scx` to decode and settle DV.
    unsafe {
        let _ = sift_r3_mcxt_switch(scx);
    }
    let mut dv: *const CDv = ptr::null();
    // SAFETY: reads DV via Rust `sift_r3_pin_dv`.
    let st2 = unsafe { sift_r3_pin_dv(rel, pin, &mut dv, &mut eb) };
    if st2 != SiftStatus::Ok {
        return Err(err_from_buf(st2, &eb));
    }
    let mut stripped = 0u64;
    let mut settled: *mut CDv = ptr::null_mut();
    // SAFETY: settles DV against `horizon` via Rust `sift_r3_dv_settle`.
    let st3 = unsafe { sift_r3_dv_settle(dv, horizon, &mut stripped, &mut settled, &mut eb) };
    if st3 != SiftStatus::Ok {
        return Err(err_from_buf(st3, &eb));
    }
    // SAFETY: switches back to `old` before pushing release extents.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    if stripped != 0 {
        // SAFETY: `op = 1` emits `sift_wal_snapshot_conflict(rel, d->dv_blk, stripped)`.
        let st_c = unsafe {
            sift_r3_dv_settle_aux_try(
                1,
                rel,
                (*d).dv_blk,
                stripped,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut eb,
            )
        };
        if st_c != SiftStatus::Ok {
            return Err(err_from_buf(st_c, &eb));
        }
    }
    // SAFETY: pushes old DV extents onto `release`/`nrelease` in `old` context.
    let st4 = unsafe { sift_r3_dv_extents_push(rel, d, release, nrelease, &mut eb) };
    if st4 != SiftStatus::Ok {
        return Err(err_from_buf(st4, &eb));
    }
    // SAFETY: reads `settled.ndirty`.
    if unsafe { (*settled).ndirty } == 0 {
        // SAFETY: clears DV fields on `d`.
        unsafe { dv_drop_desc(d) };
    } else {
        // SAFETY: switches to `scx` to allocate gen and write settled DV.
        unsafe {
            let _ = sift_r3_mcxt_switch(scx);
        }
        let mut new_gen = 0u64;
        // SAFETY: allocates 1 manifest generation.
        let st5 = unsafe { sift_r3_pf_manifest_new_gen_try(rel, &mut new_gen, &mut eb) };
        if st5 != SiftStatus::Ok {
            return Err(err_from_buf(st5, &eb));
        }
        let mut out_ext = CExtent::default();
        // SAFETY: writes settled DV via Rust `sift_r3_dv_write`.
        let st6 = unsafe {
            (*settled).dv_gen = new_gen;
            sift_r3_dv_write(rel, settled, part_id, d, &mut out_ext, &mut eb)
        };
        if st6 != SiftStatus::Ok {
            return Err(err_from_buf(st6, &eb));
        }
    }
    Ok(())
}

/// Pure-Rust replacement for `sift_r3_dv_set_meta_try`.
pub(crate) unsafe fn sift_r3_dv_set_meta_try(
    rel: *mut c_void,
    part_id: u32,
    h_ptr: *const CDvHeaderData,
    d: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let mut tcol: c_int = -1;
        // SAFETY: `op = 2` records `dv_set_meta_visits` and returns `tcol` (or `-1` if derived/unavailable).
        let st0 =
            unsafe { sift_r3_dv_settle_aux_try(2, rel, 0, 0, ptr::null_mut(), &mut tcol, &mut eb) };
        if st0 != SiftStatus::Ok {
            return Err(err_from_buf(st0, &eb));
        }
        // SAFETY: `h_ptr` and `d` are valid pointers; verified field offsets on `SiftPartDesc`.
        let (ndirty, ndead, flags, ext_flags, hdr_blk, ngranules, tmin0, tmax0) = unsafe {
            let h = &*h_ptr;
            let base = d.cast::<u8>();
            *base.add(232).cast::<u64>() = h.ndead_total;
            *base.add(228).cast::<u16>() &= !SIFT_PART_DESC_DV_META;
            *base.add(240).cast::<i64>() = 0;
            *base.add(248).cast::<i64>() = 0;
            (
                h.ndirty_granules,
                h.ndead_total,
                (*d).flags,
                ((*d).level >> 8) as u8,
                (*d).header_blk,
                *base.add(224).cast::<u32>(),
                *base.add(160).cast::<i64>(),
                *base.add(176).cast::<i64>(),
            )
        };

        if ndirty == 0 || ndead == 0 {
            // SAFETY: writes empty time interval and sets `SIFT_PART_DESC_DV_META`.
            unsafe {
                let base = d.cast::<u8>();
                *base.add(240).cast::<i64>() = i64::MAX;
                *base.add(248).cast::<i64>() = i64::MIN;
                *base.add(228).cast::<u16>() |= SIFT_PART_DESC_DV_META;
            }
            return Ok(());
        }
        if (flags & (SIFT_PART_FLAG_HAS_TIME0 as u16)) != 0 && tmin0 <= tmax0 {
            // SAFETY: initializes DV time bounds from part time bounds.
            unsafe {
                let base = d.cast::<u8>();
                *base.add(240).cast::<i64>() = tmin0;
                *base.add(248).cast::<i64>() = tmax0;
                *base.add(228).cast::<u16>() |= SIFT_PART_DESC_DV_META;
            }
            if hdr_blk != INVALID_BLOCK_NUMBER
                && (ext_flags & SIFT_PART_EXT_REMOTE) == 0
                && ngranules != 0
                && tcol >= 0
            {
                // SAFETY: creates small scratch context to read `SEC_ZONES`.
                let old = unsafe { sift_r3_mcxt_current() };
                // SAFETY: allocates scratch context.
                let cx =
                    unsafe { sift_r3_dv_alloc_scratch_cx(old, c"sift dv meta".as_ptr(), &mut eb) };
                if cx.is_null() {
                    return Err(err_from_buf(SiftStatus::ErrOom, &eb));
                }
                let _guard = ScratchCxGuard { old, scx: cx };
                // SAFETY: switches into `cx`, opens part, and reads `SEC_ZONES`.
                unsafe {
                    let _ = sift_r3_mcxt_switch(cx);
                }
                let mut part: *mut c_void = ptr::null_mut();
                // SAFETY: opens part descriptor via Rust `sift_r3_part_open_desc`.
                let st1 =
                    unsafe { sift_r3_part_open_desc(rel, d.cast(), part_id, &mut part, &mut eb) };
                if st1 != SiftStatus::Ok {
                    return Err(err_from_buf(st1, &eb));
                }
                let mut zlen = 0u64;
                let mut zones_ptr: *mut c_void = ptr::null_mut();
                // SAFETY: reads `SEC_ZONES` via Rust `sift_r3_part_read_section`.
                let st2 = unsafe {
                    sift_r3_part_read_section(
                        rel,
                        part,
                        SEC_ZONES,
                        &mut zlen,
                        &mut zones_ptr,
                        &mut eb,
                    )
                };
                if st2 != SiftStatus::Ok {
                    return Err(err_from_buf(st2, &eb));
                }
                let (p_ng, p_nc) = (part_ngranules(part), u32::from(part_ncols(part)));
                let need_zlen =
                    u64::from(p_nc) * u64::from(p_ng) * (core::mem::size_of::<CZone>() as u64);
                if !zones_ptr.is_null() && (tcol as u32) < p_nc && zlen >= need_zlen {
                    // SAFETY: `h_ptr` is followed by `CDvGranuleEntry[ndirty]` at `dv_entries_off`.
                    let ents = unsafe {
                        let eoff = dv_entries_off(h_ptr.cast::<u8>()) as usize;
                        opt_slice(
                            h_ptr.cast::<u8>().add(eoff).cast::<CDvGranuleEntry>(),
                            ndirty as usize,
                        )
                    };
                    let dirty_gids: Vec<u32> = ents.iter().map(|e| e.granule_id).collect();
                    // SAFETY: `zones_ptr` holds `p_nc * p_ng` `CZone` items.
                    let tz = unsafe {
                        let base_z = zones_ptr
                            .cast::<CZone>()
                            .add((tcol as usize) * (p_ng as usize));
                        opt_slice(base_z, p_ng as usize)
                    };
                    let (lo, hi) = dv_dirty_zone_bounds(
                        &dirty_gids,
                        p_ng,
                        |g| {
                            let z = &tz[g as usize];
                            (z.lo as i64, z.hi as i64, z.flags)
                        },
                        SIFT_ZONE_NONE,
                    );
                    // SAFETY: writes tightened DV time bounds onto `d`.
                    unsafe {
                        let base = d.cast::<u8>();
                        *base.add(240).cast::<i64>() = lo;
                        *base.add(248).cast::<i64>() = hi;
                    }
                }
            }
        }
        Ok(())
    })
}
