//! Direct Rust implementation of Format 1 unit pre-aggregate/histogram/rollup/presence/HLL/exception
//! readers (replacing `src/col/f1/pagg.c`).

use crate::common::host_out;
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::col::SIFT_COLS_STR;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::ws::{SIFT_PAGG_CAL, SiftColUnitC, SiftSrcPresenceC};
use crate::col::pg_prim::{sift_cpg_mcxt_switch, sift_cpg_rel_name};
use crate::core::SIFT_COLZ_OVERFLOW;
use crate::guard::call_host;
use crate::pagg::read::{sift_cpagg_decode_dim, sift_cpagg_elem_cube};
use crate::pagg::rollup_read::{
    sift_cpagg_rollup_decode, sift_cpagg_rollup_decode_need, sift_cpagg_rollup_dim,
};
use crate::pagg::types::{SiftCAggC, SiftCHistDimC, SiftCRollupC, SiftCRollupNeedC};
use crate::root::c_logic_exports::{sift_rs_col_hist_subtract, sift_rs_col_rollup_subtract};
use crate::scan::unit::seg::{
    sift_col_unit_stored, sift_col_unit_super, sift_rs_col_unit_allvisible,
};
use crate::seg::dict_exports::sift_rs_cseg_dict;
use crate::seg::hooks::seg_direct_status;
use crate::seg::net_exports::{
    sift_rs_cseg_net_agg, sift_rs_cseg_net_blob, sift_rs_cseg_net_rollup,
};
use crate::seg::pagg::{
    sift_rs_cseg_agg, sift_rs_cseg_cube, sift_rs_cseg_dim_cube, sift_rs_cseg_rollup,
    sift_rs_cseg_xcube, sift_rs_cseg_xecube,
};
use crate::seg::pagg_super_exports::{
    sift_rs_cseg_super_agg, sift_rs_cseg_super_cube, sift_rs_cseg_super_extra,
};
use crate::seg::sets_exports::{sift_rs_cseg_hll, sift_rs_cseg_presence};
use crate::seg::{SiftCPresenceC, SiftColSegmentC};
use crate::table::col::dict::{SiftColDictC, sift_cdict_view};

use crate::abi::bm::SIFT_COL_FORMAT_EXCEPT;

#[inline]
unsafe fn sift_col_unit_net_dead(unit: *const SiftColUnitC) -> u32 {
    // SAFETY: forwarded to `f1::store::eng::sift_col_unit_net_dead`.
    unsafe { crate::store::eng::sift_col_unit_net_dead(unit) }
}

fn seg_try(
    seg: *mut SiftColSegmentC,
    f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    call_host(|eb| {
        let st = f(eb);
        // SAFETY: `seg` is a live `SiftColSegmentC`.
        unsafe { seg_direct_status(seg, st) }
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
        let _ = seg_direct_status(seg, SiftStatus::ErrCorruptIndex);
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut seg = ptr::null_mut();
        let mut u = 0u32;
        if !sift_col_unit_stored(unit, &mut seg, &mut u) {
            return Ok(false);
        }
        let exact = host_out(false, |output, err| {
            sift_rs_col_unit_allvisible(unit, output, err)
        })?;
        Ok(exact || sift_col_unit_net_dead(unit) != 0)
    }
}

unsafe fn x_cube(
    seg: *mut SiftColSegmentC,
    u: u32,
) -> Result<Option<(c_int, *const u8, u32)>, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if u16::from((*seg).entry.format) < SIFT_COL_FORMAT_EXCEPT as u16 {
            return Ok(None);
        }
        let mut n = 0u32;
        let mut b = ptr::null();
        seg_try(seg, |eb| {
            crate::guard::run_ffi(eb, || sift_rs_cseg_xcube(seg, u, &mut n, &mut b))
        })?;
        if b.is_null() {
            return Ok(None);
        }
        let slice = core::slice::from_raw_parts(b, n as usize);
        let Some((v, used)) = decode_varint_upto(slice, 35) else {
            return Err(corrupt_cube(seg, u));
        };
        if v >= (*(*seg).schema).ncols as u64 {
            return Err(corrupt_cube(seg, u));
        }
        Ok(Some((v as c_int, b.add(used), n - used as u32)))
    }
}

unsafe fn x_rollup(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    mcxt: *mut HostMemCtx,
    x: *mut SiftCRollupC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut elen = 0u32;
        let mut e = ptr::null();
        seg_try(seg, |eb| {
            crate::guard::run_ffi(eb, || sift_rs_cseg_xecube(seg, u, &mut elen, &mut e))
        })?;
        if e.is_null() {
            return Ok(false);
        }
        let mut len = 0u32;
        let blob = sift_cpagg_elem_cube((*seg).schema, e, elen, list, &mut len);
        if len == u32::MAX {
            return Err(corrupt_cube(seg, u));
        }
        if blob.is_null() {
            return Ok(false);
        }
        if !sift_cpagg_rollup_decode((*seg).schema, blob, len, mcxt, x) {
            return Err(corrupt_cube(seg, u));
        }
        Ok(true)
    }
}

unsafe fn hist_except(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    h: *mut SiftCHistDimC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut x = MaybeUninit::<SiftCHistDimC>::zeroed();
        let is_root = dim >= SIFT_PAGG_CAL || (*(*(*seg).schema).cols.add(dim as usize)).parent < 0;
        if is_root {
            let Some((_xl, blob, len)) = x_cube(seg, u)? else {
                return Ok(false);
            };
            if len == 0 {
                return Ok(false);
            }
            let found = decode_dim_or_corrupt(seg, u, blob, len, mcxt, dim, need, x.as_mut_ptr())?;
            return Ok(found > 0 && sift_rs_col_hist_subtract(h, x.as_ptr()));
        }
        let mut r = MaybeUninit::<SiftCRollupC>::zeroed();
        let parent = c_int::from((*(*(*seg).schema).cols.add(dim as usize)).parent);
        if !x_rollup(seg, u, parent, mcxt, r.as_mut_ptr())? {
            return Ok(false);
        }
        Ok(
            sift_cpagg_rollup_dim((*seg).schema, r.as_ptr(), dim, mcxt, x.as_mut_ptr())
                && sift_rs_col_hist_subtract(h, x.as_ptr()),
        )
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let list = if dim >= SIFT_PAGG_CAL {
            -1
        } else {
            c_int::from((*(*(*seg).schema).cols.add(dim as usize)).parent)
        };
        let mut len = 0u32;
        let mut blob = ptr::null();
        if !net {
            if dim >= SIFT_PAGG_CAL {
                seg_try(seg, |eb| sift_rs_cseg_cube(seg, u, &mut len, &mut blob, eb))?;
            } else {
                seg_try(seg, |eb| {
                    crate::guard::run_ffi(eb, || {
                        sift_rs_cseg_dim_cube(seg, u, dim, &mut len, &mut blob)
                    })
                })?;
            }
        } else if list < 0 {
            seg_try(seg, |eb| {
                crate::guard::run_ffi(eb, || sift_rs_cseg_net_blob(seg, u, 0, &mut len, &mut blob))
            })?;
        } else {
            seg_try(seg, |eb| {
                sift_rs_cseg_net_rollup(seg, u, list, &mut len, &mut blob, eb)
            })?;
        }
        if blob.is_null() {
            return Ok(false);
        }
        if list < 0 {
            return Ok(decode_dim_or_corrupt(seg, u, blob, len, mcxt, dim, need, out)? > 0);
        }
        let mut r = MaybeUninit::<SiftCRollupC>::zeroed();
        if !sift_cpagg_rollup_decode((*seg).schema, blob, len, mcxt, r.as_mut_ptr()) {
            return Err(corrupt_cube(seg, u));
        }
        Ok(sift_cpagg_rollup_dim(
            (*seg).schema,
            r.as_ptr(),
            dim,
            mcxt,
            out,
        ))
    }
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
    let found = unsafe { sift_cpagg_decode_dim((*seg).schema, blob, len, mcxt, dim, need, out) };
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
pub unsafe fn sift_rs_col_unit_agg(
    unit: *const SiftColUnitC,
    col: c_int,
    a: *mut SiftCAggC,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        if sift_col_unit_super(unit, &mut seg_raw, &mut u) {
            let seg = seg_raw;
            seg_try(seg, |eb| {
                crate::guard::run_ffi(eb, || sift_rs_cseg_super_agg(seg, col, u, a, out))
            })?;
            return Ok(());
        }
        if (*unit).except >= 0 || !unit_preagg_ok(unit)? {
            *out = false;
            return Ok(());
        }
        let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
        let seg = seg_raw;
        if sift_col_unit_net_dead(unit) != 0 {
            seg_try(seg, |eb| {
                crate::guard::run_ffi(eb, || sift_rs_cseg_net_agg(seg, col, u, a, out))
            })?;
            return Ok(());
        }
        seg_try(seg, |eb| {
            crate::guard::run_ffi(eb, || sift_rs_cseg_agg(seg, col, u, a))
        })?;
        *out = ((*a).zflags & SIFT_COLZ_OVERFLOW) == 0;
        Ok(())
    }
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `SiftSrcPresenceC` pointer contracts.
pub unsafe fn col_unit_src_presence(
    unit: *const SiftColUnitC,
    col: c_int,
    mcxt: *mut HostMemCtx,
    p: *mut SiftSrcPresenceC,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        if sift_col_unit_super(unit, &mut seg_raw, &mut u)
            || (*unit).except >= 0
            || sift_col_unit_net_dead(unit) != 0
        {
            *out = false;
            return Ok(());
        }
        let mut a = MaybeUninit::<SiftCAggC>::zeroed();
        let mut agg_ok = false;
        sift_rs_col_unit_agg(unit, col, a.as_mut_ptr(), &mut agg_ok)?;
        if !agg_ok || !sift_col_unit_stored(unit, &mut seg_raw, &mut u) {
            *out = false;
            return Ok(());
        }
        let seg = seg_raw;
        let mut cp = MaybeUninit::<SiftCPresenceC>::zeroed();
        let mut has = false;
        let old = sift_cpg_mcxt_switch(mcxt);
        let res = seg_try(seg, |eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_cseg_presence(seg, col, u, cp.as_mut_ptr(), &mut has)
            })
        });
        let _ = sift_cpg_mcxt_switch(old);
        res?;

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

        Ok(())
    }
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `blob`/`out` pointer contracts.
pub unsafe fn sift_rs_col_unit_hll(
    unit: *const SiftColUnitC,
    col: c_int,
    blob: *mut *const u8,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        if sift_col_unit_net_dead(unit) != 0
            || sift_col_unit_super(unit, &mut seg_raw, &mut u)
            || !unit_preagg_ok(unit)?
        {
            *out = false;
            return Ok(());
        }
        let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
        let seg = seg_raw;
        let mut len = 0u32;
        let mut b = ptr::null();
        seg_try(seg, |eb| {
            crate::guard::run_ffi(eb, || sift_rs_cseg_hll(seg, col, u, &mut len, &mut b))
        })?;

        *blob = b;
        *out = !b.is_null();

        Ok(())
    }
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `out` pointer contracts.
pub unsafe fn sift_rs_col_unit_keeps_except(
    unit: *const SiftColUnitC,
    leaf: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    let mut seg_raw = ptr::null_mut();
    let mut u = 0u32;
    // SAFETY: checks stored segment and exception cube leaf.
    let ok = if unsafe { sift_col_unit_stored(unit, &mut seg_raw, &mut u) } {
        let seg = seg_raw;
        unsafe { x_cube(seg, u)? }.is_some_and(|(xl, _, _)| xl == leaf)
    } else {
        false
    };
    // SAFETY: `out` is writable.
    unsafe { *out = ok };
    Ok(())
}

/// # Safety
/// Caller upholds `SiftColUnitC` and `out` pointer contracts.
pub unsafe fn sift_rs_col_unit_except(
    unit: *mut SiftColUnitC,
    leaf: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        (*unit).except = -1;
        if leaf < 0 {
            *out = true;
            return Ok(());
        }
        let mut keeps = false;
        if !unit_preagg_ok(unit)? {
            *out = false;
            return Ok(());
        }
        sift_rs_col_unit_keeps_except(unit, leaf, &mut keeps)?;

        if keeps {
            (*unit).except = leaf;
        }
        *out = keeps;

        Ok(())
    }
}

/// # Safety
/// Caller upholds `SiftColUnitC`, `SiftCHistDimC`, and `SiftColDictC` pointer contracts.
pub unsafe fn sift_rs_col_unit_hist(
    unit: *const SiftColUnitC,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    d: *mut SiftCHistDimC,
    dict: *mut SiftColDictC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        let (ok, seg) = if sift_col_unit_super(unit, &mut seg_raw, &mut u) {
            let seg = seg_raw;
            (super_hist(seg, u, dim, mcxt, need, d)?, seg)
        } else if !unit_preagg_ok(unit)? {
            (false, ptr::null_mut())
        } else {
            let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
            let seg = seg_raw;
            let net = sift_col_unit_net_dead(unit) != 0;
            let got = seg_hist(seg, u, net, dim, mcxt, need, d)?
                && ((*unit).except < 0 || hist_except(seg, u, dim, mcxt, need, d)?);
            (got, seg)
        };
        if ok && !dict.is_null() && dim < SIFT_PAGG_CAL {
            attach_seg_dict_view(seg, dim, dict, false)?;
        }
        *out = ok;
        Ok(())
    }
}

/// Attaches a segment dictionary view for `dim` when it is a string column.
unsafe fn attach_seg_dict_view(
    seg: *mut SiftColSegmentC,
    dim: c_int,
    dict: *mut SiftColDictC,
    zero_if_non_str: bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let is_str = (*(*(*seg).schema).cols.add(dim as usize)).store == SIFT_COLS_STR;
        if is_str {
            let mut cdict = ptr::null_mut();
            seg_try(seg, |eb| sift_rs_cseg_dict(seg, dim, &mut cdict, eb))?;

            let id = ((*seg).entry.seg_gen << 8) | (dim as u64);
            sift_cdict_view(cdict, id, dict);
        } else if zero_if_non_str {
            ptr::write_bytes(dict, 0, 1);
        }
        Ok(())
    }
}

/// # Safety
/// Caller upholds `SiftColUnitC`, `SiftCRollupC`, and `SiftColDictC` pointer contracts.
pub unsafe fn sift_rs_col_unit_rollup(
    unit: *const SiftColUnitC,
    list: c_int,
    mcxt: *mut HostMemCtx,
    need: *const SiftCRollupNeedC,
    r: &mut SiftCRollupC,
    dict: *mut SiftColDictC,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut seg_raw = ptr::null_mut();
        let mut u = 0u32;
        if sift_col_unit_super(unit, &mut seg_raw, &mut u) || !unit_preagg_ok(unit)? {
            *out = false;
            return Ok(());
        }
        let _ = sift_col_unit_stored(unit, &mut seg_raw, &mut u);
        let seg = seg_raw;
        let net_dead = sift_col_unit_net_dead(unit);
        let mut len = 0u32;
        let mut blob = ptr::null();
        if net_dead != 0 {
            seg_try(seg, |eb| {
                sift_rs_cseg_net_rollup(seg, u, list, &mut len, &mut blob, eb)
            })?;
        } else {
            seg_try(seg, |eb| {
                crate::guard::run_ffi(eb, || {
                    sift_rs_cseg_rollup(seg, u, list, &mut len, &mut blob)
                })
            })?;
        }
        if blob.is_null() {
            *out = false;
            return Ok(());
        }
        let eff_need = if (*unit).except >= 0 {
            ptr::null()
        } else {
            need
        };
        if !sift_cpagg_rollup_decode_need((*seg).schema, blob, len, mcxt, eff_need, r)
            || (*r).list != list
        {
            return Err(corrupt_cube(seg, u));
        }
        let ntuples = (*r).ntuples as usize;
        let mut rows = 0u64;
        for t in 0..ntuples {
            rows += u64::from(*(*r).count.add(t));
        }
        if list < 0 && rows != u64::from((*unit).nrows - net_dead) {
            return Err(corrupt_cube(seg, u));
        }
        if (*unit).except >= 0 {
            let mut x = MaybeUninit::<SiftCRollupC>::zeroed();
            if !(x_rollup(seg, u, list, mcxt, x.as_mut_ptr())?
                && sift_rs_col_rollup_subtract(r, x.as_ptr()))
            {
                *out = false;
                return Ok(());
            }
        }
        let ndims = (*r).ndims as usize;
        for j in 0..ndims {
            let dleaf = c_int::from((*r).dim[j]);
            attach_seg_dict_view(seg, dleaf, dict.add(j), true)?;
        }
        *out = true;
        Ok(())
    }
}

/// # Safety
/// Caller upholds `SiftColSegmentC`, `SiftCHistDimC`, and `out` pointer contracts.
pub unsafe fn sift_rs_pagg_seg_hist(
    seg: *mut SiftColSegmentC,
    u: u32,
    dim: c_int,
    mcxt: *mut HostMemCtx,
    out_hd: &mut SiftCHistDimC,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: reads stored unit histogram directly for SQL inspection.
    let ok = unsafe { seg_hist(seg, u, false, dim, mcxt, ptr::null(), out_hd)? };
    *out_ok = ok;
    Ok(())
}

/// # Safety
/// Caller upholds `SiftColUnitC` pointer contract.
pub unsafe fn sift_rs_pagg_unit_preagg_ok(
    unit: &SiftColUnitC,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: checks preagg eligibility.
    let ok = unsafe { unit_preagg_ok(unit)? };
    *out = ok;
    Ok(())
}
