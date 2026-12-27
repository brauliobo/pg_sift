//! Format 1 segment verification leaf helpers (set, run, hll, point checks).

use crate::common::host_out;
use crate::core::{SIFT_COLZ_JNULL, SIFT_COLZ_NOSUM, SiftCZoneC};
use crate::seg::dict::cseg_dict_impl;
use crate::seg::points::{sift_rs_cseg_point_has, sift_rs_cseg_point_is_tid};
use crate::seg::points_stream::{sift_rs_cseg_point_check_tids, sift_rs_cseg_point_count};
use crate::seg::sets::{cseg_run_impl, cseg_set_impl};
use crate::seg::sets_exports::{sift_rs_cseg_hll, sift_rs_cseg_run_blob};
use crate::seg::{SiftColSegmentC, seg_corrupt};
use crate::table::col::api::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_STR, SiftColDef};
use crate::table::col::runs::{SiftCPaggColC, SiftCRunC, sift_crun_matches, sift_crun_total};
use crate::table::col::setsum::{SiftCSetC, sift_cset_keys};
use crate::table::col::setsum_query::{sift_cset_matches, sift_cset_open};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_core::sys::hll::sift_hll_build_buf;

pub(super) use crate::consts::{SIFT_COLC_KINDS, SIFT_COLC_TAGS};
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut len = 0u32;
        let blob = cseg_set_impl(seg, c, u, &mut len)?;
        if blob.is_null() {
            return Ok(());
        }
        let mut s: SiftCSetC = core::mem::zeroed();
        if !sift_cset_open(blob, len, &mut s) {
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
        let nd = sift_cset_keys(col, keys.as_mut_ptr());
        if !sift_cset_matches(&s, keys.as_ptr(), nd) {
            return Err(seg_corrupt(format!(
                "The small-set summary of leaf {c} in unit {u} differs from its chunk."
            )));
        }
        Ok(())
    }
}

pub(super) unsafe fn verify_run(
    seg: *mut SiftColSegmentC,
    c: c_int,
    u: u32,
    col: &SiftCPaggColC,
    keys: *const u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut r = SiftCRunC::default();
        let mut at = 0u64;
        if !cseg_run_impl(seg, c, u, &mut r, &mut at)? {
            return Ok(());
        }
        if !col.ready {
            return Err(seg_corrupt(format!(
                "Leaf {c} has a sorted run in unit {u}, whose chunk has no keys."
            )));
        }
        let total = sift_crun_total(&r);
        let mut blob = vec![0u8; total as usize];
        sift_rs_cseg_run_blob(seg, at, &r, blob.as_mut_ptr())?;
        let def = (*(*seg).schema).cols.add(c as usize);
        if !sift_crun_matches(def, col, keys, blob.as_ptr(), total) {
            return Err(seg_corrupt(format!(
                "The sorted run of leaf {c} in unit {u} differs from its chunk."
            )));
        }
        Ok(())
    }
}

pub(super) unsafe fn verify_hll(
    seg: *mut SiftColSegmentC,
    c: c_int,
    u: u32,
    col: &SiftCPaggColC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut len = 0u32;
        let blob: *const u8 = sift_pg_base::guard::result_out(ptr::null(), |output| {
            sift_rs_cseg_hll(seg, c, u, &mut len, output)
        })?;
        if blob.is_null() {
            return Ok(());
        }
        let def = &*(*(*seg).schema).cols.add(c as usize);
        let dict = if def.store == SIFT_COLS_STR {
            cseg_dict_impl(seg, c)?
        } else {
            ptr::null_mut()
        };
        let mut want = vec![0u8; (len as usize).max(2048)];
        let wlen = sift_hll_build_buf(
            def as *const SiftColDef,
            core::ptr::from_ref(col).cast(),
            dict.cast(),
            want.as_mut_ptr(),
            want.len() as u32,
        );
        let have = core::slice::from_raw_parts(blob, len as usize);
        if wlen == 0 || wlen != len || &want[..(wlen as usize)] != have {
            return Err(seg_corrupt(format!(
                "The sketch of leaf {c} in unit {u} differs from its chunk."
            )));
        }
        Ok(())
    }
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
    // SAFETY: verifies point directory contains `(key, row)`.
    unsafe { sift_rs_cseg_point_has(seg, c, key, row, &mut dense, &mut has) }?;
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pcnt = host_out(0u32, |output, err| {
            sift_rs_cseg_point_count(seg, c, output, err)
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
                if *col.ovf.add(i) != 0 {
                    return Err(seg_corrupt(format!(
                        "Leaf {c} has a point directory and an overflow value in the unit {u}."
                    )));
                }
            }
        }
        let is_tid = sift_pg_base::guard::result_out(false, |output| {
            sift_rs_cseg_point_is_tid(seg, c, output)
        })?;
        if is_tid {
            let mut ok = false;

            sift_rs_cseg_point_check_tids(
                seg, c, col.key, col.nulls, keys, col.n, listed, &mut ok,
            )?;
            if !ok {
                return Err(seg_corrupt(format!(
                    "The point directory of leaf {c} does not list the address of a row of unit {u} under its key."
                )));
            }
            return Ok(());
        }
        let base = (*(*seg).sbdir.add(u as usize)).rank_base as u32;
        if let Some(g) = grp {
            let nrows = (*(*seg).sbdir.add(u as usize)).nrows;
            let mut j = 0u32;
            let mut tmp: Vec<i64> = Vec::new();
            for r in 0..nrows {
                let gn = if bit_test(g.nulls, r) || *g.key.add(r as usize) < 0 {
                    0
                } else {
                    (*g.key.add(r as usize)) as u32
                };
                if gn > VERIFY_DUP_SCAN {
                    tmp.clear();
                    for i in j..(j + gn) {
                        if !bit_test(col.nulls, i) {
                            tmp.push(*col.key.add(i as usize));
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
                        if bit_test(col.nulls, j + i) {
                            continue;
                        }
                        let key = *col.key.add((j + i) as usize);
                        let mut dup = false;
                        for k in j..(j + i) {
                            if !bit_test(col.nulls, k) && *col.key.add(k as usize) == key {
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
            if bit_test(col.nulls, i) {
                continue;
            }
            let key = *col.key.add(i as usize);
            let mut dense = false;
            let mut has = false;
            sift_rs_cseg_point_has(seg, c, key, base + i, &mut dense, &mut has)?;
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
}
