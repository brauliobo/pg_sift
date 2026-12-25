//! Direct Rust implementation of Format 1 unit pre-aggregate/histogram/rollup/presence/HLL/exception
//! readers (replacing `src/col/f1/pagg.c`).

use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::col::SIFT_COLS_STR;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::{SiftColDictC, sift_cdict_view};
use crate::ffi_guard;
use crate::flip2_f1::SIFT_COLZ_OVERFLOW;
use crate::flip2_f1::pagg_read::{sift_cpagg_decode_dim, sift_cpagg_elem_cube};
use crate::flip2_f1::pagg_rollup_read::{
    sift_cpagg_rollup_decode, sift_cpagg_rollup_decode_need, sift_cpagg_rollup_dim,
};
use crate::flip2_f1::pagg_types::{SiftCAggC, SiftCHistDimC, SiftCRollupC, SiftCRollupNeedC};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{sift_cpg_mcxt_switch, sift_cpg_rel_name};
use crate::r3_f1_bm_ffi::root::c_logic_ffi::{
    sift_rs_col_hist_subtract, sift_rs_col_rollup_subtract,
};
use crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict;
use crate::r3_f1_bm_ffi::seg::hooks::seg_direct_status;
use crate::r3_f1_bm_ffi::seg::net_ffi::{
    sift_rs_cseg_net_agg, sift_rs_cseg_net_blob, sift_rs_cseg_net_rollup,
};
use crate::r3_f1_bm_ffi::seg::pagg::{
    sift_rs_cseg_agg, sift_rs_cseg_cube, sift_rs_cseg_dim_cube, sift_rs_cseg_rollup,
    sift_rs_cseg_xcube, sift_rs_cseg_xecube,
};
use crate::r3_f1_bm_ffi::seg::pagg_super_ffi::{
    sift_rs_cseg_super_agg, sift_rs_cseg_super_cube, sift_rs_cseg_super_extra,
};
use crate::r3_f1_bm_ffi::seg::sets_ffi::{sift_rs_cseg_hll, sift_rs_cseg_presence};
use crate::r3_f1_bm_ffi::seg::{SiftCPresenceC, SiftColSegmentC};
use crate::r3_f1_ws_ffi::abi::{SIFT_PAGG_CAL, SiftColUnitC, SiftSrcPresenceC};
use crate::r3_f1_ws_ffi::scan::unit::seg::{
    sift_col_unit_stored, sift_col_unit_super, sift_rs_col_unit_allvisible,
};

const SIFT_COL_FORMAT_EXCEPT: u16 = 19;

unsafe extern "C" {
    fn sift_col_unit_net_dead(unit: *const SiftColUnitC) -> u32;
}

fn seg_try(
    seg: *mut SiftColSegmentC,
    f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    host_try(|eb| {
        let st = f(eb);
        // SAFETY: `seg` is a live `SiftColSegmentC`.
        unsafe { seg_direct_status(seg.cast(), st) }
    })
}

fn corrupt_cube(seg: *mut SiftColSegmentC, u: u32) -> SiftError {
    // SAFETY: `seg` is a live segment with valid `index` and `entry.gen`.
    let (name, seg_gen) = unsafe {
        let nm = sift_cpg_rel_name((*seg).index);
        let s = if nm.is_null() {
            "?"
        } else {
            core::ffi::CStr::from_ptr(nm).to_str().unwrap_or("?")
        };
        let _ = seg_direct_status(seg.cast(), SiftStatus::ErrCorruptIndex);
        (s, (*seg).entry.seg_gen)
    };
    SiftError::CorruptIndex {
        msg: format!(
            "sift index \"{name}\" segment {seg_gen}: the cube of unit {u} does not decode"
        ),
        detail: String::new(),
    }
}

fn decode_varint_upto(buf: &[u8], max_bits: u32) -> Option<(u64, usize)> {
    let mut v = 0u64;
    let mut sh = 0u32;
    for (i, &b) in buf.iter().enumerate() {
        if sh >= max_bits {
            return None;
        }
        v |= u64::from(b & 0x7f) << sh;
        if (b & 0x80) == 0 {
            return Some((v, i + 1));
        }
        sh += 7;
    }
    None
}

unsafe fn unit_preagg_ok(unit: *const SiftColUnitC) -> Result<bool, SiftError> {
    let mut seg = ptr::null_mut();
    let mut u = 0u32;
    // SAFETY: checks whether unit is stored.
    if !unsafe { sift_col_unit_stored(unit.cast(), &mut seg, &mut u) } {
        return Ok(false);
    }
    let mut exact = false;
    // SAFETY: checks whether unit pages are all-visible.
    host_try(|eb| unsafe { sift_rs_col_unit_allvisible(unit.cast(), &mut exact, eb) })?;
    // SAFETY: checks net-dead count on unit.
    Ok(exact || unsafe { sift_col_unit_net_dead(unit) } != 0)
}

unsafe fn x_cube(
    seg: *mut SiftColSegmentC,
    u: u32,
) -> Result<Option<(c_int, *const u8, u32)>, SiftError> {
    // SAFETY: reads segment format minor.
    if u16::from(unsafe { (*seg).entry.format }) < SIFT_COL_FORMAT_EXCEPT {
        return Ok(None);
    }
    let mut n = 0u32;
    let mut b = ptr::null();
    // SAFETY: reads exception cube blob.
    seg_try(seg, |eb| unsafe {
        sift_rs_cseg_xcube(seg, u, &mut n, &mut b, eb)
    })?;
    if b.is_null() {
        return Ok(None);
    }
    // SAFETY: `b[..n]` is valid slice returned by `sift_rs_cseg_xcube`.
    let slice = unsafe { core::slice::from_raw_parts(b, n as usize) };
    let Some((v, used)) = decode_varint_upto(slice, 35) else {
        return Err(corrupt_cube(seg, u));
    };
    // SAFETY: checks leaf index bounds against `seg->schema->ncols`.
    if v >= unsafe { (*(*seg).schema).ncols as u64 } {
        return Err(corrupt_cube(seg, u));
    }
    // SAFETY: `used <= n`.
    Ok(Some((v as c_int, unsafe { b.add(used) }, n - used as u32)))
}

unsafe fn x_rollup(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    mcxt: *mut HostMemCtx,
    x: *mut SiftCRollupC,
) -> Result<bool, SiftError> {
    let mut elen = 0u32;
    let mut e = ptr::null();
    // SAFETY: reads exception element cube blob.
    seg_try(seg, |eb| unsafe {
        sift_rs_cseg_xecube(seg, u, &mut elen, &mut e, eb)
    })?;
    if e.is_null() {
        return Ok(false);
    }
    let mut len = 0u32;
    // SAFETY: extracts list rollup slice from exception element cube.
    let blob = unsafe { sift_cpagg_elem_cube((*seg).schema.cast(), e, elen, list, &mut len) };
    if len == u32::MAX {
        return Err(corrupt_cube(seg, u));
    }
    if blob.is_null() {
        return Ok(false);
    }
    // SAFETY: decodes exception rollup into `x`.
    if !unsafe { sift_cpagg_rollup_decode((*seg).schema.cast(), blob, len, mcxt, x) } {
        return Err(corrupt_cube(seg, u));
    }
    Ok(true)
}

unsafe fn hist_except(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    h: *mut SiftCHistDimC,
) -> Result<bool, SiftError> {
    let mut x = MaybeUninit::<SiftCHistDimC>::zeroed();
    // SAFETY: inspects schema column parent for `dim`.
    let is_root =
        dim >= SIFT_PAGG_CAL || unsafe { (*(*(*seg).schema).cols.add(dim as usize)).parent } < 0;
    if is_root {
        // SAFETY: reads exception cube for root/calendar dim.
        let Some((_xl, blob, len)) = (unsafe { x_cube(seg, u)? }) else {
            return Ok(false);
        };
        if len == 0 {
            return Ok(false);
        }
        // SAFETY: decodes exception dim histogram.
        let found =
            unsafe { decode_dim_or_corrupt(seg, u, blob, len, mcxt, dim, need, x.as_mut_ptr())? };
        // SAFETY: subtracts exception histogram from `h`.
        return Ok(found > 0 && unsafe { sift_rs_col_hist_subtract(h, x.as_ptr()) });
    }
    let mut r = MaybeUninit::<SiftCRollupC>::zeroed();
    // SAFETY: reads parent list id for child leaf `dim`.
    let parent = unsafe { c_int::from((*(*(*seg).schema).cols.add(dim as usize)).parent) };
    // SAFETY: decodes exception rollup and subtracts dim histogram.
    if !unsafe { x_rollup(seg, u, parent, mcxt, r.as_mut_ptr())? } {
        return Ok(false);
    }
    // SAFETY: projects exception rollup onto `dim` and subtracts from `h`.
    Ok(unsafe {
        sift_cpagg_rollup_dim((*seg).schema.cast(), r.as_ptr(), dim, mcxt, x.as_mut_ptr())
            && sift_rs_col_hist_subtract(h, x.as_ptr())
    })
}

unsafe fn seg_hist(
    seg: *mut SiftColSegmentC,
    u: u32,
    net: bool,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    out: *mut SiftCHistDimC,
) -> Result<bool, SiftError> {
    // SAFETY: checks whether `dim` belongs to a nested list.
    let list = if dim >= SIFT_PAGG_CAL {
        -1
    } else {
        unsafe { c_int::from((*(*(*seg).schema).cols.add(dim as usize)).parent) }
    };
    let mut len = 0u32;
    let mut blob = ptr::null();
    if !net {
        if dim >= SIFT_PAGG_CAL {
            // SAFETY: reads unit cube blob.
            seg_try(seg, |eb| unsafe {
                sift_rs_cseg_cube(seg, u, &mut len, &mut blob, eb)
            })?;
        } else {
            // SAFETY: reads unit dim cube blob.
            seg_try(seg, |eb| unsafe {
                sift_rs_cseg_dim_cube(seg, u, dim, &mut len, &mut blob, eb)
            })?;
        }
    } else if list < 0 {
        // SAFETY: reads net cube blob.
        seg_try(seg, |eb| unsafe {
            sift_rs_cseg_net_blob(seg, u, 0, &mut len, &mut blob, eb)
        })?;
    } else {
        // SAFETY: reads net list rollup blob.
        seg_try(seg, |eb| unsafe {
            sift_rs_cseg_net_rollup(seg, u, list, &mut len, &mut blob, eb)
        })?;
    }
    if blob.is_null() {
        return Ok(false);
    }
    if list < 0 {
        // SAFETY: decodes dim histogram from cube blob.
        return Ok(unsafe { decode_dim_or_corrupt(seg, u, blob, len, mcxt, dim, need, out)? } > 0);
    }
    let mut r = MaybeUninit::<SiftCRollupC>::zeroed();
    // SAFETY: decodes list rollup and sums by `dim`.
    if !unsafe { sift_cpagg_rollup_decode((*seg).schema.cast(), blob, len, mcxt, r.as_mut_ptr()) } {
        return Err(corrupt_cube(seg, u));
    }
    // SAFETY: projects rollup onto `dim`.
    Ok(unsafe { sift_cpagg_rollup_dim((*seg).schema.cast(), r.as_ptr(), dim, mcxt, out) })
}

/// Decodes a histogram dimension from `blob`, treating a negative result as corruption.
unsafe fn decode_dim_or_corrupt(
    seg: *mut SiftColSegmentC,
    u: u32,
    blob: *const u8,
    len: u32,
    mcxt: *mut HostMemCtx,
    dim: c_int,
    need: *const SiftCRollupNeedC,
    out: *mut SiftCHistDimC,
) -> Result<c_int, SiftError> {
    // SAFETY: decodes dim histogram from cube blob.
    let found =
        unsafe { sift_cpagg_decode_dim((*seg).schema.cast(), blob, len, mcxt, dim, need, out) };
    if found < 0 {
        return Err(corrupt_cube(seg, u));
    }
    Ok(found)
}

unsafe fn super_hist(
    seg: *mut SiftColSegmentC,
    k: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    out: *mut SiftCHistDimC,
) -> Result<bool, SiftError> {
    if dim >= SIFT_PAGG_CAL || unsafe { (*(*(*seg).schema).cols.add(dim as usize)).parent } >= 0 {
        return Ok(false);
    }
    for extra in [false, true] {
        let mut len = 0u32;
        let mut blob = ptr::null();
        // SAFETY: reads primary or extra super-unit merged cube.
        seg_try(seg, |eb| unsafe {
            if extra {
                sift_rs_cseg_super_extra(seg, k, &mut len, &mut blob, eb)
            } else {
                sift_rs_cseg_super_cube(seg, k, &mut len, &mut blob, eb)
            }
        })?;
        if blob.is_null() {
            return Ok(false);
        }
        if unsafe { decode_dim_or_corrupt(seg, k, blob, len, mcxt, dim, need, out)? } > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `SiftCAggC` pointer contracts.
pub unsafe extern "C" fn sift_rs_col_unit_agg(
    unit: *const SiftColUnitC,
    col: c_int,
    a: *mut SiftCAggC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        // SAFETY: checks super-unit case first.
        if unsafe { sift_col_unit_super(unit.cast(), &mut seg_raw, &mut u) } {
            let seg = seg_raw.cast::<SiftColSegmentC>();
            // SAFETY: reads super-unit agg.
            seg_try(seg, |eb| unsafe {
                sift_rs_cseg_super_agg(seg, col, u, a, out, eb)
            })?;
            return Ok(());
        }
        // SAFETY: checks exception flag and preagg eligibility.
        if unsafe { (*unit).except >= 0 || !unit_preagg_ok(unit)? } {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: retrieves stored segment and unit ordinal.
        let _ = unsafe { sift_col_unit_stored(unit.cast(), &mut seg_raw, &mut u) };
        let seg = seg_raw.cast::<SiftColSegmentC>();
        // SAFETY: checks net-dead path.
        if unsafe { sift_col_unit_net_dead(unit) } != 0 {
            seg_try(seg, |eb| unsafe {
                sift_rs_cseg_net_agg(seg, col, u, a, out, eb)
            })?;
            return Ok(());
        }
        // SAFETY: reads unit agg and checks overflow flag.
        seg_try(seg, |eb| unsafe { sift_rs_cseg_agg(seg, col, u, a, eb) })?;
        // SAFETY: `a` and `out` are valid pointers.
        unsafe { *out = ((*a).zflags & SIFT_COLZ_OVERFLOW) == 0 };
        Ok(())
    })
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `SiftSrcPresenceC` pointer contracts.
pub unsafe fn col_unit_src_presence(
    unit: *const SiftColUnitC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    p: *mut SiftSrcPresenceC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        // SAFETY: validates eligibility for presence read.
        if unsafe {
            sift_col_unit_super(unit.cast(), &mut seg_raw, &mut u)
                || (*unit).except >= 0
                || sift_col_unit_net_dead(unit) != 0
        } {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        let mut a = MaybeUninit::<SiftCAggC>::zeroed();
        let mut agg_ok = false;
        // SAFETY: verifies unit agg is usable.
        host_try(|eb| unsafe { sift_rs_col_unit_agg(unit, col, a.as_mut_ptr(), &mut agg_ok, eb) })?;
        // SAFETY: checks stored segment.
        if !agg_ok || !unsafe { sift_col_unit_stored(unit.cast(), &mut seg_raw, &mut u) } {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        let seg = seg_raw.cast::<SiftColSegmentC>();
        let mut cp = MaybeUninit::<SiftCPresenceC>::zeroed();
        let mut has = false;
        // SAFETY: switches into `mcxt` while reading presence arrays, then restores context.
        let old = unsafe { sift_cpg_mcxt_switch(mcxt) };
        let res = seg_try(seg, |eb| unsafe {
            sift_rs_cseg_presence(seg, col, u, cp.as_mut_ptr(), &mut has, eb)
        });
        // SAFETY: restores previous memory context.
        let _ = unsafe { sift_cpg_mcxt_switch(old) };
        res?;
        // SAFETY: writes `SiftSrcPresenceC` and `out`.
        unsafe {
            if has {
                let c = cp.assume_init();
                *p = SiftSrcPresenceC {
                    wbase: c.wbase,
                    nwords: c.nwords,
                    words: c.words,
                    nkeys: c.nkeys,
                    keys: c.keys,
                };
            }
            *out = has;
        }
        Ok(())
    })
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `blob`/`out` pointer contracts.
pub unsafe extern "C" fn sift_rs_col_unit_hll(
    unit: *const SiftColUnitC,
    col: c_int,
    blob: *mut *const u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        // SAFETY: checks net-dead, super-unit, and preagg eligibility.
        if unsafe {
            sift_col_unit_net_dead(unit) != 0
                || sift_col_unit_super(unit.cast(), &mut seg_raw, &mut u)
                || !unit_preagg_ok(unit)?
        } {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: retrieves stored segment and unit ordinal.
        let _ = unsafe { sift_col_unit_stored(unit.cast(), &mut seg_raw, &mut u) };
        let seg = seg_raw.cast::<SiftColSegmentC>();
        let mut len = 0u32;
        let mut b = ptr::null();
        // SAFETY: reads unit HLL blob.
        seg_try(seg, |eb| unsafe {
            sift_rs_cseg_hll(seg, col, u, &mut len, &mut b, eb)
        })?;
        // SAFETY: `blob` and `out` are writable.
        unsafe {
            *blob = b;
            *out = !b.is_null();
        }
        Ok(())
    })
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `out` pointer contracts.
pub unsafe extern "C" fn sift_rs_col_unit_keeps_except(
    unit: *const SiftColUnitC,
    leaf: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        // SAFETY: checks stored segment and exception cube leaf.
        let ok = if unsafe { sift_col_unit_stored(unit.cast(), &mut seg_raw, &mut u) } {
            let seg = seg_raw.cast::<SiftColSegmentC>();
            unsafe { x_cube(seg, u)? }.is_some_and(|(xl, _, _)| xl == leaf)
        } else {
            false
        };
        // SAFETY: `out` is writable.
        unsafe { *out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `out` pointer contracts.
pub unsafe extern "C" fn sift_rs_col_unit_except(
    unit: *mut SiftColUnitC,
    leaf: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: resets exception leaf on unit.
        unsafe { (*unit).except = -1 };
        if leaf < 0 {
            // SAFETY: `out` is writable.
            unsafe { *out = true };
            return Ok(());
        }
        // SAFETY: checks preagg eligibility and exception leaf match.
        let mut keeps = false;
        if unsafe { !unit_preagg_ok(unit)? } {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: checks whether unit keeps exception cube for `leaf`.
        host_try(|eb| unsafe { sift_rs_col_unit_keeps_except(unit, leaf, &mut keeps, eb) })?;
        // SAFETY: updates unit exception leaf and output flag.
        unsafe {
            if keeps {
                (*unit).except = leaf;
            }
            *out = keeps;
        }
        Ok(())
    })
}

/// # Safety
/// Caller upholds `SiftColUnitC`, `SiftCHistDimC`, and `SiftColDictC` pointer contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_hist(
    unit: *const SiftColUnitC,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    d: *mut SiftCHistDimC,
    dict: *mut SiftColDictC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        let (ok, seg) = if unsafe { sift_col_unit_super(unit.cast(), &mut seg_raw, &mut u) } {
            let seg = seg_raw.cast::<SiftColSegmentC>();
            // SAFETY: reads super-unit histogram.
            (unsafe { super_hist(seg, u, dim, mcxt, need, d)? }, seg)
        } else if unsafe { !unit_preagg_ok(unit)? } {
            (false, ptr::null_mut())
        } else {
            // SAFETY: retrieves stored segment and unit ordinal.
            let _ = unsafe { sift_col_unit_stored(unit.cast(), &mut seg_raw, &mut u) };
            let seg = seg_raw.cast::<SiftColSegmentC>();
            // SAFETY: reads unit histogram and applies exception subtraction if active.
            let net = unsafe { sift_col_unit_net_dead(unit) } != 0;
            let got = unsafe { seg_hist(seg, u, net, dim, mcxt, need, d)? }
                && (unsafe { (*unit).except } < 0
                    || unsafe { hist_except(seg, u, dim, mcxt, need, d)? });
            (got, seg)
        };
        if ok && !dict.is_null() && dim < SIFT_PAGG_CAL {
            // SAFETY: attaches string dictionary view when `dim` is string-stored.
            unsafe { attach_seg_dict_view(seg, dim, dict, false)? };
        }
        // SAFETY: `out` is writable.
        unsafe { *out = ok };
        Ok(())
    })
}

/// Attaches a segment dictionary view for `dim` when it is a string column.
unsafe fn attach_seg_dict_view(
    seg: *mut SiftColSegmentC,
    dim: c_int,
    dict: *mut SiftColDictC,
    zero_if_non_str: bool,
) -> Result<(), SiftError> {
    // SAFETY: checks whether `dim` is a string column and attaches dictionary view.
    let is_str = unsafe { (*(*(*seg).schema).cols.add(dim as usize)).store } == SIFT_COLS_STR;
    if is_str {
        let mut cdict = ptr::null_mut();
        // SAFETY: opens segment dictionary for `dim`.
        seg_try(seg, |eb| unsafe {
            sift_rs_cseg_dict(seg, dim, &mut cdict, eb)
        })?;
        // SAFETY: populates `dict` view.
        unsafe {
            let id = ((*seg).entry.seg_gen << 8) | (dim as u64);
            sift_cdict_view(cdict, id, dict);
        }
    } else if zero_if_non_str {
        // SAFETY: zeroes non-string `dict`.
        unsafe { ptr::write_bytes(dict, 0, 1) };
    }
    Ok(())
}

/// # Safety
/// Caller upholds `SiftColUnitC`, `SiftCRollupC`, and `SiftColDictC` pointer contracts.
pub unsafe extern "C" fn sift_rs_col_unit_rollup(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    r: *mut SiftCRollupC,
    dict: *mut SiftColDictC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        // SAFETY: checks super-unit and preagg eligibility.
        if unsafe {
            sift_col_unit_super(unit.cast(), &mut seg_raw, &mut u) || !unit_preagg_ok(unit)?
        } {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: retrieves stored segment and unit ordinal.
        let _ = unsafe { sift_col_unit_stored(unit.cast(), &mut seg_raw, &mut u) };
        let seg = seg_raw.cast::<SiftColSegmentC>();
        // SAFETY: checks net-dead count.
        let net_dead = unsafe { sift_col_unit_net_dead(unit) };
        let mut len = 0u32;
        let mut blob = ptr::null();
        if net_dead != 0 {
            // SAFETY: reads net rollup blob.
            seg_try(seg, |eb| unsafe {
                sift_rs_cseg_net_rollup(seg, u, list, &mut len, &mut blob, eb)
            })?;
        } else {
            // SAFETY: reads unit rollup blob.
            seg_try(seg, |eb| unsafe {
                sift_rs_cseg_rollup(seg, u, list, &mut len, &mut blob, eb)
            })?;
        }
        if blob.is_null() {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: decodes rollup with optional need filter.
        let eff_need = if unsafe { (*unit).except } >= 0 {
            ptr::null()
        } else {
            need
        };
        if !unsafe {
            sift_cpagg_rollup_decode_need((*seg).schema.cast(), blob, len, mcxt, eff_need, r)
        } || unsafe { (*r).list } != list
        {
            return Err(corrupt_cube(seg, u));
        }
        // SAFETY: validates row count sum on root rollups.
        let ntuples = unsafe { (*r).ntuples as usize };
        let mut rows = 0u64;
        for t in 0..ntuples {
            // SAFETY: `t < ntuples`.
            rows += u64::from(unsafe { *(*r).count.add(t) });
        }
        if list < 0 && rows != u64::from(unsafe { (*unit).nrows } - net_dead) {
            return Err(corrupt_cube(seg, u));
        }
        if unsafe { (*unit).except } >= 0 {
            let mut x = MaybeUninit::<SiftCRollupC>::zeroed();
            // SAFETY: reads and subtracts exception rollup.
            if !unsafe {
                x_rollup(seg, u, list, mcxt, x.as_mut_ptr())?
                    && sift_rs_col_rollup_subtract(r, x.as_ptr())
            } {
                // SAFETY: `out` is writable.
                unsafe { *out = false };
                return Ok(());
            }
        }
        // SAFETY: attaches dictionary views for string dimensions.
        let ndims = unsafe { (*r).ndims as usize };
        for j in 0..ndims {
            // SAFETY: reads dim leaf id and attaches dictionary view.
            let dleaf = unsafe { c_int::from((*r).dim[j]) };
            unsafe { attach_seg_dict_view(seg, dleaf, dict.add(j), true)? };
        }
        // SAFETY: `out` is writable.
        unsafe { *out = true };
        Ok(())
    })
}

/// # Safety
/// Caller upholds `SiftColSegmentC`, `SiftCHistDimC`, and `out` pointer contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pagg_seg_hist(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    out_hd: *mut SiftCHistDimC,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads stored unit histogram directly for SQL inspection.
        let ok = unsafe { seg_hist(seg, u, false, dim, mcxt, ptr::null(), out_hd)? };
        // SAFETY: `out_ok` is writable.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// # Safety
/// Caller upholds `SiftColUnitC` pointer contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pagg_unit_preagg_ok(
    unit: *const SiftColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: checks preagg eligibility.
        let ok = unsafe { unit_preagg_ok(unit)? };
        // SAFETY: `out` is writable.
        unsafe { *out = ok };
        Ok(())
    })
}
