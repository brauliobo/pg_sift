//! Format 1 segment maintenance operations (`src/col/f1/seg/maint.c` part 1:
//! decode_unit, stale_ovf, reap_overflow, bulkdelete, clear_rows, row_keys, find_live, clear_keys).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::c_host::sift_host_check_interrupts;
use crate::flip2_f1::batch::{sift_cbatch_reset, sift_cbatch_set_ver};
use crate::flip2_f1::batch_unit::sift_rs_cunit_decode;
use crate::flip2_f1::unit_find::sift_rs_cunit_find_addrs;
use crate::flip2_f1::unit_read::{sift_cunit_parse, sift_rs_cunit_find_hits};
use crate::flip2_f1::{SIFT_COL_UNIT_MAX_ROWS, SIFT_SB_PAGES, SiftCUnitViewC, SiftColBatchC};
use crate::r3_f1_bm_ffi::abi::{SIFT_SEG_VERS, VU_FROZEN, VU_VEC};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::seg::dict::{cseg_dict_impl, cseg_dict_release_impl};
use crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict_stream;
use crate::r3_f1_bm_ffi::seg::seg_core::{
    cseg_live_impl, cseg_unit_fill_impl, cseg_unit_impl, cseg_unit_view_impl, unit_dirty_impl,
};
use crate::r3_f1_bm_ffi::seg::vers_live::{
    sift_rs_cseg_ver_sum, sift_rs_cseg_ver_unit, vers_units_impl,
};
use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, seg_corrupt};

pub(super) const SIFT_BUDGET_MAINT_MEM: c_int = 2;

/// C-ABI mirror of `SiftColVerSum`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftColVerSumC {
    pub any: bool,
    pub frozen: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

unsafe extern "C" {
    pub(super) fn sift_r3_cunit_row_keys(
        v: *const SiftCUnitViewC,
        sb: u32,
        ords: *const u32,
        n: u32,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_call_freeze_cb(
        fn_ptr: *const c_void,
        arg: *mut c_void,
        xmin: u32,
        cmin: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_call_dead_cb(
        fn_ptr: *const c_void,
        arg: *mut c_void,
        key: u64,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_call_found_cb(
        fn_ptr: *const c_void,
        u: u32,
        rows: *const u32,
        at: *const u64,
        nl: u32,
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_mark_dirty_clear(
        seg: *mut SiftColSegmentC,
        sbidx: u32,
        gone: *const u64,
        nd: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_bulkdelete_stats_add(stats: *mut c_void, num_tuples: i64, removed: i64);
}

#[inline]
pub(crate) fn seg_has_vers(seg: &SiftColSegmentC) -> bool {
    (seg.entry.flags & crate::r3_f1_bm_ffi::abi::SIFT_SEG_VERS) != 0
}

#[inline]
pub(super) unsafe fn bit_test(bits: *const u64, i: u32) -> bool {
    // SAFETY: `bits.add` is valid and within bounds per caller contract.
    !bits.is_null() && unsafe { (*bits.add((i / 64) as usize) >> (i % 64)) & 1 } != 0
}

#[inline]
pub(super) unsafe fn ensure_keyed_body(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: &mut SiftCUnitViewC,
) -> Result<(), SiftError> {
    if v.keyed && v.kbody_at != 0 && !v.kbody_here {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_fill_impl`.
        unsafe { cseg_unit_fill_impl(seg, u, v.kbody_at, v.kbody_end - v.kbody_at)? };
        v.kbody_here = true;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn decode_unit_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    dst: *mut SiftColBatchC,
    want: *const bool,
    rows: *const u32,
    m: u32,
    freeze: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
    let r = unsafe { &*s.sbdir.add(u as usize) };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `unit_dirty_impl`.
    let dirty = unsafe { unit_dirty_impl(seg, u)? };
    let mut eb = SiftErrBuf::zeroed();

    if want.is_null() {
        let mut len = 0u32;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_impl`.
        let rec = unsafe { cseg_unit_impl(seg, u, &mut len)? };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cunit_parse`.
        if !unsafe { sift_cunit_parse(rec, len, s.schema, &mut v) } || v.nrows != r.nrows {
            return Err(seg_corrupt(format!(
                "Unit {u} (SB {}) does not parse.",
                r.id
            )));
        }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_view_impl`.
    } else if !unsafe { cseg_unit_view_impl(seg, u, &mut v)? } {
        return Err(seg_corrupt(format!(
            "Unit {u} (SB {}) does not parse.",
            r.id
        )));
    }

    let mut dicts: Vec<*mut SiftCDictC> = vec![ptr::null_mut(); ncols];
    for (c, slot) in dicts.iter_mut().enumerate() {
        if !want.is_null() {
            // SAFETY: `want.add` is valid and within bounds per caller contract.
            let wc = unsafe { *want.add(c) };
            if wc {
                // SAFETY: `v.chunk_len.add` is valid and within bounds per caller contract.
                let clen = unsafe { *v.chunk_len.add(c) };
                if clen > 0 {
                    // SAFETY: `v.chunk_off.add` is valid and within bounds per caller contract.
                    let coff = unsafe { *v.chunk_off.add(c) };
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_fill_impl`.
                    unsafe { cseg_unit_fill_impl(seg, u, coff, clen)? };
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
                *slot = unsafe { cseg_dict_impl(seg, c as c_int)? };
            }
        } else {
            let mut d: *mut SiftCDictC = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_dict_stream`.
                unsafe { sift_rs_cseg_dict_stream(seg, c as c_int, &mut d, eb) }
            })?;
            *slot = d;
        }
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_reset`, `ensure_keyed_body`.
    unsafe {
        sift_cbatch_reset(dst, r.id);
        (*dst).keyed = v.keyed;
        ensure_keyed_body(seg, u, &mut v)?;
    }
    let nw = crate::r3_f1_bm_ffi::seg::net::col_nwords(r.nrows).max(8);
    let mut live = vec![0u64; nw];
    if !rows.is_null() {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cunit_decode`, `null`.
            unsafe {
                sift_rs_cunit_decode(
                    &v,
                    r.id,
                    dicts.as_ptr(),
                    ptr::null(),
                    rows,
                    m,
                    want,
                    dst,
                    eb,
                )
            }
        })?;
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_live_impl`.
        unsafe { cseg_live_impl(seg, u, live.as_mut_ptr())? };
        check_host_st(
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cunit_decode`, `null`.
            unsafe {
                sift_rs_cunit_decode(
                    &v,
                    r.id,
                    dicts.as_ptr(),
                    if dirty { live.as_ptr() } else { ptr::null() },
                    ptr::null(),
                    0,
                    want,
                    dst,
                    &mut eb,
                )
            },
            &eb,
        )?;
    }
    if want.is_null() && u + 1 == s.nsb {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_release_impl`.
        unsafe { cseg_dict_release_impl(seg)? };
    }
    if want.is_null() && seg_has_vers(s) {
        let mut sum = SiftColVerSumC::default();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_ver_sum`.
            unsafe { sift_rs_cseg_ver_sum(seg, u, (&mut sum as *mut SiftColVerSumC).cast(), eb) }
        })?;
        if sum.any {
            let mut xm = vec![0u32; r.nrows as usize];
            let mut cm = vec![0u32; r.nrows as usize];
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_ver_unit`.
                unsafe { sift_rs_cseg_ver_unit(seg, u, xm.as_mut_ptr(), cm.as_mut_ptr(), eb) }
            })?;
            let mut k = 0u32;
            for i in 0..r.nrows {
                if dirty && ((live[(i / 64) as usize] >> (i % 64)) & 1) == 0 {
                    continue;
                }
                let mut x = xm[i as usize];
                let c = cm[i as usize];
                if x != 0 && !freeze.is_null() {
                    let mut frz = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_call_freeze_cb`.
                        unsafe { sift_r3_call_freeze_cb(freeze, arg, x, c, &mut frz, eb) }
                    })?;
                    if frz {
                        x = 0;
                    }
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_set_ver`.
                unsafe { sift_cbatch_set_ver(dst, k, x, c) };
                k += 1;
            }
        }
    }
    Ok(())
}

pub(super) unsafe fn vals_have_ovf(ovf: *const u64, n: u32) -> bool {
    if ovf.is_null() {
        return false;
    }
    for w in 0..(n as usize).div_ceil(64) {
        // SAFETY: `ovf.add` is valid and within bounds per caller contract.
        if unsafe { *ovf.add(w) } != 0 {
            return true;
        }
    }
    false
}

pub(super) unsafe fn batch_row_ovf(b: &SiftColBatchC, r: u32) -> bool {
    // SAFETY: `b.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*b.schema).ncols as usize };
    for c in 0..ncols {
        // SAFETY: `b.col.add` is valid and properly aligned per caller contract.
        let v = unsafe { &*b.col.add(c) };
        if v.ovf.is_null() {
            continue;
        }
        // SAFETY: `b.schema` is valid and non-null per caller contract.
        let parent = unsafe { (*(*b.schema).cols.add(c)).parent };
        let (lo, hi) = if parent < 0 {
            (r, r + 1)
        } else {
            // SAFETY: `b.col.add` is valid and properly aligned per caller contract.
            let pcol = unsafe { &*b.col.add(parent as usize) };
            // SAFETY: `pcol.eoff.add` is valid and within bounds per caller contract.
            unsafe { (*pcol.eoff.add(r as usize), *pcol.eoff.add(r as usize + 1)) }
        };
        for i in lo..hi {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
            if unsafe { bit_test(v.ovf, i) } {
                return true;
            }
        }
    }
    false
}

pub(super) fn keys_from_block(keys: &[u64], blk: u64) -> usize {
    let target = blk << 16;
    keys.partition_point(|&k| k < target)
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn unit_live_rows(
    seg: *mut SiftColSegmentC,
    u: u32,
    keys: &[u64],
    idx: *const c_void,
    rows: *mut u32,
    at: *mut u64,
    live: *mut u64,
    v: *mut SiftCUnitViewC,
) -> Result<u32, SiftError> {
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
    let r = unsafe { &*s.sbdir.add(u as usize) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_unit_view_impl`.
    if !unsafe { cseg_unit_view_impl(seg, u, v)? } {
        return Err(seg_corrupt(format!(
            "Unit {u} (SB {}) does not parse.",
            r.id
        )));
    }
    // SAFETY: `v` is valid and properly aligned per caller contract.
    let vr = unsafe { &*v };
    let blk0 = if vr.keyed {
        u64::from(vr.kblk0)
    } else {
        u64::from(r.id) * (SIFT_SB_PAGES as u64)
    };
    let blk1 = if vr.keyed {
        u64::from(vr.kblk1) + 1
    } else {
        u64::from(r.id + 1) * (SIFT_SB_PAGES as u64)
    };
    let lo = keys_from_block(keys, blk0);
    let hi = keys_from_block(keys, blk1);
    if lo == hi {
        return Ok(0);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `ensure_keyed_body`.
    unsafe { ensure_keyed_body(seg, u, &mut *v)? };
    let mut nr = 0u32;
    if !idx.is_null() && vr.keyed {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cunit_find_addrs`.
            unsafe { sift_rs_cunit_find_addrs(v, idx.cast(), rows, at, &mut nr, eb) }
        })?;
    } else {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cunit_find_hits`.
            unsafe {
                sift_rs_cunit_find_hits(
                    v,
                    r.id,
                    keys[lo..].as_ptr(),
                    (hi - lo) as u32,
                    rows,
                    at,
                    &mut nr,
                    eb,
                )
            }
        })?;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_live_impl`.
    unsafe { cseg_live_impl(seg, u, live)? };
    let mut nl = 0u32;
    for i in 0..(nr as usize) {
        // SAFETY: `rows.add` is valid and within bounds per caller contract.
        let row = unsafe { *rows.add(i) };
        // SAFETY: `live.add` is valid and within bounds per caller contract.
        if unsafe { (*live.add((row / 64) as usize) >> (row % 64)) & 1 } != 0 {
            // SAFETY: `rows.add` is valid and within bounds per caller contract.
            unsafe {
                *rows.add(nl as usize) = row;
                *at.add(nl as usize) = *at.add(i);
            }
            nl += 1;
        }
    }
    Ok(nl)
}

pub use super::maint_ffi::*;

#[inline]
fn xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

pub(crate) unsafe fn verify_vers(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    // SAFETY: `seg` is valid and properly aligned per caller contract.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &*s.priv_ptr };
    if pv.vers_len == 0 || !seg_has_vers(s) {
        return Ok(());
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `vers_units_impl`.
    let vu = unsafe { vers_units_impl(seg)? };
    let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS as usize];
    let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS as usize];
    let mut lo = 0u32;
    let mut hi = 0u32;
    let mut any = false;
    for u in 0..s.nsb {
        // SAFETY: `vu.add` is valid and properly aligned per caller contract.
        let v = unsafe { &*vu.add(u as usize) };
        if (v.flags & VU_VEC) == 0 {
            if v.xmin_lo != 0 || v.xmin_hi != 0 || v.cmin_hi != 0 || (v.flags & VU_FROZEN) != 0 {
                return Err(seg_corrupt(format!(
                    "Unit {u} has no versions but a summary of them."
                )));
            }
            continue;
        }
        // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
        let n = unsafe { (*s.sbdir.add(u as usize)).nrows };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_ver_unit`.
            unsafe { sift_rs_cseg_ver_unit(seg, u, xm.as_mut_ptr(), cm.as_mut_ptr(), eb) }
        })?;
        let mut ulo = 0u32;
        let mut uhi = 0u32;
        let mut cmax = 0u32;
        let mut flags = 0u32;
        let mut first = true;
        for i in 0..(n as usize) {
            if xm[i] == 0 {
                flags |= VU_FROZEN;
                if cm[i] != 0 {
                    return Err(seg_corrupt(format!(
                        "Row {i} of unit {u} is frozen and has a command."
                    )));
                }
                continue;
            }
            if first || xid_precedes(xm[i], ulo) {
                ulo = xm[i];
            }
            if first || xid_precedes(uhi, xm[i]) {
                uhi = xm[i];
            }
            cmax = cmax.max(cm[i]);
            first = false;
        }
        if first
            || ulo != v.xmin_lo
            || uhi != v.xmin_hi
            || cmax != v.cmin_hi
            || flags != (v.flags & VU_FROZEN)
        {
            return Err(seg_corrupt(format!(
                "The summary of the versions of unit {u} (xmin {}..{}, cmin up to {}) is not what its vectors hold.",
                v.xmin_lo, v.xmin_hi, v.cmin_hi
            )));
        }
        if !any || xid_precedes(ulo, lo) {
            lo = ulo;
        }
        if !any || xid_precedes(hi, uhi) {
            hi = uhi;
        }
        any = true;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_host_check_interrupts`.
        crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
    }
    if !any
        || lo != pv.vmin
        || hi != pv.vmax
        || ((s.entry.flags & SIFT_SEG_VERS) != 0 && s.entry.reserved != lo)
    {
        return Err(seg_corrupt(format!(
            "The smallest xmin of the entry ({}) and the range of the version section ({}..{}) are not what the vectors ({lo}..{hi}) say.",
            s.entry.reserved, pv.vmin, pv.vmax
        )));
    }
    Ok(())
}
