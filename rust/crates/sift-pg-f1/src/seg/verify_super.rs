//! Format 1 superunit verification (`seg/verify_super.c` cutover).

use crate::common::host_out;
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::pagg::cseg_cube_impl;
use crate::seg::seg_core::cseg_unit_impl;
use core::ffi::c_int;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::abi::bm::{
    SIFT_COL_MAX_COLS, SIFT_COLD_SCOPE, SIFT_SUPER_KEY_ROWS, SIFT_SUPER_MAX_FAN, SiftColSBRefC,
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_switch,
    sift_r3_si_init,
};
use crate::common::zero_si;
use crate::core::unit_read::sift_cunit_parse;
use crate::core::{SIFT_COLENC_ISTR, SIFT_PAGEMASK_WORDS, SiftCChunkC, SiftCUnitViewC};
use crate::pagg::rollup_read::{sift_cpagg_check, sift_cpagg_leaves};
use crate::pagg::super_leaf::{sift_cpagg_super_cube, sift_cpagg_super_leaf};
use crate::pagg::types::{
    SIFT_CAGG_SUMSQ_OVF, SiftCAggC, SiftCSuperLeafC, sift_cdsets_build, sift_cdsets_leaves,
    sift_cdsets_ordinal,
};
use crate::seg::zone_prune::zone_arrays_impl;
use crate::seg::{
    SIFT_COL_PAD, SiftColSegmentC, seg_corrupt, sift_r3_cchunk_decode, sift_r3_cseg_agg,
    sift_r3_cseg_super_agg, sift_r3_cseg_super_blob, sift_r3_cseg_super_flags,
    sift_r3_cseg_super_meta, sift_r3_cseg_super_range, sift_r3_cseg_unit_pagemasks,
    sift_r3_cunit_chunk,
};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef};
use crate::table::col::runs::SiftCPaggColC;

#[inline]
fn super_leaf_ok(def: &SiftColDef) -> bool {
    def.store == SIFT_COLS_INT || def.store == SIFT_COLS_STR
}

unsafe fn copy_super_blob(
    seg: *mut SiftColSegmentC,
    k: u32,
    which: c_int,
) -> Result<Vec<u8>, SiftError> {
    let mut glen = 0u32;
    // SAFETY: fetches superunit blob (`which`: 0=cube, 1=extra, 2=rollup, 3=days, 4=sets).
    let got = host_out(ptr::null(), |output, err| unsafe {
        sift_r3_cseg_super_blob(seg, k, which, &mut glen, output, err)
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
        // SAFETY: reads unit cube.
        let bptr = unsafe { cseg_cube_impl(seg, first + i, &mut blen) }?;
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
    unsafe { sift_r3_si_init(cx, &mut want) }?;
    if (require_multi && n < 2)
        || !anycube
        // SAFETY: merges unit cubes.
        || !unsafe {
            sift_cpagg_super_cube(
                s.schema,
                ptrs.as_ptr(),
                lens.as_ptr(),
                n,
                (&raw mut want).cast(),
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
    units: &[SiftColSBRefC],
    defs: &[SiftColDef],
    rows: u32,
) -> Result<(), SiftError> {
    // SAFETY: the segment remains open throughout verification.
    let s = unsafe { &*seg };
    let n = units.len() as u32;
    let ncols = defs.len();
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

    // SAFETY: the segment and group index are valid for all four blob kinds.
    let read = |kind| unsafe { copy_super_blob(seg, k, kind) };
    let (x, e, dc, ds) = (read(1)?, read(2)?, read(3)?, read(4)?);

    let (has_rollup, has_sets, dset_mask) = host_out(
        (false, false, 0u32),
        |(has_rollup, has_sets, dset_mask), eb| {
            // SAFETY: reads group flags.
            unsafe { sift_r3_cseg_super_flags(seg, k, has_rollup, has_sets, dset_mask, eb) }
        },
    )?;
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

    let words = (rows as usize) / 64 + 2;
    let mut val_vecs: Vec<Vec<i64>> =
        alloc_needed_vecs(ncols, &need, (rows as usize) + SIFT_COL_PAD / 8);
    let mut null_vecs: Vec<Vec<u64>> = alloc_needed_vecs(ncols, &need, words);
    let mut ovf_vecs: Vec<Vec<u64>> = alloc_needed_vecs(ncols, &need, words);
    let mut ready = [true; SIFT_COL_MAX_COLS];

    let mut at = 0u32;
    for (i, unit) in units.iter().enumerate() {
        let u = first + i as u32;
        let nrows = unit.nrows;
        let mut ulen = 0u32;
        // SAFETY: reads unit `u`.
        let rec = unsafe { cseg_unit_impl(seg, u, &mut ulen) }?;
        // SAFETY: parses unit `u`.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        // SAFETY: `sift_cunit_parse` is a Rust FFI helper.
        if !unsafe { sift_cunit_parse(rec, ulen, s.schema, &mut v) } {
            return Err(seg_corrupt(format!(
                "Unit {u} of key group {k} does not parse."
            )));
        }
        for (c, def) in defs.iter().enumerate() {
            if !need[c] {
                continue;
            }
            // SAFETY: parses chunk `c`.
            let mut ch: SiftCChunkC = unsafe { core::mem::zeroed() };
            // SAFETY: invokes `sift_cunit_chunk`.
            let ok_ch = host_out(false, |output, err| unsafe {
                sift_r3_cunit_chunk(&v, c as c_int, &mut ch, output, err)
            })?;
            if !ok_ch || ch.n != nrows {
                return Err(seg_corrupt(format!(
                    "Unit {u} of key group {k} has no chunk of {nrows} rows for leaf {c}, which its cube reads."
                )));
            }
            unsafe {
                // SAFETY: decodes chunk into `val_vecs[c][at..]`.
                sift_pg_base::host_result!(sift_r3_cchunk_decode(
                    &ch,
                    val_vecs[c][at as usize..].as_mut_ptr()
                ))
            }?;
            let words = nrows.div_ceil(64) as usize;
            for (dst, src) in [(&mut null_vecs[c], ch.nulls), (&mut ovf_vecs[c], ch.ovf)] {
                // SAFETY: each non-null chunk bitmap covers the validated row count.
                let bitmap = unsafe { sift_pg_base::guard::opt_slice(src, words) };
                crate::common::append_bitmap(dst, at, bitmap, nrows);
            }
            let store = def.store;
            ready[c] = ready[c]
                && store != crate::table::col::api::SIFT_COLS_VAR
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
        unsafe { sift_r3_si_init(cur, &mut built) }?;
        // SAFETY: rebuilds id sets.
        unsafe {
            sift_cdsets_build(
                s.schema,
                cols.as_ptr(),
                rows,
                scal,
                sleaf.as_ptr(),
                ns,
                (&raw mut built).cast(),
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

fn verify_key_units(
    k: u32,
    first: u32,
    units: &[SiftColSBRefC],
    nulls: &[u32],
    mins: &[i64],
    maxs: &[i64],
) -> Result<u32, SiftError> {
    let mut rows = 0u64;
    for (i, unit) in units.iter().enumerate() {
        let u = first as usize + i;
        if nulls[u] != 0 || mins[u] != maxs[u] || mins[u] != mins[first as usize] {
            return Err(seg_corrupt(format!(
                "Unit {u} of key group {k} does not hold the scope key of the group alone."
            )));
        }
        rows += u64::from(unit.nrows);
    }
    if rows > u64::from(SIFT_SUPER_KEY_ROWS) {
        return Err(seg_corrupt(format!("The key group {k} holds {rows} rows.")));
    }
    Ok(rows as u32)
}

/// # Safety
/// `seg` must be valid pointers.
pub unsafe fn sift_rs_cseg_verify_super(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    let mut fan = 0u32;
    let mut count = 0u32;
    // SAFETY: reads superunit metadata.
    let keyed = host_out(false, |output, err| unsafe {
        sift_r3_cseg_super_meta(seg, &mut fan, &mut count, output, err)
    })?;
    if fan == 0 {
        return Ok(());
    }
    // SAFETY: creates scratch MemoryContext.
    let cur = unsafe { sift_r3_mcxt_current() };
    // SAFETY: allocates scratch context.
    let cx = host_out(ptr::null_mut(), |output, err| unsafe {
        sift_r3_mcxt_create(
            cur,
            c"sift col verify superunits".as_ptr(),
            false,
            output,
            err,
        )
    })?;
    // SAFETY: switches into `cx`, always restored before returning.
    let old = unsafe { sift_r3_mcxt_switch(cx) };
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: `seg` and `seg.schema` are valid.
        let s = unsafe { &*seg };
        // SAFETY: the open segment owns its schema, column definitions and unit directory.
        let (defs, directory) = unsafe {
            let schema = &*s.schema;
            (
                sift_pg_base::guard::opt_slice(schema.cols, schema.ncols as usize),
                sift_pg_base::guard::opt_slice(s.sbdir, s.nsb as usize),
            )
        };
        let scope_key = defs
            .iter()
            .rposition(|def| def.flags & SIFT_COLD_SCOPE != 0);
        let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
        for u in 0..s.nsb {
            let mut ulen = 0u32;
            // SAFETY: reads unit `u` and its superunit page mask.
            let rec = unsafe { cseg_unit_impl(seg, u, &mut ulen) }?;
            // SAFETY: reads unit pagemask.
            unsafe { sift_r3_cseg_unit_pagemasks(seg, u, 1, pm.as_mut_ptr()) }?;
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
            crate::pg::error::check_interrupts()?;
        }

        let mut ua = vec![SiftCAggC::default(); SIFT_SUPER_MAX_FAN];
        for k in 0..count {
            let mut first = 0u32;
            // SAFETY: reads group `k` range.
            let n = sift_pg_base::guard::result_out(0u32, |output| unsafe {
                sift_r3_cseg_super_range(seg, k, &mut first, output)
            })?;
            for (c, def) in defs.iter().enumerate() {
                if !super_leaf_ok(def) {
                    continue;
                }
                for (i, ua_i) in ua.iter_mut().enumerate().take(n as usize) {
                    // SAFETY: reads unit `first + i` aggregate.
                    unsafe { sift_r3_cseg_agg(seg, c as c_int, first + (i as u32), ua_i) }?;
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
                // SAFETY: reads superunit leaf summary.
                let got_ok = sift_pg_base::guard::result_out(false, |output| unsafe {
                    sift_r3_cseg_super_agg(seg, c as c_int, k, &mut got_leaf, output)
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
                let key = scope_key.ok_or_else(|| {
                    seg_corrupt("The segment has key groups and no derived scope key.")
                })?;
                let units = &directory[first as usize..][..n as usize];
                // SAFETY: the scope key is a schema column with one zone entry per unit.
                let (nulls, mins, maxs) = unsafe {
                    let z = &*zone_arrays_impl(seg, key as c_int)?;
                    (
                        sift_pg_base::guard::opt_slice(z.nnull, directory.len()),
                        sift_pg_base::guard::opt_slice(z.min, directory.len()),
                        sift_pg_base::guard::opt_slice(z.max, directory.len()),
                    )
                };
                let rows = verify_key_units(k, first, units, nulls, mins, maxs)?;
                // SAFETY: the group directory and schema belong to this segment.
                unsafe { verify_key_cube(seg, k, first, units, defs, rows)? };
            } else {
                // SAFETY: verifies superunit cube matches merged unit cubes.
                unsafe {
                    verify_merged_cube_matches(seg, cx, k, first, n, true, "cube of superunit")?;
                }
            }
            // SAFETY: resets `cx` and checks interrupts.
            unsafe { host_mcxt_reset(cx) }?;
            // SAFETY: checks interrupts.
            crate::pg::error::check_interrupts()?;
        }
        Ok(())
    })();
    // SAFETY: restores context and deletes `cx`.
    unsafe { sift_r3_mcxt_switch(old) };
    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: deletes `cx`.
    let _ = unsafe { sift_r3_mcxt_delete(cx, &mut eb2) };
    res
}
