//! Format 1 segment verification leaf helpers (set, run, hll, point checks).

use crate::am_table_ffi::col_api::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR, SiftColDef};
use crate::am_table_ffi::f1_runs::{SiftCPaggColC, SiftCRunC, sift_crun_matches, sift_crun_total};
use crate::am_table_ffi::f1_setsum::{SiftCSetC, sift_cset_keys};
use crate::am_table_ffi::f1_setsum_query::{sift_cset_matches, sift_cset_open};
use crate::f1::core::SIFT_COLZ_JNULL;
use crate::f1::core::SIFT_COLZ_NOSUM;
use crate::f1::core::SiftCZoneC;
use crate::f1::seg::dict::cseg_dict_impl;
use crate::f1::seg::points::{sift_rs_cseg_point_has, sift_rs_cseg_point_is_tid};
use crate::f1::seg::points_stream::{sift_rs_cseg_point_check_tids, sift_rs_cseg_point_count};
use crate::f1::seg::sets::{cseg_run_impl, cseg_set_impl};
use crate::f1::seg::sets_ffi::{sift_rs_cseg_hll, sift_rs_cseg_run_blob};
use crate::f1::seg::{SiftColSegmentC, seg_corrupt};
use crate::hll_ffi::sift_hll_build_buf;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;

pub(super) use crate::f1::consts::SIFT_COLC_KINDS;
pub(super) use crate::f1::consts::SIFT_COLC_TAGS;
pub(super) use crate::table::col::setsum::SIFT_CSET_BLOOM;
pub(super) const VERIFY_DUP_SCAN: u32 = 16;

#[inline]
pub(super) unsafe fn bit_test(bits: *const u64, i: u32) -> bool {
    // SAFETY: `bits.add` is valid and within bounds per caller contract.
    !bits.is_null() && unsafe { (*bits.add((i / 64) as usize) >> (i % 64)) & 1 } != 0
}

pub(super) fn zone_equal(def: &SiftColDef, a: &SiftCZoneC, b: &SiftCZoneC) -> bool {
    let fl = def.store == SIFT_COLS_F4 || def.store == SIFT_COLS_F8;
    if a.nvals != b.nvals
        || a.nnull != b.nnull
        || ((a.flags ^ b.flags) & !SIFT_COLZ_JNULL) != 0
        || (a.flags & !b.flags & SIFT_COLZ_JNULL) != 0
    {
        return false;
    }
    if a.nnull == a.nvals {
        return true;
    }
    if a.min != b.min || a.max != b.max {
        return false;
    }
    if !fl && (a.flags & SIFT_COLZ_NOSUM) == 0 && a.sum_i != b.sum_i {
        return false;
    }
    if fl && a.sum_f.to_bits() != b.sum_f.to_bits() {
        return false;
    }
    def.store != SIFT_COLS_STR || a.set == b.set
}

pub(super) unsafe fn verify_set(
    seg: *mut SiftColSegmentC,
    c: c_int,
    u: u32,
    col: &SiftCPaggColC,
) -> Result<(), SiftError> {
    let mut len = 0u32;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_set_impl`.
    let blob = unsafe { cseg_set_impl(seg, c, u, &mut len)? };
    if blob.is_null() {
        return Ok(());
    }
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut s: SiftCSetC = unsafe { core::mem::zeroed() };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cset_open`.
    if !unsafe { sift_cset_open(blob, len, &mut s) } {
        return Err(seg_corrupt(format!(
            "The small-set summary of leaf {c} in unit {u} is malformed."
        )));
    }
    if !col.ready {
        return Err(seg_corrupt(format!(
            "Leaf {c} has a small-set summary in unit {u}, whose chunk has no codes."
        )));
    }
    let mut keys = vec![0i64; (col.n as usize).max(1)];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cset_keys`.
    let nd = unsafe { sift_cset_keys(col, keys.as_mut_ptr()) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cset_matches`.
    if !unsafe { sift_cset_matches(&s, keys.as_ptr(), nd) } {
        return Err(seg_corrupt(format!(
            "The small-set summary of leaf {c} in unit {u} differs from its chunk."
        )));
    }
    Ok(())
}

pub(super) unsafe fn verify_run(
    seg: *mut SiftColSegmentC,
    c: c_int,
    u: u32,
    col: &SiftCPaggColC,
    keys: *const u64,
) -> Result<(), SiftError> {
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut r: SiftCRunC = unsafe { core::mem::zeroed() };
    let mut at = 0u64;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_run_impl`.
    if !unsafe { cseg_run_impl(seg, c, u, &mut r, &mut at)? } {
        return Ok(());
    }
    if !col.ready {
        return Err(seg_corrupt(format!(
            "Leaf {c} has a sorted run in unit {u}, whose chunk has no keys."
        )));
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_crun_total`.
    let total = unsafe { sift_crun_total(&r) };
    let mut blob = vec![0u8; total as usize];
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_run_blob`.
        unsafe { sift_rs_cseg_run_blob(seg, at, &r, blob.as_mut_ptr(), eb) }
    })?;
    // SAFETY: `seg` is valid and non-null per caller contract.
    let def = unsafe { (*(*seg).schema).cols.add(c as usize) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_crun_matches`.
    if !unsafe { sift_crun_matches(def, col, keys, blob.as_ptr(), total) } {
        return Err(seg_corrupt(format!(
            "The sorted run of leaf {c} in unit {u} differs from its chunk."
        )));
    }
    Ok(())
}

pub(super) unsafe fn verify_hll(
    seg: *mut SiftColSegmentC,
    c: c_int,
    u: u32,
    col: &SiftCPaggColC,
) -> Result<(), SiftError> {
    let mut len = 0u32;
    let mut blob: *const u8 = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_hll`.
        unsafe { sift_rs_cseg_hll(seg, c, u, &mut len, &mut blob, eb) }
    })?;
    if blob.is_null() {
        return Ok(());
    }
    // SAFETY: `seg` is valid and non-null per caller contract.
    let def = unsafe { &*(*(*seg).schema).cols.add(c as usize) };
    let dict = if def.store == SIFT_COLS_STR {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_impl`.
        unsafe { cseg_dict_impl(seg, c)? }
    } else {
        ptr::null_mut()
    };
    let mut want = vec![0u8; (len as usize).max(2048)];
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_hll_build_buf`.
    let wlen = unsafe {
        sift_hll_build_buf(
            (def as *const SiftColDef).cast(),
            (col as *const SiftCPaggColC).cast(),
            dict.cast(),
            want.as_mut_ptr(),
            want.len() as u32,
        )
    };
    // SAFETY: `blob` is valid and readable for the slice length.
    let have = unsafe { core::slice::from_raw_parts(blob, len as usize) };
    if wlen == 0 || wlen != len || &want[..(wlen as usize)] != have {
        return Err(seg_corrupt(format!(
            "The sketch of leaf {c} in unit {u} differs from its chunk."
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_point_entry(
    seg: *mut SiftColSegmentC,
    c: c_int,
    key: i64,
    row: u32,
    u: u32,
    listed: &mut u64,
) -> Result<(), SiftError> {
    let mut dense = false;
    let mut has = false;
    crate::guard::host_try(|eb| {
        // SAFETY: verifies point directory contains `(key, row)`.
        unsafe { sift_rs_cseg_point_has(seg, c, key, row, &mut dense, &mut has, eb) }
    })?;
    if !has {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {c} does not list row {row} of unit {u} under its key."
        )));
    }
    if !dense {
        *listed += 1;
    }
    Ok(())
}

pub(super) unsafe fn verify_point(
    seg: *mut SiftColSegmentC,
    c: c_int,
    u: u32,
    col: &SiftCPaggColC,
    grp: Option<&SiftCPaggColC>,
    keys: *const u64,
    listed: &mut u64,
) -> Result<(), SiftError> {
    let mut pcnt = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_point_count`.
        unsafe { sift_rs_cseg_point_count(seg, c, &mut pcnt, eb) }
    })?;
    if pcnt == 0 {
        return Ok(());
    }
    if !col.ready {
        return Err(seg_corrupt(format!(
            "Leaf {c} has a point directory and no keys in the unit {u}."
        )));
    }
    if !col.ovf.is_null() {
        for i in 0..(col.n as usize).div_ceil(64) {
            // SAFETY: `col.ovf.add` is valid and within bounds per caller contract.
            if unsafe { *col.ovf.add(i) } != 0 {
                return Err(seg_corrupt(format!(
                    "Leaf {c} has a point directory and an overflow value in the unit {u}."
                )));
            }
        }
    }
    let mut is_tid = false;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_point_is_tid`.
        unsafe { sift_rs_cseg_point_is_tid(seg, c, &mut is_tid, eb) }
    })?;
    if is_tid {
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_point_check_tids`.
            unsafe {
                sift_rs_cseg_point_check_tids(
                    seg, c, col.key, col.nulls, keys, col.n, listed, &mut ok, eb,
                )
            }
        })?;
        if !ok {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {c} does not list the address of a row of unit {u} under its key."
            )));
        }
        return Ok(());
    }
    // SAFETY: `seg` is valid and non-null per caller contract.
    let base = unsafe { (*(*seg).sbdir.add(u as usize)).rank_base } as u32;
    if let Some(g) = grp {
        // SAFETY: `seg` is valid and non-null per caller contract.
        let nrows = unsafe { (*(*seg).sbdir.add(u as usize)).nrows };
        let mut j = 0u32;
        let mut tmp: Vec<i64> = Vec::new();
        for r in 0..nrows {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
            let gn = if unsafe { bit_test(g.nulls, r) } || unsafe { *g.key.add(r as usize) } < 0 {
                0
            } else {
                // SAFETY: `g.key.add` is valid and within bounds per caller contract.
                (unsafe { *g.key.add(r as usize) }) as u32
            };
            if gn > VERIFY_DUP_SCAN {
                tmp.clear();
                for i in j..(j + gn) {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
                    if !unsafe { bit_test(col.nulls, i) } {
                        // SAFETY: `col.key.add` is valid and within bounds per caller contract.
                        tmp.push(unsafe { *col.key.add(i as usize) });
                    }
                }
                tmp.sort_unstable();
                for (i, &key) in tmp.iter().enumerate() {
                    if i > 0 && tmp[i - 1] == key {
                        continue;
                    }
                    verify_point_entry(seg, c, key, base + r, u, listed)?;
                }
            } else {
                for i in 0..gn {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
                    if unsafe { bit_test(col.nulls, j + i) } {
                        continue;
                    }
                    // SAFETY: `col.key.add` is valid and within bounds per caller contract.
                    let key = unsafe { *col.key.add((j + i) as usize) };
                    let mut dup = false;
                    for k in j..(j + i) {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
                        if !unsafe { bit_test(col.nulls, k) }
                            // SAFETY: `col.key.add` is valid and within bounds per caller contract.
                            && unsafe { *col.key.add(k as usize) } == key
                        {
                            dup = true;
                            break;
                        }
                    }
                    if dup {
                        continue;
                    }
                    verify_point_entry(seg, c, key, base + r, u, listed)?;
                }
            }
            j += gn;
        }
        return Ok(());
    }
    for i in 0..col.n {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `bit_test`.
        if unsafe { bit_test(col.nulls, i) } {
            continue;
        }
        // SAFETY: `col.key.add` is valid and within bounds per caller contract.
        let key = unsafe { *col.key.add(i as usize) };
        let mut dense = false;
        let mut has = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_point_has`.
            unsafe { sift_rs_cseg_point_has(seg, c, key, base + i, &mut dense, &mut has, eb) }
        })?;
        if !has {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {c} does not list row {} of unit {u} under its key.",
                base + i
            )));
        }
        *listed += 1;
    }
    Ok(())
}
