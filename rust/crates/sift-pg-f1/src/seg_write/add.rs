//! Per-unit batch accumulation for Format 1 segment writer (`seg_write/add.c` cutover).

use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::abi::bm::{
    RUNS_IDENT, RUNS_ORD, SETS_BLOOM, SETS_EXACT, SETS_PRES, SIFT_COL_FORMAT_PRESENCE,
    SIFT_CPOINT_SEG_ROWS, SIFT_CPOINT_TID_MAXOFF, SIFT_CRUN_ORD, SIFT_CSET_EXACT,
    SIFT_CSET_FILTER_PCT, SIFT_CSET_LIMIT, SIFT_CSET_PRES_PCT, SIFT_CSET_RUNS, SIFT_HLL_MAX_BYTES,
    SiftMemTrackerC, VU_FROZEN, VU_VEC, sift_r3_mem_init_sub,
};
use crate::core::spool::sift_eset_init;
use crate::core::ver::sift_cver_encode;
use crate::core::{SiftColBatchC, bit_test, f1_limit};
use crate::pagg::build::{sift_cpagg_cube, sift_cpagg_excepts, sift_cpagg_leaf_in};
use crate::seg_write::groups::segw_kg_add;
use crate::seg_write::points::segw_drop_spool;
use crate::seg_write::{
    ColSegWriter, PAGG_ECUBE_MINOR, PointAcc, eset_add, segw_elem_point, segw_gorder_grouped,
    segw_set_rows, tid_code,
};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR};
use crate::table::col::gorder::meta::sift_cgord_leaf_text;
use crate::table::col::ktab::sift_ktab_add;
use crate::table::col::runs::{SiftCPaggColC, sift_crun_build};
use crate::table::col::setsum::{
    sift_cset_build, sift_cset_build_filter, sift_cset_build_pres, sift_cset_keys,
};
use crate::table::host_helpers::{host_alloc, host_realloc, si_append};
use sift_pg_core::sys::hll::sift_hll_build_buf;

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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if a.n + v.n > a.cap {
            a.cap = grow_cap(a.cap, a.n + v.n);
        }
        if !v.nulls.is_null() && a.nn + v.n > a.ncap {
            a.ncap = grow_ncap(a.ncap, a.nn + v.n);
        }
        for i in 0..v.n {
            let rk = *rowkeys.add(i as usize);
            if (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                a.bad = true;
                return;
            }
            let code = tid_code(rk);
            if bit_test(v.nulls, i) {
                eset_add(&mut a.nulls, 0, code);
                a.nn += 1;
                continue;
            }
            let k = *v.key.add(i as usize);
            track_order(a, k, rk);
            eset_add(&mut a.vals, k, code);
            a.n += 1;
        }
    }
}

pub(super) fn init_writer_sub_tracker(
    w: &ColSegWriter,
    name: &'static core::ffi::CStr,
) -> Result<SiftMemTrackerC, SiftError> {
    sift_pg_base::guard::host_out(SiftMemTrackerC::default(), |output, eb| {
        // SAFETY: initializes sub-tracker over `w.scxt`.
        unsafe { sift_r3_mem_init_sub(output, name.as_ptr(), w.scxt, w.tracker.budget, eb) }
    })
}

fn add_points(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    cols: &[SiftCPaggColC],
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut mt = init_writer_sub_tracker(w, c"col_writer_spool")?;

        if !w.pt.is_null() {
            let ncols = (*w.schema).ncols as usize;
            let rowkeys = b.keys;
            let set_rows = segw_set_rows(w);
            let scxt = w.scxt;
            let pcxt = w.pcxt;

            for (c, v) in cols.iter().enumerate().take(ncols) {
                let a = &mut *w.pt.add(c);
                if !(a.want || a.ord) || a.bad {
                    continue;
                }
                let wt = a.tids || a.ord;
                let grouped = a.ord && segw_gorder_grouped(w, c);
                let gv = if grouped {
                    Some(&cols[(w.pagg.gorder_group - 1) as usize])
                } else {
                    None
                };
                a.spool = a.ord && !a.want && gv.is_none();
                if a.spool && a.vals.cxt.is_null() {
                    let is_text = sift_cgord_leaf_text((*w.schema).cols.add(c));

                    sift_eset_init(&mut a.vals, scxt, !is_text, set_rows);
                    sift_eset_init(&mut a.nulls, scxt, true, set_rows);
                }
                if a.ord && *w.inl.add(c) {
                    a.bad = true;
                }
                if bits_any(v.ovf, v.n) || gv.is_some_and(|g| bits_any(g.ovf, g.n)) {
                    a.bad = true;
                }
                if !v.ready
                    || gv.is_some_and(|g| !g.ready)
                    || a.bad
                    || w.rows + u64::from(v.n) >= SIFT_CPOINT_SEG_ROWS
                {
                    a.bad = true;
                    segw_drop_spool(a);
                    continue;
                }
                if a.spool {
                    add_spooled(a, v, rowkeys);
                    if a.bad {
                        segw_drop_spool(a);
                    }
                    continue;
                }
                let is_elem = segw_elem_point(w, c);
                if a.n + v.n > a.cap {
                    a.cap = grow_cap(a.cap, a.n + v.n);
                    let cap = a.cap as usize;

                    regrow_in(pcxt, &mut a.key, cap);
                    if (a.want && !a.tids) || is_elem {
                        regrow_in(pcxt, &mut a.row, cap);
                    }
                    if wt {
                        regrow_in(pcxt, &mut a.tid, cap);
                    }
                }
                if a.ord && !v.nulls.is_null() && a.nn + v.n > a.ncap {
                    a.ncap = grow_ncap(a.ncap, a.nn + v.n);
                    let ncap = a.ncap as usize;

                    regrow_in(pcxt, &mut a.ntid, ncap);
                    if gv.is_some() {
                        regrow_in(pcxt, &mut a.ngk, ncap);
                        regrow_in(pcxt, &mut a.ngok, ncap);
                    }
                }
                if gv.is_some() && a.n + v.n > a.gcap {
                    a.gcap = a.cap;
                    let gcap = a.gcap as usize;

                    regrow_in(pcxt, &mut a.gk, gcap);
                    regrow_in(pcxt, &mut a.gok, gcap);
                }
                if is_elem {
                    let parent = (*(*w.schema).cols.add(c)).parent as usize;
                    let eoff = (*b.col.add(parent)).eoff;
                    for r in 0..b.nrows {
                        let (j0, j1) = (*eoff.add(r as usize), *eoff.add(r as usize + 1));
                        for j in j0..j1 {
                            if bit_test(v.nulls, j) {
                                continue;
                            }

                            *a.key.add(a.n as usize) = *v.key.add(j as usize);
                            *a.row.add(a.n as usize) = (w.rows as u32) + r;

                            a.n += 1;
                        }
                    }
                    continue;
                }
                for i in 0..v.n {
                    let rk = if wt { *rowkeys.add(i as usize) } else { 0 };
                    if wt && (rk & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF {
                        a.bad = true;
                        break;
                    }
                    if bit_test(v.nulls, i) {
                        if a.ord {
                            if let Some(g) = gv {
                                let gnull = bit_test(g.nulls, i);

                                *a.ngok.add(a.nn as usize) = u8::from(!gnull);
                                *a.ngk.add(a.nn as usize) =
                                    if gnull { 0 } else { *g.key.add(i as usize) };
                            }
                            *a.ntid.add(a.nn as usize) = rk;
                            a.nn += 1;
                        }
                        continue;
                    }
                    if let Some(g) = gv {
                        let gnull = bit_test(g.nulls, i);

                        *a.gok.add(a.n as usize) = u8::from(!gnull);
                        *a.gk.add(a.n as usize) = if gnull { 0 } else { *g.key.add(i as usize) };
                    }
                    let k = *v.key.add(i as usize);
                    if a.ord {
                        track_order(a, k, rk);
                    }

                    *a.key.add(a.n as usize) = k;
                    if wt {
                        *a.tid.add(a.n as usize) = rk;
                    }
                    if !a.row.is_null() {
                        *a.row.add(a.n as usize) = (w.rows as u32) + i;
                    }

                    a.n += 1;
                }
            }
        }
        crate::leaf::segment_callbacks::mem_assert_within(&mut mt)?;
        Ok(())
    }
}

fn add_sets(w: &mut ColSegWriter, cols: &[SiftCPaggColC], unit_bytes: usize) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if w.set.is_null() {
            return;
        }
        let ncols = (*w.schema).ncols as usize;
        let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
        let mut left = (unit_bytes / 100) * pres_pct;
        let mut keys: Vec<i64> = Vec::new();
        let mut filter: Vec<bool> = Vec::new();
        let nsb = w.nsb as usize;

        for (c, col) in cols.iter().enumerate().take(ncols) {
            let a = &mut *w.set.add(c);
            if a.blobs.data.is_null() {
                continue;
            }
            let had = a.blobs.len as usize;
            *a.off.add(nsb) = had as u64;
            if col.ready && col.n > 1 {
                if w.pagg.pres[c] && sift_cset_build_pres(col, left, (&raw mut a.blobs).cast()) {
                    let added = (a.blobs.len as usize) - had;
                    left -= added;
                    a.any = true;
                    w.anysets = true;
                    w.anypres = true;
                    a.kinds |= SETS_PRES;
                    if *a.blobs.data.cast::<u8>().add(had) == SIFT_CSET_RUNS {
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
                    let nd = sift_cset_keys(col, keys.as_mut_ptr());
                    let lim = f1_limit(c"set_keys", SIFT_CSET_LIMIT) as u32;
                    if sift_cset_build(keys.as_ptr(), nd, lim, (&raw mut a.blobs).cast()) {
                        a.any = true;
                        w.anysets = true;
                        let tag = *a.blobs.data.cast::<u8>().add(had);
                        a.kinds |= if tag == SIFT_CSET_EXACT {
                            SETS_EXACT
                        } else {
                            SETS_BLOOM
                        };
                    }
                }
            }
            *a.off.add(nsb + 1) = a.blobs.len as u64;
        }
        left += (unit_bytes / 100) * SIFT_CSET_FILTER_PCT.saturating_sub(pres_pct);
        for (c, col) in cols.iter().enumerate().take(ncols) {
            if filter.get(c).copied() != Some(true) {
                continue;
            }
            let a = &mut *w.set.add(c);
            let had = a.blobs.len as usize;
            if keys.len() < col.n as usize {
                keys.resize(col.n as usize, 0);
            }
            let nd = sift_cset_keys(col, keys.as_mut_ptr());
            if sift_cset_build_filter(keys.as_ptr(), nd, left, (&raw mut a.blobs).cast()) {
                left -= (a.blobs.len as usize) - had;
                a.any = true;
                w.anysets = true;
                a.kinds |= SETS_BLOOM;
                *a.off.add(nsb + 1) = a.blobs.len as u64;
            }
        }
    }
}

unsafe fn add_runs(
    w: &mut ColSegWriter,
    cols: &[SiftCPaggColC],
    addr: *const u64,
    unit_bytes: usize,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if w.run.is_null() {
            return;
        }
        let ncols = (*w.schema).ncols as usize;
        let pres_pct = f1_limit(c"presence_pct", SIFT_CSET_PRES_PCT).max(0) as usize;
        let mut left = (unit_bytes / 100) * pres_pct;
        let nsb = w.nsb as usize;
        let heads = !w.keyed && w.setting >= SIFT_COL_FORMAT_PRESENCE as u8;

        for (c, col) in cols.iter().enumerate().take(ncols) {
            let a = &mut *w.run.add(c);
            if a.blobs.data.is_null() {
                continue;
            }
            let had = a.blobs.len as usize;
            *a.off.add(nsb) = had as u64;
            if sift_crun_build(
                (*w.schema).cols.add(c),
                col,
                addr,
                heads,
                (&raw mut a.blobs).cast(),
            ) {
                let len = (a.blobs.len as usize) - had;
                if w.pagg.table && len > left {
                    a.blobs.len = had as i32;
                } else {
                    left -= len.min(left);
                    a.any = true;
                    w.anyruns = true;
                    let base = a.blobs.data.cast::<u8>().add(had);
                    w.anyheads |= *base.add(2) != 0;
                    a.kinds |= if *base == SIFT_CRUN_ORD {
                        RUNS_ORD
                    } else {
                        RUNS_IDENT
                    };
                }
            }
            *a.off.add(nsb + 1) = a.blobs.len as u64;
        }
    }
}

fn add_hll(w: &mut ColSegWriter, cols: &[SiftCPaggColC]) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if w.hll.is_null() {
            return;
        }
        let ncols = (*w.schema).ncols as usize;
        let nsb = w.nsb as usize;
        let mut tmp = vec![0u8; SIFT_HLL_MAX_BYTES];

        for (c, col) in cols.iter().enumerate().take(ncols) {
            let a = &mut *w.hll.add(c);
            if a.blobs.data.is_null() {
                continue;
            }
            let had = a.blobs.len as usize;
            *a.off.add(nsb) = had as u64;
            let n = sift_hll_build_buf(
                (*w.schema).cols.add(c),
                (col as *const SiftCPaggColC).cast(),
                (*w.dict.add(c)).cast(),
                tmp.as_mut_ptr(),
                SIFT_HLL_MAX_BYTES as u32,
            );
            if n > 0 {
                let _ = si_append((&raw mut a.blobs).cast(), &tmp[..(n as usize)]);

                a.any = true;
                w.anyhll = true;
                a.kinds |= u32::from(tmp[0]);
            }
            *a.off.add(nsb + 1) = a.blobs.len as u64;
        }
    }
}

fn add_excepts(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    cols: &[SiftCPaggColC],
    cubeat: usize,
    ecubeat: usize,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ncols = (*w.schema).ncols as usize;
        let nsb = w.nsb as usize;
        let mut eoff = vec![ptr::null::<u32>(); ncols];

        *w.xcubeoff.add(nsb) = w.xcube.len as u64;
        *w.xecubeoff.add(nsb) = w.xecube.len as u64;

        for (c, slot) in eoff.iter_mut().enumerate().take(ncols) {
            let parent = (*(*w.schema).cols.add(c)).parent;
            if parent >= 0 {
                *slot = (*b.col.add(parent as usize)).eoff;
            }
        }
        if w.excepts {
            let got = sift_cpagg_excepts(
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
                (&raw mut w.xcube).cast(),
                (&raw mut w.xecube).cast(),
            );
            if got {
                w.anyexc = true;
            }
        }

        *w.xcubeoff.add(nsb + 1) = w.xcube.len as u64;
        *w.xecubeoff.add(nsb + 1) = w.xecube.len as u64;
    }
}

pub(crate) fn segw_add_preagg(
    w: &mut ColSegWriter,
    b: &SiftColBatchC,
    unit_bytes: usize,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ncols = (*w.schema).ncols as usize;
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
        for (c, v) in sift_pg_base::guard::opt_slice(b.col, ncols)
            .iter()
            .enumerate()
        {
            let (def, is_inl) = (&*(*w.schema).cols.add(c), *w.inl.add(c));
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
                    || (!w.set.is_null() && !(*w.set.add(c)).blobs.data.is_null())
                    || (!w.hll.is_null() && !(*w.hll.add(c)).blobs.data.is_null())
                    || (!w.pt.is_null() && ((*w.pt.add(c)).want || (*w.pt.add(c)).ord)));
            if need_remap {
                let mut remapped = vec![0i64; (v.n as usize).max(1)];
                let dmap = *w.dictmap.add(c);
                for i in 0..v.n {
                    remapped[i as usize] = if bit_test(v.nulls, i) {
                        0
                    } else {
                        i64::from(*dmap.add((*v.key.add(i as usize)) as usize))
                    };
                }
                col.key = remapped.as_ptr();
                tk[c] = remapped;
            }
            if def.store == SIFT_COLS_INT {
                let z = &*w.zones.add(nsb * ncols + c);
                col.ranged = z.nvals > z.nnull;
                col.lo = z.min;
                col.hi = z.max;

                sift_cpagg_leaf_in(&col, z.min, z.max, w.lagg.add(nsb * ncols + c));
            }
            cols.push(col);
        }

        let cubeat = w.cube.len as usize;
        let ecubeat = w.ecube.len as usize;

        *w.cubeoff.add(nsb) = cubeat as u64;
        *w.ecubeoff.add(nsb) = ecubeat as u64;

        let scaled_bytes = if w.keyed && b.nrows < w.aim_rows {
            ((unit_bytes as u64) * u64::from(w.aim_rows) / u64::from(b.nrows)) as usize
        } else {
            unit_bytes
        };
        let ecube_ptr = if w.format >= PAGG_ECUBE_MINOR as u8 {
            (&raw mut w.ecube).cast()
        } else {
            ptr::null_mut()
        };

        sift_cpagg_cube(
            w.schema,
            &w.pagg,
            cols.as_ptr(),
            b.nrows,
            scaled_bytes,
            (&raw mut w.cube).cast(),
            ecube_ptr,
        );
        *w.cubeoff.add(nsb + 1) = w.cube.len as u64;
        *w.ecubeoff.add(nsb + 1) = w.ecube.len as u64;

        w.anymeaslen |= w.pagg.measlen && (w.ecube.len as usize) > ecubeat;

        add_excepts(w, b, &cols, cubeat, ecubeat);
        add_sets(w, &cols, unit_bytes);
        add_runs(w, &cols, b.keys, unit_bytes);
        add_hll(w, &cols);
        if !w.kt.is_null() {
            sift_ktab_add(w.kt, cols.as_ptr(), b.nrows);
        }
        add_points(w, b, &cols)?;
        segw_kg_add(w, &cols, b.nrows)?;

        drop(tk);
        Ok(())
    }
}

pub(crate) fn segw_add_vers(w: &mut ColSegWriter, b: &SiftColBatchC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !b.hasver {
            return;
        }
        let vu = &mut *w.vunit.add(w.nsb as usize);
        let mut first = true;
        for (i, &x) in sift_pg_base::guard::opt_slice(b.xmin, b.nrows as usize)
            .iter()
            .enumerate()
        {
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
            let cm = *b.cmin.add(i);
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

        sift_cver_encode(b.xmin, b.nrows, (&raw mut w.vblob).cast());
        vu.xlen = ((w.vblob.len as u64) - vu.off) as u32;
        sift_cver_encode(b.cmin, b.nrows, (&raw mut w.vblob).cast());
        vu.clen = ((w.vblob.len as u64) - vu.off - u64::from(vu.xlen)) as u32;

        if !w.anyver || xid_precedes(vu.xmin_lo, w.vmin) {
            w.vmin = vu.xmin_lo;
        }
        if !w.anyver || xid_precedes(w.vmax, vu.xmin_hi) {
            w.vmax = vu.xmin_hi;
        }
        w.anyver = true;
    }
}
