//! Format 1 superunit verification (`seg/verify_super.c` cutover).

use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::f1_runs::SiftCPaggColC;
use crate::c_host::sift_host_check_interrupts;
use crate::f1::abi::bm::{
    SIFT_COL_MAX_COLS, SIFT_COLD_SCOPE, SIFT_SUPER_KEY_ROWS, SIFT_SUPER_MAX_FAN,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_reset,
    sift_r3_mcxt_switch, sift_r3_si_init,
};
use crate::f1::common::zero_si;
use crate::f1::core::SIFT_COLENC_ISTR;
use crate::f1::core::SIFT_PAGEMASK_WORDS;
use crate::f1::core::SiftCChunkC;
use crate::f1::core::SiftCUnitViewC;
use crate::f1::core::unit_read::sift_cunit_parse;
use crate::f1::pagg::rollup_read::{sift_cpagg_check, sift_cpagg_leaves};
use crate::f1::pagg::super_leaf::{sift_cpagg_super_cube, sift_cpagg_super_leaf};
use crate::f1::pagg::types::{
    SIFT_CAGG_SUMSQ_OVF, SiftCAggC, SiftCSuperLeafC, sift_cdsets_build, sift_cdsets_leaves,
    sift_cdsets_ordinal,
};
use crate::f1::seg::zone_prune::zone_arrays_impl;
use crate::f1::seg::{
    SIFT_COL_PAD, SiftColSegmentC, seg_corrupt, sift_r3_cchunk_decode, sift_r3_cseg_agg,
    sift_r3_cseg_cube, sift_r3_cseg_super_agg, sift_r3_cseg_super_blob, sift_r3_cseg_super_flags,
    sift_r3_cseg_super_meta, sift_r3_cseg_super_range, sift_r3_cseg_unit,
    sift_r3_cseg_unit_pagemasks, sift_r3_cunit_chunk,
};

#[inline]
fn super_leaf_ok(def: &SiftColDef) -> bool {
    def.store == SIFT_COLS_INT || def.store == SIFT_COLS_STR
}

#[inline]
fn seg_bits_put_slice(dst: &mut [u64], at: u32, src: *const u64, n: u32) {
    let sh = at % 64;
    let base = (at / 64) as usize;
    let mut i = 0u32;
    while i * 64 < n {
        // SAFETY: caller guarantees `src` covers `n` bits.
        let mut v = unsafe { *src.add(i as usize) };
        if (i + 1) * 64 > n && !n.is_multiple_of(64) {
            v &= (1u64 << (n % 64)) - 1;
        }
        dst[base + (i as usize)] |= v << sh;
        if sh != 0 {
            dst[base + (i as usize) + 1] |= v >> (64 - sh);
        }
        i += 1;
    }
}

/* ---------- verify_super.c ---------- */

unsafe fn copy_super_blob(
    seg: *mut SiftColSegmentC,
    k: u32,
    which: c_int,
) -> Result<Vec<u8>, SiftError> {
    let mut glen = 0u32;
    let mut got = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: fetches superunit blob (`which`: 0=cube, 1=extra, 2=rollup, 3=days, 4=sets).
        unsafe { sift_r3_cseg_super_blob(seg, k, which, &mut glen, &mut got, eb) }
    })?;
    if glen == 0 || got.is_null() {
        Ok(Vec::new())
    } else {
        // SAFETY: `got` is valid for `glen` bytes.
        Ok(unsafe { core::slice::from_raw_parts(got, glen as usize) }.to_vec())
    }
}

unsafe fn verify_merged_cube_matches(
    seg: *mut SiftColSegmentC,
    cx: *mut sift_abi::HostMemCtx,
    k: u32,
    first: u32,
    n: u32,
    require_multi: bool,
    err_label: &str,
) -> Result<(), SiftError> {
    // SAFETY: `seg` and `cx` are valid.
    let s = unsafe { &*seg };
    let mut unit_cubes: Vec<Vec<u8>> = Vec::with_capacity(n as usize);
    let mut anycube = false;
    for i in 0..n {
        let mut blen = 0u32;
        let mut bptr = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: reads unit cube.
            unsafe { sift_r3_cseg_cube(seg, first + i, &mut blen, &mut bptr, eb) }
        })?;
        if blen > 0 && !bptr.is_null() {
            anycube = true;
            // SAFETY: `bptr` has `blen` bytes.
            unit_cubes.push(unsafe { core::slice::from_raw_parts(bptr, blen as usize) }.to_vec());
        } else {
            unit_cubes.push(Vec::new());
        }
    }
    let ptrs: Vec<*const u8> = unit_cubes
        .iter()
        .map(|v| {
            if v.is_empty() {
                ptr::null()
            } else {
                v.as_ptr()
            }
        })
        .collect();
    let lens: Vec<u32> = unit_cubes.iter().map(|v| v.len() as u32).collect();
    let mut want = zero_si();
    // SAFETY: initializes `want` in `cx`.
    crate::guard::host_try(|eb| unsafe { sift_r3_si_init(cx, &mut want, eb) })?;
    if (require_multi && n < 2)
        || !anycube
        // SAFETY: merges unit cubes.
        || !unsafe {
            sift_cpagg_super_cube(
                s.schema,
                ptrs.as_ptr(),
                lens.as_ptr(),
                n,
                (&mut want as *mut StringInfoDataC).cast(),
            )
        }
    {
        want.len = 0;
    }
    // SAFETY: reads stored super cube.
    let got = unsafe { copy_super_blob(seg, k, 0)? };
    let same = (want.len as usize) == got.len()
        && (got.is_empty()
            // SAFETY: `want.data` has `want.len` bytes.
            || unsafe { core::slice::from_raw_parts(want.data.cast::<u8>(), want.len as usize) }
                == got.as_slice());
    if !same {
        return Err(seg_corrupt(format!(
            "The {err_label} {k} differs from the cubes of its units."
        )));
    }
    Ok(())
}

fn alloc_needed_vecs<T: Clone + Default>(ncols: usize, need: &[bool], len: usize) -> Vec<Vec<T>> {
    (0..ncols)
        .map(|c| {
            if need[c] {
                vec![T::default(); len]
            } else {
                Vec::new()
            }
        })
        .collect()
}

unsafe fn verify_key_cube(
    seg: *mut SiftColSegmentC,
    k: u32,
    first: u32,
    n: u32,
) -> Result<(), SiftError> {
    // SAFETY: `seg` and `seg.schema` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.schema` is valid and properly aligned per caller contract.
    let sc = unsafe { &*s.schema };
    let ncols = sc.ncols as usize;
    // SAFETY: verifies merged part of key group cube against unit cubes.
    let cur = unsafe { sift_r3_mcxt_current() };
    // SAFETY: `seg` and `cur` are valid.
    unsafe {
        verify_merged_cube_matches(
            seg,
            cur,
            k,
            first,
            n,
            false,
            "merged part of the cube of key group",
        )?;
    }

    // SAFETY: reads extra, rollup, days, sets blobs and flags.
    let x = unsafe { copy_super_blob(seg, k, 1)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `copy_super_blob`.
    let e = unsafe { copy_super_blob(seg, k, 2)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `copy_super_blob`.
    let dc = unsafe { copy_super_blob(seg, k, 3)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `copy_super_blob`.
    let ds = unsafe { copy_super_blob(seg, k, 4)? };
    let (mut has_rollup, mut has_sets, mut dset_mask) = (false, false, 0u32);
    crate::guard::host_try(|eb| {
        // SAFETY: reads group flags.
        unsafe {
            sift_r3_cseg_super_flags(seg, k, &mut has_rollup, &mut has_sets, &mut dset_mask, eb)
        }
    })?;
    if has_rollup != !e.is_empty() {
        return Err(seg_corrupt(format!(
            "The rollup of the rows of key group {k} is flagged and absent, or present and not flagged."
        )));
    }
    if has_sets != !ds.is_empty() || ds.is_empty() != dc.is_empty() {
        return Err(seg_corrupt(format!(
            "The id sets of key group {k} are flagged and absent, or present and not flagged, or have no cells of days."
        )));
    }
    if x.is_empty() && e.is_empty() && ds.is_empty() {
        return Ok(());
    }

    let mut need = [false; SIFT_COL_MAX_COLS];
    let mut sleaf = [0i32; SIFT_COL_MAX_COLS];
    let mut scal = -1i32;
    let mut ns = 0i32;
    if (!x.is_empty() || !e.is_empty())
        // SAFETY: `sift_cpagg_leaves` is a Rust FFI helper.
        && !unsafe {
            sift_cpagg_leaves(
                s.schema,
                x.as_ptr(),
                x.len() as u32,
                e.as_ptr(),
                e.len() as u32,
                need.as_mut_ptr(),
            )
        }
    {
        return Err(seg_corrupt(format!(
            "The cube of key group {k} does not decode."
        )));
    }
    if !ds.is_empty() {
        // SAFETY: `sift_cdsets_leaves` is a Rust FFI helper.
        ns = unsafe {
            sift_cdsets_leaves(
                s.schema,
                ds.as_ptr(),
                ds.len() as u32,
                &mut scal,
                sleaf.as_mut_ptr(),
            )
        };
        if ns < 0 {
            return Err(seg_corrupt(format!(
                "The id sets of key group {k} do not decode."
            )));
        }
    }
    // SAFETY: checks calendar day cells leaves.
    if !unsafe {
        sift_cpagg_leaves(
            s.schema,
            dc.as_ptr(),
            dc.len() as u32,
            ptr::null(),
            0,
            need.as_mut_ptr(),
        )
    } {
        return Err(seg_corrupt(format!(
            "The cells of days of key group {k} do not decode."
        )));
    }
    let mut want_mask = 0u32;
    for &lf in sleaf.iter().take(ns.max(0) as usize) {
        need[lf as usize] = true;
        // SAFETY: `sift_cdsets_ordinal` is a Rust FFI helper.
        want_mask |= 1u32 << unsafe { sift_cdsets_ordinal(s.schema, lf) };
    }
    if want_mask != dset_mask {
        return Err(seg_corrupt(format!(
            "The leaves of the id sets of key group {k} are not those its word says."
        )));
    }
    if ns > 0 {
        need[scal as usize] = true;
    }

    let mut rows = 0u32;
    for i in 0..n {
        // SAFETY: `first + i < s.nsb`.
        rows += unsafe { (*s.sbdir.add((first + i) as usize)).nrows };
    }
    let words = (rows as usize) / 64 + 2;
    let mut val_vecs: Vec<Vec<i64>> =
        alloc_needed_vecs(ncols, &need, (rows as usize) + SIFT_COL_PAD / 8);
    let mut null_vecs: Vec<Vec<u64>> = alloc_needed_vecs(ncols, &need, words);
    let mut ovf_vecs: Vec<Vec<u64>> = alloc_needed_vecs(ncols, &need, words);
    let mut ready = [true; SIFT_COL_MAX_COLS];

    let mut at = 0u32;
    for i in 0..n {
        let u = first + i;
        // SAFETY: `u < s.nsb`.
        let nrows = unsafe { (*s.sbdir.add(u as usize)).nrows };
        let mut ulen = 0u32;
        let mut rec = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: reads unit `u`.
            unsafe { sift_r3_cseg_unit(seg, u, &mut ulen, &mut rec, eb) }
        })?;
        // SAFETY: parses unit `u`.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: `sift_cunit_parse` is a Rust FFI helper.
        if !unsafe { sift_cunit_parse(rec, ulen, s.schema, &mut v) } {
            return Err(seg_corrupt(format!(
                "Unit {u} of key group {k} does not parse."
            )));
        }
        for c in 0..ncols {
            if !need[c] {
                continue;
            }
            // SAFETY: parses chunk `c`.
            let mut ch: SiftCChunkC = unsafe { core::mem::zeroed() };
            let mut ok_ch = false;
            crate::guard::host_try(|eb| {
                // SAFETY: invokes `sift_cunit_chunk`.
                unsafe { sift_r3_cunit_chunk(&v, c as c_int, &mut ch, &mut ok_ch, eb) }
            })?;
            if !ok_ch || ch.n != nrows {
                return Err(seg_corrupt(format!(
                    "Unit {u} of key group {k} has no chunk of {nrows} rows for leaf {c}, which its cube reads."
                )));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: decodes chunk into `val_vecs[c][at..]`.
                unsafe { sift_r3_cchunk_decode(&ch, val_vecs[c].as_mut_ptr().add(at as usize), eb) }
            })?;
            if !ch.nulls.is_null() {
                seg_bits_put_slice(&mut null_vecs[c], at, ch.nulls, nrows);
            }
            if !ch.ovf.is_null() {
                seg_bits_put_slice(&mut ovf_vecs[c], at, ch.ovf, nrows);
            }
            // SAFETY: `c < ncols`.
            let store = unsafe { (*sc.cols.add(c)).store };
            ready[c] = ready[c]
                && store != crate::am_table_ffi::col_api::SIFT_COLS_VAR
                && ch.enc != SIFT_COLENC_ISTR;
        }
        at += nrows;
    }

    let mut cols: Vec<SiftCPaggColC> = Vec::with_capacity(ncols);
    for c in 0..ncols {
        if need[c] {
            cols.push(SiftCPaggColC {
                key: val_vecs[c].as_ptr(),
                nulls: null_vecs[c].as_ptr(),
                ovf: ovf_vecs[c].as_ptr(),
                n: rows,
                ready: ready[c],
                ranged: false,
                lo: 0,
                hi: 0,
            });
        } else {
            cols.push(SiftCPaggColC {
                key: ptr::null(),
                nulls: ptr::null(),
                ovf: ptr::null(),
                n: 0,
                ready: false,
                ranged: false,
                lo: 0,
                hi: 0,
            });
        }
    }

    if (!x.is_empty() || !e.is_empty())
        // SAFETY: checks dims + rollup against decoded rows.
        && !unsafe {
            sift_cpagg_check(
                s.schema,
                cols.as_ptr(),
                rows,
                x.as_ptr(),
                x.len() as u32,
                e.as_ptr(),
                e.len() as u32,
                i32::from(s.entry.format),
            )
        }
    {
        return Err(seg_corrupt(format!(
            "The dims and the rollup of the rows of key group {k} differ from the rows of its units."
        )));
    }
    if !dc.is_empty()
        // SAFETY: checks calendar day cells.
        && !unsafe {
            sift_cpagg_check(
                s.schema,
                cols.as_ptr(),
                rows,
                dc.as_ptr(),
                dc.len() as u32,
                ptr::null(),
                0,
                i32::from(s.entry.format),
            )
        }
    {
        return Err(seg_corrupt(format!(
            "The cells of days of key group {k} differ from the rows of its units."
        )));
    }
    if ns > 0 {
        let mut built = zero_si();
        // SAFETY: initializes `built` in current scratch context.
        crate::guard::host_try(|eb| unsafe { sift_r3_si_init(cur, &mut built, eb) })?;
        // SAFETY: rebuilds id sets.
        unsafe {
            sift_cdsets_build(
                s.schema,
                cols.as_ptr(),
                rows,
                scal,
                sleaf.as_ptr(),
                ns,
                (&mut built as *mut StringInfoDataC).cast(),
            );
        }
        let same_ds = (built.len as usize) == ds.len()
            // SAFETY: `built.data` has `built.len` bytes.
            && unsafe { core::slice::from_raw_parts(built.data.cast::<u8>(), built.len as usize) }
                == ds.as_slice();
        if !same_ds {
            return Err(seg_corrupt(format!(
                "The id sets of key group {k} differ from the rows of its units."
            )));
        }
    }
    Ok(())
}

unsafe fn verify_key_units(
    seg: *mut SiftColSegmentC,
    k: u32,
    first: u32,
    n: u32,
) -> Result<(), SiftError> {
    // SAFETY: `seg` and `seg.schema` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols as usize };
    let mut key = -1i32;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        if (unsafe { (*(*s.schema).cols.add(c)).flags } & SIFT_COLD_SCOPE) != 0 {
            key = c as i32;
        }
    }
    if key < 0 {
        return Err(seg_corrupt(
            "The segment has key groups and no derived scope key.",
        ));
    }
    // SAFETY: loads zone arrays for scope key leaf.
    let z = unsafe { &*zone_arrays_impl(seg, key)? };
    let mut z0_min = 0i64;
    let mut rows = 0u64;
    for i in 0..n {
        let u = (first + i) as usize;
        // SAFETY: `u < s.nsb`.
        let (nn, mn, mx) = unsafe { (*z.nnull.add(u), *z.min.add(u), *z.max.add(u)) };
        if i == 0 {
            z0_min = mn;
        }
        if nn != 0 || mn != mx || mn != z0_min {
            return Err(seg_corrupt(format!(
                "Unit {} of key group {k} does not hold the scope key of the group alone.",
                first + i
            )));
        }
        // SAFETY: `u < s.nsb`.
        rows += u64::from(unsafe { (*s.sbdir.add(u)).nrows });
    }
    if rows > u64::from(SIFT_SUPER_KEY_ROWS) {
        return Err(seg_corrupt(format!("The key group {k} holds {rows} rows.")));
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_verify_super`.
///
/// # Safety
/// `seg` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_verify_super(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut fan = 0u32;
        let mut count = 0u32;
        let mut keyed = false;
        crate::guard::host_try(|eb| {
            // SAFETY: reads superunit metadata.
            unsafe { sift_r3_cseg_super_meta(seg, &mut fan, &mut count, &mut keyed, eb) }
        })?;
        if fan == 0 {
            return Ok(());
        }
        // SAFETY: creates scratch MemoryContext.
        let cur = unsafe { sift_r3_mcxt_current() };
        let mut cx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: allocates scratch context.
            unsafe {
                sift_r3_mcxt_create(
                    cur,
                    c"sift col verify superunits".as_ptr(),
                    false,
                    &mut cx,
                    eb,
                )
            }
        })?;
        // SAFETY: switches into `cx`, always restored before returning.
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: `seg` and `seg.schema` are valid.
            let s = unsafe { &*seg };
            // SAFETY: `s.schema` is valid and non-null per caller contract.
            let ncols = unsafe { (*s.schema).ncols as usize };
            let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
            for u in 0..s.nsb {
                let mut ulen = 0u32;
                let mut rec = ptr::null();
                crate::guard::host_try(|eb| {
                    // SAFETY: reads unit `u` and its superunit page mask.
                    unsafe { sift_r3_cseg_unit(seg, u, &mut ulen, &mut rec, eb) }
                })?;
                crate::guard::host_try(|eb| {
                    // SAFETY: reads unit pagemask.
                    unsafe { sift_r3_cseg_unit_pagemasks(seg, u, 1, pm.as_mut_ptr(), eb) }
                })?;
                // SAFETY: parses unit `u`.
                let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cunit_parse`.
                let ok_pm = unsafe { sift_cunit_parse(rec, ulen, s.schema, &mut v) }
                    && if v.keyed {
                        let tail_zero = pm[1..].iter().all(|&w| w == 0);
                        pm[0] == ((u64::from(v.kblk1) << 32) | u64::from(v.kblk0)) && tail_zero
                    } else {
                        v.pagemask == pm
                    };
                if !ok_pm {
                    return Err(seg_corrupt(format!(
                        "The page mask of unit {u} in the superunit block is not the unit's."
                    )));
                }
                // SAFETY: checks interrupts.
                crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
            }

            let mut ua = vec![SiftCAggC::default(); SIFT_SUPER_MAX_FAN];
            for k in 0..count {
                let mut first = 0u32;
                let mut n = 0u32;
                crate::guard::host_try(|eb| {
                    // SAFETY: reads group `k` range.
                    unsafe { sift_r3_cseg_super_range(seg, k, &mut first, &mut n, eb) }
                })?;
                for c in 0..ncols {
                    // SAFETY: `c < ncols`.
                    let def = unsafe { &*(*s.schema).cols.add(c) };
                    if !super_leaf_ok(def) {
                        continue;
                    }
                    for (i, ua_i) in ua.iter_mut().enumerate().take(n as usize) {
                        crate::guard::host_try(|eb| {
                            // SAFETY: reads unit `first + i` aggregate.
                            unsafe {
                                sift_r3_cseg_agg(seg, c as c_int, first + (i as u32), ua_i, eb)
                            }
                        })?;
                    }
                    let mut want_leaf = SiftCSuperLeafC::default();
                    let want_ok = n >= 2
                        // SAFETY: `sift_cpagg_super_leaf` is a Rust FFI helper.
                        && unsafe {
                            sift_cpagg_super_leaf(
                                ua.as_ptr(),
                                n,
                                def.store == SIFT_COLS_INT,
                                &mut want_leaf,
                            )
                        };
                    let mut got_leaf = SiftCAggC::default();
                    let mut got_ok = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: reads superunit leaf summary.
                        unsafe {
                            sift_r3_cseg_super_agg(
                                seg,
                                c as c_int,
                                k,
                                &mut got_leaf,
                                &mut got_ok,
                                eb,
                            )
                        }
                    })?;
                    let mismatch = want_ok != got_ok
                        || (want_ok
                            && (got_leaf.nvals != want_leaf.nvals
                                || got_leaf.nnull != want_leaf.nnull
                                || got_leaf.min != want_leaf.min
                                || got_leaf.max != want_leaf.max
                                || got_leaf.sum.lo != want_leaf.sum_lo
                                || (got_leaf.sum.hi as u64) != want_leaf.sum_hi
                                || got_leaf.sumsq.lo != want_leaf.sumsq_lo
                                || (got_leaf.sumsq.hi as u64) != want_leaf.sumsq_hi
                                || got_leaf.flags != (want_leaf.flags & SIFT_CAGG_SUMSQ_OVF)
                                || got_leaf.zflags != want_leaf.zflags));
                    if mismatch {
                        return Err(seg_corrupt(format!(
                            "The summary of leaf {c} in superunit {k} differs from its units."
                        )));
                    }
                }
                if keyed {
                    // SAFETY: verifies scope key group units and cubes.
                    unsafe {
                        verify_key_units(seg, k, first, n)?;
                        verify_key_cube(seg, k, first, n)?;
                    }
                } else {
                    // SAFETY: verifies superunit cube matches merged unit cubes.
                    unsafe {
                        verify_merged_cube_matches(
                            seg,
                            cx,
                            k,
                            first,
                            n,
                            true,
                            "cube of superunit",
                        )?;
                    }
                }
                // SAFETY: resets `cx` and checks interrupts.
                crate::guard::host_try(|eb| unsafe { sift_r3_mcxt_reset(cx, eb) })?;
                // SAFETY: checks interrupts.
                crate::guard::host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
            }
            Ok(())
        })();
        // SAFETY: restores context and deletes `cx`.
        unsafe { sift_r3_mcxt_switch(old) };
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: deletes `cx`.
        let _ = unsafe { sift_r3_mcxt_delete(cx, &mut eb2) };
        res
    })
}
