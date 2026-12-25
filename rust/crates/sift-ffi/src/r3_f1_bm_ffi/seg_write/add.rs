//! Per-unit batch accumulation for Format 1 segment writer (`seg_write/add.c` cutover).

use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::f1_gorder_meta::sift_cgord_leaf_text;
use crate::am_table_ffi::f1_ktab::sift_ktab_add;
use crate::am_table_ffi::f1_runs::{SiftCPaggColC, sift_crun_build};
use crate::am_table_ffi::f1_setsum::{
    sift_cset_build, sift_cset_build_filter, sift_cset_build_pres, sift_cset_keys,
};
use crate::am_table_ffi::host_helpers::{host_alloc, host_realloc, si_append};
use crate::flip2_f1::f1_limit;
use crate::flip2_f1::pagg_build::{sift_cpagg_cube, sift_cpagg_excepts, sift_cpagg_leaf_in};
use crate::flip2_f1::spool::sift_eset_init;
use crate::flip2_f1::ver::sift_cver_encode;
use crate::flip2_f1::{SiftColBatchC, bit_test};
use crate::hll_ffi::sift_hll_build_buf;
use crate::r3_f1_bm_ffi::abi::{
    RUNS_IDENT, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_PRES, SIFT_COL_FORMAT_PRESENCE,
    SIFT_CPOINT_SEG_ROWS, SIFT_CPOINT_TID_MAXOFF, SIFT_CRUN_ORD, SIFT_CSET_EXACT,
    SIFT_CSET_FILTER_PCT, SIFT_CSET_LIMIT, SIFT_CSET_PRES_PCT, SIFT_CSET_RUNS, SIFT_HLL_MAX_BYTES,
    SiftMemTrackerC, VU_FROZEN, VU_VEC, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::seg_write::groups::segw_kg_add;
use crate::r3_f1_bm_ffi::seg_write::points::segw_drop_spool;
use crate::r3_f1_bm_ffi::seg_write::{
    ColSegWriter, PAGG_ECUBE_MINOR, PointAcc, eset_add, segw_elem_point, segw_gorder_grouped,
    segw_set_rows, tid_code,
};

#[inline]
fn xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[inline]
fn track_order(a: &mut PointAcc, key: i64, tid: u64) {
    a.unordered |= a.n > 0 && (key < a.last_key || tid < a.last_tid);
    a.last_key = key;
    a.last_tid = tid;
}

#[inline]
fn grow_cap(cap: u32, need: u32) -> u32 {
    (cap + cap / 4).max(4096).max(need)
}

#[inline]
fn grow_ncap(ncap: u32, need: u32) -> u32 {
    (ncap * 2).max(1024).max(need)
}

#[inline]
unsafe fn bits_any(bits: *const u64, n: u32) -> bool {
    if bits.is_null() || n == 0 {
        return false;
    }
    let words = (n as usize) / 64;
    for w in 0..words {
        // SAFETY: `bits` covers `n` bits.
        if unsafe { *bits.add(w) } != 0 {
            return true;
        }
    }
    let rem = (n as usize) % 64;
    if rem != 0 {
        // SAFETY: final partial word is within `bits`.
        let last = unsafe { *bits.add(words) };
        return (last & ((1u64 << rem) - 1)) != 0;
    }
    false
}

unsafe fn regrow_in<T>(cx: *mut sift_abi::HostMemCtx, ptr_ref: &mut *mut T, count: usize) {
    let bytes = count * size_of::<T>();
    // SAFETY: allocates or reallocates in `cx`.
    unsafe {
        if ptr_ref.is_null() {
            *ptr_ref = host_alloc(cx, bytes, align_of::<T>(), false).cast();
        } else {
            *ptr_ref = host_realloc((*ptr_ref).cast(), bytes).cast();
        }
    }
}

unsafe fn add_spooled(a: &mut PointAcc, v: &SiftCPaggColC, rowkeys: *const u64) {
    if a.n + v.n > a.cap {
        a.cap = grow_cap(a.cap, a.n + v.n);
    }
    if !v.nulls.is_null() && a.nn + v.n > a.ncap {
        a.ncap = grow_ncap(a.ncap, a.nn + v.n);
    }
    for i in 0..v.n {
        // SAFETY: `i < v.n` and `rowkeys` has `v.n` entries.
        let rk = unsafe { *rowkeys.add(i as usize) };
        if (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
            a.bad = true;
            return;
        }
        let code = tid_code(rk);
        // SAFETY: `v.nulls` is null or covers `v.n` bits.
        if unsafe { bit_test(v.nulls, i) } {
            // SAFETY: `a.nulls` is initialized.
            unsafe { eset_add(&mut a.nulls, 0, code) };
            a.nn += 1;
            continue;
        }
        // SAFETY: `v.key` has `v.n` entries.
        let k = unsafe { *v.key.add(i as usize) };
        track_order(a, k, rk);
        // SAFETY: `a.vals` is initialized.
        unsafe { eset_add(&mut a.vals, k, code) };
        a.n += 1;
    }
}

pub(super) unsafe fn init_writer_sub_tracker(
    w: &ColSegWriter,
    name: &'static core::ffi::CStr,
) -> Result<SiftMemTrackerC, SiftError> {
    let mut mt = SiftMemTrackerC::default();
    crate::guard::host_try(|eb| {
        // SAFETY: initializes sub-tracker over `w.scxt`.
        unsafe { sift_r3_mem_init_sub(&mut mt, name.as_ptr(), w.scxt, w.tracker.budget, eb) }
    })?;
    Ok(mt)
}

unsafe fn add_points(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    cols: &[SiftCPaggColC],
) -> Result<(), SiftError> {
    // SAFETY: initializes sub-tracker over `w.scxt`.
    // SAFETY: `w.scxt` is valid.
    let mut mt = unsafe { init_writer_sub_tracker(w, c"col_writer_spool")? };

    if !w.pt.is_null() {
        // SAFETY: `w.schema` is valid.
        let ncols = unsafe { (*w.schema).ncols as usize };
        let rowkeys = b.keys;
        // SAFETY: `w.schema` is valid.
        let set_rows = unsafe { segw_set_rows(w) };
        let scxt = w.scxt;
        let pcxt = w.pcxt;

        for (c, v) in cols.iter().enumerate().take(ncols) {
            // SAFETY: `w.pt` has `ncols` entries.
            let a = unsafe { &mut *w.pt.add(c) };
            if !(a.want || a.ord) || a.bad {
                continue;
            }
            let wt = a.tids || a.ord;
            // SAFETY: `w` is valid.
            let grouped = a.ord && unsafe { segw_gorder_grouped(w, c) };
            let gv = if grouped {
                Some(&cols[(w.pagg.gorder_group - 1) as usize])
            } else {
                None
            };
            a.spool = a.ord && !a.want && gv.is_none();
            if a.spool && a.vals.cxt.is_null() {
                // SAFETY: `w.schema` is valid.
                let is_text = unsafe { sift_cgord_leaf_text((*w.schema).cols.add(c)) };
                // SAFETY: initializes spool sets in `scxt`.
                unsafe {
                    sift_eset_init(&mut a.vals, scxt, !is_text, set_rows);
                    sift_eset_init(&mut a.nulls, scxt, true, set_rows);
                }
            }
            // SAFETY: `w.inl` has `ncols` entries.
            if a.ord && unsafe { *w.inl.add(c) } {
                a.bad = true;
            }
            // SAFETY: checks overflow bits.
            if unsafe { bits_any(v.ovf, v.n) }
            // SAFETY: pointers and bounds validated by segment writer invariants.
            || gv.is_some_and(|g| unsafe { bits_any(g.ovf, g.n) })
            {
                a.bad = true;
            }
            if !v.ready
                || gv.is_some_and(|g| !g.ready)
                || a.bad
                || w.rows + u64::from(v.n) >= SIFT_CPOINT_SEG_ROWS
            {
                a.bad = true;
                // SAFETY: drops spool files if opened.
                unsafe { segw_drop_spool(a) };
                continue;
            }
            if a.spool {
                // SAFETY: appends to spool sets.
                unsafe { add_spooled(a, v, rowkeys) };
                if a.bad {
                    // SAFETY: drops spool files.
                    unsafe { segw_drop_spool(a) };
                }
                continue;
            }
            // SAFETY: `w` is valid.
            let is_elem = unsafe { segw_elem_point(w, c) };
            if a.n + v.n > a.cap {
                a.cap = grow_cap(a.cap, a.n + v.n);
                let cap = a.cap as usize;
                // SAFETY: grows point arrays in `pcxt`.
                unsafe {
                    regrow_in(pcxt, &mut a.key, cap);
                    if (a.want && !a.tids) || is_elem {
                        regrow_in(pcxt, &mut a.row, cap);
                    }
                    if wt {
                        regrow_in(pcxt, &mut a.tid, cap);
                    }
                }
            }
            if a.ord && !v.nulls.is_null() && a.nn + v.n > a.ncap {
                a.ncap = grow_ncap(a.ncap, a.nn + v.n);
                let ncap = a.ncap as usize;
                // SAFETY: grows null TID/group arrays in `pcxt`.
                unsafe {
                    regrow_in(pcxt, &mut a.ntid, ncap);
                    if gv.is_some() {
                        regrow_in(pcxt, &mut a.ngk, ncap);
                        regrow_in(pcxt, &mut a.ngok, ncap);
                    }
                }
            }
            if gv.is_some() && a.n + v.n > a.gcap {
                a.gcap = a.cap;
                let gcap = a.gcap as usize;
                // SAFETY: grows group arrays in `pcxt`.
                unsafe {
                    regrow_in(pcxt, &mut a.gk, gcap);
                    regrow_in(pcxt, &mut a.gok, gcap);
                }
            }
            if is_elem {
                // SAFETY: parent column has `eoff[b.nrows + 1]`.
                let parent = unsafe { (*(*w.schema).cols.add(c)).parent as usize };
                // SAFETY: pointers and bounds validated by segment writer invariants.
                let eoff = unsafe { (*b.col.add(parent)).eoff };
                for r in 0..b.nrows {
                    // SAFETY: `r + 1 <= b.nrows`.
                    let (j0, j1) = unsafe { (*eoff.add(r as usize), *eoff.add(r as usize + 1)) };
                    for j in j0..j1 {
                        // SAFETY: `j < v.n`.
                        if unsafe { bit_test(v.nulls, j) } {
                            continue;
                        }
                        // SAFETY: `a.n < a.cap`.
                        unsafe {
                            *a.key.add(a.n as usize) = *v.key.add(j as usize);
                            *a.row.add(a.n as usize) = (w.rows as u32) + r;
                        }
                        a.n += 1;
                    }
                }
                continue;
            }
            for i in 0..v.n {
                // SAFETY: `i < v.n`.
                let rk = if wt {
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    unsafe { *rowkeys.add(i as usize) }
                } else {
                    0
                };
                if wt && (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                    a.bad = true;
                    break;
                }
                // SAFETY: `v.nulls` is null or covers `v.n` bits.
                if unsafe { bit_test(v.nulls, i) } {
                    if a.ord {
                        if let Some(g) = gv {
                            // SAFETY: `g.nulls` and `g.key` cover `v.n`.
                            let gnull = unsafe { bit_test(g.nulls, i) };
                            // SAFETY: pointers and bounds validated by segment writer invariants.
                            unsafe {
                                *a.ngok.add(a.nn as usize) = u8::from(!gnull);
                                *a.ngk.add(a.nn as usize) =
                                    if gnull { 0 } else { *g.key.add(i as usize) };
                            }
                        }
                        // SAFETY: `a.nn < a.ncap`.
                        unsafe { *a.ntid.add(a.nn as usize) = rk };
                        a.nn += 1;
                    }
                    continue;
                }
                if let Some(g) = gv {
                    // SAFETY: `g.nulls` and `g.key` cover `v.n`.
                    let gnull = unsafe { bit_test(g.nulls, i) };
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    unsafe {
                        *a.gok.add(a.n as usize) = u8::from(!gnull);
                        *a.gk.add(a.n as usize) = if gnull { 0 } else { *g.key.add(i as usize) };
                    }
                }
                // SAFETY: `v.key` has `v.n` entries.
                let k = unsafe { *v.key.add(i as usize) };
                if a.ord {
                    track_order(a, k, rk);
                }
                // SAFETY: `a.n < a.cap`.
                unsafe {
                    *a.key.add(a.n as usize) = k;
                    if wt {
                        *a.tid.add(a.n as usize) = rk;
                    }
                    if !a.row.is_null() {
                        *a.row.add(a.n as usize) = (w.rows as u32) + i;
                    }
                }
                a.n += 1;
            }
        }
    }
    crate::guard::host_try(|eb| {
        // SAFETY: checks spool budget.
        unsafe { sift_r3_mem_assert_within(&mut mt, eb) }
    })?;
    Ok(())
}

unsafe fn add_sets(w: &mut ColSegWriter, cols: &[SiftCPaggColC], unit_bytes: usize) {
    if w.set.is_null() {
        return;
    }
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
    let mut left = (unit_bytes / 100) * pres_pct;
    let mut keys: Vec<i64> = Vec::new();
    let mut filter: Vec<bool> = Vec::new();
    let nsb = w.nsb as usize;

    for (c, col) in cols.iter().enumerate().take(ncols) {
        // SAFETY: `w.set` has `ncols` entries.
        let a = unsafe { &mut *w.set.add(c) };
        if a.blobs.data.is_null() {
            continue;
        }
        let had = a.blobs.len as usize;
        // SAFETY: `nsb < w.capsb`.
        unsafe { *a.off.add(nsb) = had as u64 };
        if col.ready && col.n > 1 {
            // SAFETY: `sift_cset_build_pres` is a Rust FFI helper.
            if w.pagg.pres[c]
                // SAFETY: pointers and bounds validated by segment writer invariants.
                && unsafe {
                    sift_cset_build_pres(col, left, (&mut a.blobs as *mut StringInfoDataC).cast())
                }
            {
                let added = (a.blobs.len as usize) - had;
                left -= added;
                a.any = true;
                w.anysets = true;
                w.anypres = true;
                a.kinds |= SETS_PRES;
                // SAFETY: `had < a.blobs.len`.
                if unsafe { *a.blobs.data.cast::<u8>().add(had) } == SIFT_CSET_RUNS {
                    w.anyrunl = true;
                }
            } else if w.pagg.pres[c] && w.pagg.keyauto {
                if filter.is_empty() {
                    filter.resize(ncols, false);
                }
                filter[c] = true;
            } else if w.pagg.set[c] && !w.pagg.keyauto {
                if keys.len() < col.n as usize {
                    keys.resize(col.n as usize, 0);
                }
                // SAFETY: `keys` has `col.n` slots.
                let nd = unsafe { sift_cset_keys(col, keys.as_mut_ptr()) };
                let lim = f1_limit(c"set_keys", SIFT_CSET_LIMIT) as u32;
                // SAFETY: `sift_cset_build` is a Rust FFI helper.
                if unsafe {
                    sift_cset_build(
                        keys.as_ptr(),
                        nd,
                        lim,
                        (&mut a.blobs as *mut StringInfoDataC).cast(),
                    )
                } {
                    a.any = true;
                    w.anysets = true;
                    // SAFETY: `had < a.blobs.len`.
                    let tag = unsafe { *a.blobs.data.cast::<u8>().add(had) };
                    a.kinds |= if tag == SIFT_CSET_EXACT {
                        SETS_EXACT
                    } else {
                        SETS_BLOOM
                    };
                }
            }
        }
        // SAFETY: `nsb + 1 <= w.capsb`.
        unsafe { *a.off.add(nsb + 1) = a.blobs.len as u64 };
    }
    left += (unit_bytes / 100) * SIFT_CSET_FILTER_PCT.saturating_sub(pres_pct);
    for (c, col) in cols.iter().enumerate().take(ncols) {
        if filter.get(c).copied() != Some(true) {
            continue;
        }
        // SAFETY: `w.set` has `ncols` entries.
        let a = unsafe { &mut *w.set.add(c) };
        let had = a.blobs.len as usize;
        if keys.len() < col.n as usize {
            keys.resize(col.n as usize, 0);
        }
        // SAFETY: `keys` has `col.n` slots.
        let nd = unsafe { sift_cset_keys(col, keys.as_mut_ptr()) };
        // SAFETY: `sift_cset_build_filter` is a Rust FFI helper.
        if unsafe {
            sift_cset_build_filter(
                keys.as_ptr(),
                nd,
                left,
                (&mut a.blobs as *mut StringInfoDataC).cast(),
            )
        } {
            left -= (a.blobs.len as usize) - had;
            a.any = true;
            w.anysets = true;
            a.kinds |= SETS_BLOOM;
            // SAFETY: `nsb + 1 <= w.capsb`.
            unsafe { *a.off.add(nsb + 1) = a.blobs.len as u64 };
        }
    }
}

unsafe fn add_runs(
    w: &mut ColSegWriter,
    cols: &[SiftCPaggColC],
    addr: *const u64,
    unit_bytes: usize,
) {
    if w.run.is_null() {
        return;
    }
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
    let mut left = (unit_bytes / 100) * pres_pct;
    let nsb = w.nsb as usize;
    let heads = !w.keyed && w.setting >= SIFT_COL_FORMAT_PRESENCE;

    for (c, col) in cols.iter().enumerate().take(ncols) {
        // SAFETY: `w.run` has `ncols` entries.
        let a = unsafe { &mut *w.run.add(c) };
        if a.blobs.data.is_null() {
            continue;
        }
        let had = a.blobs.len as usize;
        // SAFETY: `nsb < w.capsb`.
        unsafe { *a.off.add(nsb) = had as u64 };
        // SAFETY: `sift_crun_build` is a Rust FFI helper.
        if unsafe {
            sift_crun_build(
                (*w.schema).cols.add(c),
                col,
                addr,
                heads,
                (&mut a.blobs as *mut StringInfoDataC).cast(),
            )
        } {
            let len = (a.blobs.len as usize) - had;
            if w.pagg.table && len > left {
                a.blobs.len = had as i32;
            } else {
                left -= len.min(left);
                a.any = true;
                w.anyruns = true;
                // SAFETY: `had + 2 < a.blobs.len`.
                let base = unsafe { a.blobs.data.cast::<u8>().add(had) };
                // SAFETY: pointers and bounds validated by segment writer invariants.
                w.anyheads |= unsafe { *base.add(2) } != 0;
                // SAFETY: pointers and bounds validated by segment writer invariants.
                a.kinds |= if unsafe { *base } == SIFT_CRUN_ORD {
                    RUNS_ORD
                } else {
                    RUNS_IDENT
                };
            }
        }
        // SAFETY: `nsb + 1 <= w.capsb`.
        unsafe { *a.off.add(nsb + 1) = a.blobs.len as u64 };
    }
}

unsafe fn add_hll(w: &mut ColSegWriter, cols: &[SiftCPaggColC]) {
    if w.hll.is_null() {
        return;
    }
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let nsb = w.nsb as usize;
    let mut tmp = vec![0u8; SIFT_HLL_MAX_BYTES];

    for (c, col) in cols.iter().enumerate().take(ncols) {
        // SAFETY: `w.hll` has `ncols` entries.
        let a = unsafe { &mut *w.hll.add(c) };
        if a.blobs.data.is_null() {
            continue;
        }
        let had = a.blobs.len as usize;
        // SAFETY: `nsb < w.capsb`.
        unsafe { *a.off.add(nsb) = had as u64 };
        // SAFETY: `w.dict[c]` is null or valid `SiftCDictC` whose head layout matches `SiftCDictHead`.
        let n = unsafe {
            sift_hll_build_buf(
                (*w.schema).cols.add(c).cast(),
                (col as *const SiftCPaggColC).cast(),
                (*w.dict.add(c)).cast(),
                tmp.as_mut_ptr(),
                SIFT_HLL_MAX_BYTES as u32,
            )
        };
        if n > 0 {
            // SAFETY: appends `tmp[..n]` to `a.blobs`.
            unsafe {
                let _ = si_append(
                    (&mut a.blobs as *mut StringInfoDataC).cast(),
                    &tmp[..(n as usize)],
                );
            }
            a.any = true;
            w.anyhll = true;
            a.kinds |= u32::from(tmp[0]);
        }
        // SAFETY: `nsb + 1 <= w.capsb`.
        unsafe { *a.off.add(nsb + 1) = a.blobs.len as u64 };
    }
}

unsafe fn add_excepts(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    cols: &[SiftCPaggColC],
    cubeat: usize,
    ecubeat: usize,
) {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let nsb = w.nsb as usize;
    let mut eoff = vec![ptr::null::<u32>(); ncols];
    // SAFETY: `nsb < w.capsb`.
    unsafe {
        *w.xcubeoff.add(nsb) = w.xcube.len as u64;
        *w.xecubeoff.add(nsb) = w.xecube.len as u64;
    }
    for (c, slot) in eoff.iter_mut().enumerate().take(ncols) {
        // SAFETY: `c < ncols`.
        let parent = unsafe { (*(*w.schema).cols.add(c)).parent };
        if parent >= 0 {
            // SAFETY: `parent < ncols`.
            *slot = unsafe { (*b.col.add(parent as usize)).eoff };
        }
    }
    if w.excepts {
        // SAFETY: `sift_cpagg_excepts` is a Rust FFI helper.
        let got = unsafe {
            sift_cpagg_excepts(
                w.schema,
                &w.pagg,
                cols.as_ptr(),
                eoff.as_ptr(),
                b.nrows,
                -1,
                w.cube.data.cast::<u8>().add(cubeat),
                ((w.cube.len as usize) - cubeat) as u32,
                w.ecube.data.cast::<u8>().add(ecubeat),
                ((w.ecube.len as usize) - ecubeat) as u32,
                (&mut w.xcube as *mut StringInfoDataC).cast(),
                (&mut w.xecube as *mut StringInfoDataC).cast(),
            )
        };
        if got {
            w.anyexc = true;
        }
    }
    // SAFETY: `nsb + 1 <= w.capsb`.
    unsafe {
        *w.xcubeoff.add(nsb + 1) = w.xcube.len as u64;
        *w.xecubeoff.add(nsb + 1) = w.xecube.len as u64;
    }
}

pub(crate) unsafe fn segw_add_preagg(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    unit_bytes: usize,
) -> Result<(), SiftError> {
    // SAFETY: `w.schema` is valid.
    let ncols = unsafe { (*w.schema).ncols as usize };
    let nsb = w.nsb as usize;
    let mut dim = vec![false; ncols];
    for d in 0..(w.pagg.ndims as usize) {
        dim[w.pagg.dim[d].leaf as usize] = true;
    }
    for r in 0..(w.pagg.nrollups as usize) {
        for d in 0..(w.pagg.rollup[r].ndims as usize) {
            dim[w.pagg.rollup[r].dim[d] as usize] = true;
        }
    }
    let mut tk: Vec<Vec<i64>> = (0..ncols).map(|_| Vec::new()).collect();
    let mut cols: Vec<SiftCPaggColC> = Vec::with_capacity(ncols);
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let v = unsafe { &*b.col.add(c) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let def = unsafe { &*(*w.schema).cols.add(c) };
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let is_inl = unsafe { *w.inl.add(c) };
        let mut col = SiftCPaggColC {
            key: v.key,
            nulls: v.nulls,
            ovf: v.ovf,
            n: v.n,
            ready: def.store != SIFT_COLS_VAR && !is_inl,
            ranged: false,
            lo: 0,
            hi: 0,
        };
        let need_remap = def.store == SIFT_COLS_STR
            && !is_inl
            && (dim[c]
                // SAFETY: pointers and bounds validated by segment writer invariants.
                || (!w.set.is_null() && unsafe { !(*w.set.add(c)).blobs.data.is_null() })
                // SAFETY: pointers and bounds validated by segment writer invariants.
                || (!w.hll.is_null() && unsafe { !(*w.hll.add(c)).blobs.data.is_null() })
                || (!w.pt.is_null()
                    // SAFETY: pointers and bounds validated by segment writer invariants.
                    && unsafe { (*w.pt.add(c)).want || (*w.pt.add(c)).ord }));
        if need_remap {
            let mut remapped = vec![0i64; (v.n as usize).max(1)];
            // SAFETY: `w.dictmap[c]` is valid for non-inline STR leaves.
            let dmap = unsafe { *w.dictmap.add(c) };
            for i in 0..v.n {
                // SAFETY: `v.nulls` and `v.key` cover `v.n`.
                remapped[i as usize] = if unsafe { bit_test(v.nulls, i) } {
                    0
                } else {
                    // SAFETY: batch code is valid in `dmap`.
                    i64::from(unsafe { *dmap.add((*v.key.add(i as usize)) as usize) })
                };
            }
            col.key = remapped.as_ptr();
            tk[c] = remapped;
        }
        if def.store == SIFT_COLS_INT {
            // SAFETY: `nsb * ncols + c` is valid in `w.zones` and `w.lagg`.
            let z = unsafe { &*w.zones.add(nsb * ncols + c) };
            col.ranged = z.nvals > z.nnull;
            col.lo = z.min;
            col.hi = z.max;
            // SAFETY: `sift_cpagg_leaf_in` is a Rust FFI helper.
            unsafe {
                sift_cpagg_leaf_in(&col, z.min, z.max, w.lagg.add(nsb * ncols + c));
            }
        }
        cols.push(col);
    }

    let cubeat = w.cube.len as usize;
    let ecubeat = w.ecube.len as usize;
    // SAFETY: `nsb < w.capsb`.
    unsafe {
        *w.cubeoff.add(nsb) = cubeat as u64;
        *w.ecubeoff.add(nsb) = ecubeat as u64;
    }
    let scaled_bytes = if w.keyed && b.nrows < w.aim_rows {
        ((unit_bytes as u64) * u64::from(w.aim_rows) / u64::from(b.nrows)) as usize
    } else {
        unit_bytes
    };
    let ecube_ptr = if w.format >= PAGG_ECUBE_MINOR {
        (&mut w.ecube as *mut StringInfoDataC).cast()
    } else {
        ptr::null_mut()
    };
    // SAFETY: `sift_cpagg_cube` is a Rust FFI helper.
    unsafe {
        sift_cpagg_cube(
            w.schema,
            &w.pagg,
            cols.as_ptr(),
            b.nrows,
            scaled_bytes,
            (&mut w.cube as *mut StringInfoDataC).cast(),
            ecube_ptr,
        );
        *w.cubeoff.add(nsb + 1) = w.cube.len as u64;
        *w.ecubeoff.add(nsb + 1) = w.ecube.len as u64;
    }
    w.anymeaslen |= w.pagg.measlen && (w.ecube.len as usize) > ecubeat;
    // SAFETY: delegates to per-section accumulators.
    unsafe {
        add_excepts(w, b, &cols, cubeat, ecubeat);
        add_sets(w, &cols, unit_bytes);
        add_runs(w, &cols, b.keys, unit_bytes);
        add_hll(w, &cols);
        if !w.kt.is_null() {
            sift_ktab_add(w.kt, cols.as_ptr(), b.nrows);
        }
        add_points(w, b, &cols)?;
        segw_kg_add(w, &cols, b.nrows)?;
    }
    drop(tk);
    Ok(())
}

pub(crate) unsafe fn segw_add_vers(w: &mut ColSegWriter, b: &SiftColBatchC) {
    if !b.hasver {
        return;
    }
    // SAFETY: `w.nsb < w.capsb`.
    let vu = unsafe { &mut *w.vunit.add(w.nsb as usize) };
    let mut first = true;
    for i in 0..(b.nrows as usize) {
        // SAFETY: `b.xmin` and `b.cmin` cover `b.nrows`.
        let x = unsafe { *b.xmin.add(i) };
        if x == 0 {
            vu.flags |= VU_FROZEN;
            continue;
        }
        if first || xid_precedes(x, vu.xmin_lo) {
            vu.xmin_lo = x;
        }
        if first || xid_precedes(vu.xmin_hi, x) {
            vu.xmin_hi = x;
        }
        // SAFETY: pointers and bounds validated by segment writer invariants.
        let cm = unsafe { *b.cmin.add(i) };
        if cm > vu.cmin_hi {
            vu.cmin_hi = cm;
        }
        first = false;
    }
    if first {
        return;
    }
    vu.flags |= VU_VEC;
    vu.off = w.vblob.len as u64;
    // SAFETY: `sift_cver_encode` is a Rust FFI helper.
    unsafe {
        sift_cver_encode(
            b.xmin,
            b.nrows,
            (&mut w.vblob as *mut StringInfoDataC).cast(),
        );
        vu.xlen = ((w.vblob.len as u64) - vu.off) as u32;
        sift_cver_encode(
            b.cmin,
            b.nrows,
            (&mut w.vblob as *mut StringInfoDataC).cast(),
        );
        vu.clen = ((w.vblob.len as u64) - vu.off - u64::from(vu.xlen)) as u32;
    }
    if !w.anyver || xid_precedes(vu.xmin_lo, w.vmin) {
        w.vmin = vu.xmin_lo;
    }
    if !w.anyver || xid_precedes(w.vmax, vu.xmin_hi) {
        w.vmax = vu.xmin_hi;
    }
    w.anyver = true;
}
